//! Count distinct stereo images accepted by OpenXR, independently of the
//! desktop swapchain. A repeated submission with a newer head pose is not FG.
use std::sync::atomic::{AtomicU32, Ordering};

// Quantize the filtered stereo baseline once for both the title and AFW.
// Small per-refresh eye pose fluctuations must not invalidate DLSS history.
#[derive(Default)]
pub(crate) struct EyeSpacing {
    current: u32,
    mean: f32,
    sustained: u8,
    pub(super) suppressed: u32,
}
impl EyeSpacing {
    pub(crate) fn observe(&mut self, mm: f32) -> Option<u32> {
        if !(45.0..=85.0).contains(&mm) {
            self.sustained = 0;
            return None;
        }
        let sample = mm * 10.;
        if self.current == 0 {
            self.mean = sample;
        } else {
            self.mean += (sample - self.mean) * 0.2;
            if (self.mean - self.current as f32).abs() < 3.0 {
                self.sustained = 0;
            } else {
                self.sustained += 1;
            }
            if self.sustained < 6 {
                self.suppressed += u32::from(sample.round() as u32 != self.current);
                return None;
            }
        }
        self.sustained = 0;
        self.current = self.mean.round() as u32;
        Some(self.current)
    }
}

// Only reuse both protected inputs of an already reconstructed pair. Repeated
// submissions never extend the deadline. Two normal slots plus two for a gap.
#[derive(Default)]
pub(super) struct Continuity {
    pair: Option<([u64; 2], i64)>,
}
impl Continuity {
    pub(super) fn pinned(&self) -> bool {
        self.pair.is_some()
    }

    pub(super) fn observe(&mut self, pair: Option<[u64; 2]>, display: i64) {
        if self.pair.map(|v| v.0) != pair {
            self.pair = pair.map(|ids| (ids, display));
        }
    }

    pub(super) fn hold(&self, fronts: [u64; 2], next: u64, display: i64, period: u64) -> bool {
        let Some((ids, start)) = self.pair else { return false };
        let age = display.saturating_sub(start);
        ids == fronts && next > ids[0].max(ids[1]) && age > 0
            && (age as u64) < period.saturating_mul(4).min(75_000_000)
    }
}

static SHOWN: AtomicU32 = AtomicU32::new(0);

pub(crate) fn shown_fps() -> Option<f64> {
    let fps = SHOWN.load(Ordering::Relaxed);
    let active = super::afw_fg_selected() || (super::alternate_selected() && !super::screen_view());
    (active && fps != 0).then_some(fps as f64 / 100.0)
}

// Reserve just the refresh after a midpoint for its real endpoint.
// A missed display deadline or multiple new copies means we should catch up.
pub(super) fn endpoint_due(
    midpoint: i64,
    display: i64,
    period: u64,
    last: u64,
    newest: u64,
) -> bool {
    let dt = display.saturating_sub(midpoint);
    dt > 0 && (dt as u64) < period + period / 2 && newest.checked_sub(last) == Some(1)
}

#[derive(Default)]
pub(super) struct Meter {
    start: Option<u64>,
    last: Option<(u64, bool)>,
    distinct: u32,
    midpoints: u32,
}

impl Meter {
    fn sample(&mut self, now: u64, image: Option<(u64, bool)>, endpoints_only: bool) -> Option<u32> {
        let Some(image) = image else {
            *self = Self::default();
            return Some(0);
        };
        let elapsed = now.saturating_sub(*self.start.get_or_insert(now));
        if self.last.replace(image).is_some_and(|prev| prev != image) {
            self.distinct += 1;
            self.midpoints += u32::from(image.1);
        }
        if elapsed < 750 {
            return None;
        }
        let rate = if (endpoints_only || self.midpoints > 0) && elapsed < 2000 {
            (self.distinct as u64 * 100_000 / elapsed) as u32
        } else {
            0
        };
        self.start = Some(now);
        self.distinct = 0;
        self.midpoints = 0;
        Some(rate)
    }

    pub(super) fn publish(&mut self, now: u64, image: Option<(u64, bool)>) {
        // Alternate 1x completes a stereo image on each eye update without
        // inserting extra pairs. Count actual changes, never the headset ticks.
        let endpoints_only = super::alternate_selected() && super::framegen::alternate_output() == 1;
        if let Some(rate) = self.sample(now, image, endpoints_only) {
            SHOWN.store(rate, Ordering::Relaxed);
        }
    }
}

// Some runtimes return a multiple of the headset period on missed refreshes.
// Never feed those intermittent doubles back into the game's frame limiter.
#[derive(Default)]
pub(super) struct Period {
    stable: u64,
    slower: u32,
}
impl Period {
    pub(super) fn observe(&mut self, raw: u64, aer: bool) -> u64 {
        let next = raw.clamp(5_000_000, 25_000_000);
        if aer && self.stable != 0 && raw > self.stable + 200_000 {
            self.slower += 1;
            // Recognise missed refreshes before clamping 27.78 ms to 25 ms.
            let multiple = (raw + self.stable / 2) / self.stable;
            if (multiple >= 2 && raw.abs_diff(self.stable * multiple) < 300_000 && raw > 25_000_000)
                || self.slower < 30
            {
                self.slower = self.slower.min(30);
                return self.stable;
            }
        }
        self.slower = 0;
        self.stable = next;
        next
    }
}

#[cfg(test)]
pub(crate) fn simulate_72hz() {
    let mut m = Meter::default();
    m.publish(0, Some((0, false)));
    for i in 1..=54 {
        m.publish(i * 750 / 54, Some((i.div_ceil(2), i % 2 == 1)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stereo_hold_is_bounded_and_requires_both_original_slots() {
        for hz in [72, 80, 90, 120] {
            let p = 1_000_000_000 / hz;
            let mut c = Continuity::default();
            let ids = [42, 41];
            assert!(!c.pinned());
            c.observe(Some(ids), 0);
            assert!(!c.hold(ids, 42, p, p as u64));
            assert!(!c.hold([40, 41], 43, p, p as u64));
            for tick in 1..=5 {
                assert_eq!(c.hold(ids, 43, p * tick, p as u64), tick < 4);
                c.observe(Some(ids), p * tick);
            }
            c.observe(Some([42, 43]), 6 * p);
            assert!(c.hold([42, 43], 44, 7 * p, p as u64));
            c.observe(None, 7 * p);
            assert!(!c.pinned());
        }
    }

    #[test]
    fn eye_spacing_rejects_jitter_but_tracks_real_adjustments() {
        let mut ipd = EyeSpacing::default();
        assert_eq!(ipd.observe(f32::NAN),None);
        assert_eq!(ipd.observe(59.4),Some(594));
        for i in 0..300 {
            assert_eq!(ipd.observe([59.3,59.5,59.4][i%3]),None);
        }
        assert_eq!(ipd.suppressed,200);
        assert_eq!(ipd.observe(70.),None);
        for _ in 0..60 {ipd.observe(64.);}
        assert!(ipd.current.abs_diff(640)<=3);
        assert_eq!(ipd.observe(0.),None);
    }

    #[test]
    fn early_copies_keep_even_motion() {
        for period in [13_888_889i64, 11_111_111] {
            let mut last = 0;
            let mut previous = None;
            for (tick, newest) in [0, 0, 1, 2, 2, 2, 3, 4, 4, 4, 5, 5].into_iter().enumerate() {
                let now = tick as i64 * period;
                let hold =
                    previous.is_some_and(|t| endpoint_due(t, now, period as u64, last, newest));
                let selected = if hold { last } else { newest };
                let generated = selected != last;
                let position = selected * 2 - u64::from(generated);
                assert_eq!(position, tick.saturating_sub(1) as u64);
                previous = generated.then_some(now);
                last = selected;
            }
            assert!(!endpoint_due(0, period * 2, period as u64, 1, 2));
            assert!(!endpoint_due(0, period, period as u64, 1, 3));
            assert!(!endpoint_due(0, period, period as u64, 1, 1));
            assert!(!endpoint_due(period, 0, period as u64, 1, 2));
        }
    }

    #[test]
    fn refresh_and_skips() {
        let mut period = Period::default();
        for _ in 0..300 {
            assert_eq!(period.observe(13_888_900, true), 13_888_900);
            assert_eq!(period.observe(27_777_800, true), 13_888_900);
        }
        assert_eq!(period.observe(11_111_111, true), 11_111_111);
        for _ in 0..30 {
            period.observe(13_888_900, true);
        }
        assert_eq!(period.stable, 13_888_900);
        assert_eq!(period.observe(20_000_000, false), 20_000_000);
    }

    #[test]
    fn alternate_counts_completed_pairs_and_skips_repeated_headset_ticks() {
        // 30 title presents, 90 headset ticks, two distinct phases only at 2x.
        for output in [1, 2] {
            let mut meter = Meter::default();
            let mut rate = None;
            for tick in 0..=90 {
                let extra = output == 2 && tick % 3 == 2;
                let id = (tick / 3) * 16 + u64::from(extra);
                rate = meter.sample(tick * 750 / 90, Some((id, extra)), output == 1);
            }
            assert_eq!(rate, Some(4000 * output));
        }
    }

    #[test]
    fn actual_stereo_pairs_exclude_repeats() {
        let mut meter = Meter::default();
        assert_eq!(meter.sample(0, Some((0, false)), false), None);
        for i in 1..=54 {
            let fps = meter.sample(i * 750 / 54, Some((i.div_ceil(2), i % 2 == 1)), false);
            if i == 54 {
                assert_eq!(fps, Some(7200));
            }
        }
        for i in 1..=54 {
            let fps = meter.sample(750 + i * 750 / 54, Some((27 + i.div_ceil(3), i % 3 == 1)), false);
            if i == 54 {
                assert_eq!(fps, Some(4800));
            }
        }
        assert_eq!(meter.sample(2250, Some((45, false)), false), Some(0));
        assert_eq!(meter.sample(2300, None, false), Some(0));
    }
}
