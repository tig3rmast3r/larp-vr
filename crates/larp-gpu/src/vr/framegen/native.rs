//! Native Stereo. Both real eyes share the same simulation tick. Only temporal
//! samples are synthesized, using the very same OFXR eye provider as Alternate.
use super::{
    DepthSnapshot, Eye, ID3D12CommandQueue, ID3D12Device, ID3D12Resource, Input, Output, Relaxed,
    STATE, Sample, elapsed_ms, vr_log,
};
use crate::vr::{SharedFrame, alternate_input::Pass};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::vr) struct Stamp {
    pub pair: u64,
    pub eye: usize,
    pub space: u32,
}
fn coherent(left: Stamp, right: Stamp, a: Pass, b: Pass, swap: bool) -> bool {
    left.eye == 0
        && right.eye == 1
        && left.pair == right.pair
        && left.space == right.space
        && a.swap == swap
        && b.swap == swap
        && a.serial.checked_add(1) == Some(b.serial)
}

// Never fall back to the latest *individual* eye. If only the next left is
// available, keep displaying the most recent complete pair. Copy completion,
// camera tick and producer order are independent constraints.
pub(in crate::vr) fn select(
    eyes: &[VecDeque<SharedFrame>; 2],
    done: u64,
    swap: bool,
    drain: Option<u64>,
    space: u32,
) -> Option<([SharedFrame; 2], Pass)> {
    if done == u64::MAX {
        return None;
    }
    let i = usize::from(swap);
    let mut newest = None;
    for right in eyes[1 - i].iter().rev().filter(|r| r.fence_val <= done) {
        let (Some(b), Some(sr)) = (right.alternate_input, right.native_stamp) else {
            continue;
        };
        if sr.space != space || right.is_gen || right.stamped_q.is_none() {
            continue;
        }
        for left in eyes[i].iter().rev() {
            let (Some(a), Some(sl)) = (left.alternate_input, left.native_stamp) else {
                continue;
            };
            if !coherent(sl, sr, a, b, swap)
                || left.is_gen
                || left.stamped_q.is_none()
                || left.fence_val.checked_add(1) != Some(right.fence_val)
                || left.slot == right.slot
                || left.pose_ms.abs_diff(right.pose_ms) >= 250
                || (left.width, left.height, left.format)
                    != (right.width, right.height, right.format)
                || left
                    .live_fov_rad
                    .zip(right.live_fov_rad)
                    .is_none_or(|(a, b)| (a - b).abs() >= 0.01)
            {
                continue;
            }
            let mut pass = b;
            pass.serial = sr.pair;
            pass.reset |= a.reset;
            // Keep the command ring in pass order. Reorder entire frames (including
            // guides and poses) only after matching the two captures from one tick.
            pass.swap = swap;
            let mut frames = [left.clone(), right.clone()];
            if pass.swap {
                frames.swap(0, 1);
            }
            let pick = (frames, pass);
            if newest.is_none() {
                if drain.is_none()
                    || drain == Some(sr.pair)
                    || pass.reset
                    || drain.is_some_and(|id| id.checked_add(1) != Some(sr.pair))
                {
                    return Some(pick);
                }
                newest = Some(pick);
            } else if drain == Some(sr.pair) {
                return Some(pick);
            }
            break;
        }
    }
    newest
}

type Shape = (u64, u32, i32);
pub(in crate::vr) struct Native {
    pub settings: (u32, u32),
    eyes: [Eye; 2],
    dlss: Option<crate::dlssfg::native::Stereo>,
    gaps: u64,
    waiting_since: Option<u64>,
    phased: bool,
    last: Option<(Input, u64, Shape)>,
    pending: VecDeque<(Output, f32)>,
    previous_right: Option<DepthSnapshot>,
    last_capture: Option<u64>,
    start_ns: i64,
    spacing_ns: u64,
    shown_phase: Option<usize>,
    endpoint_due: bool,
    broken: bool,
    stats: [u64; 6],
}

impl Native {
    pub(in crate::vr) fn new(settings: (u32, u32)) -> Self {
        STATE.store(0, Relaxed);
        // Quality zero selects NGX. Hybrid always has a nonzero OFA percentage.
        let dlss = settings.1 == 0 && settings.0 > 1;
        vr_log(&format!("vr: Native Stereo {}x, paired real eyes, {}",
            settings.0, if dlss {"DLSS FG".into()} else {format!("Hybrid {}%",settings.1)}));
        let phased = !dlss && settings.0 >= 3 && super::API.get_or_init(super::load)
            .as_ref().is_ok_and(|api| api.phased.is_some());
        if !dlss && settings.0 >= 3 {
            vr_log(if phased { "vr: Native Hybrid synthesis per phase" }
                   else { "vr: Native Hybrid batch (legacy provider)" });
        }
        Self {
            settings,
            phased,
            eyes: Default::default(),
            dlss: dlss.then(Default::default),
            gaps: 0,
            waiting_since: None,
            last: None,
            pending: VecDeque::new(),
            previous_right: None,
            last_capture: None,
            start_ns: 0,
            spacing_ns: 0,
            shown_phase: None,
            endpoint_due: false,
            broken: false,
            stats: [0; 6],
        }
    }
    pub(in crate::vr) fn interrupt(&mut self) {
        if self.last.take().is_some() {
            self.stats[5] += 1
        }
        self.pending.clear();
        self.previous_right = None;
        if let Some(ng) = &mut self.dlss { ng.interrupt(); }
        self.last_capture = None;
        self.spacing_ns = 0;
        self.shown_phase = None;
        self.endpoint_due = false;
        for eye in &mut self.eyes {
            eye.pose = None;
            eye.endpoint = None;
        }
        if !self.broken && !(self.dlss.is_some() && STATE.load(Relaxed)==4) {
            STATE.store(0, Relaxed);
        }
    }
    pub(in crate::vr) fn drain(&self) -> Option<u64> {
        let (input, when, _) = self.last?;
        (self.endpoint_due && elapsed_ms().saturating_sub(when) < 150).then_some(input.serial)
    }
    #[cfg(test)]
    pub(in crate::vr) fn phased(&self) -> bool {
        self.phased
    }
    pub(in crate::vr) fn report(&self) {
        vr_log(&format!(
            "vr: Native Stereo {}x [pairs,{},ofa,intermediates,real,resets]={:?} gaps={}",
            self.settings.0, if self.dlss.is_some() {"dlssg"} else {"hybrid"}, self.stats, self.gaps
        ));
    }
    pub(in crate::vr) fn display(
        &mut self,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        list: Option<&windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList>,
        input: Input,
        colors: [&ID3D12Resource; 2],
        guidance: &[Option<DepthSnapshot>; 2],
        (display_ns, period_ns, capture_ms): (i64, u64, u64),
    ) -> Option<(Output, f32)> {
        let (rate, quality) = self.settings;
        let now = elapsed_ms();
        let d = unsafe { colors[0].GetDesc() };
        let shape = (d.Width, d.Height, d.Format.0);
        let mut advance = true;
        if let Some((prev, at, old)) = self.last {
            let same = shape == old
                && prev.space == input.space
                && prev.fresh == input.fresh
                && (prev.fov - input.fov).abs() < 0.01
                && (prev.baseline - input.baseline).abs() < 0.0005;
            if same && prev.serial == input.serial {
                advance = false;
            } else if !same
                || input.reset
                || prev.serial.checked_add(1) != Some(input.serial)
                || now.saturating_sub(at) >= 250
            {
                self.interrupt();
            }
        }
        if advance {
            self.pending.clear();
            self.endpoint_due = false;
            self.stats[0] += 1;
            self.shown_phase = None;
            self.start_ns = display_ns;
            let period = period_ns.max(1);
            // Filter real pair intervals, not eye intervals. At 90 Hz/22.5 pairs
            // per second 2x should yield [half,half,real,real], not a 1:3 cadence.
            if let Some(last) = self.last_capture.replace(capture_ms) {
                let elapsed = capture_ms.saturating_sub(last) * 1_000_000;
                if (period..=120_000_000).contains(&elapsed) {
                    let sample = elapsed / rate as u64;
                    self.spacing_ns = if self.spacing_ns == 0 {
                        sample
                    } else {
                        (3 * self.spacing_ns + sample) / 4
                    };
                }
            }
            self.spacing_ns = self.spacing_ns.max(period);
            let prior = self.last.map(|(p,_,_)|p.poses);
            self.last = Some((input, now, shape));
            if rate > 1 && !self.broken {
                // Native order before a possible eye swap is Lprev,Rprev,L,R.
                // Both guides must span exactly the same interval. Never mix a
                // stale mono guide on one side with optical fallback on the other.
                let first = input.fresh;
                let ordered = guidance[first].as_ref().is_some_and(|l| {
                    super::matches_middle(l, self.previous_right.as_ref())
                        && guidance[1 - first]
                            .as_ref()
                            .is_some_and(|r| super::matches_middle(r, Some(l)))
                });
                let both = ordered
                    && (0..2).all(|i| {
                        guidance[i]
                            .as_ref()
                            .is_some_and(|d| super::guide_for(d, self.eyes[i].endpoint).is_some())
                    });
                self.previous_right = guidance[1 - first].clone().map(|mut d| {
                    d.motion = None;
                    d.depth = None;
                    d
                });
                if let Some(ng) = &mut self.dlss {
                    // Let the game run freely on prolonged guide loss. A later
                    // consecutive pair can re-prime NGX and restore pacing.
                    let since = *self.waiting_since.get_or_insert(now);
                    let waiting = waiting_state(since, now);
                    if waiting == 4 && STATE.load(Relaxed)!=4 {
                        vr_log("vr: Native DLSS FG waiting for consecutive guides, releasing rate lock");
                    }
                    // Both real inputs must come from this same update, and each
                    // field must refer to the prior render of the same eye.
                    let [Some(a),Some(b)] = guidance.each_ref().map(Option::as_ref) else {
                        self.interrupt();
                        STATE.store(waiting,Relaxed);
                        return None;
                    };
                    let pair = [a,b];
                    let valid = super::matches_middle(pair[1-first],Some(pair[first]))
                        && pair[0].render == pair[1].render
                        && pair.iter().enumerate().all(|(i,d)| !d.reset && d.depth.is_some()
                            && d.motion.is_some() && d.cam_mtx.is_some()
                            && d.motion_stamp.is_some_and(|s| (s.recording & 1) as usize == (i ^ first))
                            && (d.near.to_bits() & 1) as usize == (i ^ first));
                    let follows = ordered && pair.iter().enumerate().all(|(i,d)|
                        self.eyes[i].endpoint.is_some_and(|p| p.precedes(d,2)));
                    for (eye,d) in self.eyes.iter_mut().zip(pair) {
                        eye.endpoint=super::Endpoint::of(d);
                    }
                    if !valid {
                        self.gaps+=1;
                        if self.gaps.is_power_of_two() {
                            vr_log(&format!("vr: Native DLSS FG guide gaps={} (seq,reset,depth,motion,cam)={:?}",
                                self.gaps,pair.map(|d|(d.seq,d.reset,d.depth.is_some(),d.motion.is_some(),d.cam_mtx.is_some()))));
                        }
                        ng.interrupt();
                        STATE.store(waiting,Relaxed);
                        return None;
                    }
                    if !follows { ng.interrupt(); }
                    let list=list.expect("Native DLSS FG requires the open VR command list");
                    match ng.record(list,colors,pair,rate-1) {
                        Ok(images) if !images.is_empty() && prior.is_some() && follows => {
                            let old=prior.unwrap();
                            for (k,images) in images.into_iter().enumerate() {
                                let t=(k+1) as f32 / rate as f32;
                                let poses=std::array::from_fn(|i|super::q_nlerp(old[i],input.poses[i],t));
                                self.pending.push_back((Output{images,poses,extra:true},t));
                            }
                            self.waiting_since=None;
                            self.stats[1]+=1;
                            self.endpoint_due=true;
                            STATE.store(1,Relaxed);
                        }
                        Ok(_) => STATE.store(waiting,Relaxed),
                        Err(e) => {
                            self.broken=true;
                            STATE.store(2,Relaxed);
                            vr_log(&format!("vr: Native DLSS FG disabled, real pairs only: {e}"));
                        }
                    }
                } else {
                let mut guides = guidance.clone();
                if !both {
                    for d in guides.iter_mut().flatten() {
                        d.motion = None;
                    }
                }
                // Both submissions advance their history even when either is priming.
                let mut results: [Result<Option<(Vec<Sample>, bool)>, String>; 2] =
                    std::array::from_fn(|i| {
                        self.eyes[i].advance(
                            device,
                            queue,
                            colors[i],
                            input.poses[i],
                            (rate, quality, true),
                            guides[i].as_ref(),
                            self.phased,
                        )
                    });
                if let Some(error) = results.iter().find_map(|r| r.as_ref().err()) {
                    vr_log(&format!(
                        "vr: Native Hybrid disabled, keeping native pairs: {error}"
                    ));
                    self.broken = true;
                    STATE.store(2, Relaxed);
                } else if let [Ok(Some((a, ga))), Ok(Some((b, gb)))] = &mut results {
                    let guided = *ga && *gb;
                    STATE.store(if guided { 1 } else { 3 }, Relaxed);
                    self.stats[if guided { 1 } else { 2 }] += 1;
                    for (k, ((l, ql), (r, qr))) in a.drain(..).zip(b.drain(..)).enumerate() {
                        self.pending.push_back((
                            Output {
                                images: [l, r],
                                poses: [ql, qr],
                                extra: true,
                            },
                            (k + 1) as f32 / rate as f32,
                        ));
                    }
                    self.endpoint_due = true;
                }
                }
            }
        }
        if self.endpoint_due {
            let phase = phase_at(
                display_ns.saturating_sub(self.start_ns).max(0) as u64,
                period_ns.max(1),
                self.spacing_ns.max(1),
            );
            if phase < self.pending.len() {
                // Both eyes share a display tick. Only slot zero is populated by
                // advance() in paced mode. A late tick may jump directly to slot
                // two. Never touch a skipped slot or redraw a repeated phase.
                if self.phased && phase != 0 && self.shown_phase != Some(phase) {
                    for (eye, guide) in self.eyes.iter().zip(guidance) {
                        if let Err(reason) = eye.draw_phase(phase, guide.as_ref()) {
                            vr_log(&format!("vr: Native Hybrid reverting to batch: {reason}"));
                            self.phased = false;
                            self.interrupt();
                            return None;
                        }
                    }
                }
                if self.shown_phase.replace(phase) != Some(phase) {
                    self.stats[3] += 1;
                }
                return self.pending.get(phase).cloned();
            }
            self.pending.clear();
        }
        if self.endpoint_due || advance {
            self.stats[4] += 1;
        }
        self.endpoint_due = false;
        None
    }
}
fn waiting_state(since: u64, now: u64) -> u32 {
    if now.saturating_sub(since) >= 1000 { 4 } else { 0 }
}
fn phase_at(age: u64, period: u64, spacing: u64) -> usize {
    (age.saturating_add(period / 2) / spacing.max(period).max(1)) as usize
}
#[cfg(test)]
mod tests {
    #[test]
    fn native_dlss_count_releases_cap_only_on_sustained_loss() {
        assert_eq!(super::waiting_state(100,1099),0);
        assert_eq!(super::waiting_state(100,1100),4);
        assert_eq!(super::waiting_state(1200,1201),0);
    }
    #[test]
    fn native_intervals_are_stereo_pair_intervals() {
        for rate in 1..=4 {
            assert_eq!(
                crate::vr::native_period(std::time::Duration::from_nanos(10), rate).as_nanos(),
                (rate * 5) as u128
            );
            for hold in [1u64, 2, 3] {
                for tick in 0..rate as u64 * hold {
                    assert_eq!(
                        super::phase_at(tick * 10, 10, hold * 10),
                        (tick / hold) as usize
                    );
                }
            }
        }
    }
    use super::*;
    #[test]
    fn native_pairs_require_same_tick_and_order() {
        let l = Stamp {
            pair: 40,
            eye: 0,
            space: 3,
        };
        let r = Stamp { eye: 1, ..l };
        let a = Pass {
            serial: 121,
            reset: false,
            swap: false,
        };
        let b = Pass { serial: 122, ..a };
        assert!(coherent(l, r, a, b, false));
        assert!(!coherent(l, Stamp { pair: 41, ..r }, a, b, false));
        assert!(!coherent(l, Stamp { space: 4, ..r }, a, b, false));
        assert!(!coherent(l, r, a, Pass { serial: 124, ..b }, false));
        assert!(!coherent(r, l, a, b, false));
        assert!(!coherent(l, r, a, b, true));
    }
}
