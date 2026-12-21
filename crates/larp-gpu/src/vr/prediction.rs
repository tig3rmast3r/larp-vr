//! Bounded camera extrapolation, inspired by Kestrel Next's vr/motion.rs.
//! Sample before applying physical head translation or the alternating eye offset.
use super::{HeadDriveState, elapsed_ms, wrap_pi};
use std::sync::{
    Mutex,
    atomic::{AtomicU32, Ordering::Relaxed},
};
static ENABLED: AtomicU32 = AtomicU32::new(0);
static HISTORY: Mutex<History> = Mutex::new(History::new());
pub fn camera_prediction() -> u32 {
    ENABLED.load(Relaxed)
}
pub fn set_camera_prediction(value: u32) {
    if ENABLED.swap(value.min(1), Relaxed) != value.min(1) {
        *HISTORY.lock().unwrap_or_else(|e| e.into_inner()) = History::new();
    }
}
type M = [[f32; 4]; 4];
#[derive(Clone, Copy)]
struct Sample {
    time: u64,
    coords: [f32; 5],
    generation: u32,
    axes: M,
}
struct History {
    last: Option<Sample>,
    speed: [f32; 5],
    ready: u8,
}
impl History {
    const fn new() -> Self {
        Self {
            last: None,
            speed: [0.; 5],
            ready: 0,
        }
    }
    fn add(&mut self, next: Sample) {
        let Some(old) = self.last else {
            self.last = Some(next);
            return;
        };
        let ms = next.time.saturating_sub(old.time);
        if ms < 5 && next.generation == old.generation {
            return;
        }
        self.last = Some(next);
        let mut v = [0.; 5];
        for i in 0..5 {
            let d = next.coords[i] - old.coords[i];
            v[i] = if i < 3 { d } else { wrap_pi(d) } * 1000. / ms.max(1) as f32;
        }
        if old.generation != next.generation
            || ms > 100
            || v.iter().any(|x| !x.is_finite())
            || v[..3].iter().map(|x| x * x).sum::<f32>() > 65. * 65.
            || v[3].abs() > 5.
            || v[4].abs() > 4.
        {
            self.speed = [0.; 5];
            self.ready = 0;
            return;
        }
        for i in 0..5 {
            self.speed[i] = if self.ready == 0 || v[i] * self.speed[i] <= 0. {
                v[i]
            } else {
                self.speed[i] * 0.48 + v[i] * 0.52
            };
        }
        self.ready = self.ready.saturating_add(1);
    }
    fn offset(&self, now: u64, age: u64) -> Option<([f32; 3], [f32; 3])> {
        let last = self.last?;
        if self.ready < 2 || now.saturating_sub(last.time) > 100 || age > 100 {
            return None;
        }
        let dt = age.min(45) as f32 * 0.001;
        let project = |row: [f32; 4]| {
            (0..3)
                .map(|i| row[i] * self.speed[i] * dt)
                .sum::<f32>()
                .clamp(-0.12, 0.12)
        };
        let pos = [
            project(last.axes[0]),
            project(last.axes[2]),
            project(last.axes[1]),
        ];
        let angles = [
            (-self.speed[3] * dt).clamp(-0.06, 0.06),
            (self.speed[4] * dt).clamp(-0.05, 0.05),
            0.,
        ];
        Some((pos, angles))
    }
}
pub fn observe_camera(m: M, hd: HeadDriveState, base_forward: Option<[f32; 4]>) {
    if camera_prediction() == 0 || !super::stereo_aer() {
        return;
    }
    let sector = m[3][3].to_bits();
    // After a local head rotation, subtracting Euler angles misidentifies
    // head yaw as game pitch. Predict only motion of the original game view.
    let (yaw, pitch) = match base_forward {
        Some(f) => (f[1].atan2(f[0]), f[2].clamp(-1., 1.).asin()),
        None => (
            wrap_pi(m[1][1].atan2(m[1][0]) - hd.yaw),
            m[1][2].clamp(-1., 1.).asin() - hd.pitch,
        ),
    };
    let coords = [
        m[3][0] + 32. * (sector as i16 as f32),
        m[3][1] + 32. * ((sector >> 16) as i16 as f32),
        m[3][2],
        yaw,
        pitch,
    ];
    if coords.iter().all(|x| x.is_finite()) {
        HISTORY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add(Sample {
                time: elapsed_ms(),
                generation: hd.recenter_gen,
                coords,
                axes: m,
            });
    }
}
pub(super) fn offset(age: u64) -> Option<([f32; 3], [f32; 3])> {
    HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .offset(elapsed_ms(), age)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn motion_limits_cuts_and_pause() {
        let mut h = History::new();
        let sample = |time, x, yaw, generation| Sample {
            time,
            coords: [x, 0., 0., yaw, 0.],
            generation,
            axes: [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [0.; 4],
            ],
        };
        h.add(sample(0, 0., 3.12, 0));
        h.add(sample(20, 0.04, 3.14, 0));
        h.add(sample(40, 0.08, -3.1231853, 0));
        let (p, a) = h.offset(50, 30).unwrap();
        assert!((p[0] - 0.06).abs() < 0.001 && (a[0] + 0.03).abs() < 0.001);
        assert!(h.offset(150, 12).is_none());
        h.add(sample(60, 42., 0., 0));
        assert!(h.offset(61, 20).is_none());
        h.add(sample(80, 42., 0., 1));
        assert!(h.offset(81, 20).is_none());
    }
}
