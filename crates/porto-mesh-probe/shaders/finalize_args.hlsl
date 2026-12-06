// Finalize pass: one thread writes the indirect draw arguments from the
// planned worst-case counts. Proves the GPU-produced-arguments mechanism the
// emulation needs when counts come from the GPU (amplification or indirect
// mesh dispatches), even though v1's count is static per shape.

cbuffer Params : register(b0)
{
    uint g_draw_vertex_count;   // worst-case index count of the dispatch
    uint g_pad0;
    uint g_pad1;
    uint g_pad2;
};

RWByteAddressBuffer g_args : register(u0);

[numthreads(1, 1, 1)]
void main()
{
    // D3D12_DRAW_INSTANCED_INDIRECT_ARGUMENTS, 4 x u32.
    g_args.Store(0, g_draw_vertex_count);   // VertexCountPerInstance
    g_args.Store(4, 1);                     // InstanceCount
    g_args.Store(8, 0);                     // StartVertexLocation
    g_args.Store(12, 0);                    // StartInstanceLocation
}
