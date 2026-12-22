//! Synchronous handoff of the latest *real* AER endpoint to the OFXR worker.
//! The worker enqueues its own commands on the display queue and restores
//! color, depth, motion and the borrowed output to NON_PIXEL_SHADER_RESOURCE.
use super::{DepthSnapshot, stereo::StereoConstants, vr_log};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::{
    ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12Resource,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

// Both exports share these layouts. Resource pointers are borrowed in
// both directions. The original matrix rows are right, up, back, position.
#[repr(C)]
struct Frame {
    size: u32,
    eye: u32,
    seq: u64,
    device: *mut c_void,
    queue: *mut c_void,
    color: *mut c_void,
    depth: *mut c_void,
    motion: *mut c_void,
    render: [u32; 2],
    scale: [f32; 2],
    jitter: [f32; 2],
    near_z: f32,
    far_z: f32,
    fov_rad: f32,
    baseline: f32,
    frame_ms: f32,
    ipd_metres: f32,
    inverted: u32,
    jittered: u32,
    reset: u32,
    camera: [[f32; 4]; 4],
}

#[repr(C)]
struct Receipt {
    size: u32,
    status: u32,
    hr: i32,
    history: u32,
    output: *mut c_void,
}

const _: () = assert!(size_of::<Frame>() == 184 && size_of::<Receipt>() == 24);
type EntryV1 = unsafe extern "C" fn(*const Frame, *mut Receipt) -> i32;
type EntryV2 = unsafe extern "C" fn(*const Frame, *mut Receipt, u32) -> i32;

#[derive(Clone, Copy)]
enum Entry {
    V1(EntryV1),
    V2(EntryV2),
}

fn cabin_flags(v2: bool, in_vehicle: bool, third_person: bool) -> u32 {
    u32::from(v2 && in_vehicle && !third_person)
}

fn load() -> Result<Entry, String> {
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("ofxr_osr.dll");
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Only the adjacent DLL and its local/system dependencies are eligible.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!(
            "{}: {}",
            path.display(),
            std::io::Error::last_os_error()
        ));
    }
    // Keep the module loaded for the entire process, including any queued GPU work.
    if let Some(symbol) = unsafe { GetProcAddress(module, c"ofxr_osr_v2".as_ptr().cast()) } {
        vr_log(&format!("vr: OSR loaded {} (ofxr_osr_v2)", path.display()));
        return Ok(Entry::V2(unsafe { std::mem::transmute::<_, EntryV2>(symbol) }));
    }
    let Some(symbol) = (unsafe { GetProcAddress(module, c"ofxr_osr_v1".as_ptr().cast()) }) else {
        unsafe { FreeLibrary(module) };
        return Err(format!("{}: missing ofxr_osr_v2 and ofxr_osr_v1", path.display()));
    };
    vr_log(&format!("vr: OSR loaded {} (ofxr_osr_v1)", path.display()));
    Ok(Entry::V1(unsafe { std::mem::transmute::<_, EntryV1>(symbol) }))
}

fn physical_eye(stale: u32, baseline: f32) -> u32 {
    // The mailbox swapped display indices if swap_aer_eyes was enabled.
    (1 - stale) ^ u32::from(baseline < 0.)
}

/// vrcam embeds the pose tag and eye in the low seven bits. The mailbox
/// needs both, but the OFXR depth-history gate compares projections exactly.
pub(super) fn projection_near(stamped: f32) -> f32 {
    f32::from_bits(stamped.to_bits() & !0x7f)
}

#[derive(Default)]
pub(super) struct Controller {
    entry: Option<Entry>,
    guides: [Option<DepthSnapshot>; 2],
    detached_seq: Option<u64>,
    last_flags: Option<u32>,
    pending_reset: bool,
    state: Option<(u32, i32)>,
    // Distinct guides, repeated calls, skipped sequences, produced, warming, errors.
    counts: [u64; 6],
}

impl Controller {
    pub(super) fn initialize(&mut self) {
        static MODULE: OnceLock<Option<Entry>> = OnceLock::new();
        self.entry = *MODULE.get_or_init(|| match load() {
            Ok(f) => Some(f),
            Err(e) => {
                vr_log(&format!(
                    "vr: OSR unavailable ({e}), displaying real eyes without AFW"
                ));
                tracing::warn!(error = %e, "vr: OSR unavailable");
                None
            }
        });
    }

    pub(super) fn has_inputs(&self) -> bool {
        self.guides[0].is_some()
    }

    pub(super) fn invalidate(&mut self) {
        self.pending_reset = true;
    }

    fn cabin_reset(&self, seq: u64, flags: u32) -> Option<bool> {
        let changed = self.last_flags.is_some_and(|last| last != flags);
        // The camera hook can switch seats while the display worker still
        // sees a repeat. Never reinterpret that old image in the new mode.
        let last = self.guides[0].as_ref().map(|g| g.seq).or(self.detached_seq);
        if changed && last == Some(seq) {
            return None;
        }
        Some(changed)
    }

    /// Once the display fence retires, release the guide leases while AFW
    /// is active. Remember the DLL's last sequence across rapid toggles.
    pub(super) fn detach(&mut self) {
        if let Some(last) = self.guides[0].take() {
            self.detached_seq = Some(last.seq);
        }
        self.guides[1] = None;
        self.counts = [0; 6];
        self.state = None;
    }

    fn reset_for(&self, fresh: &DepthSnapshot) -> bool {
        // A replay or a consecutive frame must not reuse a pre-switch
        // result. A larger gap already restarts the DLL's history.
        if let Some(seq) = self.detached_seq {
            return fresh.reset || fresh.seq == seq || seq.checked_add(1) == Some(fresh.seq);
        }
        let last = self.guides[0].as_ref().map(|g| g.seq);
        // The DLL starts a new epoch on any sequence gap. An additional
        // reset there would unnecessarily exclude the first valid guide.
        // Replays must be eligible for the DLL's cached result.
        last != Some(fresh.seq)
            && (fresh.reset
                || (self.pending_reset && last.and_then(|s| s.checked_add(1)) == Some(fresh.seq)))
    }

    fn retain_guide(&mut self, fresh: &DepthSnapshot, in_flight: &mut Vec<DepthSnapshot>) {
        if let Some(last) = &self.guides[0] {
            if fresh.seq == last.seq {
                self.counts[1] += 1;
                return;
            }
            self.counts[2] += fresh.seq.saturating_sub(last.seq).saturating_sub(1);
        }
        // AddRef alone does not protect the producer's Arc-based copy rings.
        // Keep N-1 and N-2 throughout the call, then retire N-2 only after
        // this display submission's fence. Replays never rotate history.
        if let Some(retired) = self.guides[1].take() {
            in_flight.push(retired);
        }
        self.guides[1] = self.guides[0].take();
        self.guides[0] = Some(fresh.clone());
        self.detached_seq = None;
        self.pending_reset = false;
        self.counts[0] += 1;
    }

    pub(super) fn report(&mut self) {
        vr_log(&format!(
            "vr: OSR loaded={} last seq={:?} [distinct, repeats, skipped seq, produced, warming, errors]={:?}",
            self.entry.is_some(),
            self.guides[0].as_ref().map(|d| d.seq),
            self.counts,
        ));
        self.counts = [0; 6];
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render(
        &mut self,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        copy_fence: &ID3D12Fence,
        copy_val: u64,
        color: &ID3D12Resource,
        fresh: &DepthSnapshot,
        c: &StereoConstants,
        frame_ms: f32,
        in_flight: &mut Vec<DepthSnapshot>,
    ) -> Option<ID3D12Resource> {
        let entry = self.entry?;
        static CABIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let flags = cabin_flags(
            matches!(entry, Entry::V2(_)),
            super::in_vehicle() && *CABIN.get_or_init(|| std::env::var("LARP_OSR_CABIN").map_or(true, |v| v == "1")),
            super::third_person_active(),
        );
        let cabin_reset = self.cabin_reset(fresh.seq, flags)?;
        let (Some(depth), Some(motion), Some(camera)) = (
            fresh.depth.as_deref(),
            fresh.motion.as_deref(),
            fresh.cam_mtx,
        ) else {
            if self.state != Some((u32::MAX, 0)) {
                vr_log(&format!(
                    "vr: OSR skipped seq={} depth={} motion={} camera={}",
                    fresh.seq,
                    fresh.depth.is_some(),
                    fresh.motion.is_some(),
                    fresh.cam_mtx.is_some()
                ));
                self.state = Some((u32::MAX, 0));
            }
            self.pending_reset = true;
            self.counts[5] += 1;
            return None;
        };
        // The usual copy wait at display submission is too late here. The
        // DLL executes its list before the display list is even closed.
        if let Err(e) = unsafe { queue.Wait(copy_fence, copy_val) } {
            if self.state != Some((u32::MAX, e.code().0)) {
                vr_log(&format!(
                    "vr: OSR copy fence wait failed at {copy_val}: {e}"
                ));
                self.state = Some((u32::MAX, e.code().0));
            }
            self.pending_reset = true;
            self.counts[5] += 1;
            return None;
        }

        let input = Frame {
            size: size_of::<Frame>() as u32,
            eye: physical_eye(c.asw_stale_eye, c.afw_baseline),
            seq: fresh.seq,
            device: device.as_raw(),
            queue: queue.as_raw(),
            color: color.as_raw(),
            depth: depth.as_raw(),
            motion: motion.as_raw(),
            render: fresh.render,
            scale: fresh.motion_scale,
            jitter: fresh.jitter,
            near_z: projection_near(fresh.near),
            far_z: fresh.far,
            fov_rad: fresh.fov_rad,
            baseline: c.afw_baseline.abs(),
            frame_ms,
            ipd_metres: super::ipd_mm() * 0.001,
            inverted: fresh.depth_inverted.into(),
            jittered: fresh.vectors_jittered.into(),
            reset: u32::from(cabin_reset || self.reset_for(fresh)),
            camera,
        };
        let mut receipt = Receipt {
            size: size_of::<Receipt>() as u32,
            status: u32::MAX,
            hr: 0,
            history: 0,
            output: std::ptr::null_mut(),
        };
        let rc = unsafe {
            match entry {
                Entry::V1(call) => call(&input, &mut receipt),
                Entry::V2(call) => call(&input, &mut receipt, flags),
            }
        };
        if cabin_reset {
            // Retire both old guides with this submission's fence.
            in_flight.extend(self.guides.iter_mut().filter_map(Option::take));
        }
        if rc >= 0 {
            if self.last_flags.unwrap_or_default() != flags {
                vr_log(&format!("vr: OSR first-person cabin={} seq={}", flags != 0, fresh.seq));
            }
            self.last_flags = Some(flags);
        }
        self.retain_guide(fresh, in_flight);

        let output = if rc == 1 && receipt.status <= 1 {
            unsafe { ID3D12Resource::from_raw_borrowed(&receipt.output).cloned() }
        } else {
            None
        };
        let state = if output.is_some() {
            self.counts[3] += u64::from(receipt.status == 0);
            (0, 0)
        } else if rc == 0 && receipt.status == 2 {
            self.counts[4] += 1;
            (2, 0)
        } else {
            self.pending_reset = true;
            self.counts[5] += 1;
            (receipt.status.max(3), receipt.hr)
        };
        if self.state != Some(state) {
            self.state = Some(state);
            let describe = |r: &ID3D12Resource| {
                let d = unsafe { r.GetDesc() };
                format!("{}x{}/{}", d.Width, d.Height, d.Format.0)
            };
            vr_log(&format!(
                "vr: OSR seq={} eye={} rc={rc} status={} hr=0x{:08x} history=0x{:x} reset={} baseline={:.4} frame_ms={} render={:?} scale={:?} jittered={} NON_PIXEL_SHADER_RESOURCE color={} depth={} motion={} output={:?}",
                input.seq,
                input.eye,
                receipt.status,
                receipt.hr,
                receipt.history,
                input.reset,
                input.baseline,
                input.frame_ms,
                input.render,
                input.scale,
                input.jittered,
                describe(color),
                describe(depth),
                describe(motion),
                output.as_ref().map(describe),
            ));
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pose_stamps_do_not_change_projection() {
        let base = 0.05_f32.to_bits() & !0x7f;
        for stamp in 0..128 {
            assert_eq!(
                projection_near(f32::from_bits(base | stamp)).to_bits(),
                base
            );
        }
        assert_ne!(projection_near(0.1), projection_near(0.05));
    }

    #[test]
    fn current_eye_is_physical_even_with_swapped_mailbox() {
        assert_eq!(physical_eye(0, 0.064), 1);
        assert_eq!(physical_eye(1, 0.064), 0);
        assert_eq!(physical_eye(0, -0.064), 0);
        assert_eq!(physical_eye(1, -0.064), 1);
    }

    #[test]
    fn only_v2_first_person_vehicles_select_cabin() {
        assert_eq!(cabin_flags(true, true, false), 1);
        assert_eq!(cabin_flags(true, true, true), 0);
        assert_eq!(cabin_flags(true, false, false), 0);
        assert_eq!(cabin_flags(true, false, true), 0);
        assert_eq!(cabin_flags(false, true, false), 0);
    }

    #[test]
    fn cabin_changes_skip_replays_then_reset_once_in_both_directions() {
        let mut controller = Controller::default();
        assert_eq!(controller.cabin_reset(1, 1), Some(false));
        for (old, new) in [(0, 1), (1, 0)] {
            controller.last_flags = Some(old);
            controller.detached_seq = Some(42);
            assert_eq!(controller.cabin_reset(42, old), Some(false));
            assert_eq!(controller.cabin_reset(42, new), None);
            assert_eq!(controller.cabin_reset(43, new), Some(true));
            controller.last_flags = Some(new);
            assert_eq!(controller.cabin_reset(44, new), Some(false));
        }
    }

    #[test]
    fn replays_keep_previous_guide_and_do_not_consume_resets() {
        let guide = |seq| DepthSnapshot {
            seq,
            reset: false,
            depth: None,
            motion: None,
            motion_stamp: None,
            motion_scale: [1.; 2],
            jitter: [0.; 2],
            vectors_jittered: false,
            render: [960, 540],
            near: 0.1,
            far: 100.,
            fov_rad: 1.,
            depth_inverted: true,
            game_pitch_rad: None,
            cam_mtx: None,
        };
        let mut controller = Controller::default();
        let mut retired = Vec::new();
        for seq in [1, 2, 2] {
            controller.retain_guide(&guide(seq), &mut retired);
        }
        assert!(retired.is_empty());
        controller.invalidate();
        assert!(!controller.reset_for(&guide(2)));
        controller.retain_guide(&guide(2), &mut retired);
        assert!(controller.reset_for(&guide(3)));
        assert!(!controller.reset_for(&guide(5)));
        controller.retain_guide(&guide(5), &mut retired);
        assert_eq!(retired[0].seq, 1);
        assert_eq!(controller.guides[1].as_ref().unwrap().seq, 2);
        assert_eq!(controller.guides[0].as_ref().unwrap().seq, 5);
        assert_eq!(controller.counts[..3], [3, 2, 2]);
        assert!(!controller.reset_for(&guide(6)));
        controller.last_flags = Some(0);
        assert_eq!(controller.cabin_reset(5, 1), None);
        assert_eq!(controller.cabin_reset(6, 1), Some(true));

        controller.detach();
        controller.detach();
        assert!(controller.guides.iter().all(Option::is_none));
        assert!(controller.reset_for(&guide(5)));
        assert!(controller.reset_for(&guide(6)));
        assert!(!controller.reset_for(&guide(9)));
        controller.retain_guide(&guide(5), &mut retired);
        assert!(!controller.reset_for(&guide(5)));
        assert!(!controller.reset_for(&guide(6)));
        assert_eq!(controller.counts[..3], [1, 0, 0]);
    }
}
