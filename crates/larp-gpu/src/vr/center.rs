//! Capture one LOCAL origin per request. Keep the compositor's gravity axis and
//! the headset's live pitch and roll, even when the user presses F8 tilted.
use super::{XrQuaternionf, q_conj, q_from_z_roll, q_mul, q_norm, q_rotate, quat_to_ypr};

fn horizontal(q: XrQuaternionf) -> Option<XrQuaternionf> {
    let XrQuaternionf { x, y, z, w } = q;
    if !(0.99..1.01).contains(&(x * x + y * y + z * z + w * w)) {
        return None;
    }
    // Project +Z onto XZ. A nearly vertical gaze has no reliable heading.
    let dx = 2.0 * (x * z + w * y);
    let dz = w * w + z * z - x * x - y * y;
    if dx * dx + dz * dz < 0.01 {
        return None;
    }
    let (y, w) = (0.5 * dx.atan2(dz)).sin_cos();
    Some(XrQuaternionf {
        x: 0.0,
        y,
        z: 0.0,
        w,
    })
}

#[derive(Default)]
pub(super) struct Center {
    pub(super) heading: Option<XrQuaternionf>,
    pending: bool,
}

impl Center {
    /// Cached tracking samples are fine for display, never for a new origin.
    /// A concurrent second request stays in the worker's atomic for the next tick.
    pub(super) fn update(
        &mut self,
        request: bool,
        orientation: Option<XrQuaternionf>,
        position: Option<[f32; 3]>,
        six_dof: bool,
    ) -> bool {
        self.pending |= request || self.heading.is_none();
        if !self.pending || (six_dof && position.is_none()) {
            return false;
        }
        if position.is_some_and(|p| !p.iter().all(|v| v.is_finite())) {
            return false;
        }
        let Some(heading) = orientation.and_then(horizontal) else {
            return false;
        };
        self.heading = Some(heading);
        self.pending = false;
        true
    }
}

/// A kept or generated frame can arrive after a LOCAL change even when its
/// submission time is new. Compare the space captured with its original pose.
pub(super) fn current_pose(
    stamp: Option<(u32, XrQuaternionf)>,
    space: u32,
) -> Option<XrQuaternionf> {
    stamp.and_then(|(epoch, q)| (epoch == space).then_some(q))
}

/// Match the axes used by vrcam: level on foot in first person, pitched in
/// vehicles and third person. The displacement is already in LOCAL space.
pub(super) fn camera_offset(head: XrQuaternionf, delta: [f32; 3], level: bool) -> [f32; 3] {
    let basis = if level {
        // The near-vertical cutoff applies only when acquiring an origin. Use
        // the same live yaw as the drawn camera throughout the rest of play.
        let (y, w) = (0.5 * quat_to_ypr(head).0).sin_cos();
        XrQuaternionf {
            x: 0.0,
            y,
            z: 0.0,
            w,
        }
    } else {
        q_norm(q_mul(head, q_from_z_roll(-quat_to_ypr(head).2)))
    };
    q_rotate(q_conj(basis), delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vr::wrap_pi;

    fn pose(yaw: f32, pitch: f32, roll: f32) -> XrQuaternionf {
        let (y, w) = (yaw * 0.5).sin_cos();
        let facing = XrQuaternionf {
            x: 0.0,
            y,
            z: 0.0,
            w,
        };
        let (x, w) = (pitch * 0.5).sin_cos();
        let tilt = XrQuaternionf {
            x,
            y: 0.0,
            z: 0.0,
            w,
        };
        q_mul(q_mul(facing, tilt), q_from_z_roll(roll))
    }

    #[test]
    fn local_change_rejects_old_stamps_and_manual_rebase_keeps_them() {
        let captured = Some((4, pose(1.0, -0.5, 0.3)));
        let mut center = Center::default();
        assert!(center.update(true, Some(XrQuaternionf::IDENTITY), None, false));
        assert!(current_pose(captured, 4).is_some());
        assert!(current_pose(captured, 5).is_none());
        assert!(current_pose(None, 5).is_none());
    }

    #[test]
    fn tilted_reset_is_level_and_does_not_follow_the_next_frames() {
        for yaw in [-3.12, -1.54, 0.0, 0.4, 3.12] {
            for pitch in [-0.75, 0.0, 0.57] {
                for roll in [-0.45, 0.0, 0.6] {
                    let mut center = Center::default();
                    let head = pose(yaw, pitch, roll);
                    let pos = Some([0.3, 1.65, -2.0]);
                    assert!(center.update(false, Some(head), pos, true));
                    for i in 0..=16 {
                        let amount = i as f32 / 16.0;
                        let next = pose(
                            yaw + amount * 0.25,
                            pitch * (1.0 - amount),
                            roll * (1.0 - amount),
                        );
                        assert!(!center.update(false, Some(next), pos, true));
                        let (y, p, r) = quat_to_ypr(q_mul(q_conj(center.heading.unwrap()), next));
                        assert!(wrap_pi(y - amount * 0.25).abs() < 1e-5);
                        assert!((p - pitch * (1.0 - amount)).abs() < 1e-5);
                        assert!((r - roll * (1.0 - amount)).abs() < 1e-5);
                    }
                }
            }
        }
    }

    #[test]
    fn request_survives_dropouts_and_vertical_gaze_and_commits_once() {
        let mut center = Center::default();
        let valid = Some(pose(1.0, -0.5, 0.3));
        let pos = Some([0.2, 1.6, 0.7]);
        assert!(center.update(false, Some(XrQuaternionf::IDENTITY), pos, true));
        assert!(!center.update(true, None, pos, true));
        assert!(!center.update(false, valid, None, true));
        assert!(!center.update(false, valid, Some([f32::NAN; 3]), true));
        assert!(!center.update(false, Some(XrQuaternionf::default()), pos, true));
        assert!(!center.update(false, Some(pose(0.0, 1.57, 0.1)), pos, true));
        assert_eq!(center.heading.unwrap().w, 1.0);
        assert!(center.update(false, valid, pos, true));
        assert!(!center.update(false, valid, pos, true));
        assert!(center.update(true, valid, None, false));
    }

    #[test]
    fn on_foot_lateral_and_vertical_lean_do_not_depend_on_head_tilt() {
        let yaw = 1.1;
        let level = pose(yaw, 0.0, 0.0);
        let head = pose(yaw, -0.72, 0.45);
        for delta in [[0.0; 3], [0.2, 0.0, -0.3], [0.0, 0.15, 0.0]] {
            let room = q_rotate(level, delta);
            for h in [head, pose(yaw, 85f32.to_radians(), 0.2)] {
                let actual = camera_offset(h, room, true);
                for j in 0..3 {
                    assert!((actual[j] - delta[j]).abs() < 1e-5);
                }
            }
            let tilted = q_rotate(pose(yaw, -0.72, 0.0), delta);
            let vehicle = camera_offset(head, tilted, false);
            for j in 0..3 {
                assert!((vehicle[j] - delta[j]).abs() < 1e-5);
            }
        }
    }
}
