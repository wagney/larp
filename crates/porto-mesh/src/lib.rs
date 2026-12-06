//! Mesh shader workload model and the compute+indirect+vertex emulation layout
//! for hosts without mesh shader support.
//!
//! This crate is the pure-logic core of Porto's mesh shader fallback: no D3D12
//! types, no `unsafe`, everything unit-testable on any host. The D3D12 binding
//! lives in the probe and, later, in the native backend.
//!
//! Design: `docs/specs/mesh-shader-fallback.md` (proposed).

#![forbid(unsafe_code)]

/// D3D12 mesh shader spec caps for one threadgroup's output.
///
/// The conservative values here are the spec guarantee every mesh-capable
/// driver meets; a shader translated for the emulation never exceeds what its
/// own body declares, which is always within them.
pub const MAX_OUT_VERTS_PER_GROUP: u32 = 256;
/// Maximum primitives one threadgroup may output.
pub const MAX_OUT_PRIMS_PER_GROUP: u32 = 256;
/// Maximum threads in a mesh shader threadgroup.
pub const MAX_THREADS_PER_GROUP: u32 = 128;

/// Alignment applied to every region inside the emulation scratch buffer.
///
/// 256 is the D3D12 constant-buffer alignment; keeping every region on it
/// costs a few hundred bytes per dispatch and removes a whole class of
/// driver-specific alignment faults.
pub const REGION_ALIGN: u64 = 256;

/// What a host can do with mesh shaders, reduced to the fields the decision
/// needs. Mirrors the D3D12 feature query (`D3D12_FEATURE_DATA_D3D12_OPTIONS7`
/// for the tier, `OPTIONS1` for the wave lanes) without naming its types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceCaps {
    /// `D3D12_MESH_SHADER_TIER` as a number: 0 = not supported, 1 = tier 1.
    pub mesh_tier: u32,
    /// Minimum wave lane count the driver reports (`WaveLaneCountMin`).
    pub wave_lanes_min: u32,
    /// Maximum wave lane count the driver reports (`WaveLaneCountMax`).
    pub wave_lanes_max: u32,
}

impl DeviceCaps {
    /// True when the host runs mesh shader pipelines natively.
    pub fn has_native_mesh(&self) -> bool {
        self.mesh_tier >= 1
    }

    /// True when a shader may declare `WaveSize(32)` on this host.
    ///
    /// GCN cards (Polaris included) run 64-lane waves only; a pipeline that
    /// fixes the wave to 32 fails creation with `E_INVALIDARG` there
    /// (upstream evidence: porto#569).
    pub fn runs_wave32(&self) -> bool {
        self.wave_lanes_min <= 32 && 32 <= self.wave_lanes_max
    }
}

/// Which path a mesh-shader workload takes on a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshPath {
    /// The host creates mesh pipelines; no emulation is involved.
    Native,
    /// The host has no mesh tier, so the mesh body runs as a compute shader
    /// writing vertices, indices and counts into scratch, and a pass-through
    /// vertex shader draws them through `ExecuteIndirect`.
    EmulatedComputeVertex,
}

/// Decide the path from the caps alone.
///
/// The emulation needs nothing beyond shader model 5.x compute and indirect
/// draws, which every D3D12 feature-level-11 device has, so there is no third
/// outcome at this layer: a host either runs mesh pipelines or takes the
/// emulation.
pub fn decide_path(caps: &DeviceCaps) -> MeshPath {
    if caps.has_native_mesh() {
        MeshPath::Native
    } else {
        MeshPath::EmulatedComputeVertex
    }
}

/// One mesh dispatch's shape, everything the layout math needs.
///
/// In the engine these come from the translated shader (the declared output
/// maxima and the vertex record stride) and from the draw call (the group
/// counts). Triangle output only: lines and points are out of scope for the
/// first version (see the spec).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchShape {
    /// Threadgroup counts of the dispatch, x*y*z in total.
    pub groups: [u32; 3],
    /// Maximum vertices one threadgroup outputs, shader-declared.
    pub max_out_verts: u32,
    /// Maximum primitives one threadgroup outputs, shader-declared.
    pub max_out_prims: u32,
    /// Bytes per output vertex record (position plus every attribute the
    /// pixel side consumes), multiple of 4.
    pub vert_stride: u32,
    /// Bytes per index: 2 or 4.
    pub index_bytes: u32,
}

/// Why a shape cannot be planned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// A dispatch with zero groups draws nothing; there is nothing to plan.
    ZeroGroups,
    /// The declared per-group maximums are outside the spec caps, so no host
    /// could ever run this shader and the layout is meaningless.
    OutputCapsExceeded,
    /// The vertex stride is not a multiple of 4 bytes, or the index width is
    /// neither 2 nor 4 bytes.
    BadStride,
    /// The worst-case buffer does not fit in the host's addressable size.
    Overflow,
}

/// Worst-case slotting layout of one dispatch inside the scratch buffer.
///
/// Every threadgroup owns fixed slots: `max_out_verts` vertex records and
/// `max_out_prims * 3` index slots. Slots a group does not use are filled with
/// degenerate triangles (three equal indices) by the compute shader, so the
/// indirect draw can run at the worst-case count and still rasterize exactly
/// the written primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmuLayout {
    /// Total threadgroups in the dispatch.
    pub groups_total: u32,
    /// Byte offset of the vertex region inside the scratch buffer.
    pub vertex_region_offset: u64,
    /// Byte size of the vertex region.
    pub vertex_region_size: u64,
    /// Byte offset of the index region.
    pub index_region_offset: u64,
    /// Byte size of the index region.
    pub index_region_size: u64,
    /// Byte offset of the per-group counts region (two `u32` per group:
    /// vertices written, primitives written; diagnostics and the compaction
    /// step of a later version).
    pub count_region_offset: u64,
    /// Byte size of the counts region.
    pub count_region_size: u64,
    /// Byte offset of the indirect draw arguments region.
    pub args_region_offset: u64,
    /// Byte size of the whole scratch allocation for this dispatch.
    pub total_size: u64,
    /// Index count the indirect draw runs at (the worst case).
    pub draw_index_count: u32,
    /// Vertex records per group, echoed from the shape for the shaders.
    pub max_out_verts: u32,
    /// Primitives per group, echoed from the shape for the shaders.
    pub max_out_prims: u32,
}

fn align_up(value: u64, align: u64) -> u64 {
    debug_assert!(align.is_power_of_two());
    (value + align - 1) & !(align - 1)
}

impl EmuLayout {
    /// Plan the scratch layout of one dispatch.
    pub fn plan(shape: &DispatchShape) -> Result<Self, LayoutError> {
        let groups_total = shape
            .groups
            .iter()
            .try_fold(1u32, |acc, &g| acc.checked_mul(g))
            .filter(|&t| t > 0)
            .ok_or(LayoutError::ZeroGroups)?;
        if shape.max_out_verts == 0
            || shape.max_out_verts > MAX_OUT_VERTS_PER_GROUP
            || shape.max_out_prims == 0
            || shape.max_out_prims > MAX_OUT_PRIMS_PER_GROUP
        {
            return Err(LayoutError::OutputCapsExceeded);
        }
        if shape.vert_stride == 0
            || !shape.vert_stride.is_multiple_of(4)
            || (shape.index_bytes != 2 && shape.index_bytes != 4)
        {
            return Err(LayoutError::BadStride);
        }

        let groups = u64::from(groups_total);
        let vertex_region_size = groups
            .checked_mul(u64::from(shape.max_out_verts))
            .and_then(|v| v.checked_mul(u64::from(shape.vert_stride)))
            .ok_or(LayoutError::Overflow)?;
        let index_region_size = groups
            .checked_mul(u64::from(shape.max_out_prims))
            .and_then(|v| v.checked_mul(3))
            .and_then(|v| v.checked_mul(u64::from(shape.index_bytes)))
            .ok_or(LayoutError::Overflow)?;
        let count_region_size = groups.checked_mul(8).ok_or(LayoutError::Overflow)?;

        let vertex_region_offset = 0u64;
        let index_region_offset = align_up(vertex_region_size, REGION_ALIGN);
        let count_region_offset = align_up(
            index_region_offset
                .checked_add(index_region_size)
                .ok_or(LayoutError::Overflow)?,
            REGION_ALIGN,
        );
        let args_region_offset = align_up(
            count_region_offset
                .checked_add(count_region_size)
                .ok_or(LayoutError::Overflow)?,
            REGION_ALIGN,
        );
        // D3D12_DRAW_INSTANCED_INDIRECT_ARGUMENTS is 16 bytes; keep 256 for
        // headroom and alignment.
        let total_size = args_region_offset
            .checked_add(REGION_ALIGN)
            .ok_or(LayoutError::Overflow)?;

        let draw_index_count = groups_total
            .checked_mul(shape.max_out_prims)
            .and_then(|v| v.checked_mul(3))
            .ok_or(LayoutError::Overflow)?;

        Ok(EmuLayout {
            groups_total,
            vertex_region_offset,
            vertex_region_size,
            index_region_offset,
            index_region_size,
            count_region_offset,
            count_region_size,
            args_region_offset,
            total_size,
            draw_index_count,
            max_out_verts: shape.max_out_verts,
            max_out_prims: shape.max_out_prims,
        })
    }

    /// Index of the first vertex record of a group in the flattened vertex
    /// region. The compute shader adds this base to every local index it
    /// writes, so index values are absolute for the pass-through vertex
    /// shader.
    pub fn group_vertex_base(&self, group_linear: u32) -> u32 {
        group_linear * self.max_out_verts
    }

    /// Byte offset of a group's first vertex record inside the scratch
    /// buffer.
    pub fn group_vertex_offset_bytes(&self, group_linear: u32, vert_stride: u32) -> u64 {
        self.vertex_region_offset
            + u64::from(group_linear) * u64::from(self.max_out_verts) * u64::from(vert_stride)
    }

    /// Byte offset of a group's first index slot inside the scratch buffer.
    pub fn group_index_offset_bytes(&self, group_linear: u32, index_bytes: u32) -> u64 {
        self.index_region_offset
            + u64::from(group_linear) * u64::from(self.max_out_prims) * 3 * u64::from(index_bytes)
    }

    /// Byte offset of a group's count pair.
    pub fn group_count_offset_bytes(&self, group_linear: u32) -> u64 {
        self.count_region_offset + u64::from(group_linear) * 8
    }
}

/// CPU mirror of `D3D12_DRAW_INSTANCED_INDIRECT_ARGUMENTS` (16 bytes).
///
/// The emulation draws non-indexed: the pass-through vertex shader reads the
/// index region itself through an SRV, so no index-buffer view and no
/// index-buffer state transition is ever needed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct DrawInstancedIndirectArgs {
    /// Indices to draw per instance — the worst-case count in v1.
    pub vertex_count_per_instance: u32,
    /// Always 1 in the emulation.
    pub instance_count: u32,
    /// Always 0: the flattened regions start at the dispatch's own slots.
    pub start_vertex_location: u32,
    /// Always 0.
    pub start_instance_location: u32,
}

impl DrawInstancedIndirectArgs {
    /// Serialize to the exact byte layout ExecuteIndirect expects.
    pub fn to_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&self.vertex_count_per_instance.to_le_bytes());
        out[4..8].copy_from_slice(&self.instance_count.to_le_bytes());
        out[8..12].copy_from_slice(&self.start_vertex_location.to_le_bytes());
        out[12..16].copy_from_slice(&self.start_instance_location.to_le_bytes());
        out
    }

    /// The arguments for one emulated dispatch at the worst-case count.
    pub fn for_layout(layout: &EmuLayout) -> Self {
        DrawInstancedIndirectArgs {
            vertex_count_per_instance: layout.draw_index_count,
            instance_count: 1,
            start_vertex_location: 0,
            start_instance_location: 0,
        }
    }
}

#[cfg(test)]
mod tests;
