//! Real-frame cap for stereo OFA. Headset ticks guide the coarse
//! wait. Only the monotonic refresh grid determines the release deadline.
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::vr;

const GUARD: Duration = Duration::from_millis(2);
const RECOVERY: Duration = Duration::from_micros(200);

#[derive(Clone, Copy)]
struct Beat {
    grid: Instant,
    released: Instant,
    period: Duration,
}

impl Beat {
    fn finish(grid: Instant, released: Instant, period: Duration) -> Self {
        // Rebase after a stall. Only routine wakeup jitter can be recovered.
        let grid = if released.saturating_duration_since(grid) > GUARD { released } else { grid };
        Self { grid, released, period }
    }

    fn next(self, period: Duration) -> (Instant, Instant) {
        // Switching multiplier or refresh starts a new grid. Ignore nanosecond
        // variations in the runtime's display period.
        let base = if self.period.abs_diff(period) > RECOVERY { self.released } else { self.grid };
        let grid = base + period;
        // Never get ahead of the ideal grid. If the last sleep overshot,
        // recover at most 0.2 ms of that debt in any one interval.
        let due = grid.max(self.released + period.saturating_sub(RECOVERY));
        (grid, due)
    }
}

/// Wake on the penultimate tick at the latest. A stalled or drifting worker
/// cannot move the deadline or make us wait for an extra refresh.
fn coarse_wait(due: Instant, now: Instant, tick: Instant, refresh: Duration) -> Option<(u64, Duration)> {
    let budget = due.saturating_duration_since(now).saturating_sub(GUARD);
    if budget.is_zero() || refresh.is_zero() || now.saturating_duration_since(tick) > refresh + refresh / 2 {
        return None;
    }
    let distance = due.saturating_duration_since(tick) + refresh / 2;
    let ticks = u64::try_from(distance.as_nanos() / refresh.as_nanos()).ok()?;
    (ticks > 1).then(|| (ticks - 1, budget))
}

pub(super) fn pace(period: Duration, divisor: Option<u64>) {
    // Only the real present thread uses this lock. The OpenXR worker never
    // takes it, and the caller has released PRESENTING before entering.
    static LAST: Mutex<Option<Beat>> = Mutex::new(None);
    let mut last = super::held(&LAST);
    if let Some(previous) = *last {
        let (grid, due) = previous.next(period);
        if Instant::now() < due {
            if let Some(div) = divisor.filter(|d| (2..=4).contains(d))
                && let Some((seq, tick, _)) = vr::last_headset_frame()
                && let Some((frames, budget)) = coarse_wait(due, Instant::now(), tick, period / div as u32)
            {
                vr::wait_headset_frames(seq, frames, budget);
            }
            let remaining = due.saturating_duration_since(Instant::now());
            if remaining > GUARD { std::thread::sleep(remaining - GUARD); }
            while Instant::now() < due { std::hint::spin_loop(); }
            *last = Some(Beat::finish(grid, Instant::now(), period));
            return;
        }
    }
    // A real frame already arrived late. Do not repay slow game rendering.
    let now = Instant::now();
    *last = Some(Beat::finish(now, now, period));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optical_presents_never_outrun_the_display_divisor() {
        for hz in [72, 80, 90, 120] {
            let refresh = Duration::from_nanos(1_000_000_000 / hz);
            for divisor in [1, 2, 3, 4] {
                let period = refresh * divisor;
                let start = Instant::now();
                let mut last = Beat::finish(start, start, period);
                for i in 1..=240 {
                    let (grid, due) = last.next(period);
                    // Delayed xrWaitFrame must never accumulate into the next beat.
                    let tick = last.released + refresh + Duration::from_micros(900);
                    if let Some((frames, budget)) = coarse_wait(due, tick, tick, refresh) {
                        assert!(frames < u64::from(divisor));
                        assert!(tick + budget + GUARD <= due);
                    }
                    assert_eq!(due, start + period * i);
                    last = Beat::finish(grid, due, period);
                }
            }
        }
    }

    #[test]
    fn one_ms_sleep_overrun_every_ten_frames_does_not_accumulate() {
        for divisor in [1, 2, 3, 4] {
            let period = Duration::from_nanos(11_111_111) * divisor;
            let start = Instant::now();
            let mut last = Beat::finish(start, start, period);
            for i in 1..=1005 {
                let (grid, due) = last.next(period);
                let slip = if i % 10 == 0 { Duration::from_millis(1) } else { Duration::ZERO };
                let release = due + slip;
                assert_eq!(grid, start + period * i);
                assert!(release >= grid && release - grid <= Duration::from_millis(1));
                assert!(release - last.released >= period - RECOVERY);
                if i % 10 == 5 { assert_eq!(release, grid); }
                last = Beat::finish(grid, release, period);
            }
        }
    }

    #[test]
    fn stalls_and_multiplier_changes_rebase_without_a_burst() {
        let p = Duration::from_millis(10);
        let start = Instant::now();
        let due = start + p * 3;
        assert_eq!(coarse_wait(due, start, start, p), Some((2, p * 3 - GUARD)));
        assert_eq!(coarse_wait(due, start + p * 2, start, p), None);
        assert_eq!(coarse_wait(due, due - GUARD, due - GUARD, p), None);
        let late = Beat::finish(due, due + p * 2, p * 3);
        assert_eq!(late.next(p * 3).1, late.released + p * 3);
        let jitter = Beat::finish(due, due + Duration::from_millis(1), p * 3);
        assert_eq!(jitter.next(p * 2).1, jitter.released + p * 2);
    }
}
