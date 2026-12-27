//! Alternate AER and post-AFW/OSR interpolation before the independent HUD.
//! The D3D12 backend owns its two endpoint copies. The OpenXR thread owns the
//! handle, and retires its last display fence before replacing any outputs.
use super::{DepthSnapshot, vr_log};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering::Relaxed},
};
use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device, ID3D12Resource};
use windows::core::Interface;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

pub(super) mod alternate;

// Output cadence and motion source form one selection in the launcher and F10.
// Publish both together so the display worker sees one transition per click.
static ALTERNATE_MODE: AtomicU32 = AtomicU32::new(1 | HYBRID_BIT);
const HYBRID_BIT: u32 = 4;
static ALTERNATE_RESOLUTION: AtomicU32 = AtomicU32::new(50);
pub fn alternate_mode() -> (u32, bool) {
    let n = ALTERNATE_MODE.load(Relaxed);
    (n & 3, n & HYBRID_BIT != 0)
}
pub fn alternate_output() -> u32 {
    if super::native_stereo() {super::native_rate()} else {alternate_mode().0}
}
pub fn alternate_hybrid() -> bool {
    if super::native_stereo() {super::native_rate()>1} else {alternate_mode().1}
}
pub(crate) fn alternate_fallback() -> bool { STATE.load(Relaxed) == 3 }
pub fn set_alternate_mode(output: u32, hybrid: bool) {
    let fps = if output == 2 { 2 } else { 1 };
    ALTERNATE_MODE.store(fps | if hybrid { HYBRID_BIT } else { 0 }, Relaxed);
}
pub fn alternate_resolution() -> u32 { ALTERNATE_RESOLUTION.load(Relaxed) }
pub fn set_alternate_resolution(n: u32) {
    ALTERNATE_RESOLUTION.store(if n == 25 { 25 } else { 50 }, Relaxed);
}

static BACKEND: AtomicU32 = AtomicU32::new(0);
static MULTIPLIER: AtomicU32 = AtomicU32::new(0); // unset in legacy profiles
static OFA: AtomicU32 = AtomicU32::new(50);
const OFA_ID: u32 = 1;
const OFA_NAME: &str = "OFA Medium";
static STATE: AtomicU32 = AtomicU32::new(0);

pub(super) fn unavailable() -> bool {
    (super::alternate_selected() || super::pd_fg_selected() && backend() != 0)
        && matches!(STATE.load(Relaxed), 2 | 4)
}

pub fn backend() -> u32 {
    BACKEND.load(Relaxed)
}
pub fn set_backend(n: u32) {
    BACKEND.store(if n == OFA_ID { OFA_ID } else { 0 }, Relaxed);
    if backend() == 0 && MULTIPLIER.load(Relaxed) > 3 {
        MULTIPLIER.store(3, Relaxed);
    }
}
pub fn multiplier() -> u32 {
    bounded_multiplier(
        backend(),
        MULTIPLIER.load(Relaxed),
        super::VR_FPS_LOCK.load(Relaxed),
    )
}
pub fn set_multiplier(n: u32) {
    MULTIPLIER.store(bounded_multiplier(backend(), n, 1), Relaxed);
}
fn bounded_multiplier(backend: u32, n: u32, legacy: u32) -> u32 {
    let v = if (2..=4).contains(&n) {
        n
    } else if legacy == 2 {
        3
    } else {
        2
    };
    v.min(if backend == 0 { 3 } else { 4 })
}
pub fn ofa_resolution() -> u32 {
    OFA.load(Relaxed)
}
pub fn set_ofa_resolution(n: u32) {
    OFA.store(if n == 25 { 25 } else { 50 }, Relaxed);
}

// ID 2 was a retired optical backend. Ignore any stale quality for it,
// independently of the order of the keys in vr_settings.ini.
pub(super) fn profile(backend: u32, resolution: u32) -> (u32, u32) {
    match backend {
        2 => (OFA_ID, 50),
        0 | OFA_ID => (backend, if resolution == 25 { 25 } else { 50 }),
        _ => (0, 50),
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    multiplier: u32,
    quality: u32,
}
impl Settings {
    pub(super) fn selected() -> Option<Self> {
        (backend() == OFA_ID).then(|| Self {
            multiplier: bounded_multiplier(
                OFA_ID,
                MULTIPLIER.load(Relaxed),
                super::VR_FPS_LOCK.load(Relaxed),
            ),
            quality: ofa_resolution(),
        })
    }
}
pub(crate) fn status() -> Option<String> {
    if super::alternate_selected() {
        if super::screen_view() { return None; }
        let (output, hybrid) = (alternate_output(), alternate_hybrid());
        let method = if hybrid { "Hybrid" } else { "DLSS FG" };
        let state = match STATE.load(Relaxed) {
            1 => "active", 2 => "unavailable", 3 => "OFA fallback", 4 => "missing guides, uncapped", _ => "waiting",
        };
        if super::native_stereo() {
            return Some(if output == 1 { "Native Stereo 1x".into() } else if super::native_dlss() { format!("Native Stereo / DLSS FG {output}x ({state})") } else { format!("Native Stereo / Hybrid {output}x ({state})") });
        }
        return Some(format!("Alternate AER / {method} {}x per eye ({state})", output * 2));
    }
    if !super::pd_fg_selected() {
        return None;
    }
    let s = Settings::selected()?;
    let state = match STATE.load(Relaxed) {
        1 => "active",
        2 => "unavailable",
        _ => "waiting",
    };
    Some(format!(
        "{} {}x after {} ({state})",
        OFA_NAME,
        s.multiplier,
        if super::osr_selected() { "OSR" } else { "AFW" }
    ))
}

#[repr(C)]
struct Frame {
    size: u32,
    backend: u32,
    multiplier: u32,
    quality: u32,
    reset: u32,
    reserved: u32,
    seq: u64,
    device: *mut c_void,
    queue: *mut c_void,
    color: [*mut c_void; 2],
}
#[repr(C)]
struct Receipt {
    size: u32,
    count: u32,
    hr: i32,
    stage: u32,
    pairs: [[*mut c_void; 2]; 3],
}
const _: () = assert!(size_of::<Frame>() == 64 && size_of::<Receipt>() == 64);
type Submit = unsafe extern "C" fn(*mut *mut c_void, *const Frame, *mut Receipt) -> i32;
// Optional extension. The old stereo and mono ABI stay at 64 bytes.
#[repr(C)]
struct Guide {
    size: u32,
    width: u32,
    height: u32,
    reserved: u32,
    motion: *mut c_void,
    scale: [f32; 2],
    jitter: [f32; 2],
}
const _: () = assert!(size_of::<Guide>() == 40);
type SubmitHybrid = unsafe extern "C" fn(*mut *mut c_void, *const Frame, *const Guide, *mut Receipt) -> i32;
type SubmitDepth = unsafe extern "C" fn(
    *mut *mut c_void, *const Frame, *const Guide, *mut c_void, u32, *mut Receipt,
) -> i32;
type DrawDepth = unsafe extern "C" fn(*mut c_void, u64, u32, *mut c_void, *mut c_void) -> i32;
type DrawPhase = unsafe extern "C" fn(*mut c_void, u64, u32, *mut c_void) -> i32;
type Destroy = unsafe extern "C" fn(*mut c_void);
struct Api {
    submit: Submit,
    eye: Option<Submit>,
    hybrid: Option<SubmitHybrid>,
    depth_batch: Option<SubmitDepth>,
    depth_phased: Option<(SubmitDepth, DrawDepth)>,
    phased: Option<(SubmitHybrid, DrawPhase)>,
    destroy: Destroy,
}
fn load() -> Result<Api, String> {
    let path = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("ofxr_ofa.dll");
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        if module.is_null() {
            return Err(format!(
                "{}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        let (Some(submit), Some(destroy)) = (
            GetProcAddress(module, c"ofxr_ofa_submit_v1".as_ptr().cast()),
            GetProcAddress(module, c"ofxr_ofa_destroy_v1".as_ptr().cast()),
        ) else {
            FreeLibrary(module);
            return Err("missing stereo FG v1 exports".into());
        };
        // One process-long module reference. Handles, worker state and textures
        // are independently retired by the display thread.
        let eye = GetProcAddress(module, c"ofxr_ofa_submit_eye_v1".as_ptr().cast());
        let hybrid = GetProcAddress(module, c"ofxr_ofa_submit_hybrid_eye_v1".as_ptr().cast());
        let begin = GetProcAddress(module, c"ofxr_ofa_begin_hybrid_eye_v1".as_ptr().cast());
        let draw = GetProcAddress(module, c"ofxr_ofa_draw_hybrid_phase_v1".as_ptr().cast());
        let batch2 = GetProcAddress(module, c"ofxr_ofa_submit_hybrid_eye_v2".as_ptr().cast());
        let begin2 = GetProcAddress(module, c"ofxr_ofa_begin_hybrid_eye_v2".as_ptr().cast());
        let draw2 = GetProcAddress(module, c"ofxr_ofa_draw_hybrid_phase_v2".as_ptr().cast());
        vr_log(&format!("vr: Hybrid depth API batch={} phased={}",
            batch2.is_some(), begin2.is_some() && draw2.is_some()));
        Ok(Api {
            depth_batch: batch2.map(|f| std::mem::transmute::<_, SubmitDepth>(f)),
            depth_phased: begin2.zip(draw2).map(|(b, d)| (
                std::mem::transmute::<_, SubmitDepth>(b),
                std::mem::transmute::<_, DrawDepth>(d),
            )),
            phased: begin.zip(draw).map(|(b, d)| (
                std::mem::transmute::<_, SubmitHybrid>(b),
                std::mem::transmute::<_, DrawPhase>(d),
            )),
            hybrid: hybrid.map(|f| std::mem::transmute::<_, SubmitHybrid>(f)),
            eye: eye.map(|f| std::mem::transmute::<_, Submit>(f)),
            submit: std::mem::transmute::<_, Submit>(submit),
            destroy: std::mem::transmute::<_, Destroy>(destroy),
        })
    }
}
static API: OnceLock<Result<Api, String>> = OnceLock::new();

#[derive(Clone, Copy)]
struct Anchor {
    seq: u64,
    eye: u32,
    fov: f32,
    baseline: f32,
    width: u64,
    height: u32,
    format: i32,
    ms: u64,
}
impl Anchor {
    fn follows(self, prev: Self) -> bool {
        prev.seq.checked_add(1) == Some(self.seq)
            && prev.eye != self.eye
            && (self.fov - prev.fov).abs() < 0.01
            && (self.baseline - prev.baseline).abs() < 0.0005
            && (self.width, self.height, self.format) == (prev.width, prev.height, prev.format)
            && self.ms.saturating_sub(prev.ms) < 250
    }
}

// One generated pair per display tick. Repeated sequences drain the batch
// exactly once, then return the unchanged endpoint on every further refresh.
struct Batch<T> {
    frames: [Option<T>; 3],
    count: usize,
    served: usize,
}
impl<T> Default for Batch<T> {
    fn default() -> Self {
        Self {
            frames: [None, None, None],
            count: 0,
            served: 0,
        }
    }
}
impl<T> Batch<T> {
    fn take(&mut self) -> Option<(T, f32)> {
        if self.served >= self.count {
            return None;
        }
        let pair = self.frames[self.served].take()?;
        self.served += 1;
        Some((pair, self.served as f32 / (self.count + 1) as f32))
    }
}
type Pair = [ID3D12Resource; 2];

#[derive(Default)]
struct SubmitTiming {
    micros: Vec<u64>,
    busy: usize,
    ready: usize,
}

impl SubmitTiming {
    fn record(&mut self, us: u64, stage: u32) {
        self.micros.push(us);
        self.ready += usize::from(stage == 1);
        self.busy += usize::from(stage == 4);
    }

    fn summary(&mut self, period_us: u64) -> Option<[u64; 7]> {
        let n = self.micros.len();
        if n == 0 { return None; }
        self.micros.sort_unstable();
        let over = self.micros.iter().filter(|&&t| t > period_us).count();
        let result = [n as u64, self.ready as u64, self.busy as u64, over as u64,
            self.micros[n / 2], self.micros[n * 95 / 100], self.micros[n - 1]];
        self.micros.clear();
        self.ready = 0;
        self.busy = 0;
        Some(result)
    }
}

pub(super) struct Controller {
    settings: Settings,
    handle: *mut c_void,
    last: Option<Anchor>,
    batch: Batch<Pair>,
    broken: bool,
    reported: Option<(i32, u32, i32)>,
    submitted: u64,
    produced: u64,
    timing: SubmitTiming,
}
impl Controller {
    pub(super) fn new(settings: Settings) -> Self {
        STATE.store(0, Relaxed);
        vr_log(&format!(
            "vr: {} {}x quality={} after reconstruction",
            OFA_NAME,
            settings.multiplier,
            settings.quality
        ));
        Self {
            settings,
            handle: std::ptr::null_mut(),
            last: None,
            batch: Batch::default(),
            broken: false,
            reported: None,
            submitted: 0,
            produced: 0,
            timing: SubmitTiming::default(),
        }
    }
    pub(super) fn settings(&self) -> Settings {
        self.settings
    }
    pub(super) fn interrupt(&mut self) {
        self.last = None;
        self.batch = Batch::default();
        if !self.broken {
            STATE.store(0, Relaxed);
        }
    }
    pub(super) fn report_timing(&mut self, n: u64) {
        let period = super::display_period().unwrap_or_default().as_micros() as u64;
        if let Some(stats) = self.timing.summary(period) {
            vr_log(&format!(
                "vr: {} {}x #{n} ms={} submit_us[calls,ready,busy,over_refresh,p50,p95,max]={stats:?} refresh_us={period} sampled_divisor={:?}",
                OFA_NAME, self.settings.multiplier, super::elapsed_ms(),
                super::fps_lock_headset_frames()
            ));
        }
    }
    pub(super) fn disable(&mut self, reason: &str) {
        if self.broken {
            return;
        }
        self.interrupt();
        self.broken = true;
        STATE.store(2, Relaxed);
        vr_log(&format!(
            "vr: {} unavailable ({reason}), displaying reconstructed real pairs",
            OFA_NAME
        ));
    }
    pub(super) fn interpolate(
        &mut self,
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        fresh: &DepthSnapshot,
        eye: u32,
        baseline: f32,
        color: [&ID3D12Resource; 2],
    ) -> Option<(Pair, f32)> {
        if self.broken {
            return None;
        }
        let now = super::elapsed_ms();
        let desc = unsafe { color[0].GetDesc() };
        let next = Anchor {
            seq: fresh.seq,
            eye,
            fov: fresh.fov_rad,
            baseline,
            width: desc.Width,
            height: desc.Height,
            format: desc.Format.0,
            ms: now,
        };
        if let Some(prev) = self.last
            && prev.seq == next.seq
        {
            return self.batch.take();
        }
        let reset = fresh.reset || !self.last.is_some_and(|prev| next.follows(prev));
        self.batch = Batch::default();
        self.last = Some(next);
        let api = match API.get_or_init(load) {
            Ok(api) => api,
            Err(e) => {
                self.disable(e);
                return None;
            }
        };
        let s = self.settings;
        let f = Frame {
            size: size_of::<Frame>() as u32,
            backend: OFA_ID,
            multiplier: s.multiplier,
            quality: s.quality,
            reset: reset as u32,
            reserved: 0,
            seq: next.seq,
            device: device.as_raw(),
            queue: queue.as_raw(),
            color: color.map(|c| c.as_raw()),
        };
        let mut r = Receipt {
            size: size_of::<Receipt>() as u32,
            count: 0,
            hr: 0,
            stage: 0,
            pairs: [[std::ptr::null_mut(); 2]; 3],
        };
        // CPU time inside the provider, including waits. This does not measure
        // the execution time of queued GPU work.
        let started = (super::pacing_trace() != 0).then(std::time::Instant::now);
        let rc = unsafe { (api.submit)(&mut self.handle, &f, &mut r) };
        if let Some(started) = started {
            self.timing.record(started.elapsed().as_micros() as u64, r.stage);
        } else if !self.timing.micros.is_empty() {
            self.timing = SubmitTiming::default();
        }
        self.submitted += 1;
        let event = (rc, r.stage, r.hr);
        if self.reported != Some(event) || self.submitted.is_multiple_of(120) {
            vr_log(&format!(
                "vr: {} {}x seq={} {}x{} reset={reset} rc={rc} stage={} hr={:#010x} intermediates={} total={}/{}",
                OFA_NAME,
                s.multiplier,
                next.seq,
                desc.Width,
                desc.Height,
                r.stage,
                r.hr,
                r.count,
                self.produced,
                self.submitted
            ));
            self.reported = Some(event);
        }
        if rc == 0 {
            STATE.store(0, Relaxed);
            return None;
        }
        if rc != 1 || r.size != size_of::<Receipt>() as u32 || r.count != s.multiplier - 1 || reset
        {
            self.disable(&format!(
                "rc={rc}, stage={}, hr={:#010x}, pairs={}, reset={reset}",
                r.stage, r.hr, r.count
            ));
            return None;
        }
        for k in 0..r.count as usize {
            // The DLL owns each texture through the next submit. Hold a COM
            // reference for each pending slot, and only accept complete pairs.
            let [Some(l), Some(r)] = r.pairs[k]
                .each_ref()
                .map(|p| unsafe { ID3D12Resource::from_raw_borrowed(p).cloned() })
            else {
                self.disable("missing stereo output");
                return None;
            };
            self.batch.frames[k] = Some([l, r]);
        }
        self.batch.count = r.count as usize;
        self.produced += 1;
        STATE.store(1, Relaxed);
        self.batch.take()
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.batch = Batch::default();
        if !self.handle.is_null()
            && let Some(Ok(api)) = API.get()
        {
            unsafe { (api.destroy)(self.handle) };
        }
        STATE.store(0, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn submit_timing_separates_busy_and_over_refresh() {
        let mut t = SubmitTiming::default();
        for (us, stage) in [(40000, 4), (800, 3), (11111, 1), (13500, 1), (1800, 4)] {
            t.record(us, stage);
        }
        assert_eq!(t.summary(11111), Some([5, 2, 2, 2, 11111, 40000, 40000]));
        assert_eq!(t.summary(11111), None);
        t.record(2, 1);
        assert_eq!(t.summary(11111), Some([1, 1, 0, 0, 2, 2, 2]));
    }
    #[test]
    fn temporal_order_and_real_endpoint() {
        for n in 2..=4 {
            let mut b = Batch {
                frames: [Some(1), Some(2), Some(3)],
                count: n - 1,
                served: 0,
            };
            for k in 1..n {
                assert_eq!(b.take(), Some((k, k as f32 / n as f32)));
            }
            assert_eq!(b.take(), None);
            assert_eq!(b.take(), None);
        }
    }
    #[test]
    fn cadence_and_backend_limits() {
        assert_eq!(bounded_multiplier(0, 4, 1), 3);
        assert_eq!(bounded_multiplier(0, 0, 2), 3);
        assert_eq!(bounded_multiplier(1, 0, 1), 2);
        for n in 2..=4 {
            assert_eq!(bounded_multiplier(1, n, 1), n);
        }
    }
    #[test]
    fn migrate_optical_profiles() {
        for resolution in [25, 50, 75, 100] {
            assert_eq!(profile(2, resolution), (1, 50));
            assert_eq!(profile(1, resolution), (1, resolution.min(50)));
        }
        assert_eq!(profile(0, 25), (0, 25));
        assert_eq!(profile(0, 75), (0, 50));
        assert_eq!(profile(1, 0), (1, 50));
        assert_eq!(profile(99, 50), (0, 50));
    }
    #[test]
    fn gaps_camera_and_resize_reprime_both_eyes() {
        let a = Anchor {
            seq: 100,
            eye: 0,
            fov: 1.,
            baseline: 0.06,
            width: 3072,
            height: 2848,
            format: 28,
            ms: 10,
        };
        let b = Anchor {
            seq: 101,
            eye: 1,
            ms: 40,
            ..a
        };
        assert!(b.follows(a));
        for change in [
            Anchor { seq: 103, ..b },
            Anchor { eye: 0, ..b },
            Anchor { ms: 360, ..b },
            Anchor { width: 3000, ..b },
            Anchor { format: 10, ..b },
            Anchor {
                baseline: -0.06,
                ..b
            },
            Anchor { fov: 1.04, ..b },
        ] {
            assert!(!change.follows(a));
        }
    }
}

#[cfg(test)]
pub(super) fn test_phased_available() -> bool {
    API.get().is_some_and(|result| result.as_ref().is_ok_and(|api| api.phased.is_some()))
}
#[cfg(test)]
pub(super) fn native_test_status()->u32 { STATE.load(Relaxed) }
