//! DLSS-G guides for OSR. Color is already HUD-less and ready for NGX.
//! This path never initializes PureDark or writes either color texture.
use super::{DepthSnapshot, stereo, vr_log};
use crate::dlssfg::{
    Camera,
    afw::{Interpolator, Pair},
};
use crate::host::{self, transition};
use std::mem::ManuallyDrop;
use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
use windows::core::s;

const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

// Use the active render rectangle and each eye's own sample jitter. Nearest
// depth keeps the two surfaces separate at a silhouette. Post-reconstruction
// DLSS-G derives temporal motion from optical flow, so no stereo motion leaks in.
const SHADER: &str = r#"
Texture2D<float> leftZ : register(t0);
Texture2D<float> rightZ : register(t1);
RWTexture2D<float> outLeft : register(u0);
RWTexture2D<float> outRight : register(u1);
RWTexture2D<float2> motion : register(u2);
cbuffer Params : register(b0) {
    uint2 renderSize;
    uint2 outputSize;
    float2 jitterL;
    float2 jitterR;
};
[numthreads(8,8,1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= outputSize)) return;
    float2 p = (float2(id.xy) + 0.5) * float2(renderSize) / float2(outputSize);
    int2 last = int2(renderSize) - 1;
    int2 l = clamp(int2(floor(p - jitterL)), 0, last);
    int2 r = clamp(int2(floor(p - jitterR)), 0, last);
    outLeft[id.xy] = leftZ.Load(int3(l, 0));
    outRight[id.xy] = rightZ.Load(int3(r, 0));
    motion[id.xy] = 0;
}
"#;

pub(crate) struct Guides {
    size: [u32; 2],
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    out: [ID3D12Resource; 3],
}

impl Guides {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Self, String> {
        let range = |kind, count, offset| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: offset,
        };
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 3, 2),
        ];
        let table = D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 2,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        };
        let root =
            host::root_signature_from_params(device, &[host::root_param_constants(0, 8), table])
                .map_err(|e| format!("guide root signature {e}"))?;
        let bc = host::compile(SHADER, s!("main"), s!("cs_5_1"))
            .map_err(|e| format!("guide shader {e}"))?;
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bc.as_ptr().cast(),
                BytecodeLength: bc.len(),
            },
            ..Default::default()
        };
        // SAFETY: the root and shader bytecode remain live through pipeline creation.
        let result = unsafe { device.CreateComputePipelineState(&desc) };
        drop(ManuallyDrop::into_inner(desc.pRootSignature));
        let pipeline = result.map_err(|e| format!("guide pipeline {e}"))?;
        let heap = unsafe {
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 5,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
        }
        .map_err(|e| format!("guide heap {e}"))?;
        let texture = |format| {
            stereo::create_default_resource(
                device,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(size[0]),
                    Height: size[1],
                    MipLevels: 1,
                    DepthOrArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    ..Default::default()
                },
                READ,
            )
        };
        let out = [
            texture(DXGI_FORMAT_R32_FLOAT)?,
            texture(DXGI_FORMAT_R32_FLOAT)?,
            texture(DXGI_FORMAT_R16G16_FLOAT)?,
        ];
        vr_log(&format!(
            "vr: OSR DLSS FG guides {}x{}, reverse-Z per eye, optical flow",
            size[0], size[1]
        ));
        Ok(Self {
            size,
            root,
            pipeline,
            heap,
            out,
        })
    }

    fn record(
        &self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList,
        eyes: [&DepthSnapshot; 2],
    ) -> Result<[ID3D12Resource; 3], &'static str> {
        let [rw, rh] = eyes[0].render;
        let [w, h] = self.size;
        // SAFETY: the VR worker retires the prior list before reusing this table.
        // The worker retains both input snapshots and the interpolator through its fence.
        unsafe {
            let start = self.heap.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let handle = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: start + step * i,
            };
            for (i, eye) in eyes.iter().enumerate() {
                let depth = eye.depth.as_deref().ok_or("missing depth")?;
                let d = depth.GetDesc();
                if d.Width < u64::from(rw)
                    || d.Height < rh
                    || d.SampleDesc.Count != 1
                    || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                    || d.DepthOrArraySize != 1
                {
                    return Err("invalid depth extent");
                }
                let format = match d.Format {
                    DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_R32_FLOAT => DXGI_FORMAT_R32_FLOAT,
                    DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R16_UNORM => DXGI_FORMAT_R16_UNORM,
                    DXGI_FORMAT_R16_FLOAT => DXGI_FORMAT_R16_FLOAT,
                    DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_R24_UNORM_X8_TYPELESS => {
                        DXGI_FORMAT_R24_UNORM_X8_TYPELESS
                    }
                    DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS => {
                        DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
                    }
                    _ => return Err("unsupported depth format"),
                };
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV {
                            MipLevels: 1,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(depth, Some(&srv), handle(i));
            }
            for (i, tex) in self.out.iter().enumerate() {
                device.CreateUnorderedAccessView(tex, None, None, handle(i + 2));
            }
            let params = [
                rw,
                rh,
                w,
                h,
                eyes[0].jitter[0].to_bits(),
                eyes[0].jitter[1].to_bits(),
                eyes[1].jitter[0].to_bits(),
                eyes[1].jitter[1].to_bits(),
            ];
            list.ResourceBarrier(&self.out.each_ref().map(|t| transition(t, READ, WRITE)));
            list.SetDescriptorHeaps(&[Some(self.heap.clone())]);
            list.SetComputeRootSignature(&self.root);
            list.SetComputeRoot32BitConstants(0, 8, params.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, self.heap.GetGPUDescriptorHandleForHeapStart());
            list.SetPipelineState(&self.pipeline);
            list.Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
            list.ResourceBarrier(&self.out.each_ref().map(|t| transition(t, WRITE, READ)));
        }
        Ok(self.out.clone())
    }
}

pub(super) fn interpolate(
    post: &mut Interpolator,
    list: &ID3D12GraphicsCommandList,
    fresh: &DepthSnapshot,
    old: &DepthSnapshot,
    c: &stereo::StereoConstants,
    pair: [&ID3D12Resource; 2],
) -> Option<[ID3D12Resource; 2]> {
    let size = [c.src_w, c.src_h];
    if fresh.reset
        || c.asw_stale_eye > 1
        || size.contains(&0)
        || fresh.render.contains(&0)
        || !fresh.depth_inverted
        || !old.depth_inverted
        || old.render != fresh.render
        || old.seq.checked_add(1) != Some(fresh.seq)
    {
        post.interrupt();
        return None;
    }
    let Some(matrix) = fresh.cam_mtx else {
        post.interrupt();
        return None;
    };
    if let Some(result) = post.osr_refresh(fresh.seq) {
        return result;
    }
    let current = 1 - c.asw_stale_eye as usize;
    let eyes = if current == 0 {
        [fresh, old]
    } else {
        [old, fresh]
    };
    let mut prepare = || -> Result<_, String> {
        let device = &host::host().ok_or("device unavailable")?.device;
        for color in pair {
            let d = unsafe { color.GetDesc() };
            if d.Width != u64::from(size[0]) || d.Height != size[1] {
                return Err("OSR pair dimensions do not match".into());
            }
        }
        // Cache initialization failures too. A failing shader or allocation
        // must never be retried on each headset refresh.
        let guides = post
            .osr_guides
            .get_or_insert_with(|| Guides::new(device, size))
            .as_ref()
            .map_err(Clone::clone)?;
        if guides.size != size {
            return Err("resolution changed, restart required".into());
        }
        Ok(guides.record(device, list, eyes)?)
    };
    let [left, right, motion] = match prepare() {
        Ok(guides) => guides,
        Err(reason) => {
            post.osr_unavailable(&reason);
            return None;
        }
    };
    // Same NON_PIXEL_SHADER_RESOURCE input contract as Kestrel Hybrid.
    post.record(
        list,
        Pair {
            color: pair,
            depth: [&left, &right],
            motion: &motion,
            vectors: false,
            current,
            baseline: c.afw_baseline,
            seq: fresh.seq,
            camera: Camera {
                matrix,
                near: super::ofxr_osr::projection_near(fresh.near),
                far: fresh.far,
                fov_degrees: fresh.fov_rad.to_degrees(),
                aspect: size[0] as f32 / size[1] as f32,
            },
        },
    )
}

// Run in a separate process with the OSR files and D3D12/ next to the test exe.
// The test uses synthetic textures only. No XR session or game process.
#[test]
#[ignore = "requires bundled OSR, NVIDIA DLSS-G and LARP_DLSS_PATH"]
fn post_osr_gpu() {
    check_osr_generator(Probe::Dlss);
}

#[test]
#[ignore = "requires bundled OSR and NVIDIA OFA. Run in isolation"]
fn post_osr_optical_gpu() {
    check_osr_generator(Probe::Optical);
}

#[test]
#[ignore = "requires bundled OSR and PureDark on D3D12. Run in isolation"]
fn live_framework_gpu() {
    check_osr_generator(Probe::Switch);
}

#[test]
#[ignore = "requires bundled OSR, PureDark and NVIDIA OFA. Run in isolation"]
fn live_framework_ofa_gpu() {
    check_osr_generator(Probe::SwitchOfa);
}

#[cfg(test)]
enum Probe { Dlss, Optical, Switch, SwitchOfa }

#[cfg(test)]
fn check_osr_generator(probe: Probe) {
    use std::sync::Arc;
    use windows::core::Interface;

    let switching = matches!(probe, Probe::Switch | Probe::SwitchOfa);
    let optical = matches!(probe, Probe::Optical);
    super::set_reconstruction_framework(1);
    super::set_stereo_mode(if matches!(probe, Probe::Switch) { 2 } else { 5 });
    super::set_fps_lock_mode(1);
    // The test runner lacks the two Agility SDK data exports of larp.exe.
    unsafe {
        let mut sdk: Option<ID3D12SDKConfiguration> = None;
        D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut sdk).unwrap();
        sdk.unwrap().SetSDKVersion(620, s!(".\\D3D12\\")).unwrap();
    }
    let device = &host::offline_host().unwrap().device;
    if matches!(probe, Probe::Dlss) {
        println!("{}", crate::dlss::prepare().unwrap());
    }
    let mut osr_controller = super::ofxr_osr::Controller::default();
    osr_controller.initialize();
    let mut post = Interpolator::default();
    let mut held = Vec::new();
    let tex = |format, width, height| {
        stereo::create_default_resource(
            device,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            },
            READ,
        )
        .unwrap()
    };
    let color = tex(DXGI_FORMAT_R8G8B8A8_UNORM, 1920, 1080);
    let mut previous = None;
    let mut generated = 0;
    unsafe {
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&Default::default()).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
        let length = match probe {
            Probe::Dlss => 8, Probe::Optical => 4, Probe::Switch => 16, Probe::SwitchOfa => 180,
        };
        let mut ofa = matches!(probe, Probe::SwitchOfa).then(|| {
            // Supply a synthetic 90 Hz interval for the opt-in timing counters.
            super::DISPLAY_PERIOD_NS.store(11_111_111, std::sync::atomic::Ordering::Relaxed);
            super::set_pacing_trace(1);
            super::framegen::set_backend(1);
            super::framegen::set_multiplier(4);
            super::framegen::Controller::new(super::framegen::Settings::selected().unwrap())
        });
        let mut switch_next = false;
        let mut first = 1;
        let mut first_pair = true;
        for seq in 1..=length {
            let eye = ((seq - 1) % 2) as u32;
            let x = if eye == 0 { -0.034 } else { 0.034 };
            let f = DepthSnapshot {
                reset: false,
                depth: Some(Arc::new(tex(DXGI_FORMAT_R32G8X24_TYPELESS, 968, 544))),
                motion: Some(Arc::new(tex(DXGI_FORMAT_R16G16_FLOAT, 968, 544))),
                render: [960, 540],
                motion_scale: [1., 1.],
                jitter: [0.25, -0.125],
                vectors_jittered: false,
                depth_inverted: true,
                near: f32::from_bits((0.05_f32.to_bits() & !127) | (seq as u32) << 1 | eye),
                far: 1000.,
                fov_rad: 80_f32.to_radians(),
                seq,
                cam_mtx: Some([
                    [1., 0., 0., 0.],
                    [0., 1., 0., 0.],
                    [0., 0., 1., 0.],
                    [x, 0., 0., 1.],
                ]),
            };
            let c = stereo::StereoConstants {
                src_w: 1920,
                src_h: 1080,
                asw_stale_eye: 1 - eye,
                afw_baseline: 0.068,
                ..Default::default()
            };
            let alloc: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .unwrap();
            if switch_next || (matches!(probe, Probe::Switch) && matches!(seq, 5 | 9 | 13)) {
                assert_eq!(fence.GetCompletedValue(), seq - 1);
                super::set_reconstruction_framework(u32::from(!super::osr_selected()));
                super::pd::invalidate();
                osr_controller.detach();
                post = Default::default();
                if let Some(fg) = &mut ofa { fg.interrupt(); }
                switch_next = false;
                first = seq;
                first_pair = true;
                assert!(!osr_controller.has_inputs());
            }
            let other = if super::osr_selected() {
                let result = osr_controller.render(device, &queue, &fence, seq - 1, &color, &f, &c, 22., &mut held);
                assert_eq!(result.is_some(), seq >= first + 2, "OSR guide {seq}");
                result
            } else {
                let result = super::pd::record(device, &queue, &list, &color, &f, &c,
                    &color, previous.as_ref().unwrap());
                assert!(result.is_some(), "AFW guide {seq}");
                result
            };
            if let Some(fg) = &mut ofa {
                if let Some(other) = &other {
                    // Capture AFW on its own list, just as in the display worker.
                    let mut prepass = None;
                    if !super::osr_selected() {
                        list.ResourceBarrier(&[transition(other, D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE, READ)]);
                        list.Close().unwrap();
                        queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                        prepass = Some(super::ahead::command_pair(device).unwrap());
                    }
                    let pair = if eye == 0 { [&color, other] } else { [other, &color] };
                    let output = fg.interpolate(device, &queue, &f, eye, c.afw_baseline, pair);
                    assert!(!super::framegen::unavailable());
                    if first_pair {
                        assert!(output.is_none(), "old generated frame escaped after the switch");
                        first_pair = false;
                    }
                    if let Some((_, t)) = output {
                        assert_eq!(t, 0.25);
                        generated += 1;
                        fg.report_timing(seq);
                        println!("OFA 4x phase={generated} osr={} first={first} generated={seq}", super::osr_selected());
                        // Deliberately leave two queued fractions to discard at the switch.
                        switch_next = true;
                    }
                    if let Some((allocator, restore)) = &prepass {
                        restore.Reset(allocator, None).unwrap();
                        restore.ResourceBarrier(&[transition(other, READ, D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE)]);
                        restore.Close().unwrap();
                        queue.ExecuteCommandLists(&[Some(restore.cast().unwrap())]);
                    } else {
                        list.Close().unwrap();
                    }
                    queue.Signal(&fence, seq).unwrap();
                    fence.SetEventOnCompletion(seq, Default::default()).unwrap();
                    device.GetDeviceRemovedReason().unwrap();
                    held.clear();
                    previous = Some(f);
                    if generated == 4 { return; }
                    std::thread::sleep(std::time::Duration::from_millis(23));
                    continue;
                }
            } else if switching {
                println!("seq={seq} osr={} reconstructed={}", super::osr_selected(), other.is_some());
            } else if let Some(other) = other.as_ref() {
                let pair = if eye == 0 {
                    [&color, other]
                } else {
                    [other, &color]
                };
                if optical && seq == 4 {
                    // Exercise the same borrowed real/reconstructed textures through
                    // the Rust ABI at each OFA resolution and multiplier. No XR session is needed.
                    queue.Signal(&fence, seq).unwrap();
                    fence.SetEventOnCompletion(seq, Default::default()).unwrap();
                    super::framegen::set_backend(1);
                    let mut tick = seq;
                    for resolution in [25, 50] {
                        super::framegen::set_ofa_resolution(resolution);
                        for multiplier in 2..=4 {
                            super::framegen::set_multiplier(multiplier);
                            assert_eq!(super::fps_lock_mode(), multiplier - 1);
                            let requested = super::framegen::Settings::selected().unwrap();
                            let mut fg = super::framegen::Controller::new(requested);
                            let mut frames = 0;
                            let mut next = f.clone();
                            for k in 0..180 {
                                next.seq += 1;
                                let eye = (k % 2) as u32;
                                let mut output = fg.interpolate(device, &queue, &next, eye, c.afw_baseline, pair);
                                tick += 1;
                                queue.Signal(&fence, tick).unwrap();
                                fence.SetEventOnCompletion(tick, Default::default()).unwrap();
                                device.GetDeviceRemovedReason().unwrap();
                                assert!(!super::framegen::unavailable(), "OFA {resolution}% {multiplier}x");
                                if output.is_some() {
                                    for step in 1..multiplier {
                                        let (images, fraction) = output.take().unwrap();
                                        assert_eq!(fraction, step as f32 / multiplier as f32);
                                        assert_ne!(images[0].as_raw(), images[1].as_raw());
                                        for image in &images {
                                            let desc = image.GetDesc();
                                            assert_eq!((desc.Width, desc.Height), (1920, 1080));
                                        }
                                        output = fg.interpolate(device, &queue, &next, eye, c.afw_baseline, pair);
                                    }
                                    assert!(output.is_none());
                                    frames += 1;
                                    if frames == 2 { break; }
                                }
                                std::thread::sleep(std::time::Duration::from_millis(55));
                            }
                            println!("OSR OFA {resolution}% {multiplier}x complete batches={frames}");
                            assert_eq!(frames, 2);
                        }
                    }
                    return;
                } else if !optical {
                    let result = interpolate(&mut post, &list, &f, previous.as_ref().unwrap(), &c, pair);
                    generated += usize::from(result.is_some());
                }
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, seq).unwrap();
            fence.SetEventOnCompletion(seq, Default::default()).unwrap();
            device.GetDeviceRemovedReason().unwrap();
            held.clear();
            previous = Some(f);
        }
    }
    if matches!(probe, Probe::SwitchOfa) { panic!("OFA completed only {generated} phases"); }
    if switching { return; }
    println!(
        "OSR pairs=6, generated={generated}, resets={:?}",
        post.take_resets()
    );
    assert!(generated > 0);
}
