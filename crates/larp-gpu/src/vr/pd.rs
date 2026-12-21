use super::*;
use std::ffi::c_void;

static LAST_STATUS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

unsafe extern "C" {
    fn larp_pd_invalidate();
    fn larp_pd_warp(
        device: *mut c_void,
        queue: *mut c_void,
        list: *mut c_void,
        color: *mut c_void,
        depth: *mut c_void,
        motion: *mut c_void,
        rw: u32,
        rh: u32,
        matrix: *const f32,
        fov: f32,
        near: f32,
        far: f32,
        baseline: f32,
        sx: f32,
        sy: f32,
        eye: i32,
        seq: u64,
        out: *mut *mut c_void,
        jx: f32,
        jy: f32,
        jittered: i32,
        prior: *mut c_void,
        prior_depth: *mut c_void,
        cutoff: f32,
        old_x: f32,
        old_y: f32,
        refl_params: *const f32,
    ) -> i32;
}

/// Begin a new AFW history on the VR worker after the display fence retires.
pub(super) fn invalidate() {
    // SAFETY: the single VR worker also owns all calls to record and interpolate.
    unsafe { larp_pd_invalidate() };
    LAST_STATUS.store(0, Ordering::Relaxed);
}

pub(super) fn bypass_distance() -> f32 {
    let base = match afw_near() {
        0 => 0.,
        n => (n + 1) as f32 * 0.25 * world_scale(),
    };
    // Independent vehicle-only cockpit bypass (1.35 m) so dashboard, A-pillars, and
    // side/rearview mirrors can use the real eye even when `afw_near` is Off on foot.
    if in_vehicle() && afw_near_veh() != 0 {
        base.max(1.35 * world_scale())
    } else {
        base
    }
}

/// Only called on the single VR worker, after its previous submission has retired.
pub(super) fn record(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    list: &ID3D12GraphicsCommandList,
    color: &ID3D12Resource,
    d: &DepthSnapshot,
    c: &StereoConstants,
    prior: &ID3D12Resource,
    old: &DepthSnapshot,
) -> Option<ID3D12Resource> {
    if !d.depth_inverted || c.asw_stale_eye > 1 {
        return None;
    }
    let depth = d.depth.as_ref()?;
    let motion = d.motion.as_ref()?;
    let cam = d.cam_mtx.as_ref()?;
    let mut out = std::ptr::null_mut();
    let distance = bypass_distance();
    let prior_depth = old.depth.as_ref()?;
    let cutoff = if distance > 0. && old.render == d.render
        && unsafe { prior_depth.GetDesc().Format == depth.GetDesc().Format
            && prior.GetDesc().Format == color.GetDesc().Format }
    {
        d.near / distance
    } else { 0. };
    let mut refl_params = [0f32; 17];
    let refl_mode = hybrid_reflect();
    if old.seq != d.seq && old.render == d.render {
        if let Some(b) = old.cam_mtx {
            let current = 1 - c.asw_stale_eye as usize;
            let base = if current == 0 { c.afw_baseline } else { -c.afw_baseline };
            let a = *cam;
            let diff: [f32; 3] = std::array::from_fn(|i| a[3][i] + base * a[0][i] - b[3][i]);
            let dot = |x: &[f32], y: &[f32]| x[0] * y[0] + x[1] * y[1] + x[2] * y[2];
            if dot(&diff, &diff) < 25. && dot(&a[2], &b[2]) > 0.90 {
                let half = (d.fov_rad * 0.5).tan();
                let desc = unsafe { color.GetDesc() };
                let (w, h) = (desc.Width as f32, desc.Height as f32);
                for i in 0..3 {
                    for j in 0..3 {
                        refl_params[4 * i + j] = dot(&a[j], &b[i]);
                    }
                    refl_params[4 * i + 3] = dot(&diff, &b[i]);
                }
                refl_params[12] = half * w / h;
                refl_params[13] = half;
                refl_params[14] = -base * h / (2. * half * d.near);
                refl_params[15] = d.near;
                refl_params[16] = match refl_mode {
                    0 => 0.,
                    1 => 1.,
                    _ => 2.,
                };
            }
        }
    }
    // SAFETY: the bridge records synchronously and retains only its own textures.
    // The VR worker holds the current and prior inputs through fence completion.
    let status = unsafe {
        larp_pd_warp(
            device.as_raw(),
            queue.as_raw(),
            list.as_raw(),
            color.as_raw(),
            depth.as_raw(),
            motion.as_raw(),
            d.render[0],
            d.render[1],
            cam.as_ptr().cast(),
            d.fov_rad,
            d.near,
            d.far,
            c.afw_baseline,
            d.motion_scale[0],
            d.motion_scale[1],
            1 - c.asw_stale_eye as i32,
            d.seq,
            &mut out,
            d.jitter[0],
            d.jitter[1],
            i32::from(d.vectors_jittered),
            prior.as_raw(), prior_depth.as_raw(), cutoff, old.jitter[0], old.jitter[1],
            refl_params.as_ptr(),
        )
    };
    let state = status.min(1);
    if LAST_STATUS.swap(state, Ordering::Relaxed) != state {
        let describe = |t: &ID3D12Resource| {
            let desc = unsafe { t.GetDesc() };
            format!("{}x{}/fmt{}", desc.Width, desc.Height, desc.Format.0)
        };
        vr_log(&format!(
            "vr: PureDark inputs color={} depth={} motion={} render={}x{} fov={:.2} near={:.5} baseline={:.2}mm",
            describe(color), describe(depth), describe(motion), d.render[0], d.render[1],
            d.fov_rad.to_degrees(), d.near, c.afw_baseline * 1000.0
        ));
        if status > 0 {
            vr_log(&format!("vr: PureDark UEVR AFW beta 6 active, full-resolution guides, MV scale={:?}, jittered={}", d.motion_scale, d.vectors_jittered));
        } else {
            vr_log(&format!(
                "vr: PureDark unavailable ({status}), using native AFW"
            ));
        }
    }
    if status <= 0 || out.is_null() {
        return None;
    }
    // Plugin owns the output. Clone the borrowed COM pointer for the recording.
    unsafe { ID3D12Resource::from_raw_borrowed(&out).cloned() }
}

pub(super) fn interpolate(
    state: &mut crate::dlssfg::afw::Interpolator,
    list: &ID3D12GraphicsCommandList,
    d: &DepthSnapshot,
    c: &StereoConstants,
) -> Option<[ID3D12Resource; 2]> {
    unsafe extern "C" {
        fn larp_pd_pair(seq: u64, eye: i32, out: *mut *mut c_void) -> bool;
    }
    let current = 1 - c.asw_stale_eye as usize;
    let mut raw = [std::ptr::null_mut(); 5];
    // SAFETY: only the VR worker accesses the plugin, which retains all five
    // textures until at least the next frame's fence wait.
    if !unsafe { larp_pd_pair(d.seq, current as i32, raw.as_mut_ptr()) } {
        state.guide_gap();
        return None;
    }
    let [Some(l), Some(r), Some(ld), Some(rd), Some(mv)] =
        raw.each_ref().map(|ptr| unsafe { ID3D12Resource::from_raw_borrowed(ptr) })
    else { return None };
    state.record(list, crate::dlssfg::afw::Pair {
        color: [l, r], depth: [ld, rd], motion: mv,
        camera: crate::dlssfg::Camera {
            matrix: d.cam_mtx?, near: d.near, far: d.far,
            fov_degrees: d.fov_rad.to_degrees(), aspect: c.src_w as f32 / c.src_h as f32,
        },
        current, baseline: c.afw_baseline, seq: d.seq,
        vectors: false,
    })
}
