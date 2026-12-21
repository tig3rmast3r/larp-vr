//! Optional VR controls. Only the title's settings thread changes scene detail.
use super::{vr_log, wrap_pi};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

macro_rules! option {
    ($slot:ident,$get:ident,$set:ident,$max:literal) => {
        static $slot: AtomicU32 = AtomicU32::new(0);
        pub fn $get() -> u32 {
            $slot.load(Relaxed)
        }
        pub fn $set(n: u32) {
            $slot.store(n.min($max), Relaxed)
        }
    };
}
option!(ADAPTIVE_LOD, adaptive_lod, set_adaptive_lod, 2);
option!(PACING_TRACE, pacing_trace, set_pacing_trace, 1);
option!(HUD_FOLLOW, hud_follow, set_hud_follow, 2);
option!(AFW_NEAR, afw_near, set_afw_near, 5);
static AFW_NEAR_VEH: AtomicU32 = AtomicU32::new(1);
pub fn afw_near_veh() -> u32 {
    AFW_NEAR_VEH.load(Relaxed)
}
pub fn set_afw_near_veh(n: u32) {
    AFW_NEAR_VEH.store(n.min(1), Relaxed)
}
option!(HYBRID_FILL, hybrid_fill, set_hybrid_fill, 1);
/// Kestrel Hybrid: keep mirrors, reflections and highlights in place in the projected eye
/// (searched view-dependent shift). 0 Off (default), 1 On, 2 Debug (tints touched pixels).
/// Kestrel Hybrid + DLSS FG: give DLSS-G camera-reprojected motion vectors instead of
/// optical flow alone (which leaves halos on foliage against the sky). Experimental, Off.
/// Kestrel Hybrid edge stabilization: 0 off (default, no visible effect in testing), 1-3 low..high.
static HYBRID_SETTLE: AtomicU32 = AtomicU32::new(0);
pub fn hybrid_settle() -> u32 {
    HYBRID_SETTLE.load(Relaxed)
}
pub fn set_hybrid_settle(n: u32) {
    HYBRID_SETTLE.store(n.min(3), Relaxed)
}
/// Kestrel Hybrid debug view: 0 off, 1 no reconstruction (both eyes show the newest view,
/// flat), 2 colour the reconstruction paths.
static HYBRID_DEBUG: AtomicU32 = AtomicU32::new(0);
pub fn hybrid_debug() -> u32 {
    HYBRID_DEBUG.load(Relaxed)
}
pub fn set_hybrid_debug(n: u32) {
    HYBRID_DEBUG.store(n.min(2), Relaxed)
}
static HYBRID_REFLECT: AtomicU32 = AtomicU32::new(0);
pub fn hybrid_reflect() -> u32 {
    HYBRID_REFLECT.load(Relaxed)
}
pub fn set_hybrid_reflect(n: u32) {
    HYBRID_REFLECT.store(n.min(2), Relaxed)
}
option!(TRACKED_HANDS, tracked_hands, set_tracked_hands, 2);
/// `6DoF Motion Controls` = 1: larp-vr's own arm IK (first person).
pub fn larp_arms() -> bool {
    tracked_hands() == 1
}
/// `6DoF Motion Controls` = 2: an external body mod in `mods\` moves the arms; larp-vr's arm IK and
/// motion aim stay off and the camera mode is left alone. Saved as `skeletal_ik = 2` in
/// vr_settings.ini, which such a mod can read.
pub fn external_arms() -> bool {
    tracked_hands() == 2
}
static TIER: AtomicU32 = AtomicU32::new(0);
pub fn adaptive_tier() -> u32 {
    TIER.load(Relaxed).min(limit(adaptive_lod()))
}
fn limit(mode: u32) -> u32 {
    match mode {
        1 => 6,
        2 => 8,
        _ => 0,
    }
}

#[derive(Default)]
pub(super) struct Governor {
    base: Option<(i64, u64, u64)>,
    tier: u32,
    pressure: u8,
    stable: u8,
}
impl Governor {
    // Count native submissions over a window, never interpolated frames. At a
    // half-rate cap the best sustainable ratio is 1, so probe recovery slowly.
    fn observe(&mut self, now: i64, frames: u64, budget: u64, max: u32) -> u32 {
        if max == 0 || budget == 0 {
            *self = Self::default();
            return 0;
        }
        self.tier = self.tier.min(max);
        let (start, n, prev) = *self.base.get_or_insert((now, frames, budget));
        let dt = now.saturating_sub(start);
        if dt < 0 || dt > 2_000_000_000 || budget.abs_diff(prev) > prev / 50 || frames < n {
            *self = Self::default();
            return 0;
        }
        if dt < 1_000_000_000 {
            return self.tier;
        }
        self.base = Some((now, frames, budget));
        let ratio = (frames - n) as f64 * budget as f64 / dt as f64;
        if ratio < 0.96 && ratio > 0.25 {
            self.stable = 0;
            self.pressure += 1;
            if self.pressure >= if self.tier >= 6 { 4 } else { 2 } {
                self.tier = (self.tier + 1).min(max);
                self.pressure = 0;
            }
        } else {
            self.pressure = 0;
            self.stable = if ratio >= 0.985 { self.stable + 1 } else { 0 };
            if self.stable >= 5 {
                self.tier = self.tier.saturating_sub(1);
                self.stable = 0;
            }
        }
        self.tier
    }
    pub(super) fn frame(&mut self, now: i64, live: bool, period: u64, frames: u64) {
        let mode = adaptive_lod();
        if mode == 0 && self.base.is_none() && TIER.load(Relaxed) == 0 {
            return;
        }
        let div = match super::fps_lock_mode() {
            3 => 4,
            2 => 3,
            1 => 2,
            _ if super::afw_fg_selected() => 2,
            _ => 1,
        };
        let budget = period * div;
        let tier = self.observe(now, frames, budget, if live { limit(mode) } else { 0 });
        if TIER.swap(tier, Relaxed) != tier {
            vr_log(&format!(
                "vr: adaptive LOD tier={tier} target={:.1}Hz",
                1e9 / budget.max(1) as f64
            ));
        }
    }
}
impl Drop for Governor {
    fn drop(&mut self) {
        TIER.store(0, Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Follow {
    anchor: Option<(f32, f32)>,
    time: i64,
    generation: u32,
    mode: u32,
}
impl Follow {
    pub(super) fn update(
        &mut self,
        mode: u32,
        now: i64,
        generation: u32,
        yaw: f32,
        pitch: f32,
    ) -> [f32; 2] {
        let dt = now.saturating_sub(self.time);
        if mode != self.mode || generation != self.generation || !(1..=150_000_000).contains(&dt) {
            self.anchor = None;
        }
        self.time = now;
        self.generation = generation;
        self.mode = mode;
        if mode == 0 {
            self.anchor = None;
            return [0.; 2];
        }
        let (y, p) = self
            .anchor
            .get_or_insert(if mode == 2 { (0., 0.) } else { (yaw, pitch) });
        if mode == 1 {
            let alpha = 1. - (-(dt as f32) * 1e-8).exp();
            let dy = wrap_pi(yaw - *y);
            let dp = pitch - *p;
            *y = wrap_pi(*y + (dy - dy.clamp(-0.20, 0.20)) * alpha);
            *p += (dp - dp.clamp(-0.12, 0.12)) * alpha;
        }
        [
            wrap_pi(yaw - *y).clamp(-1.5, 1.5).tan(),
            (pitch - *p).clamp(-1.5, 1.5).tan(),
        ]
    }
}

#[derive(Default)]
pub(super) struct Trace {
    start: i64,
    last: i64,
    missed: u64,
    work: Vec<u64>,
    base: u64,
}
impl Trace {
    pub(super) fn record(
        &mut self,
        now: i64,
        period: u64,
        real: u64,
        work: Option<std::time::Instant>,
    ) {
        let Some(work) = work else {
            if self.last != 0 {
                *self = Self::default();
            }
            return;
        };
        if period == 0 {
            return;
        }
        if self.last == 0 || now <= self.last || now - self.last > 1_000_000_000 {
            self.start = now;
            self.base = real;
            self.work.clear();
            self.missed = 0;
        } else {
            self.missed += (((now - self.last) as u64 + period / 2) / period).saturating_sub(1);
        }
        self.last = now;
        self.work.push(work.elapsed().as_micros() as u64);
        let elapsed = now - self.start;
        if elapsed >= 5_000_000_000 {
            self.work.sort_unstable();
            let n = self.work.len();
            vr_log(&format!(
                "vr: timing native={:.1}fps xr_gaps={} worker_us p50={} p95={} max={} over_budget={} tier={}",
                real.saturating_sub(self.base) as f64 * 1e9 / elapsed as f64,
                self.missed,
                self.work[n / 2],
                self.work[n * 95 / 100],
                self.work[n - 1],
                self.work.iter().filter(|v| **v > period / 1000).count(),
                adaptive_tier()
            ));
            self.start = now;
            self.base = real;
            self.missed = 0;
            self.work.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn governor_recovers_and_limits_distance() {
        for hz in [72, 80, 90, 120] {
            let mut g = Governor::default();
            let mut n = 0;
            for t in 0..=22 {
                let tier = g.observe(t * 1_000_000_000, n, 2_000_000_000 / hz, limit(1));
                assert!(tier <= 6);
                n += hz / 2 - 3;
            }
            assert_eq!(g.tier, 6);
            for t in 23..=30 {
                g.observe(t * 1_000_000_000, n, 2_000_000_000 / hz, limit(2));
                n += hz / 2 - 3;
            }
            assert_eq!(g.tier, 8);
            for t in 31..=36 {
                g.observe(t * 1_000_000_000, n, 2_000_000_000 / hz, limit(2));
                n += hz / 2;
            }
            assert_eq!(g.tier, 7);
            assert_eq!(g.observe(37_000_000_000, n, 2_000_000_000 / hz, 0), 0);
        }
    }
    #[test]
    fn timing_gaps_and_discontinuities() {
        let mut trace = Trace::default();
        for t in [1, 2, 4, 7] {
            trace.record(t * 13_888_889, 13_888_889, 0, Some(std::time::Instant::now()));
        }
        assert_eq!(trace.missed, 3);
        trace.record(3_000_000_000, 13_888_889, 0, Some(std::time::Instant::now()));
        assert_eq!(trace.missed, 0);
        trace.record(3_013_888_889, 13_888_889, 0, None);
        assert!(trace.work.is_empty());
    }

    #[test]
    fn hud_wrap_recenter_and_modes() {
        let mut f = Follow::default();
        assert_eq!(f.update(1, 1, 0, 3.13, 0.), [0.; 2]);
        assert!(f.update(1, 13_888_889, 0, -3.13, 0.)[0].abs() < 0.03);
        let a = f.update(1, 27_777_778, 0, -2.5, 0.)[0];
        assert!(a > f.update(1, 41_666_667, 0, -2.5, 0.)[0]);
        assert_eq!(f.update(1, 55_555_556, 1, -2.5, 0.), [0.; 2]);
        assert!(f.update(2, 69_444_445, 1, 0.3, 0.)[0] > 0.3);
        assert_eq!(f.update(0, 83_333_334, 1, 0.3, 0.), [0.; 2]);
    }
}
