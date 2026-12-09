//! V21b GPU readback staging and fence-gated comparison drain
//! (`LARP_V21B_COMPARE=1`, off by default; compiled in both release and
//! diagnostics builds).
//!
//! When `LARP_V21B_COMPARE` is off, every entry point returns on its first
//! atomic check with zero allocations and zero D3D12 work.
//!
//! V42 (moesuito-dev/porto#745): a call that writes its depth target, or
//! whose cover of its colour targets is not known, has those targets saved
//! to twins before its first run and copied back before its second
//! ([`before_call`]), so both runs start from the same bytes; its depth
//! target is read back as an output, every plane of the subresources its
//! view names, under a cap of its own; and the second run may carry one of
//! the two second-run controls (the call skipped, or drawn with its depth
//! comparison reversed).

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::v21b::{self, Call, Control, OutputSkip, PairQueue, PassRun, Site, SkipReason, ViewShape};

/// Maximum bytes copied per output of a V21b staging readback (4 MiB).
const V21B_MAX_READBACK_BYTES: u64 = 4 * 1024 * 1024;

/// Maximum bytes read back of a depth target (V42): every plane of the
/// subresources its view names. A 4K `D32_FLOAT_S8X24` target is about
/// 66 MiB; a cascade slice is far less. Over the cap the depth output is
/// counted not read and the pair is not judged (never same).
const V42_MAX_DEPTH_READBACK_BYTES: u64 = 256 * 1024 * 1024;

/// The host layouts the title's barriers have a written target in, where
/// a draw writes it (`crate::barriers`' own, as D3D12 numbers them).
const LAYOUT_RENDER_TARGET: u32 = D3D12_BARRIER_LAYOUT_RENDER_TARGET.0 as u32;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE.0 as u32;

/// Maximum outputs read back per capture (every UAV buffer, then every UAV
/// texture or render target, in the order [`collect_outputs`] finds them).
const V21B_MAX_OUTPUTS: usize = 8;

/// One output's readback.
struct V21bOutput {
    buffer: ID3D12Resource,
    /// Second independent readback copy of Run 1's output for the real two-copy
    /// self-compare control (`v21b::self_compare_ok`).
    self_copy: Option<ID3D12Resource>,
    len: usize,
}

/// Every output of one capture, in the order both runs collect them.
struct V21bStaging {
    outputs: Vec<V21bOutput>,
    /// The call the capture followed.
    call: Call,
    /// Where the depth output is in `outputs` (V42).
    depth_index: Option<usize>,
    /// An output that must be compared (the depth target of a call that
    /// writes it) was not read back, or the targets were not restored: the
    /// pair is not judged ([`v21b::judged`]).
    missing_required: bool,
    /// The second-run control this (second) capture carries.
    control: Option<Control>,
    /// The depth twin read right after the save, before either run (a first
    /// capture of a call that takes a control).
    saved_depth: Option<V21bOutput>,
}

// SAFETY: D3D12 resources are free-threaded; accessed only under `V21B_QUEUE`
// or on the readback drain path after `crate::host::finished() >= ordinal`.
unsafe impl Send for V21bStaging {}

static V21B_QUEUE: Mutex<PairQueue<V21bStaging>> = Mutex::new(PairQueue::new());

fn lock_queue() -> std::sync::MutexGuard<'static, PairQueue<V21bStaging>> {
    V21B_QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

fn readback_buffer(size: u64) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: plain committed readback buffer creation on live host device.
    unsafe {
        host.device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut out,
            )
            .ok()?;
    }
    out
}

fn is_unordered_view(view: &View) -> bool {
    matches!(view, View::Unordered(..) | View::Placed(true, ..))
}

fn collect_outputs(
    views: &[View],
    targets: &[usize],
) -> (
    Vec<(Arc<crate::resource::HostTexture>, bool)>,
    Vec<(Arc<crate::shadow::Shadow>, u64, u64)>,
) {
    let mut textures: Vec<(Arc<crate::resource::HostTexture>, bool)> = Vec::new();
    let mut buffers: Vec<(Arc<crate::shadow::Shadow>, u64, u64)> = Vec::new();
    for view in views {
        let placed = crate::descriptor::host::placed_texture(view);
        let eff = placed.as_ref().unwrap_or(view);
        if !is_unordered_view(eff) {
            continue;
        }
        // 1. Resolve any unordered buffer view (both `View::Unordered` and
        //    `View::Placed(true, ..)`) to the exact host `Shadow` copy that the
        //    shader's own descriptor slot is bound to (covers both `heapfeed`
        //    and `shadow::find` copies).
        if let Some((found, addr, len)) = crate::descriptor::host::buffer_copy(eff) {
            if len > 0 && !buffers.iter().any(|(_, a, _)| *a == addr) {
                buffers.push((Arc::clone(&found), addr, len));
            }
            continue;
        }
        // 2. Fallback for desc-less `View::Unordered` buffer or UAV texture.
        if let View::Unordered(r, _, _) = *eff {
            if let Some((ptr, bytes)) = crate::resource::buffer_bytes(r as This) {
                let probe_len = bytes.min(V21B_MAX_READBACK_BYTES);
                let addr = ptr as u64;
                if probe_len > 0
                    && !buffers.iter().any(|(_, a, _)| *a == addr)
                    && let Some(shadow) = crate::heapfeed::holding(addr, probe_len)
                        .or_else(|| crate::shadow::find(addr, probe_len))
                {
                    buffers.push((shadow, addr, bytes));
                }
            } else if let Some(tex) = crate::resource::host_copy_made(r as This)
                && !textures.iter().any(|(t, _)| Arc::ptr_eq(t, &tex))
            {
                textures.push((tex, false));
            }
        }
    }
    for &t in targets.iter().filter(|&&t| t != 0) {
        if let Some(tex) = crate::resource::host_copy_made(t as This)
            && !textures.iter().any(|(existing, _)| Arc::ptr_eq(existing, &tex))
        {
            textures.push((tex, true));
        }
    }
    (textures, buffers)
}

/// One output to read back, sized before anything is allocated or recorded.
enum Planned<'a> {
    Buffer {
        shadow: &'a crate::shadow::Shadow,
        offset: u64,
        len: u64,
    },
    Texture {
        tex: &'a crate::resource::HostTexture,
        state: u32,
        depth_stencil: bool,
        footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
        len: u64,
    },
    /// V42: the depth target, every plane of the subresources its view names.
    Depth(&'a DepthPlan),
}

impl Planned<'_> {
    fn len(&self) -> u64 {
        match self {
            Planned::Buffer { len, .. } | Planned::Texture { len, .. } => *len,
            Planned::Depth(plan) => plan.len,
        }
    }
}

/// The depth target of a call that writes it, as the draw state has it.
#[derive(Clone, Copy)]
pub(crate) struct DepthTarget {
    /// The title texture.
    pub(crate) resource: usize,
    /// Its view's description, if the title gave one.
    pub(crate) view: Option<D3D12_DEPTH_STENCIL_VIEW_DESC>,
}

/// What is bound for a call, for its save, restore and controls (V42).
pub(crate) struct Bound<'a> {
    /// The title pipeline.
    pub(crate) pipeline: usize,
    /// The host pipeline state bound on the list now (its address).
    pub(crate) host_pso: usize,
    /// The colour targets' views (null views included: they are left out).
    pub(crate) targets: &'a [crate::descriptor::RtvRecord],
    /// The depth target, if the call writes it.
    pub(crate) depth: Option<DepthTarget>,
}

/// A depth view's shape.
fn depth_shape(view: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>) -> ViewShape {
    let Some(v) = view else {
        return ViewShape::Whole;
    };
    // SAFETY: the union member the dimension names.
    unsafe {
        match v.ViewDimension {
            D3D12_DSV_DIMENSION_TEXTURE2D => ViewShape::Texture2D {
                mip: v.Anonymous.Texture2D.MipSlice,
                plane: 0,
            },
            D3D12_DSV_DIMENSION_TEXTURE2DARRAY => {
                let a = v.Anonymous.Texture2DArray;
                ViewShape::Texture2DArray {
                    mip: a.MipSlice,
                    first: a.FirstArraySlice,
                    count: a.ArraySize,
                    plane: 0,
                }
            }
            _ => ViewShape::Other,
        }
    }
}

/// A colour view's shape.
fn colour_shape(view: Option<&D3D12_RENDER_TARGET_VIEW_DESC>) -> ViewShape {
    let Some(v) = view else {
        return ViewShape::Whole;
    };
    // SAFETY: the union member the dimension names.
    unsafe {
        match v.ViewDimension {
            D3D12_RTV_DIMENSION_TEXTURE2D => ViewShape::Texture2D {
                mip: v.Anonymous.Texture2D.MipSlice,
                plane: v.Anonymous.Texture2D.PlaneSlice,
            },
            D3D12_RTV_DIMENSION_TEXTURE2DARRAY => {
                let a = v.Anonymous.Texture2DArray;
                ViewShape::Texture2DArray {
                    mip: a.MipSlice,
                    first: a.FirstArraySlice,
                    count: a.ArraySize,
                    plane: a.PlaneSlice,
                }
            }
            _ => ViewShape::Other,
        }
    }
}

/// The subresources a view of `tex` names, and their barrier range; `None`
/// for a multisampled or non-2D texture, or a view the comparator does not
/// handle.
fn view_of(tex: &ID3D12Resource, shape: ViewShape, depth: bool) -> Option<(Vec<u32>, [u32; 6])> {
    // SAFETY: a live texture.
    let d = unsafe { tex.GetDesc() };
    if d.SampleDesc.Count > 1 || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return None;
    }
    let planes = v21b::format_planes(d.Format.0);
    v21b::view_subresources(shape, u32::from(d.MipLevels), u32::from(d.DepthOrArraySize), planes, depth)
}

/// The placed footprints of subresources `subs` of `tex` laid end to end in
/// one buffer (each at D3D12's placement alignment), and the buffer's length.
fn footprints(tex: &ID3D12Resource, subs: &[u32]) -> Option<(Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>, u64)> {
    let host = crate::host::host()?;
    // SAFETY: a live texture.
    let d = unsafe { tex.GetDesc() };
    let shape = D3D12_RESOURCE_DESC { Alignment: 0, ..d };
    let align = u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT);
    let mut at = 0u64;
    let mut end = 0u64;
    let mut out = Vec::with_capacity(subs.len());
    for &sub in subs {
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut rows = 0u32;
        let mut total = 0u64;
        // SAFETY: a valid description and subresource.
        unsafe {
            host.device
                .GetCopyableFootprints(&shape, sub, 1, at, Some(&mut fp), Some(&mut rows), None, Some(&mut total));
        }
        let len = u64::from(fp.Footprint.RowPitch) * u64::from(rows) * u64::from(fp.Footprint.Depth);
        if total == 0 || total == u64::MAX || len == 0 {
            return None;
        }
        out.push((sub, fp));
        end = at + len;
        at = end.next_multiple_of(align);
    }
    (!out.is_empty()).then_some((out, end))
}

/// A depth target's readback: every plane of the subresources its view names.
pub(crate) struct DepthPlan {
    tex: Arc<crate::resource::HostTexture>,
    range: [u32; 6],
    footprints: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    len: u64,
}

/// Plans the depth output; `None` when it cannot be read (counted: the pair
/// is then not judged).
fn plan_depth(site: Site, depth: &DepthTarget) -> Option<DepthPlan> {
    let Some(tex) = crate::resource::host_copy_made(depth.resource as This) else {
        v21b::note_output_skip(site, OutputSkip::NoCopy);
        return None;
    };
    let Some((subs, range)) = view_of(&tex.texture, depth_shape(depth.view.as_ref()), true) else {
        v21b::note_output_skip(site, OutputSkip::Unsupported);
        return None;
    };
    let Some((footprints, len)) = footprints(&tex.texture, &subs).filter(|(_, len)| *len <= V42_MAX_DEPTH_READBACK_BYTES)
    else {
        v21b::note_output_skip(site, OutputSkip::SizeCap);
        return None;
    };
    Some(DepthPlan { tex, range, footprints, len })
}

/// Sizes every output (every UAV buffer, then every UAV texture or render
/// target), counting each one it leaves out ([`v21b::OutputSkip`]). Records
/// nothing. `None` (counted) when the host device is gone. The depth output
/// (V42) comes last, outside the cap of outputs: it must be compared.
fn plan_outputs<'a>(
    site: Site,
    textures: &'a [(Arc<crate::resource::HostTexture>, bool)],
    buffers: &'a [(Arc<crate::shadow::Shadow>, u64, u64)],
    depth: Option<&'a DepthPlan>,
) -> Option<(Vec<Planned<'a>>, bool)> {
    let Some(host_device) = crate::host::host() else {
        v21b::note_skip(site, SkipReason::AllocFailed);
        return None;
    };
    let mut planned: Vec<Planned<'a>> = Vec::new();
    let mut saw_size_reject = false;

    // 1. Every UAV buffer (e.g. V5 compute write-only buffers).
    for (shadow, addr, raw_len) in buffers {
        if planned.len() >= V21B_MAX_OUTPUTS {
            v21b::note_output_skip(site, OutputSkip::OverCap);
            continue;
        }
        let Some(offset) = shadow.offset_in(*addr) else {
            v21b::note_output_skip(site, OutputSkip::NoCopy);
            continue;
        };
        let len = (*raw_len).min(V21B_MAX_READBACK_BYTES).min(shadow.left(*addr));
        if len == 0 {
            saw_size_reject = true;
            v21b::note_output_skip(site, OutputSkip::SizeCap);
            continue;
        }
        planned.push(Planned::Buffer { shadow, offset, len });
    }

    // 2. Every written texture (UAV texture or render target).
    for (tex, is_rt) in textures {
        if planned.len() >= V21B_MAX_OUTPUTS {
            v21b::note_output_skip(site, OutputSkip::OverCap);
            continue;
        }
        // SAFETY: live texture.
        let d = unsafe { tex.texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            v21b::note_output_skip(site, OutputSkip::Unsupported);
            continue;
        }
        let state = if *is_rt { 0x4 } else { 0x8 };
        const DEPTH_STENCIL: u32 = 0x2;
        let depth_stencil = d.Flags.0 as u32 & DEPTH_STENCIL != 0;
        let three = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let depth = if three { u32::from(d.DepthOrArraySize) } else { 1 };
        let shape = D3D12_RESOURCE_DESC {
            MipLevels: 1,
            Alignment: 0,
            DepthOrArraySize: if three { d.DepthOrArraySize } else { 1 },
            ..d
        };
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut rows = 0u32;
        let mut row_bytes = 0u64;
        let mut total = 0u64;
        // SAFETY: valid desc for subresource 0.
        unsafe {
            host_device.device.GetCopyableFootprints(
                &shape,
                0,
                1,
                0,
                Some(&mut fp),
                Some(&mut rows),
                Some(&mut row_bytes),
                Some(&mut total),
            );
        }
        let len = u64::from(fp.Footprint.RowPitch) * u64::from(rows * depth);
        if total == 0 || total == u64::MAX || rows == 0 || len == 0 || len > V21B_MAX_READBACK_BYTES {
            saw_size_reject = true;
            v21b::note_output_skip(site, OutputSkip::SizeCap);
            continue;
        }
        fp.Offset = 0;
        planned.push(Planned::Texture {
            tex,
            state,
            depth_stencil,
            footprint: fp,
            len,
        });
    }

    // 3. The depth target of a call that writes it (V42).
    if let Some(plan) = depth {
        planned.push(Planned::Depth(plan));
    }
    Some((planned, saw_size_reject))
}

/// Records copies of subresources `footprints` of `from` into `to` at their
/// placed footprints.
///
/// # Safety
/// An open list; live resources; `to` sized for the footprints; `from` in a
/// layout that holds a copy's read.
unsafe fn copy_placed(
    list: &ID3D12GraphicsCommandList,
    from: &ID3D12Resource,
    to: &ID3D12Resource,
    footprints: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) {
    for (sub, fp) in footprints {
        // SAFETY: the caller's promise; borrowed pointers the locations never release.
        unsafe {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(from),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: *sub },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(to),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *fp },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
    }
}

/// Records a whole-subresource copy of each of `subs` from `from` into `to`
/// (the same subresource index on both sides: a texture and its twin).
///
/// # Safety
/// An open list; live textures of one description; `from` in a layout that
/// holds a copy's read and `to` one that holds a copy's write.
unsafe fn copy_subresources(list: &ID3D12GraphicsCommandList, from: &ID3D12Resource, to: &ID3D12Resource, subs: &[u32]) {
    for &sub in subs {
        // SAFETY: the caller's promise; borrowed pointers the locations never release.
        unsafe {
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(from),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(to),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
    }
}

/// Reads back every output of the pass just recorded on `list`, not only the
/// first: a pass that writes two UAVs (V5's) is compared on both.
///
/// In three steps, so a failure never leaves a copy recorded into a buffer
/// that is then freed: every output is sized ([`plan_outputs`]), then every
/// staging buffer is made (an allocation failure returns here, before any
/// copy is recorded), then every copy is recorded.
fn copy_output(
    site: Site,
    call: Call,
    list: &HostList,
    textures: &[(Arc<crate::resource::HostTexture>, bool)],
    buffers: &[(Arc<crate::shadow::Shadow>, u64, u64)],
    depth: Option<&DepthPlan>,
    make_self_copy: bool,
) -> Option<V21bStaging> {
    if buffers.is_empty() && textures.is_empty() && depth.is_none() {
        v21b::note_skip(site, SkipReason::NoOutput);
        return None;
    }

    // 1. Size every output.
    let (planned, saw_size_reject) = plan_outputs(site, textures, buffers, depth)?;
    if planned.is_empty() {
        v21b::note_skip(
            site,
            if saw_size_reject {
                SkipReason::SizeOutOfRange
            } else {
                SkipReason::NoOutput
            },
        );
        return None;
    }

    // 2. Make every staging buffer before recording anything. A self copy
    //    that cannot be made only drops the self-compare, as before.
    let mut outputs: Vec<V21bOutput> = Vec::with_capacity(planned.len());
    for p in &planned {
        let Some(buffer) = readback_buffer(p.len()) else {
            v21b::note_skip(site, SkipReason::AllocFailed);
            return None;
        };
        let self_copy = if make_self_copy { readback_buffer(p.len()) } else { None };
        outputs.push(V21bOutput {
            buffer,
            self_copy,
            len: p.len() as usize,
        });
    }

    // 3. Record every copy; nothing below can fail.
    let mut depth_index = None;
    for (i, (p, out)) in planned.iter().zip(&outputs).enumerate() {
        match p {
            Planned::Buffer { shadow, offset, len } => {
                crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
                // SAFETY: open list, live buffers, bounds checked when planned.
                unsafe {
                    list.list.CopyBufferRegion(&out.buffer, 0, &shadow.buffer, *offset, *len);
                    if let Some(ref copy_b) = out.self_copy {
                        list.list.CopyBufferRegion(copy_b, 0, &shadow.buffer, *offset, *len);
                    }
                }
                crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
            }
            Planned::Texture {
                tex,
                state,
                depth_stencil,
                footprint,
                ..
            } => {
                let l = &list.list;
                let moved = crate::barriers::read_first(&tex.texture, *state, *depth_stencil);
                // SAFETY: open list, live resources, staging sized to full subresource 0 footprint.
                unsafe {
                    if let Some([read, _]) = &moved {
                        crate::barriers::record_textures(l, std::slice::from_ref(read));
                    }
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&tex.texture),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    for staging in std::iter::once(&out.buffer).chain(out.self_copy.as_ref()) {
                        let to = D3D12_TEXTURE_COPY_LOCATION {
                            pResource: std::mem::transmute_copy(staging),
                            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
                        };
                        l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                    }
                    if let Some([_, back]) = &moved {
                        crate::barriers::record_textures(l, std::slice::from_ref(back));
                    }
                }
            }
            Planned::Depth(plan) => {
                depth_index = Some(i);
                let l = &list.list;
                let [read, back] = crate::barriers::around(
                    &plan.tex.texture,
                    plan.range,
                    LAYOUT_DEPTH_STENCIL_WRITE,
                    crate::barriers::ACCESS_COPY_SOURCE,
                );
                crate::barriers::record_textures(l, std::slice::from_ref(&read));
                for staging in std::iter::once(&out.buffer).chain(out.self_copy.as_ref()) {
                    // SAFETY: open list; the texture is in COPY_SOURCE for the
                    // range; the staging is sized for every footprint.
                    unsafe { copy_placed(l, &plan.tex.texture, staging, &plan.footprints) };
                }
                crate::barriers::record_textures(l, std::slice::from_ref(&back));
            }
        }
    }
    Some(V21bStaging {
        outputs,
        call,
        depth_index,
        missing_required: false,
        control: None,
        saved_depth: None,
    })
}
fn map_buffer(buf: &ID3D12Resource, len: usize) -> Option<Vec<u8>> {
    let mut data = std::ptr::null_mut();
    let range = D3D12_RANGE { Begin: 0, End: len };
    // SAFETY: GPU fence has passed `ordinal <= finished()`, staging is readback heap.
    if unsafe { buf.Map(0, Some(&range), Some(&mut data)) }.is_err() || data.is_null() {
        return None;
    }
    // SAFETY: mapped range spans `len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) }.to_vec();
    // SAFETY: mapped above, nothing written.
    unsafe { buf.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 })) };
    Some(bytes)
}

/// One target saved before a call's first run (V42).
struct SavedTexture {
    tex: Arc<crate::resource::HostTexture>,
    twin: ID3D12Resource,
    subs: Vec<u32>,
    range: [u32; 6],
    /// The layout the title's barriers have the subresources in for the call.
    layout: u32,
    /// The depth target (else a colour target).
    depth: bool,
}

/// The targets of `(site, seq)` saved on list `list` (its id).
struct Saved {
    site: Site,
    seq: u64,
    list: u64,
    entries: Vec<SavedTexture>,
}

thread_local! {
    /// The last save on this thread, taken by the restore of the same call.
    static SAVE: RefCell<Option<Saved>> = const { RefCell::new(None) };
    /// The depth twin read right after the save, taken by the first run's
    /// capture.
    static SAVED_DEPTH: RefCell<Option<V21bOutput>> = const { RefCell::new(None) };
    /// The second-run control the second run under way carries, taken by
    /// its capture.
    static APPLIED: Cell<Option<Control>> = const { Cell::new(None) };
    /// The second run under way needed a restore and had none, taken by its
    /// capture.
    static UNRESTORED: Cell<bool> = const { Cell::new(false) };
}

/// A committed texture of `tex`'s description, in the common layout, for a
/// save.
fn twin_of(tex: &ID3D12Resource) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    // SAFETY: a live texture.
    let d = unsafe { tex.GetDesc() };
    let desc = D3D12_RESOURCE_DESC {
        Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        ..d
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: a plain committed texture on the live host device.
    unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut out)
            .ok()?;
    }
    out
}

/// A target a save copies: its texture, subresources, barrier range,
/// layout, and whether it is the depth target.
type SaveTarget = (Arc<crate::resource::HostTexture>, Vec<u32>, [u32; 6], u32, bool);

/// Plans the targets a save copies: the depth target (every plane of its
/// view's subresources), then each colour target (its view's subresources).
/// `None` if any is a shape the save does not handle.
fn plan_save(bound: &Bound<'_>) -> Option<Vec<SaveTarget>> {
    let mut plan = Vec::new();
    if let Some(depth) = &bound.depth {
        let tex = crate::resource::host_copy_made(depth.resource as This)?;
        let (subs, range) = view_of(&tex.texture, depth_shape(depth.view.as_ref()), true)?;
        plan.push((tex, subs, range, LAYOUT_DEPTH_STENCIL_WRITE, true));
    }
    for record in bound.targets {
        let Some(tex) = crate::resource::host_copy_made(record.resource) else {
            continue;
        };
        let (subs, range) = view_of(&tex.texture, colour_shape(record.desc().as_ref()), false)?;
        plan.push((tex, subs, range, LAYOUT_RENDER_TARGET, false));
    }
    Some(plan)
}

/// Saves the call's targets to twins on `list` (whole subresources, every
/// plane), before its first run. `None` if a target cannot be saved (nothing
/// is recorded then).
fn save(site: Site, list: &HostList, bound: &Bound<'_>) -> Option<Vec<SavedTexture>> {
    let plan = plan_save(bound)?;
    if plan.is_empty() {
        return None;
    }
    // Every twin made before anything is recorded.
    let twins: Vec<ID3D12Resource> = plan.iter().map(|(tex, ..)| twin_of(&tex.texture)).collect::<Option<_>>()?;
    let mut bytes = 0;
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    let l = &list.list;
    let mut entries = Vec::with_capacity(plan.len());
    for ((tex, subs, range, layout, depth), twin) in plan.into_iter().zip(twins) {
        let [read, back] = crate::barriers::around(&tex.texture, range, layout, crate::barriers::ACCESS_COPY_SOURCE);
        crate::barriers::record_textures(l, std::slice::from_ref(&read));
        // SAFETY: open list; the texture is in COPY_SOURCE for the range, the
        // twin (of its description) in the common layout.
        unsafe { copy_subresources(l, &tex.texture, &twin, &subs) };
        crate::barriers::record_textures(l, std::slice::from_ref(&back));
        list.keep(&twin);
        bytes += footprints(&tex.texture, &subs).map_or(0, |(_, len)| len);
        entries.push(SavedTexture {
            tex,
            twin,
            subs,
            range,
            layout,
            depth,
        });
    }
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
    v21b::note_save(site, bytes);
    Some(entries)
}

/// Copies the saved twins back into the call's targets on `list`, before its
/// second run.
fn restore(list: &HostList, saved: &Saved) {
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
    let l = &list.list;
    for e in &saved.entries {
        let [write, back] = crate::barriers::around(&e.tex.texture, e.range, e.layout, crate::barriers::ACCESS_COPY_DEST);
        crate::barriers::record_textures(l, std::slice::from_ref(&write));
        // SAFETY: open list; the texture is in COPY_DEST for the range, the
        // twin in the common layout after the save's copies (the wait above).
        unsafe { copy_subresources(l, &e.twin, &e.tex.texture, &e.subs) };
        crate::barriers::record_textures(l, std::slice::from_ref(&back));
    }
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
}

/// Reads the saved depth twin back (for a call that takes a second-run
/// control): what the depth target held before the first run.
fn read_saved_depth(list: &HostList, saved: &[SavedTexture]) -> Option<V21bOutput> {
    let e = saved.iter().find(|e| e.depth)?;
    let (fps, len) = footprints(&e.twin, &e.subs)?;
    let buffer = readback_buffer(len)?;
    list.keep(&buffer);
    // SAFETY: open list; the twin is in the common layout after the save's
    // copies and their wait; the buffer is sized for every footprint.
    unsafe { copy_placed(&list.list, &e.twin, &buffer, &fps) };
    Some(V21bOutput {
        buffer,
        self_copy: None,
        len: len as usize,
    })
}

/// The pipeline with the bound one's depth comparison reversed, if the
/// bound host pipeline is the title pipeline's own (not a quad variant) and
/// the variant shares its root signature.
fn wrong_depth_pipeline(bound: &Bound<'_>) -> Option<&'static crate::pipeline::host::HostPipeline> {
    let base = crate::pipeline::host_pipeline(bound.pipeline as This)?;
    if base.pso.as_raw() as usize != bound.host_pso || base.compute {
        return None;
    }
    let variant = crate::pipeline::host::v42::wrong_depth(bound.pipeline as This)?;
    (variant.root.as_raw() == base.root.as_raw()).then_some(variant)
}

/// Right before a call is recorded inside a compared run (V42): before the
/// first run, saves the call's targets if it needs it ([`v21b::needs_save`]);
/// before the second, restores them, then applies the second-run control
/// [`v21b::twice`] asked for. Returns whether it bound a pipeline of its own
/// (the draw state then binds the call's again for the next call). Off, or
/// outside a compared run, returns at once.
pub(crate) fn before_call(list: &HostList, call: Call, bound: &Bound<'_>) -> bool {
    if !v21b::on() {
        return false;
    }
    let Some((site, run, seq)) = v21b::active_run() else {
        return false;
    };
    before_call_in(list, call, bound, site, run, seq)
}

fn before_call_in(list: &HostList, call: Call, bound: &Bound<'_>, site: Site, run: PassRun, seq: u64) -> bool {
    APPLIED.with(|c| c.set(None));
    UNRESTORED.with(|c| c.set(false));
    let colour = bound
        .targets
        .iter()
        .filter(|r| crate::resource::host_copy_made(r.resource).is_some())
        .count();
    if !v21b::needs_save(call, bound.depth.is_some(), colour) || v21b::no_restore() {
        return false;
    }
    match run {
        PassRun::First => {
            SAVED_DEPTH.with(|c| c.borrow_mut().take());
            let entries = save(site, list, bound);
            v21b::note_saved(site, seq, entries.is_some());
            let Some(entries) = entries else {
                v21b::note_skip(site, SkipReason::SaveFailed);
                SAVE.with(|c| c.borrow_mut().take());
                return false;
            };
            if v21b::control_for(seq).is_some() {
                let read = read_saved_depth(list, &entries);
                SAVED_DEPTH.with(|c| *c.borrow_mut() = read);
            }
            SAVE.with(|c| {
                *c.borrow_mut() = Some(Saved {
                    site,
                    seq,
                    list: list.id(),
                    entries,
                })
            });
            false
        }
        PassRun::Second => {
            let saved = SAVE
                .with(|c| c.borrow_mut().take())
                .filter(|s| s.site == site && s.seq == seq && s.list == list.id());
            let Some(saved) = saved else {
                // (A save that failed was counted when it failed.)
                if !v21b::save_missing(site, seq) {
                    v21b::note_skip(site, SkipReason::SaveFailed);
                }
                UNRESTORED.with(|c| c.set(true));
                return false;
            };
            restore(list, &saved);
            match v21b::second_control() {
                Some(Control::SkippedDraw) => {
                    APPLIED.with(|c| c.set(Some(Control::SkippedDraw)));
                    false
                }
                Some(Control::WrongDepthFunc) => {
                    let Some(variant) = wrong_depth_pipeline(bound) else {
                        return false;
                    };
                    list.keep(&variant.pso);
                    // SAFETY: an open list; a live pipeline with the bound root signature.
                    unsafe { list.list.SetPipelineState(&variant.pso) };
                    APPLIED.with(|c| c.set(Some(Control::WrongDepthFunc)));
                    true
                }
                _ => false,
            }
        }
    }
}

/// Records a V21b GPU readback copy right after a `Dispatch`, `DrawInstanced`,
/// `DispatchMesh` or `ExecuteIndirect` if the calling thread is inside a
/// compared pass (`v21b::active_run()`), with the depth target of a call that
/// writes it among the outputs. Off, returns at once.
pub(crate) fn capture_after(
    list: &HostList,
    views: impl FnOnce() -> Vec<View>,
    targets: &[usize],
    depth: Option<DepthTarget>,
    call: Call,
) {
    if !v21b::on() {
        return;
    }
    let Some((site, run, seq)) = v21b::active_run() else {
        return;
    };
    v21b::note_reached(site);
    let saved_depth = SAVED_DEPTH.with(|c| c.borrow_mut().take());
    let control = APPLIED.with(|c| c.replace(None));
    let unrestored = run == PassRun::Second && (UNRESTORED.with(|c| c.replace(false)) || v21b::save_missing(site, seq));
    let mut q = lock_queue();
    if !q.has_room(run) {
        v21b::note_skip(site, SkipReason::QueueFull);
        return;
    }
    let views = views();
    let (textures, buffers) = collect_outputs(&views, targets);
    let depth_plan = depth.as_ref().and_then(|d| plan_depth(site, d));
    let depth_missing = depth.is_some() && depth_plan.is_none();
    if depth_missing {
        v21b::note_skip(site, SkipReason::DepthNotRead);
    }
    let make_self_copy = matches!(run, PassRun::First);
    let mut staging = copy_output(site, call, list, &textures, &buffers, depth_plan.as_ref(), make_self_copy);
    if let Some(s) = staging.as_mut() {
        s.missing_required = depth_missing || unrestored;
        s.control = control;
        s.saved_depth = saved_depth;
    }
    let _ = q.push(list.id(), site, run, seq, staging);
}

/// Stamps all pending V21b captures recorded on `list` with the current host
/// submission ordinal (`crate::host::started()`). Off, returns at once.
pub(crate) fn mark_submitted(list: &HostList) {
    if !v21b::on() {
        return;
    }
    let ordinal = crate::host::started();
    lock_queue().mark_submitted(list.id(), ordinal);
}

/// Drains all V21b pairs whose GPU work has completed (`ordinal <= finished`),
/// compares `First` vs `Second`, runs the two-copy `self_compare_ok` check,
/// and exercises the three deliberate-error controls on the live readback bytes
/// (per V21b spec, "feed the comparator a copy with one field changed and
/// confirm it reports a mismatch"). A pair whose second run carried a
/// second-run control (V42) is judged as that control instead. Off, returns
/// at once.
pub(crate) fn drain_completed(finished: u64) {
    if !v21b::on() {
        return;
    }
    let ready = lock_queue().drain_ready(finished);
    for (site, first, second) in ready {
        let call = first.as_ref().or(second.as_ref()).map_or(Call::Dispatch, |s| s.call);
        let left_all = first.as_ref().and_then(|s| map_outputs(site, s));
        let right_all = second.as_ref().and_then(|s| map_outputs(site, s));
        let left = v21b::judged(left_all.as_deref(), first.as_ref().is_some_and(|s| s.missing_required));
        let right = v21b::judged(right_all.as_deref(), second.as_ref().is_some_and(|s| s.missing_required));
        if let Some(control) = second.as_ref().and_then(|s| s.control) {
            let first_depth = first
                .as_ref()
                .and_then(|s| s.depth_index)
                .and_then(|i| left?.get(i))
                .map(Vec::as_slice);
            let saved = first
                .as_ref()
                .and_then(|s| s.saved_depth.as_ref())
                .and_then(|o| map_buffer(&o.buffer, o.len));
            let outcome = v21b::control_verdict(left, right, first_depth, saved.as_deref());
            let _ = v21b::counted_second_control(site, control, outcome);
            continue;
        }
        let _ = v21b::counted_outputs(site, call, left, right);
        if let Some(left_outputs) = left {
            if let Some(first_staging) = first.as_ref()
                && first_staging.outputs.iter().all(|o| o.self_copy.is_some())
            {
                let copies: Option<Vec<Vec<u8>>> = first_staging
                    .outputs
                    .iter()
                    .map(|o| o.self_copy.as_ref().and_then(|b| map_buffer(b, o.len)))
                    .collect();
                match copies {
                    Some(copy_b) => {
                        let _ = v21b::self_compare_outputs_ok(site, left_outputs, &copy_b);
                    }
                    None => {
                        v21b::note_skip(site, SkipReason::MapFailed);
                        tracing::warn!(
                            site = ?site,
                            "v21b compare: failed to map second staging buffer for self-compare control"
                        );
                    }
                }
            }
            let _ = v21b::run_controls_outputs(site, left_outputs);
        }
    }
}

/// Maps every output of one capture, or `None` (counted as a map failure) if
/// any of them does not map.
fn map_outputs(site: Site, staging: &V21bStaging) -> Option<Vec<Vec<u8>>> {
    let bytes: Option<Vec<Vec<u8>>> =
        staging.outputs.iter().map(|o| map_buffer(&o.buffer, o.len)).collect();
    if bytes.is_none() {
        v21b::note_skip(site, SkipReason::MapFailed);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unordered_view_matches_both_resource_and_placed_uavs() {
        assert!(is_unordered_view(&View::Unordered(1, 0, None)));
        assert!(is_unordered_view(&View::Placed(true, [1; 14], [0; 16])));
        assert!(!is_unordered_view(&View::Placed(false, [1; 14], [0; 16])));
        assert!(!is_unordered_view(&View::Shader(1, None)));
        assert!(!is_unordered_view(&View::Constant(0x1000, 64)));
    }

    use crate::host::pix_test_support::mock_host_list;

    fn unhosted_depth() -> Option<DepthTarget> {
        // A null title texture: no host copy, so nothing can be saved or read.
        Some(DepthTarget { resource: 0, view: None })
    }

    #[test]
    fn nothing_is_saved_restored_or_read_with_the_comparator_off() {
        let (list, log) = mock_host_list();
        let bound = Bound { pipeline: 0, host_pso: 0, targets: &[], depth: unhosted_depth() };
        // Off (the switch is unset in tests): even inside a compared run,
        // nothing is recorded, allocated or queued.
        v21b::enter_run(Site::P25, PassRun::First, 1);
        assert!(!before_call(&list, Call::Mesh, &bound));
        capture_after(&list, || panic!("the views are not read when off"), &[], unhosted_depth(), Call::Mesh);
        v21b::leave_run();
        assert!(log.ops.lock().unwrap().is_empty());
        log.assert_no_failures();
        assert!(SAVE.with(|c| c.borrow().is_none()));
        assert!(SAVED_DEPTH.with(|c| c.borrow().is_none()));
        assert_eq!(lock_queue().pending_len(), 0);
    }

    #[test]
    fn a_call_without_a_save_need_records_nothing() {
        let (list, log) = mock_host_list();
        // A dispatch, and V6's plain draw without depth: no save, no restore.
        let none = Bound { pipeline: 0, host_pso: 0, targets: &[], depth: None };
        for call in [Call::Dispatch, Call::Draw, Call::Indirect(2)] {
            for run in [PassRun::First, PassRun::Second] {
                assert!(!before_call_in(&list, call, &none, Site::V6, run, 5));
            }
        }
        assert!(log.ops.lock().unwrap().is_empty());
        log.assert_no_failures();
        assert!(!v21b::save_missing(Site::V6, 5));
        assert!(!UNRESTORED.with(Cell::get));
    }

    #[test]
    fn a_save_that_cannot_be_made_records_nothing_and_leaves_the_pair_unjudged() {
        let (list, log) = mock_host_list();
        let bound = Bound { pipeline: 0, host_pso: 0, targets: &[], depth: unhosted_depth() };
        // First run: the depth target has no host copy, so no twin is made
        // and no copy recorded; the save is noted missing.
        assert!(!before_call_in(&list, Call::Indirect(10), &bound, Site::P25, PassRun::First, 9));
        assert!(v21b::save_missing(Site::P25, 9));
        assert!(!v21b::saved(Site::P25, 9), "so no second-run control is taken");
        assert!(SAVE.with(|c| c.borrow().is_none()));
        // Second run: nothing to restore, which its capture reads as a pair
        // not to judge.
        assert!(!before_call_in(&list, Call::Indirect(10), &bound, Site::P25, PassRun::Second, 9));
        assert!(UNRESTORED.with(Cell::get));
        assert_eq!(APPLIED.with(Cell::get), None);
        assert!(log.ops.lock().unwrap().is_empty());
        log.assert_no_failures();
        UNRESTORED.with(|c| c.set(false));
    }

    #[test]
    fn view_descriptions_give_their_shapes() {
        assert_eq!(depth_shape(None), ViewShape::Whole);
        let mut dsv = D3D12_DEPTH_STENCIL_VIEW_DESC {
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
            ..Default::default()
        };
        dsv.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_DSV { MipSlice: 0, FirstArraySlice: 2, ArraySize: 1 };
        assert_eq!(
            depth_shape(Some(&dsv)),
            ViewShape::Texture2DArray { mip: 0, first: 2, count: 1, plane: 0 }
        );
        dsv.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2D;
        dsv.Anonymous.Texture2D = D3D12_TEX2D_DSV { MipSlice: 1 };
        assert_eq!(depth_shape(Some(&dsv)), ViewShape::Texture2D { mip: 1, plane: 0 });
        dsv.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMS;
        assert_eq!(depth_shape(Some(&dsv)), ViewShape::Other);

        assert_eq!(colour_shape(None), ViewShape::Whole);
        let mut rtv = D3D12_RENDER_TARGET_VIEW_DESC {
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        rtv.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: 2, PlaneSlice: 0 };
        assert_eq!(colour_shape(Some(&rtv)), ViewShape::Texture2D { mip: 2, plane: 0 });
        rtv.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
        assert_eq!(colour_shape(Some(&rtv)), ViewShape::Other);
    }
}
