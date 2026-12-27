//! Alternate-eye input, using the OFXR mixed-eye and direct 4x timelines.
//! The two mono handles own disjoint outputs. At n only the fresh eye is
//! advanced. The other eye's 3/4 texture remains valid until after this draw.
#[path="native.rs"]
pub(in crate::vr) mod native;
use super::{API, DepthSnapshot, Frame, Guide, OFA_ID, Receipt, STATE, load, vr_log};
use crate::vr::{XrQuaternionf, elapsed_ms, q_nlerp};
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12GraphicsCommandList, ID3D12Device, ID3D12Resource};
use windows::core::Interface;

#[derive(Clone, Copy)]
pub(in crate::vr) struct Input {
    pub serial: u64,
    pub fresh: usize,
    pub fov: f32,
    pub baseline: f32,
    pub space: u32,
    pub poses: [XrQuaternionf; 2],
    pub reset: bool,
    pub catch_up: bool,
}

impl Input {
    fn follows(self, old: Self) -> bool {
        !self.reset
            && self.fresh != old.fresh
            && self.space == old.space
            && old.serial.checked_add(1) == Some(self.serial)
            && (self.baseline - old.baseline).abs() < 0.0005
            && (self.fov - old.fov).abs() < 0.01
    }
}

#[derive(Clone)]
pub(in crate::vr) struct Output {
    pub images: [ID3D12Resource; 2],
    pub poses: [XrQuaternionf; 2],
    pub extra: bool,
}

// Route the time samples and their poses together, never by eye parity alone.
fn ordered<T>(fresh: usize, new: T, held: T) -> [T; 2] {
    if fresh == 0 { [new, held] } else { [held, new] }
}

type Sample = (ID3D12Resource, XrQuaternionf);
fn output(fresh: usize, a: Sample, b: Sample, extra: bool) -> Output {
    Output {
        images: ordered(fresh, a.0, b.0),
        poses: ordered(fresh, a.1, b.1),
        extra,
    }
}

// A pose tag alone can wrap or repeat. Check the actual producer and
// submission order, even when both eyes use the same projection.
#[derive(Clone, Copy)]
struct Endpoint {
    submitted: u64,
    recorded: u64,
    eye: u32,
}

impl Endpoint {
    fn of(d: &DepthSnapshot) -> Option<Self> {
        Some(Self { submitted: d.seq, recorded: d.motion_stamp?.recording, eye: d.near.to_bits() & 1 })
    }

    fn precedes(self, d: &DepthSnapshot, distance: u64) -> bool {
        self.submitted.checked_add(distance) == Some(d.seq)
            && d.motion_stamp.is_some_and(|s| self.recorded.checked_add(distance) == Some(s.recording))
            && (self.eye ^ (d.near.to_bits() & 1)) == (distance & 1) as u32
    }
}

pub(in crate::vr) fn matches_middle(fresh: &DepthSnapshot, held: Option<&DepthSnapshot>) -> bool {
    held.is_some_and(|d| {
        Endpoint::of(d).is_some_and(|p| p.precedes(fresh, 1))
            && d.render == fresh.render
            && fresh.motion_stamp.and_then(|s| s.middle) == Some((d.near.to_bits() & 0x7f) as u8)
    })
}

fn accepts_guide(d: &DepthSnapshot, previous: Option<Endpoint>) -> bool {
    !d.reset && !d.vectors_jittered && d.render.iter().all(|v| (1..=16384).contains(v))
        && previous.is_some_and(|p| p.precedes(d, 2))
        && d.motion_stamp.and_then(|s| s.middle).is_some()
        && d.motion_scale.iter().all(|s| s.is_finite() && *s != 0.0)
        && d.jitter.iter().all(|j| j.is_finite() && j.abs() <= 1.0)
}

fn guide_for(d: &DepthSnapshot, previous: Option<Endpoint>) -> Option<Guide> {
    if !accepts_guide(d, previous) {
        return None;
    }
    Some(Guide {
        size: size_of::<Guide>() as u32, width: d.render[0], height: d.render[1], reserved: 0,
        motion: d.motion.as_deref()?.as_raw(), scale: d.motion_scale, jitter: d.jitter,
    })
}

#[derive(Default)]
struct Eye {
    handle: *mut c_void,
    seq: u64,
    pose: Option<XrQuaternionf>,
    endpoint: Option<Endpoint>,
    depth_reported: bool,
    dlss: crate::dlssfg::native::AlternateEye,
}

impl Drop for Eye {
    fn drop(&mut self) {
        if !self.handle.is_null()
            && let Some(Ok(api)) = API.get()
        {
            // SAFETY: the display worker retires the last queue fence before dropping us.
            unsafe { (api.destroy)(self.handle) };
        }
    }
}

impl Eye {
    fn advance_dlss(
        &mut self,
        list: Option<&ID3D12GraphicsCommandList>,
        src: &ID3D12Resource,
        pose: XrQuaternionf,
        multiplier: u32,
        motion: Option<&DepthSnapshot>,
        eye: usize,
    ) -> Result<Option<(Vec<Sample>, bool)>, String> {
        let previous = self.pose.replace(pose);
        let endpoint = self.endpoint;
        self.endpoint = motion.and_then(Endpoint::of);
        let Some(d) = motion.filter(|d| !d.vectors_jittered && !d.reset
            && d.motion_stamp.and_then(|s| s.middle).is_some()
            && d.jitter.iter().all(|j| j.is_finite() && j.abs() <= 1.0)) else {
            self.dlss.interrupt();
            return Ok(None);
        };
        if previous.is_none() || !accepts_guide(d, endpoint) {
            self.dlss.interrupt();
        }
        let images = self.dlss.record(list.ok_or("missing NGX command list")?,
            src, d, multiplier - 1, eye)?;
        if images.is_empty() {
            return Ok(None);
        }
        let prev = previous.ok_or("NGX generated during reset")?;
        Ok(Some((images.into_iter().enumerate().map(|(k, image)|
            (image, q_nlerp(prev, pose, (k + 1) as f32 / multiplier as f32))
        ).collect(), true)))
    }

    fn draw_phase(&self, phase: usize, snapshot: Option<&DepthSnapshot>) -> Result<(), String> {
        let api = API.get_or_init(load).as_ref().map_err(Clone::clone)?;
        let draw = api.phased.ok_or("missing phased Hybrid ABI")?.1;
        let motion = snapshot.and_then(|s| s.motion.as_deref())
            .map_or(std::ptr::null_mut(), |m| m.as_raw());
        // SAFETY: same display thread, handle and serial as advance(). The
        // selected pair retains its motion Arc through the display fence.
        let hr = unsafe {
            if let Some((_, draw2)) = api.depth_phased {
                let depth = snapshot.and_then(|s| s.depth.as_deref())
                    .map_or(std::ptr::null_mut(), |d| d.as_raw());
                draw2(self.handle, self.seq, phase as u32, motion, depth)
            } else {
                draw(self.handle, self.seq, phase as u32, motion)
            }
        };
        if hr != 0 {
            return Err(format!("Hybrid phase {} hr={hr:#x}", phase + 1));
        }
        Ok(())
    }

    fn advance(
        &mut self,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        src: &ID3D12Resource,
        pose: XrQuaternionf,
        settings: (u32, u32, bool),
        motion: Option<&DepthSnapshot>,
        phased: bool,
    ) -> Result<Option<(Vec<Sample>, bool)>, String> {
        let api = API.get_or_init(load).as_ref().map_err(Clone::clone)?;
        let submit = api.eye.ok_or("missing ofxr_ofa_submit_eye_v1")?;
        let (multiplier, quality, hybrid) = settings;
        let guide = motion.and_then(|d| guide_for(d, self.endpoint));
        self.endpoint = motion.and_then(Endpoint::of);
        self.seq = self.seq.wrapping_add(1);
        let previous = self.pose.replace(pose);
        let frame = Frame {
            size: size_of::<Frame>() as u32,
            backend: OFA_ID,
            multiplier,
            quality,
            reset: u32::from(previous.is_none()),
            reserved: 0,
            seq: self.seq,
            device: device.as_raw(),
            queue: queue.as_raw(),
            color: [src.as_raw(), std::ptr::null_mut()],
        };
        let mut result = Receipt {
            size: size_of::<Receipt>() as u32,
            count: 0,
            hr: 0,
            stage: 0,
            pairs: [[std::ptr::null_mut(); 2]; 3],
        };
        // SAFETY: mono handle belongs to this display thread. The source slot
        // is protected until this queue's subsequent display fence retires.
        // The optional entry also accepts null guidance. This preserves the
        // OFA handle and its real endpoints during temporary guide loss.
        // Native may borrow the later output slots here, but must request
        // their synthesis before using them. Alternate always needs the batch.
        let guided_submit = if phased {
            Some(api.phased.ok_or("missing phased Hybrid ABI")?.0)
        } else {
            api.hybrid.filter(|_| hybrid)
        };
        // The depth and vector leases must come from the same validated eye.
        // On a missing guide keep advancing the existing optical history.
        let depth_submit = if phased {
            api.depth_phased.map(|p| p.0)
        } else {
            api.depth_batch.filter(|_| hybrid)
        };
        let rc = unsafe {
            if let Some(submit2) = depth_submit {
                let snapshot = motion.filter(|_| guide.is_some());
                let depth = snapshot.and_then(|s| s.depth.as_deref())
                    .map_or(std::ptr::null_mut(), |d| d.as_raw());
                let inverted = u32::from(snapshot.is_some_and(|s| s.depth_inverted));
                let ptr = guide.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
                submit2(&mut self.handle, &frame, ptr, depth, inverted, &mut result)
            } else if let Some(submit_hybrid) = guided_submit {
                let ptr = guide.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
                submit_hybrid(&mut self.handle, &frame, ptr, &mut result)
            } else {
                submit(&mut self.handle, &frame, &mut result)
            }
        };
        if rc == 0 {
            return Ok(None);
        }
        if rc != 1 || result.count != multiplier - 1 || result.size != size_of::<Receipt>() as u32 {
            return Err(format!(
                "rc={rc} stage={} hr={:#x} count={}",
                result.stage, result.hr, result.count
            ));
        }
        let prev = previous.ok_or("unexpected generation on reset")?;
        let mut samples = Vec::with_capacity(result.count as usize);
        for k in 0..result.count as usize {
            let [image, second] = result.pairs[k];
            if image.is_null() || !second.is_null() {
                return Err("invalid mono result".into());
            }
            // SAFETY: the provider owns each resource until this eye advances.
            let tex = unsafe { ID3D12Resource::from_raw_borrowed(&image).cloned() }
                .ok_or("missing eye texture")?;
            samples.push((tex, q_nlerp(prev, pose, (k + 1) as f32 / multiplier as f32)));
        }
        let depth_used = result.stage == 7 && depth_submit.is_some();
        if depth_used && !self.depth_reported {
            self.depth_reported = true;
            vr_log(if phased { "vr: Hybrid depth active (phased)" }
                   else { "vr: Hybrid depth active (batch)" });
        }
        let guided = guide.is_some() && (depth_used || (guided_submit.is_some() && result.stage == 1));
        Ok(Some((samples, guided)))
    }
}

pub(in crate::vr) struct Pipeline {
    settings: (u32, u32, bool),
    last: Option<(Input, u64, (u64, u32, i32))>,
    retained: Option<Sample>,
    mixed: Option<Output>,
    eyes: [Eye; 2],
    broken: bool,
    counts: [u64; 5],
    guided: u64,
    caught_up: u64,
    missing: u32,
}

impl Pipeline {
    pub(in crate::vr) fn new(output: u32, quality: u32, hybrid: bool) -> Self {
        STATE.store(0, Relaxed);
        vr_log(&format!(
            "vr: Alternate AER / {} {}x per eye",
            if hybrid { format!("Hybrid {quality}%") } else { "DLSS FG".to_owned() },
            output * 2
        ));
        Self {
            settings: (output, quality, hybrid),
            guided: 0,
            caught_up: 0,
            missing: 0,
            last: None,
            retained: None,
            mixed: None,
            eyes: Default::default(),
            broken: false,
            counts: [0; 5],
        }
    }

    pub(in crate::vr) fn settings(&self) -> (u32, u32, bool) {
        self.settings
    }

    pub(in crate::vr) fn running_2x_serial(&self) -> Option<u64> {
        if self.settings.0 != 2 || self.mixed.is_none() || self.retained.is_none() {
            return None;
        }
        Some(self.last?.0.serial)
    }

    pub(in crate::vr) fn interrupt(&mut self) {
        if self.last.take().is_some() {
            self.counts[4] += 1;
        }
        self.mixed = None;
        self.retained = None;
        for eye in &mut self.eyes {
            eye.pose = None;
            eye.endpoint = None;
            eye.dlss.interrupt();
        }
        if !self.broken {
            STATE.store(0, Relaxed);
        }
    }

    #[cfg(test)]
    pub(in crate::vr) fn guided_frames(&self) -> u64 { self.guided }

    pub(in crate::vr) fn report(&self) {
        vr_log(&format!(
            "vr: Alternate AER {}x [fresh,mixed,extra,warmup,resets]={:?}",
            self.settings.0 * 2, self.counts
        ));
        if self.settings.0 == 2 {
            vr_log(&format!("vr: Alternate AER 4x catch-ups={}", self.caught_up));
        }
        if self.settings.2 {
            vr_log(&format!("vr: Alternate Hybrid same-eye={} OFA fallback={}",
                self.guided, self.counts[1] - self.guided));
        }
    }

    pub(in crate::vr) fn display(
        &mut self,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        list: Option<&ID3D12GraphicsCommandList>,
        input: Input,
        colors: [&ID3D12Resource; 2],
        motion: Option<&DepthSnapshot>,
    ) -> Option<Output> {
        if self.broken {
            return None;
        }
        let f = input.fresh;
        let h = 1 - f;
        // SAFETY: colors are borrowed from the pinned mailbox pair.
        let desc = unsafe { colors[f].GetDesc() };
        let shape = (desc.Width, desc.Height, desc.Format.0);
        let now = elapsed_ms();
        if let Some((last, ms, prev_shape)) = self.last {
            if last.serial == input.serial {
                if last.space != input.space || f != last.fresh || shape != prev_shape {
                    self.interrupt();
                    return None;
                }
                // A repeat drains the extra phase to the coherent mixed pair.
                // Never revert to the uncorrected real pair on later ticks.
                return self.mixed.clone();
            }
            if !input.follows(last) || now.saturating_sub(ms) >= 250 || shape != prev_shape {
                self.interrupt();
            }
        }
        self.last = Some((input, now, shape));
        self.mixed = None;
        let held_q3 = self.retained.take();
        self.counts[0] += 1;
        let result = if self.settings.2 {
            self.eyes[f].advance(device, queue, colors[f], input.poses[f],
                (self.settings.0 * 2, self.settings.1, true), motion, false)
        } else {
            self.eyes[f].advance_dlss(list, colors[f], input.poses[f], self.settings.0 * 2, motion, f)
        };
        let (mut samples, guided) = match result {
                Ok(Some(s)) => s,
                Ok(None) => {
                    self.counts[3] += 1;
                    self.missing = self.missing.saturating_add(1);
                    if !self.settings.2 && self.missing >= 8 {
                        if self.missing == 8 {
                            vr_log("vr: Alternate DLSS FG waiting for consecutive camera, depth and motion, releasing cap");
                        }
                        STATE.store(4, Relaxed);
                    } else {
                        STATE.store(0, Relaxed);
                    }
                    return None;
                }
                Err(reason) => {
                    self.interrupt();
                    self.broken = true;
                    STATE.store(2, Relaxed);
                    vr_log(&format!(
                        "vr: Alternate AER unavailable ({reason}), falling back to real eyes"
                    ));
                    return None;
                }
            };
        self.missing = 0;
        // For L0,R1,L2: L(0.5) + retained R(0.5), then L(1) + real R1.
        // L(1.5) is held for R3. Reverse logical roles on the next present.
        let double = self.settings.0 == 2;
        if double {
            self.retained = samples.pop();
        }
        let middle = samples.pop()?;
        self.mixed = Some(output(
            f,
            middle,
            (colors[h].clone(), input.poses[h]),
            false,
        ));
        self.counts[1] += 1;
        if guided {
            self.guided += 1;
            if self.settings.2 && self.guided == 1 {
                vr_log("vr: Alternate Hybrid active with corrected same-eye SR motion");
            }
        }
        if self.settings.2 && !guided && matches!(self.counts[1] - self.guided, 1 | 120) {
            let reason = match motion {
                _ if API.get().is_some_and(|x| x.as_ref().is_ok_and(|api| api.hybrid.is_none())) => "old OFA library",
                None => "no stamped motion snapshot",
                Some(d) if d.vectors_jittered => "jittered vectors",
                Some(d) if d.motion_stamp.and_then(|s| s.middle).is_none() => "missing or unverified two-step SR history",
                Some(d) if d.motion.is_none() => "unavailable motion copy or out-of-order eye",
                _ => "guide discontinuity or unsupported provider input",
            };
            vr_log(&format!("vr: Alternate Hybrid OFA fallback ({reason}) at render {}", input.serial));
        }
        STATE.store(if self.settings.2 && !guided { 3 } else { 1 }, Relaxed);
        if double && let (Some(q1), Some(q3)) = (samples.pop(), held_q3) {
            // Advance both the flow history and retained 3/4 sample normally.
            // Showing the mixed endpoint now frees the very next display tick.
            if input.catch_up {
                self.caught_up += 1;
                return self.mixed.clone();
            }
            self.counts[2] += 1;
            if self.counts[2] == 1 {
                self.report();
            }
            return Some(output(f, q1, q3, true));
        }
        if self.counts[1] == 1 {
            self.report();
        }
        self.mixed.clone()
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        STATE.store(0, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_requires_consecutive_same_eye_guidance() {
        let mut d = DepthSnapshot {
            motion_stamp: None,
            reset: false, motion: None, depth: None, motion_scale: [960., -540.],
            jitter: [0.25, -0.5], vectors_jittered: false, render: [960, 540],
            near: 0.01, far: 1000., fov_rad: 1.3, depth_inverted: true, game_pitch_rad: None, cam_mtx: None, seq: 44,
        };
        use crate::vr::MotionStamp;
        let mut held = d.clone();
        held.seq = 43;
        held.near = f32::from_bits(d.near.to_bits() ^ 1);
        held.motion_stamp = Some(MotionStamp { recording: 142, middle: None });
        let tag = (held.near.to_bits() & 0x7f) as u8;
        d.motion_stamp = Some(MotionStamp { recording: 143, middle: Some(tag) });
        let old = Endpoint { submitted: 42, recorded: 141, eye: d.near.to_bits() & 1 };
        assert!(matches_middle(&d, Some(&held)));
        assert!(accepts_guide(&d, Some(old)));
        assert!(guide_for(&d, Some(old)).is_none(), "missing resource forces OFA");
        held.motion_stamp.as_mut().unwrap().recording = 78;
        assert!(!matches_middle(&d, Some(&held)), "reused pose tag on a stale recording");
        held.motion_stamp.as_mut().unwrap().recording = 142;
        held.near = f32::from_bits(held.near.to_bits() ^ 2);
        assert!(!matches_middle(&d, Some(&held)), "wrong pose");
        assert!(!matches_middle(&d, None));
        assert!(!accepts_guide(&d, None));
        assert!(!accepts_guide(&d, Some(Endpoint { recorded: 77, ..old })), "stale N-2");
        assert!(!accepts_guide(&d, Some(Endpoint { eye: old.eye ^ 1, ..old })), "opposite eye");
        for submitted in [40, 43, 44, u64::MAX] {
            assert!(!accepts_guide(&d, Some(Endpoint { submitted, ..old })));
        }
        d.reset = true;
        assert!(!accepts_guide(&d, Some(old)));
        d.reset = false;
        d.vectors_jittered = true;
        assert!(!accepts_guide(&d, Some(old)));
        d.vectors_jittered = false;
        d.motion_scale[0] = f32::NAN;
        assert!(!accepts_guide(&d, Some(old)));
    }

    #[test]
    fn alternate_eyes_and_quarter_phases_share_one_time() {
        for f in [0, 1] {
            let mut retained = None;
            for n in 2..12 {
                let fresh = (n % 2) ^ f;
                let sample = |end: usize, k| 2 * (end - 2) + k;
                let middle = sample(n, 2);
                assert_eq!(ordered(fresh, middle, 2 * (n - 1)), [2 * n - 2; 2]);
                if let Some(prev) = retained {
                    assert_eq!(ordered(fresh, sample(n, 1), prev), [2 * n - 3; 2]);
                }
                retained = Some(sample(n, 3));
            }
        }
    }

    #[test]
    fn drops_swaps_and_camera_cuts_invalidate_both_histories() {
        let a = Input {
            serial: 10,
            fresh: 1,
            baseline: 0.068,
            fov: 1.4,
            space: 2,
            poses: [XrQuaternionf::IDENTITY; 2],
            reset: false,
            catch_up: false,
        };
        let b = Input {
            serial: 11,
            fresh: 0,
            ..a
        };
        assert!(b.follows(a));
        for change in [
            Input { serial: 13, ..b },
            Input { fresh: 1, ..b },
            Input { reset: true, ..b },
            Input {
                baseline: -0.068,
                ..b
            },
            Input { space: 3, ..b },
            Input { fov: 1.6, ..b },
        ] {
            assert!(!change.follows(a));
        }
    }
}
