// Mesh emulation compute shader.
//
// Emulates the body of a mesh shader as cs_5_1: each threadgroup handles one
// meshlet, computes its vertices and triangle indices, and writes them into
// the flattened worst-case-slotted scratch exactly as porto-mesh's EmuLayout
// describes. Slots a meshlet does not use are filled with degenerate
// triangles (three times index 0 of the group), which rasterize nowhere.

struct MeshletDesc
{
    float2 origin;   // NDC origin of the patch
    float2 size;     // NDC size of the patch
    float3 color;    // flat color of the meshlet
    uint grid_x;     // vertices along x (>= 2)
    uint grid_y;     // vertices along y (>= 2)
};

cbuffer Params : register(b0)
{
    uint g_max_out_verts;   // slots per group in the vertex region
    uint g_max_out_prims;   // prim slots per group in the index region
    uint g_meshlet_count;   // threadgroups in the dispatch
    uint g_pad;
};

StructuredBuffer<MeshletDesc> g_meshlets : register(t0);
RWStructuredBuffer<float4> g_verts : register(u0);     // pos then color interleaved per vertex (2 records)
RWByteAddressBuffer g_indices : register(u1);          // u32 indices, absolute (group base added)
RWByteAddressBuffer g_counts : register(u2);           // 2 x u32 per group: verts written, prims written

// The vertex record is two consecutive float4 slots: position (xyz, w=1) and
// color. The pass-through vertex shader reconstructs it by index.

[numthreads(32, 1, 1)]
void main(uint3 group_id : SV_GroupID, uint gtid : SV_GroupIndex)
{
    uint g = group_id.x;
    MeshletDesc desc = g_meshlets[g];

    uint cols = desc.grid_x;
    uint rows = desc.grid_y;
    uint vert_count = cols * rows;
    uint prim_count = (cols - 1) * (rows - 1) * 2;

    uint vert_base = g * g_max_out_verts;
    uint prim_slot_base = g * g_max_out_prims * 3;

    // Write the vertices: thread v handles vertex v, in row-major order.
    if (gtid < vert_count)
    {
        uint vx = gtid % cols;
        uint vy = gtid / cols;
        float fx = cols > 1 ? (float)vx / (float)(cols - 1) : 0.0;
        float fy = rows > 1 ? (float)vy / (float)(rows - 1) : 0.0;
        float2 pos = desc.origin + float2(fx, fy) * desc.size;
        uint slot = (vert_base + gtid) * 2;
        g_verts[slot] = float4(pos.x, pos.y, 0.5, 1.0);
        g_verts[slot + 1] = float4(desc.color, 1.0);
    }

    // Write the indices: thread p handles primitive p (two triangles per cell).
    // Each primitive writes 3 indices; unused prim slots are filled with a
    // degenerate triangle (0, 0, 0) by the first threads afterwards.
    if (gtid < prim_count)
    {
        uint cell = gtid / 2;
        uint tri = gtid % 2;
        uint cx = cell % (cols - 1);
        uint cy = cell / (cols - 1);
        uint v00 = cy * cols + cx;
        uint v10 = v00 + 1;
        uint v01 = v00 + cols;
        uint v11 = v01 + 1;
        uint3 tri_idx = tri == 0 ? uint3(v00, v10, v11) : uint3(v00, v11, v01);
        uint addr = (prim_slot_base + gtid * 3) * 4;
        g_indices.Store(addr, vert_base + tri_idx.x);
        g_indices.Store(addr + 4, vert_base + tri_idx.y);
        g_indices.Store(addr + 8, vert_base + tri_idx.z);
    }

    // Degenerate fill of the slots this meshlet does not use.
    uint max_prims = g_max_out_prims;
    for (uint p = prim_count + gtid; p < max_prims; p += 32)
    {
        uint addr = (prim_slot_base + p * 3) * 4;
        g_indices.Store(addr, vert_base);
        g_indices.Store(addr + 4, vert_base);
        g_indices.Store(addr + 8, vert_base);
    }

    if (gtid == 0)
    {
        g_counts.Store(g * 8, vert_count);
        g_counts.Store(g * 8 + 4, prim_count);
    }
}
