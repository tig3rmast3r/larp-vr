//! True in-engine 6DoF VR camera + decoupled aim-vs-head view hook for the title (build 1.0.2.1).
//!
//! Hooks `CViewportGame::PropagateFromCamFrame` (`RVA 0x04A2_47E0`), which has a single caller
//! (`0x00A81B24`) that copies the global published `camFrame` (`0x14A02CF40`) onto the stack,
//! propagates it into `CViewportGame`, and immediately `memcpy`s the resulting `grcViewport`
//! into `g_frame_viewports_q[VP_IDX_A]`.
//!
//! Because `rcx` points to the local stack copy of `camFrame` (rows `[0]=right, [1]=forward,
//! [2]=up, [3]=position`, world Z-up):
//! - Translating `camFrame[3]` gives true in-engine 6DoF head position without touching shadow
//!   cascades, minimaps, or cubemaps.
//! - Rotating `camFrame[0..3]` by `vr::view_decouple_yp()` decouples the drawn head view from
//!   the game's global `camFrame` (`0x14A02CF40`), which aiming, weapons, and the crosshair read —
//!   letting right-hand VR motion controls aim the gun without moving your head camera!

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

/// RVA of `CViewportGame::PropagateFromCamFrame(camFrame* frame, camBaseCamera* cam, CViewportGame* vp)`.
const PROPAGATE_CAM_FRAME_RVA: usize = 0x04A2_47E0;
/// `41 56 56 57 53 48 83 EC 48` = `push r14; push rsi; push rdi; push rbx; sub rsp, 48h` (9 bytes, zero RIP-rel).
const PROPAGATE_CAM_FRAME_PROLOGUE: [u8; 9] = [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x48];
/// RVA of the title's global published `camFrame` (`0x14A02CF40`, read by hair/cloth/groom & camera-to-viewport).
const GLOBAL_CAM_FRAME_RVA: usize = 0x0A02_CF40;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIG: AtomicUsize = AtomicUsize::new(0);
static LOGGED_FIRST_6DOF: AtomicBool = AtomicBool::new(false);
static LOGGED_FIRST_AER: AtomicBool = AtomicBool::new(false);
static AIM_ANCHOR_BASIS: Mutex<Option<[[f32; 4]; 3]>> = Mutex::new(None);
static AIM_RECENTER_GEN: AtomicU32 = AtomicU32::new(0);
static AIM_PREV_GTA_YAW: Mutex<Option<f32>> = Mutex::new(None);
#[derive(Clone, Copy)]
struct FpAnchor {
    anchor_yaw: f32,
    prev_gta_yaw: f32,
    recenter_gen: u32,
}
static FP_ANCHOR: Mutex<Option<FpAnchor>> = Mutex::new(None);
/// The drawn view's yaw on the last motion-aim frame. When LT is released the first-person anchor
/// resumes from it, so the world stays where it was in the headset instead of snapping to the
/// game camera the gun had turned (each snap left the view a few degrees off the HMD).
static LAST_DECOUPLED_YAW: Mutex<Option<f32>> = Mutex::new(None);
/// Latched `(HeadDriveState, six_dof_offset)` from Pass 0 (Left eye) of Synced Sequential Stereo,
/// reused verbatim on Pass 1 (Right eye, `dt = 0`) so BOTH eyes render from the exact same head
/// orientation & 6DoF position (matching `atw_render_q = stamped_l` with 0.00 deg error!).
static SYNCED_PASS0_STATE: Mutex<Option<(larp_gpu::vr::HeadDriveState, [f32; 3])>> = Mutex::new(None);
/// Last `(written_pos, applied_delta)` written to `GLOBAL_CAM_FRAME_RVA` so we never accumulate drift.
static LAST_GLOBAL_SHIFT: Mutex<Option<([f32; 3], [f32; 3])>> = Mutex::new(None);
/// Timestamp of the last VR melee swing so the camera stays tightly tethered to the head
/// through the punch lunge/follow-through animation.
static LAST_MELEE_SWING: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// `LARP_VR_VEH_TILT=0..1`: fraction of vehicle pitch inherited by the VR cockpit camera
/// (0.0 = locked level horizon, 0.35 = gentle slope feel, 1.0 = full cabin pitch, default).
fn veh_tilt() -> f32 {
    static TILT: OnceLock<f32> = OnceLock::new();
    *TILT.get_or_init(|| {
        std::env::var("LARP_VR_VEH_TILT")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .map_or(1.0, |v| v.clamp(0.0, 1.0))
    })
}

type PropagateCamFrameFn = unsafe extern "C" fn(*mut [[f32; 4]; 4], *mut u8, *mut u8);

#[inline]
fn wrap_pi(mut a: f32) -> f32 {
    while a > std::f32::consts::PI {
        a -= std::f32::consts::TAU;
    }
    while a < -std::f32::consts::PI {
        a += std::f32::consts::TAU;
    }
    a
}

#[inline]
fn rot_z(v: [f32; 4], cos_y: f32, sin_y: f32) -> [f32; 4] {
    [
        v[0] * cos_y - v[1] * sin_y,
        v[0] * sin_y + v[1] * cos_y,
        v[2],
        v[3],
    ]
}

#[inline]
fn norm3(v: [f32; 4]) -> Option<[f32; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len > 1e-5 && len.is_finite() {
        Some([v[0] / len, v[1] / len, v[2] / len])
    } else {
        None
    }
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Computes the VR camera basis inside a vehicle/aircraft, inheriting BOTH
/// pitch and roll scaled by `tilt_scale` (`LARP_VR_VEH_TILT`, default `1.0`).
/// Applies OpenXR head `(yaw, pitch)` in the cockpit's local frame so looking
/// left/right/up/down stays aligned with the banked cabin and never suffers
/// gimbal lock during steep climbs, dives, or inverted flight.
fn vehicle_basis(f: &[[f32; 4]; 4], hd_yaw: f32, hd_pitch: f32, tilt_scale: f32) -> Option<[[f32; 4]; 3]> {
    let r_g = norm3(f[0])?;
    let f_g = norm3(f[1])?;
    let u_g = norm3(f[2])?;
    let scale = tilt_scale.clamp(0.0, 1.0);

    let (r0, f0, u0) = if scale >= 0.999 {
        (r_g, f_g, u_g)
    } else {
        let hlen = (f_g[0] * f_g[0] + f_g[1] * f_g[1]).sqrt();
        if hlen <= 1e-4 {
            (r_g, f_g, u_g)
        } else {
            let hfwd = [f_g[0] / hlen, f_g[1] / hlen, 0.0];
            let hright = [hfwd[1], -hfwd[0], 0.0];
            let hup = [0.0, 0.0, 1.0];
            if scale <= 0.001 {
                (hright, hfwd, hup)
            } else {
                let game_pitch = f_g[2].clamp(-1.0, 1.0).asin();
                let (sp0, cp0) = game_pitch.sin_cos();
                let u_lvl = [
                    hup[0] * cp0 - hfwd[0] * sp0,
                    hup[1] * cp0 - hfwd[1] * sp0,
                    hup[2] * cp0 - hfwd[2] * sp0,
                ];
                let game_roll = dot3(u_g, hright).atan2(dot3(u_g, u_lvl));
                let pitch = (game_pitch * scale).clamp(-1.45, 1.45);
                let roll = game_roll * scale;
                let (sp, cp) = pitch.sin_cos();
                let (sr, cr) = roll.sin_cos();
                let f_p = [
                    hfwd[0] * cp + hup[0] * sp,
                    hfwd[1] * cp + hup[1] * sp,
                    hfwd[2] * cp + hup[2] * sp,
                ];
                let u_p = [
                    hup[0] * cp - hfwd[0] * sp,
                    hup[1] * cp - hfwd[1] * sp,
                    hup[2] * cp - hfwd[2] * sp,
                ];
                let r_s = [
                    hright[0] * cr - u_p[0] * sr,
                    hright[1] * cr - u_p[1] * sr,
                    hright[2] * cr - u_p[2] * sr,
                ];
                let u_s = [
                    u_p[0] * cr + hright[0] * sr,
                    u_p[1] * cr + hright[1] * sr,
                    u_p[2] * cr + hright[2] * sr,
                ];
                (r_s, f_p, u_s)
            }
        }
    };

    // Apply OpenXR head yaw around cabin up `u0`, then head pitch around yawed cabin right `r1`.
    let (sy, cy) = hd_yaw.sin_cos();
    let r1 = [
        r0[0] * cy + f0[0] * sy,
        r0[1] * cy + f0[1] * sy,
        r0[2] * cy + f0[2] * sy,
    ];
    let f1 = [
        f0[0] * cy - r0[0] * sy,
        f0[1] * cy - r0[1] * sy,
        f0[2] * cy - r0[2] * sy,
    ];
    let (sp, cp) = hd_pitch.clamp(-1.45, 1.45).sin_cos();
    let f2 = [
        f1[0] * cp + u0[0] * sp,
        f1[1] * cp + u0[1] * sp,
        f1[2] * cp + u0[2] * sp,
    ];
    let u2 = [
        u0[0] * cp - f1[0] * sp,
        u0[1] * cp - f1[1] * sp,
        u0[2] * cp - f1[2] * sp,
    ];
    Some([
        [r1[0], r1[1], r1[2], f[0][3]],
        [f2[0], f2[1], f2[2], f[1][3]],
        [u2[0], u2[1], u2[2], f[2][3]],
    ])
}

fn pitched_yaw() -> bool {
    static PITCHED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PITCHED.get_or_init(|| std::env::var("LARP_PITCHED_YAW").map_or(true, |v| v == "1"))
}

/// On foot, the stick pitches the base camera. Turn around that camera's
/// up axis, then nod around the turned right axis. Rotating around world Z
/// instead makes the centre of the scene trace an arc when looking sideways.
/// The headset's physical roll is already applied in the display warp.
fn third_person_look(f: &[[f32; 4]; 4], yaw: f32, pitch: f32) -> Option<[[f32; 4]; 3]> {
    let [fx, fy, fz, _] = f[1];
    let horizontal = fx.hypot(fy);
    if horizontal <= 1e-4 || !horizontal.is_finite() || !fz.is_finite() {
        return None;
    }
    let length = horizontal.hypot(fz);
    let right = [fy / horizontal, -fx / horizontal, 0.0];
    let forward = [fx / length, fy / length, fz / length];
    let up = [
        right[1] * forward[2],
        -right[0] * forward[2],
        horizontal / length,
    ];
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let mut basis = [f[0], f[1], f[2]];
    for i in 0..3 {
        let turned = forward[i] * cy - right[i] * sy;
        basis[0][i] = right[i] * cy + forward[i] * sy;
        basis[1][i] = turned * cp + up[i] * sp;
        basis[2][i] = up[i] * cp - turned * sp;
    }
    Some(basis)
}

#[cfg(test)]
mod third_person_tests {
    use super::*;

    fn camera(yaw: f32, pitch: f32) -> [[f32; 4]; 4] {
        let (s, c) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        [
            [c, s, 0., 11.],
            [-s * cp, c * cp, sp, 12.],
            [s * sp, -c * sp, cp, 13.],
            [3., 5., 8., 21.],
        ]
    }

    fn dot(a: [f32; 4], b: [f32; 4]) -> f32 {
        a[0]*b[0] + a[1]*b[1] + a[2]*b[2]
    }

    #[test]
    fn third_person_stick_pitch_keeps_horizontal_head_sweep_on_one_scanline() {
        for heading in [-2.7, 0., 1.8] {
            for tilt in [-65f32, -35., 0., 35., 65.] {
                let game = camera(heading, tilt.to_radians());
                for angle in (-80..=80).step_by(5) {
                    let yaw = (angle as f32).to_radians();
                    let [right, forward, up] = third_person_look(&game, yaw, 0.).unwrap();
                    // Track the point originally straight ahead in the rotated view.
                    let z = dot(game[1], forward);
                    assert!((dot(game[1], up) / z).abs() < 1e-5);
                    assert!((dot(game[1], right) / z - yaw.tan()).abs() < 1e-5);
                    assert!((dot(up, game[2]) - 1.).abs() < 1e-5);
                }
            }
        }
    }

    #[test]
    fn third_person_yaw_then_nod_is_rigid_and_keeps_title_lanes() {
        let game = camera(0.7, 0.8);
        for yaw in [-1.57, -0.5, 0., 0.6, 1.57] {
            for pitch in [-0.9f32, 0., 0.9] {
                let basis = third_person_look(&game, yaw, pitch).unwrap();
                for i in 0..3 {
                    assert_eq!(basis[i][3], game[i][3]);
                    assert!((dot(basis[i], basis[i]) - 1.).abs() < 1e-5);
                    assert!(dot(basis[i], basis[(i+1)%3]).abs() < 1e-5);
                }
                assert!((dot(basis[1], game[2]) - pitch.sin()).abs() < 1e-5);
                assert!((dot(basis[2], game[2]) - pitch.cos()).abs() < 1e-5);
                assert!(dot(basis[0], game[2]).abs() < 1e-5);
            }
        }
        assert!(third_person_look(&[[0.;4];4], 0., 0.).is_none());
    }
}

unsafe extern "C" fn propagate_cam_frame_hook(
    frame: *mut [[f32; 4]; 4],
    cam: *mut u8,
    vp: *mut u8,
) {
    let orig_addr = ORIG.load(Ordering::Acquire);
    let orig: PropagateCamFrameFn = unsafe { std::mem::transmute(orig_addr) };

    let in_cutscene = crate::vehicle::is_cinematic_camera_active();
    larp_gpu::vr::set_in_cutscene(in_cutscene);
    if !frame.is_null() && larp_gpu::vr::head_tracking_live() && !in_cutscene {
        let f = unsafe { &mut *frame };

        // 0. Disable the title's near-field camera Depth of Field (`[camFrame + 0xA0]`) AND set
        //    true native VR vertical FOV (`[camFrame + 0x50]`, default 92 deg) so the title renders
        //    full distortion-free VR proportions natively!
        let dof_ptr = unsafe { (frame as *mut u8).add(0xA0).cast::<f32>() };
        unsafe { dof_ptr.write_unaligned(0.0) };
        let vr_fov = larp_gpu::vr::cam_fov_deg();
        if vr_fov >= 55.0 {
            let fov_ptr = unsafe { (frame as *mut u8).add(0x50).cast::<f32>() };
            let cur_fov = unsafe { fov_ptr.read_unaligned() };
            // Override normal gameplay cameras (skip sniper/zoom scopes < 30 deg), allowing both widening and reduction.
            if cur_fov.is_finite() && cur_fov >= 30.0 {
                unsafe { fov_ptr.write_unaligned(vr_fov) };
            }
        }

        // 1. Closed-loop decoupled head-vs-gun-aim view lock:
        //    While aiming/firing with motion controls (`view_decouple_state`), latch the entry basis
        //    and drive the drawn camera ONLY from head `(dyaw, dpitch)` so gun aim never moves the head.
        //    (During normal play, `mousehook` drives the title's camera natively so motion vectors, TAA,
        //    RTGI, and DLSS-FG stay 100% consistent!)
        let is_third_person = !crate::firstperson::on();
        let in_vehicle = crate::vehicle::seat() != crate::vehicle::Seat::None;
        larp_gpu::vr::set_third_person_active(is_third_person);
        larp_gpu::vr::set_in_vehicle(in_vehicle);
        let (hd, six_dof_off) = if larp_gpu::vr::stereo_synced() && larp_gpu::vr::synced_freeze_active() {
            // Pass 1 (Right eye, `dt = 0`): reuse Pass 0's exact head orientation & 6DoF offset
            // so Left and Right eyes share the identical pose `Q_0` (zero Right-eye ATW judder!).
            let latched = *SYNCED_PASS0_STATE.lock().unwrap_or_else(|e| e.into_inner());
            latched.unwrap_or_else(|| (larp_gpu::vr::head_drive_state(), larp_gpu::vr::six_dof_offset()))
        } else {
            let cur_hd = larp_gpu::vr::head_drive_state();
            let cur_off = larp_gpu::vr::six_dof_offset();
            if larp_gpu::vr::stereo_synced() {
                *SYNCED_PASS0_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some((cur_hd, cur_off));
            }
            (cur_hd, cur_off)
        };
        // A held trigger can re-enter decoupled aim in the same display tick.
        // Rebase at the same camera generation as the Synced left/right pair.
        if larp_gpu::vr::level_recenter() && AIM_RECENTER_GEN.swap(hd.recenter_gen, Ordering::Relaxed) != hd.recenter_gen {
            *AIM_ANCHOR_BASIS.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *AIM_PREV_GTA_YAW.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *LAST_DECOUPLED_YAW.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        let tp_in_place_basis = |f: &[[f32; 4]; 4]| -> Option<[[f32; 4]; 3]> {
            if in_vehicle {
                return vehicle_basis(f, hd.yaw, hd.pitch, veh_tilt());
            }
            let fx = f[1][0];
            let fy = f[1][1];
            let hlen = (fx * fx + fy * fy).sqrt();
            if hlen <= 1e-4 {
                return None;
            }
            let hfwd = [fx / hlen, fy / hlen, 0.0, f[1][3]];
            let hright = [hfwd[1], -hfwd[0], 0.0, f[0][3]];
            let hup = [0.0, 0.0, 1.0, f[2][3]];
            let game_pitch = f[1][2].clamp(-1.0, 1.0).asin();
            let pitch = (game_pitch + hd.pitch).clamp(-1.45, 1.45);
            let (sp, cp) = pitch.sin_cos();
            let fwd1 = [
                hfwd[0] * cp + hup[0] * sp,
                hfwd[1] * cp + hup[1] * sp,
                hfwd[2] * cp + hup[2] * sp,
                f[1][3],
            ];
            let up1 = [
                hup[0] * cp - hfwd[0] * sp,
                hup[1] * cp - hfwd[1] * sp,
                hup[2] * cp - hfwd[2] * sp,
                f[2][3],
            ];
            let (sy, cy) = hd.yaw.sin_cos();
            Some([
                rot_z(hright, cy, sy),
                rot_z(fwd1, cy, sy),
                rot_z(up1, cy, sy),
            ])
        };
        let mut base_forward = None;
        if let Some((dyaw, dpitch)) = larp_gpu::vr::view_decouple_state() {
            *FP_ANCHOR.lock().unwrap_or_else(|e| e.into_inner()) = None;
            larp_gpu::vr::set_cam_residual(0.0, 0.0);
            // Capture the title's real weapon-aim forward vector BEFORE locking `f[0..3]` to the
            // decoupled head view, so our 3D VR aiming reticle tracks the exact bullet ray!
            let aim_fwd = f[1];
            let gta_yaw = aim_fwd[1].atan2(aim_fwd[0]);
            let anchor = {
                let mut g = AIM_ANCHOR_BASIS.lock().unwrap_or_else(|e| e.into_inner());
                let mut py = AIM_PREV_GTA_YAW.lock().unwrap_or_else(|e| e.into_inner());
                let basis = g.get_or_insert_with(|| {
                    *py = Some(gta_yaw);
                    if is_third_person {
                        tp_in_place_basis(f).unwrap_or([f[0], f[1], f[2]])
                    } else {
                        [f[0], f[1], f[2]]
                    }
                });
                if let Some(prev) = *py {
                    let dy = wrap_pi(gta_yaw - prev);
                    if hd.right_stick_active && dy.abs() < 1.2 && dy.abs() > 1e-5 {
                        let (s, c) = dy.sin_cos();
                        basis[0] = rot_z(basis[0], c, s);
                        basis[1] = rot_z(basis[1], c, s);
                        basis[2] = rot_z(basis[2], c, s);
                    }
                }
                *py = Some(gta_yaw);
                *basis
            };
            let right = anchor[0];
            let fwd = anchor[1];
            let up = anchor[2];
            let (sp, cp) = dpitch.sin_cos();
            let fwd1 = [
                fwd[0] * cp + up[0] * sp,
                fwd[1] * cp + up[1] * sp,
                fwd[2] * cp + up[2] * sp,
                fwd[3],
            ];
            let up1 = [
                up[0] * cp - fwd[0] * sp,
                up[1] * cp - fwd[1] * sp,
                up[2] * cp - fwd[2] * sp,
                up[3],
            ];
            let (sy, cy) = dyaw.sin_cos();
            f[0] = rot_z(right, cy, sy);
            f[1] = rot_z(fwd1, cy, sy);
            f[2] = rot_z(up1, cy, sy);
            let head_yaw = f[1][1].atan2(f[1][0]);
            if !is_third_person {
                *LAST_DECOUPLED_YAW.lock().unwrap_or_else(|e| e.into_inner()) = Some(head_yaw);
            }
            // Keep left-stick locomotion aligned with the player's HEAD rather than gun aim.
            larp_gpu::vr::set_move_yaw_offset(wrap_pi(head_yaw - gta_yaw));

            // Project the title's real aim ray into the head view's `(right, up, fwd)` tangent space.
            let dot3 = |a: [f32; 4], b: [f32; 4]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            let ax = dot3(aim_fwd, f[0]);
            let ay = dot3(aim_fwd, f[2]);
            let az = dot3(aim_fwd, f[1]);
            if az > 0.15 {
                let tx = (ax / az).clamp(-2.0, 2.0);
                let ty = (ay / az).clamp(-2.0, 2.0);
                larp_gpu::vr::set_aim_reticle(Some((tx, ty)));
            } else {
                larp_gpu::vr::set_aim_reticle(None);
            }
        } else {
            let mut g = AIM_ANCHOR_BASIS.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_some() {
                *g = None;
            }
            *AIM_PREV_GTA_YAW.lock().unwrap_or_else(|e| e.into_inner()) = None;
            larp_gpu::vr::set_aim_reticle(None);
            larp_gpu::vr::set_move_yaw_offset(0.0);

            if is_third_person || in_vehicle {
                *FP_ANCHOR.lock().unwrap_or_else(|e| e.into_inner()) = None;
                *LAST_DECOUPLED_YAW.lock().unwrap_or_else(|e| e.into_inner()) = None;
                larp_gpu::vr::set_cam_residual(0.0, 0.0);
                // In Third-Person VR (when NOT aiming) OR First-Person inside a vehicle:
                // rotate the title's camera basis IN PLACE around its own vantage point `f[3]` by exact
                // 1:1 head `(yaw, pitch)`. In vehicles, the title's native cockpit camera turns with the
                // car, so rotating relative to `f[0..3]` turns your view automatically with the
                // car while still allowing full 1:1 VR head look around the cabin (and without
                // `mousehook` fighting the vehicle's heading).
                // While aiming in third-person (`third_person_aiming()`), keep `f[0..3]` aligned
                // with the title's real aim camera so the aiming reticle and bullet trajectory match 100%!
                let basis = if in_vehicle {
                    tp_in_place_basis(f)
                } else if larp_gpu::vr::third_person_aiming() {
                    None
                } else if pitched_yaw() {
                    base_forward = Some(f[1]);
                    third_person_look(f, hd.yaw, hd.pitch)
                } else {
                    tp_in_place_basis(f)
                };
                if let Some(basis) = basis {
                    f[..3].copy_from_slice(&basis);
                }
            } else {
                // First-Person VR: lock `camFrame[0..3]` directly to exact 1:1 OpenXR head
                // orientation (`anchor_yaw + hd.yaw`, `hd.pitch`) for true zero-lag native-VR
                // head turning (no game camera damping or `HEAD_GAIN` mismatch!). Right-stick
                // turns advance `anchor_yaw` seamlessly, while `mousehook` receives the closed-loop
                // residual so the player's body & walking direction smoothly match where you look.
                let gta_yaw = f[1][1].atan2(f[1][0]);
                let gta_pitch = f[1][2].clamp(-1.0, 1.0).asin();
                let look_locked = crate::mouselook::look_locked();
                let target_yaw = {
                    let mut guard = FP_ANCHOR.lock().unwrap_or_else(|e| e.into_inner());
                    let a = match *guard {
                        Some(mut prev)
                            if prev.recenter_gen == hd.recenter_gen
                                && wrap_pi(gta_yaw - prev.prev_gta_yaw).abs() < 1.2 =>
                        {
                            let dg = wrap_pi(gta_yaw - prev.prev_gta_yaw);
                            let cur_drawn = wrap_pi(prev.anchor_yaw + hd.yaw);
                            let cur_div = wrap_pi(cur_drawn - gta_yaw);
                            // Advance anchor when the player uses right-stick, when the title
                            // locks look input (e.g. melee grapple/counter/stagger), or when
                            // a forced body spin is actively rotating `gta_yaw` away from our
                            // view past ~75 deg. Natural 1:1 head look (`hd.yaw`) is never clamped.
                            let forced_spin_away = cur_div.abs() > 1.30 && (dg * cur_div) < -1e-4;
                            if hd.right_stick_active || look_locked || forced_spin_away {
                                prev.anchor_yaw = wrap_pi(prev.anchor_yaw + dg);
                            }
                            prev.prev_gta_yaw = gta_yaw;
                            prev
                        }
                        _ => {
                            let resume = LAST_DECOUPLED_YAW.lock().unwrap_or_else(|e| e.into_inner()).take();
                            let drawn_yaw = resume.unwrap_or(gta_yaw);
                            FpAnchor {
                                anchor_yaw: wrap_pi(drawn_yaw - hd.yaw),
                                prev_gta_yaw: gta_yaw,
                                recenter_gen: hd.recenter_gen,
                            }
                        }
                    };
                    *guard = Some(a);
                    wrap_pi(a.anchor_yaw + hd.yaw)
                };
                let target_pitch = hd.pitch.clamp(-1.45, 1.45);
                let (sy, cy) = target_yaw.sin_cos();
                let hfwd = [cy, sy, 0.0, f[1][3]];
                let hright = [sy, -cy, 0.0, f[0][3]];
                let hup = [0.0, 0.0, 1.0, f[2][3]];
                let (sp, cp) = target_pitch.sin_cos();
                f[0] = hright;
                f[1] = [
                    hfwd[0] * cp + hup[0] * sp,
                    hfwd[1] * cp + hup[1] * sp,
                    hfwd[2] * cp + hup[2] * sp,
                    f[1][3],
                ];
                f[2] = [
                    hup[0] * cp - hfwd[0] * sp,
                    hup[1] * cp - hfwd[1] * sp,
                    hup[2] * cp - hfwd[2] * sp,
                    f[2][3],
                ];
                if hd.right_stick_active || look_locked {
                    larp_gpu::vr::set_cam_residual(0.0, 0.0);
                } else {
                    larp_gpu::vr::set_cam_residual(
                        wrap_pi(target_yaw - gta_yaw),
                        target_pitch - gta_pitch,
                    );
                }
            }
        }

        larp_gpu::vr::observe_camera(*f, hd, base_forward);

        // 2. True in-engine 6DoF head position offset along the camera basis:
        //    camFrame rows: [0]=right (+X), [1]=forward (-Z), [2]=up (+Y), [3]=position.
        let mut total_delta = [0.0f32; 3];
        if larp_gpu::vr::six_dof() {
            let [mut dx, mut dy, mut dz] = six_dof_off;
            if !is_third_person && !in_vehicle {
                let swung_now = larp_gpu::vr::swing_melee_active();
                let recently_swung = {
                    let mut lm = LAST_MELEE_SWING.lock().unwrap_or_else(|e| e.into_inner());
                    if swung_now {
                        *lm = Some(std::time::Instant::now());
                        true
                    } else {
                        lm.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(1500))
                    }
                };
                if larp_gpu::vr::unarmed_fist_mode() || recently_swung {
                    // Keep the camera tightly tethered to the player's eye socket during boxing/melee
                    // lunges and never allow leaning backward into the neck/head mesh.
                    dx = dx.clamp(-0.08, 0.08);
                    dy = dy.clamp(-0.15, 0.06);
                    dz = dz.clamp(-0.08, 0.02);
                }
            }
            if dx != 0.0 || dy != 0.0 || dz != 0.0 {
                let (right, fwd, up) = if !is_third_person && !in_vehicle {
                    // Use level horizontal axes on foot so leaning forward while looking down
                    // does not push the camera downward into the player's own chest/shoulders.
                    let fx = f[1][0];
                    let fy = f[1][1];
                    let fl = (fx * fx + fy * fy).sqrt();
                    if fl > 1e-4 {
                        let hf = [fx / fl, fy / fl, 0.0, 0.0];
                        let hr = [hf[1], -hf[0], 0.0, 0.0];
                        (hr, hf, [0.0, 0.0, 1.0, 0.0])
                    } else {
                        (f[0], f[1], f[2])
                    }
                } else {
                    (f[0], f[1], f[2])
                };
                for i in 0..3 {
                    let d = right[i] * dx + up[i] * dy - fwd[i] * dz;
                    f[3][i] += d;
                    total_delta[i] += d;
                }
                if !LOGGED_FIRST_6DOF.swap(true, Ordering::Relaxed) {
                    larp_gpu::vr::log_msg(&format!(
                        "vr: 6DoF PropagateFromCamFrame active (off=[{dx:.3},{dy:.3},{dz:.3}], pos=[{:.1},{:.1},{:.1}])",
                        f[3][0], f[3][1], f[3][2]
                    ));
                }
            }
        }

        // Use the center camera, before any per-eye shift.
        if !larp_gpu::vr::synced_freeze_active() {
            crate::arm_ik::camera(*f);
        }

        // 3. True Geometric Stereo (AER / Synced Sequential) eye shift + bit-exact OpenXR pose
        //    tag stamped into `camFrame.near` bits `1..6` (64-slot ring) for ALL VR modes (Depth 3D,
        //    Mono, AER, Synced) so `dlssfg` binds the exact rendered `head_q` directly to each frame!
        let pose_tag = larp_gpu::vr::stamp_cam_render_pose_q(hd.head_q, hd.local_epoch);
        let shifted = larp_gpu::vr::aer_next_eye_shift();
        let eye_bit = if let Some((eye, eye_shift_m)) = shifted {
            let right = f[0];
            for i in 0..3 {
                let d = right[i] * eye_shift_m;
                f[3][i] += d;
                total_delta[i] += d;
            }
            if !LOGGED_FIRST_AER.swap(true, Ordering::Relaxed) {
                larp_gpu::vr::log_msg(&format!(
                    "vr: True Stereo (AER) active in PropagateFromCamFrame (eye={eye}, shift={:.1} mm)",
                    eye_shift_m * 1000.0
                ));
            }
            eye & 1u32
        } else {
            0u32
        };
        let near_ptr = unsafe { (frame as *mut u8).add(0x54).cast::<f32>() };
        let near_val = unsafe { near_ptr.read_unaligned() };
        if near_val.is_finite() && near_val > 0.0 {
            let tagged = f32::from_bits((near_val.to_bits() & !0x7Fu32) | ((pose_tag & 0x3Fu32) << 1) | eye_bit);
            if shifted.is_some() {
                larp_gpu::xr::record_camera(tagged, hd.recenter_gen);
            }
            unsafe { near_ptr.write_unaligned(tagged) };
        }

        // 4. Keep the title's global published `camFrame` (`0x14A02CF40`) position in sync with our
        //    6DoF + AER eye offset so NPC & player hair/groom (which read the published frame)
        //    render at the exact same eye position as the world (fixes VIVR's hair-offset bug!).
        let base = BASE.load(Ordering::Relaxed);
        if base != 0 && (total_delta[0] != 0.0 || total_delta[1] != 0.0 || total_delta[2] != 0.0) {
            let gpos_ptr = (base + GLOBAL_CAM_FRAME_RVA + 0x30) as *mut [f32; 3];
            let mut gpos = unsafe { gpos_ptr.read_unaligned() };
            let mut last = LAST_GLOBAL_SHIFT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((prev_written, prev_delta)) = *last {
                // If the title did not overwrite the published frame since last call, remove our previous delta first.
                let err = (gpos[0] - prev_written[0]).abs()
                    + (gpos[1] - prev_written[1]).abs()
                    + (gpos[2] - prev_written[2]).abs();
                if err < 1e-3 {
                    for i in 0..3 {
                        gpos[i] -= prev_delta[i];
                    }
                }
            }
            for i in 0..3 {
                gpos[i] += total_delta[i];
            }
            unsafe { gpos_ptr.write_unaligned(gpos) };
            *last = Some((gpos, total_delta));
        }
    } else {
        let mut g = FP_ANCHOR.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_some() {
            *g = None;
        }
        *AIM_PREV_GTA_YAW.lock().unwrap_or_else(|e| e.into_inner()) = None;
        larp_gpu::vr::set_move_yaw_offset(0.0);
    }

    unsafe { orig(frame, cam, vp) };
}

/// Installs the `CViewportGame::PropagateFromCamFrame` hook when `LARP_VR=1`.
///
/// # Safety
/// `base` must be the mapped title image base before any title threads start.
pub unsafe fn install(base: usize) {
    if !larp_gpu::vr::active() {
        return;
    }
    BASE.store(base, Ordering::Relaxed);
    let target = base + PROPAGATE_CAM_FRAME_RVA;
    match unsafe {
        larp_loader::detour(
            target,
            &PROPAGATE_CAM_FRAME_PROLOGUE,
            &[],
            propagate_cam_frame_hook as *const () as usize,
            &ORIG,
        )
    } {
        Ok(()) => {
            larp_gpu::vr::log_msg(&format!(
                "vr: 6DoF PropagateFromCamFrame hook installed at {target:#x}"
            ));
            tracing::info!(
                target = format_args!("{target:#x}"),
                "vr: 6DoF PropagateFromCamFrame hook installed"
            );
        }
        Err(e) => {
            larp_gpu::vr::log_msg(&format!(
                "vr: 6DoF PropagateFromCamFrame hook skipped ({e})"
            ));
            tracing::warn!(error = %e, "vr: 6DoF PropagateFromCamFrame hook skipped");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banked_frame(pitch_deg: f32, roll_deg: f32) -> [[f32; 4]; 4] {
        // Level base facing +X: right=(0,-1,0), fwd=(1,0,0), up=(0,0,1).
        let (sp, cp) = pitch_deg.to_radians().sin_cos();
        let (sr, cr) = roll_deg.to_radians().sin_cos();
        let r0 = [0.0, -1.0, 0.0];
        let f_p = [cp, 0.0, sp];
        let u_p = [-sp, 0.0, cp];
        let r = [r0[0] * cr - u_p[0] * sr, r0[1] * cr - u_p[1] * sr, r0[2] * cr - u_p[2] * sr];
        let u = [u_p[0] * cr + r0[0] * sr, u_p[1] * cr + r0[1] * sr, u_p[2] * cr + r0[2] * sr];
        [
            [r[0], r[1], r[2], 0.0],
            [f_p[0], f_p[1], f_p[2], 0.0],
            [u[0], u[1], u[2], 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    fn approx_eq(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "expected {b}, got {a}");
    }

    #[test]
    fn vehicle_basis_inherits_aircraft_pitch_and_roll() {
        let f = banked_frame(20.0, 35.0);
        let b = vehicle_basis(&f, 0.0, 0.0, 1.0).unwrap();
        for row in 0..3 {
            for col in 0..3 {
                approx_eq(b[row][col], f[row][col]);
            }
        }
    }

    #[test]
    fn vehicle_basis_scales_pitch_and_roll_together() {
        let f = banked_frame(20.0, 40.0);
        let half = banked_frame(10.0, 20.0);
        let b = vehicle_basis(&f, 0.0, 0.0, 0.5).unwrap();
        for row in 0..3 {
            for col in 0..3 {
                approx_eq(b[row][col], half[row][col]);
            }
        }
        let flat = vehicle_basis(&f, 0.0, 0.0, 0.0).unwrap();
        approx_eq(flat[2][2], 1.0);
        approx_eq(flat[1][2], 0.0);
    }

    #[test]
    fn vehicle_basis_turns_head_in_banked_cabin_frame() {
        let f = banked_frame(0.0, 45.0);
        let b = vehicle_basis(&f, std::f32::consts::FRAC_PI_2, 0.0, 1.0).unwrap();
        // Turning head +90 deg left looks along -right of the banked cabin, keeping cabin up identical.
        for col in 0..3 {
            approx_eq(b[1][col], -f[0][col]);
            approx_eq(b[2][col], f[2][col]);
        }
    }
}

