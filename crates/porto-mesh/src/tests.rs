use super::*;

fn polaris() -> DeviceCaps {
    // RX 580 / RX 590 class (porto#265): mesh tier 0, 64-lane waves only.
    DeviceCaps {
        mesh_tier: 0,
        wave_lanes_min: 64,
        wave_lanes_max: 64,
    }
}

fn rdna2() -> DeviceCaps {
    DeviceCaps {
        mesh_tier: 1,
        wave_lanes_min: 32,
        wave_lanes_max: 32,
    }
}

fn shape(groups: [u32; 3]) -> DispatchShape {
    DispatchShape {
        groups,
        max_out_verts: 128,
        max_out_prims: 126,
        vert_stride: 32,
        index_bytes: 4,
    }
}

#[test]
fn tier_zero_host_takes_the_emulation() {
    assert_eq!(decide_path(&polaris()), MeshPath::EmulatedComputeVertex);
}

#[test]
fn mesh_capable_host_stays_native() {
    assert_eq!(decide_path(&rdna2()), MeshPath::Native);
}

#[test]
fn polaris_does_not_run_wave32() {
    assert!(!polaris().runs_wave32());
    assert!(rdna2().runs_wave32());
}

#[test]
fn layout_regions_are_aligned_and_non_overlapping() {
    let layout = EmuLayout::plan(&shape([4, 1, 1])).unwrap();
    for off in [
        layout.index_region_offset,
        layout.count_region_offset,
        layout.args_region_offset,
    ] {
        assert_eq!(off % REGION_ALIGN, 0, "region start not aligned");
    }
    assert!(layout.vertex_region_offset + layout.vertex_region_size <= layout.index_region_offset);
    assert!(layout.index_region_offset + layout.index_region_size <= layout.count_region_offset);
    assert!(layout.count_region_offset + layout.count_region_size <= layout.args_region_offset);
    assert!(layout.args_region_offset < layout.total_size);
}

#[test]
fn vertex_region_sizes_with_groups() {
    let one = EmuLayout::plan(&shape([1, 1, 1])).unwrap();
    let four = EmuLayout::plan(&shape([4, 1, 1])).unwrap();
    assert_eq!(four.vertex_region_size, 4 * one.vertex_region_size);
    assert_eq!(one.vertex_region_size, 128 * 32);
}

#[test]
fn draw_count_is_the_worst_case() {
    let layout = EmuLayout::plan(&shape([2, 3, 1])).unwrap();
    assert_eq!(layout.groups_total, 6);
    assert_eq!(layout.draw_index_count, 6 * 126 * 3);
}

#[test]
fn group_offsets_match_the_slotting() {
    let layout = EmuLayout::plan(&shape([4, 1, 1])).unwrap();
    assert_eq!(layout.group_vertex_base(0), 0);
    assert_eq!(layout.group_vertex_base(3), 3 * 128);
    assert_eq!(layout.group_vertex_offset_bytes(1, 32), 128 * 32);
    assert_eq!(
        layout.group_index_offset_bytes(2, 4),
        layout.index_region_offset + 2 * 126 * 3 * 4
    );
    assert_eq!(
        layout.group_count_offset_bytes(3),
        layout.count_region_offset + 24
    );
}

#[test]
fn zero_groups_are_rejected() {
    assert_eq!(
        EmuLayout::plan(&shape([0, 1, 1])),
        Err(LayoutError::ZeroGroups)
    );
    assert_eq!(
        EmuLayout::plan(&shape([1, 0, 1])),
        Err(LayoutError::ZeroGroups)
    );
}

#[test]
fn spec_caps_are_enforced() {
    let mut s = shape([1, 1, 1]);
    s.max_out_verts = MAX_OUT_VERTS_PER_GROUP + 1;
    assert_eq!(EmuLayout::plan(&s), Err(LayoutError::OutputCapsExceeded));
    s.max_out_verts = 64;
    s.max_out_prims = MAX_OUT_PRIMS_PER_GROUP + 1;
    assert_eq!(EmuLayout::plan(&s), Err(LayoutError::OutputCapsExceeded));
}

#[test]
fn bad_strides_are_rejected() {
    let mut s = shape([1, 1, 1]);
    s.vert_stride = 30;
    assert_eq!(EmuLayout::plan(&s), Err(LayoutError::BadStride));
    s.vert_stride = 32;
    s.index_bytes = 3;
    assert_eq!(EmuLayout::plan(&s), Err(LayoutError::BadStride));
}

#[test]
fn args_serialize_in_d3d12_order() {
    let layout = EmuLayout::plan(&shape([2, 1, 1])).unwrap();
    let args = DrawInstancedIndirectArgs::for_layout(&layout);
    let bytes = args.to_bytes();
    assert_eq!(bytes.len(), 16);
    assert_eq!(
        u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        layout.draw_index_count
    );
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 1);
    assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 0);
    assert_eq!(u32::from_le_bytes(bytes[12..16].try_into().unwrap()), 0);
}

#[test]
fn a_street_frame_worst_case_stays_small() {
    // gfx_dispatch_mesh runs ~807 times a frame (V6 recording note). With a
    // typical meshlet shape the worst case per dispatch is small enough for a
    // per-frame ring: 32 groups x (128 verts x 32 B + 126 prims x 3 x 4 B).
    let layout = EmuLayout::plan(&shape([32, 1, 1])).unwrap();
    let per_dispatch = layout.total_size;
    assert!(
        per_dispatch < 512 * 1024,
        "one dispatch worst case: {per_dispatch}"
    );
    let per_frame = per_dispatch * 807;
    assert!(
        per_frame < 512 * 1024 * 1024,
        "a frame of un-reused dispatches: {per_frame}"
    );
}
