//! D3D12 binding of the probe: device, feature floor, both render arms, the
//! readback comparison. Everything unsafe in the probe lives here; the
//! workload math and the emulation layout are the pure `porto-mesh` side.

use std::ffi::c_void;
use std::mem::size_of;

use anyhow::{Context, Result, anyhow};
use porto_mesh::DeviceCaps;
use windows::core::PCSTR;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

use crate::workload;

pub(crate) const RT_WIDTH: u32 = 256;
pub(crate) const RT_HEIGHT: u32 = 256;
pub(crate) const RT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;

/// The report line, upstream runner-row style.
pub fn run() -> Result<String> {
    let mut dev = Device::new()?;
    let caps = dev.caps()?;
    let adapter = dev.adapter_name()?;

    let floor = format!(
        "adapter={adapter} mesh_tier={} wave_lanes={}..{} sm=0x{:x} enhanced_barriers={}",
        caps.mesh_tier,
        caps.wave_lanes_min,
        caps.wave_lanes_max,
        caps.shader_model_raw,
        caps.enhanced_barriers
    );

    let outcome = dev.render_and_compare().context("render and compare")?;
    Ok(format!(
        "mesh-fallback probe (game-free, counters only): {floor} | {outcome}"
    ))
}

pub(crate) struct Device {
    pub(crate) device: ID3D12Device,
    pub(crate) queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    fence_value: u64,
}

impl Device {
    fn new() -> Result<Self> {
        // SAFETY: every COM object is created through the API inside this block and
        // stored in `self`; no pointer outlives the call that produced it, and the
        // queue/fence descriptions are locals that outlive their creation calls.
        unsafe {
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(windows::Win32::Graphics::Dxgi::DXGI_CREATE_FACTORY_FLAGS(0))?;
            let adapter = factory.EnumAdapters1(0)?;
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)?;
            let device = device.ok_or_else(|| anyhow!("D3D12CreateDevice returned no device"))?;
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;

            Ok(Device {
                device,
                queue,
                fence,
                fence_value: 0,
            })
        }
    }

    fn adapter_name(&self) -> Result<String> {
        // SAFETY: same creation contract as `Device::new`: the factory is created and
        // consumed inside this block, and the adapter enumeration index 0 matches
        // the single-adapter probing this probe performs.
        unsafe {
            // Walk the adapter again for the description; the device keeps no
            // owned reference in this probe.
            let factory: IDXGIFactory4 =
                CreateDXGIFactory2(windows::Win32::Graphics::Dxgi::DXGI_CREATE_FACTORY_FLAGS(0))?;
            let adapter = factory.EnumAdapters1(0)?;
            let desc = adapter.GetDesc1()?;
            let end = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            Ok(String::from_utf16_lossy(&desc.Description[..end]).replace(' ', "_"))
        }
    }

    fn caps(&self) -> Result<Caps> {
        // SAFETY: `o1`/`o12` are locals that outlive the call, and the byte size passed
        // to CheckFeatureSupport is exactly the struct's size, as the API requires.
        unsafe {
            let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            self.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                &mut o1 as *mut _ as *mut c_void,
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
            )?;
            let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            self.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS7,
                &mut o7 as *mut _ as *mut c_void,
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS7>() as u32,
            )?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: windows::Win32::Graphics::Direct3D12::D3D_SHADER_MODEL_6_7,
            };
            let _ = self.device.CheckFeatureSupport(
                D3D12_FEATURE_SHADER_MODEL,
                &mut sm as *mut _ as *mut c_void,
                size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
            );
            let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
            let _ = self.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                &mut o12 as *mut _ as *mut c_void,
                size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS12>() as u32,
            );
            Ok(Caps {
                mesh_tier: o7.MeshShaderTier.0 as u32,
                wave_lanes_min: o1.WaveLaneCountMin,
                wave_lanes_max: o1.WaveLaneCountMax,
                shader_model_raw: sm.HighestShaderModel.0 as u32,
                enhanced_barriers: o12.EnhancedBarriersSupported.as_bool(),
            })
        }
    }

    fn fence_event_spin(&self) {
        // SAFETY: the fence is owned by `self` and outlives the spin; this only reads
        // the completion value, which is always safe on a live fence.
        unsafe {
            let target = self.fence_value;
            while self.fence.GetCompletedValue() < target {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    pub(crate) fn wait_idle(&mut self) -> Result<()> {
        // SAFETY: queue and fence are owned by `self` and both outlive the call;
        // the signalled value is the monotonically increased local counter.
        unsafe {
            self.fence_value += 1;
            self.queue.Signal(&self.fence, self.fence_value)?;
            self.fence_event_spin();
            Ok(())
        }
    }

    fn render_and_compare(&mut self) -> Result<String> {
        // Both arms render into their own render target; both are copied to
        // readback and compared byte for byte.
        let classic = self.render_control()?;
        let emulated = self.render_emulated()?;
        let mismatch = classic
            .pixels
            .iter()
            .zip(emulated.pixels.iter())
            .filter(|(a, b)| a != b)
            .count();
        let counts_line = emulated
            .counts
            .iter()
            .enumerate()
            .map(|(g, (v, p))| format!("g{g}:v{v}/p{p}"))
            .collect::<Vec<_>>()
            .join(",");
        let expected = workload::expected_counts();
        let counts_ok = emulated.counts == expected;
        let verdict = if mismatch == 0 && counts_ok {
            "PASS"
        } else {
            "FAIL"
        };
        Ok(format!(
            "mesh_tier0_path=emulated control_px={} emulated_px={} mismatch_px={mismatch} counts[{counts_line}] counts_ok={counts_ok} verdict={verdict}",
            classic.pixels.len(),
            emulated.pixels.len()
        ))
    }
}

struct Caps {
    mesh_tier: u32,
    wave_lanes_min: u32,
    wave_lanes_max: u32,
    shader_model_raw: u32,
    enhanced_barriers: bool,
}

impl From<&Caps> for DeviceCaps {
    fn from(c: &Caps) -> Self {
        DeviceCaps {
            mesh_tier: c.mesh_tier,
            wave_lanes_min: c.wave_lanes_min,
            wave_lanes_max: c.wave_lanes_max,
        }
    }
}

pub(crate) struct ArmResult {
    pub(crate) pixels: Vec<u8>,
    pub(crate) counts: Vec<(u32, u32)>,
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

pub(crate) fn compile_shader(source: &str, entry: &str, target: &str) -> Result<Vec<u8>> {
    // SAFETY: `source` is a live byte slice for the duration of the call; the blob
    // out-params are valid pointers to locals written by D3DCompile, and the
    // entry point/target strings are null-terminated literals.
    unsafe {
        let mut blob = None;
        let mut err_blob = None;
        D3DCompile(
            source.as_ptr() as *const c_void,
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR::from_raw(format!("{entry}\0").as_ptr()),
            PCSTR::from_raw(format!("{target}\0").as_ptr()),
            0,
            0,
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
            anyhow!("compile {entry}/{target}: {e} {msg}")
        })?;
        let blob = blob.ok_or_else(|| anyhow!("compile {entry}: no blob"))?;
        Ok(
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
                .to_vec(),
        )
    }
}

pub(crate) fn buffer(
    device: &ID3D12Device,
    size: u64,
    state: D3D12_RESOURCE_STATES,
    heap_type: D3D12_HEAP_TYPE,
) -> Result<ID3D12Resource> {
    // SAFETY: `desc` is a local that outlives the call; the device is alive behind
    // `&self`; the upload heap matches the CPU-write usage the caller performs.
    unsafe {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap_type == D3D12_HEAP_TYPE_DEFAULT
                && state == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: heap_type,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            state,
            None,
            &mut res,
        )?;
        res.ok_or_else(|| anyhow!("buffer creation failed"))
    }
}

pub(crate) fn uav_buffer(device: &ID3D12Device, size: u64) -> Result<ID3D12Resource> {
    // SAFETY: `desc` is a local that outlives the call; the device is alive behind
    // `&self`; the readback resource is created on a heap whose usage matches the
    // copy destination it is later bound to.
    unsafe {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            None,
            &mut res,
        )?;
        res.ok_or_else(|| anyhow!("uav buffer creation failed"))
    }
}

pub(crate) fn upload(device: &ID3D12Device, bytes: &[u8]) -> Result<ID3D12Resource> {
    // SAFETY: the upload-heap resource stays alive in the caller for the whole copy;
    // the mapped pointer is valid for `bytes.len()` bytes of the buffer's first
    // subresource, and the range is written once then unmapped before use.
    unsafe {
        let res = buffer(
            device,
            bytes.len() as u64,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            D3D12_HEAP_TYPE_UPLOAD,
        )?;
        let mut ptr: *mut c_void = std::ptr::null_mut();
        res.Map(0, None, Some(&mut ptr))?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, bytes.len());
        res.Unmap(0, None);
        Ok(res)
    }
}

pub(crate) fn barrier_transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                Subresource: 0,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

pub(crate) fn barrier_uav(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
            }),
        },
    }
}
