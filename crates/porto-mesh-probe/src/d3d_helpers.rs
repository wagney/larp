//! Root signature, pipeline state, render target and readback helpers.

use std::ffi::c_void;
use std::mem::ManuallyDrop;

use anyhow::{Result, anyhow};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::d3d::{Device, RT_FORMAT, RT_HEIGHT, RT_WIDTH, barrier_transition, buffer};

pub(crate) fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER],
    flags: D3D12_ROOT_SIGNATURE_FLAGS,
) -> Result<ID3D12RootSignature> {
    // SAFETY: `params` is a live slice for the whole block; the serialised blob is
    // consumed by CreateRootSignature before it is dropped, so the signature never
    // references the parameter memory after it goes away.
    unsafe {
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: flags,
        };
        let mut blob = None;
        let mut err_blob = None;
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1,
            &mut blob,
            Some(&mut err_blob),
        )
        .map_err(|e| {
            let msg = err_blob
                .as_ref()
                .map(|b| {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        b.GetBufferPointer() as *const u8,
                        b.GetBufferSize(),
                    ))
                    .to_string()
                })
                .unwrap_or_default();
            anyhow!("root signature serialize: {e} {msg}")
        })?;
        let blob = blob.ok_or_else(|| anyhow!("root signature: no blob"))?;
        let sig: ID3D12RootSignature = device.CreateRootSignature(
            0,
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize()),
        )?;
        Ok(sig)
    }
}

pub(crate) fn root_cbv(slot: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: slot,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn root_srv(slot: u32, visibility: D3D12_SHADER_VISIBILITY) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: slot,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: visibility,
    }
}

pub(crate) fn root_uav(slot: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_UAV,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: slot,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn render_target(
    device: &ID3D12Device,
) -> Result<(ID3D12Resource, ID3D12DescriptorHeap)> {
    // SAFETY: `desc` is a local that outlives the call; the device is alive behind
    // `dev`, and the render-target heap pairing matches the usage flags.
    unsafe {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: RT_WIDTH as u64,
            Height: RT_HEIGHT,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: RT_FORMAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let clear = D3D12_CLEAR_VALUE {
            Format: RT_FORMAT,
            Anonymous: D3D12_CLEAR_VALUE_0 {
                Color: [0.0, 0.0, 0.0, 1.0],
            },
        };
        let mut res: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            Some(&clear),
            &mut res,
        )?;
        let res = res.ok_or_else(|| anyhow!("render target creation failed"))?;
        let rtv_heap: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })?;
        device.CreateRenderTargetView(&res, None, rtv_heap.GetCPUDescriptorHandleForHeapStart());
        Ok((res, rtv_heap))
    }
}

pub(crate) fn readback_texture(dev: &mut Device, tex: &ID3D12Resource) -> Result<Vec<u8>> {
    // SAFETY: the readback buffer is created fresh here and lives until the copy
    // completes (the caller fences before mapping); the texture/list/heap objects
    // are borrowed from frames that outlive this recording.
    unsafe {
        let row_pitch = (RT_WIDTH * 4 + 255) & !255;
        let total = (row_pitch * (RT_HEIGHT - 1) + RT_WIDTH * 4) as u64;
        let readback = buffer(
            &dev.device,
            total,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_HEAP_TYPE_READBACK,
        )?;
        let (allocator, list) = command_list(dev)?;
        let _ = &allocator;
        list.ResourceBarrier(&[barrier_transition(
            tex,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let dst = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(readback.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: 0,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: RT_FORMAT,
                        Width: RT_WIDTH,
                        Height: RT_HEIGHT,
                        Depth: 1,
                        RowPitch: row_pitch,
                    },
                },
            },
        };
        let src = D3D12_TEXTURE_COPY_LOCATION {
            pResource: ManuallyDrop::new(Some(tex.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: 0,
            },
        };
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        list.ResourceBarrier(&[barrier_transition(
            tex,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
        )]);
        list.Close()?;
        dev.queue
            .ExecuteCommandLists(&[Some(list.cast::<ID3D12CommandList>()?)]);
        dev.wait_idle()?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut ptr))?;
        let mut out = vec![0u8; (RT_WIDTH * RT_HEIGHT * 4) as usize];
        for row in 0..RT_HEIGHT {
            let src_row = (ptr as *const u8).add((row * row_pitch) as usize);
            let dst_off = (row * RT_WIDTH * 4) as usize;
            std::ptr::copy_nonoverlapping(
                src_row,
                out.as_mut_ptr().add(dst_off),
                (RT_WIDTH * 4) as usize,
            );
        }
        readback.Unmap(0, None);
        Ok(out)
    }
}

pub(crate) fn render_pass_begin(list: &ID3D12GraphicsCommandList, rtv_heap: &ID3D12DescriptorHeap) {
    // SAFETY: the RTV heap is alive in the caller for the whole recording; the CPU
    // descriptor handle read from it stays valid while the heap lives, and `list`
    // is the live command list being recorded.
    unsafe {
        let handle = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        list.OMSetRenderTargets(1, Some(&handle), false, None);
        list.ClearRenderTargetView(handle, &[0.0, 0.0, 0.0, 1.0], None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: RT_WIDTH as f32,
            Height: RT_HEIGHT as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: RT_WIDTH as i32,
            bottom: RT_HEIGHT as i32,
        }]);
    }
}

pub(crate) fn graphics_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: &[u8],
    ps: &[u8],
    input_layout: &[D3D12_INPUT_ELEMENT_DESC],
) -> Result<ID3D12PipelineState> {
    // SAFETY: `root` is cloned so the pipeline keeps the signature object alive;
    // VS/PS bytecode slices borrow blobs that outlive the creation call; the
    // remaining fields are value types initialised in the local desc.
    unsafe {
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            VS: shader_bc(vs),
            PS: shader_bc(ps),
            SampleMask: u32::MAX,
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        };
        desc.RTVFormats[0] = RT_FORMAT;
        desc.RasterizerState = D3D12_RASTERIZER_DESC {
            FillMode: D3D12_FILL_MODE_SOLID,
            CullMode: D3D12_CULL_MODE_NONE,
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: true.into(),
            MultisampleEnable: false.into(),
            AntialiasedLineEnable: false.into(),
            ForcedSampleCount: 0,
            ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
            FrontCounterClockwise: false.into(),
        };
        if !input_layout.is_empty() {
            desc.InputLayout = D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: input_layout.as_ptr(),
                NumElements: input_layout.len() as u32,
            };
        }
        let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
        Ok(pso)
    }
}

pub(crate) fn compute_pso(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    cs: &[u8],
) -> Result<ID3D12PipelineState> {
    // SAFETY: `root` is cloned so the pipeline keeps the signature object alive;
    // the shader bytecode slice borrows the blob, which outlives the call.
    unsafe {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: shader_bc(cs),
            ..Default::default()
        };
        let pso: ID3D12PipelineState = device.CreateComputePipelineState(&desc)?;
        Ok(pso)
    }
}

fn shader_bc(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr() as *const c_void,
        BytecodeLength: bytes.len(),
    }
}

pub(crate) fn command_list(
    dev: &Device,
) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
    // SAFETY: the device is alive behind `dev`; allocator and list are created by
    // the API inside this block and returned as owned COM objects.
    unsafe {
        let allocator: ID3D12CommandAllocator = dev
            .device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            dev.device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
        Ok((allocator, list))
    }
}
