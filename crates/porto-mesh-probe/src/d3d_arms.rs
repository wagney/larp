//! The two render arms of the probe: the classic vertex pipeline (control)
//! and the compute+indirect+vertex emulation (test).

use std::ffi::c_void;

use anyhow::{Result, anyhow};
use porto_mesh::{DispatchShape, EmuLayout};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::d3d::{
    ArmResult, Device, barrier_transition, barrier_uav, buffer, compile_shader, uav_buffer, upload,
};
use super::d3d_helpers::{
    command_list, compute_pso, graphics_pso, readback_texture, render_pass_begin, render_target,
    root_cbv, root_signature, root_srv, root_uav,
};
use crate::workload::{self, ControlVertex, MAX_OUT_PRIMS, MAX_OUT_VERTS, MESHLET_COUNT};

const MESH_EMU_SRC: &str = include_str!("../shaders/mesh_emu.hlsl");
const FINALIZE_SRC: &str = include_str!("../shaders/finalize_args.hlsl");
const PASSTHROUGH_SRC: &str = include_str!("../shaders/passthrough.hlsl");
const CONTROL_SRC: &str = include_str!("../shaders/control.hlsl");

fn shape() -> DispatchShape {
    DispatchShape {
        groups: [MESHLET_COUNT, 1, 1],
        max_out_verts: MAX_OUT_VERTS,
        max_out_prims: MAX_OUT_PRIMS,
        vert_stride: 32,
        index_bytes: 4,
    }
}

impl Device {
    pub(crate) fn render_control(&mut self) -> Result<ArmResult> {
        // SAFETY: same single-frame contract as the emulation arm: every COM object is
        // created in this block or borrowed from the live device; the vertex/index
        // upload bytes come from `classic_geometry` vectors that outlive the GPU
        // copy because the frame is fenced before readback.
        unsafe {
            let (verts, indices) = workload::classic_geometry();
            let vs = compile_shader(CONTROL_SRC, "vs_main", "vs_5_1")?;
            let ps = compile_shader(CONTROL_SRC, "ps_main", "ps_5_1")?;
            let root = root_signature(
                &self.device,
                &[],
                D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
            )?;
            let pos_str = b"POSITION\0";
            let col_str = b"COLOR\0";
            let layout = [
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: windows::core::PCSTR(pos_str.as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
                D3D12_INPUT_ELEMENT_DESC {
                    SemanticName: windows::core::PCSTR(col_str.as_ptr()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: 12,
                    InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                },
            ];
            let pso = graphics_pso(&self.device, &root, &vs, &ps, &layout)?;
            let vb = upload(&self.device, slice_as_bytes(&verts))?;
            let ib = upload(&self.device, slice_as_bytes(&indices))?;
            let (rt, rtv_heap) = render_target(&self.device)?;
            let (_alloc, list) = command_list(self)?;
            render_pass_begin(&list, &rtv_heap);
            list.SetPipelineState(&pso);
            list.SetGraphicsRootSignature(&root);
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.IASetVertexBuffers(
                0,
                Some(&[D3D12_VERTEX_BUFFER_VIEW {
                    BufferLocation: vb.GetGPUVirtualAddress(),
                    SizeInBytes: (verts.len() * std::mem::size_of::<ControlVertex>()) as u32,
                    StrideInBytes: std::mem::size_of::<ControlVertex>() as u32,
                }]),
            );
            list.IASetIndexBuffer(Some(&D3D12_INDEX_BUFFER_VIEW {
                BufferLocation: ib.GetGPUVirtualAddress(),
                SizeInBytes: (indices.len() * 4) as u32,
                Format: DXGI_FORMAT_R32_UINT,
            }));
            list.DrawIndexedInstanced(indices.len() as u32, 1, 0, 0, 0);
            list.Close()?;
            self.queue
                .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            self.wait_idle()?;
            let pixels = readback_texture(self, &rt)?;
            Ok(ArmResult {
                pixels,
                counts: Vec::new(),
            })
        }
    }

    pub(crate) fn render_emulated(&mut self) -> Result<ArmResult> {
        // SAFETY: the whole emulation arm is built and consumed inside this block:
        // device, buffers, pipelines and lists are live locals or owned by the
        // frame struct for the block's duration; every descriptor references a
        // resource created above and still alive.
        unsafe {
            let layout = EmuLayout::plan(&shape()).map_err(|e| anyhow!("layout: {e:?}"))?;

            // --- pipelines -------------------------------------------------
            let mesh_cs = compile_shader(MESH_EMU_SRC, "main", "cs_5_1")?;
            let finalize_cs = compile_shader(FINALIZE_SRC, "main", "cs_5_1")?;
            let vs = compile_shader(PASSTHROUGH_SRC, "vs_main", "vs_5_1")?;
            let ps = compile_shader(PASSTHROUGH_SRC, "ps_main", "ps_5_1")?;

            // mesh compute root: b0 cbv, t0 srv meshlets, u0..u2 uavs
            let mesh_root = root_signature(
                &self.device,
                &[
                    root_cbv(0),
                    root_srv(0, D3D12_SHADER_VISIBILITY_ALL),
                    root_uav(0),
                    root_uav(1),
                    root_uav(2),
                ],
                D3D12_ROOT_SIGNATURE_FLAG_NONE,
            )?;
            let mesh_pso = compute_pso(&self.device, &mesh_root, &mesh_cs)?;

            // finalize root: b0 cbv, u0 uav
            let finalize_root = root_signature(
                &self.device,
                &[root_cbv(0), root_uav(0)],
                D3D12_ROOT_SIGNATURE_FLAG_NONE,
            )?;
            let finalize_pso = compute_pso(&self.device, &finalize_root, &finalize_cs)?;

            // draw root: t0 verts, t1 indices (vertex stage)
            let draw_root = root_signature(
                &self.device,
                &[
                    root_srv(0, D3D12_SHADER_VISIBILITY_VERTEX),
                    root_srv(1, D3D12_SHADER_VISIBILITY_VERTEX),
                ],
                D3D12_ROOT_SIGNATURE_FLAG_NONE,
            )?;
            let draw_pso = graphics_pso(&self.device, &draw_root, &vs, &ps, &[])?;

            // --- resources -------------------------------------------------
            let descs = workload::descriptors();
            let meshlet_buf = upload(&self.device, slice_as_bytes(&descs))?;

            // vertex scratch: groups * max_verts * 2 float4 records (32 B/vert)
            let vert_bytes = (MESHLET_COUNT * MAX_OUT_VERTS * 32) as u64;
            let idx_bytes = (MESHLET_COUNT * MAX_OUT_PRIMS * 3 * 4) as u64;
            let count_bytes = (MESHLET_COUNT * 8) as u64;
            let vert_buf = uav_buffer(&self.device, vert_bytes)?;
            let idx_buf = uav_buffer(&self.device, idx_bytes)?;
            let count_buf = uav_buffer(&self.device, count_bytes)?;
            let args_buf = uav_buffer(&self.device, 256)?;

            // cbuffers in upload memory, kept mapped
            let mesh_params: [u32; 4] = [MAX_OUT_VERTS, MAX_OUT_PRIMS, MESHLET_COUNT, 0];
            let mesh_cb = upload(&self.device, slice_as_bytes(&mesh_params))?;
            let fin_params: [u32; 4] = [layout.draw_index_count, 0, 0, 0];
            let fin_cb = upload(&self.device, slice_as_bytes(&fin_params))?;

            let (rt, rtv_heap) = render_target(&self.device)?;
            let (_alloc, list) = command_list(self)?;

            // --- pass 1: mesh compute --------------------------------------
            list.SetPipelineState(&mesh_pso);
            list.SetComputeRootSignature(&mesh_root);
            list.SetComputeRootConstantBufferView(0, mesh_cb.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(1, meshlet_buf.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(2, vert_buf.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, idx_buf.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, count_buf.GetGPUVirtualAddress());
            list.Dispatch(MESHLET_COUNT, 1, 1);

            // --- pass 2: finalize args -------------------------------------
            list.ResourceBarrier(&[
                barrier_uav(&vert_buf),
                barrier_uav(&idx_buf),
                barrier_uav(&count_buf),
            ]);
            list.SetPipelineState(&finalize_pso);
            list.SetComputeRootSignature(&finalize_root);
            list.SetComputeRootConstantBufferView(0, fin_cb.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(1, args_buf.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);

            // --- pass 3: indirect draw --------------------------------------
            list.ResourceBarrier(&[
                barrier_transition(
                    &vert_buf,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                ),
                barrier_transition(
                    &idx_buf,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                ),
                barrier_transition(
                    &args_buf,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                ),
            ]);

            let sig_desc = D3D12_COMMAND_SIGNATURE_DESC {
                ByteStride: 16,
                NumArgumentDescs: 1,
                pArgumentDescs: [D3D12_INDIRECT_ARGUMENT_DESC {
                    Type: D3D12_INDIRECT_ARGUMENT_TYPE_DRAW,
                    ..Default::default()
                }]
                .as_ptr(),
                ..Default::default()
            };
            let cmd_sig: ID3D12CommandSignature = {
                let mut cs: Option<ID3D12CommandSignature> = None;
                self.device
                    .CreateCommandSignature(&sig_desc, None, &mut cs)?;
                cs.unwrap()
            };

            render_pass_begin(&list, &rtv_heap);
            list.SetPipelineState(&draw_pso);
            list.SetGraphicsRootSignature(&draw_root);
            list.SetGraphicsRootShaderResourceView(0, vert_buf.GetGPUVirtualAddress());
            list.SetGraphicsRootShaderResourceView(1, idx_buf.GetGPUVirtualAddress());
            list.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            list.ExecuteIndirect(&cmd_sig, 1, &args_buf, 0, None, 0);

            // --- readback counts --------------------------------------------
            list.ResourceBarrier(&[barrier_transition(
                &count_buf,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            let counts_readback = buffer(
                &self.device,
                count_bytes,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_HEAP_TYPE_READBACK,
            )?;
            list.CopyBufferRegion(&counts_readback, 0, &count_buf, 0, count_bytes);
            list.Close()?;
            self.queue
                .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
            self.wait_idle()?;

            let pixels = readback_texture(self, &rt)?;

            let mut ptr: *mut c_void = std::ptr::null_mut();
            counts_readback.Map(0, None, Some(&mut ptr))?;
            let raw = std::slice::from_raw_parts(ptr as *const u32, (MESHLET_COUNT * 2) as usize)
                .to_vec();
            counts_readback.Unmap(0, None);
            let counts = raw.chunks(2).map(|c| (c[0], c[1])).collect();

            Ok(ArmResult { pixels, counts })
        }
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for u32 {}
    impl Sealed for crate::workload::ControlVertex {}
    impl Sealed for crate::workload::MeshletDesc {}
}

/// Types that may be uploaded by raw byte copy: `Copy`, `repr(C)` or primitive,
/// and laid out with no padding bytes, so every byte of the object is
/// initialised. Implemented only for the workload types whose field types are
/// all four bytes wide (`u32`/`f32` arrays), which keeps them padding-free.
trait PlainOldData: sealed::Sealed + Copy {}
impl PlainOldData for u32 {}
impl PlainOldData for crate::workload::ControlVertex {}
impl PlainOldData for crate::workload::MeshletDesc {}

fn slice_as_bytes<T: PlainOldData>(slice: &[T]) -> &[u8] {
    // SAFETY: `T` is padding-free by the `PlainOldData` contract, so every
    // byte in the range is part of an initialised object; the returned slice
    // borrows `slice` and cannot outlive it, and the bytes are only read.
    unsafe { std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice)) }
}
