//! The commands (piece P12, part of N6; porto#480; views, barriers and root constant buffers
//! from P36, porto#524).
//!
//! One command type for what the engine draws, copies, clears and asks, and a compact
//! little-endian encoding for writing a list down and reading it back. The resource ids and
//! game addresses come from `porto-types`, so the recorder and the address map name them the
//! same way; no graphics API type enters this crate (porto ADR 0037), so a D3D12 recorder and
//! a fake one read the same stream.
//!
//! A command owns no memory: the ones that carry a list (targets, vertex buffers, root
//! constants, barriers) borrow it, so building one allocates nothing. A [`CommandList`] owns
//! commands and their lists in buffers that keep their capacity when cleared, so a list reused
//! frame after frame stops allocating once it has held its largest frame.
//!
//! The encoding is a header, then a tag byte per command and variable-length integers for ids,
//! counts and offsets. Floats keep their exact bits, so a decoded list re-encodes to the same
//! bytes. A stream that ends early, carries an unknown tag or an unknown enum code is an error,
//! never a default command, and so is a stream of another format version.

use std::fmt;
use std::ops::Range;

pub use porto_types::{GameAddress, ResourceId};

use crate::ledger::{ContextClass, RecordingPath};

/// An id of a pipeline state object, as the engine's model gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PipelineId(pub u64);

/// An id of a root signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RootSignatureId(pub u64);

/// An id of a descriptor table in the descriptor store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DescriptorTableId(pub u64);

/// A patch list's control-point count: 1 to 32.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchSize(u8);

impl PatchSize {
    /// `None` outside 1..=32.
    pub fn new(size: u8) -> Option<Self> {
        (1..=32).contains(&size).then_some(Self(size))
    }

    /// The count.
    pub fn get(self) -> u8 {
        self.0
    }
}

/// A primitive topology we can bind on the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Topology {
    PointList,
    LineList,
    LineStrip,
    TriangleList,
    TriangleStrip,
    /// A tessellation patch list of this many control points per patch.
    PatchList(PatchSize),
}

impl Topology {
    fn code(self) -> u8 {
        match self {
            Self::PointList => 0,
            Self::LineList => 1,
            Self::LineStrip => 2,
            Self::TriangleList => 3,
            Self::TriangleStrip => 4,
            Self::PatchList(_) => 5,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::PointList,
            1 => Self::LineList,
            2 => Self::LineStrip,
            3 => Self::TriangleList,
            4 => Self::TriangleStrip,
            5 => Self::PatchList(PatchSize(1)),
            _ => return None,
        })
    }
}

/// The format of the index buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexFormat {
    U16,
    U32,
}

impl IndexFormat {
    fn code(self) -> u8 {
        match self {
            Self::U16 => 0,
            Self::U32 => 1,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::U16),
            1 => Some(Self::U32),
            _ => None,
        }
    }
}

/// The kind of a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryKind {
    Occlusion,
    Timestamp,
    PipelineStatistics,
}

impl QueryKind {
    fn code(self) -> u8 {
        match self {
            Self::Occlusion => 0,
            Self::Timestamp => 1,
            Self::PipelineStatistics => 2,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Occlusion),
            1 => Some(Self::Timestamp),
            2 => Some(Self::PipelineStatistics),
            _ => None,
        }
    }
}

/// One of the five command signatures the title creates for `ExecuteIndirect` (E7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndirectSignature {
    Draw,
    DrawIndexed,
    Dispatch,
    DispatchMesh,
    /// The console's single-pass dispatch, used by the compute context only.
    SinglePassDispatch,
}

impl IndirectSignature {
    fn code(self) -> u8 {
        match self {
            Self::Draw => 0,
            Self::DrawIndexed => 1,
            Self::Dispatch => 2,
            Self::DispatchMesh => 3,
            Self::SinglePassDispatch => 4,
        }
    }

    fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Draw),
            1 => Some(Self::DrawIndexed),
            2 => Some(Self::Dispatch),
            3 => Some(Self::DispatchMesh),
            4 => Some(Self::SinglePassDispatch),
            _ => None,
        }
    }
}

/// A viewport in host units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub min_depth: f32,
    pub max_depth: f32,
}

/// A scissor rectangle in host units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scissor {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// One vertex buffer view, packed from slot 0 as the flush emits it (E2c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VertexBufferView {
    pub address: GameAddress,
    pub size: u64,
    pub stride: u32,
}

/// The index buffer view. `None` in [`Command::SetIndexBuffer`] is the null view that
/// unbinds the buffer (E2c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexBufferView {
    pub address: GameAddress,
    pub size: u64,
    pub format: IndexFormat,
}

/// The arguments of a draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawArguments {
    pub vertex_count: u32,
    pub instance_count: u32,
    pub first_vertex: u32,
    pub first_instance: u32,
}

/// The arguments of an indexed draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawIndexedArguments {
    pub index_count: u32,
    pub instance_count: u32,
    pub first_index: u32,
    pub base_vertex: i32,
    pub first_instance: u32,
}

/// The arguments of a dispatch or a mesh dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchArguments {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

/// A copy from one buffer range to another, by game address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BufferCopy {
    pub source: GameAddress,
    pub source_offset: u64,
    pub destination: GameAddress,
    pub destination_offset: u64,
    pub size: u64,
}

/// A whole-resource copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResourceCopy {
    pub source: ResourceId,
    pub destination: ResourceId,
}

/// One side of a region copy: a subresource and the box inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureCopy {
    pub resource: ResourceId,
    pub subresource: u32,
    pub origin: [u32; 3],
    pub extent: [u32; 3],
}

/// What a depth/stencil clear clears. It cannot say "neither".
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DepthStencilClear {
    Depth(f32),
    Stencil(u8),
    Both { depth: f32, stencil: u8 },
}

/// The view a target or a clear writes: the resource, and the fields of the engine's view
/// record that `porto-model`'s `render_targets` decodes (E2a). E2a does not say which half of
/// the subresource range is a start and which a count, so the halves keep neutral names, and
/// the depth flags stay opaque. Two views of one resource that differ in any field, such as
/// level 0 and level 2 of a texture, are two different views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TargetView {
    pub resource: ResourceId,
    /// The view record's first 32 bits of the subresource range.
    pub subresource_lo: u32,
    /// The view record's last 16 bits of the subresource range.
    pub subresource_hi: u16,
    /// The view record's format byte.
    pub format: u8,
    /// The view record's depth-view flag byte.
    pub depth_flags: u8,
}

/// One side of a barrier: the work and the access it waits for (before) or blocks (after),
/// with the numbers of `porto-sync`'s `SyncScope` and `Access`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BarrierScope {
    pub sync: u32,
    pub access: u32,
}

/// The subresources a texture barrier covers, as the title's texture record writes them (E4):
/// the first mip (a subresource index when the mip count is 0) and the mip count, then the
/// first slice and slice count, then the first plane and plane count. The record's form that
/// covers every subresource is kept as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SubresourceRange {
    pub first_mip: u32,
    pub mip_count: u32,
    pub first_slice: u32,
    pub slice_count: u32,
    pub first_plane: u32,
    pub plane_count: u32,
}

/// A barrier with no resource (E4's group type 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlobalBarrier {
    pub before: BarrierScope,
    pub after: BarrierScope,
}

/// A texture barrier (E4's group type 1). The layouts are the numbers of `porto-sync`'s
/// `Layout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextureBarrier {
    pub resource: ResourceId,
    pub subresources: SubresourceRange,
    pub before: BarrierScope,
    pub after: BarrierScope,
    pub layout_before: u32,
    pub layout_after: u32,
    /// The contents may be dropped.
    pub discard: bool,
}

/// A buffer barrier (E4's group type 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferBarrier {
    pub resource: ResourceId,
    pub before: BarrierScope,
    pub after: BarrierScope,
    pub offset: u64,
    pub size: u64,
}

/// One barrier of a group, shaped like `porto-sync`'s `Barrier` with the resource and the
/// subresources it covers, so a later join maps one to the other field by field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Barrier {
    Global(GlobalBarrier),
    Texture(TextureBarrier),
    Buffer(BufferBarrier),
}

impl Barrier {
    fn code(&self) -> u8 {
        match self {
            Self::Global(_) => 0,
            Self::Texture(_) => 1,
            Self::Buffer(_) => 2,
        }
    }
}

/// One command of a recording list.
///
/// [`Command::Split`] is a boundary, not a host call: it ends one host list and starts the
/// next, and the list sends its state again afterwards. [`Command::Stop`] says that the
/// path at that point has no native path, so the list ends there and is never half native
/// (spec section 4.6).
///
/// A command that carries a list borrows it, so a command is `Copy` and owns no memory; a
/// [`CommandList`] keeps a copy of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command<'a> {
    SetPipeline(PipelineId),
    SetRootSignature(RootSignatureId),
    SetRenderTargets {
        colours: &'a [TargetView],
        depth: Option<TargetView>,
    },
    SetViewport(Viewport),
    SetScissor(Scissor),
    SetTopology(Topology),
    /// An empty slice means no host call at the flush (E2c).
    SetVertexBuffers(&'a [VertexBufferView]),
    SetIndexBuffer(Option<IndexBufferView>),
    SetBlendFactor([f32; 4]),
    SetStencilReference(u32),
    SetDepthBounds {
        min: f32,
        max: f32,
    },
    SetDescriptorTable {
        slot: u32,
        table: DescriptorTableId,
    },
    SetRootConstants {
        slot: u32,
        values: &'a [u32],
    },
    SetRootConstantBuffer {
        slot: u32,
        address: GameAddress,
    },
    SetRootShaderResource {
        slot: u32,
        address: GameAddress,
    },
    SetRootUnorderedAccess {
        slot: u32,
        address: GameAddress,
    },
    SetComputePipeline(PipelineId),
    SetComputeRootSignature(RootSignatureId),
    SetComputeDescriptorTable {
        slot: u32,
        table: DescriptorTableId,
    },
    SetComputeRootConstants {
        slot: u32,
        values: &'a [u32],
    },
    SetComputeRootConstantBuffer {
        slot: u32,
        address: GameAddress,
    },
    SetComputeRootShaderResource {
        slot: u32,
        address: GameAddress,
    },
    SetComputeRootUnorderedAccess {
        slot: u32,
        address: GameAddress,
    },
    Draw(DrawArguments),
    DrawIndexed(DrawIndexedArguments),
    Dispatch(DispatchArguments),
    DispatchMesh(DispatchArguments),
    ExecuteIndirect {
        signature: IndirectSignature,
        arguments: GameAddress,
    },
    CopyBuffer(BufferCopy),
    CopyResource(ResourceCopy),
    CopyRegion {
        source: TextureCopy,
        destination: TextureCopy,
    },
    ClearRenderTarget {
        target: TargetView,
        colour: [f32; 4],
    },
    ClearDepthStencil {
        target: TargetView,
        clear: DepthStencilClear,
    },
    /// The barriers of one pending-barrier flush, in order (E4). Until N7 gives this path a
    /// native path, a [`RecordingList`](crate::recorder::RecordingList) stops at it.
    Barriers(&'a [Barrier]),
    /// A timestamp is recorded by `EndQuery` only; this has no host meaning for one.
    BeginQuery {
        heap: ResourceId,
        index: u32,
        kind: QueryKind,
    },
    EndQuery {
        heap: ResourceId,
        index: u32,
        kind: QueryKind,
    },
    ResolveQuery {
        heap: ResourceId,
        start: u32,
        count: u32,
        kind: QueryKind,
        destination: ResourceId,
        destination_offset: u64,
    },
    /// End the current host list and start the next one.
    Split,
    /// The path has no native path; the list stops here.
    Stop(RecordingPath),
}

impl Command<'_> {
    /// True for commands that set state the recorder may coalesce, and false for calls
    /// that have an effect even when repeated (draws, copies, clears, queries, barriers).
    pub fn is_state(&self) -> bool {
        is_state_slot(self, self)
    }

    /// The recording path this command belongs to, for the coverage ledger.
    pub fn path(&self, class: ContextClass) -> RecordingPath {
        match self {
            Self::SetPipeline(_)
            | Self::SetRootSignature(_)
            | Self::SetRenderTargets { .. }
            | Self::SetViewport(_)
            | Self::SetScissor(_)
            | Self::SetTopology(_)
            | Self::SetVertexBuffers(_)
            | Self::SetIndexBuffer(_)
            | Self::SetBlendFactor(_)
            | Self::SetStencilReference(_)
            | Self::SetDepthBounds { .. } => RecordingPath::GraphicsStateFlush,
            Self::SetDescriptorTable { .. }
            | Self::SetRootConstants { .. }
            | Self::SetRootConstantBuffer { .. }
            | Self::SetRootShaderResource { .. }
            | Self::SetRootUnorderedAccess { .. } => RecordingPath::GraphicsRootFlush,
            Self::SetComputePipeline(_)
            | Self::SetComputeRootSignature(_)
            | Self::SetComputeDescriptorTable { .. }
            | Self::SetComputeRootConstants { .. }
            | Self::SetComputeRootConstantBuffer { .. }
            | Self::SetComputeRootShaderResource { .. }
            | Self::SetComputeRootUnorderedAccess { .. } => match class {
                ContextClass::Graphics => RecordingPath::ComputeFlushOnGraphics,
                ContextClass::Compute => RecordingPath::ComputeFlushOnCompute,
            },
            Self::Draw(_) | Self::DrawIndexed(_) | Self::DispatchMesh(_) => RecordingPath::Draws,
            Self::Dispatch(_) => RecordingPath::Dispatch,
            Self::ExecuteIndirect { .. } => RecordingPath::ExecuteIndirect,
            Self::CopyBuffer(_) | Self::CopyResource(_) | Self::CopyRegion { .. } => {
                RecordingPath::Copies
            }
            Self::ClearRenderTarget { .. } | Self::ClearDepthStencil { .. } => {
                RecordingPath::Clears
            }
            Self::BeginQuery { .. } | Self::EndQuery { .. } | Self::ResolveQuery { .. } => {
                RecordingPath::Queries
            }
            Self::Barriers(_) => RecordingPath::PendingBarriers,
            Self::Split => RecordingPath::ListLifecycle,
            Self::Stop(path) => *path,
        }
    }

    /// True when both commands set the same piece of state, whatever their values.
    pub(crate) fn same_slot(left: &Self, right: &Self) -> bool {
        is_state_slot(left, right)
    }

    /// The root-argument side of a command: `Some(true)` for graphics, `Some(false)` for
    /// compute, and `None` for everything else.
    pub(crate) fn root_side(&self) -> Option<bool> {
        match self {
            Self::SetDescriptorTable { .. }
            | Self::SetRootConstants { .. }
            | Self::SetRootConstantBuffer { .. }
            | Self::SetRootShaderResource { .. }
            | Self::SetRootUnorderedAccess { .. } => Some(true),
            Self::SetComputeDescriptorTable { .. }
            | Self::SetComputeRootConstants { .. }
            | Self::SetComputeRootConstantBuffer { .. }
            | Self::SetComputeRootShaderResource { .. }
            | Self::SetComputeRootUnorderedAccess { .. } => Some(false),
            _ => None,
        }
    }

    /// This command with any list it carries left empty, so that it borrows nothing; a
    /// [`CommandList`] keeps the list itself.
    fn without_list(self) -> Command<'static> {
        use Command as C;
        match self {
            C::SetPipeline(id) => C::SetPipeline(id),
            C::SetRootSignature(id) => C::SetRootSignature(id),
            C::SetRenderTargets { depth, .. } => C::SetRenderTargets {
                colours: &[],
                depth,
            },
            C::SetViewport(viewport) => C::SetViewport(viewport),
            C::SetScissor(scissor) => C::SetScissor(scissor),
            C::SetTopology(topology) => C::SetTopology(topology),
            C::SetVertexBuffers(_) => C::SetVertexBuffers(&[]),
            C::SetIndexBuffer(view) => C::SetIndexBuffer(view),
            C::SetBlendFactor(factor) => C::SetBlendFactor(factor),
            C::SetStencilReference(reference) => C::SetStencilReference(reference),
            C::SetDepthBounds { min, max } => C::SetDepthBounds { min, max },
            C::SetDescriptorTable { slot, table } => C::SetDescriptorTable { slot, table },
            C::SetRootConstants { slot, .. } => C::SetRootConstants { slot, values: &[] },
            C::SetRootConstantBuffer { slot, address } => {
                C::SetRootConstantBuffer { slot, address }
            }
            C::SetRootShaderResource { slot, address } => {
                C::SetRootShaderResource { slot, address }
            }
            C::SetRootUnorderedAccess { slot, address } => {
                C::SetRootUnorderedAccess { slot, address }
            }
            C::SetComputePipeline(id) => C::SetComputePipeline(id),
            C::SetComputeRootSignature(id) => C::SetComputeRootSignature(id),
            C::SetComputeDescriptorTable { slot, table } => {
                C::SetComputeDescriptorTable { slot, table }
            }
            C::SetComputeRootConstants { slot, .. } => {
                C::SetComputeRootConstants { slot, values: &[] }
            }
            C::SetComputeRootConstantBuffer { slot, address } => {
                C::SetComputeRootConstantBuffer { slot, address }
            }
            C::SetComputeRootShaderResource { slot, address } => {
                C::SetComputeRootShaderResource { slot, address }
            }
            C::SetComputeRootUnorderedAccess { slot, address } => {
                C::SetComputeRootUnorderedAccess { slot, address }
            }
            C::Draw(draw) => C::Draw(draw),
            C::DrawIndexed(draw) => C::DrawIndexed(draw),
            C::Dispatch(dispatch) => C::Dispatch(dispatch),
            C::DispatchMesh(dispatch) => C::DispatchMesh(dispatch),
            C::ExecuteIndirect {
                signature,
                arguments,
            } => C::ExecuteIndirect {
                signature,
                arguments,
            },
            C::CopyBuffer(copy) => C::CopyBuffer(copy),
            C::CopyResource(copy) => C::CopyResource(copy),
            C::CopyRegion {
                source,
                destination,
            } => C::CopyRegion {
                source,
                destination,
            },
            C::ClearRenderTarget { target, colour } => C::ClearRenderTarget { target, colour },
            C::ClearDepthStencil { target, clear } => C::ClearDepthStencil { target, clear },
            C::Barriers(_) => C::Barriers(&[]),
            C::BeginQuery { heap, index, kind } => C::BeginQuery { heap, index, kind },
            C::EndQuery { heap, index, kind } => C::EndQuery { heap, index, kind },
            C::ResolveQuery {
                heap,
                start,
                count,
                kind,
                destination,
                destination_offset,
            } => C::ResolveQuery {
                heap,
                start,
                count,
                kind,
                destination,
                destination_offset,
            },
            C::Split => C::Split,
            C::Stop(path) => C::Stop(path),
        }
    }
}

fn is_state_slot(left: &Command, right: &Command) -> bool {
    use Command as C;
    match (left, right) {
        (C::SetDescriptorTable { slot: a, .. }, C::SetDescriptorTable { slot: b, .. })
        | (C::SetRootConstants { slot: a, .. }, C::SetRootConstants { slot: b, .. })
        | (C::SetRootConstantBuffer { slot: a, .. }, C::SetRootConstantBuffer { slot: b, .. })
        | (C::SetRootShaderResource { slot: a, .. }, C::SetRootShaderResource { slot: b, .. })
        | (C::SetRootUnorderedAccess { slot: a, .. }, C::SetRootUnorderedAccess { slot: b, .. })
        | (
            C::SetComputeDescriptorTable { slot: a, .. },
            C::SetComputeDescriptorTable { slot: b, .. },
        )
        | (
            C::SetComputeRootConstants { slot: a, .. },
            C::SetComputeRootConstants { slot: b, .. },
        )
        | (
            C::SetComputeRootConstantBuffer { slot: a, .. },
            C::SetComputeRootConstantBuffer { slot: b, .. },
        )
        | (
            C::SetComputeRootShaderResource { slot: a, .. },
            C::SetComputeRootShaderResource { slot: b, .. },
        )
        | (
            C::SetComputeRootUnorderedAccess { slot: a, .. },
            C::SetComputeRootUnorderedAccess { slot: b, .. },
        ) => a == b,
        (C::SetPipeline(_), C::SetPipeline(_))
        | (C::SetPipeline(_), C::SetComputePipeline(_))
        | (C::SetComputePipeline(_), C::SetPipeline(_))
        | (C::SetComputePipeline(_), C::SetComputePipeline(_))
        | (C::SetRootSignature(_), C::SetRootSignature(_))
        | (C::SetRenderTargets { .. }, C::SetRenderTargets { .. })
        | (C::SetViewport(_), C::SetViewport(_))
        | (C::SetScissor(_), C::SetScissor(_))
        | (C::SetTopology(_), C::SetTopology(_))
        | (C::SetVertexBuffers(_), C::SetVertexBuffers(_))
        | (C::SetIndexBuffer(_), C::SetIndexBuffer(_))
        | (C::SetBlendFactor(_), C::SetBlendFactor(_))
        | (C::SetStencilReference(_), C::SetStencilReference(_))
        | (C::SetDepthBounds { .. }, C::SetDepthBounds { .. })
        | (C::SetComputeRootSignature(_), C::SetComputeRootSignature(_)) => true,
        _ => false,
    }
}

mod tag {
    pub const SET_PIPELINE: u8 = 0;
    pub const SET_ROOT_SIGNATURE: u8 = 1;
    pub const SET_RENDER_TARGETS: u8 = 2;
    pub const SET_VIEWPORT: u8 = 3;
    pub const SET_SCISSOR: u8 = 4;
    pub const SET_TOPOLOGY: u8 = 5;
    pub const SET_VERTEX_BUFFERS: u8 = 6;
    pub const SET_INDEX_BUFFER: u8 = 7;
    pub const SET_BLEND_FACTOR: u8 = 8;
    pub const SET_STENCIL_REFERENCE: u8 = 9;
    pub const SET_DEPTH_BOUNDS: u8 = 10;
    pub const SET_DESCRIPTOR_TABLE: u8 = 11;
    pub const SET_ROOT_CONSTANTS: u8 = 12;
    pub const SET_ROOT_SHADER_RESOURCE: u8 = 13;
    pub const SET_ROOT_UNORDERED_ACCESS: u8 = 14;
    pub const SET_COMPUTE_PIPELINE: u8 = 15;
    pub const SET_COMPUTE_ROOT_SIGNATURE: u8 = 16;
    pub const SET_COMPUTE_DESCRIPTOR_TABLE: u8 = 17;
    pub const SET_COMPUTE_ROOT_CONSTANTS: u8 = 18;
    pub const SET_COMPUTE_ROOT_SHADER_RESOURCE: u8 = 19;
    pub const SET_COMPUTE_ROOT_UNORDERED_ACCESS: u8 = 20;
    pub const DRAW: u8 = 21;
    pub const DRAW_INDEXED: u8 = 22;
    pub const DISPATCH: u8 = 23;
    pub const DISPATCH_MESH: u8 = 24;
    pub const EXECUTE_INDIRECT: u8 = 25;
    pub const COPY_BUFFER: u8 = 26;
    pub const COPY_RESOURCE: u8 = 27;
    pub const COPY_REGION: u8 = 28;
    pub const CLEAR_RENDER_TARGET: u8 = 29;
    pub const CLEAR_DEPTH_STENCIL: u8 = 30;
    pub const BEGIN_QUERY: u8 = 31;
    pub const END_QUERY: u8 = 32;
    pub const RESOLVE_QUERY: u8 = 33;
    pub const SPLIT: u8 = 34;
    pub const STOP: u8 = 35;
    pub const SET_ROOT_CONSTANT_BUFFER: u8 = 36;
    pub const SET_COMPUTE_ROOT_CONSTANT_BUFFER: u8 = 37;
    pub const BARRIERS: u8 = 38;
}

impl Command<'_> {
    /// Append this command's encoding to `out`.
    pub fn encode(&self, out: &mut Vec<u8>) {
        use Command as C;
        match self {
            C::SetPipeline(id) => {
                out.push(tag::SET_PIPELINE);
                put_varint(out, id.0);
            }
            C::SetRootSignature(id) => {
                out.push(tag::SET_ROOT_SIGNATURE);
                put_varint(out, id.0);
            }
            C::SetRenderTargets { colours, depth } => {
                out.push(tag::SET_RENDER_TARGETS);
                put_varint(out, colours.len() as u64);
                for colour in *colours {
                    put_target_view(out, colour);
                }
                put_bool(out, depth.is_some());
                if let Some(depth) = depth {
                    put_target_view(out, depth);
                }
            }
            C::SetViewport(viewport) => {
                out.push(tag::SET_VIEWPORT);
                put_f32(out, viewport.x);
                put_f32(out, viewport.y);
                put_f32(out, viewport.width);
                put_f32(out, viewport.height);
                put_f32(out, viewport.min_depth);
                put_f32(out, viewport.max_depth);
            }
            C::SetScissor(scissor) => {
                out.push(tag::SET_SCISSOR);
                put_i32(out, scissor.left);
                put_i32(out, scissor.top);
                put_i32(out, scissor.right);
                put_i32(out, scissor.bottom);
            }
            C::SetTopology(topology) => {
                out.push(tag::SET_TOPOLOGY);
                out.push(topology.code());
                if let Topology::PatchList(size) = topology {
                    out.push(size.get());
                }
            }
            C::SetVertexBuffers(views) => {
                out.push(tag::SET_VERTEX_BUFFERS);
                put_varint(out, views.len() as u64);
                for view in *views {
                    put_varint(out, view.address.0);
                    put_varint(out, view.size);
                    put_varint(out, u64::from(view.stride));
                }
            }
            C::SetIndexBuffer(view) => {
                out.push(tag::SET_INDEX_BUFFER);
                put_bool(out, view.is_some());
                if let Some(view) = view {
                    put_varint(out, view.address.0);
                    put_varint(out, view.size);
                    out.push(view.format.code());
                }
            }
            C::SetBlendFactor(factor) => {
                out.push(tag::SET_BLEND_FACTOR);
                for value in factor {
                    put_f32(out, *value);
                }
            }
            C::SetStencilReference(reference) => {
                out.push(tag::SET_STENCIL_REFERENCE);
                put_varint(out, u64::from(*reference));
            }
            C::SetDepthBounds { min, max } => {
                out.push(tag::SET_DEPTH_BOUNDS);
                put_f32(out, *min);
                put_f32(out, *max);
            }
            C::SetDescriptorTable { slot, table } => {
                out.push(tag::SET_DESCRIPTOR_TABLE);
                put_varint(out, u64::from(*slot));
                put_varint(out, table.0);
            }
            C::SetRootConstants { slot, values } => {
                out.push(tag::SET_ROOT_CONSTANTS);
                put_varint(out, u64::from(*slot));
                put_values(out, values);
            }
            C::SetRootConstantBuffer { slot, address } => {
                out.push(tag::SET_ROOT_CONSTANT_BUFFER);
                put_varint(out, u64::from(*slot));
                put_varint(out, address.0);
            }
            C::SetRootShaderResource { slot, address } => {
                out.push(tag::SET_ROOT_SHADER_RESOURCE);
                put_varint(out, u64::from(*slot));
                put_varint(out, address.0);
            }
            C::SetRootUnorderedAccess { slot, address } => {
                out.push(tag::SET_ROOT_UNORDERED_ACCESS);
                put_varint(out, u64::from(*slot));
                put_varint(out, address.0);
            }
            C::SetComputePipeline(id) => {
                out.push(tag::SET_COMPUTE_PIPELINE);
                put_varint(out, id.0);
            }
            C::SetComputeRootSignature(id) => {
                out.push(tag::SET_COMPUTE_ROOT_SIGNATURE);
                put_varint(out, id.0);
            }
            C::SetComputeDescriptorTable { slot, table } => {
                out.push(tag::SET_COMPUTE_DESCRIPTOR_TABLE);
                put_varint(out, u64::from(*slot));
                put_varint(out, table.0);
            }
            C::SetComputeRootConstants { slot, values } => {
                out.push(tag::SET_COMPUTE_ROOT_CONSTANTS);
                put_varint(out, u64::from(*slot));
                put_values(out, values);
            }
            C::SetComputeRootConstantBuffer { slot, address } => {
                out.push(tag::SET_COMPUTE_ROOT_CONSTANT_BUFFER);
                put_varint(out, u64::from(*slot));
                put_varint(out, address.0);
            }
            C::SetComputeRootShaderResource { slot, address } => {
                out.push(tag::SET_COMPUTE_ROOT_SHADER_RESOURCE);
                put_varint(out, u64::from(*slot));
                put_varint(out, address.0);
            }
            C::SetComputeRootUnorderedAccess { slot, address } => {
                out.push(tag::SET_COMPUTE_ROOT_UNORDERED_ACCESS);
                put_varint(out, u64::from(*slot));
                put_varint(out, address.0);
            }
            C::Draw(draw) => {
                out.push(tag::DRAW);
                put_varint(out, u64::from(draw.vertex_count));
                put_varint(out, u64::from(draw.instance_count));
                put_varint(out, u64::from(draw.first_vertex));
                put_varint(out, u64::from(draw.first_instance));
            }
            C::DrawIndexed(draw) => {
                out.push(tag::DRAW_INDEXED);
                put_varint(out, u64::from(draw.index_count));
                put_varint(out, u64::from(draw.instance_count));
                put_varint(out, u64::from(draw.first_index));
                put_varint(out, u64::from(zigzag(draw.base_vertex)));
                put_varint(out, u64::from(draw.first_instance));
            }
            C::Dispatch(dispatch) | C::DispatchMesh(dispatch) => {
                out.push(if matches!(self, C::Dispatch(_)) {
                    tag::DISPATCH
                } else {
                    tag::DISPATCH_MESH
                });
                put_varint(out, u64::from(dispatch.x));
                put_varint(out, u64::from(dispatch.y));
                put_varint(out, u64::from(dispatch.z));
            }
            C::ExecuteIndirect {
                signature,
                arguments,
            } => {
                out.push(tag::EXECUTE_INDIRECT);
                out.push(signature.code());
                put_varint(out, arguments.0);
            }
            C::CopyBuffer(copy) => {
                out.push(tag::COPY_BUFFER);
                put_varint(out, copy.source.0);
                put_varint(out, copy.source_offset);
                put_varint(out, copy.destination.0);
                put_varint(out, copy.destination_offset);
                put_varint(out, copy.size);
            }
            C::CopyResource(copy) => {
                out.push(tag::COPY_RESOURCE);
                put_varint(out, copy.source.0);
                put_varint(out, copy.destination.0);
            }
            C::CopyRegion {
                source,
                destination,
            } => {
                out.push(tag::COPY_REGION);
                put_texture_copy(out, source);
                put_texture_copy(out, destination);
            }
            C::ClearRenderTarget { target, colour } => {
                out.push(tag::CLEAR_RENDER_TARGET);
                put_target_view(out, target);
                for value in colour {
                    put_f32(out, *value);
                }
            }
            C::ClearDepthStencil { target, clear } => {
                out.push(tag::CLEAR_DEPTH_STENCIL);
                put_target_view(out, target);
                match clear {
                    DepthStencilClear::Depth(depth) => {
                        out.push(0);
                        put_f32(out, *depth);
                    }
                    DepthStencilClear::Stencil(stencil) => {
                        out.push(1);
                        out.push(*stencil);
                    }
                    DepthStencilClear::Both { depth, stencil } => {
                        out.push(2);
                        put_f32(out, *depth);
                        out.push(*stencil);
                    }
                }
            }
            C::Barriers(barriers) => {
                out.push(tag::BARRIERS);
                put_varint(out, barriers.len() as u64);
                for barrier in *barriers {
                    put_barrier(out, barrier);
                }
            }
            C::BeginQuery { heap, index, kind } | C::EndQuery { heap, index, kind } => {
                out.push(if matches!(self, C::BeginQuery { .. }) {
                    tag::BEGIN_QUERY
                } else {
                    tag::END_QUERY
                });
                put_varint(out, heap.0);
                put_varint(out, u64::from(*index));
                out.push(kind.code());
            }
            C::ResolveQuery {
                heap,
                start,
                count,
                kind,
                destination,
                destination_offset,
            } => {
                out.push(tag::RESOLVE_QUERY);
                put_varint(out, heap.0);
                put_varint(out, u64::from(*start));
                put_varint(out, u64::from(*count));
                out.push(kind.code());
                put_varint(out, destination.0);
                put_varint(out, *destination_offset);
            }
            C::Split => out.push(tag::SPLIT),
            C::Stop(path) => {
                out.push(tag::STOP);
                out.push(path.code());
            }
        }
    }
}

fn put_target_view(out: &mut Vec<u8>, view: &TargetView) {
    put_varint(out, view.resource.0);
    put_varint(out, u64::from(view.subresource_lo));
    put_varint(out, u64::from(view.subresource_hi));
    out.push(view.format);
    out.push(view.depth_flags);
}

fn put_values(out: &mut Vec<u8>, values: &[u32]) {
    put_varint(out, values.len() as u64);
    for value in values {
        put_varint(out, u64::from(*value));
    }
}

fn put_scope(out: &mut Vec<u8>, scope: &BarrierScope) {
    put_varint(out, u64::from(scope.sync));
    put_varint(out, u64::from(scope.access));
}

fn put_barrier(out: &mut Vec<u8>, barrier: &Barrier) {
    out.push(barrier.code());
    match barrier {
        Barrier::Global(global) => {
            put_scope(out, &global.before);
            put_scope(out, &global.after);
        }
        Barrier::Texture(texture) => {
            put_varint(out, texture.resource.0);
            let range = &texture.subresources;
            for value in [
                range.first_mip,
                range.mip_count,
                range.first_slice,
                range.slice_count,
                range.first_plane,
                range.plane_count,
            ] {
                put_varint(out, u64::from(value));
            }
            put_scope(out, &texture.before);
            put_scope(out, &texture.after);
            put_varint(out, u64::from(texture.layout_before));
            put_varint(out, u64::from(texture.layout_after));
            put_bool(out, texture.discard);
        }
        Barrier::Buffer(buffer) => {
            put_varint(out, buffer.resource.0);
            put_scope(out, &buffer.before);
            put_scope(out, &buffer.after);
            put_varint(out, buffer.offset);
            put_varint(out, buffer.size);
        }
    }
}

fn put_texture_copy(out: &mut Vec<u8>, copy: &TextureCopy) {
    put_varint(out, copy.resource.0);
    put_varint(out, u64::from(copy.subresource));
    for value in copy.origin {
        put_varint(out, u64::from(value));
    }
    for value in copy.extent {
        put_varint(out, u64::from(value));
    }
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

fn put_bool(out: &mut Vec<u8>, value: bool) {
    out.push(u8::from(value));
}

fn put_f32(out: &mut Vec<u8>, value: f32) {
    out.extend_from_slice(&value.to_bits().to_le_bytes());
}

fn put_i32(out: &mut Vec<u8>, value: i32) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Map a signed value to an unsigned one so -1 takes one byte, not ten.
fn zigzag(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

fn unzigzag(value: u32) -> i32 {
    ((value >> 1) as i32) ^ -((value & 1) as i32)
}

/// The bytes an encoded list starts with, before its format version.
///
/// The first format (version 1, P12) had no header: a list started with its command count, and
/// then a command tag below 0x40. No list of that format starts with these bytes, so one is
/// refused, never misread.
pub const HEADER: [u8; 4] = *b"PCMD";

/// The format version this crate writes and the only one it reads. Version 2 added the header,
/// views in targets and clears, root constant buffers and barriers (P36).
pub const FORMAT_VERSION: u64 = 2;

fn put_header(out: &mut Vec<u8>, count: usize) {
    out.extend_from_slice(&HEADER);
    put_varint(out, FORMAT_VERSION);
    put_varint(out, count as u64);
}

/// Encode a whole list, in order.
pub fn encode(commands: &[Command<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_into(commands, &mut out);
    out
}

/// Encode a whole list, in order, to an empty `out`: the header, the format version, the
/// command count, then the commands.
pub fn encode_into(commands: &[Command<'_>], out: &mut Vec<u8>) {
    put_header(out, commands.len());
    for command in commands {
        command.encode(out);
    }
}

/// Where a list a command carries sits in its [`CommandList`] buffer.
#[derive(Clone, Copy, Debug, Default)]
struct Span {
    start: usize,
    len: usize,
}

impl Span {
    fn range(self) -> Range<usize> {
        self.start..self.start + self.len
    }
}

/// A command as a [`CommandList`] keeps it: with its list left empty, and where the list is.
#[derive(Clone, Copy, Debug)]
struct Stored {
    command: Command<'static>,
    list: Span,
}

/// The capacity of each of a [`CommandList`]'s buffers, for the steady-frame test.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capacity {
    pub commands: usize,
    pub views: usize,
    pub vertex_buffers: usize,
    pub values: usize,
    pub barriers: usize,
}

/// Commands and the lists they carry, owned and in order.
///
/// [`CommandList::clear`] keeps every buffer's capacity, so a list reused frame after frame
/// stops allocating once it has held its largest frame. Two lists are equal when they hold
/// equal commands, wherever their lists sit in the buffers.
#[derive(Clone, Default)]
pub struct CommandList {
    commands: Vec<Stored>,
    views: Vec<TargetView>,
    vertex_buffers: Vec<VertexBufferView>,
    values: Vec<u32>,
    barriers: Vec<Barrier>,
}

fn keep<T: Copy>(buffer: &mut Vec<T>, items: &[T]) -> Span {
    let start = buffer.len();
    buffer.extend_from_slice(items);
    Span {
        start,
        len: items.len(),
    }
}

impl CommandList {
    /// An empty list.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a command and a copy of the list it carries.
    pub fn push(&mut self, command: Command<'_>) {
        let list = match command {
            Command::SetRenderTargets { colours, .. } => keep(&mut self.views, colours),
            Command::SetVertexBuffers(views) => keep(&mut self.vertex_buffers, views),
            Command::SetRootConstants { values, .. }
            | Command::SetComputeRootConstants { values, .. } => keep(&mut self.values, values),
            Command::Barriers(barriers) => keep(&mut self.barriers, barriers),
            _ => Span::default(),
        };
        self.commands.push(Stored {
            command: command.without_list(),
            list,
        });
    }

    /// Append the command at `index` again, sharing its list. Does nothing when there is no
    /// command at `index`.
    pub(crate) fn repeat(&mut self, index: usize) {
        if let Some(stored) = self.commands.get(index).copied() {
            self.commands.push(stored);
        }
    }

    /// The number of commands.
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    /// True when the list holds no command.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }

    /// The command at `index`.
    pub fn get(&self, index: usize) -> Option<Command<'_>> {
        self.commands.get(index).map(|stored| self.load(stored))
    }

    /// The commands, in order.
    pub fn iter(&self) -> impl DoubleEndedIterator<Item = Command<'_>> + ExactSizeIterator {
        self.commands.iter().map(|stored| self.load(stored))
    }

    /// Forget every command, keeping every buffer's capacity.
    pub fn clear(&mut self) {
        self.commands.clear();
        self.views.clear();
        self.vertex_buffers.clear();
        self.values.clear();
        self.barriers.clear();
    }

    /// The capacity of each buffer.
    pub fn capacity(&self) -> Capacity {
        Capacity {
            commands: self.commands.capacity(),
            views: self.views.capacity(),
            vertex_buffers: self.vertex_buffers.capacity(),
            values: self.values.capacity(),
            barriers: self.barriers.capacity(),
        }
    }

    /// This list's encoding.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    /// Write this list's encoding to an empty `out`, as [`encode_into`] does.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        put_header(out, self.len());
        for command in self.iter() {
            command.encode(out);
        }
    }

    fn load(&self, stored: &Stored) -> Command<'_> {
        let list = stored.list.range();
        match stored.command {
            Command::SetRenderTargets { depth, .. } => Command::SetRenderTargets {
                colours: self.views.get(list).unwrap_or_default(),
                depth,
            },
            Command::SetVertexBuffers(_) => {
                Command::SetVertexBuffers(self.vertex_buffers.get(list).unwrap_or_default())
            }
            Command::SetRootConstants { slot, .. } => Command::SetRootConstants {
                slot,
                values: self.values.get(list).unwrap_or_default(),
            },
            Command::SetComputeRootConstants { slot, .. } => Command::SetComputeRootConstants {
                slot,
                values: self.values.get(list).unwrap_or_default(),
            },
            Command::Barriers(_) => Command::Barriers(self.barriers.get(list).unwrap_or_default()),
            other => other,
        }
    }
}

impl fmt::Debug for CommandList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl PartialEq for CommandList {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<'a> FromIterator<Command<'a>> for CommandList {
    fn from_iter<I: IntoIterator<Item = Command<'a>>>(commands: I) -> Self {
        let mut list = Self::new();
        for command in commands {
            list.push(command);
        }
        list
    }
}

/// The reason a byte stream is not a command list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeErrorKind {
    /// The stream does not start with [`HEADER`]: it is a list of the first format, which had
    /// no header, or not a command list at all.
    NoHeader,
    /// The stream's format version is not [`FORMAT_VERSION`].
    Version(u64),
    /// The stream ends in the middle of a command or a field.
    Truncated,
    /// The byte is not a command tag.
    UnknownTag(u8),
    /// The byte is not a code of the named enum.
    UnknownCode(&'static str),
    /// A count is larger than the bytes left can hold.
    CountTooLarge,
    /// A variable-length integer does not fit in 64 bits.
    VarintOverflow,
    /// A variable-length integer has a redundant trailing byte.
    NonCanonicalVarint,
    /// A field does not fit in its type.
    ValueOutOfRange,
    /// Bytes remain after the number of commands the stream declares.
    TrailingBytes,
}

/// A byte stream that is not a command list, and where reading stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub offset: usize,
    pub kind: DecodeErrorKind,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            DecodeErrorKind::NoHeader => {
                write!(
                    f,
                    "no command-list header at offset {:#x}: an older format, or not a list",
                    self.offset
                )
            }
            DecodeErrorKind::Version(version) => {
                write!(
                    f,
                    "command-list format version {version} at offset {:#x}; this reads version \
                     {FORMAT_VERSION}",
                    self.offset
                )
            }
            DecodeErrorKind::Truncated => {
                write!(f, "the command stream ends at offset {:#x}", self.offset)
            }
            DecodeErrorKind::UnknownTag(tag) => {
                write!(f, "unknown command tag {tag} at offset {:#x}", self.offset)
            }
            DecodeErrorKind::UnknownCode(name) => {
                write!(f, "unknown {name} code at offset {:#x}", self.offset)
            }
            DecodeErrorKind::CountTooLarge => {
                write!(f, "a count is too large at offset {:#x}", self.offset)
            }
            DecodeErrorKind::VarintOverflow => {
                write!(
                    f,
                    "a variable-length integer overflows at offset {:#x}",
                    self.offset
                )
            }
            DecodeErrorKind::NonCanonicalVarint => {
                write!(
                    f,
                    "a variable-length integer is not minimal at offset {:#x}",
                    self.offset
                )
            }
            DecodeErrorKind::ValueOutOfRange => {
                write!(f, "a field is out of range at offset {:#x}", self.offset)
            }
            DecodeErrorKind::TrailingBytes => {
                write!(
                    f,
                    "bytes remain after the list at offset {:#x}",
                    self.offset
                )
            }
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decode a whole list. The stream starts with [`HEADER`], [`FORMAT_VERSION`] and its command
/// count. A stream without the header or of another version is refused before any command is
/// read. Fewer commands than the count is an error, and so is a trailing byte.
pub fn decode(bytes: &[u8]) -> Result<CommandList, DecodeError> {
    let mut decoder = Decoder::new(bytes);
    if !bytes.starts_with(&HEADER) {
        return Err(decoder.error(DecodeErrorKind::NoHeader));
    }
    decoder.at = HEADER.len();
    let version_at = decoder.at;
    let version = decoder.varint()?;
    if version != FORMAT_VERSION {
        return Err(decoder.error_at(version_at, DecodeErrorKind::Version(version)));
    }
    let count = decoder.count()?;
    let mut list = CommandList::new();
    for _ in 0..count {
        decoder.command(&mut list)?;
    }
    if !decoder.is_done() {
        return Err(decoder.error(DecodeErrorKind::TrailingBytes));
    }
    Ok(list)
}

struct Decoder<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn is_done(&self) -> bool {
        self.at == self.bytes.len()
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    fn error(&self, kind: DecodeErrorKind) -> DecodeError {
        self.error_at(self.at, kind)
    }

    fn error_at(&self, offset: usize, kind: DecodeErrorKind) -> DecodeError {
        DecodeError { offset, kind }
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        let byte = *self
            .bytes
            .get(self.at)
            .ok_or_else(|| self.error(DecodeErrorKind::Truncated))?;
        self.at += 1;
        Ok(byte)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let start = self.at;
        let end = start
            .checked_add(N)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| self.error(DecodeErrorKind::Truncated))?;
        let bytes: [u8; N] = self.bytes[start..end]
            .try_into()
            .map_err(|_| self.error(DecodeErrorKind::Truncated))?;
        self.at = end;
        Ok(bytes)
    }

    fn bool(&mut self) -> Result<bool, DecodeError> {
        let at = self.at;
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(self.error_at(at, DecodeErrorKind::UnknownCode("boolean"))),
        }
    }

    fn varint(&mut self) -> Result<u64, DecodeError> {
        let start = self.at;
        let mut value = 0u64;
        for index in 0..10 {
            let byte = self.u8()?;
            let low = u64::from(byte & 0x7f);
            if index == 9 && low > 1 {
                return Err(self.error_at(start, DecodeErrorKind::VarintOverflow));
            }
            value |= low << (index * 7);
            if byte & 0x80 == 0 {
                if index > 0 && low == 0 {
                    return Err(self.error_at(start, DecodeErrorKind::NonCanonicalVarint));
                }
                return Ok(value);
            }
        }
        Err(self.error_at(start, DecodeErrorKind::VarintOverflow))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        let start = self.at;
        let value = self.varint()?;
        u32::try_from(value).map_err(|_| self.error_at(start, DecodeErrorKind::ValueOutOfRange))
    }

    fn f32(&mut self) -> Result<f32, DecodeError> {
        Ok(f32::from_bits(u32::from_le_bytes(self.fixed()?)))
    }

    fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.fixed()?))
    }

    /// A count whose elements take at least one byte each, so a hostile count cannot ask
    /// for more memory than the stream itself holds.
    fn count(&mut self) -> Result<usize, DecodeError> {
        let count = self.varint()?;
        let count =
            usize::try_from(count).map_err(|_| self.error(DecodeErrorKind::CountTooLarge))?;
        if count > self.remaining() {
            return Err(self.error(DecodeErrorKind::CountTooLarge));
        }
        Ok(count)
    }

    /// Read one command into `list`, with the list it carries.
    fn command(&mut self, list: &mut CommandList) -> Result<(), DecodeError> {
        let tag_at = self.at;
        let tag = self.u8()?;
        let mut span = Span::default();
        let command = match tag {
            tag::SET_PIPELINE => Command::SetPipeline(PipelineId(self.varint()?)),
            tag::SET_ROOT_SIGNATURE => Command::SetRootSignature(RootSignatureId(self.varint()?)),
            tag::SET_RENDER_TARGETS => {
                let count = self.count()?;
                span = Span {
                    start: list.views.len(),
                    len: count,
                };
                for _ in 0..count {
                    let view = self.target_view()?;
                    list.views.push(view);
                }
                let depth = if self.bool()? {
                    Some(self.target_view()?)
                } else {
                    None
                };
                Command::SetRenderTargets {
                    colours: &[],
                    depth,
                }
            }
            tag::SET_VIEWPORT => Command::SetViewport(Viewport {
                x: self.f32()?,
                y: self.f32()?,
                width: self.f32()?,
                height: self.f32()?,
                min_depth: self.f32()?,
                max_depth: self.f32()?,
            }),
            tag::SET_SCISSOR => Command::SetScissor(Scissor {
                left: self.i32()?,
                top: self.i32()?,
                right: self.i32()?,
                bottom: self.i32()?,
            }),
            tag::SET_TOPOLOGY => {
                let code_at = self.at;
                let code = self.u8()?;
                let topology = Topology::from_code(code).ok_or_else(|| {
                    self.error_at(code_at, DecodeErrorKind::UnknownCode("topology"))
                })?;
                match topology {
                    Topology::PatchList(_) => {
                        let size_at = self.at;
                        let size = PatchSize::new(self.u8()?).ok_or_else(|| {
                            self.error_at(size_at, DecodeErrorKind::UnknownCode("patch size"))
                        })?;
                        Command::SetTopology(Topology::PatchList(size))
                    }
                    topology => Command::SetTopology(topology),
                }
            }
            tag::SET_VERTEX_BUFFERS => {
                let count = self.count()?;
                span = Span {
                    start: list.vertex_buffers.len(),
                    len: count,
                };
                for _ in 0..count {
                    let view = VertexBufferView {
                        address: GameAddress(self.varint()?),
                        size: self.varint()?,
                        stride: self.u32()?,
                    };
                    list.vertex_buffers.push(view);
                }
                Command::SetVertexBuffers(&[])
            }
            tag::SET_INDEX_BUFFER => {
                let view = if self.bool()? {
                    let address = GameAddress(self.varint()?);
                    let size = self.varint()?;
                    let format_at = self.at;
                    let format = IndexFormat::from_code(self.u8()?).ok_or_else(|| {
                        self.error_at(format_at, DecodeErrorKind::UnknownCode("index format"))
                    })?;
                    Some(IndexBufferView {
                        address,
                        size,
                        format,
                    })
                } else {
                    None
                };
                Command::SetIndexBuffer(view)
            }
            tag::SET_BLEND_FACTOR => {
                Command::SetBlendFactor([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
            }
            tag::SET_STENCIL_REFERENCE => Command::SetStencilReference(self.u32()?),
            tag::SET_DEPTH_BOUNDS => Command::SetDepthBounds {
                min: self.f32()?,
                max: self.f32()?,
            },
            tag::SET_DESCRIPTOR_TABLE => Command::SetDescriptorTable {
                slot: self.u32()?,
                table: DescriptorTableId(self.varint()?),
            },
            tag::SET_ROOT_CONSTANTS => {
                let slot = self.u32()?;
                span = self.values(list)?;
                Command::SetRootConstants { slot, values: &[] }
            }
            tag::SET_ROOT_CONSTANT_BUFFER => Command::SetRootConstantBuffer {
                slot: self.u32()?,
                address: GameAddress(self.varint()?),
            },
            tag::SET_ROOT_SHADER_RESOURCE => Command::SetRootShaderResource {
                slot: self.u32()?,
                address: GameAddress(self.varint()?),
            },
            tag::SET_ROOT_UNORDERED_ACCESS => Command::SetRootUnorderedAccess {
                slot: self.u32()?,
                address: GameAddress(self.varint()?),
            },
            tag::SET_COMPUTE_PIPELINE => Command::SetComputePipeline(PipelineId(self.varint()?)),
            tag::SET_COMPUTE_ROOT_SIGNATURE => {
                Command::SetComputeRootSignature(RootSignatureId(self.varint()?))
            }
            tag::SET_COMPUTE_DESCRIPTOR_TABLE => Command::SetComputeDescriptorTable {
                slot: self.u32()?,
                table: DescriptorTableId(self.varint()?),
            },
            tag::SET_COMPUTE_ROOT_CONSTANTS => {
                let slot = self.u32()?;
                span = self.values(list)?;
                Command::SetComputeRootConstants { slot, values: &[] }
            }
            tag::SET_COMPUTE_ROOT_CONSTANT_BUFFER => Command::SetComputeRootConstantBuffer {
                slot: self.u32()?,
                address: GameAddress(self.varint()?),
            },
            tag::SET_COMPUTE_ROOT_SHADER_RESOURCE => Command::SetComputeRootShaderResource {
                slot: self.u32()?,
                address: GameAddress(self.varint()?),
            },
            tag::SET_COMPUTE_ROOT_UNORDERED_ACCESS => Command::SetComputeRootUnorderedAccess {
                slot: self.u32()?,
                address: GameAddress(self.varint()?),
            },
            tag::DRAW => Command::Draw(DrawArguments {
                vertex_count: self.u32()?,
                instance_count: self.u32()?,
                first_vertex: self.u32()?,
                first_instance: self.u32()?,
            }),
            tag::DRAW_INDEXED => Command::DrawIndexed(DrawIndexedArguments {
                index_count: self.u32()?,
                instance_count: self.u32()?,
                first_index: self.u32()?,
                base_vertex: unzigzag(self.u32()?),
                first_instance: self.u32()?,
            }),
            tag::DISPATCH => Command::Dispatch(self.dispatch()?),
            tag::DISPATCH_MESH => Command::DispatchMesh(self.dispatch()?),
            tag::EXECUTE_INDIRECT => {
                let signature_at = self.at;
                let signature = IndirectSignature::from_code(self.u8()?).ok_or_else(|| {
                    self.error_at(
                        signature_at,
                        DecodeErrorKind::UnknownCode("indirect signature"),
                    )
                })?;
                Command::ExecuteIndirect {
                    signature,
                    arguments: GameAddress(self.varint()?),
                }
            }
            tag::COPY_BUFFER => Command::CopyBuffer(BufferCopy {
                source: GameAddress(self.varint()?),
                source_offset: self.varint()?,
                destination: GameAddress(self.varint()?),
                destination_offset: self.varint()?,
                size: self.varint()?,
            }),
            tag::COPY_RESOURCE => Command::CopyResource(ResourceCopy {
                source: ResourceId(self.varint()?),
                destination: ResourceId(self.varint()?),
            }),
            tag::COPY_REGION => Command::CopyRegion {
                source: self.texture_copy()?,
                destination: self.texture_copy()?,
            },
            tag::CLEAR_RENDER_TARGET => Command::ClearRenderTarget {
                target: self.target_view()?,
                colour: [self.f32()?, self.f32()?, self.f32()?, self.f32()?],
            },
            tag::CLEAR_DEPTH_STENCIL => {
                let target = self.target_view()?;
                let kind_at = self.at;
                let clear = match self.u8()? {
                    0 => DepthStencilClear::Depth(self.f32()?),
                    1 => DepthStencilClear::Stencil(self.u8()?),
                    2 => DepthStencilClear::Both {
                        depth: self.f32()?,
                        stencil: self.u8()?,
                    },
                    _ => {
                        return Err(self.error_at(
                            kind_at,
                            DecodeErrorKind::UnknownCode("depth/stencil clear"),
                        ));
                    }
                };
                Command::ClearDepthStencil { target, clear }
            }
            tag::BARRIERS => {
                let count = self.count()?;
                span = Span {
                    start: list.barriers.len(),
                    len: count,
                };
                for _ in 0..count {
                    let barrier = self.barrier()?;
                    list.barriers.push(barrier);
                }
                Command::Barriers(&[])
            }
            tag::BEGIN_QUERY => {
                let heap = ResourceId(self.varint()?);
                let index = self.u32()?;
                let kind_at = self.at;
                let kind = QueryKind::from_code(self.u8()?).ok_or_else(|| {
                    self.error_at(kind_at, DecodeErrorKind::UnknownCode("query kind"))
                })?;
                Command::BeginQuery { heap, index, kind }
            }
            tag::END_QUERY => {
                let heap = ResourceId(self.varint()?);
                let index = self.u32()?;
                let kind_at = self.at;
                let kind = QueryKind::from_code(self.u8()?).ok_or_else(|| {
                    self.error_at(kind_at, DecodeErrorKind::UnknownCode("query kind"))
                })?;
                Command::EndQuery { heap, index, kind }
            }
            tag::RESOLVE_QUERY => {
                let heap = ResourceId(self.varint()?);
                let start = self.u32()?;
                let count = self.u32()?;
                let kind_at = self.at;
                let kind = QueryKind::from_code(self.u8()?).ok_or_else(|| {
                    self.error_at(kind_at, DecodeErrorKind::UnknownCode("query kind"))
                })?;
                Command::ResolveQuery {
                    heap,
                    start,
                    count,
                    kind,
                    destination: ResourceId(self.varint()?),
                    destination_offset: self.varint()?,
                }
            }
            tag::SPLIT => Command::Split,
            tag::STOP => {
                let path_at = self.at;
                let path = RecordingPath::from_code(self.u8()?).ok_or_else(|| {
                    self.error_at(path_at, DecodeErrorKind::UnknownCode("recording path"))
                })?;
                Command::Stop(path)
            }
            other => {
                return Err(self.error_at(tag_at, DecodeErrorKind::UnknownTag(other)));
            }
        };
        list.commands.push(Stored {
            command,
            list: span,
        });
        Ok(())
    }

    fn values(&mut self, list: &mut CommandList) -> Result<Span, DecodeError> {
        let count = self.count()?;
        let span = Span {
            start: list.values.len(),
            len: count,
        };
        for _ in 0..count {
            let value = self.u32()?;
            list.values.push(value);
        }
        Ok(span)
    }

    fn target_view(&mut self) -> Result<TargetView, DecodeError> {
        let resource = ResourceId(self.varint()?);
        let subresource_lo = self.u32()?;
        let hi_at = self.at;
        let subresource_hi = u16::try_from(self.varint()?)
            .map_err(|_| self.error_at(hi_at, DecodeErrorKind::ValueOutOfRange))?;
        Ok(TargetView {
            resource,
            subresource_lo,
            subresource_hi,
            format: self.u8()?,
            depth_flags: self.u8()?,
        })
    }

    fn scope(&mut self) -> Result<BarrierScope, DecodeError> {
        Ok(BarrierScope {
            sync: self.u32()?,
            access: self.u32()?,
        })
    }

    fn barrier(&mut self) -> Result<Barrier, DecodeError> {
        let kind_at = self.at;
        Ok(match self.u8()? {
            0 => Barrier::Global(GlobalBarrier {
                before: self.scope()?,
                after: self.scope()?,
            }),
            1 => Barrier::Texture(TextureBarrier {
                resource: ResourceId(self.varint()?),
                subresources: SubresourceRange {
                    first_mip: self.u32()?,
                    mip_count: self.u32()?,
                    first_slice: self.u32()?,
                    slice_count: self.u32()?,
                    first_plane: self.u32()?,
                    plane_count: self.u32()?,
                },
                before: self.scope()?,
                after: self.scope()?,
                layout_before: self.u32()?,
                layout_after: self.u32()?,
                discard: self.bool()?,
            }),
            2 => Barrier::Buffer(BufferBarrier {
                resource: ResourceId(self.varint()?),
                before: self.scope()?,
                after: self.scope()?,
                offset: self.varint()?,
                size: self.varint()?,
            }),
            _ => return Err(self.error_at(kind_at, DecodeErrorKind::UnknownCode("barrier kind"))),
        })
    }

    fn dispatch(&mut self) -> Result<DispatchArguments, DecodeError> {
        Ok(DispatchArguments {
            x: self.u32()?,
            y: self.u32()?,
            z: self.u32()?,
        })
    }

    fn texture_copy(&mut self) -> Result<TextureCopy, DecodeError> {
        let resource = ResourceId(self.varint()?);
        let subresource = self.u32()?;
        let origin = [self.u32()?, self.u32()?, self.u32()?];
        let extent = [self.u32()?, self.u32()?, self.u32()?];
        Ok(TextureCopy {
            resource,
            subresource,
            origin,
            extent,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bytes before the command count: the header and the one-byte version.
    const PREFIX: usize = HEADER.len() + 1;

    /// A stream of the current format: the header, the version, then `body`.
    fn stream(body: &[u8]) -> Vec<u8> {
        let mut bytes = HEADER.to_vec();
        put_varint(&mut bytes, FORMAT_VERSION);
        bytes.extend_from_slice(body);
        bytes
    }

    const fn view(resource: u64, subresource_lo: u32) -> TargetView {
        TargetView {
            resource: ResourceId(resource),
            subresource_lo,
            subresource_hi: 0,
            format: 0x1c,
            depth_flags: 0,
        }
    }

    static COLOURS: [TargetView; 2] = [
        view(3, 0),
        TargetView {
            resource: ResourceId(0x1_0000_0000),
            subresource_lo: 0x0002_0001,
            subresource_hi: 0xffff,
            format: 0x57,
            depth_flags: 0,
        },
    ];

    static VERTEX_BUFFERS: [VertexBufferView; 2] = [
        VertexBufferView {
            address: GameAddress(0x10_0000),
            size: 0x2000,
            stride: 32,
        },
        VertexBufferView {
            address: GameAddress(0x10_2000),
            size: 0x1000,
            stride: 16,
        },
    ];

    static GRAPHICS_VALUES: [u32; 3] = [1, 2, 0xdead_beef];
    static COMPUTE_VALUES: [u32; 3] = [7, 8, 9];

    const SCOPE: BarrierScope = BarrierScope {
        sync: 0x40,
        access: 0x8,
    };

    static BARRIERS: [Barrier; 3] = [
        Barrier::Global(GlobalBarrier {
            before: SCOPE,
            after: BarrierScope {
                sync: 0x80,
                access: 0x8000_0000,
            },
        }),
        Barrier::Texture(TextureBarrier {
            resource: ResourceId(17),
            subresources: SubresourceRange {
                first_mip: 2,
                mip_count: 1,
                first_slice: 0,
                slice_count: 6,
                first_plane: 0,
                plane_count: 1,
            },
            before: SCOPE,
            after: SCOPE,
            layout_before: 0xffff_ffff,
            layout_after: 2,
            discard: true,
        }),
        Barrier::Buffer(BufferBarrier {
            resource: ResourceId(18),
            before: SCOPE,
            after: SCOPE,
            offset: 0,
            size: u64::MAX,
        }),
    ];

    fn every_command() -> Vec<Command<'static>> {
        vec![
            Command::SetPipeline(PipelineId(1)),
            Command::SetRootSignature(RootSignatureId(2)),
            Command::SetRenderTargets {
                colours: &COLOURS,
                depth: Some(view(4, 0x0001_0000)),
            },
            Command::SetRenderTargets {
                colours: &[],
                depth: None,
            },
            Command::SetViewport(Viewport {
                x: -1.5,
                y: 2.25,
                width: 1920.0,
                height: 1080.0,
                min_depth: 0.0,
                max_depth: 1.0,
            }),
            Command::SetScissor(Scissor {
                left: -8,
                top: 0,
                right: 1920,
                bottom: 1080,
            }),
            Command::SetTopology(Topology::TriangleStrip),
            Command::SetTopology(Topology::PatchList(PatchSize::new(3).unwrap())),
            Command::SetVertexBuffers(&VERTEX_BUFFERS),
            Command::SetVertexBuffers(&[]),
            Command::SetIndexBuffer(None),
            Command::SetIndexBuffer(Some(IndexBufferView {
                address: GameAddress(0x20_0000),
                size: 0x3000,
                format: IndexFormat::U32,
            })),
            Command::SetBlendFactor([0.0, -0.0, 0.5, 1.0]),
            Command::SetStencilReference(0x1234_5678),
            Command::SetDepthBounds { min: 0.1, max: 0.9 },
            Command::SetDescriptorTable {
                slot: 0,
                table: DescriptorTableId(0x7000),
            },
            Command::SetRootConstants {
                slot: 2,
                values: &GRAPHICS_VALUES,
            },
            Command::SetRootConstantBuffer {
                slot: 5,
                address: GameAddress(0x28_0000),
            },
            Command::SetRootShaderResource {
                slot: 3,
                address: GameAddress(0x30_0000),
            },
            Command::SetRootUnorderedAccess {
                slot: 4,
                address: GameAddress(0x40_0000),
            },
            Command::SetComputePipeline(PipelineId(5)),
            Command::SetComputeRootSignature(RootSignatureId(6)),
            Command::SetComputeDescriptorTable {
                slot: 1,
                table: DescriptorTableId(0x8000),
            },
            Command::SetComputeRootConstants {
                slot: 2,
                values: &COMPUTE_VALUES,
            },
            Command::SetComputeRootConstantBuffer {
                slot: 6,
                address: GameAddress(0x48_0000),
            },
            Command::SetComputeRootShaderResource {
                slot: 3,
                address: GameAddress(0x50_0000),
            },
            Command::SetComputeRootUnorderedAccess {
                slot: 4,
                address: GameAddress(0x60_0000),
            },
            Command::Draw(DrawArguments {
                vertex_count: 3,
                instance_count: 1,
                first_vertex: 12,
                first_instance: 0,
            }),
            Command::DrawIndexed(DrawIndexedArguments {
                index_count: 36,
                instance_count: 2,
                first_index: 0,
                base_vertex: -4,
                first_instance: 1,
            }),
            Command::Dispatch(DispatchArguments { x: 8, y: 4, z: 1 }),
            Command::DispatchMesh(DispatchArguments { x: 64, y: 2, z: 1 }),
            Command::ExecuteIndirect {
                signature: IndirectSignature::DrawIndexed,
                arguments: GameAddress(0x70_0000),
            },
            Command::CopyBuffer(BufferCopy {
                source: GameAddress(0x80_0000),
                source_offset: 16,
                destination: GameAddress(0x90_0000),
                destination_offset: 32,
                size: 4096,
            }),
            Command::CopyResource(ResourceCopy {
                source: ResourceId(7),
                destination: ResourceId(8),
            }),
            Command::CopyRegion {
                source: TextureCopy {
                    resource: ResourceId(9),
                    subresource: 1,
                    origin: [0, 0, 0],
                    extent: [1920, 1080, 1],
                },
                destination: TextureCopy {
                    resource: ResourceId(10),
                    subresource: 2,
                    origin: [4, 8, 0],
                    extent: [1916, 1072, 1],
                },
            },
            Command::ClearRenderTarget {
                target: view(11, 2),
                colour: [0.0, 0.25, 0.5, 1.0],
            },
            Command::ClearDepthStencil {
                target: view(12, 0),
                clear: DepthStencilClear::Both {
                    depth: 1.0,
                    stencil: 0,
                },
            },
            Command::ClearDepthStencil {
                target: TargetView {
                    depth_flags: 0x3,
                    ..view(15, 0)
                },
                clear: DepthStencilClear::Depth(0.5),
            },
            Command::ClearDepthStencil {
                target: view(16, 1),
                clear: DepthStencilClear::Stencil(3),
            },
            Command::Barriers(&BARRIERS),
            Command::Barriers(&[]),
            Command::BeginQuery {
                heap: ResourceId(13),
                index: 0,
                kind: QueryKind::Occlusion,
            },
            Command::EndQuery {
                heap: ResourceId(13),
                index: 0,
                kind: QueryKind::Occlusion,
            },
            Command::ResolveQuery {
                heap: ResourceId(13),
                start: 0,
                count: 2,
                kind: QueryKind::Occlusion,
                destination: ResourceId(14),
                destination_offset: 64,
            },
            Command::Split,
            Command::Stop(RecordingPath::PendingBarriers),
        ]
    }

    #[test]
    fn a_list_round_trips_through_its_bytes_in_the_same_order() {
        let commands = every_command();
        let encoded = encode(&commands);
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded.iter().collect::<Vec<_>>(), commands);
        assert_eq!(decoded.encode(), encoded);

        let pushed: CommandList = commands.iter().copied().collect();
        assert_eq!(pushed, decoded);
        assert_eq!(pushed.encode(), encoded);
    }

    #[test]
    fn every_command_kind_is_in_the_round_trip() {
        let mut tags: Vec<u8> = every_command()
            .iter()
            .map(|command| {
                let mut bytes = Vec::new();
                command.encode(&mut bytes);
                bytes[0]
            })
            .collect();
        tags.sort_unstable();
        tags.dedup();
        assert_eq!(tags, (0..=tag::BARRIERS).collect::<Vec<_>>());
    }

    #[test]
    fn float_bits_survive_a_round_trip_even_when_a_value_is_not_equal_to_itself() {
        let commands = [
            Command::SetViewport(Viewport {
                x: f32::NAN,
                y: f32::INFINITY,
                width: f32::NEG_INFINITY,
                height: -0.0,
                min_depth: f32::MIN_POSITIVE,
                max_depth: f32::MAX,
            }),
            Command::ClearRenderTarget {
                target: view(1, 0),
                colour: [f32::NAN, -0.0, f32::MIN, f32::MAX],
            },
        ];
        let encoded = encode(&commands);
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded.encode(), encoded);
    }

    #[test]
    fn small_values_take_a_few_bytes() {
        let commands: Vec<_> = (0..64)
            .map(|id| Command::SetPipeline(PipelineId(id)))
            .collect();
        let encoded = encode(&commands);
        // The header and version, one count byte, then one tag and one varint byte while the
        // id is below 128.
        assert_eq!(encoded.len(), PREFIX + 129);
    }

    #[test]
    fn views_that_differ_only_by_level_or_layer_are_different_commands() {
        let level_0 = view(3, 0);
        let level_2 = view(3, 2);
        let layer_1 = TargetView {
            subresource_hi: 1,
            ..level_0
        };
        for other in [level_2, layer_1] {
            assert_ne!(
                Command::SetRenderTargets {
                    colours: &[level_0],
                    depth: None,
                },
                Command::SetRenderTargets {
                    colours: &[other],
                    depth: None,
                }
            );
            assert_ne!(
                Command::ClearRenderTarget {
                    target: level_0,
                    colour: [0.0; 4],
                },
                Command::ClearRenderTarget {
                    target: other,
                    colour: [0.0; 4],
                }
            );
            let encoded = encode(&[Command::SetRenderTargets {
                colours: &[],
                depth: Some(other),
            }]);
            assert_eq!(
                decode(&encoded).unwrap().get(0),
                Some(Command::SetRenderTargets {
                    colours: &[],
                    depth: Some(other),
                })
            );
        }
    }

    #[test]
    fn an_older_list_is_refused_not_misread() {
        // A list of the first format starts with its command count, then a tag below 0x40;
        // the header's first byte is a whole count and its second is no such tag.
        assert!(HEADER[0] < 0x80 && HEADER[1] >= 0x40);
        for count in 0..=u8::MAX {
            for tag in 0..0x40 {
                assert_eq!(
                    decode(&[count, tag, 0, 0]),
                    Err(DecodeError {
                        offset: 0,
                        kind: DecodeErrorKind::NoHeader,
                    })
                );
            }
        }
        // The first format's empty list, and its list of one split.
        for old in [&[0][..], &[1, tag::SPLIT][..]] {
            assert_eq!(
                decode(old),
                Err(DecodeError {
                    offset: 0,
                    kind: DecodeErrorKind::NoHeader,
                })
            );
        }

        let current = encode(&[Command::Split]);
        assert_eq!(decode(&current).unwrap().get(0), Some(Command::Split));
        for version in [1, FORMAT_VERSION + 1] {
            let mut other = HEADER.to_vec();
            put_varint(&mut other, version);
            other.extend_from_slice(&current[PREFIX..]);
            assert_eq!(
                decode(&other),
                Err(DecodeError {
                    offset: HEADER.len(),
                    kind: DecodeErrorKind::Version(version),
                })
            );
        }
    }

    #[test]
    fn a_stream_that_stops_in_the_middle_is_an_error() {
        let encoded = encode(&every_command());
        let first = Command::SetRenderTargets {
            colours: &[view(1, 0)],
            depth: None,
        };
        let first_bytes = encode(std::slice::from_ref(&first));
        assert!(decode(&stream(&[0])).unwrap().is_empty());
        assert_eq!(
            decode(&[]),
            Err(DecodeError {
                offset: 0,
                kind: DecodeErrorKind::NoHeader,
            })
        );
        assert_eq!(
            decode(&HEADER),
            Err(DecodeError {
                offset: HEADER.len(),
                kind: DecodeErrorKind::Truncated,
            })
        );
        assert_eq!(
            decode(&encoded[..PREFIX]),
            Err(DecodeError {
                offset: PREFIX,
                kind: DecodeErrorKind::Truncated,
            })
        );
        assert_eq!(
            decode(&first_bytes[..PREFIX + 1]),
            Err(DecodeError {
                offset: PREFIX + 1,
                kind: DecodeErrorKind::CountTooLarge,
            })
        );
        assert_eq!(
            decode(&stream(&[0x01, 0xff])),
            Err(DecodeError {
                offset: PREFIX + 1,
                kind: DecodeErrorKind::UnknownTag(0xff),
            })
        );
    }

    #[test]
    fn a_stream_cut_before_the_last_command_is_an_error() {
        let bytes = encode(&[
            Command::SetPipeline(PipelineId(1)),
            Command::SetPipeline(PipelineId(2)),
        ]);
        assert_eq!(
            decode(&bytes[..bytes.len() - 1]),
            Err(DecodeError {
                offset: bytes.len() - 1,
                kind: DecodeErrorKind::Truncated,
            })
        );
        assert_eq!(
            decode(&stream(&[0, 0])),
            Err(DecodeError {
                offset: PREFIX + 1,
                kind: DecodeErrorKind::TrailingBytes,
            })
        );
    }

    #[test]
    fn a_patch_size_outside_the_range_is_an_error() {
        for size in [0u8, 33] {
            let bytes = stream(&[1, tag::SET_TOPOLOGY, 5, size]);
            assert_eq!(
                decode(&bytes),
                Err(DecodeError {
                    offset: PREFIX + 3,
                    kind: DecodeErrorKind::UnknownCode("patch size"),
                })
            );
        }
    }

    #[test]
    fn an_unknown_enum_code_is_an_error() {
        let mut encoded = encode(&[Command::SetTopology(Topology::TriangleList)]);
        encoded[PREFIX + 2] = 9;
        assert_eq!(
            decode(&encoded),
            Err(DecodeError {
                offset: PREFIX + 2,
                kind: DecodeErrorKind::UnknownCode("topology"),
            })
        );

        let mut encoded = encode(&[Command::Stop(RecordingPath::PendingBarriers)]);
        encoded[PREFIX + 2] = 0xff;
        assert_eq!(
            decode(&encoded),
            Err(DecodeError {
                offset: PREFIX + 2,
                kind: DecodeErrorKind::UnknownCode("recording path"),
            })
        );

        // The count, the tag, then the view's five one-byte fields come before the kind.
        let mut encoded = encode(&[Command::ClearDepthStencil {
            target: view(1, 0),
            clear: DepthStencilClear::Depth(0.0),
        }]);
        encoded[PREFIX + 7] = 3;
        assert_eq!(
            decode(&encoded),
            Err(DecodeError {
                offset: PREFIX + 7,
                kind: DecodeErrorKind::UnknownCode("depth/stencil clear"),
            })
        );

        assert_eq!(
            decode(&stream(&[1, tag::BARRIERS, 1, 3])),
            Err(DecodeError {
                offset: PREFIX + 3,
                kind: DecodeErrorKind::UnknownCode("barrier kind"),
            })
        );
    }

    #[test]
    fn a_subresource_half_that_does_not_fit_is_an_error() {
        let mut bytes = stream(&[1, tag::CLEAR_RENDER_TARGET, 1, 0]);
        put_varint(&mut bytes, 0x1_0000);
        assert_eq!(
            decode(&bytes),
            Err(DecodeError {
                offset: PREFIX + 4,
                kind: DecodeErrorKind::ValueOutOfRange,
            })
        );
    }

    #[test]
    fn a_negative_base_vertex_takes_one_byte() {
        let command = Command::DrawIndexed(DrawIndexedArguments {
            index_count: 3,
            instance_count: 1,
            first_index: 0,
            base_vertex: -1,
            first_instance: 0,
        });
        let encoded = encode(std::slice::from_ref(&command));
        // The header and version, one count byte, one tag, then five one-byte fields.
        assert_eq!(encoded.len(), PREFIX + 7);
        assert_eq!(
            decode(&encoded).unwrap().iter().collect::<Vec<_>>(),
            [command]
        );
    }

    #[test]
    fn an_out_of_range_base_vertex_is_an_error() {
        let mut bytes = stream(&[1, tag::DRAW_INDEXED]);
        for value in [0u64, 0, 0] {
            put_varint(&mut bytes, value);
        }
        put_varint(&mut bytes, 0x2_0000_0000);
        put_varint(&mut bytes, 0);
        assert_eq!(
            decode(&bytes),
            Err(DecodeError {
                offset: PREFIX + 5,
                kind: DecodeErrorKind::ValueOutOfRange,
            })
        );
    }

    #[test]
    fn a_u32_field_that_does_not_fit_is_an_error() {
        let mut bytes = stream(&[1, tag::DRAW]);
        put_varint(&mut bytes, 0x1_0000_0000);
        assert_eq!(
            decode(&bytes),
            Err(DecodeError {
                offset: PREFIX + 2,
                kind: DecodeErrorKind::ValueOutOfRange,
            })
        );
    }

    #[test]
    fn an_over_long_varint_is_an_error() {
        let bytes = stream(&[1, tag::SET_PIPELINE, 0x80, 0x00]);
        assert_eq!(
            decode(&bytes),
            Err(DecodeError {
                offset: PREFIX + 2,
                kind: DecodeErrorKind::NonCanonicalVarint,
            })
        );
    }

    #[test]
    fn a_varint_that_overflows_is_an_error() {
        let mut bytes = stream(&[1, tag::SET_PIPELINE]);
        bytes.extend([0x80; 9]);
        bytes.push(0x02);
        assert!(matches!(
            decode(&bytes),
            Err(DecodeError {
                kind: DecodeErrorKind::VarintOverflow,
                ..
            })
        ));
    }

    #[test]
    fn a_command_owns_no_memory() {
        fn copy<T: Copy>() {}
        copy::<Command<'static>>();
    }

    #[test]
    fn a_command_list_keeps_its_buffers_when_cleared() {
        let commands = every_command();
        let mut list: CommandList = commands.iter().copied().collect();
        let capacity = list.capacity();
        assert!(capacity.views >= 2 && capacity.barriers >= 3);

        list.clear();
        assert!(list.is_empty());
        assert_eq!(list.capacity(), capacity);
        for command in &commands {
            list.push(*command);
        }
        assert_eq!(list.capacity(), capacity);
        assert_eq!(list.iter().collect::<Vec<_>>(), commands);
    }

    #[test]
    fn a_repeated_command_shares_its_list() {
        let targets = Command::SetRenderTargets {
            colours: &COLOURS,
            depth: None,
        };
        let mut repeated = CommandList::new();
        repeated.push(targets);
        repeated.repeat(0);
        repeated.repeat(7);
        assert_eq!(repeated.len(), 2);
        assert_eq!(repeated.views.len(), COLOURS.len());
        assert_eq!(repeated.get(1), Some(targets));

        let pushed: CommandList = [targets, targets].into_iter().collect();
        assert_eq!(pushed.views.len(), 2 * COLOURS.len());
        assert_eq!(repeated, pushed);
        assert_eq!(repeated.encode(), pushed.encode());
    }
}
