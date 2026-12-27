//! The settings menu over the game: toggled with F10, driven by a pad's
//! d-pad or left stick, A and B and the shoulders, or by the keyboard's
//! arrows, Enter, Escape, Tab and the page keys (`crate::modules::gameinput`
//! gives the buttons held at each of its polls). The menu takes the input
//! while open and through release of the closing press. Other held inputs
//! can delay handoff only briefly. Drawn by `larp_gpu::overlay`.

mod fov;

use std::time::{Duration, Instant};

use larp_game::settings::{Page, Target, When};
use larp_gpu::overlay::{self, Band, Panel, Row, Span, Tone, advisor};

use crate::modules::gameinput::mnk;
use crate::vehicle::AutoCenterMode;

use super::{Pick, QUEUED, State, file, save_choice, state};

/// The menu's actions, as bits of what is held.
pub const UP: u32 = 1;
pub const DOWN: u32 = 2;
pub const LEFT: u32 = 4;
pub const RIGHT: u32 = 8;
pub const CONFIRM: u32 = 0x10;
pub const BACK: u32 = 0x20;
pub const PREV_PAGE: u32 = 0x40;
pub const NEXT_PAGE: u32 = 0x80;
pub const TOGGLE: u32 = 0x100;
/// F7 switches the `first_person` option even when the menu is closed.
pub const FIRST_PERSON: u32 = 0x200;
/// Keep each host slot and the selected HID input distinct from Escape
/// until we compute navigation edges. Only the closing sources get a hold.
pub(crate) const PAD_BACK: u32 = 0x400;
pub(crate) const BACK_PADS: usize = 5;
pub(crate) const SCRIPT_BACK: u32 = PAD_BACK << BACK_PADS;
pub(crate) const VR_BACK: u32 = SCRIPT_BACK << 1;
const BACK_SOURCES: u32 = BACK | SCRIPT_BACK | VR_BACK | (((1 << BACK_PADS) - 1) * PAD_BACK);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct BackPads {
    pub held: u32,
    pub ids: [u64; BACK_PADS],
}

const DIRECTIONS: u32 = UP | DOWN | LEFT | RIGHT;
/// A direction held repeats after this, then this often.
const REPEAT_AFTER: Duration = Duration::from_millis(350);
const REPEAT_EVERY: Duration = Duration::from_millis(90);
/// Bound the wait for neutral input after closing (#1078, @oVolkra's #1118).
const SWALLOW_MAX: Duration = Duration::from_secs(2);

const COLUMNS: u16 = 76;
/// Options shown at once; the list scrolls past them.
const VISIBLE: usize = 14;
const LABEL_AT: u16 = 2;
const VALUE_AT: u16 = 34;
const WHEN_AT: u16 = 60;
/// Rows of the selected option's description.
const ABOUT_ROWS: usize = 2;
/// Rows of when its change takes effect.
const EFFECT_ROWS: usize = 2;

const PICTURE_PAGE: usize = 0;
const HDR_FX_PAGE: usize = 1;
const UNTESTED_PAGE: usize = 2;
const CONTROLS_PAGE: usize = 3;
const VR_PAGE: usize = 4;
const VR_ADV_PAGE: usize = 5;
const PAGE_COUNT: usize = 6;
const PAGE_NAMES: [&str; PAGE_COUNT] = ["Picture", "HDR & FX", "Untested", "Controls", "VR", "VR Adv"];

const VR_VFOV_CLAMP_STEPS: &[u32] = &[105, 100, 95, 90, 85, 80, 75, 70, 65, 0];
const VR_SCALE_STEPS: &[f32] = &[0.50, 0.75, 0.85, 1.00, 1.15, 1.25, 1.50, 2.00];
const VR_SHARP_STEPS: &[f32] = &[0.0, 0.2, 0.4, 0.6, 0.8, 1.0];
const VR_FADE_STEPS: &[f32] = &[0.0, 1.5, 3.0, 5.0, 8.0];
const VR_MENU_SCREEN_STEPS: &[u32] = &[30, 35, 40, 45, 50, 55, 60, 70, 80, 90, 100, 0];
const VR_HUD_STEPS: &[f32] = &[0.30, 0.35, 0.40, 0.45, 0.50, 0.56, 0.62, 0.68, 0.75, 0.82, 0.90, 1.00];
const VR_FOV_DLSS_STEPS: &[u32] = &[100, 75, 65, 55, 45, 35, 25];

/// VR-tuned adaptation of the PS5 Pro quality preset (from larp-more-better).
/// Boots on Series X and raises crisp textures, surface detail, water, hair, and raster
/// shadows while skipping heavy VR GPU killers (Ray Reconstruction, ultra BVH, RT dynamic/LOD
/// shadows, unclamped full-res volumetrics, and tree tessellation) and turning motion blur off.
const PS5_PRO_VR_PRESET: &[(&str, &str)] = &[
    ("motion_blur", "off"),
    ("async_compute_enabled", "off"),
    ("tree_tessellation_enabled", "off"),
    ("texture_quality", "high"),
    ("ped_max_texture_quality", "high"),
    ("ped_prop_max_texture_quality", "high"),
    ("vehicle_max_texture_quality", "ultra"),
    ("vehicle_hd_count", "2"),
    ("weapon_max_texture_quality", "high"),
    ("decoration_resolution_shift", "0"),
    ("texture_streaming_quality", "medium"),
    ("timecycle_quality", "medium"),
    ("lighting_quality", "high"),
    ("particle_quality", "high"),
    ("subsurface_scatter_quality", "high"),
    ("tessellation", "high"),
    ("decal_quality", "high"),
    ("deepsurface_quality", "high"),
    ("pom_quality", "high"),
    ("damage_models_enabled", "on"),
    ("fur_display_quality", "high"),
    ("hair_gpu_memory_budget", "high"),
    ("hair_simulation_quality", "high"),
    ("map_msaa", "on"),
    ("water_quality", "high"),
    ("water_lighting_quality", "high"),
    ("water_simulation_quality", "high"),
    ("water_surface_wave_sim_quality", "high"),
    ("volumetrics_quality", "medium"),
    ("volumetrics_lighting_quality", "medium"),
    ("rt_directional_shadows", "low"),
    ("directional_shadow_quality", "medium"),
    ("local_shadow_quality", "medium"),
    ("shadow_soft_shadows", "medium"),
    ("shadow_alpha_shadow_quality", "medium"),
    ("shadow_alpha_tinted_shadows", "off"),
    ("shadow_grass_shadows", "medium"),
    ("shadow_long_shadows", "off"),
    ("shadow_particle_shadows", "off"),
    ("directional_screen_space_shadow_quality", "0"),
];

fn apply_ps5_pro_vr_preset(s: &mut State, enable: bool) {
    for &(key, val) in PS5_PRO_VR_PRESET {
        let Some(o) = s.opts.iter().position(|opt| opt.def.key == key) else {
            continue;
        };
        let pick = if enable {
            s.opts[o]
                .def
                .choices
                .iter()
                .position(|c| c.text.eq_ignore_ascii_case(val))
        } else {
            None
        };
        change(s, o, pick);
    }
}

fn nearest_u32(steps: &[u32], val: u32) -> usize {
    steps.iter().enumerate().min_by_key(|(_, a)| a.abs_diff(val)).map_or(0, |(i, _)| i)
}

// Runtime IDs and values in the same display order as the VR launcher.
const VR_FG_BACKENDS: &[u32] = &[1, 0]; // OFA, DLSS
const VR_OFA_RESOLUTIONS: &[u32] = &[25, 50];
const VR_ALTERNATE_OUTPUTS: &[(&str, u32, bool)] = &[
    ("Hybrid 2x", 1, true), ("Hybrid 4x", 2, true),
    ("DLSS FG 2x", 1, false), ("DLSS FG 4x", 2, false),
];
// Alternate AER has its own saved mode. The optional nonlinear entry is
// still a launcher flag on mode 5, appended after the standard projections.
const ALTERNATE_AER_INDEX: usize = 8;
const NONLINEAR_INDEX: usize = ALTERNATE_AER_INDEX + 1;
const DUAL_PASS_MODE: u32 = 10;
const NATIVE_OUTPUTS: [&str; 7] = ["Native 1x", "Hybrid 2x", "Hybrid 3x", "Hybrid 4x", "DLSS FG 2x", "DLSS FG 3x", "DLSS FG 4x"];

// The native mode has a stable runtime ID even when Nonlinear is hidden.
fn dual_pass_index(nonlinear: bool) -> usize {
    NONLINEAR_INDEX + usize::from(nonlinear)
}

fn stereo_choices(nonlinear: bool, dual_pass: bool) -> Vec<String> {
    let mut modes = vec![
        "Parallel (Depth 3D)".into(),
        "Converged (Depth 3D)".into(),
        "AER + Reconstruction".into(),
        "Synced Stereo (Non-AER)".into(),
        "Mono (2D VR)".into(),
        "AER + Reconstruction + FrameGen".into(),
        "Kestrel Hybrid".into(),
        "Kestrel Hybrid + DLSS FG".into(),
        "Alternate AER (OFXR)".into(),
    ];
    if nonlinear {
        modes.push("Nonlinear AFW + DLSS FG (Restart)".into());
    }
    if dual_pass {
        modes.push("Native Stereo (Dual Pass)".into());
    }
    modes
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VrRow {
    FirstPerson,
    DisplayMode,
    ConsoleProfile,
    Resolution,
    StereoMode,
    ReconstructionFramework,
    AlternateOutput,
    NativeOutput,
    AerCabinSr,
    AerMotionRecovery,
    NonlinearOuter,
    NonlinearGrid,
    NonlinearGaze,
    OfxrMode,
    HairSync,
    AdaptiveLod,
    PacingTrace,
    HudFollow,
    CameraPrediction,
    AfwNear,
    AfwNearVeh,
    HybridFill,
    HybridReflect,
    HybridDebug,
    TrackedHands,
    WristPitch,
    FgBackend,
    FgHalfLock,
    OfaResolution,
    FoveatedDlss,
    CheekyPeriphDlaa,
    DlssNr,
    DlssNrStyle,
    Vrs,
    RayTracing,
    RtPerEye,
    RtHistoryFix,
    RtReflHistory,
    TimeOfDay,
    PerfOverlay,
    Fov,
    MenuScreen,
    MotionControls,
    AimEye,
    AimHud3d,
    VehicleHeadAim,
    HandMarkers,
    DpadMod,
    WeaponCalibration,
    VirtualStock,
    TwoHandGrab,
    ManualReload,
    RevolverReload,
    WeaponRecoil,
    ShotgunPump,
    WeaponSync,
    WeaponFingers,
    BarrelShots,
    AimDot,
    BodyModel,
    WeaponForward,
    WeaponUp,
    WeaponRight,
    WeaponPitch,
    WeaponYaw,
    WeaponRoll,
    SupportForward,
    SupportUp,
    SupportRight,
    SupportPitch,
    SupportYaw,
    SupportRoll,
    WeaponReset,
    WeaponSave,
    Recenter,
    WorldScale,
    HudScale,
    Sharpening,
    EdgeFade,
    ThrottleMirror,
    ContentFilter,
    NoNudity,
}

const VR_ROWS: &[VrRow] = &[
    VrRow::FirstPerson,
    VrRow::DisplayMode,
    VrRow::StereoMode,
    VrRow::ReconstructionFramework,
    VrRow::AlternateOutput,
    VrRow::NativeOutput,
    VrRow::NonlinearOuter,
    VrRow::NonlinearGrid,
    VrRow::NonlinearGaze,
    VrRow::OfxrMode,
    VrRow::FgBackend,
    VrRow::FgHalfLock,
    VrRow::OfaResolution,
    VrRow::AerCabinSr,
    VrRow::AerMotionRecovery,
    VrRow::Fov,
    VrRow::Sharpening,
    VrRow::TrackedHands,
    VrRow::WristPitch,
    VrRow::MotionControls,
    VrRow::AimEye,
    VrRow::AimHud3d,
    VrRow::VehicleHeadAim,
    VrRow::HandMarkers,
    VrRow::DpadMod,
    VrRow::WeaponCalibration,
    VrRow::TwoHandGrab,
    VrRow::ManualReload,
    VrRow::RevolverReload,
    VrRow::WeaponRecoil,
    VrRow::ShotgunPump,
    VrRow::WeaponSync,
    VrRow::WeaponFingers,
    VrRow::BarrelShots,
    VrRow::AimDot,
    VrRow::BodyModel,
    VrRow::VirtualStock,
    VrRow::Recenter,
    VrRow::AfwNear,
    VrRow::AfwNearVeh,
    VrRow::HybridReflect,
    VrRow::HybridDebug,
    VrRow::FoveatedDlss,
    VrRow::CheekyPeriphDlaa,
    VrRow::DlssNr,
    VrRow::DlssNrStyle,
    VrRow::WorldScale,
    VrRow::HudScale,
    VrRow::MenuScreen,
    VrRow::ContentFilter,
    VrRow::NoNudity,
];

const VR_ADV_ROWS: &[VrRow] = &[
    VrRow::Resolution,
    VrRow::Vrs,
    VrRow::HairSync,
    VrRow::AdaptiveLod,
    VrRow::RayTracing,
    VrRow::RtPerEye,
    VrRow::ConsoleProfile,
    VrRow::PerfOverlay,
    VrRow::TimeOfDay,
    VrRow::HudFollow,
    VrRow::CameraPrediction,
    VrRow::RtHistoryFix,
    VrRow::RtReflHistory,
    VrRow::HybridFill,
    VrRow::EdgeFade,
    VrRow::ThrottleMirror,
    VrRow::PacingTrace,
];

/// The Weapon Calibration submenu, opened from its row on the VR page.
const WEAPON_ROWS: &[VrRow] = &[
    VrRow::WeaponForward,
    VrRow::WeaponUp,
    VrRow::WeaponRight,
    VrRow::WeaponPitch,
    VrRow::WeaponYaw,
    VrRow::WeaponRoll,
    VrRow::SupportForward,
    VrRow::SupportUp,
    VrRow::SupportRight,
    VrRow::SupportPitch,
    VrRow::SupportYaw,
    VrRow::SupportRoll,
    VrRow::WeaponReset,
    VrRow::WeaponSave,
];

/// The rows of the submenu that show at once: few, so the weapon stays in sight.
const WEAPON_VISIBLE: usize = 8;

const NO_WEAPON: &str = "Hold a weapon in your right hand first.";

/// The calibration field a submenu row edits: millimetres for the first three, then degrees,
/// up to `vr::WEAPON_CALIB_LIMITS[field]` either way.
fn weapon_field(r: VrRow) -> Option<usize> {
    Some(match r {
        VrRow::WeaponForward => 0,
        VrRow::WeaponUp => 1,
        VrRow::WeaponRight => 2,
        VrRow::WeaponPitch => 3,
        VrRow::WeaponYaw => 4,
        VrRow::WeaponRoll => 5,
        VrRow::SupportForward => 6,
        VrRow::SupportUp => 7,
        VrRow::SupportRight => 8,
        VrRow::SupportPitch => 9,
        VrRow::SupportYaw => 10,
        VrRow::SupportRoll => 11,
        _ => return None,
    })
}

fn weapon_choices(field: usize) -> Vec<String> {
    let lim = larp_gpu::vr::WEAPON_CALIB_LIMITS[field];
    let unit = if field % 6 < 3 { "mm" } else { "deg" };
    (-lim..=lim).map(|v| if v == 0 { format!("0 {unit}") } else { format!("{v:+} {unit}") }).collect()
}

/// The rows of a VR page as the menu shows them now, the open submenu's in their place.
fn vr_rows_shown(s: &State, page: usize) -> Vec<VrRow> {
    if page == VR_PAGE && s.menu.weapon_menu.is_some() { WEAPON_ROWS.to_vec() } else { vr_rows_for(page) }
}

fn open_weapon_menu(s: &mut State) {
    s.menu.weapon_menu = Some((s.menu.cursor[VR_PAGE], s.menu.top[VR_PAGE]));
    s.menu.cursor[VR_PAGE] = 0;
    s.menu.top[VR_PAGE] = 0;
}

/// Leaves the submenu, back on the VR page's row that opened it. A value still being
/// chosen returns to what it was.
fn leave_weapon_menu(s: &mut State) {
    if let Some((id, calib)) = s.menu.weapon_edit.take() {
        larp_gpu::vr::set_weapon_calib(id, calib);
    }
    if let Some((cursor, top)) = s.menu.weapon_menu.take() {
        overlay::hide_in_view();
        s.menu.cursor[VR_PAGE] = cursor;
        s.menu.top[VR_PAGE] = top;
    }
}

fn fg_option_selected() -> bool {
    larp_gpu::vr::afw_fg_selected()
        || (!larp_gpu::vr::stereo_aer() && larp_gpu::vr::ofxr_allow_dlssfg())
}

fn vr_rows_for(page: usize) -> Vec<VrRow> {
    let mode = larp_gpu::vr::stereo_mode();
    let reconstruction = matches!(mode, 2 | 5);
    let osr = reconstruction && larp_gpu::vr::osr_selected();
    let pd_afw = reconstruction && !osr;
    let hybrid = larp_gpu::vr::hybrid_selected();
    let native = mode == DUAL_PASS_MODE;
    let alternate = mode == ALTERNATE_AER_INDEX as u32;
    if page == VR_ADV_PAGE {
        return VR_ADV_ROWS
            .iter()
            .copied()
            .filter(|row| match row {
                VrRow::HybridFill => !hybrid && !osr && !alternate && !native,
                VrRow::CameraPrediction => !osr && !alternate && !native,
                VrRow::RtPerEye => !native && larp_gpu::xr::supported_mode(),
                VrRow::RtHistoryFix | VrRow::RtReflHistory => {
                    !native && (!larp_gpu::xr::supported_mode() || !larp_gpu::vr::rt_per_eye())
                }
                _ => true,
            })
            .collect();
    }
    let aer = larp_gpu::vr::stereo_aer();
    let fg_on = fg_option_selected();
    let backend = larp_gpu::vr::framegen::backend();
    VR_ROWS
        .iter()
        .copied()
        .filter(|row| match row {
            VrRow::ReconstructionFramework | VrRow::AimHud3d => reconstruction,
            VrRow::AlternateOutput => alternate,
            VrRow::NativeOutput => native,
            VrRow::AerCabinSr => reconstruction,
            VrRow::AerMotionRecovery => reconstruction || alternate,
            VrRow::OfxrMode => !aer && !native,
            VrRow::NonlinearOuter | VrRow::NonlinearGrid | VrRow::NonlinearGaze => mode == 5 && launcher_nonlinear_flag(),
            VrRow::FgBackend => mode == 5,
            VrRow::FgHalfLock => fg_on && !native,
            VrRow::OfaResolution => (alternate && larp_gpu::vr::framegen::alternate_hybrid()) || (native && larp_gpu::vr::native_rate() > 1 && !larp_gpu::vr::native_dlss())
                || (mode == 5 && backend == 1),
            VrRow::AfwNear | VrRow::AfwNearVeh => pd_afw || hybrid,
            VrRow::HybridReflect => pd_afw || hybrid,
            VrRow::HybridDebug => hybrid,
            _ => true,
        })
        .collect()
}

fn resolution_opt(s: &State) -> Option<usize> {
    s.opts.iter().position(|o| o.def.key == "resolution")
}

/// Indices into `resolution`'s `choices` that are VR resolutions:
/// OpenXR Auto, 1.08:1 HMD-matched presets and 4:3 presets.
fn vr_resolution_indices(s: &State) -> Vec<usize> {
    let Some(o) = resolution_opt(s) else { return Vec::new() };
    s.opts[o]
        .def
        .choices
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            if c.text == "auto" {
                return Some(i);
            }
            let (ws, hs) = c.text.split_once('x')?;
            let w: u64 = ws.parse().ok()?;
            let h: u64 = hs.parse().ok()?;
            if h == 0 {
                return None;
            }
            let ratio_x100 = (w * 100) / h;
            let is_hmd_108 = (106..=110).contains(&ratio_x100);
            let is_4_3 = w * 3 == h * 4;
            (is_hmd_108 || is_4_3).then_some(i)
        })
        .collect()
}

fn vr_choices(s: &State, r: VrRow) -> Vec<String> {
    match r {
        VrRow::FirstPerson => vec!["Third Person".into(), "First Person".into()],
        VrRow::DisplayMode => vec![
            "VR (Head Tracked)".into(),
            "3D Screen (Small)".into(),
            "3D Screen (Medium)".into(),
            "3D Screen (Large)".into(),
            "3D Screen (IMAX)".into(),
        ],
        VrRow::ConsoleProfile => {
            let booted_s = larp_gpu::console::current() == larp_gpu::console::Console::SeriesS;
            vec![
                if booted_s { "Xbox Series X (Restart)".into() } else { "Xbox Series X".into() },
                if booted_s { "Xbox Series S".into() } else { "Xbox Series S (Restart)".into() },
                if booted_s { "PS5 Pro (VR-Tuned, Restart)".into() } else { "PS5 Pro (VR-Tuned)".into() },
            ]
        }
        VrRow::Resolution => {
            if let Some(o) = resolution_opt(s) {
                vr_resolution_indices(s)
                    .into_iter()
                    .map(|i| match s.opts[o].def.choices[i].text {
                        "auto" => "Auto (OpenXR)".to_owned(),
                        text => text.to_owned(),
                    })
                    .collect()
            } else {
                vec!["2688x2496".into()]
            }
        }
        VrRow::StereoMode => stereo_choices(nonlinear_available(), larp_gpu::vr::dual_pass_available()),
        VrRow::NativeOutput => NATIVE_OUTPUTS.iter().map(|&name| name.into()).collect(),
        VrRow::NonlinearOuter => vec![
            "Mild (3/4 Outer)".into(),
            "Strong (1/2 Outer)".into(),
            "Extreme (1/4, Exp.)".into(),
        ],
        VrRow::NonlinearGrid => vec![
            "Columns (X Only)".into(),
            "2D Grid (9-Tile)".into(),
        ],
        VrRow::NonlinearGaze => vec![
            "Off (Centered)".into(),
            "On (Eye-Tracked)".into(),
        ],
        VrRow::ReconstructionFramework => vec!["AFW".into(), "OSR".into()],
        VrRow::AlternateOutput => VR_ALTERNATE_OUTPUTS.iter().map(|&(label, _, _)| label.into()).collect(),
        VrRow::OfxrMode => vec![
            "Auto (DLSS-FG)".into(),
            "DLSS-FG (Optical Flow)".into(),
            "DLSS-FG (Game MVs)".into(),
            "Depth ASW (No DLSS-FG)".into(),
            "ATW Only (No FG / ASW)".into(),
        ],
        VrRow::HairSync => vec!["Off".into(), "On".into()],
        VrRow::AdaptiveLod => vec!["Off".into(), "Grass and clutter".into(), "Grass, clutter + distance".into()],
        VrRow::PacingTrace => vec!["Off".into(), "On".into()],
        VrRow::HudFollow => vec!["Head (default)".into(), "Lazy".into(), "Room".into()],
        VrRow::AfwNear => ["Off", "0.50 m", "0.75 m", "1.00 m", "1.25 m", "1.50 m"].map(String::from).to_vec(),
        VrRow::AfwNearVeh => vec!["Off".into(), "On (1.35 m)".into()],
        VrRow::HybridReflect => vec!["Off".into(), "On".into(), "Debug (Magenta = Fixed, Cyan = Missed)".into()],
        VrRow::HybridDebug => vec!["Off".into(), "No reconstruction (flat)".into(), "Color paths".into()],
        VrRow::CameraPrediction | VrRow::HybridFill => vec!["Off".into(), "On".into()],
        VrRow::WristPitch => (-18..=18).map(|i| match i {
            0 => "Auto (0 deg)".into(), _ => format!("{:+} deg", i*5)
        }).collect(),
        VrRow::TrackedHands => vec!["Off".into(), if larp_gpu::vr::larp_arms() && !crate::firstperson::on() {
            "Paused (third person)".into()
        } else { "On (first person)".into() }, "External mod (body mod arms)".into()],
        VrRow::FgBackend => vec!["OFA".into(), "DLSS FrameGen".into()],
        VrRow::OfaResolution => VR_OFA_RESOLUTIONS.iter().map(|n| format!("{n}%")).collect(),
        VrRow::FgHalfLock => {
            // Live from the headset: Quest 3 runs 72/80/90/96/100/120/144 Hz.
            let at = |div: f32| match larp_gpu::vr::display_hz() {
                Some(hz) => format!("{:.0} fps @ {:.0} Hz", hz / div, hz),
                None => "headset-synced".to_owned(),
            };
            let mut options = vec![
                format!("2x ({})", at(2.0)),
                format!("3x ({})", at(3.0)),
            ];
            if larp_gpu::vr::stereo_mode() == 5 && larp_gpu::vr::framegen::backend() != 0 {
                options.push(format!("4x ({})", at(4.0)));
            }
            options
        }
        VrRow::FoveatedDlss => vec![
            "Off (100% Full)".into(),
            "Quality (75% Center)".into(),
            "Balanced (65% Center)".into(),
            "Performance (55% Center)".into(),
            "Aggressive (45% Center)".into(),
            "Ultra (35% - Eye-Tracked)".into(),
            "Extreme (25% - Eye-Tracked)".into(),
        ],
        VrRow::CheekyPeriphDlaa => vec![
            "Off (Karis AA)".into(),
            "On (Extra VRAM)".into(),
        ],
        VrRow::DlssNr => vec![
            "Off".into(),
            "Subtle (0.5x - Foveated)".into(),
            "Balanced (1.0x - Foveated)".into(),
            "Strong (1.5x - Foveated)".into(),
        ],
        VrRow::DlssNrStyle => vec![
            "Style A (Standard)".into(),
            "Style B (Natural)".into(),
            "Style C (Cinematic)".into(),
        ],
        VrRow::Vrs => vec![
            "Off (1x1 Native)".into(),
            "Quality (Eye-Tracked 2x2)".into(),
            "Balanced (Eye-Tracked 2x2)".into(),
            "Performance (Tight + 4x4 Edge)".into(),
        ],
        VrRow::RayTracing => vec![
            "Full (Console Default)".into(),
            "VR Clean (RT GI + Refl, Raster Shadows)".into(),
            "GI Only (No Refl / RT Shadows)".into(),
            "Off (All RT Disabled)".into(),
        ],
        VrRow::AerCabinSr | VrRow::AerMotionRecovery | VrRow::RtPerEye => vec!["Off".into(), "On".into()],
        VrRow::RtHistoryFix => vec![
            "Off (Game Default)".into(),
            "Reflections Only (Keep GI History)".into(),
            "Reflections + GI (Grainy Shadows)".into(),
        ],
        VrRow::RtReflHistory => larp_gpu::vr::RT_REFL_HISTORY_STEPS
            .iter()
            .map(|&n| match n {
                0 => "Game Default".to_string(),
                1 => "1 Frame (No Accumulation)".to_string(),
                n => format!("{n} Frames"),
            })
            .collect(),
        VrRow::TimeOfDay => vec!["Auto".into(), "Morning (7:00)".into(), "Afternoon (14:00)".into(), "Evening (18:30)".into(), "Night (22:30)".into()],
        VrRow::PerfOverlay => vec!["Off".into(), "Small (Compact In-VR Pill)".into(), "Medium (Full Stats)".into()],
        VrRow::MenuScreen => VR_MENU_SCREEN_STEPS
            .iter()
            .map(|&d| match d {
                0 => "Follow Game FOV (old)".to_string(),
                55 => "55 deg (Default)".to_string(),
                d => format!("{d} deg"),
            })
            .collect(),
        VrRow::Fov => VR_VFOV_CLAMP_STEPS.iter().map(|&d| match d { 0 => "Game Default".into(), 95 => "95 deg (Full VR)".into(), v => format!("{v} deg") }).collect(),
        VrRow::MotionControls => vec!["Off".into(), "On (Gun Aim with LT)".into()],
        VrRow::VehicleHeadAim | VrRow::AimHud3d => vec!["Off".into(), "On".into()],
        VrRow::AimEye => vec!["Off (Both Eyes)".into(), "Right Eye".into(), "Left Eye".into()],
        VrRow::HandMarkers => vec!["Off".into(), "On".into()],
        VrRow::DpadMod => vec!["Thumbrest".into(), "A + B Touch".into(), "Both (Thumbrest or A+B)".into(), "Off (Physical D-Pad)".into(), "Thumbrest (Idle Right Stick)".into()],
        VrRow::Recenter => vec!["Recenter Now".into()],
        VrRow::WeaponCalibration => vec!["Open >".into()],
        VrRow::ManualReload | VrRow::WeaponFingers | VrRow::BarrelShots | VrRow::AimDot => vec!["Off".into(), "On".into()],
        VrRow::RevolverReload => vec!["Round by Round".into(), "All Together".into()],
        VrRow::WeaponRecoil => vec!["Off".into(), "Light".into(), "Medium".into(), "Strong".into()],
        VrRow::ShotgunPump => vec!["Automatic".into(), "By Hand".into()],
        VrRow::WeaponSync => vec!["Last Hand Pose".into(), "Newest".into()],
        VrRow::BodyModel => vec!["Old Arms".into(), "New Arms".into(), "New Arms + Body".into()],
        VrRow::TwoHandGrab => vec!["Left Trigger".into(), "Automatic".into()],
        VrRow::VirtualStock => vec!["Off".into(), "Low".into(), "Medium".into(), "High".into()],
        VrRow::WeaponReset => vec!["Reset This Weapon".into()],
        VrRow::WeaponSave => vec![if larp_gpu::vr::weapon_calib_unsaved() { "Save (unsaved changes)" } else { "Saved" }.into()],
        VrRow::WeaponForward | VrRow::WeaponUp | VrRow::WeaponRight | VrRow::WeaponPitch | VrRow::WeaponYaw | VrRow::WeaponRoll
        | VrRow::SupportForward | VrRow::SupportUp | VrRow::SupportRight | VrRow::SupportPitch | VrRow::SupportYaw | VrRow::SupportRoll => {
            weapon_field(r).map(weapon_choices).unwrap_or_default()
        }
        VrRow::WorldScale => VR_SCALE_STEPS.iter().map(|&v| format!("{v:.2}x")).collect(),
        VrRow::HudScale => VR_HUD_STEPS.iter().map(|&v| if v >= 0.99 { "100% (Full Edges)".into() } else { format!("{:.0}% (Centered)", v * 100.0) }).collect(),
        VrRow::Sharpening => VR_SHARP_STEPS.iter().map(|&v| format!("{:.0}%", v * 100.0)).collect(),
        VrRow::EdgeFade => VR_FADE_STEPS.iter().map(|&v| format!("{v:.1} deg")).collect(),
        VrRow::ThrottleMirror => vec!["Full Rate".into(), "Throttled (VR Perf)".into()],
        VrRow::ContentFilter => vec!["Off".into(), "On (Mute Profanity)".into()],
        VrRow::NoNudity => vec!["Off".into(), "On (CERO Modesty)".into()],
    }
}

fn vr_current_idx(s: &State, r: VrRow) -> usize {
    use larp_gpu::vr;
    match r {
        VrRow::FirstPerson => usize::from(crate::firstperson::on()),
        VrRow::DisplayMode => (vr::display_mode() as usize).min(4),
        VrRow::ConsoleProfile => (vr::console_profile() as usize).min(2),
        VrRow::Resolution => resolution_opt(s).map_or(0, |o| {
            let indices = vr_resolution_indices(s);
            let default_pos = indices
                .iter()
                .position(|&i| s.opts[o].def.choices[i].text == "2688x2496")
                .unwrap_or(0);
            let opt = &s.opts[o];
            let selected = match &opt.env {
                Some((text, _)) => opt.def.choices.iter().position(|c| c.text.eq_ignore_ascii_case(text)),
                None => opt.wanted,
            };
            let Some(real_idx) = selected else { return default_pos };
            indices.iter().position(|&i| i == real_idx).unwrap_or(default_pos)
        }),
        VrRow::StereoMode => {
            if vr::stereo_mode() == DUAL_PASS_MODE {
                dual_pass_index(nonlinear_available())
            } else if vr::stereo_mode() == 5 && launcher_nonlinear_flag() {
                NONLINEAR_INDEX
            } else {
                (vr::stereo_mode() as usize).min(ALTERNATE_AER_INDEX)
            }
        }
        VrRow::ReconstructionFramework => vr::reconstruction_framework() as usize,
        VrRow::NativeOutput => vr::native_rate().clamp(1, 4) as usize - 1 + if vr::native_dlss(){3}else{0},
        VrRow::AlternateOutput => {
            let mode = (vr::framegen::alternate_output(), vr::framegen::alternate_hybrid());
            VR_ALTERNATE_OUTPUTS.iter().position(|&(_, output, hybrid)| (output, hybrid) == mode).unwrap_or(0)
        }
        VrRow::OfxrMode => (vr::ofxr_mode() as usize).min(4),
        VrRow::NonlinearOuter => launcher_env_i32("nonlinear_outer", 0).clamp(0, 2) as usize,
        VrRow::NonlinearGrid => launcher_env_i32("nonlinear_grid", 0).clamp(0, 1) as usize,
        VrRow::NonlinearGaze => usize::from(launcher_env_i32("nonlinear_gaze", 0) != 0),
        VrRow::HairSync => usize::from(vr::hair_sync()),
        VrRow::AdaptiveLod => vr::adaptive_lod() as usize,
        VrRow::PacingTrace => vr::pacing_trace() as usize,
        VrRow::HudFollow => vr::hud_follow() as usize,
        VrRow::CameraPrediction => vr::camera_prediction() as usize,
        VrRow::AfwNear => vr::afw_near() as usize,
        VrRow::AfwNearVeh => vr::afw_near_veh() as usize,
        VrRow::HybridFill => vr::hybrid_fill() as usize,
        VrRow::HybridReflect => vr::hybrid_reflect() as usize,
        VrRow::HybridDebug => vr::hybrid_debug() as usize,
        VrRow::WristPitch => ((vr::wrist_pitch_deg()+90)/5) as usize,
        VrRow::TrackedHands => vr::tracked_hands() as usize,
        VrRow::FgBackend => nearest_u32(VR_FG_BACKENDS, vr::framegen::backend()),
        VrRow::OfaResolution if vr::alternate_selected() || vr::stereo_mode() == DUAL_PASS_MODE => nearest_u32(VR_OFA_RESOLUTIONS, vr::framegen::alternate_resolution()),
        VrRow::OfaResolution => nearest_u32(VR_OFA_RESOLUTIONS, vr::framegen::ofa_resolution()),
        VrRow::FgHalfLock if vr::stereo_mode() == 5 => vr::framegen::multiplier().saturating_sub(2) as usize,
        VrRow::FgHalfLock => usize::from(vr::fps_lock_mode() == 2),
        VrRow::FoveatedDlss => nearest_u32(VR_FOV_DLSS_STEPS, vr::foveated_dlss_pct()),
        VrRow::CheekyPeriphDlaa => usize::from(vr::cheeky_periph_dlaa()),
        VrRow::DlssNr => (vr::dlss_nr_mode() as usize).min(3),
        VrRow::DlssNrStyle => (vr::dlss_nr_style() as usize).min(2),
        VrRow::Vrs => (vr::vrs_mode() as usize).min(3),
        VrRow::RayTracing => (vr::rt_mode() as usize).min(3),
        VrRow::RtPerEye => usize::from(vr::rt_per_eye()),
        VrRow::AerCabinSr => usize::from(vr::aer_cabin_sr()),
        VrRow::AerMotionRecovery => usize::from(vr::aer_motion_recovery()),
        VrRow::RtHistoryFix => (vr::rt_history_fix() as usize).min(2),
        VrRow::RtReflHistory => larp_gpu::vr::RT_REFL_HISTORY_STEPS
            .iter()
            .position(|&n| n == vr::rt_refl_history())
            .unwrap_or(0),
        VrRow::TimeOfDay => (vr::time_of_day_mode() as usize).min(4),
        VrRow::PerfOverlay => larp_gpu::overlay::perf::size() as usize,
        VrRow::Fov => nearest_u32(VR_VFOV_CLAMP_STEPS, vr::vfov_clamp_deg()),
        VrRow::MenuScreen => VR_MENU_SCREEN_STEPS.iter().position(|&d| d == vr::menu_screen_deg()).unwrap_or(5),
        VrRow::MotionControls => usize::from(vr::motion_controls()),
        VrRow::VehicleHeadAim => usize::from(vr::vehicle_hud::enabled()),
        VrRow::AimHud3d => usize::from(vr::aim_hud::enabled()),
        VrRow::AimEye => (vr::aim_eye() as usize).min(2),
        VrRow::HandMarkers => usize::from(vr::hand_markers()),
        VrRow::DpadMod => (vr::dpad_mod_mode() as usize).min(4),
        VrRow::Recenter => 0,
        VrRow::VirtualStock => vr::virtual_stock() as usize,
        VrRow::TwoHandGrab => vr::two_hand_grab() as usize,
        VrRow::ManualReload => vr::manual_reload() as usize,
        VrRow::WeaponFingers => vr::weapon_fingers() as usize,
        VrRow::BarrelShots => vr::barrel_shots() as usize,
        VrRow::AimDot => vr::aim_dot() as usize,
        VrRow::BodyModel => vr::body_ik() as usize,
        VrRow::ShotgunPump => vr::shotgun_pump() as usize,
        VrRow::WeaponSync => vr::weapon_sync() as usize,
        VrRow::WeaponRecoil => vr::weapon_recoil() as usize,
        VrRow::RevolverReload => vr::revolver_reload() as usize,
        VrRow::WeaponCalibration | VrRow::WeaponReset | VrRow::WeaponSave => 0,
        VrRow::WeaponForward | VrRow::WeaponUp | VrRow::WeaponRight | VrRow::WeaponPitch | VrRow::WeaponYaw | VrRow::WeaponRoll
        | VrRow::SupportForward | VrRow::SupportUp | VrRow::SupportRight | VrRow::SupportPitch | VrRow::SupportYaw | VrRow::SupportRoll => {
            weapon_field(r).map_or(0, |f| {
                (i32::from(vr::weapon_calib(vr::current_weapon())[f]) + vr::WEAPON_CALIB_LIMITS[f]) as usize
            })
        }
        VrRow::WorldScale => nearest_idx(VR_SCALE_STEPS, vr::world_scale()),
        VrRow::HudScale => nearest_idx(VR_HUD_STEPS, vr::hud_scale()),
        VrRow::Sharpening => nearest_idx(VR_SHARP_STEPS, vr::sharpness()),
        VrRow::EdgeFade => nearest_idx(VR_FADE_STEPS, vr::edge_fade_deg()),
        VrRow::ThrottleMirror => usize::from(vr::throttle_desktop_mirror()),
        VrRow::ContentFilter => usize::from(vr::content_filter() || crate::profanity::enabled()),
        VrRow::NoNudity => usize::from(crate::modesty::enabled()),
    }
}

fn launcher_env_ini_path() -> std::path::PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    base.join("larp").join("launcher_env.ini")
}

fn launcher_env_i32(key: &str, default: i32) -> i32 {
    let Ok(text) = std::fs::read_to_string(launcher_env_ini_path()) else {
        return default;
    };
    text.lines()
        .find_map(|line| {
            let (k, v) = line.split_once('=')?;
            k.trim().eq_ignore_ascii_case(key).then(|| v.trim().parse::<i32>().ok())?
        })
        .unwrap_or(default)
}

fn set_launcher_env_val(key: &str, val: &str) {
    let path = launcher_env_ini_path();
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    let mut found = false;
    for line in existing.lines() {
        if let Some((k, _)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case(key)
        {
            lines.push(format!("{key} = {val}"));
            found = true;
        } else {
            lines.push(line.to_string());
        }
    }
    if !found {
        lines.push(format!("{key} = {val}"));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, format!("{}\n", lines.join("\n")));
}

// Mode 5 is also used by the standard renderer. A saved preference from
// another installation must not relabel an OSR or OFA session as nonlinear.
fn nonlinear_available() -> bool {
    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let installed = *INSTALLED.get_or_init(|| {
        std::env::current_exe().ok().and_then(|exe| {
            Some(exe.parent()?.join("nonlinear").join("larp.exe").is_file())
        }).unwrap_or(false)
    });
    installed && !larp_gpu::vr::osr_selected() && larp_gpu::vr::framegen::backend() == 0
}

fn launcher_nonlinear_flag() -> bool {
    nonlinear_available() && launcher_env_i32("nonlinear_renderer", 0) == 1
}

fn set_launcher_nonlinear_flag(on: bool) {
    set_launcher_env_val("nonlinear_renderer", if on { "1" } else { "0" });
}

fn vr_apply(s: &mut State, r: VrRow, idx: usize) {
    use larp_gpu::vr;
    match r {
        VrRow::FirstPerson => {
            if let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson) {
                change(s,o,Some(usize::from(idx!=0)));
            }
        }
        VrRow::DisplayMode => vr::set_display_mode(idx as u32),
        VrRow::ConsoleProfile => {
            let prev = vr::console_profile();
            let next = (idx as u32).min(2);
            vr::set_console_profile(next);
            if next == 2 {
                apply_ps5_pro_vr_preset(s, true);
            } else if prev == 2 {
                apply_ps5_pro_vr_preset(s, false);
            }
            s.menu.note = Some(if next == 2 {
                "PS5 Pro (VR-Tuned) applied — restart for full effect if switching from Series S.".to_owned()
            } else {
                "Console Profile saved — takes effect on next restart.".to_owned()
            });
        }
        VrRow::Resolution => {
            if let Some(o) = resolution_opt(s) {
                if s.opts[o].env.is_some() {
                    s.menu.note = Some("Fixed by LARP_RESOLUTION for this launch.".to_owned());
                    return;
                }
                let real_idx = vr_resolution_indices(s).get(idx).copied();
                change(s, o, real_idx);
                if s.opts[o].wanted == real_idx {
                    s.menu.note = Some("Resolution saved — takes effect on next restart.".to_owned());
                }
            }
            return;
        }
        VrRow::StereoMode => {
            if idx == dual_pass_index(nonlinear_available()) && vr::dual_pass_available() {
                if nonlinear_available() { set_launcher_nonlinear_flag(false); }
                vr::set_stereo_mode(DUAL_PASS_MODE);
                if !larp_gpu::xr::enabled_at_launch() {
                    s.menu.note = Some("Restart for separate Native RT histories.".to_owned());
                }
            } else if idx == NONLINEAR_INDEX {
                if !nonlinear_available() {
                    return;
                }
                vr::set_stereo_mode(5);
                set_launcher_nonlinear_flag(true);
                s.menu.note = Some("Nonlinear AFW saved — restart from the launcher to apply.".to_owned());
            } else if idx <= ALTERNATE_AER_INDEX {
                if nonlinear_available() {
                    set_launcher_nonlinear_flag(false);
                }
                vr::set_stereo_mode(idx as u32);
            }
        }
        VrRow::NonlinearOuter => {
            let v = idx.min(2).to_string();
            set_launcher_env_val("nonlinear_outer", &v);
            s.menu.note = Some("Nonlinear outer density saved — restart from the launcher to apply.".to_owned());
        }
        VrRow::NonlinearGrid => {
            let v = idx.min(1).to_string();
            set_launcher_env_val("nonlinear_grid", &v);
            s.menu.note = Some("Nonlinear grid layout saved — restart from the launcher to apply.".to_owned());
        }
        VrRow::NonlinearGaze => {
            let v = usize::from(idx != 0).to_string();
            set_launcher_env_val("nonlinear_gaze", &v);
            s.menu.note = Some("Nonlinear gaze tracking saved — restart from the launcher to apply.".to_owned());
        }
        VrRow::ReconstructionFramework => vr::set_reconstruction_framework(idx as u32),
        VrRow::OfxrMode => {
            vr::set_ofxr_mode(idx as u32);
            // When DLSS-FG is enabled in VR settings (modes 0..=2), also enable DLSS
            // Frame Generation in the main Picture settings menu if it is currently off.
            if idx <= 2 {
                if let Some(gen_o) = s.opts.iter().position(|o| o.def.target == Target::FrameGenerator) {
                    if s.opts[gen_o].wanted != Some(0) {
                        change(s, gen_o, Some(0)); // "dlss"
                    }
                }
                if let Some(fg_o) = s.opts.iter().position(|o| o.def.target == Target::FrameGeneration) {
                    if matches!(s.opts[fg_o].wanted, None | Some(0)) {
                        change(s, fg_o, Some(1)); // "2x"
                    }
                }
            }
        }
        VrRow::HairSync => vr::set_hair_sync(idx == 1),
        VrRow::AdaptiveLod => vr::set_adaptive_lod(idx as u32),
        VrRow::PacingTrace => vr::set_pacing_trace(idx as u32),
        VrRow::HudFollow => vr::set_hud_follow(idx as u32),
        VrRow::CameraPrediction => vr::set_camera_prediction(idx as u32),
        VrRow::AfwNear => vr::set_afw_near(idx as u32),
        VrRow::AerCabinSr => vr::set_aer_cabin_sr(idx != 0),
        VrRow::AerMotionRecovery => vr::set_aer_motion_recovery(idx != 0),
        VrRow::AfwNearVeh => vr::set_afw_near_veh(idx as u32),
        VrRow::HybridFill => vr::set_hybrid_fill(idx as u32),
        VrRow::HybridReflect => vr::set_hybrid_reflect(idx as u32),
        VrRow::HybridDebug => vr::set_hybrid_debug(idx as u32),
        VrRow::WristPitch => vr::set_wrist_pitch_deg(idx.min(36) as i32*5-90),
        VrRow::TrackedHands => {
            if idx == 2 {
                // An external body mod in mods\ moves the arms and aims with the hands:
                // larp-vr's IK and motion aim off, the camera mode left as it is.
                vr::set_motion_controls(false);
                vr::set_tracked_hands(2);
                s.menu.note = Some("An external body mod moves the arms (needs one in mods). Motion Controls turned off.".into());
                vr::save_settings();
                return;
            }
            if idx != 0 {
                if let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson) {
                    change(s,o,Some(1));
                }
                if !crate::firstperson::on() {
                    s.menu.note = Some("First Person is required. Check the camera setting.".into());
                    return;
                }
            }
            vr::set_tracked_hands(idx as u32);
        }
        VrRow::FgBackend => vr::framegen::set_backend(VR_FG_BACKENDS[idx.min(VR_FG_BACKENDS.len() - 1)]),
        VrRow::NativeOutput => {
            if vr::stereo_mode() == DUAL_PASS_MODE && idx < NATIVE_OUTPUTS.len() {
                vr::set_native_output(if idx>=4 {idx as u32-2} else {idx as u32+1},idx>=4);
            }
        }
        VrRow::AlternateOutput => {
            let &(_, output, hybrid) = VR_ALTERNATE_OUTPUTS.get(idx).unwrap_or(&VR_ALTERNATE_OUTPUTS[0]);
            vr::framegen::set_alternate_mode(output, hybrid);
        }
        VrRow::OfaResolution => {
            let resolution = VR_OFA_RESOLUTIONS[idx.min(VR_OFA_RESOLUTIONS.len() - 1)];
            if vr::alternate_selected() || vr::stereo_mode() == DUAL_PASS_MODE {
                vr::framegen::set_alternate_resolution(resolution);
            } else {
                vr::framegen::set_ofa_resolution(resolution);
            }
        }
        VrRow::FgHalfLock if vr::stereo_mode() == 5 => {
            vr::framegen::set_multiplier(idx as u32 + 2);
            if vr::framegen::backend() == 0 { vr::set_fps_lock_mode(idx as u32 + 1); }
        },
        VrRow::FgHalfLock => vr::set_fps_lock_mode(if idx == 1 { 2 } else { 1 }),
        VrRow::FoveatedDlss => vr::set_foveated_dlss_pct(VR_FOV_DLSS_STEPS[idx.min(VR_FOV_DLSS_STEPS.len() - 1)]),
        VrRow::CheekyPeriphDlaa => vr::set_cheeky_periph_dlaa(idx != 0),
        VrRow::DlssNr => vr::set_dlss_nr_mode(idx as u32),
        VrRow::DlssNrStyle => vr::set_dlss_nr_style(idx as u32),
        VrRow::Vrs => vr::set_vrs_mode(idx as u32),
        VrRow::RayTracing => {
            vr::set_rt_mode(idx as u32);
            // Sync the title's live (`When::Now`) native RT/screen-space shadow and water SSR toggles:
            // - Mode 0 (Full): all native RT shadows & water SSR at game defaults
            // - Mode 1 (VR Clean): native raster shadows (stops indoor/outdoor shadow jumping!)
            //   while keeping full RT GI + full RT & water reflections!
            // - Mode 2 (GI Only) / Mode 3 (Off): native raster shadows + water SSR off
            let shadow_val = if idx >= 1 { Some(0) } else { None };
            let ssr_val = if idx >= 2 { Some(0) } else { None };
            for (key, val) in [
                ("rt_local_shadows", shadow_val),
                ("rt_directional_shadows", shadow_val),
                ("rt_lod_light_shadows", shadow_val),
                ("rt_dynamic_shadows", shadow_val),
                ("directional_screen_space_shadow_quality", shadow_val),
                ("water_reflection_ssr", ssr_val),
            ] {
                if let Some(o) = s.opts.iter().position(|opt| opt.def.key == key) {
                    if s.opts[o].wanted != val {
                        change(s, o, val);
                    }
                }
            }
        }
        VrRow::RtPerEye => {
            vr::set_rt_per_eye(idx != 0);
            s.menu.note = Some("Per-eye RT saved. Restart the game to apply.".to_owned());
        }
        VrRow::RtHistoryFix => {
            vr::set_rt_history_fix(idx as u32);
            s.menu.note = Some("RT Stereo History Fix saved — takes effect on next launch.".to_owned());
        }
        VrRow::RtReflHistory => {
            vr::set_rt_refl_history(vr::RT_REFL_HISTORY_STEPS[idx.min(vr::RT_REFL_HISTORY_STEPS.len() - 1)]);
            s.menu.note = Some("RT Reflection History saved — takes effect on next launch.".to_owned());
        }
        VrRow::TimeOfDay => vr::set_time_of_day_mode(idx as u32),
        VrRow::PerfOverlay => {
            use larp_gpu::overlay::perf::{Size, set_size};
            set_size(match idx {
                1 => Size::Small,
                2 => Size::Medium,
                _ => Size::Off,
            });
        }
        VrRow::MenuScreen => vr::set_menu_screen_deg(VR_MENU_SCREEN_STEPS[idx.min(VR_MENU_SCREEN_STEPS.len() - 1)]),
        VrRow::Fov => {
            vr::set_hfov_clamp_deg(0);
            vr::set_vfov_clamp_deg(VR_VFOV_CLAMP_STEPS[idx.min(VR_VFOV_CLAMP_STEPS.len() - 1)]);
        }
        VrRow::MotionControls => vr::set_motion_controls(idx != 0),
        VrRow::VehicleHeadAim => vr::vehicle_hud::set_enabled(idx != 0),
        VrRow::AimHud3d => vr::aim_hud::set_enabled(idx != 0),
        VrRow::AimEye => vr::set_aim_eye(idx as u32),
        VrRow::HandMarkers => vr::set_hand_markers(idx != 0),
        VrRow::DpadMod => vr::set_dpad_mod_mode(idx as u32),
        VrRow::Recenter => vr::recenter(),
        VrRow::WeaponCalibration => open_weapon_menu(s),
        VrRow::VirtualStock => vr::set_virtual_stock(idx as u32),
        VrRow::TwoHandGrab => vr::set_two_hand_grab(idx as u32),
        VrRow::ManualReload => vr::set_manual_reload(idx as u32),
        VrRow::WeaponFingers => vr::set_weapon_fingers(idx as u32),
        VrRow::BarrelShots => vr::set_barrel_shots(idx as u32),
        VrRow::AimDot => vr::set_aim_dot(idx as u32),
        VrRow::BodyModel => vr::set_body_ik(idx as u32),
        VrRow::ShotgunPump => vr::set_shotgun_pump(idx as u32),
        VrRow::WeaponSync => vr::set_weapon_sync(idx as u32),
        VrRow::WeaponRecoil => vr::set_weapon_recoil(idx as u32),
        VrRow::RevolverReload => vr::set_revolver_reload(idx as u32),
        VrRow::WeaponReset => {
            let id = vr::current_weapon();
            vr::reset_weapon_calib(id);
            s.menu.note = Some(if id == 0 { NO_WEAPON } else { "Weapon reset. Use Save to keep it." }.to_owned());
        }
        VrRow::WeaponSave => {
            s.menu.note = Some(match vr::save_weapon_calib() {
                Ok((n, 0)) => format!("Saved {n} weapons to weapon_calibration.ini, beside larp.exe."),
                Ok((n, lost)) => format!("Saved {n} weapons. {lost} not identified: kept until you quit."),
                Err(e) => format!("Could not save weapon_calibration.ini ({e})."),
            });
        }
        VrRow::WeaponForward | VrRow::WeaponUp | VrRow::WeaponRight | VrRow::WeaponPitch | VrRow::WeaponYaw | VrRow::WeaponRoll
        | VrRow::SupportForward | VrRow::SupportUp | VrRow::SupportRight | VrRow::SupportPitch | VrRow::SupportYaw | VrRow::SupportRoll => {
            // The weapon this edit began on, even if another is drawn meanwhile.
            let id = s.menu.weapon_edit.map_or_else(vr::current_weapon, |(id, _)| id);
            if let Some(f) = weapon_field(r) {
                let mut calib = vr::weapon_calib(id);
                let lim = vr::WEAPON_CALIB_LIMITS[f];
                calib[f] = (idx as i32 - lim).clamp(-lim, lim) as i16;
                vr::set_weapon_calib(id, calib);
            }
        }
        VrRow::WorldScale => vr::set_world_scale(VR_SCALE_STEPS[idx.min(VR_SCALE_STEPS.len() - 1)]),
        VrRow::HudScale => vr::set_hud_scale(VR_HUD_STEPS[idx.min(VR_HUD_STEPS.len() - 1)]),
        VrRow::Sharpening => vr::set_sharpness(VR_SHARP_STEPS[idx.min(VR_SHARP_STEPS.len() - 1)]),
        VrRow::EdgeFade => vr::set_edge_fade_deg(VR_FADE_STEPS[idx.min(VR_FADE_STEPS.len() - 1)]),
        VrRow::ThrottleMirror => vr::set_throttle_desktop_mirror(idx != 0),
        VrRow::ContentFilter => {
            let on = idx != 0;
            vr::set_content_filter(on);
            crate::profanity::set_enabled(on);
        }
        VrRow::NoNudity => {
            let on = idx != 0;
            vr::set_no_nudity(on);
            crate::modesty::set_enabled(on);
        }
    }
    if !matches!(r, VrRow::Recenter | VrRow::WeaponCalibration) && !WEAPON_ROWS.contains(&r) {
        vr::save_settings();
    }
}

fn vr_row_meta(r: VrRow) -> (&'static str, &'static str) {
    match r {
        VrRow::FirstPerson => ("Camera Perspective", "Toggle First Person and Third Person live (or press F7)."),
        VrRow::DisplayMode => ("VR Display Mode", "VR (Head Tracked) is default, or choose a room-fixed 3D Screen (Small/Med/Large/IMAX)."),
        VrRow::ConsoleProfile => ("Console Profile", "Switch between Xbox Series X, Xbox Series S (lighter LODs for higher FPS), and PS5 Pro (VR-Tuned: higher textures/water/hair/shadows without heavy RR/RT/BVH)."),
        VrRow::Resolution => ("Resolution", "Output render resolution (takes effect on next start; saved to settings.ini)."),
        VrRow::StereoMode if larp_gpu::vr::stereo_mode() == DUAL_PASS_MODE =>
            ("Stereo Projection", "Dual Pass renders both eyes from one game update. Hybrid inserts intermediate pairs between complete stereo frames."),
        VrRow::NativeOutput => ("Native Output", "Hybrid or DLSS FG with per-eye motion. DLSS FG 3x and 4x require MFG support."),
        VrRow::StereoMode if larp_gpu::vr::alternate_selected() => ("Stereo Projection", if larp_gpu::vr::framegen::alternate_hybrid() {
            "Hybrid combines same-eye motion, depth and optical flow."
        } else {
            "DLSS Frame Generation uses separate motion, depth and history for each eye."
        }),
        VrRow::StereoMode => ("Stereo Projection", "AER alternates eyes. Select AFW or OSR under Reconstruction Framework. FrameGen adds intermediate stereo pairs."),
        VrRow::AlternateOutput => ("AER Output", "Per eye, 2x fills the missing view and 4x adds an intermediate stereo pair. DLSS FG 4x requires MFG support."),
        VrRow::AerCabinSr => ("DLSS cabin motion", "Correct nearby cockpit motion in DLSS Super Resolution for AFW and OSR. Independent of OSR cabin correction."),
        VrRow::AerMotionRecovery => ("AER motion recovery", "Recover rejected DLSS motion when nearby pixels agree across both frames. The cabin correction stays independent."),
        VrRow::ReconstructionFramework => ("Reconstruction Framework", "Switch between AFW and OSR during play. Reconstruction history warms up again. FrameGen settings stay the same."),
        VrRow::NonlinearOuter => ("Nonlinear Outer Density", "Restart from launcher. Lower resolution outside the fovea box. Mild (3/4) uses the custom lighting shader; Strong (1/2) & Extreme (1/4) save more pixels."),
        VrRow::NonlinearGrid => ("Nonlinear Grid Layout", "Restart from launcher. Columns warps X only (faster). 2D Grid warps X and Y (9-tile broadcast)."),
        VrRow::NonlinearGaze => ("Nonlinear Gaze Tracking", "Restart from launcher. Shifts the high-res fovea band toward OpenXR eye gaze (up to +/-1/8 screen)."),
        VrRow::OfxrMode => ("Frame Gen / OFXR", "Select frame generation or reprojection for Depth 3D, Synced Stereo and Mono. With a DLSS-FG choice, Depth 3D and Mono generate 2x at FPS Lock 1/2 and 3x at 1/3."),
        VrRow::HairSync => ("Hair Synchronization", "Capture hair color data earlier to reduce color flashes. Applies to new uploads immediately. Does not change hair position."),
        VrRow::AdaptiveLod => ("Adaptive LOD", "Adjust grass and small objects to sustain the real frame rate. Uses the headset refresh and FPS divider. Manual graphics overrides win."),
        VrRow::PacingTrace => ("Pacing diagnostics", "Log OpenXR timing, VR CPU work and OFA submission times."),
        VrRow::HudFollow => ("HUD follow", "Move the separate gameplay UI as you turn. Lazy follows large turns smoothly. Room uses the recentered direction."),
        VrRow::CameraPrediction => ("Camera Motion Prediction", "Experimental. Predict game camera movement for Hybrid and PureDark AFW with or without DLSS FG. Disable if you notice edge shimmer."),
        VrRow::AfwNear => ("Disable AFW up close", "PureDark AFW and Kestrel Hybrid. Inside this distance each eye shows its own last real image, turned with the head, instead of a reconstruction. Removes halos and trails around hands and close objects but may add judder to them."),
        VrRow::AfwNearVeh => ("Disable AFW in Vehicle", "PureDark AFW cockpit-only bypass (1.35 m) while driving. Keeps car interior and mirrors on the real eye without affecting on-foot."),
        VrRow::HybridFill => ("Hybrid edge fill (experimental)", "Native AFW fallback only. Look for background at stereo edges using both eyes. PureDark output is unchanged."),
        VrRow::HybridReflect => ("Mirror & reflection fix", "PureDark AFW and Kestrel Hybrid. Keeps mirrors, windshields, reflections, and highlights from jumping sideways in the reconstructed eye by matching them to that eye's own last view. Debug tints fixed pixels magenta and unmatched pixels cyan."),
        VrRow::HybridDebug => ("Kestrel debug view", "Diagnosis of halos in Kestrel Hybrid. No reconstruction: both eyes show the newest real view (flat, no 3D); a halo that stays comes from the upscaler or the game, not Kestrel. Color paths: red/blue = fringe/hole stretched from the side, magenta/cyan = fringe/hole from this eye's own last frame, green = far smooth shift, yellow = close-range own-eye bypass; untinted = direct projection."),
        VrRow::WeaponCalibration => ("Weapon Calibration", "Adjust how each weapon sits in your right hand. Hold the weapon, then open this menu. Every weapon model keeps its own values."),
        VrRow::VirtualStock => ("Virtual Stock", "Steadies the aim while you hold a weapon with both hands. Higher is steadier; fast turns stay direct."),
        VrRow::ManualReload => ("Manual Reload", "The right stick's click drops the magazine or opens the cylinder. Take a new load at your belt with the left trigger and push it in. With an empty chamber draw the slide, or click again; a click closes a revolver's cylinder. Shotguns take shells one by one; from empty, work the pump or click."),
        VrRow::WeaponFingers => ("Weapon Hand Poses", "Fingers close around each weapon, its foregrip, magazine and slide."),
        VrRow::BarrelShots => ("Shots From Barrel", "Bullets leave the muzzle along the barrel, so you can aim with the weapon's own sights. Off: the title aims from its camera."),
        VrRow::AimDot => ("Aim Dot", "The red dot where the weapon points. Turn it off to aim with the sights alone."),
        VrRow::RevolverReload => ("Revolver Reload", "Round by round, each into its own chamber, or all of them in one go as with a speedloader."),
        VrRow::WeaponRecoil => ("Weapon Recoil", "Each shot throws the weapon up and back in your hands. Held with both it stays steadier."),
        VrRow::ShotgunPump => ("Shotgun Pump", "By hand: after each shot pull the fore-end back and push it ahead with the left hand, or click the right stick."),
        VrRow::WeaponSync => ("Weapon Sync", "Newest keeps the weapon still in your hand while you walk. If it shakes, try the other."),
        VrRow::BodyModel => ("Body Model", "Shoulders, elbows and forearms that hang on your chest, and a torso that leans and squats under the headset with the feet on the ground."),
        VrRow::TwoHandGrab => ("Two-Hand Grip", "Left Trigger: bring the left hand to the weapon and hold its trigger; the hand locks to the weapon until you let go. Automatic: being near is enough."),
        VrRow::WeaponForward => ("Forward / Back", "Moves the weapon along your forearm (+ = away from the wrist). It moves live while you choose."),
        VrRow::WeaponUp => ("Up / Down", "Moves the weapon up or down relative to your hand (+ = up)."),
        VrRow::WeaponRight => ("Left / Right", "Moves the weapon sideways relative to your hand (+ = right)."),
        VrRow::WeaponPitch => ("Pitch", "Tilts the muzzle (+ = up)."),
        VrRow::WeaponYaw => ("Yaw", "Turns the muzzle left or right (+ = right)."),
        VrRow::WeaponRoll => ("Roll", "Rolls the weapon around its barrel (+ = clockwise seen from behind)."),
        VrRow::SupportForward => ("Left Hand: Forward / Back", "Moves the left hand along the barrel while it holds the weapon (+ = toward the muzzle). Grip the weapon with both hands to see it."),
        VrRow::SupportUp => ("Left Hand: Up / Down", "Moves the left hand up or down on the weapon (+ = up)."),
        VrRow::SupportRight => ("Left Hand: Left / Right", "Moves the left hand sideways on the weapon (+ = right)."),
        VrRow::SupportPitch => ("Left Hand: Pitch", "Tilts the left hand on the weapon (+ = fingers up)."),
        VrRow::SupportYaw => ("Left Hand: Yaw", "Turns the left hand on the weapon (+ = right)."),
        VrRow::SupportRoll => ("Left Hand: Roll", "Rolls the left hand around the barrel, to bring the palm under the weapon (+ = clockwise seen from behind)."),
        VrRow::WeaponReset => ("Reset", "Returns this weapon and the left hand on it to the default grip. Use Save to keep it that way."),
        VrRow::WeaponSave => ("Save", "Writes weapon_calibration.ini beside larp.exe; it loads when the game starts. To share it, others copy the file into their own mod folder."),
        VrRow::WristPitch => ("Wrist Pitch", "Adjust both hands relative to the OpenXR pointing pose. Negative tilts down, positive tilts up. Only affects skeletal IK and its visible attachments."),
        VrRow::TrackedHands => ("6DoF Motion Controls", "On: larp-vr's arms (First Person, both arms on foot; Third Person pauses tracking). External mod: a body mod in mods moves the body, arms, guns in the hands and hand aim (larp-vr's arm IK and Motion Controls off)."),
        VrRow::FgBackend => ("Frame Generation", "Generates intermediate frames after stereo reconstruction."),
        VrRow::OfaResolution if larp_gpu::vr::stereo_mode() == ALTERNATE_AER_INDEX as u32 => ("Hybrid Resolution", "Sets optical flow resolution. Both eyes keep their full output size."),
        VrRow::OfaResolution => ("OFA Resolution", "Optical flow uses the Medium preset."),
        VrRow::FgHalfLock if larp_gpu::vr::stereo_mode() == 5 => ("Multiplier", if larp_gpu::vr::framegen::backend() == 0 {
            "DLSS supports 2x. The 3x option requires an RTX 50 series GPU."
        } else {
            "2x, 3x and 4x add one, two or three frames per rendered frame."
        }),
        VrRow::FgHalfLock => ("DLSS Framegen", "Sets the DLSS Frame Generation multiplier and locks real game pacing to the headset's live refresh: 2x (1/2 refresh) or 3x (1/3 refresh, e.g. 24 fps @ 72 Hz, 30 @ 90, 40 @ 120; requires RTX 50 for 3x)."),
        VrRow::FoveatedDlss => ("CheekyFoveated DLSS", "Runs NGX DLSS/DLAA only on the eye-tracked/center fovea subrect for large GPU savings."),
        VrRow::CheekyPeriphDlaa => ("Cheeky Peripheral DLAA", "Runs a 1/2-scale DLAA pass outside the Cheeky fovea box (uses ~400-600 MB extra VRAM). Off uses zero-VRAM Karis AA."),
        VrRow::DlssNr => ("Cheeky DLSS-NR", "Optional NGX Neural Rendering sharpening/denoising pass inside the fovea."),
        VrRow::DlssNrStyle => ("DLSS-NR Style", "Selects DLSS 5 Neural Rendering style profile (Style A = 0, Style B = 1, Style C = 2). Applies live."),
        VrRow::Vrs => ("VR Variable Rate Shading", "D3D12 Tier 2 radial eye-tracked foveated shading rate on color passes."),
        VrRow::RayTracing => ("VR Ray Tracing", "Live RT toggle (Off uses an empty TLAS and skips BVH builds for max FPS with zero stale textures)."),
        VrRow::RtPerEye => ("FIX RT GI and Reflection flickering", "Keeps GI and reflection histories separate for each eye. Automatically disables Deferred Command Lists. Restart to apply."),
        VrRow::RtHistoryFix => ("RT Stereo History Fix", "Restart to apply. True Stereo (AER / Synced) only. Shortens RT denoiser history to cut cross-eye ghosting while keeping GI shadows stable."),
        VrRow::RtReflHistory => ("RT Reflection History", "Restart to apply. Frames the RT reflection denoiser accumulates (4 frames = clean water + reduced ghosting; 1 = no accumulation)."),
        VrRow::TimeOfDay => ("Time of Day", "Instantly jumps the title's world clock to Morning, Afternoon, Evening (sunset), or Night."),
        VrRow::PerfOverlay => ("Performance Overlay (F9)", "Shows FPS, post-FG FPS, ET-FOV status, and frame times directly inside VR."),
        VrRow::MenuScreen => ("Menu & Cutscene Screen", "Height of the floating screen for the title's menus and cutscenes. Smaller = farther and smaller; 'Follow Game FOV' is the old behaviour, which first shows the menu at the 95 deg gameplay FOV."),
        VrRow::Fov => ("FOV", "Controls VR camera FOV (horizontal FOV auto-matches 1:1; 95 deg fills headset, lower = sharper)."),
        VrRow::AimHud3d => ("3D Aim HUD", "Place the HUD at target depth while aiming with LT on foot or using Vehicle Head Aim. AFW / OSR only."),
        VrRow::VehicleHeadAim => ("Vehicle Head Aim", "Gamepad only. Aim with your head when the three-bar vehicle reticle is visible. Hide the weapon to return to free look."),
        VrRow::AimEye => ("Aiming Eye", "Depth 3D, first person: while you hold LT to aim, this eye sees the game's own camera so iron sights and red dots line up with the target (like aiming with your dominant eye)."),
        VrRow::HandMarkers => ("VR Hand Markers", "Shows a small sphere at each tracked controller and a short pointer on the right hand, so you can see where your hands are."),
        VrRow::MotionControls => ("Controller Aim (LT)", "Hold LT and point your right VR controller to aim: about 0.1 s after LT the gun turns to where the controller points and keeps following it."),
        VrRow::DpadMod => ("D-Pad Modifier", "Use Off for a physical D-Pad. Idle Right Stick prevents accidental D-Pad input while turning on Touch controllers."),
        VrRow::Recenter if larp_gpu::vr::level_recenter() => ("Recenter VR View", "Set position and forward direction while keeping the horizon level. F8, LB+RB+Y or both grips + Y."),
        VrRow::Recenter => ("Recenter VR View", "Resets forward orientation (also D-Pad Modifier + Y or LB+RB+Y)."),
        VrRow::WorldScale => ("World Scale", "Scales stereo IPD separation (1.00x = real-world scale)."),
        VrRow::HudScale => ("VR HUD Scale", "Pulls the title's HUD and F9 overlay inward into the headset sweet spot."),
        VrRow::Sharpening => ("VR Sharpening", "Post-warp contrast-adaptive sharpening strength inside the headset."),
        VrRow::EdgeFade => ("VR Edge Vignette", "Softens outer FOV edges (in degrees) during rapid head movement."),
        VrRow::ThrottleMirror => ("Desktop Mirror", "Throttles the desktop mirror window to ~2 Hz for higher VR FPS."),
        VrRow::ContentFilter => ("Profanity Filter", "Mutes profane dialogue audio lines in real time."),
        VrRow::NoNudity => ("No Nudity (CERO)", "Enables the title's built-in CERO modesty filter while keeping English."),
    }
}

const AIM_SENS_STEPS: &[f32] = &[
    0.0004, 0.0006, 0.0008, 0.0010, 0.0012, 0.0015, 0.0018, 0.0022, 0.0026, 0.0030, 0.0040, 0.0050,
    0.0060,
];

const STICK_SENS_STEPS: &[f32] = &[0.045, 0.075, 0.100, 0.135, 0.175, 0.220, 0.280, 0.350];

#[derive(Clone, Copy, Debug)]
enum ControlRow {
    PadSetting(usize),
    AimSensitivity,
    StickSensitivity,
    InvertY,
    SprintMode,
    KeyboardDriving,
    VehicleAutoCenter,
    NativeActions,
    WheelWeaponSwitch,
    AutoPadLayout,
    PromptStyle,
    Bind(usize),
    ResetDefaults,
}

fn control_rows(s: &State) -> Vec<ControlRow> {
    let mut rows: Vec<_> = on_page(s, CONTROLS_PAGE).into_iter().map(ControlRow::PadSetting).collect();
    rows.extend([
        ControlRow::AimSensitivity,
        ControlRow::StickSensitivity,
        ControlRow::InvertY,
        ControlRow::SprintMode,
        ControlRow::KeyboardDriving,
        ControlRow::VehicleAutoCenter,
        ControlRow::NativeActions,
        ControlRow::WheelWeaponSwitch,
        ControlRow::AutoPadLayout,
        ControlRow::PromptStyle,
    ]);
    for i in 0..mnk::CONTROLS.len() {
        rows.push(ControlRow::Bind(i));
    }
    rows.push(ControlRow::ResetDefaults);
    rows
}

#[cfg(test)]
pub(crate) fn first_binding_row() -> usize {
    let s = state();
    control_rows(s.as_ref().unwrap()).iter().position(|r| matches!(r, ControlRow::Bind(0))).unwrap()
}

fn nearest_idx(steps: &[f32], cur: f32) -> usize {
    steps
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| (*a - cur).abs().total_cmp(&(*b - cur).abs()))
        .map_or(0, |(i, _)| i)
}

#[derive(Debug)]
struct Rebind {
    control_idx: usize,
    /// Wait for the Enter/A press that started rebinding to be released first.
    wait_release: bool,
    /// A key already down when capture starts is not the player's next press.
    ignored: Vec<u8>,
}

impl Rebind {
    fn next_key(&mut self, raw_vks: &[u8]) -> Option<u8> {
        self.ignored.retain(|key| raw_vks.contains(key));
        let mut fresh = raw_vks.iter().copied().filter(|vk| *vk != 0 && !self.ignored.contains(vk));
        fresh.clone().find(|&vk| !matches!(vk, 0x10..=0x12 | 0xA0..=0xA5)).or_else(|| fresh.next())
    }
}

struct CloseHold {
    /// Only closing buttons held continuously since close can outlast the deadline.
    sources: u32,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct Menu {
    open: bool,
    page: usize,
    /// Per page: the option the cursor is on and the first one shown.
    cursor: [usize; PAGE_COUNT],
    top: [usize; PAGE_COUNT],
    /// While a value is being chosen: its index in the option's picks
    /// (0 the default on settings pages).
    edit: Option<usize>,
    /// Present only while the FOV row is visible on HDR & FX.
    slider: Option<fov::Slider>,
    /// While listening for a key or Mouse1..Mouse5 click to rebind.
    rebind: Option<Rebind>,
    /// What was held at the last poll.
    held: u32,
    back_ids: [u64; BACK_PADS],
    /// The direction repeating and when it repeats next.
    repeat: Option<(u32, Instant)>,
    swallow: Option<CloseHold>,
    /// A line for the next panel (status / feedback note).
    note: Option<String>,
    /// The advisor's generation the `Limiter:` row was drawn at
    /// (`larp_gpu::overlay::advisor::generation`).
    limiter_seen: u64,
    /// While Weapon Calibration is open: the VR page's cursor and top to return to.
    weapon_menu: Option<(usize, usize)>,
    /// The weapon in hand when the submenu was last drawn.
    weapon_seen: u32,
    /// The weapon being adjusted live and its calibration before, restored on BACK.
    weapon_edit: Option<(u32, [i16; larp_gpu::vr::WEAPON_CALIB_FIELDS])>,
}

/// Split `[picture]` only in F10. New settings stay on Picture unless routed here.
fn picture_page(key: &str) -> usize {
    match key {
        "hdr" | "hdr_peak_brightness" | "hdr_black_level" | "hdr_brightness" | "hdr_paper_white"
        | "gamma" | "first_person" | "first_person_fov" | "depth_of_field" | "vignette"
        | "aim_vignette" | "dark_edges" | "lens_flare" | "screen_overlay" | "heat_haze"
        | "nofilter_vignette" | "nofilter_color" | "nofilter_grain" | "nofilter_lens"
        | "weather_fix" | "motion_blur" | "motion_blur_limit"
        | "motion_blur_scale" | "scaling_mode" | "taa" | "sync_interval" | "rain_fix"
        | "panel_scale" | "perf_alerts" => HDR_FX_PAGE,
        "left_stick_sensitivity" | "left_stick_curve" | "right_stick_sensitivity" | "right_stick_curve" => CONTROLS_PAGE,
        _ => PICTURE_PAGE,
    }
}

/// Desktop-only or VR-duplicated `[picture]` keys hidden from F10 while VR is active.
fn hidden_in_vr(key: &str) -> bool {
    matches!(
        key,
        "resolution"
            | "display_mode"
            | "frame_generation"
            | "frame_generator"
            | "hdr"
            | "hdr_peak_brightness"
            | "hdr_black_level"
            | "hdr_brightness"
            | "hdr_paper_white"
            | "sync_interval"
            | "first_person"
            | "first_person_fov"
            | "panel_scale"
    )
}

/// Visible option indices in the settings table's order.
fn on_page(s: &State, page: usize) -> Vec<usize> {
    let vr_on = larp_gpu::vr::active();
    (0..s.opts.len())
        .filter(|&i| {
            let def = s.opts[i].def;
            if def.at_launch() || def.ini_only() || (vr_on && hidden_in_vr(def.key)) {
                return false;
            }
            match def.page {
                Page::Picture => picture_page(def.key) == page,
                Page::Untested => page == UNTESTED_PAGE,
            }
        })
        .collect()
}

fn index(pick: Pick) -> usize {
    pick.map_or(0, |i| i + 1)
}

fn pick(index: usize) -> Pick {
    index.checked_sub(1)
}

/// Hide Native when the active profile, output or backend cannot use it.
/// Recheck on confirmation too, in case the backend changed while editing.
fn hidden(def: &larp_game::settings::Setting, index: usize) -> bool {
    matches!(def.target, Target::UpscalerScale)
        && pick(index).is_some_and(|i| def.choices[i].value == 1.0)
        && !larp_gpu::dlss::native_available()
}

/// The next choice from `from` by `step` (1 or `n - 1`) of `n`, past those
/// the menu leaves out.
fn step_choice(def: &larp_game::settings::Setting, from: usize, step: usize, n: usize) -> usize {
    let mut at = from;
    for _ in 0..n {
        at = (at + step) % n;
        if !hidden(def, at) {
            break;
        }
    }
    at
}

/// The menu's share of a poll of the input (without raw keyboard keys).
pub fn input(held: u32, anything: bool) -> bool {
    input_with_keys(held, anything, &[])
}

/// The menu's share of a poll of the input: `held` actions, `anything` pressed,
/// and `raw_vks` (currently held keyboard virtual keys for live key rebinding).
/// Returns true if the title is to get no input from this poll.
pub fn input_with_keys(held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    input_with_pad_ids(held, anything, raw_vks, [0; BACK_PADS]).0
}

/// Return full capture and the individual closing presses still hidden
/// from gameplay together, using the same poll and connection identities.
pub(crate) fn input_with_pad_ids(held: u32, anything: bool, raw_vks: &[u8], ids: [u64; BACK_PADS]) -> (bool, u32) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return (false, 0);
    };
    let taken = poll_with_pad_ids(s, held, anything, raw_vks, ids);
    (taken, s.menu.swallow.as_ref().map_or(0, |hold| hold.sources))
}

fn poll_with_pad_ids(s: &mut State, held: u32, anything: bool, raw_vks: &[u8], ids: [u64; BACK_PADS]) -> bool {
    // Retire a replaced connection permanently, even if it returns during grace.
    // Leave the navigation mask alone so uninterrupted B is still one Back edge.
    if let Some(hold) = &mut s.menu.swallow {
        for (slot, (&old, &new)) in s.menu.back_ids.iter().zip(&ids).enumerate() {
            if old != new {
                hold.sources &= !(PAD_BACK << slot);
            }
        }
    }
    s.menu.back_ids = ids;
    poll(s, held, anything, raw_vks)
}

fn poll(s: &mut State, held: u32, anything: bool, raw_vks: &[u8]) -> bool {
    // Switching between Escape and B without releasing both is still one
    // Back action, but a different button must not prolong the closing press.
    let escape_pressed = held & BACK != 0 && s.menu.held & BACK == 0;
    let mut pressed = held & !s.menu.held & !BACK_SOURCES;
    if held & BACK_SOURCES != 0 && s.menu.held & BACK_SOURCES == 0 {
        pressed |= BACK;
    }
    s.menu.held = held;

    // F10 is reserved even while waiting for Enter/A to go up or capturing
    // a new binding. Neither a stuck key nor a simultaneous click can trap it.
    if pressed & TOGGLE != 0 {
        if s.menu.open {
            close_with(s, TOGGLE);
        } else {
            if larp_gpu::vr::active() { s.menu.page = VR_PAGE; }
            s.menu.open = true;
            s.menu.swallow = None;
            show(s);
        }
        return true;
    }

    // While listening for a rebind, capture the next keyboard key or Mouse1..Mouse5 click.
    if s.menu.open
        && let Some(rb) = &mut s.menu.rebind
    {
        // A fresh Escape cancels even on the exact poll that releases
        // Enter/A. Otherwise it becomes an ignored key and a later click
        // or keystroke can silently save a binding.
        if rb.wait_release && !escape_pressed {
            mnk::set_capturing_rebind(false);
            let _ = mnk::take_rebind_mouse_vk();
            if held & CONFIRM == 0 {
                rb.wait_release = false;
                rb.ignored.extend_from_slice(raw_vks);
                mnk::set_capturing_rebind(true);
            }
            return true;
        }
        let mouse = mnk::take_rebind_mouse_vk();
        let key_vk = if escape_pressed { Some(0x1b) } else { mouse.or_else(|| rb.next_key(raw_vks)) };
        if let Some(vk) = key_vk {
            mnk::set_capturing_rebind(false);
            let meta = mnk::CONTROLS[rb.control_idx];
            // The next poll uses rising edges against this poll's held mask.
            // The captured key cannot navigate or repeat until pressed again.
            s.menu.rebind = None;
            s.menu.repeat = None;
            if vk == 0x1B /* Esc */ {
                s.menu.note = Some("Rebind cancelled.".to_owned());
            } else if vk == 0x2E /* Delete */ {
                s.menu.note = Some(match mnk::set_binding(meta.key, None) {
                    Ok(path) => format!(
                        "Cleared {} (saved {}).",
                        meta.label,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Cleared {}, could not save ({e}).", meta.label),
                });
            } else {
                let name = mnk::vk_name(vk);
                s.menu.note = Some(match mnk::set_binding(meta.key, Some(vk)) {
                    Ok(path) => format!(
                        "Bound {} -> {name} ({}).",
                        meta.label,
                        path.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Could not bind {} -> {name} ({e}).", meta.label),
                });
            }
            show(s);
        }
        return true;
    }

    if pressed & FIRST_PERSON != 0
        && let Some(o) = s.opts.iter().position(|o| o.def.target == Target::FirstPerson)
    {
        change(s, o, Some(usize::from(!crate::firstperson::on())));
        if s.menu.open {
            show(s);
        }
    }
    if !s.menu.open {
        if let Some(hold) = &mut s.menu.swallow {
            hold.sources &= held;
            if anything && Instant::now() < hold.deadline {
                return true;
            }
            // The grace period is bounded even if Escape, F10 or a single
            // pad's B never comes up. GameInput filters just those sources.
            if hold.sources == 0 {
                s.menu.swallow = None;
            }
        }
        return false;
    }
    let now = Instant::now();
    let mut act = pressed;
    match s.menu.repeat {
        _ if pressed & DIRECTIONS != 0 => {
            let d = pressed & DIRECTIONS;
            s.menu.repeat = Some((d & d.wrapping_neg(), now + REPEAT_AFTER));
        }
        Some((d, _)) if held & d == 0 => s.menu.repeat = None,
        Some((d, at)) if now >= at => {
            act |= d;
            s.menu.repeat = Some((d, now + REPEAT_EVERY));
        }
        _ => {}
    }
    if act != 0 {
        act_on(s, act);
        if s.menu.open {
            show(s);
        }
    } else if s.menu.weapon_menu.is_some() && s.menu.weapon_seen != larp_gpu::vr::current_weapon() {
        show(s);
    } else if fov::mouse(s) || s.menu.limiter_seen != advisor::generation() {
        // The `Limiter:` row follows the advisor's samples (twice a
        // second at most, only when its text changed).
        show(s);
    }
    true
}

fn close(s: &mut State) {
    close_with(s, BACK_SOURCES);
}

fn close_with(s: &mut State, sources: u32) {
    fov::cancel(s);
    s.menu.slider = None;
    leave_weapon_menu(s);
    mnk::set_capturing_rebind(false);
    s.menu.open = false;
    s.menu.edit = None;
    s.menu.rebind = None;
    s.menu.repeat = None;
    s.menu.note = None;
    s.menu.swallow = Some(CloseHold {
        sources: s.menu.held & sources,
        deadline: Instant::now() + SWALLOW_MAX,
    });
    overlay::hide();
}

fn control_choice_count(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => AIM_SENS_STEPS.len(),
        ControlRow::StickSensitivity => STICK_SENS_STEPS.len(),
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::AutoPadLayout
        | ControlRow::WheelWeaponSwitch => 2,
        ControlRow::SprintMode => mnk::SprintMode::ALL.len(),
        ControlRow::VehicleAutoCenter => 3,
        ControlRow::PromptStyle => mnk::PromptMode::ALL.len(),
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_current_idx(row: ControlRow) -> usize {
    match row {
        ControlRow::AimSensitivity => nearest_idx(AIM_SENS_STEPS, mnk::aim_sensitivity()),
        ControlRow::StickSensitivity => nearest_idx(STICK_SENS_STEPS, mnk::stick_sensitivity()),
        ControlRow::InvertY => usize::from(mnk::invert_y()),
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .iter()
            .position(|&m| m == mnk::sprint_mode())
            .unwrap_or(0),
        ControlRow::KeyboardDriving => usize::from(mnk::keyboard_driving_setting()),
        ControlRow::VehicleAutoCenter => match mnk::vehicle_auto_center_mode() {
            AutoCenterMode::Off => 0,
            AutoCenterMode::Auto => 1,
            AutoCenterMode::On => 2,
        },
        ControlRow::NativeActions => usize::from(mnk::native_actions_enabled()),
        ControlRow::WheelWeaponSwitch => usize::from(mnk::wheel_weapon_switch_enabled()),
        ControlRow::AutoPadLayout => usize::from(mnk::auto_pad_layout_enabled()),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .iter()
            .position(|&m| m == mnk::prompt_mode())
            .unwrap_or(0),
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => 0,
    }
}

fn control_choice_text(row: ControlRow, idx: usize) -> String {
    match row {
        ControlRow::AimSensitivity => {
            format!("{:.4}", AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)])
        }
        ControlRow::StickSensitivity => {
            format!("{:.3}", STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)])
        }
        ControlRow::InvertY
        | ControlRow::KeyboardDriving
        | ControlRow::NativeActions
        | ControlRow::AutoPadLayout
        | ControlRow::WheelWeaponSwitch => {
            if idx != 0 { "on" } else { "off" }.to_owned()
        }
        ControlRow::SprintMode => mnk::SprintMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::VehicleAutoCenter => match idx {
            0 => "off",
            1 => "auto (1.5s)",
            _ => "on",
        }
        .to_owned(),
        ControlRow::PromptStyle => mnk::PromptMode::ALL
            .get(idx)
            .copied()
            .unwrap_or_default()
            .as_str()
            .to_owned(),
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => String::new(),
    }
}

fn apply_control_choice(s: &mut State, row: ControlRow, idx: usize) {
    let file_label = |p: &std::path::Path| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("bindings.ini")
            .to_owned()
    };
    let res = match row {
        ControlRow::AimSensitivity => {
            let v = AIM_SENS_STEPS[idx.min(AIM_SENS_STEPS.len() - 1)];
            mnk::set_aim_sensitivity(v).map(|p| format!("AimSensitivity -> {v:.4} ({})", file_label(&p)))
        }
        ControlRow::StickSensitivity => {
            let v = STICK_SENS_STEPS[idx.min(STICK_SENS_STEPS.len() - 1)];
            mnk::set_stick_sensitivity(v).map(|p| format!("Sensitivity -> {v:.3} ({})", file_label(&p)))
        }
        ControlRow::InvertY => {
            let on = idx != 0;
            mnk::set_invert_y(on).map(|p| {
                format!("InvertY -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::SprintMode => {
            let mode = mnk::SprintMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_sprint_mode(mode)
                .map(|p| format!("SprintMode -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::KeyboardDriving => {
            let on = idx != 0;
            mnk::set_keyboard_driving(on).map(|p| {
                format!("KeyboardDriving -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::VehicleAutoCenter => {
            let mode = match idx {
                0 => AutoCenterMode::Off,
                1 => AutoCenterMode::Auto,
                _ => AutoCenterMode::On,
            };
            mnk::set_vehicle_auto_center_mode(mode)
                .map(|p| format!("VehicleAutoCenter -> {} ({})", mode.as_str(), file_label(&p)))
        }
        ControlRow::NativeActions => {
            let on = idx != 0;
            mnk::set_native_actions_enabled(on).map(|p| {
                format!("NativeActions -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::WheelWeaponSwitch => {
            let on = idx != 0;
            mnk::set_wheel_weapon_switch_enabled(on).map(|p| {
                format!(
                    "WheelWeaponSwitch -> {} ({})",
                    if on { "on" } else { "off" },
                    file_label(&p)
                )
            })
        }
        ControlRow::AutoPadLayout => {
            let on = idx != 0;
            mnk::set_auto_pad_layout(on).map(|p| {
                format!("AutoPadLayout -> {} ({})", if on { "on" } else { "off" }, file_label(&p))
            })
        }
        ControlRow::PromptStyle => {
            let mode = mnk::PromptMode::ALL.get(idx).copied().unwrap_or_default();
            mnk::set_prompt_mode(mode).map(|p| {
                format!("Prompts -> {} (next start, {})", mode.as_str(), file_label(&p))
            })
        }
        ControlRow::PadSetting(_) | ControlRow::Bind(_) | ControlRow::ResetDefaults => return,
    };
    s.menu.note = Some(match res {
        Ok(msg) => msg,
        Err(e) => format!("Could not save bindings.ini ({e})."),
    });
}

fn edit_setting(s: &mut State, o: usize, e: usize, act: u32) {
    let def = s.opts[o].def;
    if def.target == Target::FirstPersonFov {
        fov::adjust(s, o, e, act);
        return;
    }
    let n = def.choices.len() + 1;
    if act & (UP | LEFT) != 0 {
        s.menu.edit = Some(step_choice(def, e, n - 1, n));
    } else if act & (DOWN | RIGHT) != 0 {
        s.menu.edit = Some(step_choice(def, e, 1, n));
    } else if act & CONFIRM != 0 {
        s.menu.edit = None;
        if !hidden(def, e) {
            change(s, o, pick(e));
        }
    } else if act & BACK != 0 {
        s.menu.edit = None;
    }
}

fn act_on_controls(s: &mut State, act: u32) {
    let list = control_rows(s);
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let Some(&row) = list.get(at) else { return };
    s.menu.note = None;

    if let Some(e) = s.menu.edit {
        if let ControlRow::PadSetting(o) = row {
            edit_setting(s, o, e, act);
            return;
        }
        let n = control_choice_count(row).max(1);
        if act & (UP | LEFT) != 0 {
            s.menu.edit = Some((e + n - 1) % n);
        } else if act & (DOWN | RIGHT) != 0 {
            s.menu.edit = Some((e + 1) % n);
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            apply_control_choice(s, row, e);
        } else if act & BACK != 0 {
            s.menu.edit = None;
        }
        return;
    }

    if act & UP != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[CONTROLS_PAGE] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if let ControlRow::PadSetting(o) = row {
            s.menu.edit = Some(index(s.opts[o].wanted));
            return;
        }
        if !mnk::enabled() {
            s.menu.note = Some("Mouse & Keyboard inactive (check Enabled=1 or bindings.ini syntax).".to_owned());
            return;
        }
        match row {
            ControlRow::Bind(i) => {
                s.menu.rebind = Some(Rebind { control_idx: i, wait_release: true, ignored: Vec::new() });
                return;
            }
            ControlRow::ResetDefaults => {
                s.menu.note = Some(match mnk::reset_defaults() {
                    Ok(p) => format!(
                        "Reset controls to defaults ({}).",
                        p.file_name().and_then(|n| n.to_str()).unwrap_or("bindings.ini")
                    ),
                    Err(e) => format!("Could not reset bindings.ini ({e})."),
                });
            }
            _ => s.menu.edit = Some(control_current_idx(row)),
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }

    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

fn act_on_vr(s: &mut State, page: usize, act: u32) {
    let vr_rows = vr_rows_shown(s, page);
    let at = s.menu.cursor[page].min(vr_rows.len().saturating_sub(1));
    let row = vr_rows[at];
    let submenu = page == VR_PAGE && s.menu.weapon_menu.is_some();
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        let n = vr_choices(s, row).len().max(1);
        let step = if act & (UP | LEFT) != 0 {
            Some((e + n - 1) % n)
        } else if act & (DOWN | RIGHT) != 0 {
            Some((e + 1) % n)
        } else {
            None
        };
        if let Some(to) = step {
            s.menu.edit = Some(to);
            if submenu {
                vr_apply(s, row, to);
            }
        } else if act & CONFIRM != 0 {
            s.menu.edit = None;
            vr_apply(s, row, e);
            s.menu.weapon_edit = None;
        } else if act & BACK != 0 {
            s.menu.edit = None;
            if let Some((id, calib)) = s.menu.weapon_edit.take() {
                larp_gpu::vr::set_weapon_calib(id, calib);
            }
        }
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + vr_rows.len() - 1) % vr_rows.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % vr_rows.len();
    } else if submenu && act & (LEFT | RIGHT) != 0 {
        // Left and Right adjust a value here once it is opened; the shoulders change tab.
    } else if act & (LEFT | PREV_PAGE) != 0 {
        leave_weapon_menu(s);
        s.menu.page = (s.menu.page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        leave_weapon_menu(s);
        s.menu.page = (s.menu.page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        if matches!(row, VrRow::WeaponCalibration | VrRow::WeaponReset | VrRow::WeaponSave) {
            vr_apply(s, row, 0);
        } else if matches!(row, VrRow::Recenter) {
            larp_gpu::vr::recenter();
            s.menu.note = Some(if larp_gpu::vr::level_recenter() {
                "Recenter requested. Look forward with tracking active."
            } else {
                "VR view recentered."
            }.to_owned());
        } else if weapon_field(row).is_some() {
            let id = larp_gpu::vr::current_weapon();
            if id == 0 {
                s.menu.note = Some(NO_WEAPON.to_owned());
            } else {
                s.menu.weapon_edit = Some((id, larp_gpu::vr::weapon_calib(id)));
                s.menu.edit = Some(vr_current_idx(s, row));
            }
        } else {
            s.menu.edit = Some(vr_current_idx(s, row));
        }
    } else if act & BACK != 0 {
        if !submenu {
            close(s);
            return;
        }
        leave_weapon_menu(s);
        if larp_gpu::vr::weapon_calib_unsaved() {
            s.menu.note = Some("Weapon changes are not saved yet: they last until you quit.".to_owned());
        }
    }
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let visible = if page == VR_PAGE && s.menu.weapon_menu.is_some() { WEAPON_VISIBLE } else { VISIBLE };
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + visible {
        *top = at + 1 - visible;
    }
}

fn act_on(s: &mut State, act: u32) {
    let page = s.menu.page;
    if page == CONTROLS_PAGE {
        act_on_controls(s, act);
        return;
    }
    if page == VR_PAGE || page == VR_ADV_PAGE {
        act_on_vr(s, page, act);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let Some(&o) = list.get(at) else { return };
    s.menu.note = None;
    if let Some(e) = s.menu.edit {
        edit_setting(s, o, e, act);
        return;
    }
    if act & UP != 0 {
        s.menu.cursor[page] = (at + list.len() - 1) % list.len();
    } else if act & DOWN != 0 {
        s.menu.cursor[page] = (at + 1) % list.len();
    } else if act & (LEFT | PREV_PAGE) != 0 {
        s.menu.page = (page + PAGE_COUNT - 1) % PAGE_COUNT;
    } else if act & (RIGHT | NEXT_PAGE) != 0 {
        s.menu.page = (page + 1) % PAGE_COUNT;
    } else if act & CONFIRM != 0 {
        match s.opts[o].def.env.filter(|_| s.opts[o].env.is_some()) {
            Some(var) => {
                s.menu.note = Some(format!(
                    "Fixed by {var} in the environment: not changed here."
                ))
            }
            None => {
                let opt = &s.opts[o];
                let current = index(opt.wanted);
                // A saved Native may have come from a different profile.
                // Open on the effective choice without overwriting the file.
                s.menu.edit = Some(if hidden(opt.def, current) {
                    index(opt.def.choices.iter().position(|c| c.text == "quality"))
                } else {
                    current
                });
            }
        }
    } else if act & BACK != 0 {
        close(s);
        return;
    }
    let page = s.menu.page;
    let at = s.menu.cursor[page];
    let top = &mut s.menu.top[page];
    if at < *top {
        *top = at;
    } else if at >= *top + VISIBLE {
        *top = at + 1 - VISIBLE;
    }
}

/// The file's value of option `o` becomes `to`: written to the file at
/// once, and given to the title at once or at the next start.
fn change(s: &mut State, o: usize, to: Pick) {
    let opt = &mut s.opts[o];
    if opt.wanted == to {
        return;
    }
    let (was, def) = (opt.text(opt.wanted), opt.def);
    let text = to.map_or("default", |i| def.choices[i].text);
    if let Err(e) = save_choice(&s.path, &mut s.file, def, text) {
        // The FOV slider previews before confirmation. All other choices
        // remain unapplied until the save succeeds, so retry stays possible.
        if def.target == Target::FirstPersonFov {
            super::ours(def.target, opt.written());
        }
        s.menu.note = Some("Could not save settings.ini. Check file access and try again.".into());
        tracing::warn!(path = %s.path.display(), %e, "settings: menu choice not saved");
        return;
    }
    opt.wanted = to;
    let saved = format!("written to {}", s.path.display());
    let when = match opt.when(s.live) {
        w @ (When::Now | When::Reset) if !def.target.in_block() => {
            opt.running = to;
            super::ours(def.target, to.map(|i| def.choices[i].value));
            if w == When::Now { "at once, by the layer" } else { "at the title's frame reset, which the layer asks for" }
                .to_owned()
        }
        w @ (When::Now | When::Reset) => {
            opt.queued = Some(to);
            QUEUED.store(true, std::sync::atomic::Ordering::Release);
            if w == When::Now { "at once" } else { "at once, by the title's frame reset" }.to_owned()
        }
        When::Start(why) => format!("at the next start ({why})"),
    };
    println!(
        "settings       menu: {} {} -> {}, {when}; {saved}",
        def.key,
        was,
        opt.text(to)
    );
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_owned());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
    Span { column, text: text.into(), tone }
}

fn row(band: Band, spans: Vec<Span>) -> Row {
    Row { band, spans }
}

fn rule() -> Row {
    row(Band::Rule, Vec::new())
}

fn when_text(when: When) -> (&'static str, Tone) {
    match when {
        When::Now => ("now", Tone::Now),
        When::Reset => ("now, resets", Tone::Now),
        When::Start(_) => ("next start", Tone::Later),
    }
}

fn title_bar(page: usize) -> Row {
    let mut title = vec![span(1, "Settings", Tone::Heading)];
    // Reserve two bracket columns per tab and one space after each.
    let mut column = COLUMNS - PAGE_NAMES.iter().map(|name| name.len() as u16 + 3).sum::<u16>();
    for (i, name) in PAGE_NAMES.iter().enumerate() {
        let tone = if i == page { Tone::Value } else { Tone::Dim };
        let text = if i == page {
            format!("[{name}]")
        } else {
            format!(" {name} ")
        };
        let width = text.len() as u16 + 1;
        title.push(span(column, text, tone));
        column += width;
    }
    row(Band::Title, title)
}

/// Where the `Limiter:` row's text starts: after its label, the text has
/// [`advisor::SUMMARY_MOST`] columns.
const LIMITER_AT: u16 = 10;

/// What limits the frame rate now (`larp_gpu::overlay::advisor`), under
/// the title on every page, so opening F10 says what to change.
fn limiter_row() -> Row {
    let (text, tone) = advisor::limiter();
    row(Band::Plain, vec![span(1, "Limiter:", Tone::Dim), span(LIMITER_AT, text, tone)])
}

fn control_row_view(s: &State, r: ControlRow) -> (&'static str, String, &'static str, &'static str) {
    match r {
        ControlRow::PadSetting(o) => {
            let opt = &s.opts[o];
            (opt.def.label, opt.text(opt.wanted), when_text(opt.when(s.live)).0, opt.def.about)
        }
        ControlRow::AimSensitivity => (
            "Aim sensitivity",
            format!("{:.4}", mnk::aim_sensitivity()),
            "now",
            "1:1 native mouse sensitivity (rad/count). Hotkeys: [ / ] adjust live.",
        ),
        ControlRow::StickSensitivity => (
            "Mouse stick sensitivity",
            format!("{:.3}", mnk::stick_sensitivity()),
            "now",
            "Mouse-to-right-stick speed (used on weapon wheel and Alt RightStickMouse).",
        ),
        ControlRow::InvertY => (
            "Invert Y",
            if mnk::invert_y() { "on" } else { "off" }.to_owned(),
            "now",
            "Invert vertical 1:1 mouse aiming.",
        ),
        ControlRow::SprintMode => (
            "Sprint mode",
            mnk::sprint_mode().as_str().to_owned(),
            "now",
            "Optional Auto-Sprint mode: tap (auto-tap A), holda (hold A), click/hold (LS for Standard FPS).",
        ),
        ControlRow::KeyboardDriving => (
            "Keyboard driving",
            if mnk::keyboard_driving_setting() { "on" } else { "off" }.to_owned(),
            "now",
            "W/S gas/brake or throttle, Shift/Ctrl lean or pitch, Space handbrake/boat jump, Q/E yaw, G gear. F5 toggles.",
        ),
        ControlRow::VehicleAutoCenter => (
            "Vehicle auto-center",
            match mnk::vehicle_auto_center_mode() {
                AutoCenterMode::Off => "off",
                AutoCenterMode::Auto => "auto (1.5s)",
                AutoCenterMode::On => "on",
            }
            .to_owned(),
            if crate::vehicle::auto_center_hook_active() { "now" } else { "next start" },
            "Vehicle follow camera: auto (1.5s mouse hold), off (never), or on (stock). F8 cycles live.",
        ),
        ControlRow::NativeActions => (
            "Native PC actions",
            if mnk::native_actions_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Direct PC native controls: wheel weapon switch, H headlights, G quick-throw, X shoulder, Ctrl dive, RMB car aim.",
        ),
        ControlRow::WheelWeaponSwitch => (
            "Wheel weapon switch",
            if mnk::wheel_weapon_switch_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Scroll wheel cycles weapons on foot and items inside Weapon Wheel (Map zoom and Menus unaffected).",
        ),
        ControlRow::AutoPadLayout => (
            "Automatic controller layout",
            if mnk::auto_pad_layout_enabled() { "on" } else { "off" }.to_owned(),
            "now",
            "Adapt on-foot keys to the controller layout. Turn off to send the buttons you mapped.",
        ),
        ControlRow::PromptStyle => (
            "Button prompts",
            mnk::prompt_mode().as_str().to_owned(),
            "next start",
            "On-screen icon style: auto (PC key caps with bindings.ini), keys, xbox, or playstation.",
        ),
        ControlRow::Bind(i) => {
            let m = mnk::CONTROLS[i];
            (m.label, mnk::format_binding(m.key), "rebind", m.about)
        }
        ControlRow::ResetDefaults => (
            "Reset Mouse & Keyboard",
            "press Enter".to_owned(),
            "now",
            "Restore all default Mouse & Keyboard settings and bindings in bindings.ini.",
        ),
    }
}

fn show_controls(s: &State) {
    let list = control_rows(s);
    let at = s.menu.cursor[CONTROLS_PAGE].min(list.len().saturating_sub(1));
    let top = s.menu.top[CONTROLS_PAGE];
    let mut rows = Vec::new();
    rows.push(title_bar(CONTROLS_PAGE));
    rows.push(limiter_row());
    rows.push(row(
        Band::Plain,
        vec![
            span(1, "Controller and Mouse & Keyboard (use Classic for mouse input).", Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());

    for slot in 0..VISIBLE {
        let Some(&item) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let (label, value, when, _) = control_row_view(s, item);
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let when_tone = match when {
            "next start" => Tone::Later,
            "rebind" => Tone::Dim,
            _ => Tone::Now,
        };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        if selected && s.menu.rebind.is_some() {
            spans.push(span(VALUE_AT, "[ Press key... ]", Tone::Later));
            spans.push(span(WHEN_AT, "listening", Tone::Later));
        } else if let Some(e) = s.menu.edit.filter(|_| selected) {
            let value = match item {
                ControlRow::PadSetting(o) => s.opts[o].text(pick(e)),
                _ => control_choice_text(item, e),
            };
            spans.push(span(VALUE_AT, format!("< {value} >"), Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        } else {
            spans.push(span(VALUE_AT, value, Tone::Value));
            spans.push(span(WHEN_AT, when, when_tone));
        }
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }

    rows.push(rule());
    let about_text = list.get(at).map_or("", |&item| control_row_view(s, item).3);
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }

    let pad = match list.get(at) {
        Some(&ControlRow::PadSetting(o)) => Some(&s.opts[o]),
        _ => None,
    };
    let effect_text = if pad.is_some() {
        "Saved to settings.ini. Applies during gameplay. Menus always use the original stick response.".to_owned()
    } else if s.menu.rebind.is_some() {
        "Press any keyboard key or Mouse1..Mouse5 to bind. Esc cancels; Delete clears.".to_owned()
    } else if let Some(ControlRow::Bind(i)) = list.get(at).copied() {
        format!("Default: {}. Applies immediately and saves to bindings.ini.", mnk::CONTROLS[i].default_text)
    } else {
        "Applies immediately and saves to bindings.ini. Hotkeys: F5 on-foot, F6 cursor, F8 auto-center, [/] sens.".to_owned()
    };
    let mut effect = wrap(&effect_text, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(
            Band::Plain,
            vec![span(1, line, if s.menu.rebind.is_some() { Tone::Later } else { Tone::Now })],
        ));
    }

    let status = s.menu.note.clone().unwrap_or_else(|| {
        if let Some(o) = pad {
            return super::ours_status(o.def);
        }
        match mnk::bindings_path() {
            Some(p) => format!("File: {}", p.display()),
            None => "Inactive: Mouse & Keyboard disabled (LARP_MNK=0, Enabled=0, or invalid bindings.ini).".to_owned(),
        }
    });
    let max_status = (COLUMNS - 2) as usize;
    let status = if status.chars().count() > max_status {
        let tail: String = status
            .chars()
            .rev()
            .take(max_status - 3)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("...{tail}")
    } else {
        status
    };
    rows.push(row(Band::Plain, vec![span(1, status, Tone::Later)]));
    rows.push(rule());
    let hints = if s.menu.rebind.is_some() {
        "Press key or Mouse1-5   Esc cancel   Delete clear"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move  Left/Right tab  Enter edit/rebind  Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel { columns: COLUMNS, rows });
}

fn vr_when(item: VrRow) -> (&'static str, Tone) {
    match item {
        VrRow::Resolution | VrRow::ConsoleProfile | VrRow::RtHistoryFix | VrRow::RtReflHistory | VrRow::RtPerEye => ("restart", Tone::Dim),
        _ => ("now", Tone::Now),
    }
}

fn show_vr(s: &State, page: usize) {
    let vr_rows = vr_rows_shown(s, page);
    let submenu = page == VR_PAGE && s.menu.weapon_menu.is_some();
    let at = s.menu.cursor[page].min(vr_rows.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    rows.push(title_bar(page));
    let subtitle = if submenu {
        match larp_gpu::vr::current_weapon() {
            0 => "Weapon Calibration: no weapon in your right hand".to_owned(),
            id => format!("Weapon Calibration: weapon {id:08X}"),
        }
    } else if page == VR_ADV_PAGE {
        "Advanced PCVR settings (auto-saved to vr_settings.ini).".to_owned()
    } else {
        "Live PCVR settings (auto-saved to vr_settings.ini).".to_owned()
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, subtitle, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, vr_rows.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..if submenu { WEAPON_VISIBLE } else { VISIBLE } {
        let Some(&item) = vr_rows.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let selected = top + slot == at;
        let (label, _) = vr_row_meta(item);
        let choices = vr_choices(s, item);
        let cur = vr_current_idx(s, item).min(choices.len().saturating_sub(1));
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, label, label_tone)];
        // The longest projection label, with edit arrows, needs 35 columns.
        let value_at = if matches!(item, VrRow::StereoMode) { 22 } else if matches!(item, VrRow::RtPerEye) { 39 } else { VALUE_AT };
        if let Some(e) = s.menu.edit.filter(|_| selected) {
            let txt = choices.get(e).map(String::as_str).unwrap_or("");
            spans.push(span(value_at, format!("< {txt} >"), Tone::Value));
        } else {
            let txt = choices.get(cur).map(String::as_str).unwrap_or("");
            spans.push(span(value_at, txt.to_owned(), Tone::Value));
        }
        let (when_txt, when_tone) = vr_when(item);
        spans.push(span(WHEN_AT, when_txt, when_tone));
        rows.push(row(if selected { Band::Selected } else { Band::Plain }, spans));
    }
    rows.push(rule());
    let about_text = vr_rows.get(at).map_or("", |&item| vr_row_meta(item).1);
    let mut about = wrap(about_text, (COLUMNS - 2) as usize);
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let note = s.menu.note.as_deref().unwrap_or(if submenu {
        "Each weapon keeps its own values. Use Save to keep them for next time."
    } else {
        "Settings marked restart take effect the next time you launch the game."
    });
    rows.push(row(Band::Plain, vec![span(1, note, Tone::Now)]));
    rows.push(rule());
    let hints = if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else if submenu {
        "Up/Down move   A/Enter select   B/Esc back to VR menu   F10 hide"
    } else {
        "Up/Down move  Left/Right tab  A/Enter edit  B/Esc close  F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    let panel = Panel { columns: COLUMNS, rows };
    if submenu && larp_gpu::vr::active() {
        // The middle panel would switch the headset to the flat menu screen and stop the
        // hands, leaving no weapon to calibrate.
        overlay::show_in_view(panel);
        overlay::hide();
    } else {
        overlay::show(panel);
    }
}

/// The panel for the menu as it stands, shown from the next present.
fn show(s: &mut State) {
    let page = s.menu.page;
    s.menu.limiter_seen = advisor::generation();
    s.menu.weapon_seen = larp_gpu::vr::current_weapon();
    let mut previous = s.menu.slider.take();
    if page == CONTROLS_PAGE {
        show_controls(s);
        return;
    }
    if page == VR_PAGE || page == VR_ADV_PAGE {
        show_vr(s, page);
        return;
    }
    let list = on_page(s, page);
    let at = s.menu.cursor[page].min(list.len().saturating_sub(1));
    let top = s.menu.top[page];
    let mut rows = Vec::new();
    rows.push(title_bar(page));
    rows.push(limiter_row());
    let about_page = match page {
        PICTURE_PAGE => "Display, performance, upscaling, and world density.",
        HDR_FX_PAGE => "HDR, camera, screen effects, and overlay options.",
        UNTESTED_PAGE => "Read by the title; their effect on this host is not known.",
        _ => unreachable!("Controls has its own panel"),
    };
    rows.push(row(
        Band::Plain,
        vec![
            span(1, about_page, Tone::Dim),
            span(WHEN_AT + 6, format!("{}/{}", at + 1, list.len()), Tone::Dim),
        ],
    ));
    rows.push(rule());
    for slot in 0..VISIBLE {
        let Some(&o) = list.get(top + slot) else {
            rows.push(row(Band::Plain, Vec::new()));
            continue;
        };
        let opt = &s.opts[o];
        let selected = top + slot == at;
        if opt.def.target == Target::FirstPersonFov {
            let edit = s.menu.edit.filter(|_| selected);
            rows.push(fov::row(opt, selected, edit));
            if selected || s.menu.edit.is_none() {
                s.menu.slider = Some(previous.take().unwrap_or_else(|| fov::Slider::new(top + slot, o)));
            }
            continue;
        }
        let label_tone = if selected { Tone::Heading } else { Tone::Text };
        let mut spans = vec![span(LABEL_AT, opt.def.label, label_tone)];
        match (&opt.env, s.menu.edit.filter(|_| selected)) {
            (Some((text, _)), _) => {
                spans.push(span(VALUE_AT, text.clone(), Tone::Fixed));
                spans.push(span(WHEN_AT, "environment", Tone::Fixed));
            }
            (None, Some(e)) => {
                spans.push(span(
                    VALUE_AT,
                    format!("< {} >", opt.text(pick(e))),
                    Tone::Value,
                ));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
            (None, None) => {
                spans.push(span(VALUE_AT, opt.text(opt.wanted), Tone::Value));
                let (w, t) = when_text(opt.when(s.live));
                spans.push(span(WHEN_AT, w, t));
            }
        }
        rows.push(row(
            if selected {
                Band::Selected
            } else {
                Band::Plain
            },
            spans,
        ));
    }
    rows.push(rule());
    let selected = list.get(at).map(|&o| &s.opts[o]);
    let mut about = selected.map_or_else(Vec::new, |o| wrap(o.def.about, (COLUMNS - 2) as usize));
    about.resize(ABOUT_ROWS, String::new());
    for line in about.into_iter().take(ABOUT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, Tone::Text)]));
    }
    let (effect, effect_tone, state_line) = match selected {
        Some(o) => match (&o.env, o.def.env) {
            (Some((text, _)), Some(var)) => (
                format!("Fixed by {var}={text} in the environment; the file's value is not used."),
                Tone::Fixed,
                if o.def.target == Target::UpscalerScale {
                    super::ours_status(o.def)
                } else {
                    String::new()
                },
            ),
            _ => {
                let when = o.when(s.live);
                let tone = if matches!(when, When::Now | When::Reset) {
                    Tone::Now
                } else {
                    Tone::Later
                };
                let running = if o.wanted != o.running && !matches!(when, When::Now | When::Reset) {
                    format!("This run: {}.", o.text(o.running))
                } else {
                    super::ours_status(o.def)
                };
                (file::when(when), tone, running)
            }
        },
        None => (String::new(), Tone::Dim, String::new()),
    };
    let mut effect = wrap(&effect, (COLUMNS - 2) as usize);
    effect.resize(EFFECT_ROWS, String::new());
    for line in effect.into_iter().take(EFFECT_ROWS) {
        rows.push(row(Band::Plain, vec![span(1, line, effect_tone)]));
    }
    let line = s.menu.note.clone().unwrap_or(state_line);
    rows.push(row(Band::Plain, vec![span(1, line, Tone::Later)]));
    if s.menu.note.is_none() && s.manager.is_none() && selected.is_some_and(|o| o.def.target.in_block()) {
        let last = rows.len() - 1;
        rows[last] = row(
            Band::Plain,
            vec![span(
                1,
                "No hooks for this build: the title's settings are not changed.",
                Tone::Fixed,
            )],
        );
    }
    rows.push(rule());
    let hints = if s.menu.edit.is_some() && selected.is_some_and(|o| o.def.target == Target::FirstPersonFov) {
        "Left/Right adjust   Down reset   A/Enter save   B/Esc cancel"
    } else if s.menu.edit.is_some() {
        "Left/Right choose   A/Enter set   B/Esc cancel"
    } else {
        "Up/Down move   Left/Right page   A/Enter change   B/Esc close   F10 hide"
    };
    rows.push(row(Band::Plain, vec![span(1, hints, Tone::Dim)]));
    overlay::show(Panel {
        columns: COLUMNS,
        rows,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_menu() -> State {
        State {
            path: Default::default(),
            file: file::File::parse(""),
            opts: Vec::new(),
            menu: Menu { open: true, ..Menu::default() },
            manager: None,
            live: false,
            applied: false,
        }
    }

    fn menu_with_options() -> State {
        let mut s = open_menu();
        s.opts = crate::settings::options(&s.path, &s.file);
        s
    }

    #[test]
    fn picture_hdr_fx_and_controls_partition_the_visible_picture_settings() {
        let s = menu_with_options();
        let keys = |page| {
            on_page(&s, page).into_iter().map(|i| s.opts[i].def.key).collect::<Vec<_>>()
        };
        let visible = |page| {
            larp_game::settings::SETTINGS.iter()
                .filter(|def| def.page == page && !def.at_launch() && !def.ini_only())
                .map(|def| def.key)
                .collect::<Vec<_>>()
        };
        let picture = keys(PICTURE_PAGE);
        let fx = keys(HDR_FX_PAGE);
        let controls = keys(CONTROLS_PAGE);
        let mut actual = [picture.as_slice(), fx.as_slice(), controls.as_slice()].concat();
        let mut expected = visible(Page::Picture);
        actual.sort_unstable();
        expected.sort_unstable();
        assert_eq!(actual, expected);
        assert!(actual.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(keys(UNTESTED_PAGE), visible(Page::Untested));
        assert_eq!(controls, [
            "left_stick_sensitivity", "left_stick_curve", "right_stick_sensitivity", "right_stick_curve",
        ]);

        let picture_after_res = if picture.first() == Some(&"resolution") { &picture[1..] } else { &picture[..] };
        assert!(picture_after_res.starts_with(&["display_mode", "frame_rate", "upscaler", "upscaler_mode"]));
        assert!(!picture.iter().any(|key| key.starts_with("hdr")));
        for key in ["ray_reconstruction", "frame_generation", "reflex"] {
            assert!(picture[..VISIBLE].contains(&key), "{key}");
        }
        assert!(fx.starts_with(&[
            "hdr", "hdr_peak_brightness", "hdr_black_level", "hdr_brightness", "hdr_paper_white",
        ]));
        for key in [
            "gamma", "first_person", "first_person_fov", "depth_of_field", "vignette",
            "aim_vignette", "dark_edges", "lens_flare", "screen_overlay", "heat_haze",
            "nofilter_vignette", "nofilter_color", "nofilter_grain", "nofilter_lens",
            "weather_fix", "motion_blur", "motion_blur_limit",
            "motion_blur_scale", "scaling_mode", "taa", "sync_interval", "rain_fix",
            "panel_scale", "perf_alerts",
        ] {
            assert!(fx.contains(&key), "{key}");
        }
        assert_eq!(picture_page("future_picture_option"), PICTURE_PAGE);
    }

    #[test]
    fn title_tabs_fit_with_room_between_spans_on_every_page() {
        let names = PAGE_NAMES;
        for page in 0..names.len() {
            let title = title_bar(page);
            assert_eq!(title.spans.len(), names.len() + 1);
            assert_eq!(title.spans[0].text, "Settings");
            let mut end = 0;
            for span in &title.spans {
                assert!(span.column > end, "{span:?}");
                end = span.column + span.text.chars().count() as u16;
                assert!(end < COLUMNS, "{span:?}");
            }
            for (i, name) in names.iter().enumerate() {
                let tab = &title.spans[i + 1];
                if i == page {
                    assert_eq!(tab.text, format!("[{name}]"));
                    assert_eq!(tab.tone, Tone::Value);
                } else {
                    assert_eq!(tab.text.trim(), *name);
                    assert_eq!(tab.tone, Tone::Dim);
                }
            }
        }
    }

    #[test]
    fn page_keys_and_arrows_wrap_and_preserve_scroll_positions() {
        let mut s = menu_with_options();
        assert_eq!(s.menu.page, 0);
        for page in 0..PAGE_COUNT {
            assert_eq!(s.menu.page, page);
            assert_eq!((s.menu.cursor[page], s.menu.top[page]), (0, 0));
            act_on(&mut s, UP);
            assert!(s.menu.cursor[page] > 0);
            act_on(&mut s, NEXT_PAGE);
        }
        assert_eq!(s.menu.page, 0);
        let positions = (s.menu.cursor, s.menu.top);
        for (action, order) in [
            (PREV_PAGE, [5, 4, 3, 2, 1, 0]),
            (RIGHT, [1, 2, 3, 4, 5, 0]),
            (LEFT, [5, 4, 3, 2, 1, 0]),
        ] {
            for page in order {
                act_on(&mut s, action);
                assert_eq!(s.menu.page, page);
                assert_eq!((s.menu.cursor, s.menu.top), positions);
            }
        }
    }

    #[test]
    fn fov_slider_activates_only_on_hdr_fx_while_its_row_is_visible() {
        let mut s = menu_with_options();
        show(&mut s);
        assert!(s.menu.slider.is_none());
        act_on(&mut s, NEXT_PAGE);
        show(&mut s);
        assert_eq!(s.menu.page, HDR_FX_PAGE);
        assert!(s.menu.slider.is_some());
        let row = on_page(&s, HDR_FX_PAGE)
            .iter()
            .position(|&i| s.opts[i].def.target == Target::FirstPersonFov)
            .unwrap();
        // Wrapping to the last row scrolls the slider out of mouse reach.
        act_on(&mut s, UP);
        show(&mut s);
        assert!(s.menu.top[HDR_FX_PAGE] > row);
        assert!(s.menu.slider.is_none());
        act_on(&mut s, DOWN);
        for _ in 0..row {
            act_on(&mut s, DOWN);
        }
        act_on(&mut s, CONFIRM);
        show(&mut s);
        assert!(s.menu.slider.is_some() && s.menu.edit.is_some());
        act_on(&mut s, CONFIRM);
        act_on(&mut s, NEXT_PAGE);
        show(&mut s);
        assert!(s.menu.slider.is_none());
        act_on(&mut s, PREV_PAGE);
        show(&mut s);
        assert_eq!(s.menu.cursor[HDR_FX_PAGE], row);
        assert!(s.menu.slider.is_some());
        overlay::hide();
    }

    #[test]
    fn controller_rows_save_cancel_and_reset_without_mouse_or_keyboard() {
        // Keep live stick settings, bindings and the overlay private to this test.
        const CHILD: &str = "LARP_TEST_PAD_MENU";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .env("LARP_MNK", "0")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        assert!(!mnk::enabled());
        let mut s = menu_with_options();
        s.menu.page = CONTROLS_PAGE;
        let path = std::env::temp_dir().join(format!("larp-pad-menu-{}.ini", std::process::id()));
        let text = "[picture]\n; keep\nperf_alerts = auto\n";
        std::fs::write(&path, text).unwrap();
        s.file = file::File::parse(text);
        let rows = control_rows(&s);
        let options = on_page(&s, CONTROLS_PAGE);
        assert_eq!(options.len(), 4);
        for (at, o) in options.into_iter().enumerate() {
            assert!(matches!(rows[at], ControlRow::PadSetting(i) if i == o));
            assert_eq!(s.menu.cursor[CONTROLS_PAGE], at);
            assert!(super::super::ours_status(s.opts[o].def).contains("inactive"));
            let (_, value, when, _) = control_row_view(&s, rows[at]);
            assert_eq!(value, s.opts[o].text(None));
            assert_eq!(when, "now");
            act_on(&mut s, CONFIRM);
            assert_eq!(s.menu.edit, Some(0));
            act_on(&mut s, LEFT);
            let last = s.opts[o].def.choices.len();
            assert_eq!(s.menu.edit, Some(last));
            show(&mut s);
            act_on(&mut s, BACK);
            assert!(s.menu.open && s.menu.edit.is_none());
            let before = s.file.text();
            // A file cannot be its own parent directory. Saving must fail.
            s.path = path.join("settings.ini");
            for action in [CONFIRM, LEFT, CONFIRM] {
                act_on(&mut s, action);
            }
            assert!(s.menu.note.as_deref().unwrap().contains("Could not save"));
            assert_eq!((s.opts[o].wanted, s.opts[o].running), (None, None));
            assert_eq!(s.file.text(), before);
            s.path = path.clone();
            for (direction, expected) in [(LEFT, Some(last - 1)), (RIGHT, None)] {
                for action in [CONFIRM, direction, CONFIRM] {
                    act_on(&mut s, action);
                }
                assert_eq!((s.opts[o].wanted, s.opts[o].running), (expected, expected));
                assert!(s.opts[o].queued.is_none());
                let saved = std::fs::read_to_string(&path).unwrap();
                assert!(saved.contains("; keep") && saved.contains("perf_alerts = auto"));
                assert_eq!(crate::settings::options(&path, &file::File::parse(&saved))[o].wanted, expected);
            }
            act_on(&mut s, DOWN);
        }
        act_on(&mut s, CONFIRM);
        assert!(s.menu.note.as_deref().unwrap().contains("Mouse & Keyboard inactive"));
        let first = rows.iter().position(|row| matches!(row, ControlRow::Bind(0))).unwrap();
        while s.menu.cursor[CONTROLS_PAGE] < first {
            act_on(&mut s, DOWN);
        }
        assert_eq!(s.menu.top[CONTROLS_PAGE] + VISIBLE, first + 1);
        show(&mut s);
        assert!(matches!(rows.last(), Some(ControlRow::ResetDefaults)));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn automatic_pad_layout_is_one_switch_outside_the_action_list() {
        let rows = control_rows(&menu_with_options());
        assert_eq!(rows.iter().filter(|r| matches!(r, ControlRow::AutoPadLayout)).count(), 1);
        assert_eq!(control_choice_count(ControlRow::AutoPadLayout), 2);
        assert_eq!(control_choice_text(ControlRow::AutoPadLayout, 0), "off");
        assert_eq!(control_choice_text(ControlRow::AutoPadLayout, 1), "on");
        assert!(!mnk::CONTROLS.iter().any(|m| m.key == "AutoPadLayout"));
    }

    #[test]
    fn close_returns_gameplay_at_the_deadline_and_tracks_only_the_original_press() {
        for (action, keys) in [(TOGGLE, &[0x79][..]), (BACK, &[0x1b][..]), (PAD_BACK, &[][..])] {
            let mut s = open_menu();
            // Controls accepts Back without a settings file or picture rows.
            s.menu.page = CONTROLS_PAGE;
            assert!(poll(&mut s, action, true, keys));
            assert!(!s.menu.open);
            assert!(poll(&mut s, action, true, keys));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            let mut moving = keys.to_vec();
            moving.push(b'W');
            assert!(!poll(&mut s, action | UP, true, &moving));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, action);
            assert!(!poll(&mut s, UP, true, b"W"));
            assert!(s.menu.swallow.is_none());
            assert!(!poll(&mut s, 0, false, &[]));
            assert!(!poll(&mut s, BACK, true, &[0x1b]));
        }
    }

    #[test]
    fn vr_back_closes_and_releases_other_input_before_timeout() {
        let mut s = open_menu();
        s.menu.page = CONTROLS_PAGE;
        assert!(poll(&mut s, VR_BACK, false, &[]));
        assert!(!s.menu.open);
        assert!(!poll(&mut s, VR_BACK | UP, false, &[]));
        assert_eq!(s.menu.swallow.as_ref().unwrap().sources, VR_BACK);
        assert!(!poll(&mut s, UP, false, &[]));
        assert!(s.menu.swallow.is_none());
        assert!(!poll(&mut s, VR_BACK, false, &[]));
    }

    #[test]
    fn closing_back_follows_only_continuous_visible_connections() {
        use crate::modules::gameinput::back_sample;
        let sample = |reports: &[(u64, bool)]| back_sample(true, Some((1, true)), true, reports);
        let hid = sample(&[(8, true)]);
        let replaced = sample(&[(7, true), (8, false)]);
        let disconnected = sample(&[(7, true)]);
        let overlap = back_sample(false, Some((1, true)), false, &[(8, true)]);
        let host = back_sample(false, Some((1, true)), false, &[]);
        let script = back_sample(false, None, true, &[]);
        let script_on_idle_pad = back_sample(false, Some((1, false)), true, &[]);
        assert_eq!(script_on_idle_pad.held, SCRIPT_BACK);
        let both = back_sample(false, Some((1, true)), true, &[]);
        assert_eq!(hid.held, PAD_BACK << 4);
        assert_eq!(sample(&[(7, false), (8, true)]).held, 0);
        assert_eq!(both.held, PAD_BACK | SCRIPT_BACK);
        assert_eq!(overlap.held, PAD_BACK | (PAD_BACK << 4));
        let read = |s: &mut State, b: BackPads| poll_with_pad_ids(s, b.held, b.held != 0, &[], b.ids);
        for (first, next, last, taken) in [
            (hid, hid, hid, true),
            (hid, replaced, replaced, false),
            (hid, replaced, hid, false),
            (hid, disconnected, disconnected, false),
            (overlap, host, host, true),
            (overlap, hid, hid, true),
            (host, both, script, false),
            (script, both, host, false),
            (script_on_idle_pad, both, host, false),
            (both, script, script, true),
            (host, host, back_sample(false, Some((2, true)), false, &[]), false),
            (both, hid, hid, false),
        ] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(read(&mut s, first));
            assert!(!s.menu.open);
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now() + Duration::from_secs(3600);
            assert!(read(&mut s, next));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!read(&mut s, last));
            assert_eq!(s.menu.swallow.is_some(), taken, "{first:?} -> {next:?} -> {last:?}");
        }
    }

    fn poll_back(s: &mut State, sources: u32) -> bool {
        let keys: &[u8] = if sources & BACK != 0 { &[0x1b] } else { &[] };
        poll(s, sources, sources != 0, keys)
    }

    #[test]
    fn back_handoff_without_a_neutral_poll_keeps_only_the_grace_period() {
        for (first, second) in [(BACK, PAD_BACK), (PAD_BACK, BACK), (PAD_BACK, PAD_BACK << 1)] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(poll_back(&mut s, first));
            assert!(!s.menu.open);
            assert!(poll_back(&mut s, second));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll_back(&mut s, second));
            assert!(s.menu.swallow.is_none());
        }
    }

    #[test]
    fn back_handoff_during_overlap_waits_only_for_continuous_closing_presses() {
        for (first, second) in [(BACK, PAD_BACK), (PAD_BACK, BACK), (PAD_BACK << 4, PAD_BACK << 1)] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(poll_back(&mut s, first));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll_back(&mut s, first | second));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, first);
            assert!(!poll_back(&mut s, second));
            assert!(s.menu.swallow.is_none());

            // Both closed together. Once released, the first button cannot
            // take over again when the second is finally released.
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            assert!(poll_back(&mut s, first | second));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll_back(&mut s, second));
            assert!(!poll_back(&mut s, first | second));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, second);
            assert!(!poll_back(&mut s, first));
            assert!(s.menu.swallow.is_none());
        }
    }

    #[test]
    fn back_handoff_does_not_turn_edit_cancel_into_a_second_navigation_press() {
        let mut s = open_menu();
        // Redraw an in-memory settings row without loading live bindings.
        s.opts = crate::settings::options(&s.path, &s.file);
        s.opts.retain(|o| o.def.key == "reflection_quality");
        s.menu.page = UNTESTED_PAGE;
        s.menu.edit = Some(0);
        assert!(poll_back(&mut s, PAD_BACK));
        assert!(s.menu.open && s.menu.edit.is_none());
        let mut ids = [0; BACK_PADS];
        ids[0] = 7;
        assert!(poll_with_pad_ids(&mut s, PAD_BACK, true, &[], ids));
        assert!(s.menu.open);
        assert!(poll_back(&mut s, PAD_BACK | BACK));
        assert!(poll_back(&mut s, BACK));
        assert!(s.menu.open);
        assert!(poll_back(&mut s, 0));
        assert!(poll_back(&mut s, BACK));
        assert!(!s.menu.open);
    }

    #[test]
    fn a_neutral_poll_releases_immediately_but_drift_and_unrelated_holds_are_bounded() {
        let mut s = open_menu();
        assert!(poll(&mut s, TOGGLE, true, &[0x79]));
        assert!(!poll(&mut s, 0, false, &[]));
        assert!(!poll(&mut s, 0, true, b"W"));

        // A trigger or mild drift contributes only to "anything". Larger
        // left-stick drift also contributes a menu direction.
        for (held, keys) in [(0, &[][..]), (UP, &[][..]), (0, &b"W"[..]), (BACK, &[0x1b][..])] {
            let mut s = open_menu();
            assert!(poll(&mut s, TOGGLE | held, true, &[0x79]));
            assert!(poll(&mut s, held, true, keys));
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll(&mut s, held, true, keys));
            assert!(s.menu.swallow.is_none());
            assert!(!poll(&mut s, held, true, keys));
        }
    }

    #[test]
    fn reopening_cancels_the_previous_hold_and_a_new_back_press_is_not_the_old_one() {
        let mut s = open_menu();
        assert!(poll(&mut s, TOGGLE, true, &[0x79]));
        assert!(poll(&mut s, 0, true, &[]));
        assert!(poll(&mut s, TOGGLE, true, &[0x79]));
        assert!(s.menu.open && s.menu.swallow.is_none());
        assert!(poll(&mut s, 0, false, &[]));
        s.menu.page = CONTROLS_PAGE;
        assert!(poll(&mut s, PAD_BACK, true, &[]));
        assert!(poll(&mut s, 0, true, &[]));
        s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
        assert!(!poll(&mut s, PAD_BACK, true, &[]));
    }

    #[test]
    fn escape_cancels_even_when_confirm_releases_in_the_same_poll() {
        for confirm in [0, CONFIRM] {
            let mut s = open_menu();
            s.menu.rebind = Some(Rebind { control_idx: 0, wait_release: true, ignored: Vec::new() });
            assert!(poll(&mut s, CONFIRM, true, &[0x0d]));
            assert!(poll(&mut s, confirm | BACK, true, &[0x1b]));
            assert!(s.menu.open && s.menu.rebind.is_none());
            assert_eq!(s.menu.note.as_deref(), Some("Rebind cancelled."));
            assert!(poll(&mut s, BACK, true, &[0x1b, b'K']));
            assert!(s.menu.open && s.menu.rebind.is_none());
        }
    }

    #[test]
    fn escape_beats_a_fresh_key_and_click_on_release_or_during_rebind() {
        use windows_sys::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN;

        // The bindings store and mouse queue are process-wide. An empty file
        // loads built-in defaults. Block the atomic writer even on regression.
        const CHILD: &str = "LARP_TEST_REBIND_ESCAPE";
        let Some(root) = std::env::var_os(CHILD) else {
            let root = std::env::temp_dir().join(format!("larp-rebind-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let path = root.join("bindings.ini");
            std::fs::File::create_new(&path).unwrap();
            let blocker = path.with_extension("ini.new");
            std::fs::create_dir(&blocker).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, &root)
                .env("LARP_MNK", "1")
                .env("LARP_MNK_BINDINGS", &path)
                .env("LARP_DATA_DIR", &path)
                .output();
            std::fs::remove_dir(blocker).unwrap();
            std::fs::remove_file(path).unwrap();
            std::fs::remove_dir(root).unwrap();
            let output = output.unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let root = std::path::PathBuf::from(root);
        let path = root.join("bindings.ini");
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert_eq!(std::env::var_os("LARP_MNK_BINDINGS").as_deref(), Some(path.as_os_str()));
        assert!(path.is_file() && path.with_extension("ini.new").is_dir());
        assert_eq!(mnk::bindings_path(), Some(path));

        for (capturing, click) in [(false, false), (true, false), (true, true)] {
            let mut s = open_menu();
            s.menu.page = CONTROLS_PAGE;
            s.menu.cursor[CONTROLS_PAGE] = control_rows(&s)
                .iter()
                .position(|r| matches!(r, ControlRow::Bind(0)))
                .unwrap();
            assert!(poll(&mut s, CONFIRM, true, &[0x0d, b'W']));
            assert!(s.menu.rebind.as_ref().unwrap().wait_release);
            if capturing {
                assert!(poll(&mut s, 0, true, b"W"));
                assert!(!s.menu.rebind.as_ref().unwrap().wait_release);
            }
            if click {
                assert_eq!(mnk::window_message(std::ptr::null_mut(), WM_LBUTTONDOWN, 0, 0), Some(0));
            }
            // K precedes Escape so ordinary first-key selection would try to save.
            assert!(poll(&mut s, BACK, true, &[b'W', b'K', 0x1b]));
            assert!(s.menu.open && s.menu.rebind.is_none());
            // A save attempt, including a failed one, reports a different note.
            assert_eq!(s.menu.note.as_deref(), Some("Rebind cancelled."));
            assert_eq!(mnk::take_rebind_mouse_vk(), None);
            assert!(poll(&mut s, BACK, true, &[b'W', b'K', 0x1b]));
            assert!(s.menu.open);

            // Start another edit without releasing W or K. Neither key nor
            // the cancelled click may complete it, even after both keys lift.
            assert!(poll(&mut s, CONFIRM, true, &[0x0d, b'W', b'K']));
            assert!(poll(&mut s, 0, true, b"WK"));
            assert!(poll(&mut s, 0, true, b"WK"));
            assert!(poll(&mut s, 0, false, &[]));
            let rb = s.menu.rebind.as_mut().unwrap();
            assert!(!rb.wait_release);
            assert_eq!(rb.next_key(b"K"), Some(b'K'));
            assert!(poll(&mut s, BACK, true, &[0x1b]));
            assert_eq!(s.menu.note.as_deref(), Some("Rebind cancelled."));
        }
    }

    #[test]
    fn rebind_ignores_preexisting_keys_and_f10_can_always_close() {
        let mut s = open_menu();
        s.menu.rebind = Some(Rebind { control_idx: 0, wait_release: true, ignored: Vec::new() });
        assert!(poll(&mut s, CONFIRM, true, &[0x0d, b'W']));
        assert!(poll(&mut s, 0, true, b"W"));
        let rb = s.menu.rebind.as_mut().unwrap();
        assert!(!rb.wait_release);
        assert_eq!(rb.next_key(b"W"), None);
        assert_eq!(rb.next_key(&[b'W', 0x10, b'K']), Some(b'K'));
        assert_eq!(rb.next_key(&[]), None);
        assert_eq!(rb.next_key(b"W"), Some(b'W'));
        // Escape cancels the rebind. A held Escape must not close the menu too.
        assert!(poll(&mut s, BACK, true, &[0x1b]));
        assert!(s.menu.open && s.menu.rebind.is_none());
        assert!(poll(&mut s, BACK, true, &[0x1b]));
        assert!(s.menu.open);
        assert!(poll(&mut s, BACK | TOGGLE, true, &[0x1b, 0x79]));
        assert!(!s.menu.open);
        for wait_release in [false, true] {
            let mut s = open_menu();
            s.menu.rebind = Some(Rebind { control_idx: 0, wait_release, ignored: Vec::new() });
            assert!(poll(&mut s, CONFIRM | TOGGLE, true, &[0x0d, 0x79]));
            assert!(!s.menu.open && s.menu.rebind.is_none());
            s.menu.swallow.as_mut().unwrap().deadline = Instant::now();
            assert!(!poll(&mut s, TOGGLE, true, &[0x79]));
            assert_eq!(s.menu.swallow.as_ref().unwrap().sources, TOGGLE);
            assert!(!poll(&mut s, CONFIRM, true, &[0x0d]));
        }
    }

    #[test]
    fn aer_menu_activates_afw_and_restores_frame_gen() {
        use larp_gpu::vr;
        // Menu confirmation writes settings. Isolate the file and global state.
        const CHILD: &str = "LARP_TEST_AUTO_AFW";
        const RESTART: &str = "LARP_TEST_OSR_RESTART";
        if std::env::var_os(CHILD).is_none() {
            let root = std::env::temp_dir().join(format!("larp-afw-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, &root)
                .env("LOCALAPPDATA", &root)
                .output().unwrap();
            std::fs::remove_dir_all(root).unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        if let Ok(expected) = std::env::var("LARP_TEST_HAIR_RESTART") {
            assert!(vr::active());
            assert_eq!(vr::hair_sync(), expected == "1");
            return;
        }
        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        assert_eq!(std::env::var_os("LOCALAPPDATA").unwrap(), root.as_os_str());
        if std::env::var_os(RESTART).is_some() {
            assert!(vr::active() && vr::osr_selected());
            assert_eq!(vr::stereo_mode(), 2);
            assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AfwNear | VrRow::AfwNearVeh)));
            vr::set_reconstruction_framework(0);
            assert!(!vr::osr_selected());
            assert!(vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AfwNear)));
            return;
        }
        crate::settings::load(root.join("settings.ini"));
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        s.menu.page = VR_PAGE;
        vr::set_stereo_mode(3);
        assert_eq!(vr_current_idx(s, VrRow::RtPerEye), 0);
        vr_apply(s, VrRow::RtPerEye, 1);
        assert_eq!(vr_current_idx(s, VrRow::RtPerEye), 1);
        assert!(vr_rows_for(VR_ADV_PAGE).iter().any(|r| matches!(r, VrRow::RtPerEye)));
        assert!(!vr_rows_for(VR_ADV_PAGE).iter().any(|r| matches!(r, VrRow::RtHistoryFix | VrRow::RtReflHistory)));
        vr_apply(s, VrRow::RtPerEye, 0);
        assert!(vr_rows_for(VR_ADV_PAGE).iter().any(|r| matches!(r, VrRow::RtHistoryFix)));
        assert!(std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap().contains("rt_per_eye = 0\n"));
        vr_apply(s, VrRow::RtPerEye, 1);
        vr::set_ofxr_mode(1);
        assert!(vr_choices(s, VrRow::OfxrMode).iter().all(|v| !v.contains("AFW")));
        assert_eq!(vr_choices(s, VrRow::StereoMode)[2], "AER + Reconstruction");
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::ReconstructionFramework)));
        s.menu.cursor[VR_PAGE] = VR_ROWS.iter().position(|r| matches!(r, VrRow::StereoMode)).unwrap();
        for action in [CONFIRM, LEFT, CONFIRM] { act_on(s, action); }
        assert!(vr::stereo_aer());
        assert_eq!(vr::ofxr_mode(), 6);
        assert!(!vr::ofxr_allow_dlssfg());
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::OfxrMode)));
        let saved = std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap();
        assert!(saved.contains("stereo_mode = 2\n"));
        assert!(saved.contains("reconstruction_framework = 0\n"));
        assert!(saved.contains("ofxr_mode = 1\n"));
        let rows = vr_rows_for(VR_PAGE);
        assert!(rows.windows(2).any(|w| matches!(w, [VrRow::StereoMode, VrRow::ReconstructionFramework])));
        assert_eq!(vr_choices(s, VrRow::ReconstructionFramework), ["AFW", "OSR"]);
        assert_eq!(vr_when(VrRow::ReconstructionFramework).0, "now");
        assert_eq!(vr_when(VrRow::RtHistoryFix).0, "restart");
        for action in [DOWN, CONFIRM, RIGHT] { act_on(s, action); }
        assert!(!vr::osr_selected(), "browsing a choice must not switch reconstruction");
        act_on(s, CONFIRM);
        assert_eq!(vr_current_idx(s, VrRow::ReconstructionFramework), 1);
        assert!(vr::osr_selected());
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AfwNear | VrRow::AfwNearVeh)));
        assert!(!vr_rows_for(VR_ADV_PAGE).iter().any(|r| matches!(r, VrRow::CameraPrediction | VrRow::HybridFill)));
        let saved = std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap();
        assert!(saved.contains("reconstruction_framework = 1\n"));
        assert!(saved.contains("stereo_mode = 2\n"));
        let restart = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
            .env(RESTART, "1")
            .env("LARP_VR", "1")
            .output().unwrap();
        let stdout = String::from_utf8_lossy(&restart.stdout);
        assert!(restart.status.success() && stdout.contains("1 passed;"),
            "{stdout}{}", String::from_utf8_lossy(&restart.stderr));
        act_on(s, UP);
        assert!(rows.iter().any(|r| matches!(r, VrRow::AimEye)));
        assert!(rows.iter().any(|r| matches!(r, VrRow::HandMarkers)));
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::FgHalfLock)));
        assert!(vr_rows_for(VR_PAGE).iter().any(|r| matches!(r,VrRow::TrackedHands)));
        for (i,deg) in [(0,-90),(16,-10),(36,90),(18,0)] {
            vr_apply(s,VrRow::WristPitch,i);
            assert_eq!(vr::wrist_pitch_deg(),deg);
            assert_eq!(vr_current_idx(s,VrRow::WristPitch),i);
            assert!(std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap().contains(&format!("wrist_pitch_deg = {deg}\n")));
        }
        vr_apply(s,VrRow::FirstPerson,0);
        assert!(!crate::firstperson::on());
        vr_apply(s,VrRow::TrackedHands,1);
        assert!(crate::firstperson::on());
        assert!(std::fs::read_to_string(root.join("settings.ini")).unwrap().contains("first_person = on"));
        vr_apply(s,VrRow::TrackedHands,0);
        for (row,key,max) in [
            (VrRow::HairSync,"hair_sync",1),
            (VrRow::AdaptiveLod,"adaptive_lod",2),
            (VrRow::HudFollow,"hud_follow",2),
            (VrRow::PacingTrace,"pacing_trace",1),
            (VrRow::CameraPrediction,"camera_prediction",1),
            (VrRow::AfwNear,"afw_near",5),
            (VrRow::HybridFill,"hybrid_fill",1),
            (VrRow::TrackedHands,"skeletal_ik",2),
        ] {
            assert_eq!(vr_current_idx(s,row),0);
            assert_eq!(vr_choices(s,row).len(),max+1);
            for i in (0..=max).rev() {
                vr_apply(s,row,i);
                assert_eq!(vr_current_idx(s,row),i);
                let saved=std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap();
                assert!(saved.contains(&format!("{key} = {i}\n")));
                if key == "hair_sync" {
                    let restart = std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                        .env("LARP_TEST_HAIR_RESTART", i.to_string())
                        .env("LARP_VR", "1")
                        .output().unwrap();
                    let stdout = String::from_utf8_lossy(&restart.stdout);
                    assert!(restart.status.success() && stdout.contains("1 passed;"),
                        "{stdout}{}", String::from_utf8_lossy(&restart.stderr));
                }
                assert_eq!(vr::stereo_mode(),2);
            }
        }
        vr_apply(s, VrRow::HandMarkers, 1);
        vr_apply(s, VrRow::MenuScreen, 0);
        vr_apply(s, VrRow::HudScale, 0);
        vr_apply(s, VrRow::FgHalfLock, 1);
        assert!(vr::hand_markers());
        assert_eq!(vr::menu_screen_deg(), 30);
        assert!((vr::hud_scale() - 0.30).abs() < f32::EPSILON);
        assert_eq!(vr::fps_lock_mode(), 2);
        assert_eq!(vr::ofxr_mode(), 6);
        for action in [CONFIRM, RIGHT, CONFIRM] { act_on(s, action); }
        assert!(vr::stereo_synced());
        assert_eq!(vr::ofxr_mode(), 1);
        assert!(vr::ofxr_allow_dlssfg());
        assert!(vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::OfxrMode)));
        for mode in [6,7] {
            vr_apply(s,VrRow::StereoMode,mode);
            assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(
                r, VrRow::FgBackend | VrRow::OfaResolution
            )));
            if mode == 7 {
                assert_eq!(vr_choices(s, VrRow::FgHalfLock).len(), 2);
            }
            assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::ReconstructionFramework)));
            assert_eq!(vr_current_idx(s,VrRow::StereoMode),mode);
            assert!(vr::hybrid_selected() && vr::stereo_true() && vr::stereo_aer());
            assert_eq!(vr::afw_fg_selected(),mode==7);
            assert!(!vr::ofxr_allow_dlssfg());
            assert!(std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap().contains(&format!("stereo_mode = {mode}\n")));
        }
        assert_eq!(vr_choices(s, VrRow::StereoMode)[5], "AER + Reconstruction + FrameGen");
        // A shared profile can have a selection from the separate runtime.
        set_launcher_nonlinear_flag(true);
        vr_apply(s, VrRow::StereoMode, 5);
        assert_eq!(vr_current_idx(s, VrRow::StereoMode), 5);
        assert_eq!(vr_choices(s, VrRow::StereoMode).len(), NONLINEAR_INDEX);
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r,
            VrRow::NonlinearOuter | VrRow::NonlinearGrid | VrRow::NonlinearGaze)));
        vr_apply(s, VrRow::StereoMode, NONLINEAR_INDEX);
        assert_eq!(vr_current_idx(s, VrRow::StereoMode), 5);
        assert_eq!(launcher_env_i32("nonlinear_renderer", 0), 1);
        assert!(vr::afw_fg_selected() && vr::stereo_aer() && vr::stereo_true());
        assert!(vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::ReconstructionFramework)));
        assert_eq!(vr_current_idx(s, VrRow::ReconstructionFramework), 1);
        vr_apply(s, VrRow::ReconstructionFramework, 0);
        assert_eq!(vr_current_idx(s, VrRow::StereoMode), 5);
        assert_eq!(vr_choices(s, VrRow::StereoMode).len(), NONLINEAR_INDEX);
        set_launcher_nonlinear_flag(false);
        assert!(std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap().contains("reconstruction_framework = 0\n"));
        assert!(vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::FgHalfLock)));
        assert!(vr_rows_for(VR_ADV_PAGE).iter().any(|r| matches!(r, VrRow::HairSync)));
        let extras = [VrRow::HairSync, VrRow::AdaptiveLod, VrRow::PacingTrace, VrRow::HudFollow,
            VrRow::AfwNear,
    VrRow::AfwNearVeh, VrRow::HybridFill, VrRow::TrackedHands];
        for idx in [1, 0] {
            for option in extras {
                vr_apply(s, option, idx);
                assert!(vr::afw_fg_selected() && vr::stereo_aer());
                assert_eq!(vr::fps_lock_mode(), 2);
                assert!(!vr::ofxr_allow_dlssfg());
            }
        }
        assert!(!vr::ofxr_allow_dlssfg()); // Never run pre-reconstruction FG.
        assert_eq!(vr_current_idx(s, VrRow::StereoMode), 5);
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::OfxrMode)));
        assert!(std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap().contains("stereo_mode = 5\n"));
        assert_eq!(vr_choices(s, VrRow::FgBackend), ["OFA", "DLSS FrameGen"]);
        assert_eq!(vr_choices(s, VrRow::OfaResolution), ["25%", "50%"]);
        for (index, backend) in [(0, 1), (1, 0)] {
            vr_apply(s, VrRow::FgBackend, index);
            assert_eq!(vr_current_idx(s, VrRow::FgBackend), index);
            if backend != 0 {
                vr_apply(s, VrRow::FgHalfLock, 2);
            }
            let multiplier = vr_current_idx(s, VrRow::FgHalfLock) + 2;
            for framework in [1, 0] {
                vr_apply(s, VrRow::ReconstructionFramework, framework);
                assert_eq!(vr::osr_selected(), framework == 1);
                assert_eq!(vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AfwNear)), framework == 0);
                assert_eq!(vr_current_idx(s, VrRow::FgBackend), index);
                assert_eq!(vr_current_idx(s, VrRow::FgHalfLock), multiplier - 2);
                let saved = std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap();
                assert!(saved.contains("stereo_mode = 5\n"));
                assert!(saved.contains(&format!("reconstruction_framework = {framework}\n")));
                assert!(saved.contains(&format!("framegen_backend = {backend}\n")));
                assert!(saved.contains(&format!("framegen_multiplier = {multiplier}\n")));
            }
            let rows = vr_rows_for(VR_PAGE);
            assert!(rows.windows(2).any(|w| matches!(w, [VrRow::FgBackend, VrRow::FgHalfLock])));
            assert_eq!(rows.iter().any(|r| matches!(r, VrRow::OfaResolution)), backend == 1);
            assert_eq!(vr_choices(s, VrRow::FgHalfLock).len(), if backend == 0 { 2 } else { 3 });
            if backend == 0 {
                assert!(vr_current_idx(s, VrRow::FgHalfLock) < 2);
                continue;
            }
            for idx in 0..3 {
                vr_apply(s, VrRow::FgHalfLock, idx);
                assert_eq!(vr_current_idx(s, VrRow::FgHalfLock), idx);
            }
            for idx in 0..vr_choices(s, VrRow::OfaResolution).len() {
                vr_apply(s, VrRow::OfaResolution, idx);
                assert_eq!(vr_current_idx(s, VrRow::OfaResolution), idx);
                assert_eq!(vr::framegen::ofa_resolution(), [25, 50][idx]);
            }
            let saved = std::fs::read_to_string(root.join("larp/vr_settings.ini")).unwrap();
            assert!(saved.contains(&format!("framegen_backend = {backend}\n")));
            assert!(saved.contains("framegen_multiplier = 4\n"));
            assert!(saved.contains("ofa_resolution = 50\n"));
        }
        vr_apply(s, VrRow::StereoMode, 2);
        assert!(!vr::afw_fg_selected() && vr::stereo_aer());
        assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(
            r, VrRow::FgBackend | VrRow::OfaResolution | VrRow::FgHalfLock
        )));
        vr_apply(s, VrRow::StereoMode, 3);
        assert_eq!(vr::ofxr_mode(), 1);
    }

    #[test]
    fn native_projection_is_separate_with_or_without_nonlinear() {
        for nonlinear in [false, true] {
            let original = stereo_choices(nonlinear, false);
            let dual = stereo_choices(nonlinear, true);
            let index = dual_pass_index(nonlinear);
            assert_eq!(original.len(), index);
            assert_eq!(&dual[..index], original.as_slice());
            assert_eq!(dual[index], "Native Stereo (Dual Pass)");
            if nonlinear {
                assert!(dual[NONLINEAR_INDEX].starts_with("Nonlinear"));
            }
            assert_eq!(dual[ALTERNATE_AER_INDEX], "Alternate AER (OFXR)");
        }
        assert_eq!(NATIVE_OUTPUTS, ["Native 1x", "Hybrid 2x", "Hybrid 3x", "Hybrid 4x", "DLSS FG 2x", "DLSS FG 3x", "DLSS FG 4x"]);
    }

    #[test]
    fn native_dlss_menu_roundtrip() {
        use larp_gpu::vr;
        use std::{env,fs,process};
        const CHILD:&str="LARP_TEST_NATIVE_DLSS_MENU";
        if env::var_os(CHILD).is_none() {
            let root=env::temp_dir().join(format!("larp-ng-menu-{}",process::id()));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("larp")).unwrap();
            fs::write(root.join("larp/vr_settings.ini"),"stereo_mode = 10\nnative_rate = 3\n").unwrap();
            for phase in ["legacy","reload"] {
                let out=process::Command::new(env::current_exe().unwrap())
                    .args(["--exact",std::thread::current().name().unwrap(),"--nocapture"])
                    .env(CHILD,phase).env("LOCALAPPDATA",&root).env("LARP_VR","1").output().unwrap();
                assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("1 passed;"),
                        "{phase} {:?} {:?}",String::from_utf8_lossy(&out.stdout),String::from_utf8_lossy(&out.stderr));
            }
            fs::remove_dir_all(&root).unwrap();
            return;
        }
        assert!(vr::active());
        let mut s=open_menu();
        s.menu.page=VR_PAGE;
        assert_eq!(vr::stereo_mode(),DUAL_PASS_MODE);
        if env::var(CHILD).unwrap()=="reload" {
            assert_eq!(vr_current_idx(&s,VrRow::NativeOutput),6);
            assert!(vr::native_dlss());
            return;
        }
        assert_eq!(vr_current_idx(&s,VrRow::NativeOutput),2);
        for (idx,rate) in [1,2,3,4,2,3,4].into_iter().enumerate() {
            vr_apply(&mut s,VrRow::NativeOutput,idx);
            assert_eq!(vr::native_rate(),rate);
            assert_eq!(vr::native_dlss(),idx>=4);
            assert_eq!(vr_current_idx(&s,VrRow::NativeOutput),idx);
            assert_eq!(vr_rows_for(VR_PAGE).contains(&VrRow::OfaResolution),(1..=3).contains(&idx));
        }
    }

    #[test]
    fn alternate_aer_menu_keeps_independent_output_and_resolution_across_restart() {
        use larp_gpu::vr;
        use std::{env, fs, process};
        const CHILD: &str = "LARP_TEST_ALTERNATE_AER_MENU";
        let Some(root) = env::var_os(CHILD) else {
            let root = env::temp_dir().join(format!("larp-alternate-aer-{}", process::id()));
            fs::create_dir(&root).unwrap();
            fs::create_dir(root.join("larp")).unwrap();
            fs::write(root.join("larp/vr_settings.ini"),
                "stereo_mode = 7\nofxr_mode = 2\nfps_lock = 2\nframegen_backend = 1\nframegen_multiplier = 3\n\
                 ofa_resolution = 50\n").unwrap();
            for phase in ["legacy", "reload"] {
                let output = process::Command::new(env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                    .env(CHILD, &root)
                    .env("LARP_TEST_ALTERNATE_PHASE", phase)
                    .env("LOCALAPPDATA", &root)
                    .env("LARP_VR", "1")
                    .output().unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(output.status.success() && stdout.contains("1 passed;"),
                    "{phase}: {stdout}{}", String::from_utf8_lossy(&output.stderr));
            }
            fs::remove_dir_all(root).unwrap();
            return;
        };
        assert_eq!(env::var_os("LOCALAPPDATA").unwrap(), root);
        assert!(vr::active());
        let mut s = open_menu();
        s.menu.page = VR_PAGE;
        let legacy = env::var("LARP_TEST_ALTERNATE_PHASE").unwrap() == "legacy";
        if legacy {
            assert_eq!(vr_current_idx(&s, VrRow::StereoMode), 7);
            assert!(!vr::aer_motion_recovery());
            assert!(!vr::aer_cabin_sr());
            for mode in 0..=8 {
                vr::set_stereo_mode(mode);
                let cabin = vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AerCabinSr));
                assert_eq!(cabin, matches!(mode, 2 | 5), "mode {mode}");
                if mode == 5 {
                    vr_apply(&mut s, VrRow::AerCabinSr, 1);
                    assert_eq!(vr_current_idx(&s, VrRow::AerCabinSr), 1);
                }
                let visible = vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AerMotionRecovery));
                assert_eq!(visible, matches!(mode, 2 | 5 | 8), "mode {mode}");
            }
            vr::set_stereo_mode(7);
            assert!(!vr_rows_for(VR_PAGE).iter().any(|r| matches!(r, VrRow::AlternateOutput)));
            s.menu.cursor[VR_PAGE] = vr_rows_for(VR_PAGE).iter().position(|r| matches!(r, VrRow::StereoMode)).unwrap();
            for action in [CONFIRM, RIGHT, CONFIRM] {
                act_on_vr(&mut s, VR_PAGE, action);
            }
        }
        assert!(vr::alternate_selected());
        assert_eq!(vr_current_idx(&s, VrRow::StereoMode), 8);
        assert_eq!(vr_choices(&s, VrRow::StereoMode)[8], "Alternate AER (OFXR)");
        assert!(!vr_rows_for(VR_PAGE).contains(&VrRow::NativeOutput));
        assert_eq!(vr_choices(&s, VrRow::AlternateOutput), ["Hybrid 2x", "Hybrid 4x", "DLSS FG 2x", "DLSS FG 4x"]);
        let rows = vr_rows_for(VR_PAGE);
        assert!(rows.windows(3).any(|w| matches!(w, [VrRow::StereoMode, VrRow::AlternateOutput, VrRow::OfaResolution])));
        assert!(!rows.iter().any(|r| matches!(r, VrRow::ReconstructionFramework | VrRow::OfxrMode |
            VrRow::FgBackend | VrRow::FgHalfLock | VrRow::AfwNear | VrRow::AfwNearVeh | VrRow::HybridReflect)));
        assert!(vr_rows_for(VR_ADV_PAGE).iter().any(|r| matches!(r, VrRow::RtPerEye)));
        if legacy {
            assert_eq!(vr_current_idx(&s, VrRow::AlternateOutput), 0);
            assert_eq!(vr_current_idx(&s, VrRow::OfaResolution), 1);
            for (idx, output, hybrid) in [(3, 2, false), (0, 1, true), (2, 1, false), (1, 2, true)] {
                vr_apply(&mut s, VrRow::AlternateOutput, idx);
                assert_eq!(vr_current_idx(&s, VrRow::AlternateOutput), idx);
                assert_eq!(vr::framegen::alternate_output(), output);
                assert_eq!(vr::framegen::alternate_hybrid(), hybrid);
                assert_eq!(vr_rows_for(VR_PAGE).contains(&VrRow::OfaResolution), hybrid);
                assert_eq!(vr_current_idx(&s, VrRow::OfaResolution), 1);
            }
            vr_apply(&mut s, VrRow::OfaResolution, 0);
            for idx in [1, 0, 1] {
                vr_apply(&mut s, VrRow::AerMotionRecovery, idx);
                assert_eq!(vr_current_idx(&s, VrRow::AerMotionRecovery), idx);
            }
        }
        assert!(vr::aer_cabin_sr());
        assert!(vr::aer_motion_recovery());
        assert_eq!(vr_current_idx(&s, VrRow::AlternateOutput), 1);
        assert_eq!(vr_current_idx(&s, VrRow::OfaResolution), 0);
        let saved = fs::read_to_string(std::path::PathBuf::from(root).join("larp/vr_settings.ini")).unwrap();
        for entry in ["stereo_mode = 8", "alternate_output = 2", "alternate_hybrid = 1", "alternate_dlss = 0", "alternate_resolution = 25",
            "framegen_multiplier = 3", "ofa_resolution = 50", "ofxr_mode = 2", "aer_motion_recovery = 1", "aer_cabin_sr = 1"] {
            assert!(saved.lines().any(|line| line == entry), "missing {entry}");
        }
    }

    #[test]
    fn reflection_quality_waits_for_restart_in_both_directions() {
        use crate::settings::{BLOCK_SIZE, applying, load};
        use std::sync::atomic::Ordering;

        // load and applying touch process-wide settings shared with other tests.
        const CHILD: &str = "LARP_TEST_REFLECTION_RESTART";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        let root = std::env::temp_dir().join(format!("larp-reflections-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("settings.ini");
        std::fs::write(&path, "[untested]\nreflection_quality = default\n").unwrap();
        let apply = |title: i32| {
            let mut block = [0u8; BLOCK_SIZE];
            block[0x4c4..0x4c8].copy_from_slice(&title.to_le_bytes());
            // SAFETY: this test owns a complete, writable settings block.
            unsafe { applying(block.as_mut_ptr()) };
            i32::from_le_bytes(block[0x4c4..0x4c8].try_into().unwrap())
        };
        load(path.clone());
        assert_eq!(apply(0), 0);
        for (actions, saved, title, current, next) in [
            (&[LEFT][..], "ultra", 0, 0, 3),
            (&[RIGHT, RIGHT][..], "low", 1, 3, 0),
            (&[LEFT][..], "default", 1, 0, 1),
        ] {
            {
                let mut guard = state();
                let s = guard.as_mut().unwrap();
                s.live = true;
                s.menu.page = UNTESTED_PAGE;
                let rows = on_page(s, UNTESTED_PAGE);
                let row = rows.iter()
                    .position(|&i| s.opts[i].def.key == "reflection_quality")
                    .unwrap();
                s.menu.cursor[UNTESTED_PAGE] = row;
                act_on(s, CONFIRM);
                for &action in actions {
                    act_on(s, action);
                }
                act_on(s, CONFIRM);
                let opt = &s.opts[rows[row]];
                assert_eq!(when_text(opt.when(s.live)).0, "next start");
                assert_ne!(opt.wanted, opt.running);
                assert_eq!(opt.queued, None);
                assert!(!QUEUED.load(Ordering::Acquire));
            }
            assert_eq!(apply(title), current);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                format!("[untested]\nreflection_quality = {saved}\n")
            );
            load(path.clone());
            assert_eq!(apply(1), next);
        }

        let mut guard = state();
        let s = guard.as_mut().unwrap();
        s.live = true;
        for (key, when) in [("mirror_quality", When::Reset), ("particle_quality", When::Now)] {
            let i = s.opts.iter().position(|o| o.def.key == key).unwrap();
            assert_eq!(s.opts[i].when(s.live), when);
            change(s, i, Some(1));
            assert_eq!(s.opts[i].queued, Some(Some(1)));
            assert!(QUEUED.swap(false, Ordering::AcqRel));
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn the_limiter_row_fits_and_follows_the_advisor() {
        let r = limiter_row();
        assert_eq!(r.band, Band::Plain);
        assert_eq!(r.spans[0].text, "Limiter:");
        assert!(1 + r.spans[0].text.len() < usize::from(LIMITER_AT));
        assert_eq!(r.spans[1].column, LIMITER_AT);
        // Every summary the advisor makes fits the menu's width.
        assert!(usize::from(LIMITER_AT) + advisor::SUMMARY_MOST <= usize::from(COLUMNS));
        assert!(r.spans[1].text.chars().count() <= advisor::SUMMARY_MOST);
        // Drawing records the advisor's generation, so the menu redraws
        // only when the summary moves.
        let mut s = open_menu();
        s.menu.limiter_seen = u64::MAX;
        show(&mut s);
        assert_ne!(s.menu.limiter_seen, u64::MAX);
        s.menu.page = CONTROLS_PAGE;
        s.menu.limiter_seen = u64::MAX;
        show(&mut s);
        assert_ne!(s.menu.limiter_seen, u64::MAX);
        overlay::hide();
    }

    #[test]
    fn upscaler_mode_default_fits_and_resets_without_baking_in_the_profile() {
        use crate::console::{self, Console};
        // The profile and frame-reset hooks are process-wide.
        const CHILD: &str = "LARP_TEST_F10_UPSCALER";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, "1")
                .output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-upscaler-menu-{}.ini", std::process::id()));
        let contents = "[picture]\nupscaler = off\nupscaler_mode = performance\n";
        std::fs::write(&s.path, contents).unwrap();
        s.file = file::File::parse(contents);
        s.opts = crate::settings::options(&s.path, &s.file);
        let i = s.opts.iter().position(|o| o.def.target == Target::UpscalerScale).unwrap();
        s.opts[i].env = None;
        let def = s.opts[i].def;
        assert!(on_page(&s, PICTURE_PAGE).contains(&i));
        assert!(wrap(def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
        assert!(def.label.len() < usize::from(VALUE_AT - LABEL_AT));
        for (profile, label) in [
            (Console::SeriesX, "default (performance)"),
            (Console::SeriesS, "default (quality)"),
            (Console::SeriesX, "default (performance)"),
        ] {
            console::set(profile);
            assert_eq!(s.opts[i].text(None), label);
            assert!(format!("< {label} >").len() < usize::from(WHEN_AT - VALUE_AT));
            assert_eq!(s.opts[i].text(s.opts[i].wanted), "performance");
        }
        console::set(Console::SeriesS);
        let mut request = 0_u8;
        larp_gpu::dlss::reset_hooked(&raw mut request as usize);
        larp_gpu::dlss::render_thread_hooked();
        assert_eq!(s.opts[i].when(s.live), When::Reset);
        let performance = s.opts[i].wanted;
        for choice in [None, performance, None] {
            change(&mut s, i, choice);
            assert_eq!(s.opts[i].running, choice);
            assert_eq!(s.opts[i].text(choice), if choice.is_some() { "performance" } else { "default (quality)" });
            let saved = std::fs::read_to_string(&s.path).unwrap();
            assert!(saved.contains("upscaler = off"));
            assert_eq!(crate::settings::options(&s.path, &file::File::parse(&saved))[i].running, choice);
        }
        std::fs::remove_file(s.path).unwrap();
    }

    #[test]
    fn hdr_fx_controls_persist_and_only_live_groups_change_this_run() {
        use crate::settings::{
            NOFILTER_HOOK_OTHER_CODE, NOFILTER_HOOK_PLACED, nofilter_mask, options_for_mode, ours_status,
            set_nofilter_hook,
        };
        use larp_game::settings::NOFILTER_ALL;

        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-visuals-menu-{}.ini", std::process::id()));
        let contents = "[picture]\n; keep\nrain_fix = off\n[other]\ncustom = keep\n";
        std::fs::write(&s.path, contents).unwrap();
        s.file = file::File::parse(contents);
        s.opts = options_for_mode(&s.path, &s.file, true);
        let index = |s: &State, key: &str| s.opts.iter().position(|o| o.def.key == key).unwrap();
        let startup = ["vignette", "depth_of_field", "aim_vignette", "dark_edges", "lens_flare", "screen_overlay", "weather_fix"];
        for key in startup {
            let i = index(&s, key);
            assert!(!hidden_in_vr(key) && on_page(&s, HDR_FX_PAGE).contains(&i));
            assert!(matches!(s.opts[i].when(true), When::Start(_)));
            let choice = Some(usize::from(key == "weather_fix"));
            change(&mut s, i, choice);
            assert_eq!(s.opts[i].running, None);
            assert_eq!(s.opts[i].wanted, choice);
        }
        let groups = ["nofilter_vignette", "nofilter_color", "nofilter_grain", "nofilter_lens"];
        let first = index(&s, groups[0]);
        set_nofilter_hook(NOFILTER_HOOK_OTHER_CODE);
        assert!(matches!(s.opts[first].when(true), When::Start(_)));
        assert!(ours_status(s.opts[first].def).contains("VISE"));
        set_nofilter_hook(NOFILTER_HOOK_PLACED);
        for key in groups {
            let i = index(&s, key);
            assert!(!hidden_in_vr(key) && on_page(&s, HDR_FX_PAGE).contains(&i));
            assert_eq!(s.opts[i].when(false), When::Now);
            change(&mut s, i, Some(1));
            assert_eq!(s.opts[i].running, Some(1));
        }
        assert_eq!(nofilter_mask(), NOFILTER_ALL);
        let saved = std::fs::read_to_string(&s.path).unwrap();
        assert!(saved.contains("; keep") && saved.contains("rain_fix = off") && saved.contains("custom = keep"));
        let reread = options_for_mode(&s.path, &file::File::parse(&saved), true);
        for key in startup.into_iter().chain(groups) {
            let i = index(&s, key);
            assert_eq!(reread[i].running, s.opts[i].wanted, "{key}");
        }
        for (i, key) in groups.into_iter().enumerate() {
            let idx = index(&s, key);
            change(&mut s, idx, None);
            assert_eq!(nofilter_mask(), NOFILTER_ALL & !((1 << (i + 1)) - 1));
        }
        set_nofilter_hook(crate::settings::NOFILTER_HOOK_NONE);
        std::fs::remove_file(s.path).unwrap();
    }

    #[test]
    fn rain_fix_changes_live_and_reset_restores_the_launcher_default() {
        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-rain-menu-{}.ini", std::process::id()));
        let contents = "[picture]\nrain_fix = default\n; keep\n";
        std::fs::write(&s.path, contents).unwrap();
        s.file = file::File::parse(contents);
        s.opts = crate::settings::options(&s.path, &s.file);
        let i = s.opts.iter().position(|o| o.def.target == Target::RainFix).unwrap();
        assert!(on_page(&s, HDR_FX_PAGE).contains(&i));
        assert_eq!(s.opts[i].when(false), When::Now);
        assert_eq!(s.opts[i].written(), None);
        for (pick, expected) in [(Some(1), Some(true)), (Some(0), Some(false)), (None, None)] {
            change(&mut s, i, pick);
            assert_eq!(crate::settings::rain_fix(), expected);
            let saved = std::fs::read_to_string(&s.path).unwrap();
            assert!(saved.contains("; keep"));
            let reread = crate::settings::options(&s.path, &file::File::parse(&saved));
            assert_eq!(reread[i].running, pick);
        }
        std::fs::remove_file(s.path).unwrap();
    }

    #[test]
    fn neural_rendering_round_trips_launcher_and_f10_choices() {
        use crate::settings::options;
        use larp_gpu::dlss::nr;

        let mut s = open_menu();
        s.path = std::env::temp_dir().join(format!("larp-nr-menu-{}.ini", std::process::id()));
        let launcher = "[picture]\nneural_rendering = off\nneural_rendering_scale = 75%\n; keep\n";
        std::fs::write(&s.path, launcher).unwrap();
        s.file = file::File::parse(launcher);
        s.opts = options(&s.path, &s.file);
        let find = |target| s.opts.iter().position(|o| o.def.target == target).unwrap();
        let on = find(Target::NeuralRendering);
        let scale = find(Target::NeuralRenderingScale);
        for index in [on, scale] {
            let opt = &s.opts[index];
            assert!(on_page(&s, PICTURE_PAGE).contains(&index));
            assert!(wrap(opt.def.about, (COLUMNS - 2) as usize).len() <= ABOUT_ROWS);
            assert!(opt.def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT));
            assert_eq!(opt.when(false), When::Now);
            crate::settings::ours(opt.def.target, opt.written());
        }
        assert!(!nr::asked());
        assert_eq!(nr::scale(), 0.75);
        change(&mut s, on, Some(1));
        change(&mut s, scale, Some(2));
        assert!(nr::asked());
        assert_eq!(nr::scale(), 0.5);
        assert!(nr::status().chars().count() <= usize::from(COLUMNS - 2));
        let saved = std::fs::read_to_string(&s.path).unwrap();
        assert!(saved.contains("; keep"));
        let reread = options(&s.path, &file::File::parse(&saved));
        assert_eq!(reread[on].written(), Some(1.0));
        assert_eq!(reread[scale].written(), Some(0.5));
        change(&mut s, on, None);
        change(&mut s, scale, None);
        assert!(!nr::asked());
        assert_eq!(nr::scale(), 1.0);
        std::fs::remove_file(s.path).unwrap();
    }

    /// The screen effects' help texts carry their warnings: each is shown whole in the
    /// panel's rows for it, and each label fits before the value's column.
    #[test]
    fn the_screen_effects_help_fits_the_panel() {
        for key in ["depth_of_field", "vignette", "aim_vignette", "dark_edges", "lens_flare", "screen_overlay", "heat_haze"] {
            let def = larp_game::settings::SETTINGS.iter().find(|s| s.key == key).expect(key);
            let about = wrap(def.about, (COLUMNS - 2) as usize);
            assert!(about.len() <= ABOUT_ROWS, "{key}: {about:?}");
            assert!(def.about.starts_with("Experimental"), "{key}");
            assert!(def.label.chars().count() < usize::from(VALUE_AT - LABEL_AT), "{key}");
        }
    }
}
