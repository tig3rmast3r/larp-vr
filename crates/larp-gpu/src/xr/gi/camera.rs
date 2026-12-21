//! Match identical camera tags, independently of command-list recording order.
//! The view comes from the actual GI viewport. Never infer it from frame parity.
use crate::dlssfg::{Camera, View};
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(crate) struct Sample {
    pub eye: usize,
    pub serial: u64,
    pub view: View,
}

type Tag = (usize, u64);
const REQUIRED: u8 = 3;
const AHEAD: usize = 4;
const MAX_AGE: Duration = Duration::from_millis(200);
static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct Gate {
    pending: VecDeque<(Tag, Instant)>,
    last: Option<(Tag, Instant)>,
    streak: u8,
}

impl Gate {
    fn reset(&mut self) {
        self.pending.clear();
        self.last = None;
        self.streak = 0;
    }

    fn record(&mut self, tag: Option<Tag>, now: Instant) -> bool {
        let Some((eye, serial)) = tag.filter(|&(e, s)| e < 2 && s != 0) else {
            self.reset();
            return false;
        };
        let previous = self.pending.back().copied().or(self.last);
        // Every pending camera needs a matching tag from the other pass, in order.
        // Duplicates, skips and recenter gaps invalidate the entire run.
        if self.pending.len() >= AHEAD
            || self
                .pending
                .front()
                .is_some_and(|&(_, t)| now.saturating_duration_since(t) >= MAX_AGE)
            || previous.is_some_and(|((e, s), t)| {
                e == eye
                    || s.checked_add(1) != Some(serial)
                    || now.saturating_duration_since(t) >= MAX_AGE
            })
        {
            self.reset();
            return false;
        }
        self.pending.push_back(((eye, serial), now));
        self.streak == REQUIRED
    }

    fn verify(&mut self, sr: Option<Tag>, now: Instant) -> bool {
        if let Some((tag, at)) = self.pending.pop_front()
            && sr == Some(tag)
            && now.saturating_duration_since(at) < MAX_AGE
        {
            self.last = Some((tag, at));
            self.streak = (self.streak + 1).min(REQUIRED);
            return true;
        }
        self.reset();
        false
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Pass {
    #[default]
    Denoiser,
    Sr,
}

// Each lane (GI, opaque or alpha reflections) pairs its own tags with SR.
// Either worker may arrive first. Only the leading worker can extend the
// queue, and the other must confirm its exact front. Once drained, the
// next pair can change order without losing the run of confirmed cameras.
#[derive(Default)]
pub(crate) struct Pairing {
    gate: Gate,
    leading: Pass,
    forward: u64,
    reverse: u64,
    misses: u64,
}

impl Pairing {
    pub(crate) fn gi(&mut self, tag: Option<Tag>, now: Instant) -> bool {
        self.observe(Pass::Denoiser, tag, now)
    }

    pub(crate) fn sr(&mut self, tag: Option<Tag>, now: Instant) {
        self.observe(Pass::Sr, tag, now);
    }

    fn observe(&mut self, pass: Pass, tag: Option<Tag>, now: Instant) -> bool {
        if self.gate.pending.is_empty() || self.leading == pass {
            self.leading = pass;
            let ready = self.gate.record(tag, now);
            // A valid tag stays pending even during warmup. An empty
            // queue here signals that record() rejected this callback.
            self.misses += u64::from(self.gate.pending.is_empty());
            return ready;
        }
        let newer = tag
            .zip(self.gate.pending.back())
            .is_some_and(|((_, serial), &((_, last), _))| serial > last);
        if !self.gate.verify(tag, now) {
            self.misses += 1;
            // A dropped callback can leave the next pair half a frame out
            // of phase indefinitely. Start over from a strictly newer tag,
            // never from a duplicate, a late confirmation or a queued view.
            // This tag cannot produce history or count as a confirmation.
            if newer {
                self.leading = pass;
                self.gate.record(tag, now);
            }
            return false;
        }
        match self.leading {
            Pass::Denoiser => self.forward += 1,
            Pass::Sr => self.reverse += 1,
        }
        self.gate.streak == REQUIRED
    }

    pub(crate) fn streak(&self) -> u8 {
        self.gate.streak
    }
}

#[derive(Default)]
struct State {
    pairing: Pairing,
    early: Option<Tag>,
    near_bits: Option<u32>,
    recorded: u64,
    untagged: u64,
    invalid: u64,
    allowed: u64,
    last_log: Option<Instant>,
    logged_ready: bool,
}

pub(crate) fn view(c: &Camera) -> Option<View> {
    // The title passes swapped planes to its inverted-depth dispatch.
    View::of_dispatch(c, [c.far, c.near], c.fov_degrees.to_radians(), true)
}

// Cumulative counters only. A diagnostic read must never wait for the renderer.
pub(crate) fn counters() -> Option<[u64; 7]> {
    let s = STATE.try_lock().ok()?;
    Some([s.recorded, s.allowed, s.untagged, s.invalid,
        s.pairing.forward, s.pairing.reverse, s.pairing.misses])
}

/// Called once per frame at the selected GI pass, even during qualification.
pub(crate) fn at_record() -> Option<Sample> {
    let c = crate::dlssfg::current_camera();
    let tag = crate::xr::sr_eye(c);
    let view = c.as_ref().and_then(view);
    let mut s = crate::xr::lock(&STATE);
    s.early = tag;
    s.near_bits = c.map(|c| c.near.to_bits());
    s.recorded += 1;
    s.untagged += u64::from(tag.is_none());
    s.invalid += u64::from(view.is_none());
    if !s.pairing.gi(tag.filter(|_| view.is_some()), Instant::now()) {
        return None;
    }
    let (eye, serial) = tag?;
    s.allowed += 1;
    Some(Sample {
        eye,
        serial,
        view: view?,
    })
}

/// Pass None on an unpaired dispatch, a reset or an unsupported depth mode.
pub(crate) fn at_sr(pair: Option<Tag>) {
    let mut s = crate::xr::lock(&STATE);
    let now = Instant::now();
    s.pairing.sr(pair, now);
    let streak = s.pairing.streak();
    let ready = streak == REQUIRED;
    let interval = if ready != s.logged_ready { 1 } else { 5 };
    if s.last_log
        .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(interval))
    {
        tracing::info!(
            sr = ?pair, latest_record = ?s.early, near_bits = ?s.near_bits,
            recorded = s.recorded, untagged = s.untagged, invalid = s.invalid,
            matched = s.pairing.forward + s.pairing.reverse, missed = s.pairing.misses,
            sr_first = s.pairing.reverse, gi_first = s.pairing.forward, allowed = s.allowed,
            streak, ready, "AER: GI camera"
        );
        s.last_log = Some(now);
        s.logged_ready = ready;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(serial: u64) -> Option<Tag> {
        Some(((serial as usize - 1) & 1, serial))
    }

    #[test]
    fn sr_first_matches_the_same_tag_not_the_following_eye() {
        let now = Instant::now();
        let mut p = Pairing::default();
        p.sr(None, now);
        assert!(!p.gi(None, now));
        // SR may be recorded before GI on a different worker.
        for n in 315..=318 {
            p.sr(tag(n), now);
            assert_eq!(p.gi(tag(n), now), n >= 317);
        }
        assert_eq!((p.forward, p.reverse), (0, 4));
        p.sr(tag(319), now);
        assert!(!p.gi(tag(320), now));
        assert_eq!(p.streak(), 0);
    }

    #[test]
    fn gi_first_still_works_and_menu_requires_new_confirmation() {
        let now = Instant::now();
        let mut p = Pairing::default();
        for n in 1..=12 {
            assert_eq!(p.gi(tag(n), now), n >= 4);
            p.sr(tag(n), now);
        }
        assert_eq!((p.forward, p.reverse), (12, 0));
        p.sr(None, now);
        assert!(!p.gi(None, now));
        assert_eq!(p.streak(), 0);
        p.sr(tag(23), now);
        assert!(!p.gi(tag(23), now));
    }

    #[test]
    fn changing_worker_order_keeps_continuous_camera_pairs() {
        let start = Instant::now();
        let mut p = Pairing::default();
        // Isolated SR-first frame, then a short burst and alternating order.
        // Keep real serials continuous across several 64-slot pose-ring wraps.
        let mut reversed = 0;
        for n in 1..=192 {
            let now = start + Duration::from_nanos(n * 1_000_000_000 / 45);
            let later = now + Duration::from_micros(100);
            let allowed = if n == 10 || (62..=65).contains(&n) || (n > 96 && n % 2 == 0) {
                reversed += 1;
                p.sr(tag(n), now);
                p.gi(tag(n), later)
            } else {
                let ready = p.gi(tag(n), now);
                p.sr(tag(n), later);
                ready
            };
            assert_eq!(allowed, n >= 4, "serial {n}");
        }
        assert_eq!((p.forward, p.reverse, p.misses), (192 - reversed, reversed, 0));
    }

    #[test]
    fn mixed_order_requires_three_confirmations_and_drains_in_order() {
        let now = Instant::now();
        let mut p = Pairing::default();
        p.sr(tag(1), now);
        assert!(!p.gi(tag(1), now));
        assert!(!p.gi(tag(2), now));
        p.sr(tag(2), now);
        p.sr(tag(3), now);
        p.sr(tag(4), now);
        assert_eq!(p.streak(), 2);
        assert!(p.gi(tag(3), now));
        assert!(p.gi(tag(4), now));
        assert!(p.gi(tag(5), now));
        assert!(p.gi(tag(6), now));
        p.sr(tag(5), now);
        p.sr(tag(6), now);
        assert_eq!((p.forward, p.reverse, p.misses), (3, 3, 0));
        p.sr(tag(7), now);
        p.sr(tag(8), now);
        assert!(!p.gi(tag(8), now));
        assert_eq!((p.streak(), p.misses), (0, 1));
        assert!(!p.gi(tag(7), now));
    }

    #[test]
    fn order_change_never_hides_a_cut_or_an_invalid_camera() {
        let now = Instant::now();
        for (next, elapsed) in [
            (None, Duration::ZERO),
            (tag(3), Duration::ZERO),
            (Some((0, 4)), Duration::ZERO),
            (tag(6), Duration::ZERO),
            (tag(4), MAX_AGE),
        ] {
            let mut p = Pairing::default();
            for n in 1..=3 {
                assert!(!p.gi(tag(n), now));
                p.sr(tag(n), now);
            }
            assert_eq!(p.streak(), REQUIRED);
            p.sr(next, now + elapsed);
            assert_eq!((p.streak(), p.misses), (0, 1));
            assert!(!p.gi(tag(4), now + elapsed));
        }
    }

    #[test]
    fn missing_callback_requalifies_without_getting_stuck_out_of_phase() {
        let now = Instant::now();
        for sr_first in [false, true] {
            let mut p = Pairing::default();
            for n in 1..=4 {
                p.gi(tag(n), now);
                p.sr(tag(n), now);
            }
            if sr_first {
                assert!(p.gi(tag(5), now));
            } else {
                p.sr(tag(5), now);
            }
            for n in 6..=12 {
                if sr_first {
                    p.sr(tag(n), now);
                    assert_eq!(p.gi(tag(n), now), n >= 8);
                } else {
                    assert_eq!(p.gi(tag(n), now), n >= 9);
                    p.sr(tag(n), now);
                }
            }
            assert_eq!((p.streak(), p.misses), (REQUIRED, 1));
        }
    }

    #[test]
    fn sr_first_cannot_reuse_a_duplicate_or_expired_frame() {
        let now = Instant::now();
        for stale in [true, false] {
            let mut p = Pairing::default();
            for n in 1..=4 {
                p.sr(tag(n), now);
                assert_eq!(p.gi(tag(n), now), n >= 3);
            }
            if stale {
                p.sr(tag(5), now);
                assert!(!p.gi(tag(5), now + MAX_AGE));
            } else {
                assert!(!p.gi(tag(4), now));
            }
            assert_eq!(p.streak(), 0);
        }
    }

    fn qualify(g: &mut Gate, now: Instant) {
        for i in 1..=3 {
            assert!(!g.record(tag(i), now));
            assert!(g.verify(tag(i), now));
        }
    }

    #[test]
    fn only_confirmed_tags_qualify_even_with_render_ahead() {
        let now = Instant::now();
        let mut g = Gate::default();
        for i in 1..=3 {
            assert!(!g.record(tag(i), now));
        }
        assert!(g.verify(tag(1), now));
        assert!(g.verify(tag(2), now));
        assert!(!g.record(tag(4), now));
        assert!(g.verify(tag(3), now));
        assert!(g.record(tag(5), now));
        assert!(g.verify(tag(4), now));
        assert!(g.verify(tag(5), now));
        assert!(!g.verify(tag(5), now));
        assert!(!g.record(tag(6), now));
    }

    #[test]
    fn menu_duplicate_wrong_eye_bad_tag_or_skip_require_new_confirmation() {
        let now = Instant::now();
        for bad in [
            None,
            tag(3),
            Some((0, 4)),
            Some((2, 4)),
            Some((1, 0)),
            tag(6),
        ] {
            let mut g = Gate::default();
            qualify(&mut g, now);
            assert!(!g.record(bad, now));
            assert!(!g.verify(bad, now));
            qualify(&mut g, now);
            assert!(g.record(tag(4), now));
        }
    }

    #[test]
    fn sr_mismatch_cannot_skip_a_pending_tag_or_reuse_a_view() {
        let now = Instant::now();
        for bad in [None, tag(3), tag(5), Some((0, 4))] {
            let mut g = Gate::default();
            qualify(&mut g, now);
            assert!(g.record(tag(4), now));
            assert!(g.record(tag(5), now));
            assert!(!g.verify(bad, now));
            assert!(!g.verify(tag(4), now));
            assert!(!g.record(tag(6), now));
        }
    }

    #[test]
    fn expiry_and_overflow_invalidate_the_run() {
        let now = Instant::now();
        let mut g = Gate::default();
        qualify(&mut g, now);
        assert!(!g.record(tag(4), now + MAX_AGE));
        qualify(&mut g, now);
        assert!(g.record(tag(4), now));
        assert!(!g.verify(tag(4), now + MAX_AGE));
        qualify(&mut g, now);
        for i in 4..4 + AHEAD as u64 {
            assert!(g.record(tag(i), now));
        }
        assert!(!g.record(tag(4 + AHEAD as u64), now));
        assert!(!g.verify(tag(4), now));
    }

    #[test]
    fn view_requires_a_valid_projection_and_uses_reverse_z() {
        let mut c = Camera {
            matrix: std::array::from_fn(|r| std::array::from_fn(|j| if j == r { 1. } else { 0. })),
            near: 0.1,
            far: 1000.,
            fov_degrees: 90.,
            aspect: 1.,
        };
        let v = view(&c).unwrap();
        let z = |d: f64| (v.to_clip[3][2] - d * v.to_clip[2][2]) / d;
        assert!((z(c.near.into()) - 1.).abs() < 1e-6);
        assert!(z(c.far.into()).abs() < 1e-6);
        assert!((v.fov - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        c.fov_degrees = f32::NAN;
        assert!(view(&c).is_none());
        c.fov_degrees = 90.;
        c.matrix[0][0] = 0.;
        assert!(view(&c).is_none());
    }
}
