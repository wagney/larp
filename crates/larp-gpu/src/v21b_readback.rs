//! V21b GPU readback staging and fence-gated comparison drain
//! (`LARP_V21B_COMPARE=1`, off by default; compiled in both release and
//! diagnostics builds).
//!
//! When `LARP_V21B_COMPARE` is off, every entry point returns on its first
//! atomic check with zero allocations and zero D3D12 work.

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::v21b::{self, PairQueue, PassRun, Site, SkipReason};

/// Maximum bytes copied per V21b staging readback (4 MiB).
const V21B_MAX_READBACK_BYTES: u64 = 4 * 1024 * 1024;

struct V21bStaging {
    buffer: ID3D12Resource,
    /// Second independent readback copy of Run 1's output for the real two-copy
    /// self-compare control (`v21b::self_compare_ok`).
    self_copy: Option<ID3D12Resource>,
    len: usize,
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

fn copy_output(
    site: Site,
    list: &HostList,
    textures: &[(Arc<crate::resource::HostTexture>, bool)],
    buffers: &[(Arc<crate::shadow::Shadow>, u64, u64)],
    make_self_copy: bool,
) -> Option<V21bStaging> {
    if buffers.is_empty() && textures.is_empty() {
        v21b::note_skip(site, SkipReason::NoOutput);
        return None;
    }

    // 1. Prefer the first UAV buffer (e.g. V5 compute write-only buffer).
    for (shadow, addr, raw_len) in buffers {
        let Some(offset) = shadow.offset_in(*addr) else { continue };
        let len = (*raw_len).min(V21B_MAX_READBACK_BYTES).min(shadow.left(*addr));
        if len == 0 {
            continue;
        }
        let Some(staging) = readback_buffer(len) else {
            v21b::note_skip(site, SkipReason::AllocFailed);
            return None;
        };
        let self_copy = if make_self_copy { readback_buffer(len) } else { None };
        crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
        // SAFETY: open list, live buffers, bounds checked above.
        unsafe {
            list.list.CopyBufferRegion(&staging, 0, &shadow.buffer, offset, len);
            if let Some(ref copy_b) = self_copy {
                list.list.CopyBufferRegion(copy_b, 0, &shadow.buffer, offset, len);
            }
        }
        crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
        return Some(V21bStaging { buffer: staging, self_copy, len: len as usize });
    }

    // 2. Otherwise copy the first written texture (UAV texture or render target).
    let Some(host_device) = crate::host::host() else {
        v21b::note_skip(site, SkipReason::AllocFailed);
        return None;
    };
    let mut saw_size_reject = false;
    for (tex, is_rt) in textures {
        // SAFETY: live texture.
        let d = unsafe { tex.texture.GetDesc() };
        if d.SampleDesc.Count > 1 || d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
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
        if total == 0 || total == u64::MAX || rows == 0 {
            saw_size_reject = true;
            continue;
        }
        let len = u64::from(fp.Footprint.RowPitch) * u64::from(rows * depth);
        if len == 0 || len > V21B_MAX_READBACK_BYTES {
            saw_size_reject = true;
            continue;
        }
        let Some(staging) = readback_buffer(len) else {
            v21b::note_skip(site, SkipReason::AllocFailed);
            return None;
        };
        let self_copy = if make_self_copy { readback_buffer(len) } else { None };
        fp.Offset = 0;
        let l = &list.list;
        let moved = crate::barriers::read_first(&tex.texture, state, depth_stencil);
        // SAFETY: open list, live resources, staging sized to full subresource 0 footprint.
        unsafe {
            if let Some([read, _]) = &moved {
                crate::barriers::record_textures(l, std::slice::from_ref(read));
            }
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&staging),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&tex.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            l.CopyTextureRegion(&to, 0, 0, 0, &from, None);
            if let Some(ref copy_b) = self_copy {
                let to_b = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(copy_b),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
                };
                l.CopyTextureRegion(&to_b, 0, 0, 0, &from, None);
            }
            if let Some([_, back]) = &moved {
                crate::barriers::record_textures(l, std::slice::from_ref(back));
            }
        }
        return Some(V21bStaging { buffer: staging, self_copy, len: len as usize });
    }

    v21b::note_skip(
        site,
        if saw_size_reject {
            SkipReason::SizeOutOfRange
        } else {
            SkipReason::NoOutput
        },
    );
    None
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

/// Records a V21b GPU readback copy right after a `Dispatch` or `DrawInstanced`
/// if the calling thread is inside a compared pass (`v21b::active_run()`).
/// Off, returns at once.
pub(crate) fn capture_after(
    list: &HostList,
    views: impl FnOnce() -> Vec<View>,
    targets: &[usize],
) {
    if !v21b::on() {
        return;
    }
    let Some((site, run, seq)) = v21b::active_run() else {
        return;
    };
    v21b::note_reached(site);
    let mut q = lock_queue();
    if !q.has_room(run) {
        v21b::note_skip(site, SkipReason::QueueFull);
        return;
    }
    let views = views();
    let (textures, buffers) = collect_outputs(&views, targets);
    let make_self_copy = matches!(run, PassRun::First);
    let staging = copy_output(site, list, &textures, &buffers, make_self_copy);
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
/// confirm it reports a mismatch"). Off, returns at once.
pub(crate) fn drain_completed(finished: u64) {
    if !v21b::on() {
        return;
    }
    let ready = lock_queue().drain_ready(finished);
    for (site, first, second) in ready {
        let left = first.as_ref().and_then(|s| {
            let b = map_buffer(&s.buffer, s.len);
            if b.is_none() {
                v21b::note_skip(site, SkipReason::MapFailed);
            }
            b
        });
        let right = second.as_ref().and_then(|s| {
            let b = map_buffer(&s.buffer, s.len);
            if b.is_none() {
                v21b::note_skip(site, SkipReason::MapFailed);
            }
            b
        });
        let _ = v21b::counted(site, left.as_deref(), right.as_deref());
        if let Some(left_bytes) = left.as_deref() {
            if let Some(first_staging) = first.as_ref()
                && let Some(ref self_buf) = first_staging.self_copy
            {
                match map_buffer(self_buf, first_staging.len) {
                    Some(copy_b) => {
                        let _ = v21b::self_compare_ok(site, left_bytes, &copy_b);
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
            let _ = v21b::run_controls(site, left_bytes);
        }
    }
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
}
