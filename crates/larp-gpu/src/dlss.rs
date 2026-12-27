//! NVIDIA DLSS or AMD FSR in place of the title's FidelityFX upscaler
//! (on by default; `LARP_UPSCALER=off` leaves the title as it is).
//!
//! The title calls FidelityFX through four imports of
//! `amd_fidelityfx_loader_xbox.dll`; `apps/larp` puts [`create_context`],
//! [`destroy_context`], [`query`] and [`dispatch`] in their slots, so the
//! console's FidelityFX code never runs. The descriptions are FidelityFX's
//! public API (`ffx_api.h`, `ffx_upscale.h`): a context is an object of
//! ours, made for DLSS or for FSR ([`crate::fsr`]) as the upscaler taken
//! when the title makes it. On a DLSS context the jitter queries are
//! answered as FSR answers them, and a dispatch is a DLSS evaluation
//! recorded into the title's host list where the dispatch stands; on an
//! FSR context both are AMD's runtime's. The title picks the FidelityFX path
//! only on a Series S; `apps/larp` detours its pick, after [`prepare`]
//! or [`crate::fsr::prepare`] said one of the two is ready.
//!
//! Which upscaler answers (the title's own, DLSS or FSR), and at what part
//! of the output size the title renders for DLSS or FSR, is asked for at any
//! time ([`ask_upscaler`], [`ask_scale`]: the layer's settings) and taken up
//! where the title takes up its own
//! settings: at its start and at its frame reset, which makes the
//! render-size targets, the upscaler and its context again from sizes it
//! asks for anew: every reset
//! destroys the title's FidelityFX context and makes it again (its callback
//! 18, "FidelityFX upscaler (FSR)"), so a change between DLSS and FSR is
//! a context of the other kind. The reset's
//! callback that sets those sizes is detoured ([`resetting`]) and what is
//! asked is taken there, so every size the reset reads is the new one and
//! none read before it is; outside a reset the title is answered as it was
//! at the last. A change asks the title for the reset by the request its
//! own settings raise, on the title's render thread as it begins a frame
//! ([`render_frame_begins`]). The thread matters: the render thread tests
//! the request twice at a frame's end, before and after it lets the update
//! thread go on. A reset found at the first test runs while the update
//! thread waits; one found only at the second runs while the update thread
//! builds the next frame, which is then recorded with pointers the reset
//! freed (the cascade shadows' shader instance, for one). Raised on the
//! render thread at its frame's begin, the request is there at the first test.
//!
//! NGX is called by function pointer from the driver's core library
//! (`_nvngx.dll`), not linked: nothing of NVIDIA's is part of this program.
//! Its parameter maps are a C++ interface, called through its table of
//! virtual functions, whose layout is checked at start ([`Layout`]).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;
use windows::core::Interface;

use crate::console::Console;
use crate::object::This;

mod bias_mask;
pub mod nr;

/// The title's upscaler is answered by DLSS or FSR where the host has one
/// (checked when the title loads; with neither, the title keeps its own).
/// `LARP_UPSCALER=off` leaves the title's own, unhooked.
pub fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_UPSCALER").map_or(true, |v| !v.trim().eq_ignore_ascii_case("off")))
}

/// The upscalers: the title's own (TAA2), DLSS, FSR, XeSS.
pub const OWN: u32 = 0;
pub const DLSS: u32 = 1;
pub const FSR: u32 = 2;
pub const XESS: u32 = 3;
/// Asked for: the default ([`ask_upscaler`]).
const DEFAULT: u32 = u32::MAX;

/// What is asked for: the upscaler, and the render size as a part of the
/// output size (an `f32`'s bits, or DEFAULT to follow the console).
static ASKED_UPSCALER: AtomicU32 = AtomicU32::new(DEFAULT);
static ASKED_SCALE: AtomicU32 = AtomicU32::new(DEFAULT);

/// What the title is answered with: the scale's bits, the upscaler above
/// them ([`UPSCALER_SHIFT`]); nothing until the title first asks.
static TAKEN: AtomicU64 = AtomicU64::new(NOT_TAKEN);
const NOT_TAKEN: u64 = u64::MAX;
const UPSCALER_SHIFT: u32 = 32;

/// Why DLSS, FSR and XeSS, by their number less one, cannot answer in this run.
static MISSING: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];

/// The title's request for its frame reset (`g_frame_reset_request`, a
/// byte), as an address; 0 where the reset is not hooked, and what is asked
/// later than the start is then for the next start.
static RESET_REQUEST: AtomicUsize = AtomicUsize::new(0);

/// The title's render thread tells its frames' begins
/// ([`render_frame_begins`]); without them the request is not raised.
static RENDER_THREAD: AtomicBool = AtomicBool::new(false);

/// Why neither DLSS nor FSR answers in this run, where neither can.
static NOT_USED: OnceLock<String> = OnceLock::new();

/// Tile edge used by the title's spatial filters and sixteenth-size targets.
const GRID: i32 = 16;

/// Whether `upscaler` can answer in this run.
fn ready(upscaler: u32) -> bool {
    match upscaler {
        DLSS => NGX.get().is_some(),
        FSR => crate::fsr::ready(),
        XESS => crate::xess::ready(),
        _ => true,
    }
}

fn name(upscaler: u32) -> &'static str {
    match upscaler {
        DLSS => "DLSS",
        FSR => "FSR",
        XESS => "XeSS",
        _ => "the title's own",
    }
}

/// The upscaler of what is asked or taken.
fn upscaler_of(taken: u64) -> u32 {
    (taken >> UPSCALER_SHIFT) as u32
}

/// The upscaler asked for, as it can answer: the default is DLSS where it
/// is ready, else FSR where it is, else the title's own; one asked that is
/// not ready leaves the title's own ([`status`] says why).
fn asked_upscaler() -> u32 {
    match ASKED_UPSCALER.load(Relaxed) {
        DEFAULT => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(OWN),
        u if ready(u) => u,
        _ => OWN,
    }
}

/// The settled output, only after the host has enlarged the write-combined
/// heap and alias pool and checked the back-buffer budget for this size.
/// Missing hooks, a partial patch or an unknown build leave this unset.
static BUDGETED_OUTPUT: OnceLock<(u32, u32)> = OnceLock::new();

/// Called once by the host's first settings apply after all budget patches succeed.
pub fn render_pools_ready(width: u32, height: u32) {
    if BUDGETED_OUTPUT.set((width, height)).is_ok()
        && TAKEN.load(Relaxed) == NOT_TAKEN && SIZES.load(Relaxed) == 0
        && RESET_REQUEST.load(Relaxed) != 0
        && let Some(scale) = dlss_mip_scale(selection(), None)
    {
        crate::mip_bias::set_scale(Some(scale));
    }
}

/// Series S needs the enlarged pools even when the output is a stock size.
/// Limit native mode to the output presets through 1440p.
fn native_allowed(console: Console, upscaler: u32, output: Option<(u32, u32)>) -> bool {
    console == Console::SeriesX
        || (upscaler == DLSS
            && matches!(output, Some((1280, 720 | 800) | (1664, 936) | (1680, 1050) | (1920, 1080 | 1200) | (2560, 1440))))
}

/// The same decision for F10 and the next frame reset, including Auto's
/// actual backend and the output the title settled on.
pub fn native_available() -> bool {
    let backend = if NOT_USED.get().is_some() { OWN } else { asked_upscaler() };
    native_allowed(crate::console::current(), backend, BUDGETED_OUTPUT.get().copied())
}

// Keep the previous Series S guard for custom near-native scales. Only
// exactly 1.0 opts into DLAA, including LARP_UPSCALER_SCALE overrides.
const NATIVE: f32 = 0.98;
const QUALITY: f32 = 2.0 / 3.0;

/// The host upscaler's Auto choice, shared with the F10 value label.
pub const fn default_scale(console: Console) -> f32 {
    match console {
        Console::SeriesS => QUALITY,
        Console::SeriesX => 0.5,
    }
}

fn resolved_scale(scale: f32, console: Console, upscaler: u32, output: Option<(u32, u32)>) -> f32 {
    if console == Console::SeriesS && scale >= NATIVE && (scale != 1.0 || !native_allowed(console, upscaler, output)) {
        return QUALITY;
    }
    scale
}

fn request_for(console: Console, upscaler: u32, requested: u32, output: Option<(u32, u32)>) -> u64 {
    // No host scale applies to TAAU. Changing a dormant preference must
    // not trigger a frame reset while the title handles upscaling.
    if upscaler == OWN {
        return 0;
    }
    let scale = if requested == DEFAULT { default_scale(console) } else { f32::from_bits(requested) };
    let scale = resolved_scale(scale, console, upscaler, output);
    u64::from(scale.to_bits()) | u64::from(upscaler) << UPSCALER_SHIFT
}

fn asked_for() -> u64 {
    request_for(crate::console::current(), asked_upscaler(), ASKED_SCALE.load(Relaxed), BUDGETED_OUTPUT.get().copied())
}

fn native_fallback(taken: u64) -> bool {
    let requested = ASKED_SCALE.load(Relaxed);
    crate::console::current() == Console::SeriesS
        && upscaler_of(taken) != OWN
        && requested != DEFAULT && f32::from_bits(requested) >= NATIVE
        && f32::from_bits(taken as u32) == QUALITY
}

/// Asks for an upscaler: [`OWN`], [`DLSS`] or [`FSR`]; `None` (or any other
/// number) for the default. From any thread, taken at the title's frame
/// reset (module comment).
pub fn ask_upscaler(which: Option<u32>) {
    let which = which.filter(|w| matches!(*w, OWN | DLSS | FSR | XESS)).unwrap_or(DEFAULT);
    ASKED_UPSCALER.store(which, Relaxed);
}

/// `upscaler` ([`DLSS`] or [`FSR`]) cannot answer in this run: why, for
/// [`status`].
pub fn missing(upscaler: u32, why: &str) {
    if let Some(slot) = upscaler.checked_sub(1).and_then(|i| MISSING.get(i as usize)) {
        let _ = slot.set(why.to_owned());
    }
}

/// Asks for a render size of `scale` of the output size (see
/// [`render_size`]); from any thread, taken at the title's frame
/// reset. None follows the console, including after an F10 reset.
pub fn ask_scale(scale: Option<f64>) {
    ASKED_SCALE.store(scale.map_or(DEFAULT, |value| (value as f32).to_bits()), Relaxed);
}

/// The title's frame reset is hooked ([`resetting`] is called from it) and
/// its request is the byte at `request`.
pub fn reset_hooked(request: usize) {
    RESET_REQUEST.store(request, Relaxed);
    // Both upscaler hooks are installed and the title has not started.
    if let Some(scale) = dlss_mip_scale(selection(), None) {
        crate::mip_bias::set_scale(Some(scale));
    }
}

/// The begin of the render thread's frames is hooked
/// ([`render_frame_begins`] is called from it).
pub fn render_thread_hooked() {
    RENDER_THREAD.store(true, Relaxed);
}

/// Neither DLSS nor FSR can answer in this run: why, for [`status`].
pub fn not_used(why: &str) {
    let _ = NOT_USED.set(why.to_owned());
}

/// What is asked for is taken while the title runs.
pub fn live() -> bool {
    NOT_USED.get().is_none() && RESET_REQUEST.load(Relaxed) != 0 && RENDER_THREAD.load(Relaxed)
}

fn unavailable(asked: u32, why: &str, missing: &[OnceLock<String>]) -> String {
    let detail = asked.checked_sub(1).and_then(|i| missing.get(i as usize)).and_then(OnceLock::get);
    match detail {
        Some(error) => format!("Not there: {why}. {}: {error}.", name(asked)),
        None => format!("Not there: {why}."),
    }
}

/// For the settings menu: how the upscaler stands against what was asked
/// for: which answers (and FSR's version), why one asked is not there, or
/// when what is asked is taken; empty with nothing to say.
pub fn status() -> String {
    if let Some(why) = NOT_USED.get() {
        return unavailable(ASKED_UPSCALER.load(Relaxed), why, &MISSING);
    }
    let mut said = Vec::new();
    let asked = ASKED_UPSCALER.load(Relaxed);
    if matches!(asked, DLSS | FSR | XESS) && !ready(asked) {
        let why = MISSING[asked as usize - 1].get().map_or("not readied", String::as_str);
        said.push(format!("{} not there: {why}.", name(asked)));
    }
    match TAKEN.load(Relaxed) {
        taken if taken != NOT_TAKEN && taken != asked_for() => {
            said.push(if live() { "Waits for the title's frame reset." } else { "Taken at the next start." }.to_owned());
        }
        taken if taken != NOT_TAKEN && native_fallback(taken) => {
            said.push("Series S native mode unavailable. Using Quality.".to_owned());
        }
        taken => match upscaler_of(if taken == NOT_TAKEN { asked_for() } else { taken }) {
            DLSS => said.push("DLSS answers.".to_owned()),
            FSR => said.push(crate::fsr::version().map_or("FSR answers.".to_owned(), |v| format!("FSR {v} answers."))),
            XESS => said.push(crate::xess::version().map_or("XeSS answers.".to_owned(), |v| format!("XeSS {v} answers."))),
            _ => {}
        },
    }
    said.join(" ")
}

/// What the title is answered with: at its first question what is asked,
/// from then on what its last frame reset took ([`resetting`]).
fn taken() -> u64 {
    let asked = asked_for();
    match TAKEN.compare_exchange(NOT_TAKEN, asked, Relaxed, Relaxed) {
        Ok(_) => asked,
        Err(taken) => taken,
    }
}

/// The title's render thread begins a frame: while what is asked is not
/// what the title was answered with, its request for the frame reset is
/// raised, here and on this thread so that the frame's end finds it at its
/// first test (module comment), and at every frame until the reset has
/// taken it.
pub fn render_frame_begins() {
    let request = RESET_REQUEST.load(Relaxed);
    let taken = TAKEN.load(Relaxed);
    if request != 0 && taken != NOT_TAKEN && taken != asked_for() {
        // SAFETY: the title's global in its mapped image, a byte its own
        // code sets to 1 (`frame_reset_request`) and reads on its update
        // and render threads.
        unsafe { (request as *mut u8).write_volatile(1) };
    }
}

/// The upscaler that answers as the title was last told, or as asked
/// before it was told anything (for the settings menu): [`OWN`], [`DLSS`]
/// or [`FSR`].
pub(crate) fn upscaler() -> u32 {
    upscaler_of(selection())
}

fn selection() -> u64 {
    match TAKEN.load(Relaxed) {
        NOT_TAKEN => asked_for(),
        taken => taken,
    }
}

/// DLSS or FSR answers as the title was last told, or as asked before it
/// was told anything (for the settings menu).
pub(crate) fn on() -> bool {
    upscaler() != OWN
}

// Tequila 94e3ef8: the first samplers can precede the first dispatch.
// Use only the selected, available DLSS backend and replace the provisional
// scale as soon as the title sizes its targets (including tile rounding).
fn dlss_mip_scale(selected: u64, measured: Option<f32>) -> Option<f32> {
    (upscaler_of(selected) == DLSS)
        .then(|| measured.unwrap_or_else(|| f32::from_bits(selected as u32)))
        .filter(|ratio| ratio.is_finite() && *ratio > 0.0)
}

/// The title's frame reset is about to set its output and render size, the
/// first thing it makes again: what is asked is taken from here on.
pub fn resetting() {
    SIZES.store(0, Relaxed);
    crate::slotfree::frame_reset();
    crate::rr::reset_guides(None);
    let asked = asked_for();
    let active = wanted() && NOT_USED.get().is_none() && upscaler_of(asked) != OWN;
    crate::mip_bias::set_scale(active.then(|| f32::from_bits(asked as u32)));
    let was = TAKEN.swap(asked, Relaxed);
    if was != asked {
        tracing::info!(
            upscaler = name(upscaler_of(asked)),
            scale = f32::from_bits(asked as u32),
            "upscaler: the settings' choice taken at the title's frame reset"
        );
    }
}

/// DLSS or FSR answers in place of the title's own upscaler (for the
/// detour of its pick): the layer answers the title's FidelityFX path.
pub fn answers() -> bool {
    NOT_USED.get().is_none() && upscaler_of(taken()) != OWN
}

/// Ask the title for the active image size before it builds its render targets.
/// NGX receives the actual dispatch rectangle, independent of context capacity.
pub fn render_size(width: i32, height: i32) -> (i32, i32) {
    let selected = taken();
    let mut scale = f32::from_bits(selected as u32);
    // Check the hook arguments too: a changed or substituted output must
    // never inherit a different size's permission to render natively.
    let mismatch = scale == 1.0
        && crate::console::current() == Console::SeriesS
        && BUDGETED_OUTPUT.get().copied() != Some((width as u32, height as u32));
    if mismatch {
        scale = QUALITY;
    }
    if mismatch || native_fallback(selected) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                width, height, upscaler = name(upscaler_of(selected)),
                "Series S native mode unavailable. Using Quality. DLAA requires DLSS, scale 1.0 \
                 and verified render pools at a supported output up to 2560x1440."
            );
        }
    }
    const MAX_RENDER_PIXELS: f64 = 15_800_000.0;
    let out_px = f64::from(width.max(1)) * f64::from(height.max(1));
    let req_px = out_px * f64::from(scale) * f64::from(scale);
    if req_px > MAX_RENDER_PIXELS {
        scale = (f64::from(scale) * (MAX_RENDER_PIXELS / req_px).sqrt()) as f32;
    }
    let render = scaled_size(width, height, scale, upscaler_of(selected));
    // The size hook can be installed even if the mode hook failed.
    if width > 0 && render.0 > 0 && NOT_USED.get().is_none()
        && let Some(scale) = dlss_mip_scale(selected, Some(render.0 as f32 / width as f32))
    {
        crate::mip_bias::set_scale(Some(scale));
    }
    render
}

fn scaled_size(width: i32, height: i32, scale: f32, backend: u32) -> (i32, i32) {
    // Scaled render targets must agree with the number of full 16x16 tiles.
    // For example, 3440x1440 Balanced rounded to 1995x835 in 0.6.2 (#807).
    // Native DLAA uses the output rectangle itself, including 1080-line modes.
    let unit = if backend == DLSS && scale == 1.0 { 1 } else { GRID };
    let side = |output: i32| {
        let lines = (f64::from(output) * f64::from(scale) / f64::from(unit)).round() as i32;
        lines.min(output / unit).max(1) * unit
    };
    (side(width), side(height))
}

// FidelityFX API constants (`ffx_api.h`, `ffx_upscale.h`).
const FFX_OK: u32 = 0;
const FFX_ERROR: u32 = 1;
const FFX_UNKNOWN_DESCTYPE: u32 = 2;
const FFX_PARAMETER: u32 = 6;
const CREATE_UPSCALE: u64 = 0x0001_0000;
const DISPATCH_UPSCALE: u64 = 0x0001_0001;
const QUERY_PHASE_COUNT: u64 = 0x0001_0004;
const QUERY_JITTER_OFFSET: u64 = 0x0001_0005;
const QUERY_GPU_MEMORY: u64 = 0x0001_0008;
/// `FFX_UPSCALE_ENABLE_*` create flags.
const FFX_HDR: u32 = 1 << 0;
const FFX_DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const FFX_MV_JITTERED: u32 = 1 << 2;
const FFX_DEPTH_INVERTED: u32 = 1 << 3;
const FFX_AUTO_EXPOSURE: u32 = 1 << 5;

// NGX constants (`nvsdk_ngx_defs.h`).
const NGX_VERSION_API: u32 = 0x15;
const NGX_ENGINE_CUSTOM: i32 = 0;
const NGX_FEATURE_SUPER_SAMPLING: i32 = 1;
const NGX_FEATURE_SUPER_SAMPLING_DENOISING: i32 = 13;
const DLSS_IS_HDR: i32 = 1 << 0;
const DLSS_MV_LOW_RES: i32 = 1 << 1;
const DLSS_MV_JITTERED: i32 = 1 << 2;
const DLSS_DEPTH_INVERTED: i32 = 1 << 3;
const DLSS_AUTO_EXPOSURE: i32 = 1 << 6;
/// `NVSDK_NGX_DLSS_Hint_Render_Preset_M`: the preset requested by default.
const PRESET_M: u32 = 13;

/// `NVSDK_NGX_SUCCEED`.
pub(crate) fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

// The core's exports (`nvsdk_ngx.h`; `__cdecl`, the Win64 convention).
type InitProjectId = unsafe extern "C" fn(
    project: *const u8,
    engine: i32,
    engine_version: *const u8,
    data_path: *const u16,
    device: *mut c_void,
    version: u32,
    info: *const CommonInfo,
) -> u32;
pub(crate) type GetParams = unsafe extern "C" fn(out: *mut *mut Params) -> u32;
pub(crate) type DestroyParams = unsafe extern "C" fn(params: *mut Params) -> u32;
pub(crate) type CreateFeature =
    unsafe extern "C" fn(list: *mut c_void, feature: i32, params: *mut Params, handle: *mut *mut c_void) -> u32;
pub(crate) type EvaluateFeature =
    unsafe extern "C" fn(list: *mut c_void, handle: *const c_void, params: *const Params, progress: *const c_void) -> u32;
pub(crate) type ReleaseFeature = unsafe extern "C" fn(handle: *mut c_void) -> u32;
type LogCallback = unsafe extern "C" fn(message: *const u8, level: u32, feature: i32);

/// `NVSDK_NGX_FeatureCommonInfo`.
#[repr(C)]
struct CommonInfo {
    paths: *const *const u16,
    path_count: u32,
    internal: *mut c_void,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_Parameter`: a C++ object, its virtual function table first.
#[repr(C)]
pub(crate) struct Params {
    vtable: *const usize,
}

/// Where each `Set` and `Get` overload of `NVSDK_NGX_Parameter` is in its
/// table. Declared: `Set` for u64, f32, f64, u32, i32, D3D11, D3D12,
/// pointer, the same eight `Get`, then `Reset`. MSVC places the overloads
/// of one name in reverse order of declaration; which layout the core has
/// is found at start ([`probe`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    set_pointer: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}

const LAYOUTS: [Layout; 2] = [
    Layout {
        set_u32: 4,
        set_i32: 3,
        set_f32: 6,
        set_d3d12: 1,
        set_pointer: 0,
        get_u32: 12,
        get_i32: 11,
        get_f32: 14,
        name: "overloads in reverse order",
    },
    Layout {
        set_u32: 3,
        set_i32: 4,
        set_f32: 1,
        set_d3d12: 6,
        set_pointer: 7,
        get_u32: 11,
        get_i32: 12,
        get_f32: 9,
        name: "overloads in declared order",
    },
];

/// A parameter map of NGX's and the layout of its table.
#[derive(Clone, Copy)]
pub(crate) struct Map {
    pub(crate) params: *mut Params,
    pub(crate) layout: Layout,
}

impl Map {
    fn slot(&self, index: usize) -> usize {
        // SAFETY: a live map from the core; its table has 17 entries and
        // every index here is below that.
        unsafe { (*self.params).vtable.add(index).read() }
    }

    pub(crate) fn set_u32(&self, name: &std::ffi::CStr, value: u32) {
        // SAFETY: the table's entry for this overload ([`Layout`]).
        let f: unsafe extern "C" fn(*mut Params, *const u8, u32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_u32)) };
        // SAFETY: a live map and a terminated name.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_i32(&self, name: &std::ffi::CStr, value: i32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, i32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_i32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_f32(&self, name: &std::ffi::CStr, value: f32) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, f32) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_f32)) };
        // SAFETY: as `set_u32`.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_resource(&self, name: &std::ffi::CStr, value: *mut c_void) {
        // SAFETY: as `set_u32`.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *mut c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_d3d12)) };
        // SAFETY: as `set_u32`; NGX holds no reference to the resource.
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    pub(crate) fn set_pointer(&self, name: &std::ffi::CStr, value: *const c_void) {
        // SAFETY: this is the void-pointer setter, with a live map and a terminated name.
        let f: unsafe extern "C" fn(*mut Params, *const u8, *const c_void) =
            unsafe { std::mem::transmute(self.slot(self.layout.set_pointer)) };
        unsafe { f(self.params, name.as_ptr().cast(), value) };
    }

    /// A `Get` overload into eight bytes (wider than any of the kinds read).
    fn get(&self, index: usize, name: &std::ffi::CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: the table's entry; every overload takes a pointer to at
        // most eight bytes.
        let f: unsafe extern "C" fn(*const Params, *const u8, *mut u64) -> u32 =
            unsafe { std::mem::transmute(self.slot(index)) };
        // SAFETY: a live map, a terminated name and eight writable bytes.
        let result = unsafe { f(self.params, name.as_ptr().cast(), &mut out) };
        succeeded(result).then_some(out)
    }

    pub(crate) fn get_i32(&self, name: &std::ffi::CStr) -> Option<i32> {
        self.get(self.layout.get_i32, name).map(|v| v as u32 as i32)
    }

    pub(crate) fn get_u32(&self, name: &std::ffi::CStr) -> Option<u32> {
        self.get(self.layout.get_u32, name).map(|v| v as u32)
    }
}

/// The core's functions and what init gave.
pub(crate) struct Ngx {
    pub(crate) get_capability: GetParams,
    pub(crate) allocate: GetParams,
    /// `NVSDK_NGX_D3D12_GetCapabilityParameters`: a map of the caller's own
    /// with the core's capabilities in it ([`crate::dlss::nr`] makes its
    /// feature with one).
    pub(crate) capability: GetParams,
    /// Keep the model directory distinct from the other NGX search paths.
    model_dir: Option<String>,
    extra_dirs: Vec<String>,
    pub(crate) destroy: DestroyParams,
    pub(crate) create: CreateFeature,
    pub(crate) evaluate: EvaluateFeature,
    pub(crate) release: ReleaseFeature,
    pub(crate) layout: Layout,
    preset: u32,
    negate_jitter: bool,
    rr_available: bool,
}

// SAFETY: function pointers into the core, and plain values.
unsafe impl Send for Ngx {}
// SAFETY: as above; calls into NGX go under [`LOCK`].
unsafe impl Sync for Ngx {}

static NGX: OnceLock<Ngx> = OnceLock::new();

/// The core, once [`prepare`] made it ready.
pub(crate) fn ngx() -> Option<&'static Ngx> {
    NGX.get()
}

pub fn rr_available() -> bool {
    NGX.get().is_some_and(|ngx| ngx.rr_available)
}

/// Whether startup would use DLSS with the RR runtime available.
pub fn rr_at_start() -> bool {
    rr_available() && asked_upscaler() == DLSS
}

/// NGX's calls are not thread-safe: every one goes under this.
static LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// A UTF-16 string, terminated.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The folders the registry names for NGX's core, in the order NVIDIA's
/// own loader reads them (`nvsdk_ngx_loader.h`): the driver's keys (a
/// driver installed into the driver store), then the older location, which
/// is the one Wine and Proton set. The loader's first source, a query of
/// the adapter for the same path, is not made.
fn core_folders() -> Vec<String> {
    [
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\Parameters\NGXCore", "NGXPath"),
        (r"SYSTEM\CurrentControlSet\Services\nvlddmkm\NGXCore", "NGXPath"),
        (r"SOFTWARE\NVIDIA Corporation\Global\NGXCore", "FullPath"),
    ]
    .into_iter()
    .filter_map(|(key, value)| registry_text(key, value))
    .collect()
}

/// A text value under `HKEY_LOCAL_MACHINE`.
pub(super) fn registry_text(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// Loads NGX's core: from the registry's folders, else by name.
fn load_core() -> Result<(usize, String), String> {
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let mut tried = Vec::new();
    let named = core_folders().into_iter().map(|folder| format!(r"{}\_nvngx.dll", folder.trim_end_matches('\\')));
    for path in named.chain(["_nvngx.dll".to_owned(), "nvngx.dll".to_owned()]) {
        let w = wide(&path);
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryW(w.as_ptr()) };
        if !module.is_null() {
            return Ok((module as usize, path));
        }
        tried.push(path);
    }
    Err(format!("no NGX core ({})", tried.join(", ")))
}

fn export(module: usize, name: &std::ffi::CStr) -> Result<usize, String> {
    use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
    // SAFETY: a loaded module and a terminated name.
    match unsafe { GetProcAddress(module as _, name.as_ptr().cast()) } {
        Some(f) => Ok(f as usize),
        None => Err(format!("the NGX core has no {}", name.to_string_lossy())),
    }
}

/// NGX's own log lines (`LARP_DLSS_LOG=1`).
unsafe extern "C" fn ngx_log(message: *const u8, _level: u32, _feature: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: NGX passes a terminated string, valid for the call.
    let text = unsafe { std::ffi::CStr::from_ptr(message.cast()) };
    tracing::debug!("NGX: the library says: {}", text.to_string_lossy().trim_end());
}

/// Which layout the core's parameter maps have: an integer and a float set
/// and read back on a map of its own. None if neither layout reads them.
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut params = std::ptr::null_mut();
        // SAFETY: the core's export; it writes the map's pointer.
        if !succeeded(unsafe { allocate(&mut params) }) || params.is_null() {
            return None;
        }
        let map = Map { params, layout };
        map.set_u32(c"larp.probe.u32", 0x1234_5678);
        map.set_f32(c"larp.probe.f32", 2.5);
        let whole = map.get_u32(c"larp.probe.u32") == Some(0x1234_5678)
            && map.get(layout.get_f32, c"larp.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        // SAFETY: a map from `allocate`.
        unsafe { destroy(params) };
        if whole {
            return Some(layout);
        }
    }
    None
}

/// The preset asked (`LARP_DLSS_PRESET`: a letter or the number), else K.
fn preset() -> u32 {
    match std::env::var("LARP_DLSS_PRESET") {
        Ok(v) => {
            let v = v.trim();
            match v.parse::<u32>() {
                Ok(n) => n,
                Err(_) => match v.to_ascii_uppercase().as_bytes() {
                    [c @ b'A'..=b'O'] => u32::from(c - b'A') + 1,
                    _ => PRESET_M,
                },
            }
        }
        Err(_) => PRESET_M,
    }
}

fn preset_name(preset: u32) -> String {
    match preset {
        1..=15 => char::from(b'A' + (preset - 1) as u8).to_string(),
        n => n.to_string(),
    }
}

pub(crate) fn active_preset() -> Option<String> {
    NGX.get().filter(|_| upscaler() == DLSS).map(|ngx| preset_name(ngx.preset))
}

/// NGX searches the executable and the optional model directory. An
/// already-loaded runtime can also come from the driver or an interposer.
fn rr_runtime_present(model: Option<&str>) -> bool {
    const DLL: &str = "nvngx_dlssd.dll";
    let name = wide(DLL);
    // SAFETY: the module name is terminated; this lookup leaves NGX in charge of loading it.
    let loaded = unsafe { windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(name.as_ptr()) };
    !loaded.is_null()
        || model.is_some_and(|dir| std::path::Path::new(dir).join(DLL).is_file())
        || std::env::current_exe().ok().is_some_and(|exe| exe.with_file_name(DLL).is_file())
        || std::path::Path::new(DLL).is_file()
}

/// Makes NGX ready on the host device, before the title runs: loads the
/// core, initialises it with a project identifier, asks whether DLSS is
/// there and checks the parameter maps' layout. Ok: the line to print;
/// Err: why DLSS is not used.
pub fn prepare() -> Result<String, String> {
    let _zone = larp_tracy::zone!("upscaler: prepare");
    let host = crate::host::host().ok_or("no host D3D12 device")?;
    if crate::vendor::policy().vendor != crate::vendor::Vendor::Nvidia {
        return Err("DLSS requires an NVIDIA adapter".to_owned());
    }
    let (module, core) = load_core()?;
    let init = export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?;
    let get_capability = export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?;
    let allocate = export(module, c"NVSDK_NGX_D3D12_AllocateParameters")?;
    let destroy = export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?;
    let create = export(module, c"NVSDK_NGX_D3D12_CreateFeature")?;
    let evaluate = export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?;
    let release = export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?;
    // SAFETY: the core's exports, of these signatures (`nvsdk_ngx.h`).
    let (init, get_capability, allocate, destroy, create, evaluate, release): (
        InitProjectId,
        GetParams,
        GetParams,
        DestroyParams,
        CreateFeature,
        EvaluateFeature,
        ReleaseFeature,
    ) = unsafe {
        (
            std::mem::transmute::<usize, InitProjectId>(init),
            std::mem::transmute::<usize, GetParams>(get_capability),
            std::mem::transmute::<usize, GetParams>(allocate),
            std::mem::transmute::<usize, DestroyParams>(destroy),
            std::mem::transmute::<usize, CreateFeature>(create),
            std::mem::transmute::<usize, EvaluateFeature>(evaluate),
            std::mem::transmute::<usize, ReleaseFeature>(release),
        )
    };
    // The model's folder (plus any Reflex 2 latewarp folder), searched after the program's own.
    let model = std::env::var("LARP_DLSS_PATH")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .or_else(|| {
            let dir = std::env::current_exe().ok()?.parent()?.join("dlss");
            dir.is_dir().then(|| dir.to_string_lossy().into_owned())
        });
    let mut extra_dirs: Vec<String> = Vec::new();
    for extra in [
        std::env::var("LARP_LATEWARP_PATH").ok(),
        std::env::var("LARP_STREAMLINE_DIR").ok(),
        crate::framewarp::latewarp_search_dir(),
    ]
    .into_iter()
    .flatten()
    {
        let t = extra.trim();
        if !t.is_empty() && !model.iter().chain(&extra_dirs).any(|d| d.eq_ignore_ascii_case(t)) {
            extra_dirs.push(t.to_owned());
        }
    }
    // Kept for the run: NGX may look in these folders after init returns.
    let paths: &'static [*const u16] = Box::leak(
        model
            .iter()
            .chain(&extra_dirs)
            .map(|p| Box::leak(wide(p).into_boxed_slice()).as_ptr())
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let log = std::env::var_os("LARP_DLSS_LOG").is_some_and(|v| v == "1");
    let info: &'static CommonInfo = Box::leak(Box::new(CommonInfo {
        paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
        path_count: paths.len() as u32,
        internal: std::ptr::null_mut(),
        log: log.then_some(ngx_log as LogCallback),
        log_level: u32::from(log),
        other_sinks_off: false,
    }));
    // NGX writes its own files (logs) under this folder.
    let data = wide(&std::env::temp_dir().to_string_lossy());
    // A project identifier of ours (GUID form), engine "custom".
    const PROJECT: &std::ffi::CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";
    // SAFETY: the export, with terminated strings, the live host device and
    // an information block that outlives the call.
    let result = unsafe {
        init(
            PROJECT.as_ptr().cast(),
            NGX_ENGINE_CUSTOM,
            c"1.0".as_ptr().cast(),
            data.as_ptr(),
            host.device.as_raw(),
            NGX_VERSION_API,
            info,
        )
    };
    if !succeeded(result) {
        return Err(format!("NGX init refused ({result:#x}; core {core})"));
    }
    let held = lock();
    let layout = probe(allocate, destroy).ok_or("NGX's parameter maps have neither known layout")?;
    let mut caps = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { get_capability(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = Map { params: caps, layout };
    let available = map.get_i32(c"SuperSampling.Available");
    let old_driver = map.get_i32(c"SuperSampling.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"SuperSampling.FeatureInitResult");
    let rr_capable = map.get_i32(c"SuperSamplingDenoising.Available") == Some(1);
    let rr_available = rr_capable && rr_runtime_present(model.as_deref());
    // SAFETY: a map from `get_capability`, which the caller destroys.
    unsafe { destroy(caps) };
    drop(held);
    if old_driver.is_some_and(|v| v != 0) {
        return Err("DLSS needs a newer driver".to_owned());
    }
    if available != Some(1) {
        return Err(format!(
            "DLSS is not available (SuperSampling.Available {available:?}, FeatureInitResult {init_result:?}; \
             model folder {})",
            model.as_deref().unwrap_or("none: LARP_DLSS_PATH unset")
        ));
    }
    let preset = preset();
    let negate_jitter = std::env::var("LARP_DLSS_JITTER").as_deref() == Ok("negate");
    let _ = NGX.set(Ngx {
        get_capability,
        allocate,
        capability: get_capability,
        model_dir: model.clone(),
        extra_dirs,
        destroy,
        create,
        evaluate,
        release,
        layout,
        preset,
        negate_jitter,
        rr_available,
    });
    Ok(format!(
        "NGX core {core}, model folder {}, preset {}, RR {}, parameter maps with {}{}",
        model.as_deref().unwrap_or("none (the program's own)"),
        preset_name(preset),
        if rr_available { "available" } else { "unavailable" },
        layout.name,
        if negate_jitter { ", jitter negated (LARP_DLSS_JITTER=negate)" } else { "" }
    ))
}

/// The title's mode pick went through the detour: `picked` is what the
/// title's function gave, `answered` what the title is told.
pub fn mode_picked(picked: u32, answered: u32) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if picked != answered && !SAID.swap(true, Relaxed) {
        tracing::debug!(picked, answered, "upscaler: the title's mode pick answered with FidelityFX in place of its own, run by DLSS or FSR");
    }
    FORCED.fetch_add(u64::from(picked != answered), Relaxed);
}

/// A DLSS feature and the parameter map it is evaluated with. Released
/// when the last share goes: the context's, and each host list's that
/// evaluated it ([`crate::host::HostList::hold`]), let go once it has run.
struct Feature {
    handle: usize,
    params: usize,
    /// Render and output size it was made for.
    render: [u32; 2],
    output: [u32; 2],
    quality: i32,
    /// Made to find the exposure itself (the context's flag, or a dispatch
    /// without an exposure texture).
    auto_exposure: bool,
    /// None for Super Resolution, or whether RR packs roughness with normals.
    packed: Option<bool>,
    /// Created with `DLSS.Enable.Output.Subrects = 1` for CheekyFoveated DLSS.
    foveated: bool,
    /// Last packed `(ren_base_x << 32 | ren_base_y)` for gaze-shifted foveated subrect reset.
    last_subrect_base: AtomicU64,
    last_evaluated: AtomicU64,
}

impl Drop for Feature {
    fn drop(&mut self) {
        let Some(ngx) = NGX.get() else { return };
        let _held = lock();
        // SAFETY: a handle and a map from the core, used by nothing that is
        // still to run (every list that evaluated it held a share).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS: a feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
        RELEASED.fetch_add(1, Relaxed);
    }
}

/// A context the title made.
struct Context {
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    /// Two per-eye DLSS-SR feature slots so Left and Right eyes keep independent temporal history in True Stereo VR.
    features: [Mutex<FeatureSlot>; 2],
    /// Two per-eye low-res DLAA feature slots for CheekyFoveated peripheral anti-aliasing.
    periph_features: [Mutex<FeatureSlot>; 2],
    rr_feature: Mutex<FeatureSlot>,
    dispatches: AtomicU64,
    eye_dispatches: [AtomicU64; 2],
    alternate_flat: AtomicBool,
    /// Made for FSR: the runtime's side ([`crate::fsr`]); none, for DLSS.
    fsr: Option<crate::fsr::Context>,
    /// Made for XeSS: the runtime's side ([`crate::xess`]).
    xess: Option<crate::xess::Context>,
}

/// Since the start: features made and released, the detour's answers that
/// were not the title's.
static CREATED: AtomicU64 = AtomicU64::new(0);
static STEREO_MVEC_ENABLED: OnceLock<bool> = OnceLock::new();
static SR_DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn sr_dispatches() -> u64 {
    SR_DISPATCH_COUNT.load(Relaxed)
}

pub(crate) fn probe_stereo_mvec(host: &crate::host::Host) {
    stereo_mvec::probe_pass0_cache(host);
}
static RELEASED: AtomicU64 = AtomicU64::new(0);
static FORCED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: evaluations, failed evaluations or creations,
/// resets asked, dispatches with nothing recorded (no host list or
/// resource), dispatches without an exposure texture, queries by type
/// (phase count, jitter, memory, other), and descriptions not known.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static NO_EXPOSURE: AtomicU64 = AtomicU64::new(0);
static QUERIES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// One snapshot so the overlay never mixes two dispatches during a resize.
static SIZES: AtomicU64 = AtomicU64::new(0);

fn pack_sizes(sizes: [u32; 4]) -> u64 {
    if sizes.iter().any(|&side| side == 0 || side > u16::MAX as u32) {
        return 0;
    }
    sizes.into_iter().fold(0, |bits, side| (bits << 16) | u64::from(side))
}

fn unpack_sizes(bits: u64) -> [u32; 4] {
    [48, 32, 16, 0].map(|shift| ((bits >> shift) & 0xffff) as u32)
}

pub(crate) fn dispatch_sizes() -> Option<[u32; 4]> {
    let bits = SIZES.load(Relaxed);
    (bits != 0).then(|| unpack_sizes(bits))
}

/// Wait for the actual dispatch size when an upscaler is running.
pub(crate) fn output_size() -> Option<(u32, u32)> {
    if on() {
        dispatch_sizes().map(|[_, _, w, h]| (w, h))
    } else {
        BUDGETED_OUTPUT.get().copied()
    }
}

/// The jitter passed since the last report: x and y, least and most.
static JITTER: Mutex<Option<[f32; 4]>> = Mutex::new(None);
/// Diagnostics: the pre-exposure passed since the last report, least and
/// most, and how many were not finite.
#[cfg(feature = "diagnostics")]
static PRE_EXPOSURE: Mutex<Option<([f32; 2], u64)>> = Mutex::new(None);

/// Diagnostics: what a dispatch asks, as far as it stays the same from
/// frame to frame: the five resources (colour, depth, motion vectors,
/// exposure, output), the render and output sizes, a reset, and whether
/// the pre-exposure and the frame's time are finite and above 0.
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Asked {
    resources: [usize; 5],
    sizes: [u32; 4],
    reset: bool,
    sound: [bool; 2],
}

/// Diagnostics: a line at each dispatch that asks something other than the
/// one before it ([`Asked`]), the first 200: the log then has the frame at
/// which the title changed a resource, asked a reset or passed a value no
/// evaluation can use (a picture that goes black and stays so after a
/// change of scene is one of these, or is not the upscaler's).
#[cfg(feature = "diagnostics")]
fn asked(now: Asked, pre_exposure: f32, frame_ms: f32) {
    static LAST: Mutex<Option<Asked>> = Mutex::new(None);
    static SAID: AtomicU64 = AtomicU64::new(0);
    {
        let mut p = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner());
        let p = p.get_or_insert(([f32::MAX, f32::MIN], 0));
        if pre_exposure.is_finite() {
            p.0 = [p.0[0].min(pre_exposure), p.0[1].max(pre_exposure)];
        } else {
            p.1 += 1;
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if *last == Some(now) {
        return;
    }
    let first = last.is_none();
    *last = Some(now);
    drop(last);
    if first || SAID.fetch_add(1, Relaxed) >= 200 {
        return;
    }
    let [colour, depth, vectors, exposure, output] = now.resources;
    tracing::debug!(
        frame = crate::frame::current(),
        colour = format_args!("{colour:#x}"),
        depth = format_args!("{depth:#x}"),
        motion_vectors = format_args!("{vectors:#x}"),
        exposure = format_args!("{exposure:#x}"),
        output = format_args!("{output:#x}"),
        render = format_args!("{}x{}", now.sizes[0], now.sizes[1]),
        upscale = format_args!("{}x{}", now.sizes[2], now.sizes[3]),
        reset = now.reset,
        pre_exposure,
        frame_ms,
        "upscaler: a dispatch asks other than the one before it"
    );
}

fn header_type(desc: *const u8) -> u64 {
    // SAFETY: the title passes a description, its type first.
    unsafe { desc.cast::<u64>().read_unaligned() }
}

fn read<T: Copy>(desc: *const u8, offset: usize) -> T {
    // SAFETY: a field of the description the title passed, by the layout
    // of `ffx_upscale.h`.
    unsafe { desc.add(offset).cast::<T>().read_unaligned() }
}

/// `ffxCreateContext(context, description, allocator)`: a context for the
/// upscaler taken ([`upscaler_of`]), fixed for its life; with the title's
/// own taken (the title took the FidelityFX path itself), for the default.
/// A context is written whatever the runtime answered: the title does not
/// test the result (`gctx_ffx_fsr_create_context_q`).
pub extern "system" fn create_context(context: *mut *mut c_void, desc: *const u8, _alloc: *const c_void) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: create context");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != CREATE_UPSCALE {
        once_unknown("create", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    let upscaler = match upscaler_of(taken()) {
        OWN => [DLSS, FSR].into_iter().find(|&u| ready(u)).unwrap_or(DLSS),
        u => u,
    };
    let (fsr, xess, code) = match upscaler {
        FSR => {
            let (fsr, code) = crate::fsr::create(desc);
            (Some(fsr), None, code)
        }
        XESS => {
            let (xess, code) = crate::xess::create(desc);
            (None, Some(xess), code)
        }
        _ => (None, None, FFX_OK),
    };
    let ctx = Context {
        flags: read(desc, 0x10),
        max_render: [read(desc, 0x14), read(desc, 0x18)],
        max_upscale: [read(desc, 0x1C), read(desc, 0x20)],
        features: [Mutex::default(), Mutex::default()],
        periph_features: [Mutex::default(), Mutex::default()],
        rr_feature: Mutex::default(),
        dispatches: AtomicU64::new(0),
        eye_dispatches: [AtomicU64::new(0), AtomicU64::new(0)],
        alternate_flat: AtomicBool::new(false),
        fsr,
        xess,
    };
    tracing::info!(
        upscaler = name(upscaler),
        flags = format_args!("{:#x}", ctx.flags),
        hdr = ctx.flags & FFX_HDR != 0,
        depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0,
        auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0,
        max_render = format_args!("{}x{}", ctx.max_render[0], ctx.max_render[1]),
        max_upscale = format_args!("{}x{}", ctx.max_upscale[0], ctx.max_upscale[1]),
        "upscaler: the title made its FidelityFX context"
    );
    // SAFETY: the title's slot for the context.
    unsafe { context.write(Box::into_raw(Box::new(ctx)).cast()) };
    code
}

/// `ffxDestroyContext(context, allocator)`.
pub extern "system" fn destroy_context(context: *mut *mut c_void, _alloc: *const c_void) -> u32 {
    if context.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`; the title destroys it once.
    drop(unsafe { Box::from_raw(ctx.cast::<Context>()) });
    // SAFETY: the title's slot.
    unsafe { context.write(std::ptr::null_mut()) };
    tracing::debug!("upscaler: the title destroyed its FidelityFX context");
    FFX_OK
}

/// FSR's Halton number (`ffx_fsr3upscaler.cpp` `halton`).
fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut result) = (1.0f32, 0.0f32);
    let mut current = index;
    while current > 0 {
        f /= base as f32;
        result += f * (current % base) as f32;
        current = (current as f32 / base as f32).floor() as i32;
    }
    result
}

/// `ffxQuery(context, description)`: on an FSR context the runtime's
/// answer ([`crate::fsr::query`]), else answered here.
pub extern "system" fn query(context: *mut *mut c_void, desc: *mut u8) -> u32 {
    if desc.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = if context.is_null() { std::ptr::null_mut() } else { unsafe { context.read() } };
    if !ctx.is_null() {
        // SAFETY: made by `create_context`, alive until the title destroys
        // it.
        let ctx = unsafe { &*ctx.cast::<Context>() };
        if let Some(fsr) = &ctx.fsr
            && let Some(code) = crate::fsr::query(fsr, desc)
        {
            let i = match header_type(desc) {
                QUERY_PHASE_COUNT => 0,
                QUERY_JITTER_OFFSET => 1,
                _ => 2,
            };
            QUERIES[i].fetch_add(1, Relaxed);
            return code;
        }
    }
    let desc = desc.cast_const();
    match header_type(desc) {
        QUERY_PHASE_COUNT => {
            QUERIES[0].fetch_add(1, Relaxed);
            let render: u32 = read(desc, 0x10);
            let display: u32 = read(desc, 0x14);
            let out: *mut i32 = read(desc, 0x18);
            if render == 0 || out.is_null() {
                return FFX_PARAMETER;
            }
            // As FSR: 8 times the ratio of pixel areas.
            let count = (8.0f32 * (display as f32 / render as f32).powf(2.0)) as i32;
            // SAFETY: the title's out pointer.
            unsafe { out.write(count) };
            FFX_OK
        }
        QUERY_JITTER_OFFSET => {
            QUERIES[1].fetch_add(1, Relaxed);
            let index: i32 = read(desc, 0x10);
            let count: i32 = read(desc, 0x14);
            let (x, y): (*mut f32, *mut f32) = (read(desc, 0x18), read(desc, 0x20));
            if count <= 0 || x.is_null() || y.is_null() {
                return FFX_PARAMETER;
            }
            let i = index.rem_euclid(count) + 1;
            // SAFETY: the title's out pointers.
            unsafe {
                x.write(halton(i, 2) - 0.5);
                y.write(halton(i, 3) - 0.5);
            }
            FFX_OK
        }
        QUERY_GPU_MEMORY => {
            QUERIES[2].fetch_add(1, Relaxed);
            let out: *mut u64 = read(desc, 0x10);
            if out.is_null() {
                return FFX_PARAMETER;
            }
            // SAFETY: `FfxApiEffectMemoryUsage`: total, aliasable.
            unsafe {
                out.write_unaligned(0);
                out.add(1).write_unaligned(0);
            }
            FFX_OK
        }
        other => {
            QUERIES[3].fetch_add(1, Relaxed);
            once_unknown("query", other);
            FFX_UNKNOWN_DESCTYPE
        }
    }
}

fn once_unknown(call: &str, kind: u64) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::warn!(call, kind = format_args!("{kind:#x}"), "DLSS: a FidelityFX description of a kind not answered (said once)");
    }
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result = format_args!("{result:#x}"),
            "DLSS: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// The perf-quality value for a render-to-output ratio. Ultra Quality (0.77) is told as MaxQuality: NGX has a value for
/// UltraQuality (4) but refuses to make a feature with it (0xBAD00010,
/// for DLSS and Ray Reconstruction alike), and takes any render size up to
/// the output's under MaxQuality.
fn perf_quality(ratio: f32) -> i32 {
    match ratio {
        r if r >= NATIVE => 5, // DLAA
        r if r >= 0.65 => 2,   // MaxQuality (0.667; Ultra Quality's 0.77 too)
        r if r >= 0.57 => 1,   // Balanced (0.58)
        r if r >= 0.49 => 0,   // MaxPerf (0.5)
        _ => 3,                // UltraPerformance (0.333)
    }
}

/// Makes a feature on `list` for a render size up to `render` and an output
/// of `output`.
fn make_feature(
    ngx: &Ngx,
    ctx: &Context,
    list: *mut c_void,
    request: FeatureRequest,
) -> Option<Feature> {
    let FeatureRequest { render, output, quality, auto_exposure, packed, foveated } = request;
    let started = Instant::now();
    let _zone = larp_tracy::zone!("upscaler: make the feature");
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        once_failed("allocating a parameter map", result);
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    let quality = if foveated {
        let ratio = render[0] as f32 / output[0].max(1) as f32;
        if ratio >= 0.98 { 5 } else { 2 }
    } else {
        quality
    };
    let mut flags = 0;
    if ctx.flags & FFX_HDR != 0 {
        flags |= DLSS_IS_HDR;
    }
    if ctx.flags & FFX_DISPLAY_RESOLUTION_MV == 0 {
        flags |= DLSS_MV_LOW_RES;
    }
    if ctx.flags & FFX_MV_JITTERED != 0 {
        flags |= DLSS_MV_JITTERED;
    }
    if ctx.flags & FFX_DEPTH_INVERTED != 0 {
        flags |= DLSS_DEPTH_INVERTED;
    }
    if auto_exposure {
        flags |= DLSS_AUTO_EXPOSURE;
    }
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", render[0]);
    map.set_u32(c"Height", render[1]);
    map.set_u32(c"OutWidth", output[0]);
    map.set_u32(c"OutHeight", output[1]);
    map.set_i32(c"PerfQualityValue", quality);
    map.set_i32(c"DLSS.Feature.Create.Flags", flags);
    map.set_i32(c"DLSS.Enable.Output.Subrects", i32::from(foveated));
    map.set_i32(c"FreeMemOnReleaseFeature", 1);
    let (feature_id, hints, preset_val) = if let Some(is_packed) = packed {
        map.set_i32(c"DLSS.Denoise.Mode", 1);
        map.set_i32(c"DLSS.Roughness.Mode", i32::from(is_packed));
        map.set_i32(c"DLSS.Use.HW.Depth", 1);
        (
            NGX_FEATURE_SUPER_SAMPLING_DENOISING,
            [
                c"RayReconstruction.Hint.Render.Preset.DLAA",
                c"RayReconstruction.Hint.Render.Preset.Quality",
                c"RayReconstruction.Hint.Render.Preset.Balanced",
                c"RayReconstruction.Hint.Render.Preset.Performance",
                c"RayReconstruction.Hint.Render.Preset.UltraPerformance",
                c"RayReconstruction.Hint.Render.Preset.UltraQuality",
            ],
            crate::rr::preset(),
        )
    } else {
        (
            NGX_FEATURE_SUPER_SAMPLING,
            [
                c"DLSS.Hint.Render.Preset.DLAA",
                c"DLSS.Hint.Render.Preset.Quality",
                c"DLSS.Hint.Render.Preset.Balanced",
                c"DLSS.Hint.Render.Preset.Performance",
                c"DLSS.Hint.Render.Preset.UltraPerformance",
                c"DLSS.Hint.Render.Preset.UltraQuality",
            ],
            ngx.preset,
        )
    };
    for hint in hints {
        map.set_u32(hint, preset_val);
    }
    let mut handle = std::ptr::null_mut();
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory(if packed.is_some() {
        "right before the DLSS Ray Reconstruction feature is made"
    } else {
        "right before the DLSS feature is made"
    });
    // SAFETY: an open host list, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list, feature_id, params, &mut handle) };
    memory(if packed.is_some() {
        "right after the DLSS Ray Reconstruction feature is made"
    } else {
        "right after the DLSS feature is made"
    });
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        once_failed(if packed.is_some() { "creating Ray Reconstruction feature" } else { "creating the feature" }, result);
        return None;
    }
    CREATED.fetch_add(1, Relaxed);
    crate::host::note_feature(if packed.is_some() { crate::host::MADE_RR } else { crate::host::MADE_SR });
    if packed.is_none() {
        // Count successful SR creation (including standby) from the start
        // of the request, so a slow NGX call cannot hide a quick fallback.
        SR_BACKOFF.lock().unwrap_or_else(|e| e.into_inner()).created(started);
    }
    tracing::info!(
        render = format_args!("{}x{}", render[0], render[1]),
        output = format_args!("{}x{}", output[0], output[1]),
        perf_quality = quality,
        preset = preset_name(preset_val),
        flags = format_args!("{flags:#x}"),
        ray_reconstruction = packed.is_some(),
        packed_roughness = packed,
        "DLSS: feature made"
    );
    Some(Feature {
        handle: handle as usize,
        params: params as usize,
        render,
        output,
        quality,
        auto_exposure,
        packed,
        foveated,
        last_subrect_base: AtomicU64::new(u64::MAX),
        last_evaluated: AtomicU64::new(0),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FeatureRequest {
    render: [u32; 2],
    output: [u32; 2],
    quality: i32,
    auto_exposure: bool,
    packed: Option<bool>,
    foveated: bool,
}

/// Choose the NGX mode from the active rectangle, never the allocation ceiling.
/// A near-native or one-axis match is still super resolution.
fn feature_request(
    console: Console,
    native_output: Option<(u32, u32)>,
    maximum: [u32; 2],
    render: [u32; 2],
    output: [u32; 2],
    auto_exposure: bool,
) -> FeatureRequest {
    let native = render == output
        && !output.contains(&0)
        && native_allowed(console, DLSS, native_output)
        && (console == Console::SeriesX || native_output == Some((output[0], output[1])));
    let quality = match perf_quality(render[0] as f32 / output[0].max(1) as f32) {
        5 if !native => 2,
        mode => mode,
    };
    FeatureRequest {
        render: if native { render } else { std::array::from_fn(|i| maximum[i].min(output[i]).max(render[i])) },
        output,
        quality,
        auto_exposure,
        packed: None,
        foveated: false,
    }
}

struct FeatureSlot<T = Feature> {
    feature: Option<Arc<T>>,
    /// A refused creation is only retried with a different request.
    refused: Option<FeatureRequest>,
    idle: SrIdle,
}

impl<T> Default for FeatureSlot<T> {
    fn default() -> Self {
        Self { feature: None, refused: None, idle: SrIdle::default() }
    }
}

fn ensure_feature(
    ngx: &Ngx,
    ctx: &Context,
    slot_mutex: &Mutex<FeatureSlot>,
    raw: *mut c_void,
    render: [u32; 2],
    request: FeatureRequest,
) -> (Option<Arc<Feature>>, bool) {
    let mut slot = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
    slot.idle = SrIdle::default();
    if slot.feature.as_ref().is_some_and(|f| {
        f.output == request.output
            && f.quality == request.quality
            && render[0] <= f.render[0]
            && render[1] <= f.render[1]
            && (f.auto_exposure || !request.auto_exposure)
            && f.packed == request.packed
            && f.foveated == request.foveated
    }) {
        return (slot.feature.clone(), false);
    }
    // A refused request can coexist with a different, prewarmed SR
    // feature. A cache hit on the refusal must leave that fallback intact.
    if slot.refused == Some(request) {
        return (None, false);
    }
    // Release the old NGX feature BEFORE creating the new one so old + new features never
    // overlap in VRAM during a live resize or Cheeky % change (critical on 12-16 GB GPUs).
    let old = slot.feature.take();
    drop(slot);
    drop(old);
    let feature = {
        let _held = lock();
        make_feature(ngx, ctx, raw, request).map(Arc::new)
    };
    let mut slot = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
    slot.refused = feature.is_none().then_some(request);
    slot.feature = feature.clone();
    drop(slot);
    (feature, true)
}

// Decide and detach under the same lock as ensure_feature. Drop the share
// outside it: the last share calls NGX, and submitted lists hold their own.
fn release_idle<T>(slot: &Mutex<FeatureSlot<T>>, release: impl FnOnce(&mut SrIdle) -> bool) -> bool {
    let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
    if slot.feature.is_none() || !release(&mut slot.idle) {
        return false;
    }
    let feature = slot.feature.take();
    drop(slot);
    drop(feature);
    true
}

fn sr_override(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Some(true),
        "0" | "false" | "off" | "no" => Some(false),
        _ => None,
    }
}

/// LARP_DLSS_KEEP_SR: 1/true/on/yes keeps SR resident, 0/false/off/no
/// releases it on the first RR success. Unset or unrecognized selects auto.
fn keep_sr_with_rr() -> Option<bool> {
    static KEEP: OnceLock<Option<bool>> = OnceLock::new();
    *KEEP.get_or_init(|| std::env::var("LARP_DLSS_KEEP_SR").ok().and_then(|s| sr_override(&s)))
}

// A context can be replaced during a settings change. Keep backoff for
// the whole session, independently of each slot's consecutive RR frames.
enum SrBackoff {
    Armed,
    Released(Instant),
    Disabled,
}

static SR_BACKOFF: Mutex<SrBackoff> = Mutex::new(SrBackoff::Armed);

impl SrBackoff {
    fn created(&mut self, started: Instant) {
        if let Self::Released(released) = *self && let Some(elapsed) = started.checked_duration_since(released) {
            if elapsed < Duration::from_secs(15) {
                *self = Self::Disabled;
                tracing::info!("DLSS: SR needed again soon after release, keeping it resident for this session");
            } else {
                *self = Self::Armed;
            }
        }
    }
}

#[derive(Default)]
struct SrIdle {
    last_rr: u64,
    clean: u32,
    since: Option<Instant>,
}

impl SrIdle {
    // Brief fades can alternate RR and SR (Xmarc / @recompdev). Require
    // both elapsed time and consecutive successes before querying DXGI.
    fn after_rr(
        &mut self,
        dispatch: u64,
        keep: Option<bool>,
        now: Instant,
        backoff: &Mutex<SrBackoff>,
        room: impl FnOnce() -> bool,
    ) -> bool {
        if let Some(keep) = keep {
            return !keep;
        }
        if self.last_rr.checked_add(1) != Some(dispatch) {
            *self = Self::default();
        }
        self.last_rr = dispatch;
        self.clean = self.clean.saturating_add(1);
        let since = *self.since.get_or_insert(now);
        if self.clean < 4 || now.duration_since(since) < Duration::from_secs(3) {
            return false;
        }
        // Recheck a retained feature at most once per grace interval.
        *self = Self::default();
        let mut backoff = backoff.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*backoff, SrBackoff::Disabled) || room() {
            return false;
        }
        *backoff = SrBackoff::Released(now);
        true
    }
}

// A resident feature needs less spare memory than a speculative creation.
fn keep_sr_room(budget: u64, used: u64) -> bool {
    budget >= 10 << 30 && budget.saturating_sub(used) >= 1 << 30
}

// Tequila 94e3ef8: RR can first succeed well after dispatch one. Prepare
// SR on that creation if there's room and the fallback slot is vacant.
// Check vacancy under the same lock as creation so a concurrent SR
// evaluation can never lose its feature or its refusal history.
fn standby_request(rr: FeatureRequest, resident: bool, refused: Option<FeatureRequest>) -> Option<FeatureRequest> {
    let sr = FeatureRequest { packed: None, ..rr };
    (!resident && refused != Some(sr)).then_some(sr)
}

fn prewarm_room(budget: u64, used: u64) -> bool {
    budget >= 10 << 30 && budget.saturating_sub(used) >= 2 << 30
}

// Only the feature changes on success. A prior refusal belongs to the
// real SR request and must survive either outcome of this speculative one.
impl<T> FeatureSlot<T> {
    fn install_standby(&mut self, standby: &Option<Arc<T>>) {
        debug_assert!(self.feature.is_none());
        self.feature.clone_from(standby);
    }
}

// Adapted from vaststudios #672 (e52c97c1). Return the reset NGX actually
// used only on success. A failed RR attempt leaves SR's history independent.
fn evaluate_with_history(
    last_evaluated: &AtomicU64,
    dispatch: u64,
    reset: bool,
    evaluate: impl FnOnce(bool) -> u32,
) -> Result<bool, u32> {
    let reset = reset || last_evaluated.load(Relaxed).checked_add(1) != Some(dispatch);
    let result = evaluate(reset);
    if succeeded(result) {
        last_evaluated.store(dispatch, Relaxed);
        Ok(reset)
    } else {
        last_evaluated.store(0, Relaxed);
        Err(result)
    }
}

// DLSS-SR tracks a moving eye-local rectangle. AFW consumes the original
// full-frame game vectors, whose coordinate system does not move with gaze.
// Only a successful continuous evaluation can have a crop-only reset.
fn evaluate_cropped_sr(
    last: &AtomicU64,
    eye_dispatch: u64,
    base_reset: bool,
    moved: bool,
    evaluate: impl FnOnce(bool) -> u32,
) -> Result<(bool, bool), u32> {
    evaluate_with_history(last, eye_dispatch, base_reset, |cut| evaluate(cut || moved))
        .map(|cut| (cut || moved, moved && !cut))
}

fn view_to_clip(planes: [f32; 2], fov: f32, aspect: f32, depth_inverted: bool) -> Option<[[f32; 4]; 4]> {
    let near = planes[0].min(planes[1]);
    let far = planes[0].max(planes[1]);
    if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
        return None;
    }
    let sx = 1.0 / ((fov / 2.0).tan() * aspect);
    let sy = 1.0 / (fov / 2.0).tan();
    let (a, b) = if depth_inverted {
        (near / (far - near), near * far / (far - near))
    } else {
        (far / (near - far), near * far / (near - far))
    };
    Some([[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]])
}

#[allow(clippy::too_many_arguments)]
fn set_eval_common(
    map: &Map,
    color: *mut c_void,
    out: *mut c_void,
    depth: *mut c_void,
    vectors: *mut c_void,
    exposure: Option<*mut c_void>,
    jitter: [f32; 2],
    scale: [f32; 2],
    render: [u32; 2],
    frame_ms: f32,
    pre_exposure: f32,
    reset: bool,
) {
    map.set_resource(c"Color", color);
    map.set_resource(c"Output", out);
    map.set_resource(c"Depth", depth);
    map.set_resource(c"MotionVectors", vectors);
    map.set_resource(c"ExposureTexture", exposure.unwrap_or(std::ptr::null_mut()));
    map.set_f32(c"Jitter.Offset.X", jitter[0]);
    map.set_f32(c"Jitter.Offset.Y", jitter[1]);
    map.set_f32(c"MV.Scale.X", if scale[0] == 0.0 { 1.0 } else { scale[0] });
    map.set_f32(c"MV.Scale.Y", if scale[1] == 0.0 { 1.0 } else { scale[1] });
    map.set_i32(c"Reset", i32::from(reset));
    map.set_f32(c"Sharpness", 0.0);
    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", render[0]);
    map.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", render[1]);
    map.set_f32(c"DLSS.Pre.Exposure", sanitize_pre_exposure(pre_exposure));
    map.set_f32(c"DLSS.Exposure.Scale", 1.0);
    map.set_f32(c"FrameTimeDeltaInMsec", frame_ms);
}

/// The title's pre-exposure where DLSS can use it (finite and above 0),
/// else 1: a NaN, an infinity, a 0 or a negative one would darken or blank
/// the picture DLSS hands back.
fn sanitize_pre_exposure(pre_exposure: f32) -> f32 {
    if pre_exposure.is_finite() && pre_exposure > 0.0 { pre_exposure } else { 1.0 }
}

/// A title resource's host copy, made readable as a draw's shader view is
/// (`draw.rs` `readable`): the title hands its upscaler inputs in a layout
/// shaders read them in.
fn input(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    input_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`input`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn input_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    resolved_input(list, resource, crate::resource::alias_of(resource))
}

fn resolved_input<'a>(
    list: &crate::host::HostList,
    resource: This,
    source: Option<This>,
) -> Option<&'a ID3D12Resource> {
    const NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;
    if resource.is_null() {
        return None;
    }
    let aliased = source.is_some_and(|source| crate::texture::alias(list, resource, source));
    #[cfg(feature = "diagnostics")]
    if !aliased
        && let Some(t) = crate::resource::host_resource(resource)
        && crate::texture::title_written(t)
    {
        crate::texture::used(resource);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = aliased;
    crate::list::uses(list, resource, NON_PIXEL_SHADER_RESOURCE);
    crate::resource::host_resource(resource)
}

/// The output's host copy: the title hands its upscaler an output in the
/// unordered access layout.
fn output(list: &crate::host::HostList, resource: This) -> Option<*mut c_void> {
    output_resource(list, resource).map(ID3D12Resource::as_raw)
}

/// As [`output`], the host copy itself (for [`crate::fsr`]).
pub(crate) fn output_resource<'a>(list: &crate::host::HostList, resource: This) -> Option<&'a ID3D12Resource> {
    const UNORDERED_ACCESS: u32 = 0x8;
    if resource.is_null() {
        return None;
    }
    crate::list::uses(list, resource, UNORDERED_ACCESS);
    crate::resource::host_resource(resource)
}

// Adapted from ZerefDragnee1l's LarpCity #1558. The title can leave the
// reactive mask in its producer's UAV layout. input() tracks use, while
// transitions on title textures must be recorded as enhanced barriers.
const MASK_READ: u32 = 0x40; // D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
const MASK_OFFSET: usize = 0xD8;
const MASK_STATE: usize = MASK_OFFSET + std::mem::offset_of!(crate::ffx::Resource, state);
const _: () = assert!(MASK_STATE == 0x100);

/// RR and its SR fallback borrow the same title texture. Restore the
/// producer's layout once, including on a failed fallback's early return.
struct RestoreMask<F: Fn(u32, u32)> {
    transition: F,
    before: u32,
}

impl<F: Fn(u32, u32)> Drop for RestoreMask<F> {
    fn drop(&mut self) {
        (self.transition)(MASK_READ, self.before);
    }
}

fn reactive_input<T, F: Fn(u32, u32)>(
    state: Option<u32>,
    placed_alias: bool,
    transition: F,
    input: impl FnOnce() -> Option<T>,
) -> (Option<T>, Option<RestoreMask<F>>) {
    let Some(state) = state else { return (None, None) };
    let Some(before) = crate::ffx::texture_legacy_state(state) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                state = format_args!("{state:#x}"),
                "DLSS: skipping title reactive mask with unsupported texture state (said once)"
            );
        }
        return (None, None);
    };
    // For a format alias the input path copies into an untracked placed
    // texture in COMMON. The producer layout does not describe that copy.
    let restore = (!placed_alias && before & MASK_READ == 0).then(|| {
        transition(before, MASK_READ);
        RestoreMask { transition, before }
    });
    match input() {
        Some(resource) => (Some(resource), restore),
        None => (None, None), // drop any restore guard before returning
    }
}

/// `ffxDispatch(context, description)`: on an FSR context the runtime's
/// dispatch ([`crate::fsr::dispatch`]), else DLSS evaluated where the
/// title's list stands.
pub extern "system" fn dispatch(context: *mut *mut c_void, desc: *const u8) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: evaluate");
    if context.is_null() || desc.is_null() {
        return FFX_PARAMETER;
    }
    if header_type(desc) != DISPATCH_UPSCALE {
        once_unknown("dispatch", header_type(desc));
        return FFX_UNKNOWN_DESCTYPE;
    }
    // SAFETY: the title's slot, holding what `create_context` wrote.
    let ctx = unsafe { context.read() };
    if ctx.is_null() {
        return FFX_PARAMETER;
    }
    // SAFETY: made by `create_context`, alive until the title destroys it.
    let ctx = unsafe { &*ctx.cast::<Context>() };
    let title_list = read::<usize>(desc, 0x10) as This;
    // `FfxApiResource`: the resource first, 0x30 bytes each.
    let resource = |offset: usize| read::<usize>(desc, offset) as This;
    let (color, depth, vectors, exposure, out) =
        (resource(0x18), resource(0x48), resource(0x78), resource(0xA8), resource(0x138));
    let title_mask = resource(MASK_OFFSET);
    let jitter = signed_jitter(
        [read(desc, 0x168), read(desc, 0x16C)],
        dlss_negates(ctx.fsr.is_some(), ctx.xess.is_some(), NGX.get().map(|ngx| ngx.negate_jitter)),
    );
    let scale: [f32; 2] = [read(desc, 0x170), read(desc, 0x174)];
    let render: [u32; 2] = [read(desc, 0x178), read(desc, 0x17C)];
    let upscale: [u32; 2] = [read(desc, 0x180), read(desc, 0x184)];
    let frame_ms: f32 = read(desc, 0x190);
    let pre_exposure: f32 = read(desc, 0x194);
    // The flat stream reuses eye zero. Invalidate history on both edges
    // so the cutscene and the next stereo pair cannot share temporal data.
    let alternate_flat = crate::vr::active() && crate::vr::alternate_selected() && crate::vr::screen_view();
    let changed = ctx.alternate_flat.swap(alternate_flat, Relaxed) != alternate_flat;
    if changed {
        // Break both SR feature sequences, even with stereo MV correction
        // disabled or when one eye misses the first render after a cut.
        for eye in &ctx.eye_dispatches { eye.fetch_add(1, Relaxed); }
    }
    let reset = read::<u8>(desc, 0x198) != 0 || changed;
    crate::xr::at_upscale(render, reset, ctx.flags & FFX_DEPTH_INVERTED != 0);
    let dispatch_flags: u32 = read(desc, 0x1AC);
    if dispatch_flags != 0 && ctx.fsr.is_none() && ctx.xess.is_none() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(flags = format_args!("{dispatch_flags:#x}"), "DLSS: a dispatch has FidelityFX flags DLSS has no input for (said once)");
        }
    }
    SIZES.store(pack_sizes([render[0], render[1], upscale[0], upscale[1]]), Relaxed);
    if upscale[0] > 0 && render[0] > 0 {
        crate::mip_bias::set_scale(Some(render[0] as f32 / upscale[0] as f32));
    }
    {
        let mut j = JITTER.lock().unwrap_or_else(|e| e.into_inner());
        let j = j.get_or_insert([f32::MAX, f32::MIN, f32::MAX, f32::MIN]);
        *j = [j[0].min(jitter[0]), j[1].max(jitter[0]), j[2].min(jitter[1]), j[3].max(jitter[1])];
    }
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                render = format_args!("{}x{}", render[0], render[1]),
                upscale = format_args!("{}x{}", upscale[0], upscale[1]),
                jitter = format_args!("{} {}", jitter[0], jitter[1]),
                motion_scale = format_args!("{} {}", scale[0], scale[1]),
                frame_ms,
                pre_exposure,
                reset,
                exposure_given = !exposure.is_null(),
                upscaler = if ctx.fsr.is_some() {
                    "FSR"
                } else if ctx.xess.is_some() {
                    "XeSS"
                } else {
                    "DLSS"
                },
                "upscaler: the title's first upscaler dispatch"
            );
        }
    }
    #[cfg(feature = "diagnostics")]
    asked(
        Asked {
            resources: [color, depth, vectors, exposure, out].map(|r| r as usize),
            sizes: [render[0], render[1], upscale[0], upscale[1]],
            reset,
            sound: [pre_exposure.is_finite() && pre_exposure > 0.0, frame_ms.is_finite() && frame_ms > 0.0],
        },
        pre_exposure,
        frame_ms,
    );
    if let Some(fsr) = &ctx.fsr {
        return crate::fsr::dispatch(fsr, ctx.flags, desc, title_list);
    }
    if let Some(xess) = &ctx.xess {
        let mut code = FFX_ERROR;
        let mut ran = false;
        crate::list::with_state(title_list, |list, state| {
            ran = true;
            let asked = crate::xess::Dispatch {
                color,
                depth,
                vectors,
                exposure,
                output: out,
                jitter,
                vectors_scale: scale,
                render,
                upscale,
                pre_exposure,
                reset,
            };
            let Ok(recorded) = crate::xess::dispatch(xess, list, state, &asked) else {
                crate::dlssfg::missed_upscale(Some(title_list));
                return;
            };
            code = FFX_OK;
            crate::dlssfg::dispatched(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth,
                    vectors,
                    host_vectors: None,
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter: recorded.jitter,
                    reset: recorded.reset,
                    planes: [read(desc, 0x19C), read(desc, 0x1A0)],
                    fov: read(desc, 0x1A4),
                    depth_inverted: ctx.flags & FFX_DEPTH_INVERTED != 0,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
            );
        });
        if !ran {
            xess.skipped();
            crate::dlssfg::missed_upscale(None);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    list = format_args!("{:#x}", title_list as usize),
                    "XeSS: a dispatch recorded nothing; the list the title named has no host list (said once)"
                );
            }
        }
        return code;
    }
    let Some(ngx) = NGX.get() else { return FFX_ERROR };
    let mut evaluated_reset = None;
    let mut crop_only = false;
    let mut ran = false;
    let (title_color, title_depth, title_vectors) = (color, depth, vectors);
    let dispatch = ctx.dispatches.fetch_add(1, Relaxed) + 1;
    if reset {
        crate::rr::reset_guides(Some(crate::queue::presented() + 1));
    }
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        // The colour's host copy once, for the upscaler and Ray Reconstruction both.
        let color_res = input_resource(list, title_color).cloned();
        let depth_res = input_resource(list, title_depth).cloned();
        let vectors_res = input_resource(list, title_vectors).cloned();
        let out_res_obj = output_resource(list, out).cloned();
        let found = (
            color_res.as_ref().map(Interface::as_raw),
            depth_res.as_ref().map(Interface::as_raw),
            vectors_res.as_ref().map(Interface::as_raw),
            out_res_obj.as_ref().map(Interface::as_raw),
        );
        let (Some(color), Some(depth), Some(vectors), Some(out)) = found else {
            SKIPPED.fetch_add(1, Relaxed);
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    colour = found.0.is_some(),
                    depth = found.1.is_some(),
                    motion_vectors = found.2.is_some(),
                    output = found.3.is_some(),
                    "DLSS: a dispatch recorded nothing; a resource the title named has no host copy (false), and the \
                     output keeps what it had (said once; counted)"
                );
            }
            return;
        };
        let exposure = input(list, exposure);
        let mask_state = (bias_mask::use_title()
            && !title_mask.is_null()
            && crate::resource::host_side(title_mask).is_some())
            .then(|| read::<u32>(desc, MASK_STATE));
        let mask_alias = mask_state.and_then(|_| crate::resource::alias_of(title_mask));
        let (reactive, restore_mask) = reactive_input(
            mask_state,
            mask_alias.is_some(),
            |from, to| crate::barriers::title_transition(list, title_mask as usize, u32::MAX, from, to),
            || resolved_input(list, title_mask, mask_alias).map(ID3D12Resource::as_raw),
        );
        if exposure.is_none() {
            NO_EXPOSURE.fetch_add(1, Relaxed);
        }
        let raw = list.list.as_raw();
        let auto_exposure = ctx.flags & FFX_AUTO_EXPOSURE != 0 || exposure.is_none();
        let native_output = BUDGETED_OUTPUT.get().copied().filter(|_| f32::from_bits(selection() as u32) == 1.0);
        let request = feature_request(crate::console::current(), native_output, ctx.max_render, render, upscale, auto_exposure);
        let hdr = ctx.flags & FFX_HDR != 0;
        let planes: [f32; 2] = [read(desc, 0x19C), read(desc, 0x1A0)];
        let fov = read(desc, 0x1A4);
        let depth_inverted = ctx.flags & FFX_DEPTH_INVERTED != 0;
        let stereo_mvec_on = *STEREO_MVEC_ENABLED.get_or_init(|| {
            std::env::var("LARP_VR_STEREO_MVEC").map_or(true, |v| v.trim() != "0")
        });
        // Each Alternate AER present advances simulation, just like AFW.
        // On startup/cuts the correction pass may not have a previous view.
        // Still route SR to the rendered eye rather than always using eye 0.
        let alternate = !alternate_flat && crate::vr::active() && crate::vr::alternate_selected();
        let fallback_eye = if alternate { (planes[0].min(planes[1]).to_bits() & 1) as usize } else { 0 };
        // Native renders both eyes at the same tick. The game's motion already
        // points to the same eye. Tag the actual replay slot and keep its vectors.
        let dual = crate::vr::dual::sr();
        let mut planes = planes;
        if let Some((_, bits, _)) = dual {
            let i = usize::from(planes[0] > planes[1]);
            planes[i] = f32::from_bits((planes[i].to_bits() & !127) | bits);
        }
        let afw = (alternate && !crate::vr::native_stereo()) || crate::vr::active() && crate::vr::afw_enabled();
        let (eye, sr_vectors_hold, same_eye_guide) = if let Some((eye, _, stamp)) = dual {
            (eye, None, Some(crate::dlssfg::AlternateGuide { stamp, cabin: None, camera: None }))
        } else if stereo_mvec_on && crate::vr::active() && (crate::vr::stereo_synced() || afw) {
            if let (Some(dres), Some(mvres)) = (depth_res.as_ref(), vectors_res.as_ref()) {
                if let Some((cam_eye, fixed_mv, composed)) = stereo_mvec::fix(
                    list,
                    dres,
                    mvres,
                    render,
                    scale,
                    planes,
                    fov,
                    depth_inverted,
                    reset,
                    afw,
                    jitter,
                    ctx.flags & FFX_MV_JITTERED != 0,
                    ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                ) {
                    (cam_eye, Some(fixed_mv), composed)
                } else {
                    (fallback_eye, None, None)
                }
            } else {
                (fallback_eye, None, None)
            }
        } else {
            (fallback_eye, None, None)
        };
        if let Some(ref hold) = sr_vectors_hold {
            list.keep(hold);
        }
        let eye_dispatch = ctx.eye_dispatches[eye].fetch_add(1, Relaxed) + 1;
        SR_DISPATCH_COUNT.fetch_add(1, Relaxed);
        let eval_frame_ms = if frame_ms.is_finite() && frame_ms > 0.5 { frame_ms } else { 16.667 };
        // Each AER SR context sees only every other simulation frame.
        let eval_frame_ms = if afw && sr_vectors_hold.is_some() { eval_frame_ms * 2.0 } else { eval_frame_ms };
        let wanted_render = request.render;
        let sharpen_src = crate::sharpen::prepare_dlss_target(out, hdr);
        let dlss_out = sharpen_src.as_ref().map_or(out, |(r, _, _)| {
            list.keep(r);
            r.as_raw()
        });
        let dlss_out_res: Option<&ID3D12Resource> =
            sharpen_src.as_ref().map(|(r, _, _)| r).or(out_res_obj.as_ref());

        if let Some(guides) = crate::rr::gather(list, render, ctx.flags, color_res.as_ref()) {
            let request = FeatureRequest { packed: Some(guides.packed), ..request };
            let (feature, made) = ensure_feature(ngx, ctx, &ctx.rr_feature, raw, render, request);
            if let Some(feature) = feature {
                crate::cardzones::own(list, "layer: DLSS Ray Reconstruction");
                let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
                let wtv = guides.view.map(|v| v.world_to_view);
                let vtc = view_to_clip(planes, fov, render[0] as f32 / render[1].max(1) as f32, depth_inverted);
                let rr_reset = reset || crate::rr::switching(true);
                let rr_reactive = bias_mask::for_dispatch(true, reactive, guides.reactive.as_ref().map(Interface::as_raw));
                let result = {
                    let _held = lock();
                    evaluate_with_history(&feature.last_evaluated, dispatch, rr_reset, |reset| {
                        set_eval_common(&map, color, dlss_out, depth, vectors, exposure, jitter, scale, render, frame_ms, pre_exposure, reset);
                        map.set_resource(c"DLSS.Input.DiffuseAlbedo", guides.albedo.as_raw());
                        map.set_resource(c"DLSS.Input.SpecularAlbedo", guides.specular.as_raw());
                        map.set_resource(c"GBuffer.Normals", guides.normals.as_raw());
                        map.set_resource(c"GBuffer.Roughness", guides.roughness.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
                        map.set_resource(c"DLSSD.SpecularHitDistance", guides.hit.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
                        map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", rr_reactive.unwrap_or(std::ptr::null_mut()));
                        map.set_resource(c"GBuffer.SpecularMvec", guides.specular_mv.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw));
                        map.set_pointer(c"WorldToViewMatrix", wtv.as_ref().map_or(std::ptr::null(), |m| m.as_ptr().cast()));
                        map.set_pointer(c"ViewToClipMatrix", vtc.as_ref().map_or(std::ptr::null(), |m| m.as_ptr().cast()));
                        // SAFETY: open host list, live RR feature, guide textures and parameter map.
                        unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
                    })
                };
                state.after_foreign(list);
                list.hold(Box::new(feature));
                evaluated_reset = result.map_err(crate::rr::eval_failed).ok();
                if evaluated_reset.is_some() {
                    let keep = keep_sr_with_rr();
                    let release_cond = |idle: &mut SrIdle| {
                        idle.after_rr(dispatch, keep, Instant::now(), &SR_BACKOFF, || {
                            crate::cardmem::fresh_figures().is_some_and(|m| keep_sr_room(m.budget, m.used))
                        })
                    };
                    if keep != Some(true) && (release_idle(&ctx.features[0], release_cond) | release_idle(&ctx.features[1], release_cond)) {
                        tracing::info!("DLSS: released idle SR while RR is active");
                    } else if keep != Some(false) && made && crate::enabled_by_default("LARP_RR_PREWARM_SR") {
                        let mut slot = ctx.features[0].lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(sr) = standby_request(request, slot.feature.is_some(), slot.refused)
                            && crate::cardmem::fresh_figures().is_some_and(|m| prewarm_room(m.budget, m.used))
                        {
                            let standby = {
                                let _held = lock();
                                make_feature(ngx, ctx, raw, sr).map(Arc::new)
                            };
                            // A speculative failure must not poison a real SR request.
                            slot.install_standby(&standby);
                            drop(slot);
                            state.after_foreign(list);
                            if let Some(feature) = standby {
                                list.hold(Box::new(feature));
                            }
                        }
                    }
                    crate::rr::took(true);
                    crate::rr::eval_succeeded();
                }
            } else {
                if made || guides.converted {
                    state.after_foreign(list);
                }
                crate::rr::creation_failed();
            }
        }

        if evaluated_reset.is_none() {
            if !crate::rr::ready() && release_idle(&ctx.rr_feature, |_| true) {
                crate::rr::release_guides();
            }
            // CheekyFoveated DLSS: when active in VR (`foveated_dlss_pct() < 100`), run NGX DLSS
            // strictly on the sharp center subrect and fill/feather with highlight-limited bilinear
            // compute shaders, cutting DLSS-SR GPU time by 45-80%!
            let fov_pct = if crate::vr::active() { crate::vr::active_foveated_dlss_pct() } else { 100 };
            let (gaze_uv, _) = crate::vr::eye_gaze_uv();
            let fov_rect = foveated::FoveatedRect::compute(render, upscale, fov_pct, gaze_uv);
            let (eval_render, eval_output, foveated_on) = match fov_rect {
                Some(r) => (r.fov_ren, r.fov_out, true),
                None => (render, upscale, false),
            };
            if !foveated_on || !foveated::dlaa_enabled() {
                let _ = release_idle(&ctx.periph_features[0], |_| true)
                    | release_idle(&ctx.periph_features[1], |_| true);
                foveated::release_dlaa_buffers();
            }
            let sr_wanted_render = if foveated_on { eval_render } else { wanted_render };
            let sr_quality = if foveated_on {
                let ratio = eval_render[0] as f32 / eval_output[0].max(1) as f32;
                if ratio >= 0.98 { 5 } else { 2 }
            } else {
                request.quality
            };
            let sr_request = FeatureRequest {
                render: sr_wanted_render,
                output: eval_output,
                quality: sr_quality,
                auto_exposure,
                packed: None,
                foveated: foveated_on,
            };
            let (feature, made) = ensure_feature(ngx, ctx, &ctx.features[eye], raw, eval_render, sr_request);
            let Some(feature) = feature else {
                if made || sr_vectors_hold.is_some() {
                    state.after_foreign(list);
                }
                return;
            };
            if made && foveated_on {
                crate::vr::log_msg(&format!(
                    "vr: CheekyFoveated DLSS active ({fov_pct}% center: ren={}x{}->{}x{}, out={}x{}->{}x{})",
                    render[0], render[1], eval_render[0], eval_render[1],
                    upscale[0], upscale[1], eval_output[0], eval_output[1],
                ));
            }
            let base_reset = reset || crate::rr::switching(false) || (dual.is_none() && (afw || alternate) && stereo_mvec_on && sr_vectors_hold.is_none());
            // CheekyFoveated Peripheral DLAA: run a lightweight 1/2-scale per-eye DLAA pass on
            // the full frame so the peripheral region outside the fovea box is temporally
            // anti-aliased instead of raw jittered/noisy bilinear pixels.
            // The producer holds the cabin lease through GPU completion.
            // Use one field for the centre and periphery, keeping the base
            // stereo ring available to the independent FG path below.
            let sr_vectors_res = sr_vectors_hold.as_ref()
                .map(|base| stereo_mvec::sr_input(base, same_eye_guide.as_ref()))
                .or(vectors_res.as_ref());
            let sr_vectors = sr_vectors_res.map_or(vectors, Interface::as_raw);
            let mut periph_dlaa_out: Option<(ID3D12Resource, foveated::FoveatedRect)> = None;
            if let (Some(r), Some(cres), Some(dres), Some(mvres), Some(ores)) =
                (fov_rect, color_res.as_ref(), depth_res.as_ref(), sr_vectors_res, dlss_out_res)
                && foveated::dlaa_enabled()
                && let Some(psize) = foveated::dlaa_size(render)
            {
                let p_req = FeatureRequest {
                    render: psize,
                    output: psize,
                    quality: 5, // DLAA
                    auto_exposure,
                    packed: None,
                    foveated: false,
                };
                let (p_feat, p_made) = ensure_feature(ngx, ctx, &ctx.periph_features[eye], raw, psize, p_req);
                if let Some(p_feat) = p_feat {
                    if p_made {
                        crate::vr::log_msg(&format!(
                            "vr: Cheeky Peripheral DLAA active (periph={}x{} from ren={}x{})",
                            psize[0], psize[1], render[0], render[1]
                        ));
                    }
                    if let Some(bufs) = foveated::run_downsample(
                        &list.list, cres, dres, mvres, ores, render, psize, depth_inverted,
                    ) {
                        list.keep(&bufs.color_ds);
                        list.keep(&bufs.depth_ds);
                        list.keep(&bufs.mv_ds);
                        list.keep(&bufs.out_dlaa);
                        foveated::transition_for_dlaa(&list.list, &bufs);
                        let sx = psize[0] as f32 / render[0].max(1) as f32;
                        let sy = psize[1] as f32 / render[1].max(1) as f32;
                        let p_jitter = [jitter[0] * sx, jitter[1] * sy];
                        let p_scale = [
                            (if scale[0] == 0.0 { 1.0 } else { scale[0] }) * sx,
                            (if scale[1] == 0.0 { 1.0 } else { scale[1] }) * sy,
                        ];
                        let p_map = Map { params: p_feat.params as *mut Params, layout: ngx.layout };
                        let p_res = {
                            let _held = lock();
                            evaluate_with_history(&p_feat.last_evaluated, eye_dispatch, base_reset, |p_reset| {
                                set_eval_common(
                                    &p_map,
                                    bufs.color_ds.as_raw(),
                                    bufs.out_dlaa.as_raw(),
                                    bufs.depth_ds.as_raw(),
                                    bufs.mv_ds.as_raw(),
                                    exposure,
                                    p_jitter,
                                    p_scale,
                                    psize,
                                    eval_frame_ms,
                                    pre_exposure,
                                    p_reset,
                                );
                                p_map.set_u32(c"DLSS.Input.Color.Subrect.Base.X", 0);
                                p_map.set_u32(c"DLSS.Input.Color.Subrect.Base.Y", 0);
                                p_map.set_u32(c"DLSS.Input.Depth.Subrect.Base.X", 0);
                                p_map.set_u32(c"DLSS.Input.Depth.Subrect.Base.Y", 0);
                                p_map.set_u32(c"DLSS.Input.MV.Subrect.Base.X", 0);
                                p_map.set_u32(c"DLSS.Input.MV.Subrect.Base.Y", 0);
                                p_map.set_u32(c"DLSS.Output.Subrect.Base.X", 0);
                                p_map.set_u32(c"DLSS.Output.Subrect.Base.Y", 0);
                                p_map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", std::ptr::null_mut());
                                // SAFETY: open host list, live periph DLAA feature, and our owned buffers.
                                unsafe { (ngx.evaluate)(raw, p_feat.handle as *const c_void, p_map.params, std::ptr::null()) }
                            })
                        };
                        foveated::transition_after_dlaa(&list.list, &bufs, p_res.is_ok());
                        list.hold(Box::new(p_feat));
                        if p_res.is_ok() {
                            let mut pr = r;
                            pr.render = psize;
                            periph_dlaa_out = Some((bufs.out_dlaa, pr));
                        }
                    }
                }
            }
            let fov_pass_ready = if let (Some(r), Some(cres), Some(ores)) = (fov_rect, color_res.as_ref(), dlss_out_res) {
                if let Some((ref dlaa_res, pr)) = periph_dlaa_out {
                    foveated::run_periph(&list.list, dlaa_res, ores, pr, [0.0, 0.0])
                } else {
                    foveated::run_periph(&list.list, cres, ores, r, jitter)
                }
            } else {
                false
            };
            let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
            crate::cardzones::own(list, "layer: DLSS upscale");
            let subrect_moved = if let Some(r) = fov_rect {
                let packed_base = (u64::from(r.ren_base[0]) << 32) | u64::from(r.ren_base[1]);
                let prev = feature.last_subrect_base.swap(packed_base, Relaxed);
                prev != u64::MAX && prev != packed_base
            } else {
                false
            };
            let result = {
                let _held = lock();
                evaluate_cropped_sr(&feature.last_evaluated, eye_dispatch, base_reset, subrect_moved, |sr_reset| {
                set_eval_common(&map, color, dlss_out, depth, sr_vectors, exposure, jitter, scale, eval_render, eval_frame_ms, pre_exposure, sr_reset);
                if let Some(r) = fov_rect {
                    map.set_u32(c"DLSS.Input.Color.Subrect.Base.X", r.ren_base[0]);
                    map.set_u32(c"DLSS.Input.Color.Subrect.Base.Y", r.ren_base[1]);
                    map.set_u32(c"DLSS.Input.Depth.Subrect.Base.X", r.ren_base[0]);
                    map.set_u32(c"DLSS.Input.Depth.Subrect.Base.Y", r.ren_base[1]);
                    map.set_u32(c"DLSS.Input.MV.Subrect.Base.X", r.ren_base[0]);
                    map.set_u32(c"DLSS.Input.MV.Subrect.Base.Y", r.ren_base[1]);
                    map.set_u32(c"DLSS.Output.Subrect.Base.X", r.out_base[0]);
                    map.set_u32(c"DLSS.Output.Subrect.Base.Y", r.out_base[1]);
                } else {
                    map.set_u32(c"DLSS.Input.Color.Subrect.Base.X", 0);
                    map.set_u32(c"DLSS.Input.Color.Subrect.Base.Y", 0);
                    map.set_u32(c"DLSS.Input.Depth.Subrect.Base.X", 0);
                    map.set_u32(c"DLSS.Input.Depth.Subrect.Base.Y", 0);
                    map.set_u32(c"DLSS.Input.MV.Subrect.Base.X", 0);
                    map.set_u32(c"DLSS.Input.MV.Subrect.Base.Y", 0);
                    map.set_u32(c"DLSS.Output.Subrect.Base.X", 0);
                    map.set_u32(c"DLSS.Output.Subrect.Base.Y", 0);
                }
                // When CheekyFoveated subrects are active, omit the un-offset reactive mask
                // (matching pre-rebase behavior so NGX doesn't read top-left reactive pixels into the fovea).
                let sr_reactive = if fov_rect.is_some() { std::ptr::null_mut() } else { bias_mask::for_dispatch(false, reactive, None).unwrap_or(std::ptr::null_mut()) };
                map.set_resource(c"DLSS.Input.Bias.Current.Color.Mask", sr_reactive);
                // SAFETY: an open host list, a live feature and its map.
                unsafe { (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null()) }
                })
            };
            // Note: DLSS-NR (DLSS 5 Neural Rendering) runs post-tonemap in `host.rs::present`
            // via `evaluate_dlss_nr()` on the display-referred sRGB HUDless frame (not here on
            // pre-tonemap linear HDR, which caused double-tonemapped / wrong colors).
            if fov_pass_ready && result.is_ok() {
                if let (Some(r), Some(cres), Some(ores)) = (fov_rect, color_res.as_ref(), dlss_out_res) {
                    if let Some((ref dlaa_res, pr)) = periph_dlaa_out {
                        foveated::run_feather(&list.list, dlaa_res, ores, pr, [0.0, 0.0]);
                    } else {
                        foveated::run_feather(&list.list, cres, ores, r, jitter);
                    }
                }
            }
            if let Some((ref dlaa_res, _)) = periph_dlaa_out {
                foveated::restore_dlaa_output(&list.list, dlaa_res);
            }
            state.after_foreign(list);
            list.hold(Box::new(feature));
            evaluated_reset = result.map(|(reset, local)| {
                crop_only = local;
                reset
            }).map_err(|result| once_failed("evaluating", result)).ok();
            if evaluated_reset.is_some() {
                crate::rr::took(false);
            }
        }

        drop(restore_mask);
        if let Some(reset) = evaluated_reset {
            EVALUATED.fetch_add(1, Relaxed);
            RESETS.fetch_add(u64::from(reset), Relaxed);
            if dispatch == 1 {
                tracing::info!(
                    input = format_args!("{}x{}", render[0], render[1]),
                    output = format_args!("{}x{}", upscale[0], upscale[1]),
                    perf_quality = request.quality,
                    "DLSS: first frame evaluated"
                );
            }
            if let Some((src, strength, mode)) = sharpen_src {
                crate::sharpen::record_from(list, state, &src, out, hdr, strength, mode);
            }
            // The frame's depth, motion vectors and camera, for the frame
            // generated at its present.
            crate::dlssfg::dispatched_with_crop(
                list,
                title_list,
                &crate::dlssfg::Dispatched {
                    depth: title_depth,
                    vectors: title_vectors,
                    host_vectors: if dual.is_some() { vectors_res.clone() } else { sr_vectors_hold.clone() },
                    render,
                    upscale,
                    vectors_scale: scale,
                    jitter,
                    reset,
                    planes,
                    fov,
                    depth_inverted,
                    vectors_jittered: ctx.flags & FFX_MV_JITTERED != 0,
                    vectors_at_output: ctx.flags & FFX_DISPLAY_RESOLUTION_MV != 0,
                },
                crop_only,
                alternate_flat,
                same_eye_guide.filter(|_| alternate),
            );
        }
    });
    if !ran {
        SKIPPED.fetch_add(1, Relaxed);
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                list = format_args!("{:#x}", title_list as usize),
                "DLSS: a dispatch recorded nothing; the list the title named has no host list, and the output keeps \
                 what it had (said once; counted)"
            );
        }
    }
    if evaluated_reset.is_some() {
        FFX_OK
    } else {
        crate::dlssfg::missed_upscale(ran.then_some(title_list));
        FFX_ERROR
    }
}

// SAFETY: two integers that name NGX objects; they are used under `LOCK`.
unsafe impl Send for Feature {}
// SAFETY: as above.
unsafe impl Sync for Feature {}

/// The report's line (diagnostics builds): what was counted since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if NGX.get().is_none() && !crate::fsr::ready() && !crate::xess::ready() {
        return;
    }
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    let jitter = JITTER.lock().unwrap_or_else(|e| e.into_inner()).take();
    let jitter = jitter.map_or("none".to_owned(), |j| format!("x {:.3}..{:.3}, y {:.3}..{:.3}", j[0], j[1], j[2], j[3]));
    let s = unpack_sizes(SIZES.load(Relaxed));
    let pre = PRE_EXPOSURE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let pre = pre.map_or("none".to_owned(), |(p, bad)| format!("{}..{}, {bad} not finite", p[0], p[1]));
    let fsr = crate::fsr::report(frames);
    let xess = crate::xess::report(frames);
    tracing::debug!(
        "  upscaler (LARP_UPSCALER) per frame: DLSS {:.2} evaluated, {:.2} failed, {:.2} resets, {:.2} dispatches \
         with nothing recorded (no host list or resource), {:.2} without an exposure texture; {fsr}; {xess}; queries {:.2} \
         phase counts, {:.2} jitters, {:.2} memory, {:.2} other; jitter passed {jitter}; pre-exposure passed {pre}; \
         last render {}x{}, output {}x{}; since the start {} DLSS features made, {} released, {} mode picks answered \
         with FidelityFX",
        per(&EVALUATED),
        per(&FAILED),
        per(&RESETS),
        per(&SKIPPED),
        per(&NO_EXPOSURE),
        per(&QUERIES[0]),
        per(&QUERIES[1]),
        per(&QUERIES[2]),
        per(&QUERIES[3]),
        s[0],
        s[1],
        s[2],
        s[3],
        CREATED.load(Relaxed),
        RELEASED.load(Relaxed),
        FORCED.load(Relaxed),
    );
}

fn dlss_negates(fsr: bool, xess: bool, ngx: Option<bool>) -> bool {
    !fsr && !xess && ngx == Some(true)
}

pub(crate) fn signed_jitter(jitter: [f32; 2], negate: bool) -> [f32; 2] {
    if negate { [-jitter[0], -jitter[1]] } else { jitter }
}

#[cfg(test)]
mod tests {
    #[test]
    fn jitter_overrides_apply_only_to_the_selected_backend() {
        let j = [0.25, -0.5];
        for ngx in [None, Some(false), Some(true)] {
            for local in [false, true] {
                for (fsr, xess) in [(true, false), (false, true), (false, false)] {
                    let parsed = super::signed_jitter(j, super::dlss_negates(fsr, xess, ngx));
                    let actual = super::signed_jitter(parsed, xess && local);
                    let flip = if xess { local } else { !fsr && ngx == Some(true) };
                    assert_eq!(actual, if flip { [-0.25, 0.5] } else { j });
                }
            }
        }
    }

    use super::{
        Console, DLSS, Duration, FSR, Instant, Mutex, OWN, QUALITY, SrBackoff, SrIdle, XESS,
        feature_request, scaled_size, native_allowed, perf_quality,
        resolved_scale, sanitize_pre_exposure,
    };

    #[test]
    fn moving_fovea_preserves_full_frame_history_only_on_continuous_eyes() {
        use super::{AtomicU64, evaluate_cropped_sr};
        let eyes = [AtomicU64::new(0), AtomicU64::new(0)];
        for frame in 1..=300 {
            for eye in &eyes {
                let moved = frame % 3 == 0;
                let cut = frame % 15 == 0;
                let pair = evaluate_cropped_sr(eye,frame,cut,moved,|reset| {
                    assert_eq!(reset,cut || moved);
                    1
                });
                assert_eq!(pair,Ok((cut || moved,moved && !cut)));
            }
        }
        // A gap or failed dispatch still invalidates the full-frame pair.
        assert_eq!(evaluate_cropped_sr(&eyes[0],302,false,true, |_| 1), Ok((true,false)));
        assert!(evaluate_cropped_sr(&eyes[1],301,false,true, |_| 0xBAD0_0001).is_err());
        assert_eq!(evaluate_cropped_sr(&eyes[1],302,false,true, |_| 1), Ok((true,false)));
    }

    #[test]
    fn unavailable_reports_only_the_selected_runtime_error() {
        use super::{DEFAULT, OnceLock, unavailable};
        let errors = ["ngx", "ffx", "intel"].map(|s| OnceLock::from(s.to_owned()));
        for (backend, detail) in [(DLSS, "DLSS: ngx"), (FSR, "FSR: ffx"), (XESS, "XeSS: intel")] {
            assert_eq!(unavailable(backend, "none", &errors), format!("Not there: none. {detail}."));
        }
        for backend in [DEFAULT, OWN, 4] {
            assert_eq!(unavailable(backend, "none", &errors), "Not there: none.");
        }
        assert_eq!(unavailable(DLSS, "no hooks", &[OnceLock::new()]), "Not there: no hooks.");
    }

    #[test]
    fn frame_history_forwards_the_evaluated_reset_across_gaps_and_switches() {
        use super::{AtomicU64, evaluate_with_history};
        let sr = AtomicU64::new(0);
        let rr = AtomicU64::new(0);
        // The caller supplies the title reset or a change of mode. A gap
        // in this feature's dispatch numbers can also force a reset.
        for (feature, dispatch, requested, expected) in [
            (&sr, 1, false, false),
            (&sr, 2, false, false),
            (&sr, 4, false, true),
            (&sr, 5, false, false),
            (&sr, 6, true, true),
            (&rr, 7, true, true),
            (&rr, 8, false, false),
            (&sr, 9, true, true),
            (&sr, 10, false, false),
        ] {
            let published = evaluate_with_history(feature, dispatch, requested, |reset| {
                assert_eq!(reset, expected, "NGX dispatch {dispatch}");
                1
            });
            assert_eq!(published, Ok(expected), "generation dispatch {dispatch}");
        }
    }

    #[test]
    fn frame_history_only_publishes_the_successful_fallback() {
        use super::{AtomicU64, evaluate_with_history};
        const FAILED: u32 = 0xBAD0_0001;
        // A failed switch away from continuous SR must not reset SR.
        // Conversely, falling back from continuous RR must reset SR.
        for was_rr in [false, true] {
            let rr = AtomicU64::new(if was_rr { 5 } else { 4 });
            let sr = AtomicU64::new(if was_rr { 4 } else { 5 });
            let attempt = evaluate_with_history(&rr, 6, !was_rr, |reset| {
                assert_eq!(reset, !was_rr);
                FAILED
            });
            assert_eq!(attempt, Err(FAILED));
            assert_eq!(evaluate_with_history(&sr, 6, was_rr, |_| 1), Ok(was_rr));
            assert_eq!(evaluate_with_history(&sr, 7, false, |_| 1), Ok(false));
        }
        let sr = AtomicU64::new(5);
        assert_eq!(evaluate_with_history(&sr, 6, false, |_| FAILED), Err(FAILED));
        assert_eq!(evaluate_with_history(&sr, 7, false, |_| 1), Ok(true));
    }

    #[test]
    fn reactive_mask_missing_or_invalid_does_not_bind_or_transition() {
        // None covers an opt-out, null resource or absent host copy. The
        // unsupported state must not accidentally turn into COMMON.
        for state in [None, Some(0), Some(1 << 7), Some(1 << 6), Some(0x8000_0004), Some(2 | 4)] {
            let (input, restore) = super::reactive_input::<u32, _>(
                state,
                false,
                |_, _| panic!("unexpected barrier"),
                || panic!("unexpected input"),
            );
            assert_eq!(input, None);
            assert!(restore.is_none());
        }
    }

    #[test]
    fn reactive_mask_alias_keeps_the_copy_destination_in_common() {
        let (input, restore) = super::reactive_input(
            Some(crate::ffx::STATE_UNORDERED_ACCESS),
            true,
            |_, _| panic!("producer state does not apply to the alias"),
            || Some(7),
        );
        assert_eq!(input, Some(7));
        assert!(restore.is_none());
    }

    #[test]
    fn reactive_mask_compute_read_needs_no_transition() {
        for state in [4, 4 | 8, 4 | 16] {
            let (input, restore) = super::reactive_input(
                Some(state),
                false,
                |_, _| panic!("unexpected barrier"),
                || Some(7),
            );
            assert_eq!(input, Some(7));
            assert!(restore.is_none());
        }
    }

    #[test]
    fn reactive_mask_scopes_both_evaluations_and_restores_on_early_exit() {
        use std::cell::RefCell;
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Step { Barrier(u32, u32), Lookup, Rr, Sr }
        use Step::*;
        for (state, before) in [(1, 0), (2, 8), (8, 0x80), (16, 0x800), (32, 0x400), (256, 4), (512, 0x10)] {
            for (found, rr_ok, sr_ready) in [(false, false, false), (true, true, false), (true, false, false), (true, false, true)] {
                let trace = RefCell::new(Vec::new());
                let execute = || {
                    let (input, restore) = super::reactive_input(
                        Some(state),
                        false,
                        |from, to| trace.borrow_mut().push(Barrier(from, to)),
                        || {
                            trace.borrow_mut().push(Lookup);
                            found.then_some(7)
                        },
                    );
                    if !found {
                        assert_eq!(input, None);
                        assert!(restore.is_none());
                        return;
                    }
                    assert_eq!(input, Some(7));
                    trace.borrow_mut().push(Rr);
                    if !rr_ok {
                        if !sr_ready {
                            return; // failure to create the fallback feature
                        }
                        trace.borrow_mut().push(Sr);
                    }
                    drop(restore);
                };
                execute();
                let mut expected = vec![Barrier(before, 0x40), Lookup];
                if found { expected.push(Rr); }
                if sr_ready { expected.push(Sr); }
                expected.push(Barrier(0x40, before));
                assert_eq!(trace.into_inner(), expected);
            }
        }
    }

    #[test]
    fn auto_follows_the_profile_and_explicit_scales_survive_switches() {
        use super::{ASKED_SCALE, DEFAULT, Relaxed, TAKEN, ask_scale, render_size, request_for, upscaler_of};
        // Keep the process-wide console, live selection and mip bias private.
        const CHILD: &str = "LARP_TEST_UPSCALER_PROFILES";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        assert_eq!(ASKED_SCALE.load(Relaxed), DEFAULT);
        for backend in [DLSS, FSR, XESS] {
            for console in [Console::SeriesX, Console::SeriesS, Console::SeriesX] {
                crate::console::set(console);
                let series_s = console == Console::SeriesS;
                // Supply an available backend without loading a vendor runtime.
                let take = || {
                    let selection = request_for(console, backend, ASKED_SCALE.load(Relaxed), Some((1920, 1080)));
                    assert_eq!(upscaler_of(selection), backend);
                    TAKEN.store(selection, Relaxed);
                    f32::from_bits(selection as u32)
                };
                assert_eq!(take(), if series_s { QUALITY } else { 0.5 });
                let (w, h, expected) = if series_s {
                    (1920, 1080, (1280, 720))
                } else {
                    (3840, 2160, (1920, 1088))
                };
                assert_eq!(render_size(w, h), expected);
                for explicit in [0.77, 2.0 / 3.0, 0.58, 1.0 / 3.0, 0.5] {
                    ask_scale(Some(explicit));
                    assert_eq!(take(), explicit as f32);
                }
                assert_eq!(render_size(1920, 1080), (960, 544));
                assert_eq!(render_size(3440, 1440), (1728, 720));
                if backend == DLSS {
                    ask_scale(Some(1.0));
                    assert_eq!(take(), 1.0);
                }
                ask_scale(None);
                assert_eq!(take(), if series_s { QUALITY } else { 0.5 });
                assert_eq!(render_size(w, h), expected);
            }
        }
    }

    #[test]
    fn taau_ignores_host_modes_even_across_profile_changes() {
        let own = super::request_for(Console::SeriesX, OWN, super::DEFAULT, None);
        assert_eq!(super::upscaler_of(own), OWN);
        assert_eq!(super::dlss_mip_scale(own, None), None);
        for console in [Console::SeriesS, Console::SeriesX] {
            for bits in [super::DEFAULT, QUALITY.to_bits(), 0.5_f32.to_bits(), 1.0_f32.to_bits()] {
                assert_eq!(super::request_for(console, OWN, bits, Some((1920, 1080))), own);
            }
        }
    }

    #[test]
    fn aligned_dlss_sizes_and_ngx_modes_do_not_depend_on_capacity() {
        for (scale, expected, mode) in [
            (1.0, (1920, 1080), 5), (0.77, (1472, 832), 2), (QUALITY, (1280, 720), 2),
            (0.58, (1120, 624), 1), (0.5, (960, 544), 0), (1.0 / 3.0, (640, 368), 3),
        ] {
            let (w, h) = scaled_size(1920, 1080, scale, DLSS);
            assert_eq!((w, h), expected);
            for console in [Console::SeriesS, Console::SeriesX] {
                let request = feature_request(console, Some((1920, 1080)), [1920, 1088], [w as u32, h as u32], [1920, 1080], true);
                assert_eq!(request.quality, mode);
                assert_eq!(request.render, [1920, 1080]);
            }
        }
        for backend in [FSR, XESS] {
            assert_eq!(scaled_size(1920, 1080, 0.5, backend), (960, 544));
        }
    }

    #[test]
    fn scaled_reflection_buffers_have_no_partial_tiles() {
        assert_eq!(scaled_size(3440, 1440, 0.58, DLSS), (2000, 832));
        assert_eq!(scaled_size(2560, 1440, 0.58, DLSS), (1488, 832));
        assert_eq!(scaled_size(3440, 1440, 0.6003, DLSS), (2064, 864));
        for (width, height) in [(1920, 1080), (2560, 1440), (3440, 1440), (3840, 2160)] {
            for scale in [0.77, QUALITY, 0.58, 0.5, 1.0 / 3.0] {
                let (w, h) = scaled_size(width, height, scale, DLSS);
                assert_eq!((w % 16, h % 16), (0, 0));
                assert!(w <= width && h <= height);
            }
            assert_eq!(scaled_size(width, height, 1.0, DLSS), (width, height));
        }
    }

    #[test]
    fn overlay_reads_one_complete_dispatch() {
        let sizes = [1707, 960, 2560, 1440];
        assert_eq!(super::unpack_sizes(super::pack_sizes(sizes)), sizes);
        assert_eq!(super::pack_sizes([1920, 0, 1920, 1080]), 0);
        assert_eq!(super::pack_sizes([65536, 720, 1920, 1080]), 0);
    }

    #[test]
    fn series_s_native_requires_checked_pools_dlss_and_an_exact_supported_output() {
        let s = Console::SeriesS;
        for (w, h) in [(1280, 720), (1280, 800), (1664, 936), (1680, 1050), (1920, 1080), (1920, 1200), (2560, 1440)] {
            assert_eq!(resolved_scale(1.0, s, DLSS, Some((w, h))), 1.0);
            assert_eq!(scaled_size(w as i32, h as i32, 1.0, DLSS), (w as i32, h as i32));
        }
        for output in [None, Some((0, 0)), Some((2560, 1600)), Some((3840, 2160))] {
            assert!(!native_allowed(s, DLSS, output));
            assert_eq!(resolved_scale(1.0, s, DLSS, output), QUALITY);
        }
        let ok = Some((1280, 720));
        for backend in [OWN, FSR, XESS] {
            assert_eq!(resolved_scale(1.0, s, backend, ok), QUALITY);
        }
        for scale in [0.98, 0.99] {
            assert_eq!(resolved_scale(scale, s, DLSS, ok), QUALITY);
        }
        for scale in [0.77, QUALITY, 0.58, 0.5, 1.0 / 3.0] {
            assert_eq!(resolved_scale(scale, s, DLSS, None), scale);
        }
        assert_eq!(resolved_scale(1.0, Console::SeriesX, DLSS, None), 1.0);
        assert_eq!(resolved_scale(1.0, Console::SeriesX, FSR, None), 1.0);
    }

    #[test]
    fn series_s_ngx_does_not_infer_dlaa_from_capacity_or_width_alone() {
        let output = [1280, 720];
        for render in [[1280, 704], [1264, 720], [848, 480]] {
            let request = feature_request(Console::SeriesS, Some((1280, 720)), output, render, output, false);
            assert_eq!(request.quality, 2);
        }
        for budget in [None, Some((1280, 800))] {
            let request = feature_request(Console::SeriesS, budget, output, output, output, false);
            assert_eq!(request.quality, 2);
        }
    }

    #[test]
    fn early_mip_scale_tracks_only_dlss_then_uses_the_aligned_width() {
        let selected = |backend: u32| (u64::from(backend) << super::UPSCALER_SHIFT) | u64::from(QUALITY.to_bits());
        assert_eq!(super::dlss_mip_scale(selected(DLSS), None), Some(QUALITY));
        let measured = 848.0 / 1280.0;
        assert_eq!(super::dlss_mip_scale(selected(DLSS), Some(measured)), Some(measured));
        for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(super::dlss_mip_scale(selected(DLSS), Some(invalid)), None);
        }
        for backend in [OWN, FSR, XESS] {
            assert_eq!(super::dlss_mip_scale(selected(backend), None), None);
            assert_eq!(super::dlss_mip_scale(selected(backend), Some(measured)), None);
        }
    }

    #[test]
    fn late_rr_creation_only_prepares_a_vacant_non_refused_sr_request() {
        let output = [1920, 1080];
        let sr = feature_request(Console::SeriesX, None, output, [1280, 720], output, true);
        for packed in [true, false] {
            let rr = super::FeatureRequest { packed: Some(packed), ..sr };
            assert!(super::standby_request(rr, false, None) == Some(sr));
            assert!(super::standby_request(rr, true, None).is_none());
            assert!(super::standby_request(rr, false, Some(sr)).is_none());
            let other = super::FeatureRequest { quality: 0, ..sr };
            let refused = Some(other);
            assert!(super::standby_request(rr, false, refused) == Some(sr));
            let mut slot = super::FeatureSlot { refused, ..Default::default() };
            slot.install_standby(&None);
            assert!(slot.feature.is_none() && slot.refused == refused);
            slot.install_standby(&Some(std::sync::Arc::new(sr)));
            assert!(slot.feature.as_deref() == Some(&sr));
            assert!(super::standby_request(other, false, slot.refused).is_none());
        }
    }

    #[test]
    fn sr_on_8gb_requires_three_seconds_of_consecutive_rr_before_release() {
        use super::{Arc, FeatureSlot, keep_sr_room, release_idle};
        let in_flight = Arc::new(());
        let slot = Mutex::new(FeatureSlot { feature: Some(in_flight.clone()), ..Default::default() });
        let backoff = Mutex::new(SrBackoff::Armed);
        let start = Instant::now();
        let rr = |dispatch, ms| {
            release_idle(&slot, |idle| {
                idle.after_rr(dispatch, None, start + Duration::from_millis(ms), &backoff, || keep_sr_room(7 << 30, 5 << 30))
            })
        };
        assert!(!rr(1, 0));
        assert!(!rr(2, 3000)); // A pause alone is not enough.
        // Missing dispatches represent SR fallbacks or skipped evaluations.
        assert!(!rr(4, 4000));
        assert!(!rr(5, 4022));
        assert!(!rr(6, 4044));
        assert!(!rr(7, 4066));
        assert!(!rr(8, 6999));
        assert_eq!(Arc::strong_count(&in_flight), 2);
        assert!(rr(9, 7000));
        assert_eq!(Arc::strong_count(&in_flight), 1);
        assert!(!rr(10, 7016));
    }

    #[test]
    fn sr_on_12gb_stays_until_headroom_changes() {
        use super::{keep_sr_room, prewarm_room};
        let gb = 1u64 << 30;
        let (budget, used) = (101 * gb / 10, 88 * gb / 10);
        assert!(keep_sr_room(budget, used));
        assert!(!prewarm_room(budget, used));
        assert!(keep_sr_room(10 * gb, 9 * gb));
        assert!(!keep_sr_room(10 * gb - 1, 0));
        assert!(!keep_sr_room(budget, budget + 1));
        let mut idle = SrIdle::default();
        let backoff = Mutex::new(SrBackoff::Armed);
        let start = Instant::now();
        let mut queries = 0;
        for dispatch in 0..=60 {
            let now = start + Duration::from_millis(dispatch * 100);
            assert!(!idle.after_rr(dispatch + 1, None, now, &backoff, || {
                queries += 1;
                keep_sr_room(budget, used)
            }));
        }
        assert_eq!(queries, 1);
        assert!(idle.after_rr(62, None, start + Duration::from_millis(6100), &backoff, || {
            keep_sr_room(budget, budget - gb + 1)
        }));
    }

    #[test]
    fn quick_sr_recreation_disables_auto_release_across_contexts_for_the_session() {
        let start = Instant::now();
        for (delay_ms, release_again) in [(14_999, false), (15_000, true)] {
            let mut backoff = Mutex::new(SrBackoff::Armed);
            let run = |now: Instant, backoff: &Mutex<SrBackoff>| {
                let mut idle = SrIdle::default();
                (1..=4).any(|n| idle.after_rr(n, None, now + Duration::from_secs(n - 1), backoff, || false))
            };
            assert!(run(start, &backoff));
            let released = start + Duration::from_secs(3);
            backoff.get_mut().unwrap().created(released + Duration::from_millis(delay_ms));
            assert_eq!(run(released + Duration::from_secs(30), &backoff), release_again);
            if !release_again {
                backoff.get_mut().unwrap().created(released + Duration::from_secs(60));
                assert!(!run(released + Duration::from_secs(120), &backoff));
            }
        }
    }

    #[test]
    fn sr_explicit_overrides_bypass_the_budget_and_grace_period() {
        let backoff = Mutex::new(SrBackoff::Disabled);
        for (value, keep) in [
            ("1", true), (" true ", true), ("ON", true), ("Yes", true),
            ("0", false), ("False", false), ("off", false), (" no ", false),
        ] {
            let mut idle = SrIdle::default();
            let setting = super::sr_override(value);
            assert_eq!(setting, Some(keep));
            for dispatch in 1..=5 {
                assert_eq!(idle.after_rr(dispatch, setting, Instant::now(), &backoff, || panic!("unexpected query")), !keep);
            }
        }
        assert_eq!(super::sr_override(""), None);
        assert_eq!(super::sr_override("auto"), None);
    }

    #[test]
    fn sr_prewarm_respects_budget_and_available_room() {
        assert!(!super::prewarm_room(8 << 30, 1 << 30));
        assert!(!super::prewarm_room(11 << 30, 10 << 30));
        assert!(!super::prewarm_room(11 << 30, 12 << 30));
        assert!(super::prewarm_room(11 << 30, 9 << 30));
    }

    #[test]
    fn sanitize_pre_exposure_guards_non_finite_and_non_positive() {
        assert_eq!(sanitize_pre_exposure(0.0), 1.0);
        assert_eq!(sanitize_pre_exposure(-0.0), 1.0);
        assert_eq!(sanitize_pre_exposure(-2.5), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::NAN), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::INFINITY), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::NEG_INFINITY), 1.0);
        assert_eq!(sanitize_pre_exposure(f32::MIN_POSITIVE), f32::MIN_POSITIVE);
        assert_eq!(sanitize_pre_exposure(0.25), 0.25);
        assert_eq!(sanitize_pre_exposure(4.0), 4.0);
    }

    /// Each mode's render width on the title's grid, at the common output
    /// widths, gives that mode's perf-quality value.
    #[test]
    fn perf_quality_by_mode_on_the_grid() {
        let modes = [(1.0, 5), (0.77, 2), (2.0 / 3.0, 2), (0.58, 1), (0.5, 0), (1.0 / 3.0, 3)];
        for output in [1280, 1920, 2560, 3440, 3840] {
            for (scale, expected) in modes {
                let lines = (f64::from(output) * scale / 16.0 + 0.5).floor() as i32;
                let width = lines.min(output / 16).max(1) * 16;
                assert_eq!(perf_quality(width as f32 / output as f32), expected, "{output} at {scale}");
            }
        }
    }
}

/// Native CheekyFoveated DLSS D3D12 compute pass:
/// 1. `CS_Periph`: highlight-limited bilinear upscale of `color` into the peripheral border of `out`.
/// 2. NGX DLSS runs exclusively on the sharp centered subrect (`fov_ren` -> `fov_out`).
/// 3. `CS_Feather`: smooth up to 24 px seam feather inside the subrect boundary.
mod foveated {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::s;

    const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=14, b0), DescriptorTable(SRV(t0), UAV(u0)), StaticSampler(s0, filter=FILTER_MIN_MAG_LINEAR_MIP_POINT, addressU=TEXTURE_ADDRESS_CLAMP, addressV=TEXTURE_ADDRESS_CLAMP, addressW=TEXTURE_ADDRESS_CLAMP)"

cbuffer PC : register(b0) {
    uint out_w;
    uint out_h;
    uint ren_w;
    uint ren_h;
    uint tex_w;
    uint tex_h;
    uint sub_x0;
    uint sub_y0;
    uint sub_w;
    uint sub_h;
    uint feather;
    uint _pad;
    float jitter_x;
    float jitter_y;
};

Texture2D<float4> src_color : register(t0);
RWTexture2D<float4> dst_out : register(u0);
SamplerState lin_clamp      : register(s0);

float2 render_pixel(uint2 p) {
    // Compensate for TAA subpixel render jitter so the peripheral region stays rock-steady
    // instead of shimmering at 30-60 Hz!
    float2 ren_px = ((float2(p) + 0.5) / float2((float)out_w, (float)out_h)) * float2((float)ren_w, (float)ren_h);
    ren_px = clamp(ren_px - float2(jitter_x, jitter_y), float2(0.5, 0.5), float2((float)ren_w - 0.5, (float)ren_h - 0.5));
    return ren_px;
}

float brightness(float3 c) {
    return max(0.0, dot(c,float3(0.2126,0.7152,0.0722)));
}

float nearby(float2 p) {
    // Never sample unrendered allocation padding, including at gaze limits.
    float2 uv=clamp(p,0.5,float2(ren_w,ren_h)-0.5)/float2(tex_w,tex_h);
    return brightness(src_color.SampleLevel(lin_clamp,uv,0).rgb);
}

float4 peripheral(uint2 id) {
    float2 p=render_pixel(id);
    float2 inv_tex=1.0/float2(tex_w,tex_h);
    float2 hi=float2(ren_w,ren_h)-0.5;
    // Fast Karis-weighted 5-tap spatial anti-aliasing prefilter (zero extra VRAM):
    // suppresses high-frequency sub-pixel foliage/wire/specular shimmer outside the
    // Cheeky fovea box without needing a second NGX DLAA neural network.
    float4 c0=src_color.SampleLevel(lin_clamp,p*inv_tex,0);
    float4 c1=src_color.SampleLevel(lin_clamp,clamp(p+float2(-0.75,-0.75),0.5,hi)*inv_tex,0);
    float4 c2=src_color.SampleLevel(lin_clamp,clamp(p+float2( 0.75,-0.75),0.5,hi)*inv_tex,0);
    float4 c3=src_color.SampleLevel(lin_clamp,clamp(p+float2(-0.75, 0.75),0.5,hi)*inv_tex,0);
    float4 c4=src_color.SampleLevel(lin_clamp,clamp(p+float2( 0.75, 0.75),0.5,hi)*inv_tex,0);
    float w0=2.0/(1.0+brightness(c0.rgb));
    float w1=1.0/(1.0+brightness(c1.rgb));
    float w2=1.0/(1.0+brightness(c2.rgb));
    float w3=1.0/(1.0+brightness(c3.rgb));
    float w4=1.0/(1.0+brightness(c4.rgb));
    float4 c=(c0*w0+c1*w1+c2*w2+c3*w3+c4*w4)/max(w0+w1+w2+w3+w4,1e-5);
    float y=brightness(c.rgb);
    // Look beyond even a 4x4 coarse shading block. Supporting samples
    // on opposite sides keep extended highlights and thin lines intact.
    // Early exits avoid diagonal fetches in flat regions.
    const float r=2.5;
    float floorY=0.015;
    [branch] if(y>floorY) {
        float support=min(nearby(p+float2(r,0)),nearby(p-float2(r,0)));
        support=max(support,min(nearby(p+float2(0,r)),nearby(p-float2(0,r))));
        [branch] if(y>2.0*support+floorY) {
            support=max(support,min(nearby(p+float2(r,r)),nearby(p-float2(r,r))));
            support=max(support,min(nearby(p+float2(r,-r)),nearby(p-float2(r,-r))));
            // Preserve hue and alpha. Compress only excess peak energy.
            float limit=2.0*support+floorY;
            float excess=max(0.0,y-limit);
            c.rgb*=min(1.0,(limit+excess/(1.0+excess/(0.5*limit)))/y);
        }
    }
    return c;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void CS_Periph(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= out_w || tid.y >= out_h)
        return;
    if (tid.x >= sub_x0 && tid.x < sub_x0 + sub_w && tid.y >= sub_y0 && tid.y < sub_y0 + sub_h)
        return;
    dst_out[tid.xy] = peripheral(tid.xy);
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void CS_Feather(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= sub_w || tid.y >= sub_h || feather == 0u)
        return;
    uint dx = min(tid.x, sub_w - 1u - tid.x);
    uint dy = min(tid.y, sub_h - 1u - tid.y);
    uint d = min(dx, dy);
    if (d >= feather)
        return;
    uint2 op = uint2(sub_x0 + tid.x, sub_y0 + tid.y);
    float t = smoothstep(0.0, 1.0, ((float)d + 0.5) / (float)feather);
    float4 periph = peripheral(op);
    float4 dlss = dst_out[op];
    dst_out[op] = lerp(periph, dlss, t);
}
"#;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Constants {
        out_w: u32,
        out_h: u32,
        ren_w: u32,
        ren_h: u32,
        tex_w: u32,
        tex_h: u32,
        sub_x0: u32,
        sub_y0: u32,
        sub_w: u32,
        sub_h: u32,
        feather: u32,
        _pad: u32,
        jitter_x: f32,
        jitter_y: f32,
    }

    #[derive(Clone, Copy)]
    pub(super) struct FoveatedRect {
        pub(super) render: [u32; 2],
        pub(super) upscale: [u32; 2],
        pub(super) fov_ren: [u32; 2],
        pub(super) fov_out: [u32; 2],
        pub(super) ren_base: [u32; 2],
        pub(super) out_base: [u32; 2],
        pub(super) feather: u32,
    }

    /// Lock-free gaze anchor for CheekyFoveated DLSS hysteresis (`u32::to_bits(u) << 32 | v`).
    /// Keeps the DLSS subrect locked in place while gaze stays inside the central deadzone so
    /// natural eye-tracker jitter and micro-saccades don't trigger `sr_reset = true` and wipe
    /// DLSS temporal anti-aliasing every few frames.
    static GAZE_ANCHOR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

    fn stabilize_gaze_with(anchor: &std::sync::atomic::AtomicU64, raw: [f32; 2], pct: u32) -> [f32; 2] {
        use std::sync::atomic::Ordering;
        let gu = raw[0].clamp(0.0, 1.0);
        let gv = raw[1].clamp(0.0, 1.0);
        let pack = |u: f32, v: f32| -> u64 { ((u.to_bits() as u64) << 32) | (v.to_bits() as u64) };
        let prev = anchor.load(Ordering::Relaxed);
        if prev == u64::MAX {
            anchor.store(pack(gu, gv), Ordering::Relaxed);
            return [gu, gv];
        }
        let au = f32::from_bits((prev >> 32) as u32);
        let av = f32::from_bits(prev as u32);
        // Deadzone is ±28% of the fovea box width/height around its center (56% inner safe box),
        // leaving ~22% sharp margin on each side before the feather edge.
        let deadzone = (pct.clamp(20, 90) as f32 / 100.0) * 0.28;
        if (gu - au).abs() <= deadzone && (gv - av).abs() <= deadzone {
            [au, av]
        } else {
            anchor.store(pack(gu, gv), Ordering::Relaxed);
            [gu, gv]
        }
    }

    impl FoveatedRect {
        pub(super) fn compute(render: [u32; 2], upscale: [u32; 2], pct: u32, gaze_uv: [f32; 2]) -> Option<Self> {
            if pct >= 95 || render[0] < 320 || render[1] < 240 || upscale[0] < 320 || upscale[1] < 240 {
                GAZE_ANCHOR.store(u64::MAX, std::sync::atomic::Ordering::Relaxed);
                return None;
            }
            let stable = stabilize_gaze_with(&GAZE_ANCHOR, gaze_uv, pct);
            Self::compute_at(render, upscale, pct, stable)
        }

        fn compute_at(render: [u32; 2], upscale: [u32; 2], pct: u32, gaze_uv: [f32; 2]) -> Option<Self> {
            if pct >= 95 || render[0] < 320 || render[1] < 240 || upscale[0] < 320 || upscale[1] < 240 {
                return None;
            }
            let p = pct.clamp(20, 90) as f64 / 100.0;
            let fov_out_w = (((upscale[0] as f64 * p).round() as u32) & !1).clamp(256, upscale[0]);
            let fov_out_h = (((upscale[1] as f64 * p).round() as u32) & !1).clamp(256, upscale[1]);
            let fov_ren_w = (((render[0] as f64 * fov_out_w as f64 / upscale[0] as f64).round() as u32) & !1).clamp(128, render[0]);
            let fov_ren_h = (((render[1] as f64 * fov_out_h as f64 / upscale[1] as f64).round() as u32) & !1).clamp(128, render[1]);
            let max_ox = upscale[0].saturating_sub(fov_out_w);
            let max_oy = upscale[1].saturating_sub(fov_out_h);
            let max_rx = render[0].saturating_sub(fov_ren_w);
            let max_ry = render[1].saturating_sub(fov_ren_h);
            let gu = gaze_uv[0].clamp(0.0, 1.0) as f64;
            let gv = gaze_uv[1].clamp(0.0, 1.0) as f64;
            let out_x0 = (((gu * upscale[0] as f64 - fov_out_w as f64 * 0.5).clamp(0.0, max_ox as f64).round() as u32) & !1).min(max_ox);
            let out_y0 = (((gv * upscale[1] as f64 - fov_out_h as f64 * 0.5).clamp(0.0, max_oy as f64).round() as u32) & !1).min(max_oy);
            let ren_x0 = ((((out_x0 as f64 * render[0] as f64 / upscale[0] as f64).round() as u32) & !1)).min(max_rx);
            let ren_y0 = ((((out_y0 as f64 * render[1] as f64 / upscale[1] as f64).round() as u32) & !1)).min(max_ry);
            let feather = 24u32.min(fov_out_w / 10).min(fov_out_h / 10);
            Some(Self {
                render,
                upscale,
                fov_ren: [fov_ren_w, fov_ren_h],
                fov_out: [fov_out_w, fov_out_h],
                ren_base: [ren_x0, ren_y0],
                out_base: [out_x0, out_y0],
                feather,
            })
        }
    }

    const TABLES: u32 = 64;
    const TABLE_SLOTS: u32 = 2;

    struct Pass {
        root: ID3D12RootSignature,
        pso_periph: ID3D12PipelineState,
        pso_feather: ID3D12PipelineState,
        heap: ID3D12DescriptorHeap,
        cpu: usize,
        gpu: u64,
        step: u32,
        next: AtomicU32,
    }

    unsafe impl Send for Pass {}
    unsafe impl Sync for Pass {}

    static PASS: OnceLock<Option<Pass>> = OnceLock::new();

    fn typed_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
        match fmt {
            DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
            other => other,
        }
    }

    fn get_pass() -> Option<&'static Pass> {
        PASS.get_or_init(|| {
            let host = crate::host::host()?;
            let device = &host.device;
            let periph_bc = crate::host::compile(SOURCE, s!("CS_Periph"), s!("cs_5_1")).ok()?;
            let feather_bc = crate::host::compile(SOURCE, s!("CS_Feather"), s!("cs_5_1")).ok()?;
            let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &periph_bc) }.ok()?;
            let make_pso = |bc: &[u8]| -> Option<ID3D12PipelineState> {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bc.as_ptr().cast(), BytecodeLength: bc.len() },
                    ..Default::default()
                };
                let pso = unsafe { device.CreateComputePipelineState(&desc) }.ok();
                unsafe { std::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
                pso
            };
            let pso_periph = make_pso(&periph_bc)?;
            let pso_feather = make_pso(&feather_bc)?;
            let heap: ID3D12DescriptorHeap = unsafe {
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: TABLES * TABLE_SLOTS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
            }
            .ok()?;
            let (cpu, gpu, step) = unsafe {
                (
                    heap.GetCPUDescriptorHandleForHeapStart().ptr,
                    heap.GetGPUDescriptorHandleForHeapStart().ptr,
                    device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                )
            };
            Some(Pass { root, pso_periph, pso_feather, heap, cpu, gpu, step, next: AtomicU32::new(0) })
        })
        .as_ref()
    }

    fn uav_barrier(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                }),
            },
        }
    }

    fn bind_and_dispatch(
        list: &ID3D12GraphicsCommandList,
        color: &ID3D12Resource,
        out: &ID3D12Resource,
        r: FoveatedRect,
        jitter: [f32; 2],
        feather_stage: bool,
    ) -> bool {
        let Some(pass) = get_pass() else { return false };
        let Some(host) = crate::host::host() else { return false };
        let cdesc = unsafe { color.GetDesc() };
        let odesc = unsafe { out.GetDesc() };
        let idx = pass.next.fetch_add(1, Relaxed) % TABLES;
        let off = (idx * TABLE_SLOTS) as usize * pass.step as usize;
        let cpu0 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + off };
        let cpu1 = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + off + pass.step as usize };
        let gpu0 = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + off as u64 };
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: typed_format(cdesc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: typed_format(odesc.Format),
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        let pc = Constants {
            out_w: r.upscale[0],
            out_h: r.upscale[1],
            ren_w: r.render[0],
            ren_h: r.render[1],
            tex_w: (cdesc.Width as u32).max(1),
            tex_h: cdesc.Height.max(1),
            sub_x0: r.out_base[0],
            sub_y0: r.out_base[1],
            sub_w: r.fov_out[0],
            sub_h: r.fov_out[1],
            feather: r.feather,
            _pad: 0,
            jitter_x: if jitter[0].is_finite() { jitter[0] } else { 0.0 },
            jitter_y: if jitter[1].is_finite() { jitter[1] } else { 0.0 },
        };
        unsafe {
            host.device.CreateShaderResourceView(color, Some(&srv), cpu0);
            host.device.CreateUnorderedAccessView(out, None, Some(&uav), cpu1);
            list.SetDescriptorHeaps(&[Some(pass.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, 14, std::ptr::from_ref(&pc).cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu0);
            if feather_stage {
                let pre = uav_barrier(out);
                list.ResourceBarrier(&[pre]);
                list.SetPipelineState(&pass.pso_feather);
                list.Dispatch(r.fov_out[0].div_ceil(8), r.fov_out[1].div_ceil(8), 1);
            } else {
                static LOGGED_PERIPH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !LOGGED_PERIPH.swap(true, Relaxed) {
                    crate::vr::log_msg(&format!(
                        "vr: Cheeky CS_Periph highlight filter active (color_fmt={}, out_fmt={}, ren={}x{}, out={}x{}, sub=[{},{} {}x{}])",
                        cdesc.Format.0, odesc.Format.0, r.render[0], r.render[1], r.upscale[0], r.upscale[1],
                        r.out_base[0], r.out_base[1], r.fov_out[0], r.fov_out[1]
                    ));
                }
                list.SetPipelineState(&pass.pso_periph);
                list.Dispatch(r.upscale[0].div_ceil(8), r.upscale[1].div_ceil(8), 1);
            }
            let b = uav_barrier(out);
            list.ResourceBarrier(&[b]);
        }
        true
    }

    pub(super) fn run_periph(list: &ID3D12GraphicsCommandList, color: &ID3D12Resource, out: &ID3D12Resource, r: FoveatedRect, jitter: [f32; 2]) -> bool {
        bind_and_dispatch(list, color, out, r, jitter, false)
    }

    pub(super) fn run_feather(list: &ID3D12GraphicsCommandList, color: &ID3D12Resource, out: &ID3D12Resource, r: FoveatedRect, jitter: [f32; 2]) {
        let _ = bind_and_dispatch(list, color, out, r, jitter, true);
    }

    const DS_SOURCE: &str = r#"
#define DS_RS "RootConstants(num32BitConstants=5, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=3))"

cbuffer DownsamplePC : register(b0) {
    uint dst_w;
    uint dst_h;
    uint ren_w;
    uint ren_h;
    uint depth_inv;
};

Texture2D<float4> ds_color : register(t0);
Texture2D<float>  ds_depth : register(t1);
Texture2D<float4> ds_mv    : register(t2);
RWTexture2D<float4> out_color : register(u0);
RWTexture2D<float>  out_depth : register(u1);
RWTexture2D<float2> out_mv    : register(u2);

[RootSignature(DS_RS)]
[numthreads(8, 8, 1)]
void CS_Downsample(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= dst_w || tid.y >= dst_h)
        return;
    uint bx = (uint)floor(((float)tid.x * (float)ren_w) / (float)dst_w);
    uint by = (uint)floor(((float)tid.y * (float)ren_h) / (float)dst_h);
    int2 hi = int2((int)ren_w - 1, (int)ren_h - 1);
    float4 csum = 0.0;
    float best_z = (depth_inv != 0u) ? -1.0 : 2.0;
    float2 best_mv = 0.0;
    [unroll]
    for (int dy = 0; dy < 2; ++dy) {
        [unroll]
        for (int dx = 0; dx < 2; ++dx) {
            int2 p = clamp(int2((int)bx + dx, (int)by + dy), int2(0, 0), hi);
            csum += ds_color.Load(int3(p, 0));
            float z = ds_depth.Load(int3(p, 0));
            bool closer = (depth_inv != 0u) ? (z > best_z) : (z < best_z);
            if (closer) {
                best_z = z;
                best_mv = ds_mv.Load(int3(p, 0)).xy;
            }
        }
    }
    out_color[tid.xy] = csum * 0.25;
    out_depth[tid.xy] = best_z;
    out_mv[tid.xy] = best_mv;
}
"#;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct DownsamplePC {
        dst_w: u32,
        dst_h: u32,
        ren_w: u32,
        ren_h: u32,
        depth_inv: u32,
    }

    struct DsPass {
        root: ID3D12RootSignature,
        pso: ID3D12PipelineState,
        heap: ID3D12DescriptorHeap,
        cpu: usize,
        gpu: u64,
        step: u32,
        next: AtomicU32,
    }

    unsafe impl Send for DsPass {}
    unsafe impl Sync for DsPass {}

    static DS_PASS: OnceLock<Option<DsPass>> = OnceLock::new();

    fn get_ds_pass() -> Option<&'static DsPass> {
        DS_PASS
            .get_or_init(|| {
                let host = crate::host::host()?;
                let device = &host.device;
                let bc = crate::host::compile(DS_SOURCE, s!("CS_Downsample"), s!("cs_5_1")).ok()?;
                let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &bc) }.ok()?;
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bc.as_ptr().cast(), BytecodeLength: bc.len() },
                    ..Default::default()
                };
                let pso = unsafe { device.CreateComputePipelineState(&desc) }.ok();
                unsafe { std::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
                let pso = pso?;
                let heap: ID3D12DescriptorHeap = unsafe {
                    device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: TABLES * 6,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                }
                .ok()?;
                let (cpu, gpu, step) = unsafe {
                    (
                        heap.GetCPUDescriptorHandleForHeapStart().ptr,
                        heap.GetGPUDescriptorHandleForHeapStart().ptr,
                        device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                    )
                };
                Some(DsPass { root, pso, heap, cpu, gpu, step, next: AtomicU32::new(0) })
            })
            .as_ref()
    }

    #[derive(Clone)]
    pub(super) struct PeriphBuffers {
        size: [u32; 2],
        color_fmt: DXGI_FORMAT,
        out_fmt: DXGI_FORMAT,
        pub(super) color_ds: ID3D12Resource,
        pub(super) depth_ds: ID3D12Resource,
        pub(super) mv_ds: ID3D12Resource,
        pub(super) out_dlaa: ID3D12Resource,
    }

    static DLAA_BUFS: std::sync::Mutex<Option<PeriphBuffers>> = std::sync::Mutex::new(None);

    pub(super) fn dlaa_enabled() -> bool {
        static ENV_OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
        let env = *ENV_OVERRIDE.get_or_init(|| {
            std::env::var("LARP_VR_CHEEKY_DLAA").ok().map(|v| {
                let s = v.trim();
                s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true")
            })
        });
        env.unwrap_or_else(crate::vr::cheeky_periph_dlaa)
    }

    pub(super) fn dlaa_size(render: [u32; 2]) -> Option<[u32; 2]> {
        if render[0] < 320 || render[1] < 240 {
            return None;
        }
        let w = ((render[0] / 2) & !1).max(160);
        let h = ((render[1] / 2) & !1).max(120);
        Some([w, h])
    }

    pub(super) fn release_dlaa_buffers() {
        if let Ok(mut g) = DLAA_BUFS.lock() {
            *g = None;
        }
    }

    fn typed_depth_srv(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
        match fmt {
            DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_D16_UNORM => DXGI_FORMAT_R16_UNORM,
            other => other,
        }
    }

    fn make_uav_tex(device: &ID3D12Device, size: [u32; 2], fmt: DXGI_FORMAT) -> Option<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    None,
                    &mut res,
                )
                .ok()?;
        }
        res
    }

    fn ensure_dlaa_buffers(device: &ID3D12Device, size: [u32; 2], color_fmt: DXGI_FORMAT, out_fmt: DXGI_FORMAT) -> Option<PeriphBuffers> {
        let mut guard = DLAA_BUFS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref b) = *guard
            && b.size == size
            && b.color_fmt == color_fmt
            && b.out_fmt == out_fmt
        {
            return Some(b.clone());
        }
        let bufs = PeriphBuffers {
            size,
            color_fmt,
            out_fmt,
            color_ds: make_uav_tex(device, size, color_fmt)?,
            depth_ds: make_uav_tex(device, size, DXGI_FORMAT_R32_FLOAT)?,
            mv_ds: make_uav_tex(device, size, DXGI_FORMAT_R16G16_FLOAT)?,
            out_dlaa: make_uav_tex(device, size, out_fmt)?,
        };
        *guard = Some(bufs.clone());
        Some(bufs)
    }

    fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    pub(super) fn run_downsample(
        list: &ID3D12GraphicsCommandList,
        color: &ID3D12Resource,
        depth: &ID3D12Resource,
        mv: &ID3D12Resource,
        out: &ID3D12Resource,
        render: [u32; 2],
        psize: [u32; 2],
        depth_inverted: bool,
    ) -> Option<PeriphBuffers> {
        let pass = get_ds_pass()?;
        let host = crate::host::host()?;
        let cfmt = typed_format(unsafe { color.GetDesc() }.Format);
        let dfmt = typed_depth_srv(unsafe { depth.GetDesc() }.Format);
        let mfmt = typed_format(unsafe { mv.GetDesc() }.Format);
        let ofmt = typed_format(unsafe { out.GetDesc() }.Format);
        let bufs = ensure_dlaa_buffers(&host.device, psize, cfmt, ofmt)?;
        let idx = pass.next.fetch_add(1, Relaxed) % TABLES;
        let base_off = (idx * 6) as usize * pass.step as usize;
        let cpu = |slot: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + base_off + slot * pass.step as usize };
        let gpu0 = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + base_off as u64 };
        let mk_srv = |fmt: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        let mk_uav = |fmt: DXGI_FORMAT| D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: fmt,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        let pc = DownsamplePC {
            dst_w: psize[0],
            dst_h: psize[1],
            ren_w: render[0],
            ren_h: render[1],
            depth_inv: u32::from(depth_inverted),
        };
        unsafe {
            host.device.CreateShaderResourceView(color, Some(&mk_srv(cfmt)), cpu(0));
            host.device.CreateShaderResourceView(depth, Some(&mk_srv(dfmt)), cpu(1));
            host.device.CreateShaderResourceView(mv, Some(&mk_srv(mfmt)), cpu(2));
            host.device.CreateUnorderedAccessView(&bufs.color_ds, None, Some(&mk_uav(cfmt)), cpu(3));
            host.device.CreateUnorderedAccessView(&bufs.depth_ds, None, Some(&mk_uav(DXGI_FORMAT_R32_FLOAT)), cpu(4));
            host.device.CreateUnorderedAccessView(&bufs.mv_ds, None, Some(&mk_uav(DXGI_FORMAT_R16G16_FLOAT)), cpu(5));
            list.SetDescriptorHeaps(&[Some(pass.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, 5, std::ptr::from_ref(&pc).cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu0);
            list.SetPipelineState(&pass.pso);
            list.Dispatch(psize[0].div_ceil(8), psize[1].div_ceil(8), 1);
        }
        Some(bufs)
    }

    fn emit_transitions(list: &ID3D12GraphicsCommandList, mut barriers: Vec<D3D12_RESOURCE_BARRIER>) {
        unsafe {
            list.ResourceBarrier(&barriers);
            for b in &mut barriers {
                let t = &mut *b.Anonymous.Transition;
                std::mem::ManuallyDrop::drop(&mut t.pResource);
                std::mem::ManuallyDrop::drop(&mut b.Anonymous.Transition);
            }
        }
    }

    pub(super) fn transition_for_dlaa(list: &ID3D12GraphicsCommandList, bufs: &PeriphBuffers) {
        emit_transitions(
            list,
            vec![
                transition(&bufs.color_ds, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&bufs.depth_ds, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&bufs.mv_ds, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ],
        );
    }

    pub(super) fn transition_after_dlaa(list: &ID3D12GraphicsCommandList, bufs: &PeriphBuffers, ok: bool) {
        let mut barriers = vec![
            transition(&bufs.color_ds, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&bufs.depth_ds, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&bufs.mv_ds, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ];
        if ok {
            barriers.push(transition(
                &bufs.out_dlaa,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ));
        }
        emit_transitions(list, barriers);
    }

    pub(super) fn restore_dlaa_output(list: &ID3D12GraphicsCommandList, out_dlaa: &ID3D12Resource) {
        emit_transitions(
            list,
            vec![transition(
                out_dlaa,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )],
        );
    }

    #[cfg(test)]
    mod hdr_test { include!("cheeky_test.rs"); }

    #[test]
    fn verify_shaders_compile() {
        let p = crate::host::compile(SOURCE, s!("CS_Periph"), s!("cs_5_1")).expect("CS_Periph compile");
        let f = crate::host::compile(SOURCE, s!("CS_Feather"), s!("cs_5_1")).expect("CS_Feather compile");
        let d = crate::host::compile(DS_SOURCE, s!("CS_Downsample"), s!("cs_5_1")).expect("CS_Downsample compile");
        assert!(!p.is_empty() && !f.is_empty() && !d.is_empty());
    }

    #[test]
    fn gaze_hysteresis_holds_subrect_still_across_jitter_and_snaps_on_saccade() {
        let anchor = std::sync::atomic::AtomicU64::new(u64::MAX);
        let g0 = stabilize_gaze_with(&anchor, [0.50, 0.50], 35);
        assert_eq!(g0, [0.50, 0.50]);
        let r0 = FoveatedRect::compute_at([2048, 1904], [3072, 2848], 35, g0).unwrap();
        // Micro-saccades / eye-tracker jitter within ±9.8% UV must not move the subrect.
        for jitter in [[0.54, 0.48], [0.43, 0.57], [0.58, 0.42], [0.49, 0.51]] {
            let g = stabilize_gaze_with(&anchor, jitter, 35);
            let r = FoveatedRect::compute_at([2048, 1904], [3072, 2848], 35, g).unwrap();
            assert_eq!(r.ren_base, r0.ren_base);
            assert_eq!(r.out_base, r0.out_base);
        }
        // A real saccade outside the deadzone re-centers on the new gaze point and locks there.
        let g1 = stabilize_gaze_with(&anchor, [0.72, 0.50], 35);
        assert_eq!(g1, [0.72, 0.50]);
        let r1 = FoveatedRect::compute_at([2048, 1904], [3072, 2848], 35, g1).unwrap();
        assert_ne!(r1.ren_base, r0.ren_base);
        let g2 = stabilize_gaze_with(&anchor, [0.76, 0.54], 35);
        assert_eq!(g2, [0.72, 0.50]);
    }
}

/// Runs post-tonemap, HUDless **DLSS-NR (DLSS 5 Neural Rendering — NGX Feature 18)** on `shown`
/// (display-referred sRGB/SDR scene buffer before UI compositing and before DLSS-FG / VR submit).
/// Returns `true` if GPU work was recorded onto `list`.
pub(crate) fn evaluate_dlss_nr(
    list: &crate::host::HostList,
    shown: &crate::resource::HostTexture,
    size: [u32; 2],
) -> bool {
    let nr_mode = if crate::vr::active() { crate::vr::dlss_nr_mode() } else { 0 };
    if nr_mode == 0 {
        neural_rendering::release_resources();
        return false;
    }
    let Some(ngx) = NGX.get() else {
        return false;
    };
    let Some(inputs) = crate::dlssfg::peek_nr_inputs() else {
        return false;
    };
    let fov_pct = crate::vr::active_foveated_dlss_pct();
    let (gaze_uv, _) = crate::vr::eye_gaze_uv();
    let fov_rect = foveated::FoveatedRect::compute(inputs.render, size, fov_pct, gaze_uv);
    neural_rendering::try_evaluate(ngx, list, shown, &inputs, size, fov_rect, nr_mode)
}

/// Returns `true` if DLSS-NR currently holds a live NGX feature or scratch textures.
pub(crate) fn dlss_nr_loaded() -> bool {
    neural_rendering::is_loaded()
}

/// Frees DLSS-NR feature weights and scratch textures when DLSS-NR is turned off.
/// Caller must drain the graphics queue (`settle_now`) first so `ngx.release` never frees
/// weight buffers while an in-flight command list is still evaluating DLSS-NR.
pub(crate) fn release_dlss_nr() {
    neural_rendering::release_resources();
}

/// Experimental Foveated **DLSS-NR (DLSS 5 Neural Rendering — NGX Feature 18)** pass.
///
/// Runs NVIDIA's `nvngx_dlssnr.dll` (NGX Feature ID `18`) on the post-tonemap, display-referred
/// HUDless scene buffer (`shown.texture`), strictly on the eye-tracked foveal subrect when
/// CheekyFoveated DLSS is active (or full output if Cheeky is Off). Gracefully no-ops if
/// `nvngx_dlssnr.dll` is not installed in `dlss\` or the NVIDIA driver.
mod neural_rendering {
    use super::{Map, Ngx, Params, lock, succeeded};
    use crate::host::HostList;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Mutex};
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BOX, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
        D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES,
        D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_TEXTURE_COPY_LOCATION,
        D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, ID3D12Resource,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    };
    use windows::core::Interface;

    const NGX_FEATURE_NEURAL_RENDERING: i32 = 18;

    struct NrFeature {
        handle: usize,
        params: usize,
        size: [u32; 2],
        style: u32,
        last_subrect_base: AtomicU64,
    }

    impl Drop for NrFeature {
        fn drop(&mut self) {
            if let Some(ngx) = super::NGX.get() {
                let _held = lock();
                // SAFETY: handles created by `ngx.create` / `ngx.allocate`.
                unsafe {
                    let _ = (ngx.release)(self.handle as *mut c_void);
                    let _ = (ngx.destroy)(self.params as *mut Params);
                }
            }
        }
    }

    struct State {
        feature: Option<Arc<NrFeature>>,
        refused: Option<[u32; 2]>,
        /// `(nr_in, nr_out, full_dims, uav_fmt_raw)`
        buffers: Option<(ID3D12Resource, ID3D12Resource, [u32; 2], i32)>,
        logged_unavailable: bool,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        feature: None,
        refused: None,
        buffers: None,
        logged_unavailable: false,
    });

    pub(super) fn is_loaded() -> bool {
        let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        st.feature.is_some() || st.buffers.is_some()
    }

    pub(super) fn release_resources() {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.feature.is_some() || st.buffers.is_some() {
            st.feature = None;
            st.buffers = None;
            st.refused = None;
            crate::vr::log_msg("vr: Post-tonemap DLSS-NR released (VRAM freed)");
        }
    }

    fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    fn subresource_loc(res: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
        D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        }
    }

    fn uav_compatible_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
        if fmt == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB {
            DXGI_FORMAT_R8G8B8A8_UNORM
        } else if fmt == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB {
            DXGI_FORMAT_B8G8R8A8_UNORM
        } else {
            fmt
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_evaluate(
        ngx: &Ngx,
        list: &HostList,
        shown: &crate::resource::HostTexture,
        inputs: &crate::dlssfg::VrNrInputs,
        size: [u32; 2],
        fov_rect: Option<super::foveated::FoveatedRect>,
        nr_mode: u32,
    ) -> bool {
        let (sub_base, sub_size, depth_base, depth_size) = match fov_rect {
            Some(r) => (r.out_base, r.fov_out, r.ren_base, r.fov_ren),
            None => ([0, 0], size, [0, 0], inputs.render),
        };
        let (mv_base, mv_size) = if inputs.vectors_size == size {
            (sub_base, sub_size)
        } else {
            (depth_base, depth_size)
        };
        let intensity = match nr_mode {
            1 => 0.5f32,
            2 => 1.0f32,
            _ => 1.5f32,
        };
        let style = crate::vr::dlss_nr_style().min(2);
        let raw = list.list.as_raw();
        let odesc = unsafe { shown.texture.GetDesc() };
        let full_dims = [odesc.Width as u32, odesc.Height];
        let uav_fmt = uav_compatible_format(odesc.Format);
        let fmt_raw = uav_fmt.0;

        let (feature, nr_in, nr_out) = {
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let need_create = !st.feature.as_ref().is_some_and(|f| f.size == sub_size && f.style == style)
                && st.refused != Some(sub_size);
            let old_feat = if need_create { st.feature.take() } else { None };
            let existing = if need_create { None } else { st.feature.clone() };
            drop(st);
            // Release old DLSS-NR feature weights outside STATE lock BEFORE allocating new ones.
            drop(old_feat);
            let made_opt = if need_create {
                let made = {
                    let _held = lock();
                    let mut params = std::ptr::null_mut();
                    let r0 = unsafe { (ngx.allocate)(&mut params) };
                    if !succeeded(r0) || params.is_null() {
                        Err(r0)
                    } else {
                        let map = Map { params, layout: ngx.layout };
                        map.set_u32(c"CreationNodeMask", 1);
                        map.set_u32(c"VisibilityNodeMask", 1);
                        map.set_u32(c"Width", sub_size[0]);
                        map.set_u32(c"Height", sub_size[1]);
                        map.set_u32(c"OutWidth", sub_size[0]);
                        map.set_u32(c"OutHeight", sub_size[1]);
                        map.set_u32(c"DLSSNR.Width", sub_size[0]);
                        map.set_u32(c"DLSSNR.Height", sub_size[1]);
                        map.set_u32(c"DLSSNR.Enabled", 1);
                        map.set_f32(c"DLSSNR.ScalingRatio", 1.0);
                        map.set_u32(c"DLSSNR.UseAutoMask", 1);
                        map.set_u32(c"DLSSNR.Style", style);
                        map.set_f32(c"DLSSNR.LocalToneStrength", 0.0);
                        map.set_i32(c"FreeMemOnReleaseFeature", 1);
                        let mut handle = std::ptr::null_mut();
                        let r1 = unsafe { (ngx.create)(raw, NGX_FEATURE_NEURAL_RENDERING, params, &mut handle) };
                        if succeeded(r1) && !handle.is_null() {
                            Ok(Arc::new(NrFeature {
                                handle: handle as usize,
                                params: params as usize,
                                size: sub_size,
                                style,
                                last_subrect_base: AtomicU64::new(u64::MAX),
                            }))
                        } else {
                            unsafe { (ngx.destroy)(params) };
                            Err(r1)
                        }
                    }
                };
                Some(made)
            } else {
                None
            };
            let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let feat = if let Some(made) = made_opt {
                match made {
                    Ok(f) => {
                        st.refused = None;
                        st.feature = Some(f.clone());
                        let style_ch = match style { 1 => 'B', 2 => 'C', _ => 'A' };
                        crate::vr::log_msg(&format!(
                            "vr: Post-tonemap DLSS-NR (Feature 18) active ({}x{}, fmt={}, intensity={intensity:.1}, style={style_ch})",
                            sub_size[0], sub_size[1], fmt_raw
                        ));
                        Some(f)
                    }
                    Err(code) => {
                        st.refused = Some(sub_size);
                        st.feature = None;
                        if !st.logged_unavailable {
                            st.logged_unavailable = true;
                            crate::vr::log_msg(&format!(
                                "vr: Post-tonemap DLSS-NR (Feature 18) unavailable (code={code:#x}; drop nvngx_dlssnr.dll into dlss\\ or update NVIDIA driver)"
                            ));
                        }
                        None
                    }
                }
            } else {
                existing
            };
            let Some(feat) = feat else { return false };
            let need_new = st.buffers.as_ref().is_none_or(|(_, _, d, f)| *d != full_dims || *f != fmt_raw);
            if need_new {
                if let Some(host) = crate::host::host() {
                    let mut desc = odesc;
                    desc.Format = uav_fmt;
                    desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                    let mut tex_in: Option<ID3D12Resource> = None;
                    let mut tex_out: Option<ID3D12Resource> = None;
                    let ok_in = unsafe {
                        host.device.CreateCommittedResource(
                            &heap,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                            None,
                            &mut tex_in,
                        )
                    };
                    let ok_out = unsafe {
                        host.device.CreateCommittedResource(
                            &heap,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                            None,
                            &mut tex_out,
                        )
                    };
                    st.buffers = match (ok_in, ok_out, tex_in, tex_out) {
                        (Ok(()), Ok(()), Some(i), Some(o)) => Some((i, o, full_dims, fmt_raw)),
                        _ => None,
                    };
                }
            }
            let Some((tin, tout, _, _)) = st.buffers.as_ref() else { return false };
            (feat, tin.clone(), tout.clone())
        };

        let packed_base = (u64::from(sub_base[0]) << 32) | u64::from(sub_base[1]);
        let prev_base = feature.last_subrect_base.swap(packed_base, Relaxed);
        let subrect_moved = prev_base != u64::MAX && prev_base != packed_base;
        let nr_reset = inputs.reset || subrect_moved;

        let (to_src, from_src) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
        let (to_dst, from_dst) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_DEST);

        let eval_ok = unsafe {
            crate::barriers::record_textures(&list.list, &to_src);
            list.list.ResourceBarrier(&[
                transition(&nr_in, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.list.CopyResource(&nr_in, &shown.texture);
            list.list.ResourceBarrier(&[
                transition(&nr_in, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            crate::barriers::record_textures(&list.list, &from_src);

            let res = {
                let _held = lock();
                let map = Map { params: feature.params as *mut Params, layout: ngx.layout };
                map.set_resource(c"DLSSNR.Color", nr_in.as_raw());
                map.set_resource(c"DLSSNR.Output", nr_out.as_raw());
                map.set_resource(c"DLSSNR.Depth", inputs.depth.as_raw());
                map.set_resource(c"DLSSNR.MVec", inputs.vectors.as_raw());
                map.set_u32(c"DLSSNR.DepthInverted", u32::from(inputs.depth_inverted));
                map.set_f32(c"DLSSNR.MVecScaleX", inputs.vectors_scale[0]);
                map.set_f32(c"DLSSNR.MVecScaleY", inputs.vectors_scale[1]);
                map.set_u32(c"DLSSNR.Enabled", 1);
                map.set_f32(c"DLSSNR.Intensity", intensity);
                map.set_u32(c"DLSSNR.Style", style);
                map.set_f32(c"DLSSNR.LocalToneStrength", 0.0);
                map.set_u32(c"DLSSNR.Reset", u32::from(nr_reset));
                map.set_u32(c"DLSSNR.ColorSubrectBaseX", sub_base[0]);
                map.set_u32(c"DLSSNR.ColorSubrectBaseY", sub_base[1]);
                map.set_u32(c"DLSSNR.ColorSubrectWidth", sub_size[0]);
                map.set_u32(c"DLSSNR.ColorSubrectHeight", sub_size[1]);
                map.set_u32(c"DLSSNR.OutputSubrectBaseX", sub_base[0]);
                map.set_u32(c"DLSSNR.OutputSubrectBaseY", sub_base[1]);
                map.set_u32(c"DLSSNR.OutputSubrectWidth", sub_size[0]);
                map.set_u32(c"DLSSNR.OutputSubrectHeight", sub_size[1]);
                map.set_u32(c"DLSSNR.DepthSubrectBaseX", depth_base[0]);
                map.set_u32(c"DLSSNR.DepthSubrectBaseY", depth_base[1]);
                map.set_u32(c"DLSSNR.DepthSubrectWidth", depth_size[0]);
                map.set_u32(c"DLSSNR.DepthSubrectHeight", depth_size[1]);
                map.set_u32(c"DLSSNR.MVecSubrectBaseX", mv_base[0]);
                map.set_u32(c"DLSSNR.MVecSubrectBaseY", mv_base[1]);
                map.set_u32(c"DLSSNR.MVecSubrectWidth", mv_size[0]);
                map.set_u32(c"DLSSNR.MVecSubrectHeight", mv_size[1]);
                (ngx.evaluate)(raw, feature.handle as *const c_void, map.params, std::ptr::null())
            };

            if succeeded(res) {
                crate::barriers::record_textures(&list.list, &to_dst);
                list.list.ResourceBarrier(&[
                    transition(&nr_out, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                if sub_base == [0, 0] && sub_size == full_dims {
                    list.list.CopyResource(&shown.texture, &nr_out);
                } else {
                    let dst_loc = subresource_loc(&shown.texture);
                    let src_loc = subresource_loc(&nr_out);
                    let src_box = D3D12_BOX {
                        left: sub_base[0],
                        top: sub_base[1],
                        front: 0,
                        right: (sub_base[0] + sub_size[0]).min(full_dims[0]),
                        bottom: (sub_base[1] + sub_size[1]).min(full_dims[1]),
                        back: 1,
                    };
                    list.list.CopyTextureRegion(&dst_loc, sub_base[0], sub_base[1], 0, &src_loc, Some(&src_box));
                }
                list.list.ResourceBarrier(&[
                    transition(&nr_out, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
                crate::barriers::record_textures(&list.list, &from_dst);
                true
            } else {
                false
            }
        };

        list.hold(Box::new((feature, nr_in, nr_out, inputs.depth.clone(), inputs.vectors.clone())));
        let _ = eval_ok;
        true
    }
}

/// Per-eye Motion Vector reprojection for Synced Sequential Stereo (`LARP_VR_STEREO=synced`).
///
/// In Synced Sequential Stereo, the title alternates Pass 0 (Left eye) and Pass 1 (Right eye, `dt = 0`),
/// so its native motion vectors jump 63 mm horizontally between eyes on every frame, causing classic
/// silhouette disocclusion ghosting in single-history DLSS-SR.
///
/// This module enables independent per-eye DLSS-SR histories (`ctx.features[0]` for Left,
/// `ctx.features[1]` for Right) by reprojecting:
/// - **Pass 0 (Left eye):** removes the `-IPD` cross-eye camera jump (`Right(N-1) -> Left(N)`)
///   and replaces it with the true Left-to-Left camera motion (`Left(N-1) -> Left(N)`) while
///   preserving 100% of dynamic object / skinning motion (`mv_obj`) and caching `(mv_obj, depth)`.
/// - **Pass 1 (Right eye, `dt = 0`):** computes exact Right-to-Right static camera motion
///   (`Right(N-1) -> Right(N)`) and adds depth-verified dynamic object motion reprojected from
///   Pass 0's cache at the identical timestamp (`dt = 0`).
mod stereo_mvec {
    mod cabin;
    #[cfg(test)]
    mod recovery_gpu;
    use std::sync::{Mutex, OnceLock};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::s;

    const SOURCE: &str = r#"
#define RS "RootConstants(num32BitConstants=42, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=2))"

cbuffer PC : register(b0) {
    row_major float4x4 m_true;   // curr_eye_clip -> prev_same_eye_clip
    row_major float4x4 m_aux;    // Left: curr_L_clip -> prev_other_clip; Right: curr_R_clip -> curr_L_clip
    uint ren_w;
    uint ren_h;
    float mv_scale_x;
    float mv_scale_y;
    uint depth_inverted;
    uint alternating;
    uint history_valid;
    float recovery_limit; // reversed Z, zero disables local recovery
    float2 history_offset;
};

Texture2D<float>  src_depth : register(t0);
Texture2D<float4> prev_flow : register(t2);
Texture2D<float4> src_aux   : register(t1); // Left: game MVs; Right: pass0_cache (mv_obj_px.xy, depth_L, 1)
RWTexture2D<float2> dst_mv  : register(u0);
RWTexture2D<float4> dst_cache : register(u1); // Written on Left pass only

float2 project_uv(float4 c, float2 fallback_uv, out float out_d) {
    if (abs(c.w) < 1e-6) {
        out_d = 0.0;
        return fallback_uv;
    }
    float inv_w = 1.0 / c.w;
    float2 ndc = c.xy * inv_w;
    out_d = c.z * inv_w;
    return float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
}

// An object travelling with the camera can fail the static-world Z
// prediction even where both measured intervals follow the same surface.
// Require local support in BOTH renders before accepting that history.
// Keep the original depth test for every successful world reprojection.
bool local_support(int2 p, float z, float2 flow, float4 old, float2 size, float2 scale) {
    bool ok = false;
    if (all(p >= 0) && all(p < int2(size))) {
        float d = src_depth.Load(int3(p, 0));
        float2 mv = src_aux.Load(int3(p, 0)).xy * scale;
        float2 at = float2(p) + 0.5 + mv + history_offset;
        if (abs(d-z) <= 0.04 * z && all(abs(mv-flow) <= 1.5)
            && all(at >= 0) && all(at < size)) {
            float4 prior = prev_flow.Load(int3(int2(at), 0));
            ok = prior.w > 0.5 && abs(prior.z-old.z) <= 0.04 * old.z
                && abs(prior.z-d) <= 0.04 * d && all(abs(prior.xy-old.xy) <= 1.5);
        }
    }
    return ok;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void CS_FixLeft(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= ren_w || tid.y >= ren_h)
        return;
    uint2 p = tid.xy;
    float2 ren_sz = float2((float)ren_w, (float)ren_h);
    float2 uv = (float2(p) + 0.5) / ren_sz;
    float d = src_depth.Load(int3(p, 0));
    float4 c_curr = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);

    float d_true, d_wrong;
    float2 uv_true = project_uv(mul(c_curr, m_true), uv, d_true);
    float2 uv_wrong = project_uv(mul(c_curr, m_aux), uv, d_wrong);

    float2 mv_static_true_px = (uv_true - uv) * ren_sz;
    float2 mv_static_wrong_px = (uv_wrong - uv) * ren_sz;

    float2 mv_scale = float2(mv_scale_x, mv_scale_y);
    float2 mv_game_px = src_aux.Load(int3(p, 0)).xy * mv_scale;
    float2 mv_obj_px = mv_game_px - mv_static_wrong_px;
    // Clamp extreme outliers (e.g. NaN/inf skybox or disoccluded sentinel values)
    if (!all(isfinite(mv_obj_px)) || length(mv_obj_px) > max(ren_sz.x, ren_sz.y)) {
        mv_obj_px = float2(0.0, 0.0);
    }

    float2 mv_fixed_px = mv_static_true_px + mv_obj_px;
    if (alternating != 0) {
        // AER advances twice per eye. Compose consecutive backward flows at
        // the reprojected coordinate, including changes in object velocity.
        bool valid = all(isfinite(mv_game_px)) && all(abs(mv_game_px) < ren_sz);
        // Preserve the same N1 validity test (w > 0.5). Mark a recovered
        // N2 neighbour so Hybrid won't replace it on a silhouette.
        float cache_valid = valid ? 1.0 : 0.0;
        float2 prev = float2(p) + 0.5 + mv_game_px + history_offset;
        if (history_valid != 0 && valid && all(prev >= 0) && all(prev < ren_sz)) {
            // At a silhouette the nearest texel can belong to a different
            // surface. Pick the closest depth-compatible tap, never blend
            // opposing motion vectors across that edge.
            float tolerance = max(1e-5, 0.04 * abs(d_wrong));
            float4 old = prev_flow.Load(int3(int2(prev), 0));
            bool search = old.w < 0.5 || abs(old.z - d_wrong) > tolerance;
            if (search) {
                float best = 1.0;
                int2 base = int2(floor(prev - 0.5));
                [unroll] for (int i = 0; i < 4; ++i) {
                    int2 tap = base + int2(i & 1, i >> 1);
                    float2 delta = float2(tap) + 0.5 - prev;
                    float score = dot(delta, delta);
                    float4 candidate = prev_flow.Load(int3(tap, 0));
                    if (candidate.w > 0.5 && abs(candidate.z - d_wrong) <= tolerance && score < best) {
                        old = candidate;
                        best = score;
                    }
                }
            }
            bool matched = old.w > 0.5 && abs(old.z - d_wrong) <= tolerance;
            // A failed 2x2 search leaves the actual nearest sample in old.
            // Never replace a missing vector or bridge two different depths.
            [branch] if (!matched && d > 0 && d < recovery_limit && old.w > 0.5
                    && abs(old.z-d) <= 0.04 * d) {
                float2 end = prev - history_offset + old.xy;
                if (all(end >= 0) && all(end < ren_sz)) {
                    int2 q = int2(p);
                    bool h = local_support(q+int2(-1,0),d,mv_game_px,old,ren_sz,mv_scale)
                          || local_support(q+int2( 1,0),d,mv_game_px,old,ren_sz,mv_scale);
                    bool v = local_support(q+int2(0,-1),d,mv_game_px,old,ren_sz,mv_scale)
                          || local_support(q+int2(0, 1),d,mv_game_px,old,ren_sz,mv_scale);
                    matched = h && v;
                }
            }
            if (matched) {
                float2 combined = mv_game_px + old.xy;
                if (all(isfinite(combined)) && all(abs(combined) < ren_sz)) {
                    mv_fixed_px = combined;
                    if (search) cache_valid = 2.0;
                }
            }
        }
        dst_cache[p] = float4(valid ? mv_game_px : float2(0,0), d, cache_valid);
    } else {
        dst_cache[p] = float4(mv_obj_px, d, mv_game_px.x);
    }
    dst_mv[p] = mv_fixed_px / mv_scale;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void CS_FixRight(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= ren_w || tid.y >= ren_h)
        return;
    uint2 p = tid.xy;
    float2 ren_sz = float2((float)ren_w, (float)ren_h);
    float2 uv = (float2(p) + 0.5) / ren_sz;
    float d = src_depth.Load(int3(p, 0));
    float4 c_curr = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);

    float d_true, d_left_exp;
    float2 uv_true = project_uv(mul(c_curr, m_true), uv, d_true);
    float2 uv_left = project_uv(mul(c_curr, m_aux), uv, d_left_exp);

    float2 mv_static_true_px = (uv_true - uv) * ren_sz;
    float2 mv_obj_px = float2(0.0, 0.0);
    if (uv_left.x >= 0.0 && uv_left.x < 1.0 && uv_left.y >= 0.0 && uv_left.y < 1.0) {
        int2 lp = clamp(int2(uv_left * ren_sz), int2(0, 0), int2(ren_w - 1u, ren_h - 1u));
        float d_tol = max(0.002, abs(d_left_exp) * 0.08);
        float4 cache = src_aux.Load(int3(lp, 0));
        if (abs(cache.z - d_left_exp) < d_tol && all(isfinite(cache.xy))) {
            mv_obj_px = cache.xy;
        } else {
            // 6-tap depth-gated horizontal rim fallback for close indoor moving foreground
            // silhouettes occluded by 1-4 px in Left eye.
            const int offsets[6] = { -1, 1, -2, 2, -4, 4 };
            [unroll]
            for (int i = 0; i < 6; i++) {
                int2 np = int2(clamp(lp.x + offsets[i], 0, (int)ren_w - 1), lp.y);
                float4 nc = src_aux.Load(int3(np, 0));
                if (abs(nc.z - d_left_exp) < d_tol && all(isfinite(nc.xy))) {
                    mv_obj_px = nc.xy;
                    break;
                }
            }
        }
    }

    float2 mv_scale = float2(mv_scale_x, mv_scale_y);
    float2 mv_fixed_px = mv_static_true_px + mv_obj_px;
    dst_mv[p] = mv_fixed_px / mv_scale;
}
"#;

    type M4 = [[f64; 4]; 4];

    fn mul_m4(a: &M4, b: &M4) -> M4 {
        std::array::from_fn(|i| {
            std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum())
        })
    }

    #[derive(Clone, Copy)]
    pub(super) struct View {
        to_world: M4,
        from_world: M4,
        to_clip: M4,
        from_clip: M4,
    }

    impl View {
        pub(super) fn of(camera: &crate::dlssfg::Camera, planes: [f32; 2], fov_rad: f32, depth_inverted: bool) -> Option<Self> {
            let m = camera.matrix;
            let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
            let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
            let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            if ![right, up, back, at].iter().flatten().all(|v| v.is_finite()) {
                return None;
            }
            let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
            let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
            if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
                return None;
            }
            let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
            let fov = f64::from(camera.fov_degrees).to_radians();
            let aspect = f64::from(camera.aspect);
            if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
                return None;
            }
            let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
            let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
            if !(close(near, least) && close(far, most) && close(fov, f64::from(fov_rad))) {
                return None;
            }
            let to_world = [
                [right[0], right[1], right[2], 0.0],
                [up[0], up[1], up[2], 0.0],
                [back[0], back[1], back[2], 0.0],
                [at[0], at[1], at[2], 1.0],
            ];
            let from_world = [
                [right[0], up[0], back[0], 0.0],
                [right[1], up[1], back[1], 0.0],
                [right[2], up[2], back[2], 0.0],
                [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
            ];
            let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
            let (a, b) = if depth_inverted {
                (near / (far - near), near * far / (far - near))
            } else {
                (far / (near - far), near * far / (near - far))
            };
            let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
            let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
            Some(Self { to_world, from_world, to_clip, from_clip })
        }

        pub(super) fn clip_to_clip_of(&self, other: &Self) -> [[f32; 4]; 4] {
            let m = mul_m4(&mul_m4(&mul_m4(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip);
            m.map(|r| r.map(|v| v as f32))
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Constants {
        m_true: [[f32; 4]; 4],
        m_aux: [[f32; 4]; 4],
        ren_w: u32,
        ren_h: u32,
        mv_scale_x: f32,
        mv_scale_y: f32,
        depth_inverted: u32,
        alternating: u32,
        history_valid: u32,
        recovery_limit: f32,
        history_offset: [f32; 2],
    }

    const TABLES: u32 = 64;
    const TABLE_SLOTS: u32 = 10; // Two t0..2, u0..1 tables per slot (SR and optional cabin).
    const RING_SLOTS: usize = 6;

    struct Pass {
        root: ID3D12RootSignature,
        pso_left: ID3D12PipelineState,
        pso_right: ID3D12PipelineState,
        heap: ID3D12DescriptorHeap,
        cpu: usize,
        gpu: u64,
        step: u32,
        next: AtomicU32,
    }

    unsafe impl Send for Pass {}
    unsafe impl Sync for Pass {}

    static PASS: OnceLock<Option<Pass>> = OnceLock::new();

    struct Buffers {
        size: [u32; 2],
        dst_ring: [ID3D12Resource; RING_SLOTS],
        pass0_cache: ID3D12Resource,
        previous: Option<ID3D12Resource>,
        ring_idx: usize,
    }

    #[derive(Default)]
    struct State {
        bufs: Option<Buffers>,
        prev_eye: [Option<View>; 2],
        last_any: Option<View>,
        afw: bool,
        history: Option<(usize, [u32; 2], f32, [f32; 2], Option<u8>)>,
        cabin_frames: u8,
        recording: u64,
        pass0_ready: bool,
    }

    unsafe impl Send for State {}

    static STATE: Mutex<State> = Mutex::new(State {
        bufs: None,
        prev_eye: [None, None],
        last_any: None,
        afw: false,
        history: None,
        cabin_frames: 0,
        recording: 0,
        pass0_ready: false,
    });
    static LOGGED_FIRST: AtomicBool = AtomicBool::new(false);

    fn depth_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
        match fmt {
            DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
            DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
            other => other,
        }
    }

    fn mv_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
        match fmt {
            DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
            DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
            DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
            other => other,
        }
    }

    fn make_uav_tex(device: &ID3D12Device, w: u32, h: u32, fmt: DXGI_FORMAT) -> Option<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(w),
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: fmt,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, None, &mut res)
                .ok()?;
        }
        res
    }

    fn transition(res: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::ManuallyDrop::new(Some(res.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }
    }

    fn drop_barriers(barriers: &mut [D3D12_RESOURCE_BARRIER]) {
        for b in barriers {
            unsafe {
                let t = &mut *b.Anonymous.Transition;
                std::mem::ManuallyDrop::drop(&mut t.pResource);
                std::mem::ManuallyDrop::drop(&mut b.Anonymous.Transition);
            }
        }
    }

    fn make_pso(device: &ID3D12Device, root: &ID3D12RootSignature, bc: &[u8]) -> Option<ID3D12PipelineState> {
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(root.clone())),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bc.as_ptr().cast(), BytecodeLength: bc.len() },
            ..Default::default()
        };
        let pso = unsafe { device.CreateComputePipelineState(&desc) }.ok();
        unsafe { std::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
        pso
    }

    fn get_pass() -> Option<&'static Pass> {
        PASS.get_or_init(|| {
            let host = crate::host::host()?;
            let device = &host.device;
            let left_bc = crate::host::compile(SOURCE, s!("CS_FixLeft"), s!("cs_5_1")).ok()?;
            let right_bc = crate::host::compile(SOURCE, s!("CS_FixRight"), s!("cs_5_1")).ok()?;
            let root: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, &left_bc) }.ok()?;
            let pso_left = make_pso(device, &root, &left_bc)?;
            let pso_right = make_pso(device, &root, &right_bc)?;
            let heap: ID3D12DescriptorHeap = unsafe {
                device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: TABLES * TABLE_SLOTS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
            }
            .ok()?;
            let (cpu, gpu, step) = unsafe {
                (
                    heap.GetCPUDescriptorHandleForHeapStart().ptr,
                    heap.GetGPUDescriptorHandleForHeapStart().ptr,
                    device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
                )
            };
            Some(Pass { root, pso_left, pso_right, heap, cpu, gpu, step, next: AtomicU32::new(0) })
        })
        .as_ref()
    }

    // Bits 0..6 contain the physical eye and six-bit camera pose tag.
    // Deferred recording can observe a different camera from this dispatch.
    fn matching_stamp(camera_near: f32, planes: [f32; 2]) -> bool {
        let render_near = planes[0].min(planes[1]);
        camera_near.is_finite() && render_near.is_finite()
            && (camera_near.to_bits() ^ render_near.to_bits()) & 0x7f == 0
    }

    pub(super) fn sr_input<'a>(
        base: &'a ID3D12Resource,
        guide: Option<&'a crate::dlssfg::AlternateGuide>,
    ) -> &'a ID3D12Resource {
        guide.and_then(|g| g.cabin.as_deref()).unwrap_or(base)
    }

    pub(super) fn fix(
        host_list: &crate::host::HostList,
        depth_res: &ID3D12Resource,
        mv_res: &ID3D12Resource,
        render: [u32; 2],
        scale: [f32; 2],
        planes: [f32; 2],
        fov: f32,
        depth_inverted: bool,
        reset: bool,
        afw: bool,
        jitter: [f32; 2],
        vectors_jittered: bool,
        at_output: bool,
    ) -> Option<(usize, ID3D12Resource, Option<crate::dlssfg::AlternateGuide>)> {
        let list = &host_list.list;
        let cam = crate::dlssfg::current_camera()?;
        let curr_view = View::of(&cam, planes, fov, depth_inverted)?;
        let eye = (cam.near.to_bits() & 1) as usize;
        let pass = get_pass()?;
        let host = crate::host::host()?;
        let device = &host.device;

        let mv_desc = unsafe { mv_res.GetDesc() };
        let depth_desc = unsafe { depth_res.GetDesc() };
        let tex_w = mv_desc.Width as u32;
        let tex_h = mv_desc.Height;
        if tex_w < render[0] || tex_h < render[1] || render[0] == 0 || render[1] == 0 {
            return None;
        }

        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let jumped = st.last_any.is_some_and(|la| {
            let dx = curr_view.to_world[3][0] - la.to_world[3][0];
            let dy = curr_view.to_world[3][1] - la.to_world[3][1];
            let dz = curr_view.to_world[3][2] - la.to_world[3][2];
            dx * dx + dy * dy + dz * dz > 64.0 // > 8 m single-frame camera cut
        });
        // Number dispatches in the same critical section that advances the
        // motion cache. Submission can discard or reorder these recordings.
        st.recording = st.recording.wrapping_add(1);
        let recording = st.recording;
        let prior = st.history.take();
        if reset || jumped || st.afw != afw {
            st.afw = afw;
            st.prev_eye = [None, None];
            st.last_any = Some(curr_view);
            st.prev_eye[eye] = Some(curr_view);
            st.pass0_ready = false;
            return None;
        }
        let prev_same = st.prev_eye[eye];
        let last_any = st.last_any;
        let prev_left_curr = st.prev_eye[0];
        let pass0_ready = st.pass0_ready;

        // Always update camera history for next frame.
        st.prev_eye[eye] = Some(curr_view);
        st.last_any = Some(curr_view);

        // Both AER eyes advance the simulation. Only synced right borrows
        // object motion from a frozen left pass.
        let live = afw || eye == 0;
        let (m_true, m_aux) = if live {
            let (Some(ps), Some(la)) = (prev_same, last_any) else {
                st.pass0_ready = false;
                return None;
            };
            (curr_view.clip_to_clip_of(&ps), curr_view.clip_to_clip_of(&la))
        } else {
            let (Some(ps), Some(cur_l)) = (prev_same, prev_left_curr) else {
                return None;
            };
            if !pass0_ready {
                return None;
            }
            (curr_view.clip_to_clip_of(&ps), curr_view.clip_to_clip_of(&cur_l))
        };

        let need_alloc = st.bufs.as_ref().is_none_or(|b| b.size != [tex_w, tex_h]);
        if need_alloc {
            let mut ring = Vec::with_capacity(RING_SLOTS);
            for _ in 0..RING_SLOTS {
                ring.push(make_uav_tex(device, tex_w, tex_h, DXGI_FORMAT_R16G16_FLOAT)?);
            }
            let dst_ring: [ID3D12Resource; RING_SLOTS] = ring.try_into().ok()?;
            let pass0_cache = make_uav_tex(device, tex_w, tex_h, DXGI_FORMAT_R16G16B16A16_FLOAT)?;
            st.bufs = Some(Buffers { size: [tex_w, tex_h], dst_ring, pass0_cache, previous: None, ring_idx: 0 });
            if !live {
                st.pass0_ready = false;
                return None;
            }
        }
        if live {
            st.pass0_ready = !afw;
        }
        // With unjittered game velocities, convert between the two jittered
        // render grids only for lookup. Never add jitter to the output flow.
        let exportable = matching_stamp(cam.near, planes) && !vectors_jittered && !at_output
            && scale.iter().all(|s| s.is_finite())
            && jitter.iter().all(|j| j.is_finite() && j.abs() <= 1.0);
        let jitter = jitter.map(|j| if j.is_finite() { j.clamp(-1.0, 1.0) } else { 0.0 });
        let history_offset = match prior {
            Some((_, _, _, prev, _)) if afw && !vectors_jittered => [jitter[0] - prev[0], jitter[1] - prev[1]],
            _ => [0.0; 2],
        };
        let history_valid = afw && !need_alloc && prior.is_some_and(|(last, dims, prev_fov, _, _)| {
            last != eye && dims == render && (prev_fov - fov).abs() < 0.01
        });
        // The SR pass can estimate flow on a cold history. Only export its
        // two-interval result when both passes match their render stamps.
        // Preserve the actual intervening eye/pose, not an assumed increment
        // of the camera ring. Recording and submission can run in different orders.
        let stamp = exportable.then_some((cam.near.to_bits() & 0x7f) as u8);
        let composed = if history_valid && exportable { prior.and_then(|p| p.4) } else { None };
        let cabin = afw && stamp.is_some() && depth_inverted
            && crate::vr::aer_cabin_view();
        st.cabin_frames = cabin::advance(st.cabin_frames, cabin, composed.is_some());
        let cabin_ready = st.cabin_frames == 3;
        if afw {
            let bufs = st.bufs.as_mut()?;
            if bufs.previous.is_none() {
                bufs.previous = Some(make_uav_tex(device, tex_w, tex_h, DXGI_FORMAT_R16G16B16A16_FLOAT)?);
            }
            std::mem::swap(&mut bufs.pass0_cache, bufs.previous.as_mut()?);
            st.history = Some((eye, render, fov, jitter, stamp));
        }
        let bufs = st.bufs.as_mut()?;
        let previous = bufs.previous.clone();
        let dst_mv = bufs.dst_ring[bufs.ring_idx].clone();
        bufs.ring_idx = (bufs.ring_idx + 1) % RING_SLOTS;
        let pass0_cache = bufs.pass0_cache.clone();
        drop(st);

        let slot = pass.next.fetch_add(1, Relaxed) % TABLES;
        let base_idx = slot * TABLE_SLOTS;
        let cpu_at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: pass.cpu + ((base_idx + i) as usize) * (pass.step as usize),
        };
        let gpu_base = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: pass.gpu + u64::from(base_idx) * u64::from(pass.step),
        };

        let depth_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: depth_srv_format(depth_desc.Format),
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        let aux_srv_res = if live { mv_res } else { &pass0_cache };
        let aux_srv_fmt = if live { mv_srv_format(mv_desc.Format) } else { DXGI_FORMAT_R16G16B16A16_FLOAT };
        let aux_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: aux_srv_fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        let mv_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        let cache_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };

        let mv_scale_x = if scale[0] == 0.0 { 1.0 } else { scale[0] };
        let mv_scale_y = if scale[1] == 0.0 { 1.0 } else { scale[1] };
        // The cabin estimator already handles near surfaces with its
        // own cross-eye occlusion model. The live option extends only the
        // local correspondence test, leaving that region unchanged.
        let recovery_limit = if afw && depth_inverted && composed.is_some()
            && crate::vr::aer_motion_recovery()
            && matches!(crate::vr::stereo_mode(), 2 | 5 | 8) && !crate::vr::screen_view()
            && !crate::vr::in_cutscene()
        {
            if cabin_ready { cabin::limit(&curr_view) } else { 1.0 }
        } else {
            0.0
        };
        let pc = Constants {
            m_true,
            m_aux,
            ren_w: render[0],
            ren_h: render[1],
            mv_scale_x,
            mv_scale_y,
            depth_inverted: u32::from(depth_inverted),
            alternating: u32::from(afw),
            history_valid: u32::from(history_valid),
            recovery_limit,
            history_offset,
        };

        unsafe {
            device.CreateShaderResourceView(depth_res, Some(&depth_srv), cpu_at(0));
            device.CreateShaderResourceView(aux_srv_res, Some(&aux_srv), cpu_at(1));
            if let Some(prev) = previous.as_ref().filter(|_| history_valid) {
                let mut desc = aux_srv;
                desc.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
                device.CreateShaderResourceView(prev, Some(&desc), cpu_at(2));
            } else {
                device.CreateShaderResourceView(aux_srv_res, Some(&aux_srv), cpu_at(2));
            }
            device.CreateUnorderedAccessView(&dst_mv, None, Some(&mv_uav), cpu_at(3));
            // On Pass 1 (`!live`), `pass0_cache` is bound as SRV (t1), so bind `dst_mv` as dummy u1 (unused by CS_FixRight).
            if live {
                device.CreateUnorderedAccessView(&pass0_cache, None, Some(&cache_uav), cpu_at(4));
            } else {
                device.CreateUnorderedAccessView(&dst_mv, None, Some(&mv_uav), cpu_at(4));
            }

            if live {
                let mut pre = [
                    transition(&dst_mv, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                    transition(&pass0_cache, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ];
                list.ResourceBarrier(&pre);
                drop_barriers(&mut pre);
            } else {
                let mut pre = [
                    transition(&dst_mv, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ];
                list.ResourceBarrier(&pre);
                drop_barriers(&mut pre);
            }

            list.SetDescriptorHeaps(&[Some(pass.heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(if live { &pass.pso_left } else { &pass.pso_right });
            list.SetComputeRoot32BitConstants(0, 42, (&pc as *const Constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, gpu_base);
            list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);

            if live {
                let mut post = [
                    transition(&dst_mv, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(&pass0_cache, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                ];
                list.ResourceBarrier(&post);
                drop_barriers(&mut post);
            } else {
                let mut post = [
                    transition(&dst_mv, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                ];
                list.ResourceBarrier(&post);
                drop_barriers(&mut post);
            }
        }

        if !LOGGED_FIRST.swap(true, Relaxed) {
            crate::vr::log_msg(&format!(
                "vr: Per-Eye DLSS-SR motion-vector reprojection active (ren={}x{}, mv={}x{}, scale=[{mv_scale_x:.1},{mv_scale_y:.1}], rev_z={depth_inverted})",
                render[0], render[1], tex_w, tex_h
            ));
        }

        let guide = stamp.map(|_| {
            let stamp = crate::vr::MotionStamp { recording, middle: composed };
            let cabin = if cabin_ready {
                previous.as_ref().and_then(|middle| cabin::record(
                    host_list, device, pass, base_idx + 5, &pc, jitter, &curr_view, prev_same.as_ref()?,
                    &dst_mv, &pass0_cache, middle,
                ))
            } else {
                None
            };
            crate::dlssfg::AlternateGuide { stamp, cabin, camera: Some(cam.matrix) }
        });
        Some((eye, dst_mv, guide))
    }

    fn f16_to_f32(bits: u16) -> f32 {
        let sign = ((bits >> 15) & 1) as u32;
        let exp = ((bits >> 10) & 0x1F) as u32;
        let mant = (bits & 0x3FF) as u32;
        if exp == 0 {
            if mant == 0 {
                f32::from_bits(sign << 31)
            } else {
                let mut m = mant;
                let mut e = 127 - 14;
                while (m & 0x400) == 0 {
                    m <<= 1;
                    e -= 1;
                }
                m &= 0x3FF;
                f32::from_bits((sign << 31) | (e << 23) | (m << 13))
            }
        } else if exp == 31 {
            f32::from_bits((sign << 31) | (0xFF << 23) | (mant << 13))
        } else {
            f32::from_bits((sign << 31) | ((exp + 127 - 15) << 23) | (mant << 13))
        }
    }

    /// One-shot diagnostic readback of `pass0_cache` (`mv_obj_px.xy, depth_L`) along the center row.
    /// Only called when `LARP_VR_CAPTURE_DIR` is set.
    pub(crate) fn probe_pass0_cache(host: &crate::host::Host) {
        let (cache_res, size) = {
            let st = STATE.lock().unwrap_or_else(|e| e.into_inner());
            let Some(b) = st.bufs.as_ref() else { return };
            (b.pass0_cache.clone(), b.size)
        };
        let desc = unsafe { cache_res.GetDesc() };
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total_bytes = 0u64;
        unsafe {
            host.device.GetCopyableFootprints(&desc, 0, 1, 0, Some(&mut fp), None, None, Some(&mut total_bytes));
        }
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total_bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut rb: Option<ID3D12Resource> = None;
        if unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buf_desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut rb) }.is_err() {
            return;
        }
        let Some(rb) = rb else { return };
        let Ok(alloc) = (unsafe { host.device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT) }) else { return };
        let Ok(list) = (unsafe { host.device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None) }) else { return };
        let Ok(fence) = (unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }) else { return };
        let Ok(ev) = (unsafe { windows::Win32::System::Threading::CreateEventW(None, false, false, None) }) else { return };
        unsafe {
            let mut pre = [transition(&cache_res, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE)];
            list.ResourceBarrier(&pre);
            let mut dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(rb.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
            };
            let mut src_loc = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::ManuallyDrop::new(Some(cache_res.clone())),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
            let mut post = [transition(&cache_res, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)];
            list.ResourceBarrier(&post);
            drop_barriers(&mut pre);
            drop_barriers(&mut post);
            std::mem::ManuallyDrop::drop(&mut dst_loc.pResource);
            std::mem::ManuallyDrop::drop(&mut src_loc.pResource);
            let _ = list.Close();
        }
        if host.run_own(&list, &fence, 1).is_ok() {
            unsafe {
                if fence.GetCompletedValue() < 1 {
                    let _ = fence.SetEventOnCompletion(1, ev);
                    let _ = windows::Win32::System::Threading::WaitForSingleObject(ev, 5000);
                }
            }
            let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
            if unsafe { rb.Map(0, None, Some(&mut mapped)) }.is_ok() {
                let pitch = fp.Footprint.RowPitch as usize;
                let bytes = unsafe { std::slice::from_raw_parts(mapped as *const u8, total_bytes as usize) };
                let y = (size[1] / 2) as usize;
                let mut parts = Vec::new();
                for i in 1..=8 {
                    let x = ((size[0] as usize) * i) / 9;
                    let off = y * pitch + x * 8;
                    let h0 = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
                    let h1 = u16::from_le_bytes([bytes[off + 2], bytes[off + 3]]);
                    let h2 = u16::from_le_bytes([bytes[off + 4], bytes[off + 5]]);
                    let h3 = u16::from_le_bytes([bytes[off + 6], bytes[off + 7]]);
                    parts.push(format!("x={x}(d={:.4},g={:.2},obj=[{:.2},{:.2}])", f16_to_f32(h2), f16_to_f32(h3), f16_to_f32(h0), f16_to_f32(h1)));
                }
                crate::vr::log_msg(&format!("vr: stereo_mvec probe y={y}: {}", parts.join(" ")));
                unsafe { rb.Unmap(0, None) };
            }
        }
        unsafe { let _ = windows::Win32::Foundation::CloseHandle(ev); }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn same_eye_flow_requires_the_rendered_eye_and_pose_tag() {
            let near = |bits: u32| f32::from_bits((0.05_f32.to_bits() & !0x7f) | bits);
            let n = near(0x55);
            assert!(matching_stamp(n, [n, 1000.0]));
            assert!(matching_stamp(n, [1000.0, n]));
            for stale in [near(0x54), near(0x57), near(0x15), f32::NAN] {
                assert!(!matching_stamp(stale, [1000.0, n]));
            }
        }

        #[test]
        fn clip_to_clip_right_ipd_shift_projects_left() {
            let make_cam = |x: f32| crate::dlssfg::Camera {
                matrix: [
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 1.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0, 0.0],
                    [x, 0.0, 0.0, 1.0],
                ],
                near: 0.1,
                far: 1000.0,
                fov_degrees: 90.0,
                aspect: 1.0,
            };
            let v_left = View::of(&make_cam(0.0), [0.1, 1000.0], 90.0_f32.to_radians(), true).unwrap();
            let v_right = View::of(&make_cam(0.064), [0.1, 1000.0], 90.0_f32.to_radians(), true).unwrap();
            let m = v_left.clip_to_clip_of(&v_right);
            // Reverse-Z depth of a point at z = -2.0 m in front of Left eye:
            let a = 0.1_f32 / (1000.0 - 0.1);
            let b = 0.1_f32 * 1000.0 / (1000.0 - 0.1);
            let d = (-2.0 * a + b) / 2.0;
            let c_in = [0.0_f32, 0.0, d, 1.0];
            let mut c_out = [0.0_f32; 4];
            for j in 0..4 {
                c_out[j] = (0..4).map(|k| c_in[k] * m[k][j]).sum();
            }
            let ndc_x = c_out[0] / c_out[3];
            // Point at (0, 0, -2) seen from camera at x = +0.064 sits at x_cam = -0.064 -> ndc_x = -0.064 / 2.0 = -0.032.
            assert!((ndc_x - (-0.032)).abs() < 1e-4, "expected ndc_x ~ -0.032, got {ndc_x}");
        }

        #[test]
        fn verify_shaders_compile() {
            crate::host::compile(SOURCE, s!("CS_FixLeft"), s!("cs_5_1")).expect("CS_FixLeft compile");
            crate::host::compile(SOURCE, s!("CS_FixRight"), s!("cs_5_1")).expect("CS_FixRight compile");
        }
    }
}
