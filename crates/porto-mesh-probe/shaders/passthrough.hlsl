// Pass-through vertex shader and flat pixel shader for the emulated path.
//
// The draw is non-indexed: SV_VertexID walks the flattened index region. The
// shader resolves the absolute vertex record through the index the compute
// pass wrote, then forwards position and color untouched. No input assembly
// is bound at all, exactly as in the real emulation.

StructuredBuffer<float4> g_verts : register(t0);   // pos/color interleaved, 2 records per vertex
ByteAddressBuffer g_indices : register(t1);        // u32 absolute indices

struct VsOut
{
    float4 pos : SV_POSITION;
    float3 color : COLOR0;
};

VsOut vs_main(uint vid : SV_VertexID)
{
    uint abs_idx = g_indices.Load(vid * 4);
    float4 pos = g_verts[abs_idx * 2];
    float4 color = g_verts[abs_idx * 2 + 1];
    VsOut o;
    o.pos = pos;
    o.color = color.rgb;
    return o;
}

float4 ps_main(VsOut i) : SV_TARGET
{
    return float4(i.color, 1.0);
}
