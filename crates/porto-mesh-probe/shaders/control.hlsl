// Control arm: the classic vertex-pipeline path. Draws the same meshlets as
// precomputed indexed geometry, so the emulated image can be compared
// pixel-for-pixel against a path every D3D12 host runs.

struct VsIn
{
    float3 pos : POSITION;
    float3 color : COLOR0;
};

struct VsOut
{
    float4 pos : SV_POSITION;
    float3 color : COLOR0;
};

VsOut vs_main(VsIn i)
{
    VsOut o;
    o.pos = float4(i.pos, 1.0);
    o.color = i.color;
    return o;
}

float4 ps_main(VsOut i) : SV_TARGET
{
    return float4(i.color, 1.0);
}
