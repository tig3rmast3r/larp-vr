//! Symmetric native stereo, based on dariulone/VI-vr-port 824b02d.
//! Only the render replay is imported. LARP owns the camera, NGX, queues and OpenXR.
#![allow(dead_code, unused_variables, unused_assignments, unused_mut)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
macro_rules! vlog { ($($args:tt)*) => {super::super::log_msg(&format!($($args)*))} }
pub(crate) mod decal;
mod detour;
mod game_scanner;
pub(crate) mod local_shadow;
mod math;
mod overlap;
mod ped_hooks;
mod stereo_hooks;
pub(crate) use stereo_hooks::probe_offset;
mod stereo_temporal;
mod vrik;
static READY: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static SEQ: AtomicU64 = AtomicU64::new(1);
static LEDGER: Mutex<[Option<AfwFrameRecord>; 32]> = Mutex::new([None; 32]);
static LAST: Mutex<Option<AfwFrameRecord>> = Mutex::new(None);
type Matrix = [[f32; 4]; 4];
#[derive(Clone, Copy)]
struct AfwFrameRecord {
    game_frame_idx: u32,
    pair: u64,
    tag: u32,
    space: u32,
    prev_tag: Option<u32>,
    cam_eye: [Matrix; 2],
    prev_cam_eye: [Matrix; 2],
    union_cam: Matrix,
    prev_union_cam: Matrix,
    sym_fov: [math::Fovf; 2],
    prev_sym_fov: [math::Fovf; 2],
}
mod afw_state {
    pub(super) use super::AfwFrameRecord;
    use super::*;
    pub fn game_base() -> usize {
        BASE.load(Acquire)
    }
    pub fn is_native_stereo_mode() -> bool {
        READY.load(Acquire) && super::super::native_stereo()
    }
    pub fn is_dual_pass_mode() -> bool {
        is_native_stereo_mode()
    }
    pub fn symmetric_projection_enabled() -> bool {
        true
    }
    pub fn vr_enabled() -> bool {
        is_native_stereo_mode() && super::super::head_tracking_live()
    }
    pub fn world_seen() -> bool {
        current_update_record().is_some()
    }
    const RVA_UPDATE_FRAME_IDX: usize = 0x0ABC_E29C;
    const RVA_RENDER_FRAME_IDX: usize = 0x0ABC_E2A0;

    pub fn read_update_frame_idx() -> u32 {
        let base = game_base();
        if base == 0 {
            return 0;
        }
        // SAFETY: verified retail global counter RVA in `game_scarlett_master.exe`.
        unsafe { ((base + RVA_UPDATE_FRAME_IDX) as *const u32).read_volatile() }
    }

    pub fn read_render_frame_idx() -> u32 {
        let base = game_base();
        if base == 0 {
            return 0;
        }
        // SAFETY: verified retail global counter RVA in `game_scarlett_master.exe`.
        unsafe { ((base + RVA_RENDER_FRAME_IDX) as *const u32).read_volatile() }
    }

    pub fn current_update_record() -> Option<AfwFrameRecord> {
        *LAST.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn lookup_render_record() -> Option<AfwFrameRecord> {
        let idx = read_render_frame_idx();
        let g = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
        (0..=2).find_map(|delta| {
            let k = idx.wrapping_sub(delta);
            g[k as usize % 32]
                .filter(|r| r.game_frame_idx == k && r.space == super::super::local_epoch())
        })
    }
}
pub fn available() -> bool {
    READY.load(Acquire)
}
pub unsafe fn install(base: usize) -> Result<(), String> {
    BASE.store(base, Release);
    unsafe {
        stereo_temporal::install_early_recorder_hooks(base)?;
        stereo_hooks::install(base)?;
    }
    READY.store(true, Release);
    Ok(())
}
static HISTORY_ACTIVE: AtomicBool = AtomicBool::new(false);
static HISTORY_RESET: AtomicBool = AtomicBool::new(true);

pub(crate) fn history_active() -> bool {
    HISTORY_ACTIVE.load(Acquire)
}

fn begin_history_pair() -> bool {
    let next = crate::xr::enabled_at_launch();
    if HISTORY_RESET.swap(false, AcqRel) || history_active() != next {
        overlap::drain();
        crate::xr::drop_temporal_inputs();
        HISTORY_ACTIVE.store(next, Release);
        return true;
    }
    false
}

fn history_tag(frame: u32, eye: usize) -> Option<(usize, u64)> {
    (eye < 2).then(|| (eye, (u64::from(frame) + 1) * 2 + eye as u64))
}

// The viewport near tag is the union camera for the entire update. The two
// dispatches are identified by their actual replay pass and render update.
pub(crate) fn rt_camera(
    mut camera: crate::dlssfg::Camera,
) -> Option<((usize, u64), crate::dlssfg::Camera)> {
    let eye = stereo_hooks::dual_pass_active_pass()? as usize;
    let rec = stereo_hooks::active_stereo_record()?;
    if rec.space != super::local_epoch() || !history_active() {
        return None;
    }
    let tag = history_tag(rec.game_frame_idx, eye)?;
    camera.matrix = rec.cam_eye[eye];
    Some((tag, camera))
}

pub(crate) fn rt_origin() -> Option<[f64; 3]> {
    let origin = stereo_hooks::active_stereo_record()?.union_cam;
    Some(std::array::from_fn(|i| origin[3][i] as f64))
}

#[test]
fn same_update_has_two_unique_dispatches() {
    let l = history_tag(10, 0).unwrap();
    let r = history_tag(10, 1).unwrap();
    assert_eq!(l.1 + 1, r.1);
    assert_eq!(history_tag(11, 0), Some((0, l.1 + 2)));
    assert_eq!(history_tag(11, 1), Some((1, r.1 + 2)));
    assert_ne!(history_tag(12, 0), Some((0, l.1 + 2)));
    assert!(history_tag(0, 2).is_none());
}

pub fn reset() {
    HISTORY_RESET.store(true, Release);
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    LEDGER.lock().unwrap_or_else(|e| e.into_inner()).fill(None);
}
fn eyes(center: Matrix, half: f32) -> [Matrix; 2] {
    [-half, half].map(|shift| {
        let mut eye = center;
        for i in 0..3 {
            eye[3][i] += center[0][i] * shift;
        }
        eye
    })
}
fn camera(frame: Matrix) -> Matrix {
    // The last camera lane packs two signed sector IDs, not a homogeneous coordinate.
    let bytes: [u8; 16] = unsafe { std::mem::transmute(frame[3]) };
    let p = vrik::decode_rage_sector_pos(bytes);
    let [r, f, u, _] = frame;
    [
        [r[0], r[1], r[2], 0.],
        [u[0], u[1], u[2], 0.],
        [-f[0], -f[1], -f[2], 0.],
        [p.x, p.y, p.z, 1.],
    ]
}
pub fn record(center: Matrix, vfov: f32, tag: u32, space: u32) {
    if !afw_state::vr_enabled() || !(1.0..179.).contains(&vfov) {
        return;
    }
    let idx = afw_state::read_update_frame_idx();
    let (w, h) = crate::dlss::output_size().unwrap_or((1, 1));
    let y = vfov.to_radians() * 0.5;
    let x = (y.tan() * w as f32 / h.max(1) as f32).atan();
    let fovs = [math::Fovf {
        angle_left: -x,
        angle_right: x,
        angle_up: y,
        angle_down: -y,
    }; 2];
    // camFrame is right/forward/up. The renderer consumes right/up/back.
    let center = camera(center);
    if !center.iter().flatten().all(|v| v.is_finite()) {
        return;
    }
    let cam = eyes(center, super::ipd_mm() * 0.0005 * super::world_scale());
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let mut g = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
    // The lighting culler uses LAST on the update thread while the replay
    // uses LEDGER later. Both need the same physical camera per pass.
    let prev = g[idx.wrapping_sub(1) as usize % 32]
        .filter(|r| r.game_frame_idx == idx.wrapping_sub(1) && r.space == space);
    let pair = SEQ.fetch_add(1, Relaxed);
    let rec = AfwFrameRecord {
        game_frame_idx: idx,
        pair,
        tag,
        space,
        prev_tag: prev.map(|p| p.tag),
        cam_eye: cam,
        prev_cam_eye: prev.map_or(cam, |p| p.cam_eye),
        union_cam: center,
        prev_union_cam: prev.map_or(center, |p| p.union_cam),
        sym_fov: fovs,
        prev_sym_fov: prev.map_or(fovs, |p| p.sym_fov),
    };
    g[idx as usize % 32] = Some(rec);
    *last = Some(rec);
}
pub(crate) fn present() -> Option<overlap::Present> {
    if !available() {
        return None;
    }
    let (eye, token, _) = stereo_hooks::dual_pass_present_phase()?;
    Some(overlap::Present::new(eye, token))
}
pub(crate) fn present_key() -> Option<(u64, u32)> {
    let (eye, _, rec) = stereo_hooks::dual_pass_present_phase()?;
    Some((rec.pair, eye))
}
pub(super) fn stamp(near: f32) -> Option<super::native_pair::Stamp> {
    let (eye, _, rec) = stereo_hooks::dual_pass_present_phase()?;
    let valid = rec.space == super::local_epoch() && (near.to_bits() & 127) == (rec.tag * 2 + eye);
    valid.then_some(super::native_pair::Stamp {
        pair: rec.pair,
        eye: eye as usize,
        space: rec.space,
    })
}
// Only use a camera from the replay slot that produced this guide.
pub(crate) fn fg_camera(stamp: super::MotionStamp) -> Option<Matrix> {
    let eye = stereo_hooks::dual_pass_active_pass()? as usize;
    let rec = stereo_hooks::active_stereo_record()?;
    if rec.space != super::local_epoch() || rec.game_frame_idx as u64 * 2 + eye as u64 != stamp.recording {
        return None;
    }
    rec.cam_eye.get(eye).copied()
}

pub(crate) fn sr() -> Option<(usize, u32, super::MotionStamp)> {
    if !available() {
        return None;
    }
    let eye = stereo_hooks::dual_pass_active_pass()?;
    let rec = stereo_hooks::active_stereo_record()?;
    let mid = if eye == 1 {
        Some(rec.tag * 2)
    } else {
        rec.prev_tag.map(|t| t * 2 + 1)
    };
    Some((
        eye as usize,
        rec.tag * 2 + eye,
        super::MotionStamp {
            recording: rec.game_frame_idx as u64 * 2 + eye as u64,
            middle: mid.map(|t| t as u8),
        },
    ))
}
#[test]
fn same_instant_eyes_follow_head_roll() {
    let c = [
        [0., 0., 1., 0.],
        [0., 1., 0., 0.],
        [-1., 0., 0., 0.],
        [10., 11., 12., 1.],
    ];
    let [l, r] = eyes(c, 0.032);
    assert_eq!(&l[..3], &r[..3]);
    assert_eq!(l[3][0], r[3][0]);
    assert!((r[3][2] - l[3][2] - 0.064).abs() < 0.00001);
}
