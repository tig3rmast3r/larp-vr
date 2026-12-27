//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA's DLSS frame generation, through NVIDIA Streamline
//! ([`crate::streamline`]), or AMD's FSR frame generation
//! ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (none, or one, two or three: 2x to 4x) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where Streamline is loaded
//! and offers it, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! The two differ in who shows the frames. With DLSS, Streamline does: the
//! swap chain is its proxy, a frame's camera and inputs are given to it
//! ([`streamline_frame`]) and the title's present, made as it always is,
//! becomes the generated frames and the title's own, each shown at its time
//! by Streamline's pacing. With FSR the layer does: the context is made and
//! driven through AMD's runtime ([`crate::ffx`]), it writes into pictures of
//! ours, and a thread of ours shows them (below). Both need the same three
//! things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! With FSR, at a present the frames between the last picture and this one
//! are generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! An early next present waits for the kept picture before reusing its textures.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - FSR on: the presenting side ([`Presenting`]) is made there and the
//!   pacer started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the context is
//!   made at the first frame with inputs;
//! - FSR off: what waits of the last frame is caught up with, our lists are
//!   retired as their fences complete, and the presenting side, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - DLSS on, off, or from one count to another: Streamline is given the
//!   new options ([`crate::streamline::dlssg`]); it keeps its resources
//!   while off;
//! - from one generator to the other: the one before goes off first, then
//!   the other comes on as above; the generation starts anew.
//!
//! FSR given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why. A context AMD's runtime refuses to make is not
//! asked of it again for the same picture, render size and flags; FSR
//! steps aside meanwhile, and DLSS does not take over.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::host::{Host, HostList, transition, time_hitch, HITCH_FG_LOCK, HITCH_FG_PRESENT, HITCH_FG_SUBMIT};
use crate::object::This;

/// The most frames generated to one of the title's (a 4x rate).
const MOST_GENERATED: u32 = 3;

pub(crate) mod afw;
pub(crate) mod native;
mod optical_pacing;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through Streamline ([`crate::streamline`]), which also
    /// shows the frames.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
}

impl Generator {
    const BOTH: [Generator; 2] = [Generator::Dlss, Generator::Fsr];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 XeSS,
/// 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 2] = [OnceLock::new(), OnceLock::new()];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 2] = [OnceLock::new(), OnceLock::new()];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()]
        .get()
        .cloned()
        .unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
        .map(|most| most_now(generator, most))
}

/// The most frames DLSS generates to one of the title's, the highest
/// Streamline has said with its frame generation on (0: not said yet).
/// [`prepare`] asks before the swap chain is made, when Streamline may not
/// know. Only ever raised ([`raise_most`]), while an explicit driver step-down
/// cap (`streamline::stepped_down_max`) acts as a hard ceiling.
static DLSS_MOST: AtomicU32 = AtomicU32::new(0);

/// Takes `most`, a count Streamline just said, into `known` only where it
/// is more: a transient 1 (or 0) on resume or on a first poll never lowers
/// a 4x it said before.
fn raise_most(known: &AtomicU32, most: u32) {
    known.fetch_max(most, Relaxed);
}

/// `offered`, what [`prepare`] found for `generator`, or for DLSS what
/// Streamline has said since (capped only if Streamline explicitly stepped down).
fn most_now(generator: Generator, offered: u32) -> u32 {
    let base = most_for(generator, offered, DLSS_MOST.load(Relaxed));
    match (generator, crate::streamline::stepped_down_max()) {
        (Generator::Dlss, Some(cap)) => base.min(cap),
        _ => base,
    }
}

/// For DLSS the more of `offered` and `said` (what Streamline has said,
/// 0 not yet), held to [`MOST_GENERATED`]: a later lower report never takes
/// back an offered multiplier. For FSR `offered`.
fn most_for(generator: Generator, offered: u32, said: u32) -> u32 {
    match generator {
        Generator::Dlss => offered.max(said).min(MOST_GENERATED),
        Generator::Fsr => offered,
    }
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2 => Generator::Fsr,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, no Streamline, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    ASKED.store(count.min(MOST_GENERATED), Relaxed);
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 XeSS; `None`: the default, DLSS
/// where it can generate, else FSR), from any thread at any time; taken at the
/// title's next present (XeSS is picked up at startup by [`crate::xefg`]).
pub fn ask_generator(which: Option<u32>) {
    ASKED_GENERATOR.store(
        match which {
            Some(n @ (1..=3)) => n,
            _ => 0,
        },
        Relaxed,
    );
}

/// Multiplier (`2..=4`) requested via `settings.ini` when `frame_generator = xess`
/// (`3`) and `frame_generation` is non-zero (`1..=3` generated frames), else `0`.
pub(crate) fn asked_xess_multiplier() -> u32 {
    if ASKED_GENERATOR.load(Relaxed) != 3 {
        return 0;
    }
    let generated = ASKED.load(Relaxed);
    if (1..=3).contains(&generated) { generated + 1 } else { 0 }
}

fn unavailable_status(why: &str) -> String {
    if let Some(reason) = why
        .strip_prefix("DLSS: ")
        .and_then(|s| s.strip_prefix(crate::streamline::SUPPORT_RESULT))
    {
        return format!("DLSS error {reason}.");
    }
    format!("Not there: {why}.")
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    if crate::vr::active() {
        if let Some(status) = crate::vr::framegen::status() { return status; }
        if crate::vr::afw_fg_selected() { return afw::status().into(); }
    }
    if crate::vr::active() && !crate::vr::ofxr_allow_dlssfg() && ASKED.load(Relaxed) != 0 {
        return "off (disabled by VR Frame Gen / OFXR mode)".into();
    }
    if crate::xefg::presents() {
        let cap_note = match crate::xefg::capped() {
            Some((req, cap)) => format!(" ({req}x requested; Intel caps XeSS FG at {cap}x on non-Intel GPUs — 3x/4x require Intel Arc)"),
            None => String::new(),
        };
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen at startup){cap_note}; these entries count in a run without it.")
            }
            None => format!("Intel XeSS frame generation is on (chosen at startup){cap_note}, waiting for the upscaler's frames; these entries count in a run without it."),
        };
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        return "XeSS frame generation is unavailable. Enable it at startup with libxess_fg.dll and libxell.dll installed.".to_owned();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return unavailable_status(&why),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return "Needs the layer's upscaler (DLSS or FSR) on.".to_owned();
    }
    let count = asked.min(most);
    let active = (running(), generated_each()) == (Some(generator), count);
    if generator == Generator::Dlss {
        return dlss_status(asked, most, active.then(|| SL_PRESENTS.load(Relaxed)));
    }
    let mut said = if active {
        format!("FSR generates {count} to each frame ({}x), by {}.", count + 1, fsr_version())
    } else {
        format!("{}: taken at the title's next present.", generator.name())
    };
    if asked > most {
        said.push_str(&format!(" Its most is {}x.", most + 1));
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// What was asked for. In VR's single-image modes (Depth 3D Parallel/Converged, Mono) with
/// DLSS-FG allowed by the VR Frame Gen mode, the FPS lock decides it: a real frame plus its
/// generated ones fill the lock's refreshes exactly (1/2 -> 2x, 1/3 -> 3x).
fn asked() -> u32 {
    if crate::vr::active() && (!crate::vr::stereo_true() || crate::vr::screen_view()) && crate::vr::ofxr_allow_dlssfg() {
        match crate::vr::presentation_lock_mode() {
            1 => return 1,
            2 => return 2,
            _ => {}
        }
    }
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
/// For XeSS, 0 (FSR's, which turns the layer's generation off): that is
/// Intel's swap chain (`crate::xefg`), taken at startup, and the layer's
/// own generators never stand in for it.
fn wanted() -> (Generator, u32) {
    if ASKED_GENERATOR.load(Relaxed) == 3 {
        return (Generator::Fsr, 0);
    }
    let generator = chosen();
    if crate::vr::active() && !crate::vr::ofxr_allow_dlssfg() {
        return (generator, 0);
    }
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(most_now(generator, *most))),
        _ => (generator, 0),
    }
}

/// Whether DLSS Frame Generation through Streamline is currently requested.
/// In PCVR (`vr::active()`), DLSS-FG runs directly through NGX into OpenXR rather than Streamline's desktop swap-chain hook.
pub(crate) fn dlss_wanted() -> bool {
    !crate::vr::active() && !crate::xefg::on() && {
        let (generator, count) = wanted();
        generator == Generator::Dlss && count != 0
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off). A stopped side
/// can still own in-flight submissions.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// Only in a child test process, without loading the driver or game.
#[cfg(test)]
pub(crate) fn simulate_native_dlss_offer() {
    OFFERED[Generator::Dlss.index()].set(Ok(2)).unwrap();
    ask_generator(Some(1));
}

/// Used only by isolated VR and F9 test processes.
#[cfg(test)]
pub(crate) fn simulate_dlss_2x(enabled: bool) {
    GENERATED_EACH.store(u32::from(enabled), Relaxed);
    RUNNING.store(if enabled { Generator::Dlss.index() as u32 + 1 } else { 0 }, Relaxed);
}

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::BOTH.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

pub(crate) fn current_camera() -> Option<Camera> {
    CAMERA_SOURCE.get().and_then(|read| read())
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: Streamline, set up when the host device was made, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::BOTH {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames NGX DLSS-G generates to one frame (`DLSSG.MultiFrameCountMax`), probed
/// directly: the VR paths call NGX without Streamline.
pub(crate) fn ngx_most_generated() -> Result<u32, String> {
    let ngx = crate::dlss::ngx().ok_or_else(|| "NGX is not ready (DLSS's line says why)".to_owned())?;
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    // SAFETY: NGX capability probe under `crate::dlss::lock()`.
    let result = unsafe { (ngx.get_capability)(&mut caps) };
    if !crate::dlss::succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = crate::dlss::Map { params: caps, layout: ngx.layout };
    let avail = map.get_i32(c"FrameGeneration.Available");
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax").unwrap_or(1).clamp(1, MOST_GENERATED);
    unsafe { (ngx.destroy)(caps) };
    if avail != Some(1) {
        return Err(format!("NGX DLSS-G not available (FrameGeneration.Available={avail:?}; place nvngx_dlssg.dll beside larp.exe)"));
    }
    Ok(most)
}

/// The most frames DLSS generates to one of the title's, or why it is not
/// there: Streamline with its frame generation, which it loads only on a
/// card and driver that support it.
fn available_dlss() -> Result<u32, String> {
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    if crate::vr::active() {
        return ngx_most_generated();
    }
    if !crate::streamline::active() {
        return Err(crate::streamline::status().unwrap_or_else(|| "Streamline is not set up".to_owned()));
    }
    // The MFG Unlocker generates up to 4x whatever Streamline reports (#198).
    if crate::streamline::mfg_unlocker_loaded() {
        return Ok(MOST_GENERATED);
    }
    // One until Streamline says more ([`DLSS_MOST`]).
    Ok(crate::streamline::dlssg_state().map_or(1, |(_, _, most)| most.clamp(1, MOST_GENERATED)))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    /// Optional host-owned per-eye reprojected motion vectors (e.g. `dlss::stereo_mvec` in
    /// Synced Sequential Stereo), in `NON_PIXEL_SHADER_RESOURCE` state.
    pub host_vectors: Option<ID3D12Resource>,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    made_for: [D3D12_RESOURCE_DESC; 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    per_eye_vectors: bool,
    camera: Option<Camera>,
    consumed: crate::framewarp::ConsumedInput,
    // An NR activation and its dispatch. Zero means NR was inactive.
    serial: u64,
    nr_epoch: u64,
}

/// A slot with no references outside the pool is safe to write again.
/// Sized with headroom for record-ahead lists, submitted inputs, and pacer/SL holds.
const COPY_SLOTS: usize = 8;
static COPIES: Mutex<Vec<Arc<InputCopies>>> = Mutex::new(Vec::new());

#[derive(Debug, PartialEq, Eq)]
enum CopySlot {
    Reuse(usize),
    Replace(usize),
    New,
}

fn copy_slot<T>(pool: &[Arc<T>], fits: impl Fn(&T) -> bool) -> Option<CopySlot> {
    let mut idle = None;
    for (index, copies) in pool.iter().enumerate() {
        if Arc::strong_count(copies) == 1 {
            if fits(copies) {
                return Some(CopySlot::Reuse(index));
            }
            idle = Some(index);
        }
    }
    idle.map(CopySlot::Replace).or_else(|| (pool.len() < COPY_SLOTS).then_some(CopySlot::New))
}

/// Inputs by title list until submission, or `None` if the upscale or
/// the input copy failed.
static PENDING: Mutex<Vec<(usize, Option<Inputs>)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

// A worker can record the next eye while the present thread is pacing the
// previous one. Use the same list identity and submit order as regular FG.
static VR_PENDING: Mutex<Vec<(usize, Option<crate::vr::DepthSnapshot>)>> = Mutex::new(Vec::new());
static VR_PENDING_ANY: AtomicBool = AtomicBool::new(false);

fn stage_vr_guide(list: This, guide: Option<crate::vr::DepthSnapshot>) {
    let key = crate::list::submitted_as(list) as usize;
    if key == 0 { return; }
    let mut pending = held(&VR_PENDING);
    record_pending(&mut pending, key, guide);
    VR_PENDING_ANY.store(true, std::sync::atomic::Ordering::Release);
}

#[cfg(test)]
pub(crate) fn simulate_vr_submission(guide: crate::vr::DepthSnapshot) {
    let ids = [0u32; 2];
    let [current, abandoned]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
    {
        let mut pending = held(&VR_PENDING);
        record_pending(&mut pending, current as usize, Some(guide.clone()));
        record_pending(&mut pending, abandoned as usize, Some(guide));
        VR_PENDING_ANY.store(true, std::sync::atomic::Ordering::Release);
    }
    discard_recording(abandoned);
    submitted(&[abandoned, current, current]);
    assert!(!VR_PENDING_ANY.load(Relaxed));
}

fn submit_vr_guides(lists: &[This]) {
    if !VR_PENDING_ANY.load(std::sync::atomic::Ordering::Acquire) { return; }
    let mut pending = held(&VR_PENDING);
    submit_pending(&mut pending, lists, |guide| {
        if crate::vr::active() || crate::vr::pd_fg_selected() {
            if let Some(snapshot) = guide {
                if crate::vr::pd_fg_selected() {
                    static FIRST: std::sync::Once = std::sync::Once::new();
                    FIRST.call_once(|| crate::vr::vr_log("vr: AFW received first submitted depth guide"));
                }
                crate::vr::update_depth(snapshot);
            } else {
                crate::vr::invalidate_depth();
            }
        }
    });
    VR_PENDING_ANY.store(!pending.is_empty(), std::sync::atomic::Ordering::Release);
}

// Deferred retirement and capture epochs adapted from @fantastic-candy, #2918.
// PENDING serializes queue changes and pose publication, in that order.
// COPIES never nests with PENDING. A recorder may outlive a generator switch.
static INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
static CAPTURE_DIRTY: AtomicBool = AtomicBool::new(false);
static TRIM: AtomicBool = AtomicBool::new(false);

fn current_inputs<'a, T>(lock: &'a Mutex<T>, epoch: &AtomicU64, captured: u64) -> Option<MutexGuard<'a, T>> {
    let guard = held(lock);
    (epoch.load(Acquire) == captured).then_some(guard)
}

/// The last submitted dispatch, until present. Some(None) is an explicit
/// miss: a recovery before that same present cannot reuse pre-miss history.
static SUBMITTED: Mutex<Option<Option<Inputs>>> = Mutex::new(None);

fn take_submitted() -> Option<Inputs> {
    let submitted = held(&SUBMITTED).take();
    if matches!(submitted, Some(None)) && crate::framewarp::active() {
        crate::framewarp::missed_present();
    }
    submitted.flatten()
}

/// `None` means no earlier dispatch. A failed copy, like an explicit cut,
/// breaks continuity even if a later dispatch supplies usable resources.
fn carry_reset<T>(
    previous: Option<&mut Option<T>>,
    next: &mut Option<T>,
    reset: impl Fn(&mut T) -> &mut bool,
) {
    if let (Some(prior), Some(input)) = (previous, next) {
        *reset(input) |= prior.as_mut().is_none_or(|earlier| *reset(earlier));
    }
}

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static GENERATED_PRESENTED: AtomicU64 = AtomicU64::new(0);
static ATTEMPTS: AtomicU64 = AtomicU64::new(0);
static STATUS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static CANCELED: AtomicU64 = AtomicU64::new(0);
static UNDELIVERED: AtomicU64 = AtomicU64::new(0);
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the start; by generator.
static FEATURES: AtomicU64 = AtomicU64::new(0);
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Reuses idle copies of the same shape, or makes a pair in a free slot.
/// If all slots are held by lists or presents, this frame skips generation.
fn input_copies(epoch: u64, depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made_for = [like(depth_desc), like(vectors_desc)];
    let mut pool = current_inputs(&COPIES, &INPUT_EPOCH, epoch)?;
    if !wants_inputs() {
        return None;
    }
    // Arm before allocation, including reuse and failed or stale recordings.
    TRIM.store(true, Release);
    let replace = match copy_slot(&pool, |copies| copies.made_for == made_for)? {
        CopySlot::Reuse(index) => return Some(pool[index].clone()),
        CopySlot::Replace(index) => Some(index),
        CopySlot::New => None,
    };
    let made = Arc::new(InputCopies {
        depth: texture(&made_for[0], INPUT_REST)?,
        vectors: texture(&made_for[1], INPUT_REST)?,
        made_for,
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    if let Some(index) = replace {
        // Releasing the displaced D3D12 resources may enter the driver.
        let old = std::mem::replace(&mut pool[index], made.clone());
        drop(pool);
        drop(old);
    } else {
        pool.push(made.clone());
    }
    Some(made)
}

fn wants_inputs() -> bool {
    generated_each() != 0 || shared_inputs() || dlss_wanted() || (crate::vr::active() && crate::vr::dlss_nr_mode() > 0)
}

fn shared_inputs() -> bool {
    crate::xefg::presents() || crate::framewarp::wants_inputs() || crate::dlss::nr::epoch() != 0
}

fn capture_epoch() -> Option<u64> {
    let epoch = INPUT_EPOCH.load(Acquire);
    if !wants_inputs() {
        return None;
    }
    CAPTURE_DIRTY.store(true, Release);
    Some(epoch)
}

// CopyResource reads every mip, slice and plane. The submitted layout alone
// can be stale at this dispatch, even when it covers the whole texture.
fn guide_transitions(
    [mips, slices, planes]: [u32; 3],
    mut layout_now: impl FnMut(u32) -> Option<u32>,
    mut transition: impl FnMut([u32; 6], u32),
) -> Option<()> {
    for index in 0..mips.checked_mul(slices)?.checked_mul(planes)? {
        let layout = layout_now(index)?;
        if !crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE) {
            transition([index, 0, 0, 0, 0, 0], layout);
        }
    }
    Some(())
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    let flat = crate::vr::alternate_selected() && crate::vr::screen_view();
    dispatched_with_crop(list, title_list, d, false, flat, None);
}

static CROP_KEPT: AtomicU64 = AtomicU64::new(0);
static GUIDE_RESET: AtomicU64 = AtomicU64::new(0);
static GUIDE_UNAVAILABLE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn take_afw_guide_stats() -> [u64; 3] {
    [CROP_KEPT.swap(0, Relaxed), GUIDE_RESET.swap(0, Relaxed), GUIDE_UNAVAILABLE.swap(0, Relaxed)]
}

fn reset_vr_guides(reset: bool, crop_only: bool, afw: bool) -> bool {
    reset && !(afw && crop_only)
}

// A raw AER field points at the opposite eye. Only DLSS-SR's corrected
// field spans the two real renders of this eye. Copy it now, before the
// reusable SR ring can be overwritten, and leave the source in its SR state.
fn copy_alternate_motion(list: &HostList, d: &Dispatched) -> Option<Arc<ID3D12Resource>> {
    let vectors = d.host_vectors.as_ref()?;
    let host = crate::host::host()?;
    if !crate::vr::valid_afw_vectors(vectors, d.render) {
        return None;
    }
    list.flush_pending_barriers();
    // SAFETY: stereo_mvec::fix finished in INPUT_REST on this same list.
    // The SR dispatch keeps the source alive until that list retires.
    unsafe {
        list.list.ResourceBarrier(&[transition(vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
    }
    let copy = crate::vr::record_vr_copy(&host.device, &list.list, vectors, true);
    // SAFETY: restore even on allocation failure or when the pool is full.
    unsafe {
        list.list.ResourceBarrier(&[transition(vectors, D3D12_RESOURCE_STATE_COPY_SOURCE, INPUT_REST)]);
    }
    let copy = copy?;
    list.hold(Box::new(copy.clone()));
    Some(copy)
}

// Borrow a same-dispatch depth copy only after obtaining usable same-eye
// motion. This avoids ever feeding the raw, cross-eye AER vectors to Hybrid.
fn copy_hybrid_depth(list: &HostList, d: &Dispatched) -> Option<Arc<ID3D12Resource>> {
    use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, around, holds, record_textures};
    let depth = crate::resource::host_copy(d.depth)?;
    let host = crate::host::host()?;
    let (mut read, mut restore) = (Vec::new(), Vec::new());
    if depth.rest().is_none() {
        guide_transitions(depth.shape(), |i| list.layout_of_now(&depth, i), |sub, layout| {
            let [mut to, mut back] = around(&depth.texture, sub, layout, ACCESS_COPY_SOURCE);
            if holds(layout, ACCESS_SHADER_RESOURCE) {
                to.access[0] = ACCESS_SHADER_RESOURCE;
                back.access[1] = ACCESS_SHADER_RESOURCE;
            }
            read.push(to);
            restore.push(back);
        })?;
    }
    list.uses(d.depth, &depth, ACCESS_COPY_SOURCE);
    list.flush_pending_barriers();
    record_textures(&list.list, &read);
    let copy = crate::vr::record_vr_copy(&host.device, &list.list, &depth.texture, false);
    record_textures(&list.list, &restore);
    let copy = copy?;
    list.hold(Box::new(copy.clone()));
    Some(copy)
}

fn alternate_snapshot(
    d: &Dispatched,
    crop_only: bool,
    same_eye: bool,
    copy: impl FnOnce() -> Option<Arc<ID3D12Resource>>,
) -> crate::vr::DepthSnapshot {
    let reset = d.reset && !crop_only;
    let motion = if same_eye && !reset && !d.vectors_at_output && !d.vectors_jittered
        && d.vectors_scale.iter().all(|s| s.is_finite())
        && d.jitter.iter().all(|j| j.is_finite() && j.abs() <= 1.0)
    {
        copy()
    } else {
        None
    };
    crate::vr::DepthSnapshot {
        reset, depth: None, motion, motion_stamp: None,
        // CS_FixLeft writes resolved motion in render pixels divided by
        // this scale. Jitter affects only the lookup on the render grid.
        motion_scale: d.vectors_scale.map(|s| if s == 0.0 { 1.0 } else { s }),
        jitter: d.jitter, vectors_jittered: d.vectors_jittered, render: d.render,
        near: d.planes[0].min(d.planes[1]), far: d.planes[0].max(d.planes[1]),
        fov_rad: d.fov, depth_inverted: d.depth_inverted, game_pitch_rad: None, cam_mtx: None, seq: 0,
    }
}

pub(crate) struct AlternateGuide {
    pub camera: Option<[[f32; 4]; 4]>,
    pub stamp: crate::vr::MotionStamp,
    pub cabin: Option<Arc<ID3D12Resource>>,
}

pub(crate) fn dispatched_with_crop(
    list: &HostList, title_list: This, d: &Dispatched, crop_only: bool,
    alternate_flat: bool, same_eye_guide: Option<AlternateGuide>,
) {
    let native_fg = !alternate_flat && crate::vr::active() && crate::vr::native_stereo() && crate::vr::native_dlss();
    let native_stamp = same_eye_guide.as_ref().map(|g|g.stamp).filter(|_|native_fg);
    let vr_needs_depth = native_fg || (crate::vr::active() && crate::vr::needs_depth_copy());
    // A copy shortage is a break in FG history, never a lost real eye.
    let missing = || native_fg.then(|| {
        let mut meta = alternate_snapshot(d, crop_only, false, || None);
        meta.motion_stamp = native_stamp;
        meta
    });
    // Preserve the eye and pose stamped on this exact render, even when
    // recording is deferred or no usable same-eye motion was available.
    if alternate_flat {
        // Use the route sampled when this upscale began. Drop the stamp
        // in submission order even if tracking resumes during recording.
        stage_vr_guide(title_list, None);
    } else if !vr_needs_depth && crate::vr::active() && crate::vr::alternate_selected() {
        let stamp = same_eye_guide.as_ref().map(|g| g.stamp);
        // Preserve the camera used for this very SR solve. Reading the live
        // camera again in the display worker would mix eye or pose tags.
        let camera = same_eye_guide.as_ref().and_then(|g| g.camera);
        let use_motion = stamp.and_then(|s| s.middle).is_some()
            && (!crate::vr::native_stereo() || crate::vr::native_rate() > 1);
        let mut snapshot = alternate_snapshot(d, crop_only, use_motion, || {
            same_eye_guide.and_then(|g| g.cabin).or_else(|| copy_alternate_motion(list, d))
        });
        snapshot.motion_stamp = stamp;
        snapshot.cam_mtx = camera;
        if snapshot.motion.is_some() {
            snapshot.depth = copy_hybrid_depth(list, d);
        }
        stage_vr_guide(title_list, Some(snapshot));
    }
    let epoch = capture_epoch();
    if epoch.is_none() && !vr_needs_depth {
        return;
    }
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let (Some(depth), Some(vectors)) = (crate::resource::host_copy(d.depth), crate::resource::host_copy(d.vectors)) else {
        if vr_needs_depth {
            stage_vr_guide(title_list, missing());
        }
        if let Some(epoch) = epoch {
            missed_upscale_for(epoch, Some(title_list));
        }
        return;
    };
    use crate::barriers::{ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE, around, holds, record_textures};
    let (mut read, mut restore) = (Vec::new(), Vec::new());
    let distinct_vectors = (depth.texture != vectors.texture).then_some(&vectors);
    for source in std::iter::once(&depth).chain(distinct_vectors) {
        // HostList::uses manages legacy states for layer-owned resources.
        if source.rest().is_some() {
            continue;
        }
        let result = guide_transitions(source.shape(), |i| list.layout_of_now(source, i), |sub, layout| {
            let [mut to, mut back] = around(&source.texture, sub, layout, ACCESS_COPY_SOURCE);
            if holds(layout, ACCESS_SHADER_RESOURCE) {
                to.access[0] = ACCESS_SHADER_RESOURCE;
                back.access[1] = ACCESS_SHADER_RESOURCE;
            }
            read.push(to);
            restore.push(back);
        });
        if result.is_none() {
            if vr_needs_depth {
                stage_vr_guide(title_list, missing());
            }
            if let Some(epoch) = epoch {
                missed_upscale_for(epoch, Some(title_list));
            }
            return;
        }
    }
    list.uses(d.depth, &depth, ACCESS_COPY_SOURCE);
    list.uses(d.vectors, &vectors, ACCESS_COPY_SOURCE);
    list.flush_pending_barriers();
    record_textures(&list.list, &read);
    let (depth,vectors) = (&depth.texture,&vectors.texture);
    if vr_needs_depth {
        if let Some(vr_depth) = crate::host::host().and_then(|host| crate::vr::record_vr_copy(&host.device, &list.list, depth, false)) {
            list.hold(Box::new(vr_depth.clone()));
            let cam = current_camera();
            let near = d.planes[0].min(d.planes[1]);
            let far = d.planes[0].max(d.planes[1]);
            let game_pitch_rad = cam.and_then(|c| {
                let fwd_up = c.matrix[1][2];
                let p = fwd_up.clamp(-1.0, 1.0).asin();
                p.is_finite().then_some(p)
            });
            // Raw AER vectors map current pixels to the previous (opposite) eye.
            let afw = crate::vr::afw_enabled();
            let pd = afw && crate::vr::pd_fg_selected();
            let guide_reset = reset_vr_guides(d.reset, crop_only, pd || native_fg);
            // In dual pass both resources are already in COPY_SOURCE here.
            // Raw motion references the previous simulation tick of the same eye.
            let motion = if (afw || native_stamp.is_some()) && !guide_reset && !d.vectors_at_output
                && d.vectors_scale.iter().all(|s| s.is_finite())
                && crate::vr::valid_afw_vectors(vectors, d.render)
            {
                crate::host::host().and_then(|h| crate::vr::record_vr_copy(&h.device, &list.list, vectors, true))
            } else {
                None
            };
            if let Some(mv) = &motion {
                list.hold(Box::new(mv.clone()));
            }
            if pd {
                if guide_reset {
                    GUIDE_RESET.fetch_add(1, Relaxed);
                } else if motion.is_none() {
                    GUIDE_UNAVAILABLE.fetch_add(1, Relaxed);
                } else if crop_only {
                    CROP_KEPT.fetch_add(1, Relaxed);
                }
            }
            let snapshot = crate::vr::DepthSnapshot {
                reset: guide_reset,
                motion, motion_stamp: native_stamp,
                jitter: d.jitter.map(|j| if j.is_finite() { j.clamp(-1.0, 1.0) } else { 0.0 }),
                vectors_jittered: d.vectors_jittered,
                motion_scale: d.vectors_scale.map(|s| if s == 0.0 { 1.0 } else { s }),
                depth: Some(vr_depth),
                render: d.render,
                near,
                far,
                fov_rad: d.fov,
                depth_inverted: d.depth_inverted,
                game_pitch_rad,
                cam_mtx: if native_fg { native_stamp.and_then(crate::vr::dual::fg_camera) } else { cam.map(|c| c.matrix) },
                seq: 0,
            };
            // Always stage depth guides in GPU submission order across ALL VR modes so
            // deferred command-list workers recording frame N+1 never overwrite frame N's
            // depth buffer or stamped pose before Present (which causes 1-frame wobble).
            stage_vr_guide(title_list, Some(snapshot));
        } else {
            stage_vr_guide(title_list, missing());
        }
    }
    let Some(epoch) = epoch else {
        record_textures(&list.list, &restore);
        return;
    };
    let vectors_src = d.host_vectors.as_ref().unwrap_or(vectors);
    let Some(copies) = input_copies(epoch, depth, vectors_src) else {
        record_textures(&list.list, &restore);
        missed_upscale_for(epoch, Some(title_list));
        return;
    };


    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        if let Some(hv) = d.host_vectors.as_ref() {
            list.list.ResourceBarrier(&[
                transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(hv, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.list.CopyResource(&copies.depth, depth);
            list.list.CopyResource(&copies.vectors, hv);
            list.list.ResourceBarrier(&[
                transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                transition(hv, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        } else {
            list.list.ResourceBarrier(&[
                transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            list.list.CopyResource(&copies.depth, depth);
            list.list.CopyResource(&copies.vectors, vectors);
            list.list.ResourceBarrier(&[
                transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
                transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            ]);
        }
    }
    record_textures(&list.list, &restore);
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    // COPIED resets at each diagnostics report and cannot identify a frame.
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let nr_epoch = crate::dlss::nr::epoch();
    let serial = if nr_epoch == 0 { 0 } else { SERIAL.fetch_add(1, Relaxed) + 1 };
    let inputs = Inputs {
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        per_eye_vectors: d.host_vectors.is_some(),
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
        consumed: crate::framewarp::snapshot_consumed(),
        serial,
        nr_epoch,
    };
    let warp = crate::framewarp::active().then(|| {
        let view = inputs.camera.as_ref().filter(|_| !inputs.reset).and_then(|c| View::of(c, &inputs));
        (view, inputs.consumed)
    });
    pending_input(epoch, Some(title_list), Some(inputs), warp);
}

/// A miss replaces only this recording. An abandoned list cannot erase
/// a previous submission, and a missing list publishes no queue entry.
pub(crate) fn missed_upscale(title_list: Option<This>) {
    if let Some(list) = title_list && crate::vr::active() {
        stage_vr_guide(list, None);
    }
    if let Some(epoch) = capture_epoch() {
        missed_upscale_for(epoch, title_list);
    }
}

fn missed_upscale_for(epoch: u64, title_list: Option<This>) {
    let warp = crate::framewarp::active().then(|| (None, crate::framewarp::snapshot_consumed()));
    pending_input(epoch, title_list, None, warp);
}

#[derive(Debug, PartialEq, Eq)]
enum Publication {
    Stale,
    Accepted { cut: bool },
}

fn pending_input(
    epoch: u64,
    title_list: Option<This>,
    mut inputs: Option<Inputs>,
    warp: Option<(Option<View>, crate::framewarp::ConsumedInput)>,
) -> Publication {
    let key = title_list.filter(|list| !list.is_null()).map_or(0, |list| crate::list::submitted_as(list) as usize);
    publish_current(&PENDING, &INPUT_EPOCH, epoch, wants_inputs, |pending| {
        CAPTURE_DIRTY.store(true, Release);
        let cut = if key == 0 {
            true
        } else {
            let prior = pending.iter_mut().find(|(k, _)| *k == key).map(|(_, item)| item);
            carry_reset(prior, &mut inputs, |i| &mut i.reset);
            let cut = inputs.as_ref().is_none_or(|i| i.reset);
            record_pending(pending, key, inputs);
            PENDING_ANY.store(true, Relaxed);
            cut
        };
        if let Some((view, consumed)) = warp {
            crate::framewarp::publish_view(view.filter(|_| !cut), consumed);
        }
        cut
    })
}

fn publish_current<T>(
    lock: &Mutex<T>,
    epoch: &AtomicU64,
    captured: u64,
    demand: impl FnOnce() -> bool,
    publish: impl FnOnce(&mut T) -> bool,
) -> Publication {
    let Some(mut pending) = current_inputs(lock, epoch, captured) else {
        return Publication::Stale;
    };
    if !demand() {
        return Publication::Stale;
    }
    let cut = publish(&mut pending);
    Publication::Accepted { cut }
}

fn discard_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize) {
    pending.retain(|(k, _)| *k != key);
}

/// A discarded recording never reaches submitted(). Its pointer can be
/// reused for a list with no upscale at all, including a recycled back list.
pub(crate) fn discard_recording(list: This) {
    if VR_PENDING_ANY.load(std::sync::atomic::Ordering::Acquire) {
        let mut pending = held(&VR_PENDING);
        discard_pending(&mut pending, list as usize);
        VR_PENDING_ANY.store(!pending.is_empty(), std::sync::atomic::Ordering::Release);
    }
    if PENDING_ANY.load(Relaxed) {
        let mut pending = held(&PENDING);
        let before = pending.len();
        discard_pending(&mut pending, list as usize);
        if pending.len() < before {
            UNSUBMITTED.fetch_add(1, Relaxed);
        }
        PENDING_ANY.store(!pending.is_empty(), Relaxed);
    }
}

fn record_pending<T>(pending: &mut Vec<(usize, Option<T>)>, key: usize, inputs: Option<T>) {
    // One entry per live recording, removed at submit, list reset or drop.
    // The copy pool limits the GPU resources. Misses still need their list
    // identity, since other recordings can be submitted first or abandoned.
    discard_pending(pending, key);
    pending.push((key, inputs));
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    submit_vr_guides(lists);
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    submit_pending(&mut pending, lists, |mut inputs| {
        let mut submitted = held(&SUBMITTED);
        // A dispatch no present took: its reset still counts.
        carry_reset(submitted.as_mut(), &mut inputs, |i| &mut i.reset);
        *submitted = Some(inputs);
    });
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

fn submit_pending<T>(pending: &mut Vec<(usize, Option<T>)>, lists: &[This], mut submit: impl FnMut(Option<T>)) {
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            submit(pending.remove(i).1);
        }
    }
}

/// Snapshot of the current frame's depth + motion vectors for post-tonemap DLSS-NR (DLSS 5).
pub(crate) struct VrNrInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) render: [u32; 2],
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) depth_inverted: bool,
    pub(crate) reset: bool,
}

/// Peeks the last submitted frame's depth and motion vector copies (resting in [`INPUT_REST`])
/// without consuming `SUBMITTED`, so frame generation still consumes them right after DLSS-NR.
pub(crate) fn peek_nr_inputs() -> Option<VrNrInputs> {
    let submitted = held(&SUBMITTED);
    let inp = submitted.as_ref()?.as_ref()?;
    Some(VrNrInputs {
        depth: inp.copies.depth.clone(),
        vectors: inp.copies.vectors.clone(),
        render: inp.render,
        vectors_size: inp.vectors_size,
        vectors_scale: inp.vectors_scale,
        depth_inverted: inp.depth_inverted,
        reset: inp.reset,
    })
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// What neural rendering ([`crate::dlss::nr`]) reads of the frame the title
/// presents next.
pub(crate) struct NrInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    /// The part of the depth texture the frame uses.
    pub(crate) render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    /// Which dispatch they are of ([`Inputs::serial`]).
    pub(crate) serial: u64,
    /// The share of the copies: kept until the list that names them has
    /// run, or the pool writes them again.
    pub(crate) hold: Box<dyn std::any::Any + Send>,
}

/// The inputs of the last frame submitted, for neural rendering, which
/// runs at the present before any generator or Frame Warp: left where they
/// are, for the generator or warp that takes them at the same present, and
/// taken where none will (so a reset no present took is not counted
/// twice). Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn peek_for_nr(epoch: u64) -> Option<NrInputs> {
    let taken_later = crate::xefg::presents()
        || wanted().1 != 0
        || generated_each() != 0
        || crate::framewarp::active();
    read_nr(&mut held(&SUBMITTED), taken_later, |i| {
        if i.nr_epoch != epoch {
            return None;
        }
        Some(NrInputs {
            depth: i.copies.depth.clone(),
            vectors: i.copies.vectors.clone(),
            render: i.render,
            vectors_size: i.vectors_size,
            vectors_scale: i.vectors_scale,
            reset: i.reset,
            depth_inverted: i.depth_inverted,
            serial: i.serial,
            hold: Box::new(i.copies.clone()),
        })
    })
}

// Preserve both the input and an explicit miss for a later consumer.
// In particular take_submitted must still notify Frame Warp on a miss.
fn read_nr<T, R>(submitted: &mut Option<Option<T>>, shared: bool, read: impl FnOnce(&T) -> Option<R>) -> Option<R> {
    let result = submitted.as_ref().and_then(Option::as_ref).and_then(read);
    if !shared {
        *submitted = None;
    }
    result
}

pub(crate) fn release_nr_inputs() {
    TRIM.store(true, Release);
    clean_idle_inputs();
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = take_submitted()?;
    let camera = i
        .camera
        .as_ref()
        .and_then(|c| View::of(c, &i))
        .map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// Takes the submitted upscaler depth + camera inputs for Reflex 2 Frame Warp
/// when frame generation is not consuming them.
pub(crate) fn take_for_framewarp() -> Option<crate::framewarp::WarpFrameInputs> {
    let i = take_submitted()?;
    let view = i.camera.as_ref().and_then(|c| View::of(c, &i))?;
    Some(crate::framewarp::WarpFrameInputs {
        depth: i.copies.depth.clone(),
        depth_size: i.render,
        depth_inverted: i.depth_inverted,
        reset: i.reset,
        view,
        consumed: i.consumed,
    })
}

/// Warped HUDless texture produced inside `streamline_frame` when Frame Warp is
/// active alongside DLSS FG / MFG-Unlocker, consumed immediately by `host::present`
/// so Streamline's `HUDLessColor` tag and the swapchain backbuffer stay identical.
static SL_WARPED: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

pub(crate) fn take_streamline_warped() -> Option<ID3D12Resource> {
    held(&SL_WARPED).take()
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        Self::of_dispatch(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    pub(crate) fn of_dispatch(camera: &Camera, planes: [f32; 2], dispatch_fov: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(dispatch_fov))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    // On a reset both transforms must use the current camera, even if a
    // previous present left a view behind (vaststudios #672, e52c97c1).
    fn set_history(&self, constants: &mut crate::streamline::Constants, earlier: Option<&View>, reset: bool) -> bool {
        let previous = earlier.filter(|_| !reset);
        let before = previous.unwrap_or(self);
        constants.clip_to_prev_clip = single(&self.clip_to_clip_of(before));
        constants.prev_clip_to_clip = single(&before.clip_to_clip_of(self));
        constants.reset = u8::from(previous.is_none());
        previous.is_none()
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
}

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

/// What FSR's context is made for: one is made again when any of it
/// changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]).
    flags: u32,
}

const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

struct NgxDlssFeature {
    handle: usize,
    params: usize,
    made_for: Made,
}

impl Drop for NgxDlssFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: handle and params allocated by NGX and retired after GPU completion.
        unsafe {
            let _ = (ngx.release)(self.handle as *mut std::ffi::c_void);
            (ngx.destroy)(self.params as *mut crate::dlss::Params);
        }
    }
}

/// FSR's context, AMD's runtime's, and what it was made for.
struct Feature {
    context: crate::fsrfg::Context,
    made_for: Made,
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

// As in dlss/nr.rs, a removed device completes no work, even at sent zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Finished(u64);

fn completion(value: u64) -> Option<Finished> {
    (value != u64::MAX).then_some(Finished(value))
}

fn next_signal(sent: u64) -> Option<u64> {
    sent.checked_add(1).filter(|&n| n != u64::MAX)
}

fn retire_completed<T>(holds: &mut Vec<(u64, T)>, finished: Finished) {
    holds.retain(|(target, _)| *target > finished.0);
}

#[derive(Debug, PartialEq, Eq)]
enum ResizeError {
    Removed(usize),
    TimedOut([u64; 2]),
}

// Sample time before observing both owners so the boundary always gets a final poll.
fn preflight(
    sent: [u64; 2],
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut observe: impl FnMut() -> [u64; 2],
    mut sleep: impl FnMut(Duration),
) -> Result<[Finished; 2], ResizeError> {
    loop {
        let at = now();
        let values = observe();
        let done = [
            completion(values[0]).ok_or(ResizeError::Removed(0))?,
            completion(values[1]).ok_or(ResizeError::Removed(1))?,
        ];
        if done[0].0 >= sent[0] && done[1].0 >= sent[1] {
            return Ok(done);
        }
        if at >= deadline {
            return Err(ResizeError::TimedOut(values));
        }
        sleep((deadline - at).min(Duration::from_micros(200)));
    }
}

#[derive(Default)]
struct Cadence {
    arrival: Option<Instant>,
    interval: Option<Duration>,
    kept: Option<Instant>,
    paired: bool,
}

impl Cadence {
    fn arrive(&mut self, now: Instant, focused: bool) -> Option<Duration> {
        if !focused {
            *self = Self::default();
            return None;
        }
        let step = now.saturating_duration_since(self.arrival.replace(now)?);
        if step > Duration::from_millis(100) {
            *self = Self { arrival: Some(now), ..Self::default() };
            return None;
        }
        let sample = step.max(Duration::from_millis(4));
        self.interval = Some(self.interval.map_or(sample, |prev| (prev + sample) / 2));
        Some(step)
    }

    fn permit(&self, now: Instant, caught_up: bool) -> bool {
        let Some(interval) = self.interval else { return false };
        if caught_up { return false; }
        let Some(kept) = self.kept else { return true };
        let elapsed = now.saturating_duration_since(kept);
        let tolerance = interval / 4;
        // A real-only recovery breaks the pair. Its next arrival may be a
        // full interval later, so only enforce the lower bound in that case.
        elapsed >= tolerance && (!self.paired || elapsed <= interval - tolerance)
    }

    fn earliest_real(&self) -> Option<Instant> {
        self.kept?.checked_add(self.interval? / 4)
    }
}

#[derive(Clone, Copy, Debug)]
enum Show {
    NotSubmitted,
    Called { entered: Instant, returned: Instant, hr: i32 },
}

impl Show {
    fn due(self, interval: Duration) -> Option<Instant> {
        match self {
            Self::Called { entered, hr: 0, .. } => entered.checked_add(interval / 2),
            _ => None,
        }
    }
}

fn focused_window(swap_chain: &IDXGISwapChain3) -> bool {
    // SAFETY: query the live chain and compare window handles without taking focus.
    unsafe {
        swap_chain.GetHwnd().ok().is_none_or(|hwnd| {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            fg.0.is_null() || fg == hwnd
        })
    }
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    owner: Generator,
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    pictures: [Option<Arc<Pictures>>; 2],
    feature: Option<Arc<Feature>>,
    /// Direct NGX DLSS-G per-eye feature slots for VR (so Left and Right eyes keep independent history).
    vr_ngx_features: [Option<Arc<NgxDlssFeature>>; 2],
    vr_eye_earlier: [Option<View>; 2],
    vr_eye_poses: [Option<(u32, [f32; 4], [f32; 4])>; 2],
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    warp_field: Option<crate::framewarp::field::Field>,
    field_refused: bool,
    stretched: Option<(ID3D12Resource, [u32; 2], i32)>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times and eye index.
    waiting: VecDeque<(Instant, Shown, Option<usize>)>,
    cadence: Cadence,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: [bool; 2],
    failures: u32,
    kept_failures: u32,
    /// When the first generated picture of the current frame is ready on the GPU,
    /// shift the waiting queue by the GPU generation time so `Generated` and `Kept`
    /// stay evenly spaced instead of bunching into short/long double-pulses.
    anchor: Option<(u64, Instant)>,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();

impl Presenting {
    fn new(owner: Generator, host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            owner,
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            pictures: [None, None],
            feature: None,
            vr_ngx_features: [None, None],
            vr_eye_earlier: [None, None],
            vr_eye_poses: [None, None],
            refused: None,
            warp_field: None,
            field_refused: false,
            stretched: None,
            retiring: Vec::new(),
            waiting: VecDeque::new(),
            cadence: Cadence::default(),
            earlier: None,
            anew: [true, true],
            failures: 0,
            kept_failures: 0,
            anchor: None,
        })
    }

    fn observe(&self) -> u64 {
        // SAFETY: a live fence belonging to this owner.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn reap(&mut self) -> u64 {
        let value = self.observe();
        let Some(done) = completion(value) else {
            crate::host::fail(format_args!("{:?} reap: device removed, sent {}, observed {value}", self.owner, self.sent));
        };
        if self.owner == Generator::Dlss {
            crate::framewarp::finish_private(&self.fence, done.0);
        }
        retire_completed(&mut self.retiring, done);
        done.0
    }

    fn release_images(&mut self) {
        self.pictures = [None, None];
        self.warp_field = None;
        self.stretched = None;
    }

    fn resize_ready(&mut self, done: Finished) {
        retire_completed(&mut self.retiring, done);
        if !self.waiting.is_empty() {
            CANCELED.fetch_add(self.waiting.len() as u64, Relaxed);
            self.waiting.clear();
        }
        self.anchor = None;
        self.reset_cadence();
        self.release_images();
        self.vr_ngx_features = [None, None];
        self.vr_eye_poses = [None, None];
        self.field_refused = false;
        self.feature = None;
        self.refused = None;
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        self.run_if(host, record, |_| true)
    }

    fn run_if(
        &mut self,
        host: &Host,
        record: impl FnOnce(&ID3D12GraphicsCommandList),
        submit: impl FnOnce(&Cadence) -> bool,
    ) -> bool {
        let finished = self.reap();
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0 })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // SAFETY: the list's last run has finished and `record` records into an open list.
        let recorded = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                record(&own.list);
                own.list.Close()
            })()
        };
        if let Err(error) = recorded {
            tracing::warn!(%error, "frame generation: a list of ours did not record");
            return false;
        }
        // Recording the back-buffer copy may itself have missed the spacing window.
        if !submit(&self.cadence) {
            return false;
        }
        // The queue may have accepted the list before signaling failed.
        // Its resources cannot be reclaimed without a completion fence.
        let Some(next) = next_signal(self.sent) else {
            crate::host::fail(format_args!("{:?} signal exhausted at {}", self.owner, self.sent));
        };
        if let Err(error) = time_hitch(HITCH_FG_SUBMIT, || host.run_own(&own.list, &self.fence, next)) {
            crate::host::fail(format_args!("frame generation: a submitted list could not be tracked ({error})"));
        }
        self.sent = next;
        own.sent = self.sent;
        true
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Shows one of our pictures: put into the swap chain's buffer on a
    /// list of ours, with the planes over it, then presented.
    fn show(&mut self, host: &Host, shown: Shown, eye_opt: Option<usize>) -> Show {
        let eye = eye_opt.unwrap_or(0);
        let Some(pictures) = self.pictures[eye].clone() else { return Show::NotSubmitted };
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        let (fg_age_ms, fg_frac) = match shown {
            Shown::Kept => (0u64, 1.0_f32),
            Shown::Generated(i) => {
                let n = pictures.generated.len();
                let step_ms = self.cadence.interval.unwrap_or(Duration::from_micros(33_333)).as_secs_f32() * 1000.0;
                let age = ((n - i) as f32 / (n + 1) as f32 * step_ms).round() as u64;
                let frac = (i as f32 + 1.0) / (n as f32 + 1.0);
                (age, frac)
            }
        };
        let exact_q = self.vr_eye_poses[eye].map(|(space, qp, qc)| {
            let pose = if matches!(shown, Shown::Kept) {
                qc
            } else {
                // When the head is nearly still (< 0.12 deg between real frames), lock the
                // generated frame's ATW reference pose to `qc` so real and generated frames
                // don't alternate poses every 14 ms while looking straight ahead.
                let dot = (qp[0] * qc[0] + qp[1] * qc[1] + qp[2] * qc[2] + qp[3] * qc[3]).abs();
                if dot > 0.999_999_4 {
                    qc
                } else {
                    crate::vr::nlerp_pose(qp, qc, fg_frac)
                }
            };
            (space, pose)
        });
        if crate::vr::active() && !crate::overlay::menu_shown() && crate::vr::should_skip_desktop_present() {
            let entered = Instant::now();
            let ui = pictures.over.first().map(|(r, _)| (r, OVER_REST));
            crate::vr::submit_frame_eye(host, source, PICTURE_REST, ui, DXGI_FORMAT(pictures.made_for.2), fg_age_ms, fg_frac, eye_opt, exact_q);
            crate::overlay::perf::presented();
            ATTEMPTS.fetch_add(1, Relaxed);
            if matches!(shown, Shown::Generated(_)) {
                GENERATED_PRESENTED.fetch_add(1, Relaxed);
            }
            PRESENTED.fetch_add(1, Relaxed);
            return Show::Called { entered, returned: Instant::now(), hr: 0 };
        }
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return Show::NotSubmitted };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not.
        let whole = [pictures.made_for.0, pictures.made_for.1] == size;
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        let ran = self.run_if(host, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                if whole {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                if !whole || !pictures.over.is_empty() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        crate::planes::record(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false);
                    }
                    for (plane, viewed) in &pictures.over {
                        crate::planes::record(host, list, &back, size, format, plane, *viewed, true);
                    }
                }
                if crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        }, |cadence| crate::vr::active() || shown == Shown::Kept || cadence.permit(Instant::now(), false));
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        if !ran {
            return Show::NotSubmitted;
        }
        if crate::vr::active() {
            if !crate::overlay::menu_shown() {
                let ui = pictures.over.first().map(|(r, _)| (r, OVER_REST));
                crate::vr::submit_frame_eye(host, source, PICTURE_REST, ui, DXGI_FORMAT(pictures.made_for.2), fg_age_ms, fg_frac, eye_opt, exact_q);
            } else {
                crate::vr::submit_frame_eye(host, &back, D3D12_RESOURCE_STATE_PRESENT, None, format, fg_age_ms, fg_frac, eye_opt, exact_q);
            }
        }
        let _zone = larp_tracy::zone!("frame generation: swap chain Present");
        let (sync_interval, flags) = crate::host::present_params();
        let entered = Instant::now();
        // SAFETY: the submitted list fills the current buffer of this swap chain.
        let hr = unsafe { self.swap_chain.Present(sync_interval, flags) };
        let returned = Instant::now();
        crate::host::note_hitch_us(HITCH_FG_PRESENT, returned.duration_since(entered).as_micros() as u64);
        crate::host::presented(hr);
        ATTEMPTS.fetch_add(1, Relaxed);
        if hr.0 == 0 && matches!(shown, Shown::Generated(_)) {
            GENERATED_PRESENTED.fetch_add(1, Relaxed);
        }
        match hr.0 {
            0 => &PRESENTED,
            n if n > 0 => &STATUS,
            _ => &ERRORS,
        }.fetch_add(1, Relaxed);
        tracing::trace!(?entered, ?returned, kept = shown == Shown::Kept, hr = hr.0, "FSR Present");
        Show::Called { entered, returned, hr: hr.0 }
    }

    fn cut(&mut self) {
        self.earlier = None;
        self.vr_eye_earlier = [None, None];
        self.anew = [true, true];
    }

    fn reset_cadence(&mut self) {
        self.cut();
        self.cadence = Cadence::default();
        self.kept_failures = 0;
    }

    fn real_only(&mut self, host: &Host, eye_opt: Option<usize>, reason: &'static str) -> bool {
        tracing::trace!(reason, "FSR real frame only");
        self.cut();
        if !crate::vr::active()
            && let Some(at) = self.cadence.earliest_real()
        {
            wait_for_picture(at);
        }
        self.kept(host, eye_opt, false)
    }

    fn kept(&mut self, host: &Host, eye_opt: Option<usize>, paired: bool) -> bool {
        match deliver_kept(paired, || self.show(host, Shown::Kept, eye_opt)) {
            Show::Called { entered, hr, .. } => {
                self.cadence.kept = Some(entered);
                self.cadence.paired = paired && hr == 0;
                self.kept_failures = if hr < 0 { self.kept_failures.saturating_add(1) } else { 0 };
                if self.kept_failures >= FAILURES_TO_GIVE_UP {
                    give_up(self.owner, format_args!("repeated real Present failures ({hr})"));
                }
                if hr != 0 {
                    self.cut();
                    UNDELIVERED.fetch_add(1, Relaxed);
                    tracing::warn!(hr, "FSR real Present did not succeed, suppressing replay");
                }
                true
            }
            Show::NotSubmitted => {
                self.cut();
                if paired {
                    UNDELIVERED.fetch_add(1, Relaxed);
                    give_up(self.owner, format_args!("kept picture undelivered after retry"));
                }
                false
            }
        }
    }

    // Both claimants hold PRESENTING through the deadline and DXGI call.
    fn catch_up(&mut self, host: &Host) -> bool {
        self.anchor = None;
        if self.waiting.is_empty() {
            return false;
        }
        self.reap();
        let waiting = std::mem::take(&mut self.waiting);
        let mut showed_kept = false;
        for (due, shown, eye_opt) in waiting {
            match shown {
                Shown::Generated(_) => {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Shown::Kept => {
                    if !crate::vr::active() {
                        wait_for_picture(due);
                    }
                    LATE.fetch_add(1, Relaxed);
                    tracing::trace!(?due, wake = ?Instant::now(), "FSR kept picture claimed by title");
                    self.kept(host, eye_opt, true);
                    showed_kept = true;
                }
            }
        }
        showed_kept
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, eye: usize, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
        if let Some(p) =
            self.pictures[eye].as_ref().filter(|p| p.made_for == key && p.generated.len() == count && p.over_for == over_for)
        {
            return Some(p.clone());
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let over = over_descs
            .into_iter()
            .zip(over)
            .map(|(mut desc, plane)| {
                desc.Alignment = 0;
                desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                Some((texture(&desc, OVER_REST)?, plane.1))
            })
            .collect::<Option<Vec<_>>>()?;
        let made = Arc::new(Pictures { kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures[eye].replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

/// Makes FSR's context for `made`.
fn make_feature(made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let context = crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags);
    memory("right after the frame generation feature is made");
    let context = match context {
        Ok(context) => context,
        Err(why) => {
            tracing::error!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                "FSR frame generation: {why}; the title's frames are presented as they are"
            );
            return None;
        }
    };
    FEATURES.fetch_add(1, Relaxed);
    crate::host::note_feature(crate::host::MADE_FG);
    *held(&FSR_RUNS) = Some(context.provider.clone());
    tracing::info!(
        picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
        render = format_args!("{}x{}", render[0], render[1]),
        flags = format_args!("{:#x}", made.flags),
        version = %context.provider,
        card_memory_mb = context.memory / (1 << 20),
        "FSR frame generation: context made"
    );
    Some(Feature { context, made_for: made })
}

/// Makes a direct NGX DLSS-G feature on `list` for PCVR frame generation.
fn make_ngx_dlss_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<NgxDlssFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: NGX parameter allocation under `crate::dlss::lock()`.
    let alloc = unsafe { (ngx.allocate)(&mut params) };
    if !crate::dlss::succeeded(alloc) || params.is_null() {
        return None;
    }
    let map = crate::dlss::Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", made.picture.0);
    map.set_u32(c"Height", made.picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", made.picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", made.render[0]);
    map.set_u32(c"DLSSG.InternalHeight", made.render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    let mut handle = std::ptr::null_mut();
    // SAFETY: open D3D12 command list and live NGX parameter map.
    let res = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    if !crate::dlss::succeeded(res) || handle.is_null() {
        unsafe { (ngx.destroy)(params) };
        tracing::warn!(result = format_args!("{res:#x}"), "vr: NGX DLSS-G feature creation failed");
        return None;
    }
    FEATURES.fetch_add(1, Relaxed);
    crate::host::note_feature(crate::host::MADE_FG);
    tracing::info!(
        picture = format_args!("{}x{} format {}", made.picture.0, made.picture.1, made.picture.2),
        render = format_args!("{}x{}", made.render[0], made.render[1]),
        "vr: NGX DLSS-G feature made for OpenXR"
    );
    Some(NgxDlssFeature { handle: handle as usize, params: params as usize, made_for: made })
}

#[allow(clippy::too_many_arguments)]
fn evaluate_ngx_dlss(
    list: &ID3D12GraphicsCommandList,
    feature: &NgxDlssFeature,
    pictures: &Pictures,
    inputs: &Inputs,
    view: &View,
    earlier: Option<&View>,
    count: u32,
    index: u32,
    reset: bool,
    post_afw: bool,
    native_pixels: bool,
) -> Result<(), String> {
    let Some(ngx) = crate::dlss::ngx() else {
        return Err("NGX not ready".to_owned());
    };
    let to_f32 = |m: &M4| -> [[f32; 4]; 4] { m.map(|r| r.map(|v| v as f32)) };
    let to_clip = to_f32(&view.to_clip);
    let from_clip = to_f32(&view.from_clip);
    let identity: [[f32; 4]; 4] = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let (clip_to_earlier, earlier_to_clip) = match earlier {
        Some(prev) => (to_f32(&view.clip_to_clip_of(prev)), to_f32(&prev.clip_to_clip_of(view))),
        None => (identity, identity),
    };
    let [right, up, forward, at] = view.axes();
    let width = inputs.render[0].max(1) as f32;
    let height = inputs.render[1].max(1) as f32;
    // When `stereo_mvec` provides exact per-eye reprojected motion vectors in Synced Sequential Stereo
    // and OFXR is on `Auto` (`0`), feed them directly to DLSS-G instead of zeroing MVs to Optical-Flow-only,
    // eliminating Optical Flow foreground edge halos on generated frames!
    let vr_ofa = if post_afw {
        true // AFW vectors cross eyes. Use only same-eye optical flow for interpolation.
    } else if inputs.per_eye_vectors && (native_pixels || crate::vr::ofxr_mode() == 0) {
        false
    } else {
        crate::vr::ofxr_use_optical_flow()
    };
    let _held = crate::dlss::lock();
    let map = crate::dlss::Map { params: feature.params as *mut crate::dlss::Params, layout: ngx.layout };
    map.set_resource(c"DLSSG.Backbuffer", pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(c"DLSSG.HUDLess", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", earlier_to_clip.as_ptr().cast());
    map.set_f32(c"DLSSG.JitterOffsetX", 2.0 * inputs.jitter[0] / width);
    map.set_f32(c"DLSSG.JitterOffsetY", -2.0 * inputs.jitter[1] / height);
    if vr_ofa {
        map.set_f32(c"DLSSG.MvecScaleX", 0.0);
        map.set_f32(c"DLSSG.MvecScaleY", 0.0);
    } else {
        // Native and Alternate supply same-eye render-pixel displacements to direct NGX.
        // Preserve the SR conversion to pixels. A second division by the grid
        // extent made even a fast pan indistinguishable from near-zero motion.
        let mv_scale = if native_pixels {
            inputs.vectors_scale
        } else {
            // Other producers retain their existing unit convention.
            [0, 1].map(|i| {
                let s = inputs.vectors_scale[i];
                (if s == 0.0 { 1.0 } else { s }) / inputs.vectors_size[i].max(1) as f32
            })
        };
        map.set_f32(c"DLSSG.MvecScaleX", mv_scale[0]);
        map.set_f32(c"DLSSG.MvecScaleY", mv_scale[1]);
    }
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, vec) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, v) in names.into_iter().zip(vec) {
            map.set_f32(name, v);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(c"DLSSG.ColorBuffersHDR", u32::from(pictures.made_for.2 == 10));
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", u32::from(!vr_ofa));
    map.set_u32(c"DLSSG.Reset", u32::from(reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    for (base, dims, size) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(dims[0], size[0]);
        map.set_u32(dims[1], size[1]);
    }
    // SAFETY: open host list, live NGX DLSS-G feature and parameter map.
    let res = unsafe { (ngx.evaluate)(list.as_raw(), feature.handle as *const std::ffi::c_void, map.params, std::ptr::null()) };
    if crate::dlss::succeeded(res) {
        Ok(())
    } else {
        Err(format!("NGX DLSS-G evaluate failed ({res:#x})"))
    }
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

fn keep_inputs(boundary: bool, active: u32, shared: bool, requested: u32) -> bool {
    active != 0 || shared || (!boundary && requested != 0)
}

// A generator boundary invalidates unshared history even when another
// generator is requested. Idle cleanup must also respect a pending start.
fn invalidate_inputs(boundary: bool) {
    let mut pending = held(&PENDING);
    if keep_inputs(boundary, generated_each(), shared_inputs(), wanted().1) {
        return;
    }
    if !CAPTURE_DIRTY.swap(false, Acquire) && !boundary {
        return;
    }
    INPUT_EPOCH.fetch_add(1, Release);
    let old = std::mem::take(&mut *pending);
    PENDING_ANY.store(false, Relaxed);
    let submitted = held(&SUBMITTED).take();
    crate::framewarp::clear_view();
    TRIM.store(true, Release);
    drop(pending);
    drop((old, submitted));
}

fn trim_copies<T>(pool: &Mutex<Vec<Arc<T>>>, retry: &AtomicBool, idle: impl FnOnce() -> bool) {
    let mut pool = match pool.try_lock() {
        Ok(pool) => pool,
        Err(std::sync::TryLockError::WouldBlock) => return,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
    };
    if !idle() {
        return;
    }
    let detached: smallvec::SmallVec<[Arc<T>; COPY_SLOTS]> =
        pool.extract_if(.., |pair| Arc::strong_count(pair) == 1).collect();
    retry.store(!pool.is_empty(), Release);
    drop(pool);
    drop(detached);
}

fn clean_idle_inputs() {
    if generated_each() != 0 || shared_inputs() || wanted().1 != 0 {
        return;
    }
    if CAPTURE_DIRTY.load(Acquire) {
        invalidate_inputs(false);
    }
    if TRIM.load(Acquire) {
        let epoch = INPUT_EPOCH.load(Acquire);
        trim_copies(&COPIES, &TRIM, || {
            INPUT_EPOCH.load(Acquire) == epoch && !wants_inputs() && wanted().1 == 0
        });
    }
}

/// Releases stopped FSR state only after its last submitted list finishes.
fn drop_finished(presenting: &mut Option<Presenting>) {
    if presenting.as_mut().is_some_and(|p| p.reap() >= p.sent) {
        *presenting = None;
    }
}

fn wait_for_picture(at: Instant) {
    let remaining = at.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        std::thread::sleep(remaining);
    }
}

fn deliver_kept(paired: bool, mut show: impl FnMut() -> Show) -> Show {
    let first = show();
    if paired && matches!(first, Show::NotSubmitted) { show() } else { first }
}

fn start_worker(
    slot: &OnceLock<Result<(), String>>,
    spawn: impl FnOnce() -> Result<(), String>,
) -> Result<(), &str> {
    slot.get_or_init(spawn).as_ref().map(|_| ()).map_err(String::as_str)
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(p) = presenting.as_mut() {
            // Show the last frame's own picture before the caller presents this one.
            p.catch_up(host);
        }
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        invalidate_inputs(true);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.reset_cadence();
            p.failures = 0;
        }
        None => {
            let Some(made) = Presenting::new(Generator::Fsr, host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            static PACER: OnceLock<Result<(), String>> = OnceLock::new();
            if let Err(reason) = start_worker(&PACER, || {
                let host = crate::host::host().ok_or("no gameplay host")?;
                std::thread::Builder::new().name("larp-frame-pacer".into())
                    .spawn(move || pacer(host)).map(|_| ()).map_err(|e| e.to_string())
            }) {
                give_up(generator, format_args!("pacer startup failed: {reason}"));
                return 0;
            }
            *presenting = Some(made);
        }
    }
    invalidate_inputs(true);
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: on, {wanted} generated to each frame of the title ({}x)",
        generator.name(),
        wanted + 1
    );
    wanted
}

fn selected((generator, count): (Generator, u32)) -> Option<Generator> {
    (count != 0).then_some(generator)
}

// Adapted from larp-more-better v0.9.0's FG pacer. This timer is only for
// the free-running FPS limiter. OpenXR and optical pacing have their own clocks.
fn fallback_spin(raw: Option<&str>) -> Duration {
    let us = raw.and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(750);
    Duration::from_micros(us.min(3000))
}

struct FallbackTimer(windows_sys::Win32::Foundation::HANDLE);

impl FallbackTimer {
    fn new() -> Option<Self> {
        use windows_sys::Win32::System::Threading::{
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, TIMER_ALL_ACCESS,
        };
        // SAFETY: private unnamed auto-reset timer with default security.
        let handle = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(), std::ptr::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
            )
        };
        (!handle.is_null()).then(|| Self(handle))
    }

    fn sleep_until(&self, deadline: Instant) -> bool {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::{SetWaitableTimer, WaitForSingleObject};
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        // Relative negative due time in 100 ns units. Bound the kernel wait
        // independently so timer errors never leave the presenter parked.
        let ticks = -(left.as_nanos().div_ceil(100).min(i64::MAX as u128) as i64);
        let timeout = (left.as_millis() + 2).min((u32::MAX - 1) as u128) as u32;
        // SAFETY: this thread owns the handle. No callback or repeat period.
        unsafe {
            SetWaitableTimer(self.0, &ticks, 0, None, std::ptr::null(), 0) != 0
                && WaitForSingleObject(self.0, timeout) == WAIT_OBJECT_0
        }
    }
}

impl Drop for FallbackTimer {
    fn drop(&mut self) {
        // SAFETY: the timer never leaves its thread and has no outstanding users.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

fn fallback_wait(deadline: Instant, spin: Duration, mut now: impl FnMut() -> Instant, mut sleep: impl FnMut(Instant)) {
    loop {
        let at = now();
        if at >= deadline {
            return;
        }
        if deadline - at > spin {
            sleep(deadline - spin);
        } else {
            std::hint::spin_loop();
        }
    }
}

fn pace_fallback(deadline: Instant) {
    static SPIN: OnceLock<Duration> = OnceLock::new();
    thread_local! {
        static TIMER: Option<FallbackTimer> = FallbackTimer::new();
    }
    let spin = *SPIN.get_or_init(|| fallback_spin(std::env::var("LARP_FG_SPIN_US").ok().as_deref()));
    fallback_wait(deadline, spin, Instant::now, |wake| {
        if !TIMER.with(|t| t.as_ref().is_some_and(|timer| timer.sleep_until(wake))) {
            std::thread::sleep(wake.saturating_duration_since(Instant::now()));
        }
    });
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
) -> bool {
    let arrival = Instant::now();
    crate::framewarp::finish_direct(host);
    *held(&SL_WARPED) = None;
    if crate::xefg::presents() {
        return false;
    }
    let target = wanted();
    let sl_dlss = target.0 == Generator::Dlss && !crate::vr::active();
    let next = selected(target);
    let next_sl = (next == Some(Generator::Dlss) && sl_dlss).then_some(Generator::Dlss);
    let next_presenting = (next.is_some() && !sl_dlss).then_some(target.0);
    // Resolve the old owner before starting another. Both inactive sides
    // keep draining even on the selected generator's zero-count route.
    if next_sl.is_none() && SL_EACH.load(Relaxed) != 0 {
        streamline_off();
    }
    if next_presenting.is_none() {
        let mut fsr = time_hitch(HITCH_FG_LOCK, || held(&PRESENTING));
        if fsr.is_some() && generated_each() != 0 {
            switch(&mut fsr, host, swap_chain, (window, format), (target.0, 0));
        }
        drop_finished(&mut fsr);
    }
    if next_sl.is_none()
        && let Some(side) = held(&SL_SIDE).as_mut()
        && (!side.retiring.is_empty() || side.pictures.iter().any(Option::is_some) || side.stretched.is_some() || side.warp_field.is_some())
        && side.reap() >= side.sent
    {
        side.release_images();
    }
    // VR FPS lock, with or without frame generation: when the game renders
    // faster than `refresh / N` (N = 2, 3 or 4), pace real presents to exact
    // `N * display_period` of the headset's live refresh BEFORE locking `PRESENTING`, so
    // `pacer()` can flip the generated frames on the refresh grid with no pulldown judder.
    static LAST_VR_FG_BEAT: Mutex<Option<Instant>> = Mutex::new(None);
    // Without pre-AFW frame generation the headset shows the title's frames as they come (or
    // post-AFW DLSS-FG interpolates 1 midpoint per real frame), so lock them to the headset's
    // own `xrWaitFrame` instead of a free-running timer: a timer at the same rate drifts
    // against the headset, showing some frames twice and skipping others (judder / VD SSW wobble).
    // Adapted from Rivas1985/larp-vr v0.9.12test.
    static LAST_HEADSET_SEQ: AtomicU64 = AtomicU64::new(0);
    let fg_on = target.1 > 0 || generated_each() > 0;
    // Single-image VR modes (Depth 3D, Mono) with the title's own DLSS-FG are paced the same way:
    // the real frame is released on the headset's frame, and its generated ones follow it.
    let synced = if fg_on && crate::vr::stereo_true() && !crate::vr::screen_view() {
        None
    } else {
        crate::vr::fps_lock_headset_frames()
    };
    let lock_period = crate::vr::fps_lock_period();
    if let Some(period) = lock_period
        && !crate::vr::screen_view()
        && (crate::vr::alternate_selected()
            || crate::vr::pd_fg_selected() && crate::vr::framegen::backend() != 0)
    {
        // A late optical worker may complete several xrWaitFrame calls close
        // together. Its wakeups alone cannot limit the real frame rate.
        LAST_HEADSET_SEQ.store(0, Relaxed);
        *held(&LAST_VR_FG_BEAT) = None;
        optical_pacing::pace(period, synced);
    } else if let (Some(frames), Some(lock_period)) = (synced, lock_period) {
        let last = LAST_HEADSET_SEQ.load(Relaxed);
        let now_seq = crate::vr::headset_frame_seq();
        // Late (or first) frames resync instead of hurrying to catch up.
        let reached = if last == 0 || now_seq >= last + frames {
            now_seq
        } else {
            crate::vr::wait_headset_frames(last, frames, lock_period * 2)
        };
        LAST_HEADSET_SEQ.store(reached, Relaxed);
        *LAST_VR_FG_BEAT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    } else if let Some(lock_period) = lock_period {
        LAST_HEADSET_SEQ.store(0, Relaxed);
        let beat_period = lock_period;
        let deadline = {
            let mut last = LAST_VR_FG_BEAT.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            match *last {
                Some(prev) if now.duration_since(prev) < beat_period => {
                    let target_t = prev + beat_period;
                    *last = Some(target_t);
                    Some(target_t)
                }
                _ => {
                    *last = Some(now);
                    None
                }
            }
        };
        if let Some(target_t) = deadline {
            pace_fallback(target_t);
        }
    }
    if next.is_none() {
        clean_idle_inputs();
        return false;
    }
    if sl_dlss {
        return streamline_frame(host, swap_chain, shown, over, size, window, format, plain, target.1);
    }
    let mut presenting = time_hitch(HITCH_FG_LOCK, || held(&PRESENTING));
    tracing::trace!(?arrival, acquired = ?Instant::now(), "FSR title presenter lock");
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    if crate::framewarp::active() {
        // FSR FG takes no distortion field, and this path records no warp.
        crate::framewarp::note(crate::framewarp::WarpState::BlockedByFg);
    }
    let Some(p) = presenting.as_mut() else { return false };
    let caught_up = p.catch_up(host);
    if !caught_up {
        p.reap();
    }
    if GAVE_UP[Generator::Fsr.index()].get().is_some() {
        return false;
    }
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
        p.reset_cadence();
    }
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let step = p.cadence.arrive(arrival, crate::vr::active() || focused_window(swap_chain));
    let inputs = take_submitted();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        p.cut();
        if !crate::vr::active()
            && let Some(at) = p.cadence.earliest_real()
        {
            wait_for_picture(at);
        }
        p.cadence.paired = false;
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(step) = step else {
        tracing::trace!("FSR warm-up or discontinuity, presenting real frame");
        p.cut();
        return false;
    };
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        picture,
        render: inputs.render,
        flags: crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format),
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let vr_true = crate::vr::active() && crate::vr::stereo_true();
    // The alternate mode only runs this generator for a single flat
    // stream. An untagged near plane must not split that stream in two.
    let eye = if vr_true && !crate::vr::alternate_selected() { (view.near.to_bits() & 1) as usize } else { 0 };
    let eye_opt = vr_true.then_some(eye);
    let Some(pictures) = p.pictures_for(eye, size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let earlier_view = if generator == Generator::Dlss {
        p.vr_eye_earlier[eye].clone()
    } else {
        p.earlier.clone()
    };
    let reset = p.anew[eye] || inputs.reset || earlier_view.is_none();
    if crate::vr::active() {
        let space = crate::vr::local_epoch();
        let qc = crate::vr::lookup_near_pose(view.near);
        let qp = if reset {
            qc
        } else {
            earlier_view
                .as_ref()
                .and_then(|ev| crate::vr::lookup_near_pose(ev.near))
                .or(qc)
        };
        p.vr_eye_poses[eye] = match (qp, qc) {
            (Some(a), Some(b)) => Some((space, a, b)),
            _ => None,
        };
    } else {
        p.vr_eye_poses[eye] = None;
    }
    let mut feature = if generator == Generator::Fsr {
        p.feature.clone().filter(|f| f.made_for == wanted)
    } else {
        None
    };
    let mut ngx_feature = if generator == Generator::Dlss {
        p.vr_ngx_features[eye].clone().filter(|f| f.made_for == wanted)
    } else {
        None
    };
    let mut made = None;
    let mut made_ngx = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = step.as_secs_f32() * 1000.0;
    let ran = p.run(host, |list| {
        if generator == Generator::Fsr && feature.is_none() {
            made = Some(make_feature(wanted).map(Arc::new));
            feature = made.clone().flatten();
        } else if generator == Generator::Dlss && ngx_feature.is_none() {
            made_ngx = Some(make_ngx_dlss_feature(list, wanted).map(Arc::new));
            ngx_feature = made_ngx.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let (there, from) = crate::barriers::bracket(plane.0, crate::barriers::ACCESS_COPY_SOURCE);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            for ((ours, _), plane) in pictures.over.iter().zip(over) {
                list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                list.CopyResource(ours, &plane.0.texture);
                list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            let has_active_feature = feature.is_some() || ngx_feature.is_some();
            if has_active_feature {
                let to_write: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                if let Some(feature) = &feature {
                    let [right, up, forward, position] = view.axes();
                    let frame = crate::fsrfg::Frame {
                        swap_chain,
                        depth: &inputs.copies.depth,
                        vectors: &inputs.copies.vectors,
                        picture: &pictures.kept,
                        output: &pictures.generated[0],
                        size,
                        format,
                        render: inputs.render,
                        jitter: inputs.jitter,
                        vectors_scale: inputs.vectors_scale,
                        planes: inputs.planes,
                        fov: inputs.fov,
                        frame_ms,
                        reset,
                        position,
                        up,
                        right,
                        forward,
                    };
                    failure = feature.context.generate(list, &frame).err();
                } else if let Some(nf) = &ngx_feature {
                    for k in 1..=each {
                        if let Err(err) = evaluate_ngx_dlss(
                            list,
                            nf,
                            &pictures,
                            &inputs,
                            &view,
                            earlier_view.as_ref(),
                            each,
                            k,
                            reset,
                            false,
                            false,
                        ) {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                let to_show: Vec<_> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
    });
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), ngx_feature.clone())));
    // NR can release its output on the very next present. Its own fence
    // covers evaluation, while this list has a later, independent fence.
    if shown.rest().is_some() {
        p.retire(Box::new(shown.texture.clone()));
    }
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    match made_ngx {
        Some(Some(new)) => {
            if let Some(old) = p.vr_ngx_features[eye].replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if (feature.is_none() && ngx_feature.is_none()) || failure.is_some() {
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        return p.real_only(host, eye_opt, "generation failed");
    }
    p.failures = 0;
    p.anew[eye] = false;
    if generator == Generator::Dlss {
        p.vr_eye_earlier[eye] = Some(view);
    } else {
        p.earlier = Some(view);
    }
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    if !crate::vr::active() && each == 1 {
        if !p.cadence.permit(Instant::now(), caught_up) {
            DROPPED.fetch_add(1, Relaxed);
            return p.real_only(host, eye_opt, if caught_up { "catch-up" } else { "spacing" });
        }
        let first = p.show(host, Shown::Generated(0), eye_opt);
        let Some(due) = p.cadence.interval.and_then(|interval| first.due(interval)) else {
            DROPPED.fetch_add(1, Relaxed);
            p.cut();
            return match first {
                Show::Called { hr, .. } if hr > 0 => {
                    // Occlusion and other statuses are ambiguous. Do not replay.
                    UNDELIVERED.fetch_add(1, Relaxed);
                    true
                }
                _ => p.real_only(host, eye_opt, "generated picture rejected or unavailable"),
            };
        };
        if let Show::Called { returned, .. } = first {
            tracing::trace!(?due, ?returned, already_due = returned >= due, "FSR kept deadline");
        }
        p.waiting.push_back((due, Shown::Kept, eye_opt));
    } else {
        // VR (and multi-frame NGX DLSS-FG 2x/3x/4x): show the first generated frame now;
        // the others and the title's own at even steps of its frame time (tagged with `eye_opt`
        // so Dual Per-Eye VR never mixes Left & Right eye textures or poses across the pacer).
        let now = Instant::now();
        let interval = p.cadence.interval.unwrap_or(step);
        p.show(host, Shown::Generated(0), eye_opt);
        // Anchor pacing to when the GPU finishes generating `Generated(0)` so
        // `Kept` follows by a full half-interval instead of bunching up.
        p.anchor = pace_from_made().then_some((p.sent, now));
        let slot = if let (Some(dp), Some(lp)) = (crate::vr::display_period(), crate::vr::fps_lock_period())
            && each >= 1
            && (lp.as_nanos() as u64) == (dp.as_nanos() as u64) * (u64::from(each) + 1)
            && interval <= lp + Duration::from_millis(4)
        {
            dp
        } else {
            interval / (each + 1)
        };
        for k in 1..each {
            p.waiting.push_back((now + slot * k, Shown::Generated(k as usize), eye_opt));
        }
        p.waiting.push_back((now + slot * each, Shown::Kept, eye_opt));
    }
    drop(presenting);
    WAITING.notify_one();
    true
}

/// DLSS, through Streamline: the frames generated to each of the title's
/// as last given to it (0: off); the camera of the last frame given to
/// DLSS-G; our lists (and the HUD-less picture) for the tags, which are not
/// shown by us and start no pacer.
static SL_EACH: AtomicU32 = AtomicU32::new(0);
static SL_EARLIER: Mutex<Option<View>> = Mutex::new(None);
static SL_SIDE: Mutex<Option<Presenting>> = Mutex::new(None);

// The presentation thread keeps the last eight valid Streamline counts, one
// per byte. F10 can read a single snapshot without another SDK call or lock.
static SL_PRESENTS: AtomicU64 = AtomicU64::new(0);

// Streamline reports the preceding present. Clear the old history on a
// reset and discard the reset present itself when its count arrives.
fn continuous_interval(skip_previous: &AtomicBool, reset: bool) -> bool {
    !skip_previous.swap(reset, Relaxed) && !reset
}

fn recent_presents(previous: u64, continuous: bool, state: Option<(u32, u32, u32)>) -> u64 {
    match state {
        Some((0, n @ 1..=255, _)) if continuous => (previous << 8) | u64::from(n),
        _ => 0,
    }
}

/// Counts are generated frames. Streamline's observations include the real
/// frame too. None means the requested mode hasn't taken effect yet.
fn dlss_status(asked: u32, most: u32, recent: Option<u64>) -> String {
    let configured = asked.min(most) + 1;
    let mut said = match recent {
        None => "DLSS: taken at the title's next present.".to_owned(),
        Some(0) => format!("DLSS {configured}x configured, waiting for samples."),
        Some(history) => {
            let counts = history.to_ne_bytes();
            let samples = counts.iter().filter(|&&n| n != 0).count();
            let shown: u32 = counts.into_iter().map(u32::from).sum();
            let average = f64::from(shown) / samples as f64;
            format!("DLSS {configured}x configured, recent average {average:.1}x.")
        }
    };
    if asked > most {
        said.push_str(&format!(" {}x requested, cap {}x.", asked + 1, most + 1));
    }
    said
}

/// Streamline's frame generation off, its resources kept.
fn streamline_off() {
    crate::streamline::dlssg(false, 1);
    SL_PRESENTS.store(0, Relaxed);
    SL_EACH.store(0, Relaxed);
    GENERATED_EACH.store(0, Relaxed);
    RUNNING.store(0, Relaxed);
    invalidate_inputs(true);
    *held(&SL_EARLIER) = None;
    tracing::info!("DLSS frame generation: off; the title's frames are presented as they are");
}

/// The HUD-less picture for Streamline where the title's picture is
/// stretched to the window: a render target of the window's size and
/// format, in [`PICTURE_REST`] between uses, made again when either changes.
fn sl_stretched(side: &mut Presenting, window: [u32; 2], format: DXGI_FORMAT) -> Option<ID3D12Resource> {
    let made = &mut side.stretched;
    if let Some((t, w, f)) = made.as_ref()
        && *w == window
        && *f == format.0
    {
        return Some(t.clone());
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(window[0]),
        Height: window[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let t = texture(&desc, PICTURE_REST)?;
    // The one made before may still be read by lists in flight.
    if let Some((old, _, _)) = made.replace((t.clone(), window, format.0)) {
        side.retire(Box::new(old));
    }
    Some(t)
}

// A field describes this frame's warp only. An unsuccessful warp can still
// have recorded GPU work, but its output must never reach either picture.
fn use_warped_picture(path: Option<crate::framewarp::WarpPath>, warped: bool, recorded: bool) -> bool {
    use crate::framewarp::WarpPath;
    warped && match path {
        Some(WarpPath::FrameGeneration) => true,
        Some(WarpPath::RotationField) => recorded,
        _ => false,
    }
}

/// The title presents a frame with DLSS chosen, `count` frames to be
/// generated to each. Its camera and inputs are given to Streamline
/// for the present the caller then makes as it always does (false: the
/// caller presents), which Streamline turns into the generated frames and
/// this one, each shown at its time. A frame without inputs (a menu, the
/// loading screen, one read back at once) has DLSS-G off for its present.
#[allow(clippy::too_many_arguments)]
fn streamline_frame(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    _over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    count: u32,
) -> bool {
    let _zone = larp_tracy::zone!("frame generation: Streamline's inputs");
    if running() != Some(Generator::Dlss) {
        invalidate_inputs(true);
    }
    debug_assert_ne!(count, 0);
    let changed = count != SL_EACH.load(Relaxed);
    if changed {
        SL_PRESENTS.store(0, Relaxed);
        SL_EACH.store(count, Relaxed);
        GENERATED_EACH.store(count, Relaxed);
        RUNNING.store(Generator::Dlss.index() as u32 + 1, Relaxed);
        tracing::info!(
            generated_each = count,
            "DLSS frame generation: on, {count} generated to each frame of the title ({}x); Streamline presents \
             and paces",
            count + 1
        );
    }
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let inputs = take_submitted();
    let frame = crate::reflex::presenting_frame();
    let mut earlier = time_hitch(HITCH_FG_LOCK, || held(&SL_EARLIER));
    let mut side = time_hitch(HITCH_FG_LOCK, || held(&SL_SIDE));
    if let Some(p) = side.as_mut() {
        p.reap();
    }
    static SL_WAS_ON: AtomicBool = AtomicBool::new(false);
    let off = |earlier: &mut Option<View>, counter: &AtomicU64, reason: &'static str| {
        counter.fetch_add(1, Relaxed);
        SL_PRESENTS.store(0, Relaxed);
        *earlier = None;
        if SL_WAS_ON.swap(false, Relaxed) {
            tracing::info!(reason, "DLSS frame generation: paused for frame");
        }
        crate::streamline::dlssg(false, count);
        false
    };
    if plain {
        return off(&mut earlier, &STEPPED_ASIDE, "plain");
    }
    let Some(inputs) = inputs else { return off(&mut earlier, &NO_INPUTS, "no_inputs") };
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        return off(&mut earlier, &NO_CAMERA, "no_camera");
    };
    if frame == 0 {
        // No Reflex marker carries this present: its constants would
        // match none.
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("DLSS frame generation: a present without a Reflex frame; such frames are not generated to (said once)");
        }
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "no_reflex");
    }
    // Track window focus so Alt-Tabbing never permanently exhausts SL_STUCK_TRIES
    // and regaining focus immediately re-arms Streamline DLSS-G.
    let focused = focused_window(swap_chain);
    static WAS_FOCUSED: AtomicBool = AtomicBool::new(true);
    let focus_regained = focused && !WAS_FOCUSED.swap(true, Relaxed);
    if !focused {
        WAS_FOCUSED.store(false, Relaxed);
    }
    if focus_regained {
        *earlier = None;
    }
    let [right, up, forward, position] = view.axes();
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let mut constants = crate::streamline::Constants::default();
    constants.view_to_clip = single(&view.to_clip);
    constants.clip_to_view = single(&view.from_clip);
    let reset = view.set_history(&mut constants, earlier.as_ref(), inputs.reset);
    constants.jitter = inputs.jitter;
    // Streamline wants the vectors normalised (a screen's width is 1): the
    // upscaler's scale (to pixels of the vectors' texture) over that size,
    // as Darner gives it.
    constants.mvec_scale = [
        scale(inputs.vectors_scale[0]) / inputs.vectors_size[0].max(1) as f32,
        scale(inputs.vectors_scale[1]) / inputs.vectors_size[1].max(1) as f32,
    ];
    constants.position = position;
    constants.up = up;
    constants.right = right;
    constants.forward = forward;
    constants.near = view.near;
    constants.far = view.far;
    constants.fov = view.fov;
    constants.aspect = view.aspect;
    constants.depth_inverted = u8::from(inputs.depth_inverted);
    constants.camera_motion_included = 1;
    constants.motion_vectors_3d = 0;
    constants.motion_vectors_jittered = u8::from(inputs.vectors_jittered);
    if !crate::streamline::set_constants(frame, &constants) {
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "set_constants");
    }
    if side.is_none() {
        *side = Presenting::new(Generator::Dlss, host, swap_chain, (window, format));
    }
    let Some(p) = side.as_mut() else { return off(&mut earlier, &FAILED[Generator::Dlss.index()], "presenting_new") };
    // The HUD-less colour, at the back buffer's size: the title's picture
    // before its interface planes and our panel go over it (a copy where it
    // has the window's size, drawn stretched where not). With it DLSS-G
    // leaves the interface and the panel out of what it moves.
    let hudless: Option<ID3D12Resource> = if size == window {
        p.pictures_for(0, size, format, 0, &[]).map(|pictures| pictures.kept.clone())
    } else {
        sl_stretched(p, window, format)
    };
    let stretch = size != window;
    let mut tagged = false;
    let mut warped_for_present: Option<ID3D12Resource> = None;
    let path = crate::framewarp::generation_path(p.field_refused);
    if crate::framewarp::active() {
        // Say why no warp is recorded under DLSS-G; a recorded one says its own.
        use crate::framewarp::{WarpState, note};
        if hudless.is_some() && stretch {
            note(WarpState::Stretched);
        } else if path.is_none() {
            note(if p.field_refused { WarpState::FieldRefused } else { WarpState::BlockedByFg });
        }
    }
    let mut work = crate::framewarp::WarpWork::default();
    let mut field = p.warp_field.take();
    let mut field_recorded = false;
    let mut field_failed = false;
    let ran = p.run(host, |list| {
        // SAFETY: an open list of ours; the title's picture read where its
        // layout holds a copy's read or bracketed to where one does; our
        // picture and input copies in their states of rest, left in them.
        unsafe {
            if let Some(kept) = &hudless {
                if stretch {
                    let (read, unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_SHADER_RESOURCE);
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
                    crate::planes::record(host, list, kept, window, format, &shown.texture, format, false);
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_RENDER_TARGET, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                } else {
                    let target = path.and_then(|path| {
                        let fw_in = crate::framewarp::WarpFrameInputs {
                            depth: inputs.copies.depth.clone(),
                            depth_size: inputs.render,
                            depth_inverted: inputs.depth_inverted,
                            reset,
                            view,
                            consumed: inputs.consumed,
                        };
                        crate::framewarp::record_warp(
                            host,
                            list,
                            shown,
                            window,
                            format,
                            &fw_in,
                            path,
                            &mut work,
                        )
                    });
                    // After the first warp explicitly write a zero field on
                    // still frames. Never recycle the preceding rotation.
                    if path == Some(crate::framewarp::WarpPath::RotationField) && (target.is_some() || field.is_some()) {
                        // Keep the old identity alive across replacement so its
                        // address cannot be recycled by the new allocation.
                        let old = field.as_ref().map(|f| f.texture.clone());
                        match crate::framewarp::field::Field::ensure(&mut field, &host.device, window) {
                            Ok(()) => {
                                crate::framewarp::tag_new(old.as_ref(), field.as_ref().map(|f| &f.texture), |texture| {
                                    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                                    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, texture);
                                });
                                drop(old);
                                field_recorded = field.as_ref().is_some_and(|f| {
                                    f.record(list, &view, &target.unwrap_or(view), constants.mvec_scale)
                                });
                                field_failed = !field_recorded;
                            }
                            Err(error) => {
                                tracing::warn!(%error, "frame warp: could not create the DLSS-G distortion field");
                                field_failed = true;
                            }
                        }
                    }
                    let fw_src = work.output.as_ref().filter(|_| use_warped_picture(path, target.is_some(), field_recorded));
                    let (read, unread) = if fw_src.is_none() {
                        crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE)
                    } else {
                        Default::default()
                    };
                    crate::barriers::record_textures(list, &read);
                    list.ResourceBarrier(&[transition(kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(kept, fw_src.unwrap_or(&shown.texture));
                    list.ResourceBarrier(&[transition(kept, D3D12_RESOURCE_STATE_COPY_DEST, PICTURE_REST)]);
                    crate::barriers::record_textures(list, &unread);
                    if fw_src.is_some() {
                        warped_for_present = Some(kept.clone());
                    }
                }
            }
        }
        let extent = |w: u32, h: u32| crate::streamline::Extent { top: 0, left: 0, width: w, height: h };
        tagged = crate::streamline::tag(
            frame,
            list,
            crate::streamline::Tag {
                texture: &inputs.copies.depth,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.render[0], inputs.render[1]),
            },
            crate::streamline::Tag {
                texture: &inputs.copies.vectors,
                state: INPUT_REST.0 as u32,
                extent: extent(inputs.vectors_size[0], inputs.vectors_size[1]),
            },
            hudless.as_ref().map(|kept| crate::streamline::Tag {
                texture: kept,
                state: PICTURE_REST.0 as u32,
                extent: extent(window[0], window[1]),
            }),
            field.as_ref().filter(|_| field_recorded).map(|f| crate::streamline::Tag {
                texture: &f.texture,
                state: crate::framewarp::field::REST.0 as u32,
                extent: extent(f.size[0], f.size[1]),
            }),
        );
    });
    work.bind_private(&p.fence, p.sent, ran);
    let has_hudless = hudless.is_some();
    p.retire(Box::new((hudless, inputs.copies.clone())));
    // NR can release its output on the very next present. Its own fence
    // covers evaluation, while this list has a later, independent fence.
    if shown.rest().is_some() {
        p.retire(Box::new(shown.texture.clone()));
    }
    if work.output.is_some() || field_recorded {
        p.retire(Box::new((work, field.as_ref().filter(|_| field_recorded).cloned())));
    }
    if field_failed || (field_recorded && !tagged) {
        p.field_refused = true;
        crate::framewarp::note(crate::framewarp::WarpState::FieldRefused);
        tracing::warn!("frame warp: distortion field unavailable, leaving DLSS-G unwarped until resize");
    } else {
        p.warp_field = field;
    }
    if !ran || !tagged {
        *held(&SL_WARPED) = None;
        return off(&mut earlier, &FAILED[Generator::Dlss.index()], "tag_failed");
    }
    *held(&SL_WARPED) = warped_for_present;
    static REARM_GRACE: AtomicU32 = AtomicU32::new(0);
    const POST_REARM_GRACE: u32 = 5;
    static SKIP_PREVIOUS: AtomicBool = AtomicBool::new(false);
    let continuous = continuous_interval(&SKIP_PREVIOUS, reset);
    let rearm = |requested, grace| {
        SL_PRESENTS.store(0, Relaxed);
        SKIP_PREVIOUS.store(true, Relaxed);
        let result = crate::streamline::dlssg_rearm(requested);
        if let Some(actual) = result {
            SL_EACH.store(actual, Relaxed);
            GENERATED_EACH.store(actual, Relaxed);
        }
        // Only allow estimated presentations after a successful off call.
        REARM_GRACE.store(if result.is_some() { grace } else { 0 }, Relaxed);
        result
    };
    let active_count = if focus_regained {
        let Some(rearmed) = rearm(count, POST_REARM_GRACE) else {
            // Focus recovery already cleared the previous view and tried Off.
            // Do not send a second slDLSSGSetOptions on this frame (#227).
            FAILED[Generator::Dlss.index()].fetch_add(1, Relaxed);
            SL_WAS_ON.store(false, Relaxed);
            tracing::warn!(
                requested = count,
                "DLSS frame generation: window focus regained; re-arm failed, will retry on the next eligible present"
            );
            return false;
        };
        tracing::info!(
            generated_each = rearmed,
            "DLSS frame generation: window focus regained; DLSS-G re-enable scheduled"
        );
        rearmed
    } else {
        let Some(active) = crate::streamline::dlssg(true, count) else {
            return off(&mut earlier, &FAILED[Generator::Dlss.index()], "dlssg_on_failed");
        };
        active
    };
    SL_WAS_ON.store(true, Relaxed);
    if active_count != count {
        SL_EACH.store(active_count, Relaxed);
        GENERATED_EACH.store(active_count, Relaxed);
    }
    let continuous = continuous && focused && !changed && active_count == count;
    *earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    GENERATED[Generator::Dlss.index()].fetch_add(u64::from(active_count), Relaxed);
    // How DLSS-G stands (as of the last present), each frame: a change of
    // status is said at once, the rest every ten seconds or so. As Darner
    // does: on, asked for 2 or more, yet showing one frame a present for
    // SL_STUCK_AFTER presents in a row, it is switched off (on again at the
    // next frame), at most SL_STUCK_TRIES times until it shows more again.
    let state = crate::streamline::dlssg_state();
    // This reading covers the preceding interval. Exclude transitions and
    // record it before F9 applies its post-rearm grace estimate.
    SL_PRESENTS.store(recent_presents(SL_PRESENTS.load(Relaxed), continuous, state), Relaxed);
    let (status, presented) = if let Some((status, presented, most)) = state {
        // The panel's shown rate (F9) counts only the frames Streamline actually
        // generated. Allow a brief post-rearm grace window (5 presents) so
        // Alt-Tab recovery does not flicker to 1x, but never fabricate generated
        // frames when DLSS-G has genuinely stopped (#157).
        let grace = REARM_GRACE.fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
        let extra = if presented >= 2 {
            REARM_GRACE.store(0, Relaxed);
            presented - 1
        } else if status == 0 && focused && grace > 0 {
            active_count
        } else {
            0
        };
        crate::overlay::perf::presented_more(u64::from(extra));
        // What the menu offers and a count asked for is held to (monotonic: a
        // transient 1 on resume never downgrades an offered 4x).
        raise_most(&DLSS_MOST, most);
        static STATUS: AtomicU32 = AtomicU32::new(0);
        if STATUS.swap(status, Relaxed) != status {
            tracing::warn!(
                status = format_args!("{status:#x}"),
                "DLSS frame generation: DLSS-G status changed (0 fine; bits: 1 resolution too low, \
                 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 GetCurrentBackBufferIndex not called)"
            );
        }
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = held(&LAST);
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
            *last = Some(Instant::now());
            tracing::info!(
                status = format_args!("{status:#x}"),
                presented_each = presented,
                most_generated = most,
                hudless = has_hudless,
                "DLSS frame generation: running"
            );
        }
        (status, presented)
    } else {
        // Issue #205: persistent slDLSSGGetState failures must still feed stuck-FG recovery
        // rather than silently bypassing it.
        (u32::MAX, 1)
    };
    static STUCK: AtomicU32 = AtomicU32::new(0);
    static TRIES: AtomicU32 = AtomicU32::new(0);
    static LAST_RETRY: Mutex<Option<Instant>> = Mutex::new(None);
    const SL_STUCK_AFTER: u32 = 90;
    const SL_STUCK_TRIES: u32 = 3;
    const SL_RETRY_COOLDOWN: Duration = Duration::from_secs(15);
    if focus_regained || presented >= 2 {
        STUCK.store(0, Relaxed);
        TRIES.store(0, Relaxed);
        *held(&LAST_RETRY) = None;
    } else if !focused {
        // While Alt-Tabbed / unfocused, DWM pauses DLSS-G frame pacing;
        // never burn retry attempts while unfocused.
        STUCK.store(0, Relaxed);
    } else if TRIES.load(Relaxed) < SL_STUCK_TRIES {
        let stuck = STUCK.fetch_add(1, Relaxed) + 1;
        if stuck >= SL_STUCK_AFTER {
            STUCK.store(0, Relaxed);
            let tries = TRIES.fetch_add(1, Relaxed) + 1;
            *held(&LAST_RETRY) = Some(Instant::now());
            // During stuck retries keep reporting only observed presentations.
            let outcome = if rearm(active_count, 0).is_some() {
                "DLSS-G re-enable scheduled"
            } else {
                "DLSS-G re-arm failed"
            };
            tracing::warn!(
                presents = SL_STUCK_AFTER,
                tries,
                state_ok = state.is_some(),
                status = format_args!("{status:#x}"),
                "DLSS frame generation: showed one frame per present; {outcome}"
            );
        }
    } else {
        // Issue #67 / #205: 30-fps pause/map screens or transient SDK errors can exhaust
        // SL_STUCK_TRIES while the window stays focused. After a cooldown, re-arm automatically
        // so gameplay recovers FG without needing an Alt-Tab cycle.
        let ready_to_rearm = held(&LAST_RETRY).is_some_and(|t| t.elapsed() >= SL_RETRY_COOLDOWN);
        if ready_to_rearm {
            STUCK.store(0, Relaxed);
            TRIES.store(0, Relaxed);
            *held(&LAST_RETRY) = Some(Instant::now());
            *earlier = None;
            match rearm(active_count, POST_REARM_GRACE) {
                Some(rearmed) => tracing::info!(
                    generated_each = rearmed,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown elapsed after stuck retries; DLSS-G re-enable scheduled"
                ),
                None => tracing::warn!(
                    requested = active_count,
                    state_ok = state.is_some(),
                    status = format_args!("{status:#x}"),
                    "DLSS frame generation: cooldown re-arm failed; Streamline unavailable or refused slDLSSGSetOptions"
                ),
            }
        }
    }
    false
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() {
    // Host presenter -> PRESENTING (exclude pacer) -> SL_SIDE. Neither
    // sent value may move until the two-owner transaction is committed.
    {
        let mut fsr = time_hitch(HITCH_FG_LOCK, || held(&PRESENTING));
        let mut dlss = time_hitch(HITCH_FG_LOCK, || held(&SL_SIDE));
        let owners = [fsr.as_ref(), dlss.as_ref()];
        let sent = owners.map(|p| p.map_or(0, |p| p.sent));
        let start = Instant::now();
        let deadline = start.checked_add(Duration::from_secs(2)).unwrap_or(start);
        let done = match preflight(sent, deadline, Instant::now,
            || owners.map(|p| p.map_or(0, Presenting::observe)), std::thread::sleep) {
            Ok(done) => done,
            Err(ResizeError::Removed(i)) => crate::host::fail(format_args!(
                "{} resize: device removed, sent {}, observed {}", ["FSR", "DLSS"][i], sent[i], u64::MAX)),
            Err(ResizeError::TimedOut(values)) => crate::host::fail(format_args!(
                "frame generation resize timed out after 2 s: FSR/DLSS sent {sent:?}, observed {values:?}")),
        };
        // The host settled its own copy lists before entering this hook.
        crate::framewarp::discard_timing();
        if let Some(p) = fsr.as_mut() { p.resize_ready(done[0]); }
        if let Some(p) = dlss.as_mut() { p.resize_ready(done[1]); }
    }
    *held(&SL_WARPED) = None;
    *held(&SL_EARLIER) = None;
    crate::framewarp::clear_field_refused();
    if crate::streamline::active() && SL_EACH.load(Relaxed) != 0 {
        crate::streamline::resizing();
        SL_PRESENTS.store(0, Relaxed);
    }
}

/// Whether the steps between shown pictures start when the card has made
/// the first generated one (`LARP_FG_PACE_MADE`, on unless `0`).
fn pace_from_made() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FG_PACE_MADE").map_or(true, |v| v.trim() != "0"))
}

/// Maximum fence-wait / schedule-shift budget for `pacer()`'s anchor so `Kept`
/// always stays strictly ahead of the next title present across 2x, 3x, and 4x.
fn anchor_wait_cap(interval: Duration, each: u32) -> Duration {
    let slot = interval / (each.max(1) + 1);
    let margin = Duration::from_millis(1).min(slot / 4);
    slot.saturating_sub(margin)
}

/// The thread that shows the pictures that wait, each at its time.
/// The headset frame the pacer last put a picture in (VR single-image modes).
static VR_SHOWN_SEQ: AtomicU64 = AtomicU64::new(0);

fn pacer(host: &'static Host) {
    crate::host::frame_thread();
    // Elevate FG pacer to THREAD_PRIORITY_HIGHEST (+2) so half-frame fence
    // checks and `Shown::Kept` flips are never jittered by background threads.
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
        };
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
    let mut presenting = time_hitch(HITCH_FG_LOCK, || held(&PRESENTING));
    loop {
        if let Some(p) = presenting.as_mut()
            && let Some((value, since)) = p.anchor
        {
            // SAFETY: our fence.
            let made = unsafe { p.fence.GetCompletedValue() } >= value;
            let took = since.elapsed();
            let each = (p.waiting.len() as u32).max(generated_each()).max(1);
            let interval = p.cadence.interval.unwrap_or(Duration::from_micros(33_333));
            let most = anchor_wait_cap(interval, each);
            if made || took >= most {
                p.anchor = None;
                let shift = took.min(most);
                for (at, _, _) in p.waiting.iter_mut() {
                    *at += shift;
                }
            } else {
                presenting = WAITING
                    .wait_timeout(presenting, Duration::from_micros(500))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            }
        }
        let due = presenting.as_ref().and_then(|p| p.waiting.front().map(|(at, _, _)| *at));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                // VR single-image modes under the FPS lock: one picture per headset frame, shown
                // half a refresh after `xrWaitFrame` so the worker always takes it on the next
                // frame. A timer alone lands pictures on either side of the worker's pick,
                // showing one twice and skipping the next (judder). A backlog skips the gate.
                let slot = if at <= now
                    && crate::vr::active()
                    && (!crate::vr::stereo_true() || crate::vr::screen_view())
                    && crate::vr::fps_lock_period().is_some()
                    && presenting.as_ref().is_some_and(|p| p.waiting.len() as u32 <= generated_each() + 1)
                    && let Some((seq, began, interval)) = crate::vr::last_headset_frame()
                {
                    let mid = began + interval / 2;
                    if seq <= VR_SHOWN_SEQ.load(Relaxed) {
                        Some(Err(mid + interval))
                    } else if now < mid {
                        Some(Err(mid))
                    } else {
                        Some(Ok(seq))
                    }
                } else {
                    None
                };
                if let Some(Err(wake)) = slot {
                    let wait = wake.saturating_duration_since(now).max(Duration::from_micros(200));
                    WAITING.wait_timeout(presenting, wait).unwrap_or_else(|e| e.into_inner()).0
                } else if at > now {
                    let guard = WAITING.wait_timeout(presenting, at - now).unwrap_or_else(|e| e.into_inner()).0;
                    tracing::trace!(due = ?at, wake_and_reacquire = ?Instant::now(), "FSR pacer");
                    guard
                } else {
                    if let Some(Ok(seq)) = slot {
                        VR_SHOWN_SEQ.store(seq, Relaxed);
                    }
                    if let Some(p) = presenting.as_mut()
                        && let Some((_, shown, eye_opt)) = p.waiting.pop_front()
                    {
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        p.reap();
                        if matches!(shown, Shown::Kept) {
                            tracing::trace!(due = ?at, late_us = (now - at).as_micros() as u64, "FSR worker kept picture");
                            p.kept(host, eye_opt, true);
                        } else {
                            p.show(host, shown, eye_opt);
                        }
                    }
                    presenting
                }
            }
        };
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// inactive owners remain visible until their outstanding work drains.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    // Telemetry observes only. Never poll fences or wait behind a presenter.
    let outstanding = |side: &Mutex<Option<Presenting>>| {
        side.try_lock().ok().map(|p| p.as_ref().map_or(0, |p| p.retiring.len()))
    };
    let fsr_holds = outstanding(&PRESENTING);
    let dlss_holds = outstanding(&SL_SIDE);
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0
        && fsr_holds == Some(0) && dlss_holds == Some(0)
        && [&ATTEMPTS, &CANCELED, &UNDELIVERED].iter().all(|n| n.load(Relaxed) == 0)
    {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr] = [Generator::Dlss, Generator::Fsr].map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(?fsr_holds, ?dlss_holds, attempts = take(&ATTEMPTS), successes = presented,
        generated_successes = take(&GENERATED_PRESENTED), statuses = take(&STATUS),
        errors = take(&ERRORS), resize_canceled = take(&CANCELED), undelivered = take(&UNDELIVERED),
        "FSR presentation outcomes");
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS and {:.1} by FSR, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES.load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    use super::{Arc, AtomicBool, COPY_SLOTS, CopySlot, continuous_interval, copy_slot, dlss_status, recent_presents};

    #[test]
    fn fallback_limiter_bounds_spin_and_preserves_deadline() {
        use super::{fallback_spin, fallback_wait};
        use std::time::{Duration, Instant};
        let us = Duration::from_micros;
        assert_eq!(fallback_spin(None), us(750));
        assert_eq!(fallback_spin(Some("-1")), us(750));
        assert_eq!(fallback_spin(Some(" 0 ")), us(0));
        assert_eq!(fallback_spin(Some("3001")), us(3000));
        let start = Instant::now();
        let end = start + us(4000);
        // Early timer wake retries only the remaining time. Oversleep must not add another tail.
        let mut ticks = [start, start + us(800), end - us(750), end].into_iter();
        let mut wakes = Vec::new();
        fallback_wait(end, us(750), || ticks.next().unwrap(), |wake| wakes.push(wake));
        assert_eq!(wakes, [end - us(750); 2]);
        let mut ticks = [start, end + us(10)].into_iter();
        fallback_wait(end, us(0), || ticks.next().unwrap(), |wake| assert_eq!(wake, end));
        fallback_wait(end, us(750), || end, |_| panic!("late frame slept"));
    }

    #[test]
    fn resize_requires_both_owners_before_any_commit() {
        use super::{Finished, ResizeError, preflight, retire_completed};
        use std::time::{Instant, Duration};
        let now = Instant::now();
        for (sent, seen, error) in [
            ([7, 7], [7, 6], ResizeError::TimedOut([7, 6])),
            ([7, 7], [6, 7], ResizeError::TimedOut([6, 7])),
            ([7, 7], [u64::MAX, 6], ResizeError::Removed(0)),
            ([7, 7], [7, u64::MAX], ResizeError::Removed(1)),
            ([0, 0], [u64::MAX, 0], ResizeError::Removed(0)),
            ([0, 7], [0, 6], ResizeError::TimedOut([0, 6])),
            ([7, 0], [6, 0], ResizeError::TimedOut([6, 0])),
        ] {
            let mut holds = vec![(7, Arc::new(7))];
            let weak = Arc::downgrade(&holds[0].1);
            let mut commit = |done: [Finished; 2]| retire_completed(&mut holds, done[0]);
            let first = preflight(sent, now, || now, || seen, |_| panic!()).map(&mut commit);
            assert_eq!(first, Err(error));
            assert!(weak.upgrade().is_some());
            preflight(sent, now, || now, || [7, 8], |_| panic!()).map(commit).unwrap();
            assert!(weak.upgrade().is_none());
        }
        for sent in [[0, 0], [0, 7], [7, 0], [7, 7]] {
            assert_eq!(preflight(sent, now, || now, || sent, |_| panic!()), Ok(sent.map(Finished)));
        }
        let t = std::cell::Cell::new(now);
        let deadline = now + Duration::from_micros(250);
        let mut sleeps = Vec::new();
        let done = preflight([7, 7], deadline, || t.get(),
            || [7, if t.get() == deadline { 7 } else { 6 }],
            |d| { sleeps.push(d.as_micros()); t.set(t.get() + d); });
        assert_eq!(sleeps, [200, 50]);
        assert_eq!(done, Ok([Finished(7); 2]));
    }

    #[test]
    fn stopped_lists_drain_once_before_nonblocking_pool_trim() {
        use super::{completion, next_signal, retire_completed, trim_copies, Relaxed};
        use std::sync::Mutex;
        let retry = AtomicBool::new(true);
        let pair = Arc::new(7);
        let pool = Mutex::new(vec![pair.clone()]);
        let mut retiring = vec![(7, pair.clone())];
        let weak = Arc::downgrade(&pair);
        for value in [6, 6, u64::MAX, 7, 7, 8] {
            if let Some(done) = completion(value) {
                retire_completed(&mut retiring, done);
                assert_eq!(done.0 >= 7, retiring.is_empty());
            } else {
                assert_eq!(retiring.len(), 1);
            }
            trim_copies(&pool, &retry, || true);
            assert!(retry.load(Relaxed));
        }
        drop(pair);
        let guard = pool.lock().unwrap();
        trim_copies(&pool, &retry, || panic!());
        assert!(retry.load(Relaxed));
        drop(guard);
        trim_copies(&pool, &retry, || false);
        assert!(weak.upgrade().is_some());
        trim_copies(&pool, &retry, || true);
        assert!(weak.upgrade().is_none());
        assert!(!retry.load(Relaxed));
        assert_eq!(next_signal(6), Some(7));
        assert_eq!(next_signal(u64::MAX - 1), None);
        assert_eq!(next_signal(u64::MAX), None);
    }

    #[test]
    fn transitions_and_shared_only_capture_preserve_live_readers() {
        use super::{Generator, keep_inputs, selected};
        for generator in Generator::BOTH {
            assert_eq!(selected((generator, 0)), None);
            assert_eq!(selected((generator, 1)), Some(generator));
            for requested in [0, 1] {
                assert!(keep_inputs(true, 0, true, requested));
                assert!(!keep_inputs(true, 0, false, requested));
                assert!(keep_inputs(false, 1, false, requested));
                assert_eq!(keep_inputs(false, 0, false, requested), requested > 0);
            }
        }
    }

    #[test]
    fn stale_success_or_miss_cannot_overwrite_a_new_pose() {
        use super::{AtomicU64, Publication, Release, current_inputs, publish_current};
        use std::sync::Mutex;
        let epoch = AtomicU64::new(7);
        let pending = Mutex::new((None, None));
        let pool = Mutex::new(Vec::<u8>::new());
        let publish = |captured, key, pose| publish_current(&pending, &epoch, captured, || true, |state| {
            if key != 0 { state.0 = pose; }
            state.1 = pose;
            pose.is_none()
        });
        assert_eq!(publish(7, 1, Some(1)), Publication::Accepted { cut: false });
        {
            let mut queue = pending.lock().unwrap();
            epoch.fetch_add(1, Release);
            *queue = (None, None);
        }
        assert_eq!(publish(8, 2, Some(2)), Publication::Accepted { cut: false });
        assert!(current_inputs(&pool, &epoch, 7).is_none());
        for (key, pose) in [(1, Some(1)), (1, None), (0, None)] {
            assert_eq!(publish(7, key, pose), Publication::Stale);
            assert_eq!(*pending.lock().unwrap(), (Some(2), Some(2)));
        }
        assert_eq!(publish(8, 0, None), Publication::Accepted { cut: true });
        assert_eq!(*pending.lock().unwrap(), (Some(2), None));
    }

    #[test]
    fn pacer_startup_is_cached_including_failure() {
        for result in [Ok(()), Err("no gameplay host"), Err("OS spawn error")] {
            let slot = std::sync::OnceLock::new();
            assert_eq!(super::start_worker(&slot, || result.map_err(str::to_owned)), result);
            assert_eq!(super::start_worker(&slot, || panic!()), result);
        }
    }

    #[test]
    fn pair_deadline_is_relative_to_actual_entry_even_when_present_blocks() {
        use super::{Cadence, Duration, Instant, Show};
        let us = Duration::from_micros;
        let t = Instant::now();
        for period in [33334, 25000, 16668] {
            for prep in [0, 6000, 9000] {
                let mut cadence = Cadence::default();
                assert_eq!(cadence.arrive(t, true), None);
                assert!(!cadence.permit(t, false));
                let entry = t + us(period + prep);
                assert_eq!(cadence.arrive(t + us(period), true), Some(us(period)));
                assert!(cadence.permit(entry, false));
                for block in [0, period / 2, period / 2 + 2000] {
                    let show = Show::Called { entered: entry, returned: entry + us(block), hr: 0 };
                    let due = show.due(us(period)).unwrap();
                    assert_eq!(due - entry, us(period / 2));
                    if period == 16668 && prep == 9000 { assert_eq!(due - (t + us(period)), us(17334)); }
                    assert_eq!(due.saturating_duration_since(entry + us(block)), us((period / 2).saturating_sub(block)));
                    cadence.kept = Some(due);
                    cadence.paired = true;
                    assert!(!cadence.permit(due, false));
                    assert!(!cadence.permit(due + us(period / 2), true));
                    assert!(cadence.permit(entry + us(period), false));
                    assert!(!cadence.permit(due + us(period), false));
                }
            }
        }
    }

    #[test]
    fn pause_focus_and_recovery_reseed_the_estimate() {
        use super::{Cadence, Duration, Instant};
        let mut c = Cadence::default();
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(c.arrive(t, true), None);
        assert_eq!(c.arrive(t + ms(20), true), Some(ms(20)));
        assert_eq!(c.arrive(t + ms(50), true), Some(ms(30)));
        assert_eq!(c.interval, Some(ms(25)));
        assert_eq!(c.arrive(t + ms(151), true), None);
        assert_eq!(c.interval, None);
        assert_eq!(c.arrive(t + ms(152), true), Some(ms(1)));
        assert_eq!(c.interval, Some(ms(4)));
        assert_eq!(c.arrive(t + ms(153), false), None);
        assert_eq!(c.arrive(t + ms(200), true), None);
        assert_eq!(c.arrive(t + ms(216), true), Some(ms(16)));
        assert_eq!(c.interval, Some(ms(16)));
    }

    #[test]
    fn kept_retries_only_before_a_call_and_never_creates_a_failed_pair() {
        use super::{Duration, Instant, Show, deliver_kept};
        let t = Instant::now();
        for hr in [-1, 0, 1] {
            let mut calls = 0;
            let show = deliver_kept(true, || {
                calls += 1;
                Show::Called { entered: t, returned: t, hr }
            });
            assert_eq!(calls, 1);
            assert_eq!(show.due(Duration::from_millis(20)).is_some(), hr == 0);
        }
        for paired in [true, false] {
            let mut calls = 0;
            let show = deliver_kept(paired, || { calls += 1; Show::NotSubmitted });
            assert_eq!(calls, if paired { 2 } else { 1 });
            assert!(show.due(Duration::from_millis(20)).is_none());
        }
    }

    #[test]
    fn guide_copy_brackets_queue_specific_srvs_on_the_recording_list() {
        use crate::barriers::{ACCESS_SHADER_RESOURCE, holds, resolve_subresource_layout};
        let shape = [2, 2, 2];
        let entries = [([1, 0, 0, 0, 0, 0], 21), ([7, 0, 0, 0, 0, 0], 27)];
        let mut changes = Vec::new();
        super::guide_transitions(
            shape,
            |i| resolve_subresource_layout(shape, if i < 4 { 19 } else { 25 }, entries, i),
            |sub, layout| changes.push((sub[0], layout)),
        ).unwrap();
        assert_eq!(changes, [(1, 21), (7, 27)]);
        assert!(changes.iter().all(|&(_, layout)| holds(layout, ACCESS_SHADER_RESOURCE)));
    }

    #[test]
    fn frame_history_ignores_the_old_camera_on_reset_then_resumes_motion() {
        use super::View;
        let translation = |x| [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, 0.0, 0.0, 1.0]];
        let camera = |x: f64| View {
            to_world: translation(x),
            from_world: translation(-x),
            to_clip: translation(0.0),
            from_clip: translation(0.0),
            near: 0.1,
            far: 100.0,
            fov: 1.0,
            aspect: 1.0,
        };
        let mut constants = crate::streamline::Constants::default();
        let mut earlier = None;
        for (x, requested, expected_reset, motion) in [
            (2.0, false, true, 0.0),
            (5.0, false, false, 3.0),
            (90.0, true, true, 0.0),
            (91.0, false, false, 1.0),
        ] {
            let current = camera(x);
            assert_eq!(current.set_history(&mut constants, earlier.as_ref(), requested), expected_reset);
            assert_eq!(constants.reset, u8::from(expected_reset));
            assert_eq!(constants.clip_to_prev_clip, super::single(&translation(motion)));
            assert_eq!(constants.prev_clip_to_clip, super::single(&translation(-motion)));
            earlier = Some(current);
        }
    }

    #[test]
    fn nr_preserves_warp_only_inputs_and_explicit_misses() {
        for value in [Some(7), None] {
            let mut slot = Some(value);
            assert_eq!(super::read_nr(&mut slot, true, |i| Some(*i)), value);
            assert_eq!(slot, Some(value));
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), value);
            assert_eq!(slot, None);
            assert_eq!(super::read_nr(&mut slot, false, |i| Some(*i)), None);
        }
    }

    #[test]
    fn distortion_field_and_warped_picture_are_paired() {
        use crate::framewarp::WarpPath::{FrameGeneration, RotationField};
        for recorded in [false, true] {
            assert!(!super::use_warped_picture(None, true, recorded));
            assert!(!super::use_warped_picture(Some(RotationField), false, recorded));
            assert!(!super::use_warped_picture(Some(FrameGeneration), false, recorded));
            assert!(super::use_warped_picture(Some(FrameGeneration), true, recorded));
            assert_eq!(super::use_warped_picture(Some(RotationField), true, recorded), recorded);
        }
    }

    #[test]
    fn dlss_support_status_fits_f10_and_preserves_other_failures() {
        // settings/menu.rs reserves one column at each edge of its 76-column panel.
        for code in [2, 3, 4, 6, 7, 42, i32::MIN, i32::MAX] {
            let why = format!("DLSS: {}", crate::streamline::support_error(code));
            let text = super::unavailable_status(&why);
            assert!(text.starts_with(&format!("DLSS error {code} - ")));
            assert!(text.chars().count() <= 74, "{text}");
            assert!(super::unavailable_status(&format!("{why}; FSR: missing")).ends_with("; FSR: missing."));
        }
        for why in ["FSR: missing", "DLSS: no camera", "DLSS: no camera; FSR: missing"] {
            assert_eq!(super::unavailable_status(why), format!("Not there: {why}."));
        }
    }

    #[test]
    fn abandoned_recording_cannot_clear_or_replay_inputs_after_pointer_reuse() {
        use super::{This, discard_pending, record_pending, submit_pending};
        let ids = [0u32; 2];
        let [a, b]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        for stale in [None, Some("discarded")] {
            let mut pending = Vec::new();
            record_pending(&mut pending, a as usize, stale);
            record_pending(&mut pending, b as usize, Some("valid"));
            discard_pending(&mut pending, a as usize);
            let mut seen = Vec::new();
            submit_pending(&mut pending, &[b, a], |input| seen.push(input));
            assert_eq!(seen, [Some("valid")]);
        }
    }

    #[test]
    fn frame_history_recovers_after_a_missed_copy_with_one_reset() {
        use super::{This, carry_reset, discard_pending, record_pending, submit_pending};

        let ids = [0u32; 2];
        let [a, b]: [This; 2] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        // The bool represents the input's reset flag, without GPU resources.
        let mut pending = Vec::new();
        let record = |p: &mut Vec<(usize, Option<bool>)>, list: This, mut next: Option<bool>| {
            let key = list as usize;
            let prior = p.iter_mut().find(|(k, _)| *k == key).map(|(_, input)| input);
            carry_reset(prior, &mut next, |flag| flag);
            record_pending(p, key, next);
        };
        let present = |p: &mut Vec<(usize, Option<bool>)>, lists: &[This]| {
            let mut submitted: Option<Option<bool>> = None;
            for list in lists {
                submit_pending(p, std::slice::from_ref(list), |mut input| {
                    carry_reset(submitted.as_mut(), &mut input, |flag| flag);
                    submitted = Some(input);
                });
            }
            submitted.flatten()
        };
        for previous in [None, Some(true), Some(false)] {
            for same in [true, false] {
                record(&mut pending, a, previous);
                record(&mut pending, if same { a } else { b }, Some(false));
                assert_eq!(present(&mut pending, &[a, b]), Some(previous.unwrap_or(true)));
                record(&mut pending, b, Some(false));
                assert_eq!(present(&mut pending, &[b]), Some(false));
            }
        }
        record(&mut pending, a, None);
        discard_pending(&mut pending, a as usize);
        record(&mut pending, a, Some(false));
        assert_eq!(present(&mut pending, &[a]), Some(false));
        record(&mut pending, a, Some(true));
        record(&mut pending, b, None);
        assert_eq!(present(&mut pending, &[a, b]), None);
        let others = [0u32; COPY_SLOTS];
        record(&mut pending, a, None);
        for id in &others {
            record(&mut pending, std::ptr::from_ref(id).cast(), Some(false));
        }
        record(&mut pending, b, Some(false));
        assert_eq!(present(&mut pending, &[a, b]), Some(true));
        assert_eq!(pending.len(), COPY_SLOTS);
        record(&mut pending, a, None);
        record(&mut pending, b, Some(false));
        assert_eq!(present(&mut pending, &[b, a]), None);
    }

    #[test]
    fn alternate_preserves_stamped_optical_fallback_when_motion_cannot_be_used() {
        let near = f32::from_bits((0.05_f32.to_bits() & !0x7f) | 0x55);
        let mut d = super::Dispatched {
            depth: std::ptr::null(), vectors: std::ptr::null(), host_vectors: None,
            render: [960, 540], upscale: [1920, 1080],
            vectors_scale: [0.0, -540.0], jitter: [0.25, -0.5], reset: false,
            planes: [1000.0, near], fov: 1.4, depth_inverted: true,
            vectors_jittered: false, vectors_at_output: false,
        };
        let skipped = |d: &super::Dispatched, corrected| {
            let snap = super::alternate_snapshot(d, false, corrected, || panic!("unexpected copy"));
            assert!(snap.depth.is_none() && snap.motion.is_none());
            assert_eq!(snap.near.to_bits(), near.to_bits());
            assert_eq!((snap.reset, snap.fov_rad), (d.reset, d.fov));
        };
        skipped(&d, false); // optical-only, stale or missing same-eye field
        d.reset = true;
        skipped(&d, true);
        // A crop-only reset may keep a valid guide. Simulate an exhausted
        // copy pool and check that the optical path still gets the stamp.
        let mut attempted = false;
        let snap = super::alternate_snapshot(&d, true, true, || { attempted = true; None });
        assert!(attempted && !snap.reset && snap.motion.is_none() && snap.depth.is_none());
        assert_eq!(snap.near.to_bits(), near.to_bits());
        assert_eq!(snap.motion_scale, [1.0, -540.0]);
        assert_eq!(snap.jitter, d.jitter);
        d.reset = false;
        d.vectors_jittered = true;
        skipped(&d, true);
        d.vectors_jittered = false;
        d.vectors_at_output = true;
        skipped(&d, true);
        d.vectors_at_output = false;
        d.vectors_scale[1] = f32::NAN;
        skipped(&d, true);
        d.vectors_scale[1] = 1.0;
        d.jitter[0] = f32::INFINITY;
        skipped(&d, true);
    }

    #[test]
    fn only_afw_fg_can_keep_motion_on_a_local_crop_reset() {
        for afw in [true, false] {
            assert!(super::reset_vr_guides(true,false,afw));
            assert!(!super::reset_vr_guides(false,false,afw));
            assert_eq!(super::reset_vr_guides(true,true,afw),!afw);
        }
    }

    #[test]
    fn stereo_guides_follow_submission_not_recording_order() {
        use super::{This, record_pending, submit_pending, discard_pending};
        let ids = [0u32; 4];
        let [left, right, discarded, missing]: [This; 4] =
            ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        let mut pending = Vec::new();
        let mut shown = Vec::new();
        record_pending(&mut pending, right as usize, Some("right"));
        record_pending(&mut pending, left as usize, Some("left"));
        record_pending(&mut pending, discarded as usize, Some("stale"));
        discard_pending(&mut pending, discarded as usize);
        record_pending(&mut pending, missing as usize, None);
        submit_pending(&mut pending, &[left, discarded], |d| shown.push(d));
        assert_eq!(shown, [Some("left")]);
        submit_pending(&mut pending, &[right, right, missing], |d| shown.push(d));
        assert_eq!(shown, [Some("left"), Some("right"), None]);
        assert!(pending.is_empty());
    }

    #[test]
    fn missed_upscale_invalidates_only_the_matching_submission() {
        use super::{This, record_pending, submit_pending};

        // Only addresses are compared. No command list or GPU resources are needed.
        let ids = [0u32; 3];
        let [a, b, unrelated]: [This; 3] = ids.each_ref().map(|id| std::ptr::from_ref(id).cast());
        let mut pending = Vec::new();
        let mut submitted = Some("previous");
        record_pending(&mut pending, a as usize, Some("stale"));
        record_pending(&mut pending, b as usize, Some("other"));
        record_pending(&mut pending, a as usize, None);
        submit_pending(&mut pending, &[unrelated], |input| submitted = input);
        assert_eq!(submitted, Some("previous"));
        submit_pending(&mut pending, &[b], |input| submitted = input);
        assert_eq!(submitted, Some("other"));
        submit_pending(&mut pending, &[a], |input| submitted = input);
        assert_eq!(submitted, None);
        assert!(pending.is_empty());

        // A later success on the same list supersedes a miss. Submission order wins.
        record_pending(&mut pending, a as usize, None);
        record_pending(&mut pending, a as usize, Some("recovered"));
        record_pending(&mut pending, b as usize, None);
        let mut events = Vec::new();
        submit_pending(&mut pending, &[b, a, b], |input| events.push(input));
        assert_eq!(events, [None, Some("recovered")]);
        assert!(pending.is_empty());
    }

    #[test]
    fn dlss_status_separates_configured_and_reported_frames() {
        assert_eq!(dlss_status(3, 1, None), "DLSS: taken at the title's next present. 4x requested, cap 2x.");
        let mut seen = 0;
        assert!(dlss_status(1, 3, Some(seen)).contains("waiting for samples"));
        // A reported 1 stays 1 even during F9's five-present grace period.
        for _ in 0..5 {
            seen = recent_presents(seen, true, Some((0, 1, 1)));
        }
        assert_eq!(dlss_status(1, 3, Some(seen)), "DLSS 2x configured, recent average 1.0x.");
        assert_eq!(
            dlss_status(3, 1, Some(seen)),
            "DLSS 2x configured, recent average 1.0x. 4x requested, cap 2x."
        );
        for _ in 0..4 {
            seen = recent_presents(seen, true, Some((0, 2, 1)));
        }
        assert!(dlss_status(1, 3, Some(seen)).ends_with("1.5x."));
        for _ in 0..4 {
            seen = recent_presents(seen, true, Some((0, 2, 1)));
        }
        assert!(dlss_status(1, 3, Some(seen)).ends_with("2.0x."));
    }

    #[test]
    fn reset_present_is_discarded_when_its_count_arrives() {
        let skip = AtomicBool::new(false);
        let mut history = 0;
        for (reset, count, expected) in [(false, 3, 3), (true, 3, 0), (false, 1, 0), (false, 3, 3)] {
            history = recent_presents(history, continuous_interval(&skip, reset), Some((0, count, 3)));
            assert_eq!(history, expected);
        }
    }

    #[test]
    fn dlss_status_discards_stale_and_unavailable_counts() {
        let prior = recent_presents(0, true, Some((0, 4, 3)));
        assert!(dlss_status(3, 3, Some(prior)).ends_with("4.0x."));
        assert_eq!(recent_presents(prior, false, Some((0, 4, 3))), 0);
        for invalid in [None, Some((1, 2, 1)), Some((0, 0, 1)), Some((0, u32::MAX, 1))] {
            assert_eq!(recent_presents(prior, true, invalid), 0);
        }
    }

    #[test]
    fn input_copy_pool_uses_only_idle_slots() {
        let pool: Vec<_> = (0..COPY_SLOTS).map(Arc::new).collect();
        let mut in_flight = pool.clone();
        assert_eq!(copy_slot(&pool[..COPY_SLOTS - 1], |_| true), Some(CopySlot::New));
        assert_eq!(copy_slot(&pool, |_| true), None);

        let last = COPY_SLOTS - 1;
        in_flight.pop();
        assert_eq!(copy_slot(&pool, |&key| key == last), Some(CopySlot::Reuse(last)));
        assert_eq!(copy_slot(&pool, |&key| key == 0), Some(CopySlot::Replace(last)));
    }
}
