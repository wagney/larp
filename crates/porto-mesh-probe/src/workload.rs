//! The synthetic meshlet workload, shared by the control and test arms.
//!
//! Four meshlets tile the NDC viewport as quadrants; each is a small grid of
//! vertices with a flat color. The control arm consumes `classic_geometry`;
//! the emulation consumes `descriptors` through the mesh-compute path. Both
//! must produce the same triangles in the same order, which is what makes the
//! pixel comparison meaningful.

/// One meshlet, laid out exactly as the compute shader's `MeshletDesc`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub struct MeshletDesc {
    pub origin: [f32; 2],
    pub size: [f32; 2],
    pub color: [f32; 3],
    pub grid_x: u32,
    pub grid_y: u32,
}

pub const GRID_X: u32 = 6;
pub const GRID_Y: u32 = 6;
pub const MESHLET_COUNT: u32 = 4;

/// Vertices one meshlet outputs at most (exactly, in this workload).
pub const MAX_OUT_VERTS: u32 = GRID_X * GRID_Y;
/// Primitives one meshlet outputs at most (exactly, in this workload).
pub const MAX_OUT_PRIMS: u32 = (GRID_X - 1) * (GRID_Y - 1) * 2;

/// The four quadrant meshlets, row-major over the viewport with a small
/// gutter so no two triangles of different meshlets share an edge (the
/// comparison is then insensitive to rasterization tie-breaking).
pub fn descriptors() -> Vec<MeshletDesc> {
    let gutter = 0.02f32;
    let half = 1.0f32 - gutter;
    let mut out = Vec::new();
    let colors = [
        [0.85f32, 0.15, 0.15],
        [0.15, 0.85, 0.15],
        [0.15, 0.15, 0.85],
        [0.85, 0.85, 0.15],
    ];
    let origins = [
        [-1.0 + gutter, -1.0 + gutter],
        [gutter, -1.0 + gutter],
        [-1.0 + gutter, gutter],
        [gutter, gutter],
    ];
    // NDC y grows downwards in memory here only by convention; exactness does
    // not matter as long as both arms use these same numbers.
    for i in 0..MESHLET_COUNT as usize {
        out.push(MeshletDesc {
            origin: origins[i],
            size: [half, half],
            color: colors[i],
            grid_x: GRID_X,
            grid_y: GRID_Y,
        });
    }
    out
}

/// One control-arm vertex: position then color.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct ControlVertex {
    pub pos: [f32; 3],
    pub color: [f32; 3],
}

/// The classic-pipeline geometry of the whole workload: vertices and u32
/// indices in exactly the order the mesh-emulation compute shader writes
/// them (row-major grids, two triangles per cell, same winding).
pub fn classic_geometry() -> (Vec<ControlVertex>, Vec<u32>) {
    let mut verts = Vec::new();
    let mut indices = Vec::new();
    for desc in descriptors() {
        let base = verts.len() as u32;
        let cols = desc.grid_x;
        let rows = desc.grid_y;
        for vy in 0..rows {
            for vx in 0..cols {
                let fx = if cols > 1 {
                    vx as f32 / (cols - 1) as f32
                } else {
                    0.0
                };
                let fy = if rows > 1 {
                    vy as f32 / (rows - 1) as f32
                } else {
                    0.0
                };
                verts.push(ControlVertex {
                    pos: [
                        desc.origin[0] + fx * desc.size[0],
                        desc.origin[1] + fy * desc.size[1],
                        0.5,
                    ],
                    color: desc.color,
                });
            }
        }
        for cy in 0..rows - 1 {
            for cx in 0..cols - 1 {
                let v00 = base + cy * cols + cx;
                let v10 = v00 + 1;
                let v01 = v00 + cols;
                let v11 = v01 + 1;
                // Same order as the compute shader: (v00,v10,v11) then
                // (v00,v11,v01); cell-major then tri, matching `gtid/2` rows.
                indices.extend_from_slice(&[v00, v10, v11]);
                indices.extend_from_slice(&[v00, v11, v01]);
            }
        }
    }
    (verts, indices)
}

/// CPU reference of what the compute pass writes per group: vertex and
/// primitive counts, for the readback check.
pub fn expected_counts() -> Vec<(u32, u32)> {
    descriptors()
        .iter()
        .map(|d| (d.grid_x * d.grid_y, (d.grid_x - 1) * (d.grid_y - 1) * 2))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_match_the_shape_constants() {
        for (v, p) in expected_counts() {
            assert_eq!(v, MAX_OUT_VERTS);
            assert_eq!(p, MAX_OUT_PRIMS);
        }
    }

    #[test]
    fn classic_index_count_matches_prims() {
        let (_verts, indices) = classic_geometry();
        assert_eq!(indices.len(), (MESHLET_COUNT * MAX_OUT_PRIMS * 3) as usize);
    }

    #[test]
    fn quad_corners_stay_inside_ndc() {
        for d in descriptors() {
            for axis in 0..2 {
                let lo = d.origin[axis];
                let hi = d.origin[axis] + d.size[axis];
                assert!(lo >= -1.0 && hi <= 1.0, "axis {axis}: {lo}..{hi}");
            }
        }
    }
}
