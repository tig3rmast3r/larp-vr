//! Use the two raw AER fields while both are available on the producer.
//! DLSS SR and Alternate Hybrid share one cabin-corrected field.
use super::*;
use crate::host::{HostList, transition, uav_barrier_for};
use std::sync::Arc;

const SHADER: &str = include_str!("../../vr/alternate_cabin.hlsl");

/// Neither endpoint nor the intervening eye may predate a camera change.
pub(super) fn advance(frames: u8, enabled: bool, linked: bool) -> u8 {
    if !enabled { 0 } else if !linked { 1 } else { (frames + 1).min(3) }
}

#[repr(C)]
struct Inputs {
    to_old: [[f32; 4]; 4],
    to_current: [[f32; 4]; 4],
    size: [u32; 2],
    scale: [f32; 2],
    locked: f32,
    limit: f32,
    jitter: [f32; 2],
    history_offset: [f32; 2],
}
const _: () = assert!(size_of::<Inputs>() == 42 * 4);

struct Pipeline {
    measure: ID3D12PipelineState,
    apply: ID3D12PipelineState,
    model: ID3D12Resource,
}

impl Pipeline {
    fn new(device: &ID3D12Device, pass: &Pass) -> Option<Self> {
        let compile = |entry| {
            let code = crate::host::compile(SHADER, entry, s!("cs_5_1")).ok()?;
            make_pso(device, &pass.root, &code)
        };
        Some(Self {
            measure: compile(s!("CS_CabinMeasure"))?,
            apply: compile(s!("CS_CabinApply"))?,
            model: make_uav_tex(device, 4, 1, DXGI_FORMAT_R32_UINT)?,
        })
    }
}

fn depth_at(view: &View, metres: f64, scale: f64) -> f32 {
    (view.to_clip[3][2] / (metres * scale) - view.to_clip[2][2]) as f32
}

pub(super) fn limit(view: &View) -> f32 {
    depth_at(view, 1.35, f64::from(crate::vr::world_scale()))
}

// Called immediately after CS_FixLeft. Reuse its root layout and the
// second half of the same descriptor slot. No readback or depth copy.
pub(super) fn record(
    host: &HostList,
    device: &ID3D12Device,
    pass: &Pass,
    slot: u32,
    pc: &Constants,
    jitter: [f32; 2],
    current: &View,
    old: &View,
    base: &ID3D12Resource,
    latest: &ID3D12Resource,
    middle: &ID3D12Resource,
) -> Option<Arc<ID3D12Resource>> {
    static PIPELINE: OnceLock<Option<Pipeline>> = OnceLock::new();
    let pipe = PIPELINE.get_or_init(|| {
        let result = Pipeline::new(device, pass);
        if result.is_none() {
            crate::vr::log_msg("vr: AER cabin shader unavailable, keeping regular SR motion");
        }
        result
    }).as_ref()?;
    let scale = f64::from(crate::vr::world_scale());
    let inputs = Inputs {
        to_old: pc.m_true,
        to_current: old.clip_to_clip_of(current),
        size: [pc.ren_w, pc.ren_h],
        scale: [pc.mv_scale_x, pc.mv_scale_y],
        locked: depth_at(current, 0.6, scale),
        limit: limit(current),
        jitter,
        history_offset: pc.history_offset,
    };
    let dst = crate::vr::lease_vr_copy(device, base, true, true)?;
    // The host can abandon a snapshot after recording, e.g. on an SR
    // evaluation failure. Keep the lease until this GPU list retires.
    host.hold(Box::new(dst.clone()));
    host.keep(latest);
    host.keep(middle);
    let list = &host.list;
    let cpu = |i| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: pass.cpu + ((slot + i) * pass.step) as usize,
    };
    let table = D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: pass.gpu + u64::from(slot) * u64::from(pass.step),
    };
    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    // SAFETY: all five textures are typed, single-mip 2D resources. The
    // model is entirely local to this pair of dispatches on the SR queue.
    unsafe {
        device.CreateShaderResourceView(base, None, cpu(0));
        device.CreateShaderResourceView(latest, None, cpu(1));
        device.CreateShaderResourceView(middle, None, cpu(2));
        device.CreateUnorderedAccessView(dst.as_ref(), None, None, cpu(3));
        device.CreateUnorderedAccessView(&pipe.model, None, None, cpu(4));
        list.ResourceBarrier(&[transition(&dst, srv, uav), transition(&pipe.model, srv, uav)]);
        list.SetComputeRoot32BitConstants(0, 42, (&inputs as *const Inputs).cast(), 0);
        list.SetComputeRootDescriptorTable(1, table);
        list.SetPipelineState(&pipe.measure);
        list.Dispatch(1, 1, 1);
        list.ResourceBarrier(&[uav_barrier_for(&pipe.model)]);
        list.SetPipelineState(&pipe.apply);
        list.Dispatch(pc.ren_w.div_ceil(8), pc.ren_h.div_ceil(8), 1);
        list.ResourceBarrier(&[transition(&dst, uav, srv), transition(&pipe.model, uav, srv)]);
    }
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let n = COUNT.fetch_add(1, Relaxed);
    if n % 600 == 0 {
        crate::vr::log_msg(&format!(
            "vr: AER cabin motion recorded for SR #{} ({}x{}, first person, scale={scale:.2})",
            n + 1, pc.ren_w, pc.ren_h,
        ));
    }
    Some(dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_endpoints_and_the_middle_eye_must_be_in_the_vehicle() {
        let mut frames = 0;
        for (enabled, linked, expected) in [
            (true, true, 1), (true, true, 2), (true, true, 3), (true, true, 3),
            (false, true, 0), (true, true, 1), (true, false, 1),
            (true, true, 2), (true, true, 3), (false, false, 0),
        ] {
            frames = advance(frames, enabled, linked);
            assert_eq!(frames, expected);
        }
    }

    #[test]
    fn distance_limits_track_the_render_projection_and_world_scale() {
        let camera = crate::dlssfg::Camera {
            matrix: std::array::from_fn(|i| std::array::from_fn(|j| if i == j { 1.0 } else { 0.0 })),
            near: 0.1, far: 1000.0, fov_degrees: 90.0, aspect: 1.1,
        };
        let view = View::of(&camera, [1000.0, 0.1], 90f32.to_radians(), true).unwrap();
        for scale in [0.25, 1.0, 3.0] {
            for distance in [0.6, 1.35] {
                let z = f64::from(depth_at(&view, distance, scale));
                let recovered = 100.0 / (999.9 * z + 0.1);
                assert!((recovered - distance * scale).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn cabin_shader_entries_use_the_sr_root_layout() {
        let layout = |s: &'static str| s.lines().find(|line| line.starts_with("#define RS ")).unwrap();
        assert_eq!(layout(SHADER), layout(SOURCE));
        for entry in [s!("CS_CabinMeasure"), s!("CS_CabinApply")] {
            crate::host::compile(SHADER, entry, s!("cs_5_1")).unwrap();
        }
    }
}

#[cfg(test)]
mod gpu_test;
