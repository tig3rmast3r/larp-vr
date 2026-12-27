use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const NONLINEAR_CENTER_SCALES: [i32; 4] = [100, 125, 150, 175];
const FOVEAL_SCALES: [i32; 5] = [0, 67, 77, 85, 100];

pub const GAME_EXE: &str = "game_scarlett_master.exe";

// Keep the runtime IDs independent of the order in the launcher's dropdowns.
pub const FG_BACKENDS: [i32; 2] = [1, 0]; // OFA, DLSS
pub const OFA_RESOLUTIONS: [i32; 2] = [25, 50];
// Index 8 already selects the separate Nonlinear renderer (runtime mode 5).
pub const ALTERNATE_AER_INDEX: i32 = 9;
pub const NATIVE_STEREO: i32 = 10;
const ALTERNATE_AER_ID: i32 = 8;

// Keep the legacy clamp for unknown IDs. Only an explicit 8 selects Alternate AER.
fn stereo_index(mode: i32) -> i32 {
    match mode {
        ALTERNATE_AER_ID => ALTERNATE_AER_INDEX,
        NATIVE_STEREO => NATIVE_STEREO,
        _ => mode.clamp(0, 7),
    }
}

fn stereo_id(index: i32) -> i32 {
    match index {
        8 => 5,
        ALTERNATE_AER_INDEX => ALTERNATE_AER_ID,
        NATIVE_STEREO => NATIVE_STEREO,
        _ => index.clamp(0, 7),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlternateAer {
    pub output: i32,
    pub hybrid: bool,
    pub resolution: i32,
}

impl Default for AlternateAer {
    fn default() -> Self {
        Self { output: 1, hybrid: true, resolution: 50 }
    }
}

impl AlternateAer {
    fn from_ini(vr: &HashMap<String, String>, previous: Self) -> Self {
        let value = |key: &str| vr.get(key).and_then(|v| v.parse::<i32>().ok());
        Self {
            output: if value("alternate_output").unwrap_or(previous.output) == 2 { 2 } else { 1 },
            // Only an explicit DLSS choice may enable it. Old OFA profiles use Hybrid.
            hybrid: value("alternate_dlss") != Some(1),
            resolution: if value("alternate_resolution").unwrap_or(previous.resolution) == 25 { 25 } else { 50 },
        }
    }

    pub fn output_index(self) -> i32 {
        2 * i32::from(!self.hybrid) + i32::from(self.output == 2)
    }

    pub fn from_indices(output: i32, resolution: i32) -> Self {
        Self {
            output: if matches!(output, 1 | 3) { 2 } else { 1 },
            hybrid: !matches!(output, 2 | 3),
            resolution: OFA_RESOLUTIONS.get(resolution as usize).copied().unwrap_or(50),
        }
    }

    fn merge(&mut self, vr: &HashMap<String, String>, ui: Self) {
        let saved = Self::from_ini(vr, *self);
        // The output rate and Hybrid flag are one dropdown choice. Never mix
        // a new launcher selection with half of a concurrent F10 change.
        let mode = if ui.output_index() == self.output_index() { saved } else { ui };
        self.output = mode.output;
        self.hybrid = mode.hybrid;
        self.resolution = if ui.resolution == self.resolution { saved.resolution } else { ui.resolution };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameGeneration {
    pub backend: i32,
    pub multiplier: i32,
    pub ofa_resolution: i32,
}

impl Default for FrameGeneration {
    fn default() -> Self {
        Self { backend: 0, multiplier: 2, ofa_resolution: 50 }
    }
}

impl FrameGeneration {
    fn from_ini(vr: &HashMap<String, String>, previous: Self) -> Self {
        let value = |key: &str| vr.get(key).and_then(|v| v.parse::<i32>().ok());
        // Older profiles can refer to the retired backend (ID 2) or unsupported flow sizes.
        let (backend, ofa_resolution) = match value("framegen_backend").unwrap_or(previous.backend) {
            2 => (1, 50),
            backend @ (0 | 1) => {
                let size = value("ofa_resolution").unwrap_or(previous.ofa_resolution);
                (backend, if size == 25 { 25 } else { 50 })
            }
            _ => (0, 50),
        };
        let multiplier = value("framegen_multiplier")
            .or_else(|| value("fps_lock").map(|lock| if lock == 2 { 3 } else { 2 }))
            .unwrap_or(previous.multiplier);
        Self {
            backend,
            multiplier: Self::valid_multiplier(backend, multiplier),
            ofa_resolution,
        }
    }

    fn valid_multiplier(backend: i32, multiplier: i32) -> i32 {
        match multiplier {
            4 if backend != 0 => 4,
            3 | 4 => 3,
            _ => 2,
        }
    }

    pub fn from_indices(backend: i32, multiplier: i32, resolution: i32) -> Self {
        let backend = FG_BACKENDS.get(backend as usize).copied().unwrap_or(0);
        Self {
            backend,
            multiplier: Self::valid_multiplier(backend, multiplier.saturating_add(2)),
            ofa_resolution: OFA_RESOLUTIONS.get(resolution as usize).copied().unwrap_or(50),
        }
    }
}

// F10 keys, initial values and maximum choice indices in Controls tab order.
const HANDLING: [(&str, i32, i32); 11] = [
    ("two_hand_grab", 0, 1),
    ("virtual_stock", 0, 3),
    ("weapon_sync", 1, 1),
    ("weapon_fingers", 1, 1),
    ("body_ik", 0, 2),
    ("aim_dot", 1, 1),
    ("barrel_shots", 0, 1),
    ("weapon_recoil", 0, 3),
    ("manual_reload", 0, 1),
    ("revolver_reload", 1, 1),
    ("shotgun_pump", 0, 1),
];

fn handling_values(vr: &HashMap<String, String>) -> [i32; HANDLING.len()] {
    HANDLING.map(|(key, default, max)| {
        vr.get(key).and_then(|s| s.parse::<u32>().ok())
            .map(|n| n.min(max as u32) as i32).unwrap_or(default)
    })
}

#[derive(Clone, Debug)]
pub struct LauncherConfig {
    // Paths
    pub install_dir: PathBuf,
    pub game_dir: String,
    pub installed_version: String,

    // vr_settings.ini
    pub display_mode: i32,      // 0=VR (Head Tracked), 1..=4=3D Screen (Small/Med/Large/IMAX)
    pub stereo_mode: i32,       // Launcher index; 8 = Nonlinear, 9 = Alternate AER, 10 = Native
    pub reconstruction_framework: i32, // 0=AFW, 1=OSR
    pub framegen: FrameGeneration,
    pub alternate: AlternateAer,
    pub native_rate: i32,
    pub native_dlss: bool,
    pub fps_lock: i32,          // 0=Off, 1=1/2, 2=1/3, 3=1/4 (OFA)
    pub vfov: i32,              // 70..=110
    pub sharpness_pct: i32,     // 0..=100 (saved as 0.00..=1.00)
    pub handling: [i32; HANDLING.len()],
    pub skeletal_ik: i32,       // 0=Off, 1=Built-in IK, 2=External Mod
    pub motion_controls: bool,  // Controller Aim
    pub foveated_dlss_pct: i32, // 0 = Off (saved as 100), 20..=95 = box size %
    pub foveal_scale_index: i32,
    pub foveated_gi: bool,
    pub nonlinear_gi: bool,
    pub clarity_lod: bool,
    pub clarity_history: bool,
    pub clarity_periphery: bool,
    pub cheeky_periph_dlaa: bool,
    pub vrs_mode: i32,          // 0=Off, 1=Quality, 2=Balanced, 3=Performance
    pub adaptive_lod: i32,      // 0=Off, 1=Grass and clutter, 2=Grass, clutter + distance
    pub afw_near: i32,          // 0=Off, 1=0.50m, 2=0.75m, 3=1.00m, 4=1.25m, 5=1.50m
    pub afw_near_veh: bool,     // Vehicle-only 1.35m cockpit AFW bypass
    pub hybrid_reflect: i32,    // 0=Off, 1=On, 2=Debug (Hybrid mirror & reflection fix)
    pub dlss_nr_mode: i32,      // 0=Off, 1=Subtle, 2=Balanced, 3=Strong
    pub dlss_nr_style: i32,     // 0=A, 1=B, 2=C
    pub rt_mode: i32,           // 0=Full, 1=VR Clean, 2=GI Only, 3=Off
    pub hair_sync: bool,
    pub rt_per_eye: bool,
    pub console_profile: i32,   // 0=Xbox Series X, 1=Xbox Series S, 2=PS5 Pro (VR-Tuned)
    pub perf_overlay: i32,      // 0=Off, 1=Small, 2=Full
    pub ipd_mm: f32,
    pub world_scale: f32,

    // data/*/settings.ini & launcher_env.ini resolutions
    pub vr_resolution: String,
    pub flat_resolution: String,
    pub upscaler: i32,      // 0=default, 1=dlss, 2=fsr, 3=off
    pub upscaler_mode: i32, // 0=default, 1=native, 2=ultra quality, 3=quality, 4=balanced, 5=performance, 6=ultra performance
    pub upscaler_sharpening: i32, // 0=default, 1=off, 2..=11 -> 0.1..=1.0
    pub texture_detail: i32,         // 0=default (full), 1=1 level down, 2=2 levels down
    pub texture_distance: i32,       // 0=default, 1=0.25, 2=0.5, 3=0.75, 4=1, 5=1.5, 6=2, 7=4
    pub object_detail_distance: i32, // 0=default, 1=0.25, 2=0.5, 3=0.75, 4=1, 5=1.5, 6=2, 7=4
    pub heat_haze: i32,              // 0=default (on), 1=off, 2=on
    pub frame_rate: i32,             // 0=default, 1=30, 2=40, 3=60
    pub neural_rendering: i32,       // 0=default, 1=off, 2=on
    pub neural_rendering_scale: i32, // 0=default, 1=100%, 2=75%, 3=50%, 4=25%

    // launcher_env.ini (passed as env vars to larp.exe)
    pub roomstep: bool,
    pub veh_tilt_pct: i32, // 0..=100 -> 0.00..=1.00
    pub cpu_cores: i32,
    pub cpu_workers: i32,
    pub defer_lists: i32,  // 0=on (1), 1=off (0), 2=auto
    pub mip_bias: i32,     // 0=auto-soft, 1=auto, 2=-1.0, 3=-1.5, 4=-2.0, 5=off
    pub dlss_preset: i32,  // 0=M (default), 1=K, 2=L
    pub rr_preset: i32,    // 0=Auto, 1=E, 2=F
    pub ram_trim: i32,     // 0=auto, 1=always, 2=off
    pub level_recenter: bool,
    pub pitched_yaw: bool,
    pub osr_cabin: bool,
    pub pose_export: bool, // LARP_VR_POSE_EXPORT=1
    pub skip_intro: bool,  // -- -skipToIIS
    pub nonlinear_center_index: i32,
    pub nonlinear_outer: i32, // 0=Mild (3/4), 1=Strong (1/2), 2=Extreme (1/4) -> LARP_MR_OUTER
    pub nonlinear_grid: i32,  // 0=Columns (X only), 1=2D Grid (9-tile) -> LARP_MR_COLUMNS
    pub nonlinear_gaze: bool, // LARP_MR_GAZE=1
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            install_dir: detect_install_dir(),
            game_dir: String::new(),
            installed_version: String::new(),
            display_mode: 0,
            stereo_mode: 5,
            reconstruction_framework: 0,
            framegen: FrameGeneration::default(),
            alternate: AlternateAer::default(),
            native_rate: 1,
            native_dlss: false,
            fps_lock: 1,
            vfov: 80,
            sharpness_pct: 40,
            handling: HANDLING.map(|(_, default, _)| default),
            skeletal_ik: 1,
            motion_controls: true,
            foveated_dlss_pct: 0,
            foveal_scale_index: 0,
            foveated_gi: false,
            nonlinear_gi: false,
            clarity_lod: false,
            clarity_history: false,
            clarity_periphery: false,
            cheeky_periph_dlaa: false,
            vrs_mode: 0,
            adaptive_lod: 2,
            afw_near: 0,
            afw_near_veh: true,
            hybrid_reflect: 0,
            dlss_nr_mode: 0,
            dlss_nr_style: 2,
            rt_mode: 1,
            hair_sync: false,
            rt_per_eye: false,
            console_profile: 0,
            perf_overlay: 1,
            ipd_mm: 63.0,
            world_scale: 1.0,
            vr_resolution: "3072x2848".to_string(),
            flat_resolution: "2560x1440".to_string(),
            upscaler: 1,
            upscaler_mode: 4,
            upscaler_sharpening: 0,
            texture_detail: 0,
            texture_distance: 0,
            object_detail_distance: 0,
            heat_haze: 0,
            frame_rate: 3,
            neural_rendering: 0,
            neural_rendering_scale: 0,
            roomstep: true,
            veh_tilt_pct: 100,
            cpu_cores: 0,
            cpu_workers: 0,
            defer_lists: 0,
            mip_bias: 0,
            dlss_preset: 0,
            rr_preset: 0,
            ram_trim: 0,
            level_recenter: false,
            pitched_yaw: false,
            osr_cabin: false,
            pose_export: false,
            skip_intro: true,
            nonlinear_center_index: 0,
            nonlinear_outer: 0,
            nonlinear_grid: 0,
            nonlinear_gaze: false,
        }
    }
}

pub fn local_app_data_larp() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("larp")
}

pub fn detect_install_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        return dir.to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn normalize_game_dir(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"').trim_end_matches(['\\', '/']);
    let mut p = PathBuf::from(trimmed);
    if p.file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case(GAME_EXE))
    {
        if let Some(parent) = p.parent() {
            p = parent.to_path_buf();
        }
    }
    if !p.join(GAME_EXE).is_file() && p.join("Game").join(GAME_EXE).is_file() {
        p = p.join("Game");
    }
    p
}

pub fn game_dir_valid(dir: &str) -> bool {
    if dir.trim().is_empty() {
        return false;
    }
    normalize_game_dir(dir).join(GAME_EXE).is_file()
}

// Resolve a relative override before the child changes its working directory.
pub fn data_dir() -> PathBuf {
    std::env::var_os("LARP_DATA_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .map(|dir| std::path::absolute(&dir).unwrap_or(dir))
        .unwrap_or_else(|| local_app_data_larp().join("data"))
}

pub fn find_settings_ini() -> PathBuf {
    let data_dir = data_dir();
    if let Ok(entries) = fs::read_dir(&data_dir) {
        for entry in entries.flatten() {
            let candidate = entry.path().join("settings.ini");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    data_dir.join("7952987A").join("settings.ini")
}

fn parse_ini_map(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') || s.starts_with(';') || s.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = s.split_once('=') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    map
}

/// Updates key=value pairs in an INI file while preserving all comments, sections, and unknown keys.
fn update_ini_preserving(path: &Path, section_if_new: Option<&str>, updates: &[(&str, String)]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut pending: HashMap<String, (&str, &str)> = updates
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), (*k, v.as_str())))
        .collect();

    let mut out_lines: Vec<String> = Vec::new();
    for line in existing.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && !trimmed.starts_with(';')
            && !trimmed.starts_with('[')
            && let Some((k, _)) = trimmed.split_once('=')
        {
            let lower = k.trim().to_ascii_lowercase();
            if let Some((orig_k, val)) = pending.remove(&lower) {
                out_lines.push(format!("{orig_k} = {val}"));
                continue;
            }
        }
        out_lines.push(line.to_string());
    }

    if !pending.is_empty() {
        if existing.trim().is_empty() {
            if let Some(sec) = section_if_new {
                out_lines.push(format!("[{sec}]"));
            }
        }
        for (k, v) in updates {
            if pending.contains_key(&k.to_ascii_lowercase()) {
                out_lines.push(format!("{k} = {v}"));
            }
        }
    }

    let mut content = out_lines.join("\r\n");
    if !content.ends_with("\r\n") {
        content.push_str("\r\n");
    }
    fs::write(path, content).with_context(|| format!("write {}", path.display()))
}

pub const VR_RESOLUTIONS: [&str; 18] = [
    "default",
    "1440x1080",
    "1600x1200",
    "1920x1776",
    "2304x2144",
    "2688x2496",
    "2880x2672",
    "3072x2848",
    "3264x3024",
    "3456x3200",
    "3648x3376",
    "3840x3552",
    "4224x3904",
    "4608x4256",
    "4992x4608",
    "5376x4960",
    "5760x5312",
    "auto",
];

// "default" is shared with flatscreen. Only a VR-specific preset in the
// game's settings can supersede the launcher's last VR selection.
fn picture_vr_index(picture: Option<&str>) -> Option<usize> {
    let value = picture?.trim();
    VR_RESOLUTIONS.iter().position(|r| r.eq_ignore_ascii_case(value)).filter(|&idx| idx != 0)
}

fn resolution_on_save(previous: &str, selected: i32, picture: Option<&str>) -> usize {
    let index = |s: &str| VR_RESOLUTIONS.iter().position(|r| r.eq_ignore_ascii_case(s.trim()));
    let old = index(previous).unwrap_or_else(|| index("3072x2848").unwrap());
    let selected = usize::try_from(selected).ok().filter(|&i| i < VR_RESOLUTIONS.len()).unwrap_or(old);
    if selected != old { return selected; }
    picture_vr_index(picture).unwrap_or(selected)
}

pub fn sync_vr_resolution(previous: &str, selected: i32) -> usize {
    let pic = parse_ini_map(&find_settings_ini());
    resolution_on_save(previous, selected, pic.get("resolution").map(String::as_str))
}

pub const FLAT_RESOLUTIONS: [&str; 7] = [
    "default",
    "1280x720",
    "1920x1080",
    "2560x1440",
    "3440x1440",
    "3840x2160",
    "5120x1440",
];

const UPSCALERS: [&str; 4] = ["default", "dlss", "fsr", "off"];
const UPSCALER_MODES: [&str; 7] = [
    "default",
    "native",
    "ultra quality",
    "quality",
    "balanced",
    "performance",
    "ultra performance",
];
const FRAME_RATES: [&str; 4] = ["default", "30", "40", "60"];
const NEURAL_RENDERING: [&str; 3] = ["default", "off", "on"];
const NEURAL_RENDERING_SCALES: [&str; 5] = ["default", "100%", "75%", "50%", "25%"];
const TEXTURE_DETAILS: [&str; 3] = ["default", "1 level down", "2 levels down"];
const TEXTURE_DISTANCES: [&str; 8] = ["default", "0.25", "0.5", "0.75", "1", "1.5", "2", "4"];
const UPSCALER_SHARPENINGS: [&str; 12] = [
    "default", "off", "0.1", "0.2", "0.3", "0.4", "0.5", "0.6", "0.7", "0.8", "0.9", "1",
];
const HEAT_HAZES: [&str; 3] = ["default", "off", "on"];

/// VR-tuned adaptation of the PS5 Pro quality preset (from larp-more-better).
/// Keeps crisp textures, surface detail, water, hair, and shadows while skipping
/// heavy dual-eye VR GPU killers (Ray Reconstruction, ultra BVH, RT dynamic/LOD
/// shadows, unclamped full-res volumetrics, and tree tessellation) and turning
/// motion blur off for VR comfort.
const PS5_PRO_VR_PRESET: &[(&str, &str)] = &[
    // Comfort & stability
    ("motion_blur", "off"),
    ("async_compute_enabled", "off"),
    ("tree_tessellation_enabled", "off"),
    // Textures & streaming (high VR clarity, negligible GPU cost)
    ("texture_quality", "high"),
    ("ped_max_texture_quality", "high"),
    ("ped_prop_max_texture_quality", "high"),
    ("vehicle_max_texture_quality", "ultra"),
    ("vehicle_hd_count", "2"),
    ("weapon_max_texture_quality", "high"),
    ("decoration_resolution_shift", "0"),
    ("texture_streaming_quality", "medium"),
    ("timecycle_quality", "medium"),
    // World & surface detail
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
    // Water
    ("water_quality", "high"),
    ("water_lighting_quality", "high"),
    ("water_simulation_quality", "high"),
    ("water_surface_wave_sim_quality", "high"),
    // Volumetrics & shadows (kept VR-friendly; heavy RT/BVH/unclamped volumetrics left untouched)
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

fn reconstruction_from(vr: &HashMap<String, String>, previous: i32) -> i32 {
    vr.get("reconstruction_framework")
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|&v| matches!(v, 0 | 1))
        .unwrap_or(previous)
}

// The separate nonlinear executable shares vr_settings.ini with the main
// renderer. Keep unsupported options in the launcher while that EXE runs.
fn regular_preferences(app: &Path) -> HashMap<String, String> {
    let mut vr = parse_ini_map(&app.join("vr_settings.ini"));
    let env = parse_ini_map(&app.join("launcher_env.ini"));
    // F10 may have already changed stereo_mode while Native's forced RT value
    // is still present. Keep the parked preference until the next launcher save.
    if env.get("native_rt_parked").is_some_and(|s| s == "1")
        && let Some(value) = env.get("rt_per_eye")
    {
        vr.insert("rt_per_eye".into(), value.clone());
    }
    if env.get("regular_preferences_parked").is_some_and(|s| s == "1") {
        // Only the regular renderer understands Off and Idle Right Stick.
        if let Some(value) = env.get("dpad_mod").filter(|v| matches!(v.as_str(), "3" | "4")) {
            vr.insert("dpad_mod".into(), value.clone());
        }
        for key in ["rt_per_eye", "reconstruction_framework", "framegen_backend",
                    "framegen_multiplier", "ofa_resolution", "alternate_output",
                    "alternate_hybrid", "alternate_dlss", "alternate_resolution", "native_rate", "native_dlss", "aer_motion_recovery", "aer_cabin_sr"] {
            if let Some(value) = env.get(key) {
                vr.insert(key.into(), value.clone());
            }
        }
    }
    vr
}

fn vr_flag(vr: &HashMap<String, String>, key: &str, previous: bool) -> bool {
    match vr.get(key).map(String::as_str) {
        Some("0") => false,
        Some("1") => true,
        _ => previous,
    }
}

impl LauncherConfig {
    pub fn nonlinear_center_pct(&self) -> i32 {
        NONLINEAR_CENTER_SCALES.get(self.nonlinear_center_index as usize).copied().unwrap_or(100)
    }

    /// The launcher may stay open while F10 saves a change for the next run.
    pub fn sync_rt_preference(&mut self, selected: bool) {
        self.rt_per_eye = if selected == self.rt_per_eye {
            vr_flag(&regular_preferences(&local_app_data_larp()), "rt_per_eye", selected)
        } else { selected };
    }

    // Both renderers write the same key, including while the launcher is open.
    pub fn refresh_handling(&self, mut selected: [i32; HANDLING.len()]) -> [i32; HANDLING.len()] {
        let live = handling_values(&parse_ini_map(&local_app_data_larp().join("vr_settings.ini")));
        for (i, value) in selected.iter_mut().enumerate() {
            if *value == self.handling[i] {
                *value = live[i];
            }
        }
        selected
    }

    pub fn sync_hair_preference(&mut self, selected: bool) {
        self.hair_sync = if selected == self.hair_sync {
            let vr = parse_ini_map(&local_app_data_larp().join("vr_settings.ini"));
            vr_flag(&vr, "hair_sync", selected)
        } else {
            selected
        };
    }

    fn read_native_output(&mut self, vr: &HashMap<String, String>) {
        self.native_rate = vr.get("native_rate").and_then(|v| v.parse().ok())
            .filter(|v| (1..=4).contains(v)).unwrap_or(self.native_rate);
        self.native_dlss = self.native_rate > 1 && vr_flag(vr, "native_dlss", false);
    }

    pub fn native_output_index(&self) -> i32 {
        self.native_rate - 1 + if self.native_dlss { 3 } else { 0 }
    }

    /// The output dropdown chooses both rate and backend. Keep the pair
    /// saved by F10 when the launcher selection has not changed.
    pub fn sync_native_output(&mut self, index: i32) {
        if index == self.native_output_index() {
            self.read_native_output(&regular_preferences(&local_app_data_larp()));
        } else {
            self.native_dlss = matches!(index, 4..=6);
            self.native_rate = match index {
                1..=3 => index + 1,
                4..=6 => index - 2,
                _ => 1,
            };
        }
    }

    pub fn sync_vr_preferences(
        &mut self, stereo: i32, selected: i32,
        framegen: FrameGeneration, kestrel_lock: i32, alternate: AlternateAer,
    ) {
        let vr = regular_preferences(&local_app_data_larp());
        self.alternate.merge(&vr, alternate);
        let previous_mode = self.stereo_mode;
        self.stereo_mode = if stereo == self.stereo_mode {
            vr.get("stereo_mode")
                .and_then(|v| v.parse::<i32>().ok())
                .filter(|v| (0..=ALTERNATE_AER_ID).contains(v) || *v == NATIVE_STEREO)
                .map(stereo_index)
                .map(|mode| {
                    if mode == 5 && parse_ini_map(&local_app_data_larp().join("launcher_env.ini"))
                        .get("nonlinear_renderer").is_some_and(|v| v == "1") { 8 } else { mode }
                })
                .unwrap_or(stereo)
        } else {
            stereo.clamp(0, NATIVE_STEREO)
        };
        self.reconstruction_framework = if selected == self.reconstruction_framework {
            reconstruction_from(&vr, selected)
        } else {
            i32::from(selected == 1)
        };
        // Backend and multiplier are a pair. Keep the externally saved pair
        // only if the corresponding AER controls were untouched.
        let saved = FrameGeneration::from_ini(&vr, self.framegen);
        let mut next = framegen;
        if (next.backend, next.multiplier) == (self.framegen.backend, self.framegen.multiplier) {
            next.backend = saved.backend;
            next.multiplier = saved.multiplier;
        }
        if next.ofa_resolution == self.framegen.ofa_resolution {
            next.ofa_resolution = saved.ofa_resolution;
        }
        let changed = (next.backend, next.multiplier) != (self.framegen.backend, self.framegen.multiplier);
        self.framegen = next;
        let saved_lock = vr.get("fps_lock").and_then(|v| v.parse::<i32>().ok())
            .filter(|v| (0..=3).contains(v)).unwrap_or(self.fps_lock);
        self.fps_lock = match self.stereo_mode {
            5 if !changed && next.backend == 0 && saved_lock == 0 => 0,
            5 => next.multiplier - 1,
            8 if previous_mode != 8 => parse_ini_map(&local_app_data_larp().join("launcher_env.ini"))
                .get("nonlinear_lock").and_then(|v| v.parse::<i32>().ok()).unwrap_or(1).clamp(0, 2),
            7 | 8 if kestrel_lock == self.fps_lock.clamp(1, 2) && saved_lock == 0 => 0,
            7 | 8 => kestrel_lock.clamp(1, 2),
            _ => saved_lock,
        };
    }

    pub fn load() -> Self {
        let mut cfg = Self::default();
        let app_dir = local_app_data_larp();

        // Game dir: local > Game subfolder > global
        for candidate in [
            cfg.install_dir.join("Game"),
            cfg.install_dir.clone(),
        ] {
            if candidate.join(GAME_EXE).is_file() {
                cfg.game_dir = candidate.to_string_lossy().into_owned();
                break;
            }
        }
        if cfg.game_dir.is_empty() {
            for txt in [
                cfg.install_dir.join("game_path.txt"),
                app_dir.join("game_path.txt"),
            ] {
                if let Ok(raw) = fs::read_to_string(&txt) {
                    let norm = normalize_game_dir(&raw);
                    if norm.join(GAME_EXE).is_file() {
                        cfg.game_dir = norm.to_string_lossy().into_owned();
                        break;
                    }
                }
            }
        }

        // Installed version marker
        if let Ok(ver) = fs::read_to_string(cfg.install_dir.join("larp-vr-version.txt")) {
            cfg.installed_version = ver.trim().to_string();
        } else if cfg.install_dir.join("larp.exe").is_file() {
            cfg.installed_version = "Installed (untracked)".to_string();
        }

        // vr_settings.ini
        let vr = regular_preferences(&app_dir);
        let get_i32 = |m: &HashMap<String, String>, k: &str, d: i32| {
            m.get(k).and_then(|v| v.parse::<i32>().ok()).unwrap_or(d)
        };
        let get_f32 = |m: &HashMap<String, String>, k: &str, d: f32| {
            m.get(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(d)
        };
        cfg.display_mode = get_i32(&vr, "display_mode", cfg.display_mode).clamp(0, 4);
        cfg.stereo_mode = stereo_index(get_i32(&vr, "stereo_mode", cfg.stereo_mode));
        cfg.reconstruction_framework = reconstruction_from(&vr, cfg.reconstruction_framework);
        cfg.framegen = FrameGeneration::from_ini(&vr, cfg.framegen);
        cfg.alternate = AlternateAer::from_ini(&vr, cfg.alternate);
        cfg.read_native_output(&vr);
        cfg.fps_lock = get_i32(&vr, "fps_lock", cfg.fps_lock).clamp(0, 3);
        cfg.vfov = get_i32(&vr, "vfov", cfg.vfov).clamp(60, 120);
        cfg.sharpness_pct = (get_f32(&vr, "sharpness", cfg.sharpness_pct as f32 / 100.0) * 100.0)
            .round()
            .clamp(0.0, 100.0) as i32;
        cfg.handling = handling_values(&vr);
        cfg.skeletal_ik = get_i32(&vr, "skeletal_ik", cfg.skeletal_ik).clamp(0, 2);
        cfg.motion_controls = get_i32(&vr, "motion_controls", 1) != 0;
        let raw_fov_pct = get_i32(&vr, "foveated_dlss_pct", 100);
        cfg.foveated_dlss_pct = if raw_fov_pct >= 100 || raw_fov_pct < 20 {
            0
        } else {
            raw_fov_pct.clamp(20, 95)
        };
        let scale = get_i32(&vr, "foveal_scale", 0);
        cfg.foveal_scale_index = FOVEAL_SCALES.iter().position(|&n| n == scale).unwrap_or(0) as i32;
        cfg.foveated_gi = get_i32(&vr, "foveated_gi", 0) != 0;
        cfg.nonlinear_gi = get_i32(&vr, "nonlinear_gi", 0) != 0;
        cfg.clarity_lod = get_i32(&vr, "clarity_lod", 0) != 0;
        cfg.clarity_history = get_i32(&vr, "clarity_history", 0) != 0;
        cfg.clarity_periphery = get_i32(&vr, "clarity_periphery", 0) != 0;
        cfg.cheeky_periph_dlaa = get_i32(&vr, "cheeky_periph_dlaa", 0) != 0;
        cfg.vrs_mode = get_i32(&vr, "vrs_mode", cfg.vrs_mode).clamp(0, 3);
        cfg.adaptive_lod = get_i32(&vr, "adaptive_lod", cfg.adaptive_lod).clamp(0, 2);
        cfg.afw_near = get_i32(&vr, "afw_near", cfg.afw_near).clamp(0, 5);
        cfg.afw_near_veh = get_i32(&vr, "afw_near_veh", 0) != 0;
        cfg.hybrid_reflect = get_i32(&vr, "hybrid_reflect", 0).clamp(0, 2);
        cfg.dlss_nr_mode = get_i32(&vr, "dlss_nr_mode", cfg.dlss_nr_mode).clamp(0, 3);
        cfg.dlss_nr_style = get_i32(&vr, "dlss_nr_style", cfg.dlss_nr_style).clamp(0, 2);
        cfg.rt_mode = get_i32(&vr, "rt_mode", cfg.rt_mode).clamp(0, 3);
        cfg.hair_sync = vr_flag(&vr, "hair_sync", false);
        cfg.rt_per_eye = vr_flag(&vr, "rt_per_eye", cfg.rt_per_eye);
        cfg.console_profile = get_i32(&vr, "console_profile", cfg.console_profile).clamp(0, 2);
        cfg.perf_overlay = get_i32(&vr, "perf_overlay", cfg.perf_overlay).clamp(0, 2);
        cfg.ipd_mm = get_f32(&vr, "ipd_mm", cfg.ipd_mm).clamp(50.0, 78.0);
        cfg.world_scale = get_f32(&vr, "world_scale", cfg.world_scale).clamp(0.5, 2.0);

        // data/*/settings.ini
        let pic = parse_ini_map(&find_settings_ini());
        if let Some(res) = pic.get("resolution") {
            if VR_RESOLUTIONS.iter().any(|r| r.eq_ignore_ascii_case(res)) {
                cfg.vr_resolution = res.clone();
            } else if FLAT_RESOLUTIONS.iter().any(|r| r.eq_ignore_ascii_case(res)) {
                cfg.flat_resolution = res.clone();
            }
        }
        if let Some(u) = pic.get("upscaler") {
            if let Some(idx) = UPSCALERS.iter().position(|x| x.eq_ignore_ascii_case(u)) {
                cfg.upscaler = idx as i32;
            }
        }
        if let Some(um) = pic.get("upscaler_mode") {
            if let Some(idx) = UPSCALER_MODES.iter().position(|x| x.eq_ignore_ascii_case(um)) {
                cfg.upscaler_mode = idx as i32;
            }
        }
        if let Some(us) = pic.get("upscaler_sharpening") {
            if let Some(idx) = UPSCALER_SHARPENINGS.iter().position(|x| x.eq_ignore_ascii_case(us.trim())) {
                cfg.upscaler_sharpening = idx as i32;
            }
        }
        if let Some(td) = pic.get("texture_detail") {
            cfg.texture_detail = if td.eq_ignore_ascii_case("1 level down") || td.trim() == "1" {
                1
            } else if td.eq_ignore_ascii_case("2 levels down") || td.trim() == "2" {
                2
            } else {
                0
            };
        }
        if let Some(tdist) = pic.get("texture_distance_all") {
            let t = tdist.trim();
            if let Some(idx) = TEXTURE_DISTANCES.iter().position(|x| x.eq_ignore_ascii_case(t)) {
                cfg.texture_distance = idx as i32;
            }
        }
        if let Some(odist) = pic.get("object_detail_distance") {
            let o = odist.trim();
            if let Some(idx) = TEXTURE_DISTANCES.iter().position(|x| x.eq_ignore_ascii_case(o)) {
                cfg.object_detail_distance = idx as i32;
            }
        }
        if let Some(hh) = pic.get("heat_haze") {
            let h = hh.trim();
            if let Some(idx) = HEAT_HAZES.iter().position(|x| x.eq_ignore_ascii_case(h)) {
                cfg.heat_haze = idx as i32;
            }
        }
        if let Some(fr) = pic.get("frame_rate") {
            if let Some(idx) = FRAME_RATES.iter().position(|x| x.eq_ignore_ascii_case(fr)) {
                cfg.frame_rate = idx as i32;
            }
        }
        if let Some(nr) = pic.get("neural_rendering") {
            if let Some(idx) = NEURAL_RENDERING.iter().position(|x| x.eq_ignore_ascii_case(nr)) {
                cfg.neural_rendering = idx as i32;
            }
        }
        if let Some(nrs) = pic.get("neural_rendering_scale") {
            if let Some(idx) = NEURAL_RENDERING_SCALES
                .iter()
                .position(|x| x.eq_ignore_ascii_case(nrs))
            {
                cfg.neural_rendering_scale = idx as i32;
            }
        }

        // launcher_env.ini
        let env = parse_ini_map(&app_dir.join("launcher_env.ini"));
        if picture_vr_index(pic.get("resolution").map(String::as_str)).is_none()
            && let Some(v) = env.get("vr_resolution")
            && !v.trim().is_empty()
        {
            cfg.vr_resolution = v.clone();
        }
        if let Some(v) = env.get("flat_resolution")
            && !v.trim().is_empty()
        {
            cfg.flat_resolution = v.clone();
        }
        if cfg.console_profile == 0 && get_i32(&env, "graphics_preset", 0) == 1 {
            cfg.console_profile = 2;
        }
        if cfg.stereo_mode == 5 && get_i32(&env, "nonlinear_renderer", 0) == 1 {
            cfg.stereo_mode = 8;
        }
        cfg.roomstep = get_i32(&env, "roomstep", 1) != 0;
        cfg.veh_tilt_pct = get_i32(&env, "veh_tilt_pct", 100).clamp(0, 100);
        // Keep the existing INI numbering. For core placement, zero (legacy)
        // and one both map to the first, default entry. Workers retain Auto at zero.
        cfg.cpu_cores = i32::from(get_i32(&env, "cpu_cores", 0) == 2);
        cfg.cpu_workers = match get_i32(&env, "cpu_workers", 0) {
            n @ 1..=4 => n,
            _ => 0,
        };
        cfg.defer_lists = get_i32(&env, "defer_lists", 0).clamp(0, 2);
        cfg.mip_bias = get_i32(&env, "mip_bias", 0).clamp(0, 5);
        cfg.dlss_preset = get_i32(&env, "dlss_preset", 0).clamp(0, 2);
        cfg.rr_preset = get_i32(&env, "rr_preset", 0).clamp(0, 2);
        cfg.ram_trim = get_i32(&env, "ram_trim", 0).clamp(0, 2);
        cfg.level_recenter = get_i32(&env, "level_recenter", 0) == 1;
        cfg.pitched_yaw = get_i32(&env, "pitched_yaw", 0) == 1;
        cfg.osr_cabin = get_i32(&env, "osr_cabin", 0) == 1;
        cfg.pose_export = get_i32(&env, "pose_export", 0) != 0;
        cfg.skip_intro = get_i32(&env, "skip_intro", 1) != 0;
        if cfg.stereo_mode == 8 {
            cfg.fps_lock = get_i32(&env, "nonlinear_lock", 1).clamp(0, 2);
        }
        let center = get_i32(&env, "nonlinear_center_pct", 100);
        cfg.nonlinear_center_index = NONLINEAR_CENTER_SCALES.iter()
            .position(|&pct| pct == center).unwrap_or(0) as i32;
        cfg.nonlinear_outer = get_i32(&env, "nonlinear_outer", 0).clamp(0, 2);
        cfg.nonlinear_grid = get_i32(&env, "nonlinear_grid", 0).clamp(0, 1);
        cfg.nonlinear_gaze = get_i32(&env, "nonlinear_gaze", 0) != 0;

        cfg
    }

    pub fn save(&self) -> Result<()> {
        self.save_for_mode(true)
    }

    pub fn save_for_mode(&self, vr_mode: bool) -> Result<()> {
        let app_dir = local_app_data_larp();
        fs::create_dir_all(&app_dir)?;

        if !self.game_dir.trim().is_empty() {
            let norm = normalize_game_dir(&self.game_dir);
            let s = norm.to_string_lossy().into_owned();
            let _ = fs::write(self.install_dir.join("game_path.txt"), format!("{s}\r\n"));
            let _ = fs::write(app_dir.join("game_path.txt"), format!("{s}\r\n"));
        }

        let nonlinear = self.stereo_mode == 8;
        let native = self.stereo_mode == NATIVE_STEREO;
        let env_path = app_dir.join("launcher_env.ini");
        let prev_env = parse_ini_map(&env_path);
        // The legacy Nonlinear F10 writer can drop unknown VR keys. Restore
        // them before clearing the parked flag, even when returning via AFW.
        // Read the latest F10 settings before either executable writes the shared file.
        let regular = regular_preferences(&app_dir);
        let saved_flag = |key: &str| i32::from(regular.get(key).is_some_and(|s| s == "1")).to_string();
        let dpad = regular.get("dpad_mod").cloned().unwrap_or_default();
        let restore_alternate = !nonlinear
            && prev_env.get("regular_preferences_parked").is_some_and(|v| v == "1");
        let active_fg = if nonlinear { FrameGeneration::default() } else { self.framegen };
        let vr_path = app_dir.join("vr_settings.ini");
        let prev_profile = parse_ini_map(&vr_path)
            .get("console_profile")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);

        let prev_legacy = prev_env
            .get("graphics_preset")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        let was_ps5_pro = prev_profile == 2 || prev_legacy == 1;

        // Keep a per-game-profile snapshot before marking the PS5 preset active.
        // Repeated launches must never replace the snapshot with the preset itself.
        let settings = find_settings_ini();
        let snapshot = settings.with_file_name("larp-vr-before-ps5.ini");
        let saved = parse_ini_map(&snapshot);
        let active = saved.get("active").is_some_and(|v| v == "1");
        if self.console_profile == 2 && !was_ps5_pro && !active {
            let current = parse_ini_map(&settings);
            let mut values = vec![("active", "1".to_owned())];
            for &(key, _) in PS5_PRO_VR_PRESET {
                values.push((key, current.get(key).cloned().unwrap_or_else(|| "default".into())));
            }
            update_ini_preserving(&snapshot, None, &values)?;
        }

        let mut vr_updates = vec![
                ("display_mode", self.display_mode.clamp(0, 4).to_string()),
                ("stereo_mode", stereo_id(self.stereo_mode).to_string()),
                ("reconstruction_framework", (if nonlinear { 0 } else { self.reconstruction_framework }).to_string()),
                ("framegen_backend", active_fg.backend.to_string()),
                ("framegen_multiplier", active_fg.multiplier.to_string()),
                ("ofa_resolution", active_fg.ofa_resolution.to_string()),
                ("fps_lock", self.fps_lock.to_string()),
                ("vfov", self.vfov.to_string()),
                ("sharpness", format!("{:.2}", self.sharpness_pct as f32 / 100.0)),
                ("skeletal_ik", self.skeletal_ik.to_string()),
                ("motion_controls", if self.motion_controls { "1" } else { "0" }.to_string()),
                (
                    "foveated_dlss_pct",
                    if self.foveated_dlss_pct < 20 {
                        "100".to_string()
                    } else {
                        self.foveated_dlss_pct.clamp(20, 95).to_string()
                    },
                ),
                ("foveal_scale", FOVEAL_SCALES.get(self.foveal_scale_index as usize).unwrap_or(&0).to_string()),
                ("foveated_gi", i32::from(self.foveated_gi).to_string()),
                ("nonlinear_gi", i32::from(self.nonlinear_gi).to_string()),
                ("clarity_lod", i32::from(self.clarity_lod).to_string()),
                ("clarity_history", i32::from(self.clarity_history).to_string()),
                ("clarity_periphery", i32::from(self.clarity_periphery).to_string()),
                ("cheeky_periph_dlaa", i32::from(self.cheeky_periph_dlaa).to_string()),
                ("vrs_mode", self.vrs_mode.to_string()),
                ("adaptive_lod", self.adaptive_lod.to_string()),
                ("afw_near", self.afw_near.clamp(0, 5).to_string()),
                ("afw_near_veh", i32::from(self.afw_near_veh).to_string()),
                ("hybrid_reflect", self.hybrid_reflect.clamp(0, 2).to_string()),
                ("dlss_nr_mode", self.dlss_nr_mode.to_string()),
                ("dlss_nr_style", self.dlss_nr_style.to_string()),
                ("rt_mode", self.rt_mode.to_string()),
                ("hair_sync", i32::from(self.hair_sync).to_string()),
                ("rt_per_eye", i32::from(native || (!nonlinear && self.rt_per_eye)).to_string()),
                ("console_profile", self.console_profile.to_string()),
                ("perf_overlay", self.perf_overlay.to_string()),
                ("ipd_mm", format!("{:.1}", self.ipd_mm)),
                ("world_scale", format!("{:.2}", self.world_scale)),
        ];
        for ((key, _, max), value) in HANDLING.into_iter().zip(self.handling) {
            vr_updates.push((key, value.clamp(0, max).to_string()));
        }
        if restore_alternate && matches!(dpad.as_str(), "3" | "4") { vr_updates.push(("dpad_mod", dpad.clone())); }
        if restore_alternate {
            vr_updates.extend([
                ("aer_motion_recovery", saved_flag("aer_motion_recovery")),
                ("aer_cabin_sr", saved_flag("aer_cabin_sr")),
            ]);
        }
        if self.stereo_mode == ALTERNATE_AER_INDEX || restore_alternate {
            vr_updates.extend([
                ("alternate_output", self.alternate.output.to_string()),
                ("alternate_hybrid", "1".into()), // Older players only support guided Hybrid here.
                ("alternate_dlss", i32::from(!self.alternate.hybrid).to_string()),
            ]);
        }
        if native || restore_alternate {
            vr_updates.push(("native_rate", self.native_rate.clamp(1, 4).to_string()));
            vr_updates.push(("native_dlss", i32::from(self.native_dlss).to_string()));
        }
        if native || self.stereo_mode == ALTERNATE_AER_INDEX || restore_alternate {
            vr_updates.push(("alternate_resolution", self.alternate.resolution.to_string()));
        }
        update_ini_preserving(&vr_path, None, &vr_updates)?;

        let upscaler = UPSCALERS
            .get(self.upscaler as usize)
            .copied()
            .unwrap_or("dlss")
            .to_string();
        let upscaler_mode = UPSCALER_MODES
            .get(self.upscaler_mode as usize)
            .copied()
            .unwrap_or("balanced")
            .to_string();
        let upscaler_sharpening = UPSCALER_SHARPENINGS
            .get(self.upscaler_sharpening as usize)
            .copied()
            .unwrap_or("default")
            .to_string();
        let frame_rate = FRAME_RATES
            .get(self.frame_rate as usize)
            .copied()
            .unwrap_or("60")
            .to_string();
        let active_res = if vr_mode {
            &self.vr_resolution
        } else {
            &self.flat_resolution
        };
        let res = if active_res.trim().is_empty() {
            "default".to_string()
        } else {
            active_res.trim().to_string()
        };

        let nr = NEURAL_RENDERING
            .get(self.neural_rendering as usize)
            .copied()
            .unwrap_or("default")
            .to_string();
        let nr_scale = NEURAL_RENDERING_SCALES
            .get(self.neural_rendering_scale as usize)
            .copied()
            .unwrap_or("default")
            .to_string();
        let tex_detail = TEXTURE_DETAILS
            .get(self.texture_detail as usize)
            .copied()
            .unwrap_or("default")
            .to_string();
        let tex_distance = TEXTURE_DISTANCES
            .get(self.texture_distance as usize)
            .copied()
            .unwrap_or("default")
            .to_string();
        let obj_distance = TEXTURE_DISTANCES
            .get(self.object_detail_distance as usize)
            .copied()
            .unwrap_or("default")
            .to_string();
        let heat_haze = HEAT_HAZES
            .get(self.heat_haze as usize)
            .copied()
            .unwrap_or("default")
            .to_string();

        let mut pic_updates: Vec<(&str, String)> = vec![
            ("resolution", res),
            ("upscaler", upscaler),
            ("upscaler_mode", upscaler_mode),
            ("upscaler_sharpening", upscaler_sharpening),
            ("texture_detail", tex_detail),
            ("texture_distance_all", tex_distance),
            ("object_detail_distance", obj_distance),
            ("heat_haze", heat_haze),
            ("frame_rate", frame_rate),
            ("neural_rendering", nr),
            ("neural_rendering_scale", nr_scale),
        ];
        if self.console_profile == 2 {
            for &(k, v) in PS5_PRO_VR_PRESET {
                pic_updates.push((k, v.to_string()));
            }
        } else if was_ps5_pro || active {
            let current = parse_ini_map(&settings);
            for &(key, preset) in PS5_PRO_VR_PRESET {
                // Keep later manual edits. Older installs have no snapshot.
                if current.get(key).is_some_and(|v| v.eq_ignore_ascii_case(preset)) {
                    let prior = saved.get(key).filter(|_| active).map(String::as_str);
                    pic_updates.push((key, prior.unwrap_or("default").to_owned()));
                }
            }
        }

        update_ini_preserving(&settings, Some("picture"), &pic_updates)?;
        if self.console_profile != 2 && active {
            update_ini_preserving(&snapshot, None, &[("active", "0".into())])?;
        }

        update_ini_preserving(
            &env_path,
            None,
            &[
                ("vr_resolution", self.vr_resolution.trim().to_string()),
                ("flat_resolution", self.flat_resolution.trim().to_string()),
                ("graphics_preset", "0".to_string()),
                ("regular_preferences_parked", i32::from(nonlinear).to_string()),
                ("native_rt_parked", i32::from(native).to_string()),
                ("native_rate", self.native_rate.clamp(1, 4).to_string()),
                ("native_dlss", i32::from(self.native_dlss).to_string()),
                ("dpad_mod", dpad),
                ("aer_motion_recovery", saved_flag("aer_motion_recovery")),
                ("aer_cabin_sr", saved_flag("aer_cabin_sr")),
                ("rt_per_eye", i32::from(self.rt_per_eye).to_string()),
                ("reconstruction_framework", self.reconstruction_framework.to_string()),
                ("framegen_backend", self.framegen.backend.to_string()),
                ("framegen_multiplier", self.framegen.multiplier.to_string()),
                ("ofa_resolution", self.framegen.ofa_resolution.to_string()),
                ("alternate_output", self.alternate.output.to_string()),
                ("alternate_hybrid", "1".into()), // Older players only support guided Hybrid here.
                ("alternate_dlss", i32::from(!self.alternate.hybrid).to_string()),
                ("alternate_resolution", self.alternate.resolution.to_string()),
                ("nonlinear_lock", if self.stereo_mode == 8 { self.fps_lock.clamp(0, 2).to_string() }
                    else { prev_env.get("nonlinear_lock").cloned().unwrap_or_else(|| "1".into()) }),
                ("nonlinear_renderer", i32::from(self.stereo_mode == 8).to_string()),
                ("roomstep", if self.roomstep { "1" } else { "0" }.to_string()),
                ("veh_tilt_pct", self.veh_tilt_pct.to_string()),
                ("cpu_cores", (1 + self.cpu_cores).to_string()),
                ("cpu_workers", self.cpu_workers.to_string()),
                ("defer_lists", self.defer_lists.to_string()),
                ("mip_bias", self.mip_bias.to_string()),
                ("dlss_preset", self.dlss_preset.to_string()),
                ("rr_preset", self.rr_preset.to_string()),
                ("ram_trim", self.ram_trim.to_string()),
                ("level_recenter", i32::from(self.level_recenter).to_string()),
                ("pitched_yaw", i32::from(self.pitched_yaw).to_string()),
                ("osr_cabin", i32::from(self.osr_cabin).to_string()),
                ("pose_export", if self.pose_export { "1" } else { "0" }.to_string()),
                ("skip_intro", if self.skip_intro { "1" } else { "0" }.to_string()),
                ("nonlinear_center_pct", self.nonlinear_center_pct().to_string()),
                ("nonlinear_outer", self.nonlinear_outer.clamp(0, 2).to_string()),
                ("nonlinear_grid", self.nonlinear_grid.clamp(0, 1).to_string()),
                ("nonlinear_gaze", i32::from(self.nonlinear_gaze).to_string()),
            ],
        )?;

        Ok(())
    }

    pub fn has_larp_exe(&self) -> bool {
        self.install_dir.join("larp.exe").is_file()
    }

    pub fn has_puredark_afw(&self) -> bool {
        self.install_dir.join("PDAFWPlugin.dll").is_file()
    }

    pub fn has_kerosene(&self) -> bool {
        self.install_dir.join("xinput1_4.dll").is_file()
            && self.install_dir.join("mods").join("Kerosene.asi").is_file()
    }

    pub fn kerosene_version(&self) -> String {
        let p = self
            .install_dir
            .join("mods")
            .join("Kerosene")
            .join("kerosene-version.txt");
        std::fs::read_to_string(p)
            .unwrap_or_default()
            .trim()
            .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn isolated_preferences(label: &str) -> Option<(PathBuf, PathBuf)> {
        // Isolate both settings roots and the per-process environment.
        const CHILD: &str = "LARP_TEST_FG_PREFERENCES";
        if std::env::var_os(CHILD).is_none() {
            let root = std::env::temp_dir().join(format!("larp-vr-prefs-{label}-{}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, &root)
                .env("LOCALAPPDATA", &root).env_remove("LARP_DATA_DIR")
                .output().unwrap();
            fs::remove_dir_all(&root).unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return None;
        }

        let root = PathBuf::from(std::env::var_os(CHILD).unwrap());
        assert_eq!(local_app_data_larp(), root.join("larp"));
        assert!(find_settings_ini().starts_with(root.join("larp").join("data")));
        Some((root, local_app_data_larp().join("vr_settings.ini")))
    }

    #[test]
    fn cpu_preferences_survive_restart() {
        let Some((_root, _)) = isolated_preferences("cpu-options") else { return };
        let mut cfg = LauncherConfig::load();
        let choices = |cfg: &LauncherConfig| (cfg.cpu_cores, cfg.cpu_workers);
        assert_eq!(choices(&cfg), (0, 0));
        cfg.cpu_cores = 1;
        cfg.cpu_workers = 4;
        cfg.save_for_mode(true).unwrap();
        assert_eq!(choices(&LauncherConfig::load()), (1, 4));
        let path = local_app_data_larp().join("launcher_env.ini");
        let saved = parse_ini_map(&path);
        assert_eq!(saved["cpu_cores"], "2");
        update_ini_preserving(&path, None, &[
            ("cpu_cores", "0".into()), ("cpu_workers", "0".into()),
        ]).unwrap();
        assert_eq!(choices(&LauncherConfig::load()), (0, 0));
    }

    #[test]
    fn ps5_profile_restores_custom_values_and_keeps_independent_dlss_models() {
        let Some((root, _)) = isolated_preferences("ps5") else { return };
        let path = find_settings_ini();
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        assert_eq!(cfg.rr_preset, 0);
        for (mode, rr, texture) in [(5, 1, "low"), (8, 2, "medium"), (ALTERNATE_AER_INDEX, 0, "ultra")] {
            update_ini_preserving(&path, Some("picture"), &[
                ("texture_quality", texture.into()), ("unrelated", "keep".into())
            ]).unwrap();
            cfg.console_profile = 2;
            cfg.stereo_mode = mode;
            cfg.rr_preset = rr;
            cfg.dlss_preset = 1;
            cfg.save_for_mode(true).unwrap();
            let mut loaded = LauncherConfig::load();
            loaded.install_dir = cfg.install_dir.clone();
            loaded.game_dir.clear();
            assert_eq!((loaded.dlss_preset, loaded.rr_preset), (1, rr));
            loaded.save_for_mode(true).unwrap();
            assert_eq!(parse_ini_map(&path)["texture_quality"], "high");
            update_ini_preserving(&path, Some("picture"), &[("water_quality", "low".into())]).unwrap();
            loaded.console_profile = 1;
            loaded.save_for_mode(true).unwrap();
            let pic = parse_ini_map(&path);
            assert_eq!(pic["texture_quality"], texture);
            assert_eq!(pic["water_quality"], "low");
            assert_eq!(pic["motion_blur"], "default");
            assert_eq!(pic["unrelated"], "keep");
        }
    }

    #[test]
    fn handling_round_trips_and_merges_f10_changes() {
        let Some((root, path)) = isolated_preferences("handling") else { return };
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        assert_eq!(cfg.handling, [0,0,1,1,0,1,0,0,0,1,0]);
        for mode in [5, 8, ALTERNATE_AER_INDEX] {
            cfg.stereo_mode = mode;
            cfg.handling = HANDLING.map(|(_, _, max)| max);
            cfg.save_for_mode(true).unwrap();
            assert_eq!(LauncherConfig::load().handling, cfg.handling);
            update_ini_preserving(&path, None, &[("virtual_stock", "2".into()), ("weapon_recoil", "1".into())]).unwrap();
            let mut selected = cfg.handling;
            selected[7] = 0;
            cfg.handling = cfg.refresh_handling(selected);
            assert_eq!(cfg.handling[1], 2);
            assert_eq!(cfg.handling[7], 0);
            cfg.save().unwrap();
            let saved = parse_ini_map(&path);
            assert_eq!(saved["virtual_stock"], "2");
            assert_eq!(saved["weapon_recoil"], "0");
        }
    }

    #[test]
    fn hair_sync_follows_f10_in_both_renderers_and_preserves_launcher_edits() {
        let Some((root, path)) = isolated_preferences("hair_sync") else { return };
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        assert!(!cfg.hair_sync);
        // Launcher index 8 is Nonlinear, which shares runtime mode 5.
        for mode in [5, 8, ALTERNATE_AER_INDEX] {
            cfg.stereo_mode = mode;
            cfg.sync_hair_preference(true);
            cfg.save_for_mode(true).unwrap();
            assert_eq!(parse_ini_map(&path)["hair_sync"], "1");
            let saved = LauncherConfig::load();
            assert_eq!(saved.stereo_mode, mode);
            assert!(saved.hair_sync);
            update_ini_preserving(&path, None, &[("hair_sync", "0".into())]).unwrap();
            cfg.sync_hair_preference(true);
            cfg.save().unwrap();
            assert!(!LauncherConfig::load().hair_sync);
            update_ini_preserving(&path, None, &[("hair_sync", "1".into())]).unwrap();
            cfg.sync_hair_preference(false);
            assert!(cfg.hair_sync);
            cfg.sync_hair_preference(false);
            cfg.save().unwrap();
            assert_eq!(parse_ini_map(&path)["hair_sync"], "0");
        }
    }

    #[test]
    fn native_stereo_keeps_output_independent_of_alternate_and_restores_rt() {
        let Some((_root, path)) = isolated_preferences("native-stereo") else { return };
        assert_eq!(stereo_id(NATIVE_STEREO), 10);
        assert_eq!(stereo_index(10), NATIVE_STEREO);
        assert_eq!(stereo_index(9), 7);
        let mut cfg = LauncherConfig::load();
        cfg.stereo_mode = ALTERNATE_AER_INDEX;
        cfg.rt_per_eye = false;
        cfg.alternate = AlternateAer::from_indices(3, 0);
        cfg.save_for_mode(true).unwrap();
        cfg.stereo_mode = NATIVE_STEREO;
        for (index, rate) in [1, 2, 3, 4, 2, 3, 4].into_iter().enumerate() {
            cfg.sync_native_output(index as i32);
            cfg.save_for_mode(true).unwrap();
            let saved = LauncherConfig::load();
            assert_eq!(saved.stereo_mode, NATIVE_STEREO);
            assert_eq!(saved.native_rate, rate);
            assert_eq!(saved.native_dlss, index >= 4);
            assert_eq!(saved.native_output_index(), index as i32);
            assert_eq!(saved.alternate, cfg.alternate);
            assert!(!saved.rt_per_eye);
            let vr = parse_ini_map(&path);
            assert_eq!(vr["rt_per_eye"], "1");
            assert_eq!(vr["alternate_output"], "2");
            assert_eq!(vr["alternate_resolution"], "25");
            assert_eq!(vr["alternate_hybrid"], "1");
        }
        // F10 can switch out of Native before the next launcher save.
        update_ini_preserving(&path, None, &[("stereo_mode", "5".into())]).unwrap();
        let aer = LauncherConfig::load();
        assert!(!aer.rt_per_eye);
        aer.save_for_mode(true).unwrap();
        assert_eq!(parse_ini_map(&path)["rt_per_eye"], "0");
        cfg.save_for_mode(true).unwrap();
        // F10 switches to DLSS FG 2x, then the launcher picks Hybrid at the same rate.
        update_ini_preserving(&path, None, &[("native_rate", "2".into())]).unwrap();
        cfg.sync_native_output(6);
        assert_eq!(cfg.native_output_index(), 4);
        cfg.sync_native_output(1);
        assert_eq!(cfg.native_rate, 2);
        cfg.save_for_mode(true).unwrap();
        assert_eq!(parse_ini_map(&path)["native_dlss"], "0");
        // A backend-only change in F10 must also survive a launcher save.
        update_ini_preserving(&path, None, &[("native_dlss", "1".into())]).unwrap();
        cfg.sync_native_output(1);
        assert_eq!(cfg.native_output_index(), 4);
        cfg.sync_native_output(5);
        assert_eq!(cfg.native_rate, 3);
        cfg.save_for_mode(true).unwrap();
        cfg.stereo_mode = 8;
        cfg.save_for_mode(true).unwrap();
        fs::write(&path, "stereo_mode = 5\n").unwrap();
        let mut resumed = LauncherConfig::load();
        assert_eq!(resumed.native_rate, 3);
        assert_eq!(resumed.native_output_index(), 5);
        resumed.stereo_mode = ALTERNATE_AER_INDEX;
        resumed.save_for_mode(true).unwrap();
        let vr = parse_ini_map(&path);
        assert_eq!(vr["native_rate"], "3");
        assert_eq!(vr["native_dlss"], "1");
        update_ini_preserving(&path, None, &[("native_rate", "1".into())]).unwrap();
        assert_eq!(LauncherConfig::load().native_output_index(), 0);
        assert_eq!(vr["rt_per_eye"], "0");
    }

    #[test]
    fn alternate_aer_keeps_legacy_modes_and_merges_live_f10_changes() {
        for mode in 0..=7 { assert_eq!(stereo_index(mode), mode); }
        assert_eq!(stereo_index(8), ALTERNATE_AER_INDEX);
        assert_eq!(stereo_index(9), 7);
        assert_eq!(stereo_index(-1), 0);
        let Some((root, path)) = isolated_preferences("alternate") else { return };
        update_ini_preserving(&path, None, &[
            ("stereo_mode", "5".into()), ("ofxr_mode", "2".into()), ("fps_lock", "2".into()),
            ("framegen_backend", "1".into()), ("framegen_multiplier", "3".into()),
            ("ofa_resolution", "25".into()),
        ]).unwrap();
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        let aer = cfg.framegen;
        assert_eq!(cfg.alternate, AlternateAer::default());
        cfg.save().unwrap();
        assert!(!parse_ini_map(&path).contains_key("alternate_output"));
        assert!(!parse_ini_map(&path).contains_key("alternate_hybrid"));
        assert!(!parse_ini_map(&path).contains_key("alternate_dlss"));
        // F10 enabled the mode while the launcher was open.
        update_ini_preserving(&path, None, &[
            ("stereo_mode", "8".into()), ("alternate_output", "2".into()),
            ("alternate_resolution", "25".into()),
        ]).unwrap();
        cfg.sync_vr_preferences(5, 0, aer, 2, cfg.alternate);
        assert_eq!(cfg.stereo_mode, ALTERNATE_AER_INDEX);
        assert_eq!(cfg.alternate, AlternateAer::from_indices(1, 0));
        // F10 selects DLSS FG 4x while the launcher changes just resolution.
        update_ini_preserving(&path, None, &[("alternate_hybrid", "1".into()), ("alternate_dlss", "1".into())]).unwrap();
        cfg.sync_vr_preferences(ALTERNATE_AER_INDEX, 0, aer, 2, AlternateAer::from_indices(1, 1));
        assert_eq!(cfg.alternate, AlternateAer::from_indices(3, 1));
        cfg.save().unwrap();
        // F10 selects DLSS FG 2x and 25%. The launcher explicitly chooses Hybrid 4x.
        // Both components come from the dropdown, the independent size from F10.
        update_ini_preserving(&path, None, &[
            ("alternate_output", "1".into()), ("alternate_resolution", "25".into()),
        ]).unwrap();
        cfg.sync_vr_preferences(ALTERNATE_AER_INDEX, 0, aer, 2, AlternateAer::from_indices(1, 1));
        assert_eq!(cfg.alternate, AlternateAer::from_indices(1, 0));
        cfg.save().unwrap();
        update_ini_preserving(&path, None, &[("alternate_resolution", "50".into())]).unwrap();
        cfg.sync_vr_preferences(ALTERNATE_AER_INDEX, 0, aer, 2, AlternateAer::from_indices(0, 0));
        assert_eq!(cfg.alternate, AlternateAer::default());
        cfg.save().unwrap();
        for (index, output, dlss) in [(0, "1", "0"), (1, "2", "0"), (2, "1", "1"), (3, "2", "1")] {
            for size in 0..=1 {
                let ui = AlternateAer::from_indices(index, size);
                cfg.sync_vr_preferences(ALTERNATE_AER_INDEX, 0, aer, 2, ui);
                cfg.save_for_mode(true).unwrap();
                let saved = LauncherConfig::load();
                assert_eq!(saved.stereo_mode, ALTERNATE_AER_INDEX);
                assert_eq!(saved.alternate, ui);
                assert_eq!(saved.alternate.output_index(), index);
                assert_eq!((saved.framegen, saved.fps_lock), (aer, 2));
                let ini = parse_ini_map(&path);
                assert_eq!(ini["stereo_mode"], "8");
                assert_eq!(ini["ofxr_mode"], "2");
                assert_eq!(ini["alternate_output"], output);
                assert_eq!(ini["alternate_hybrid"], "1");
                assert_eq!(ini["alternate_dlss"], dlss);
            }
        }
        // Nonlinear and Alternate have distinct launcher indices but share the INI.
        cfg.sync_vr_preferences(8, 0, aer, 1, cfg.alternate);
        cfg.save().unwrap();
        assert_eq!(parse_ini_map(&path)["stereo_mode"], "5");
        assert_eq!(LauncherConfig::load().stereo_mode, 8);
        cfg.sync_vr_preferences(ALTERNATE_AER_INDEX, 0, aer, 1, cfg.alternate);
        cfg.save().unwrap();
        let saved = LauncherConfig::load();
        assert_eq!(saved.stereo_mode, ALTERNATE_AER_INDEX);
        assert_eq!(saved.framegen, aer);
        assert_eq!(saved.alternate, cfg.alternate);
        update_ini_preserving(&path, None, &[
            ("alternate_output", "4".into()), ("alternate_resolution", "75".into()), ("alternate_hybrid", "0".into()), ("alternate_dlss", "2".into()),
        ]).unwrap();
        assert_eq!(LauncherConfig::load().alternate, AlternateAer::default());
    }

    #[test]
    fn alternate_aer_survives_nonlinear_f10_and_a_return_via_regular_afw() {
        let Some((root, path)) = isolated_preferences("alternate-nonlinear") else { return };
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        update_ini_preserving(&path, None, &[("dpad_mod", "4".into()), ("aer_motion_recovery", "1".into()), ("aer_cabin_sr", "1".into())]).unwrap();
        let hybrid = AlternateAer::from_indices(1, 0); // Hybrid 4x, 25%
        cfg.sync_vr_preferences(ALTERNATE_AER_INDEX, 0, cfg.framegen, 1, hybrid);
        cfg.save().unwrap();
        cfg.sync_vr_preferences(8, 0, cfg.framegen, 1, hybrid);
        cfg.save().unwrap();

        // Simulate the legacy F10 writer dropping unrecognized keys.
        let original = fs::read_to_string(&path).unwrap();
        let filtered = original.lines()
            .filter(|line| !line.trim_start().starts_with("alternate_") && !line.trim_start().starts_with("aer_") && !line.trim_start().starts_with("dpad_mod"))
            .collect::<Vec<_>>().join("
");
        fs::write(&path, filtered).unwrap();
        let mut resumed = LauncherConfig::load();
        resumed.install_dir = cfg.install_dir;
        resumed.game_dir.clear();
        assert_eq!(resumed.stereo_mode, 8);
        assert_eq!(resumed.alternate, hybrid);

        resumed.sync_vr_preferences(5, 0, resumed.framegen, 1, resumed.alternate);
        resumed.save().unwrap();
        let ini = parse_ini_map(&path);
        assert_eq!(ini["alternate_output"], "2");
        assert_eq!(ini["alternate_hybrid"], "1");
        assert_eq!(ini["alternate_resolution"], "25");
        assert_eq!(ini["aer_motion_recovery"], "1");
        assert_eq!(ini["aer_cabin_sr"], "1");
        assert_eq!(ini["dpad_mod"], "4");
        let regular = LauncherConfig::load();
        assert_eq!(regular.stereo_mode, 5);
        assert_eq!(regular.alternate, hybrid);
    }

    #[test]
    fn framegen_choices_match_backend_ids_and_reject_dlss_4x() {
        for (index, backend) in [(0, 1), (1, 0)] {
            for idx in 0..3 {
                for (quality, percent) in [(0, 25), (1, 50)] {
                    let fg = FrameGeneration::from_indices(index, idx, quality);
                    assert_eq!(fg.backend, backend);
                    assert_eq!(fg.multiplier, if backend == 0 && idx == 2 { 3 } else { idx + 2 });
                    assert_eq!(fg.ofa_resolution, percent);
                }
            }
        }
        assert_eq!(FrameGeneration::from_indices(0, 2, 3).ofa_resolution, 50);
        let invalid = HashMap::from([
            ("framegen_backend".into(), "88".into()),
            ("framegen_multiplier".into(), "4".into()),
            ("ofa_resolution".into(), "60".into()),
        ]);
        assert_eq!(FrameGeneration::from_ini(&invalid, FrameGeneration::default()),
            FrameGeneration { multiplier: 3, ..FrameGeneration::default() });
    }

    #[test]
    fn legacy_optical_profiles_use_supported_flow_sizes() {
        let previous = FrameGeneration::from_indices(0, 2, 0);
        for id in [1, 2] {
            for size in [25, 50, 75, 100] {
                let settings = HashMap::from([
                    ("framegen_backend".into(), id.to_string()),
                    ("framegen_multiplier".into(), "4".into()),
                    ("ofa_resolution".into(), size.to_string()),
                ]);
                let saved = FrameGeneration::from_ini(&settings, previous);
                assert_eq!(saved.backend, 1);
                assert_eq!(saved.multiplier, 4);
                assert_eq!(saved.ofa_resolution, if id == 2 { 50 } else { size.min(50) });
            }
        }
    }

    #[test]
    fn framegen_roundtrip_preserves_aer_choices_and_separate_kestrel_lock() {
        let Some((root, path)) = isolated_preferences("fg") else { return };
        update_ini_preserving(&path, None, &[("stereo_mode", "5".into()), ("fps_lock", "2".into())]).unwrap();
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        assert_eq!(cfg.framegen, FrameGeneration { multiplier: 3, ..FrameGeneration::default() });

        for fg in [FrameGeneration::from_indices(1, 1, 1), FrameGeneration::from_indices(0, 2, 0)] {
            cfg.sync_vr_preferences(5, 1, fg, 1, cfg.alternate);
            cfg.save_for_mode(true).unwrap();
            let saved = LauncherConfig::load();
            assert_eq!(saved.framegen, fg);
            assert_eq!(saved.fps_lock, fg.multiplier - 1);
        }
        let ofa = cfg.framegen;
        cfg.sync_vr_preferences(7, 1, ofa, 1, cfg.alternate);
        cfg.save_for_mode(false).unwrap();
        let hybrid = LauncherConfig::load();
        assert_eq!(hybrid.framegen, ofa);
        assert_eq!(hybrid.fps_lock, 1);
        update_ini_preserving(&path, None, &[
            ("stereo_mode", "2".into()), ("fps_lock", "0".into()),
            ("framegen_backend", "1".into()), ("framegen_multiplier", "3".into()),
            ("ofa_resolution", "75".into()),
        ]).unwrap();
        cfg.sync_vr_preferences(7, 1, ofa, 1, cfg.alternate);
        cfg.save().unwrap();
        let saved = LauncherConfig::load();
        assert_eq!(saved.stereo_mode, 2);
        assert_eq!(saved.fps_lock, 0);
        assert_eq!(saved.framegen, FrameGeneration::from_indices(0, 1, 1));
    }

    #[test]
    fn nonlinear_uses_legacy_providers_and_restores_regular_choices() {
        let Some((root, path)) = isolated_preferences("nonlinear") else { return };
        let mut c = LauncherConfig::load();
        c.install_dir = root;
        c.game_dir.clear();
        assert_eq!(c.nonlinear_center_pct(), 100);
        c.nonlinear_center_index = 2;
        assert!(!c.level_recenter && !c.pitched_yaw && !c.osr_cabin && !c.rt_per_eye);
        c.level_recenter = true;
        c.pitched_yaw = true;
        c.osr_cabin = true;
        c.rt_per_eye = true;
        let ofa = FrameGeneration { backend: 1, multiplier: 4, ofa_resolution: 25 };
        c.sync_vr_preferences(5, 1, ofa, 1, c.alternate);
        c.save().unwrap();
        c.sync_vr_preferences(8, 1, ofa, 2, c.alternate);
        c.save().unwrap();
        let active = parse_ini_map(&path);
        for key in ["rt_per_eye", "reconstruction_framework", "framegen_backend"] {
            assert_eq!(active[key], "0");
        }
        assert_eq!(active["fps_lock"], "1");
        let mut saved = LauncherConfig::load();
        assert_eq!(saved.stereo_mode, 8);
        assert_eq!(saved.nonlinear_center_pct(), 150);
        assert!(saved.level_recenter && saved.pitched_yaw && saved.osr_cabin && saved.rt_per_eye);
        saved.sync_vr_preferences(5, 1, saved.framegen, 1, saved.alternate);
        assert_eq!(saved.framegen, ofa);
        assert_eq!(saved.reconstruction_framework, 1);
        assert_eq!(saved.fps_lock, 3);
    }

    #[test]
    fn clarity_round_trip() {
        // Run saves in a child with its own profile, including picture and launcher settings.
        const FIXTURE: &str = "LARP_TEST_CLARITY_DIR";
        let Some(dir) = std::env::var_os(FIXTURE) else {
            let dir = std::env::temp_dir().join(format!("larp-clarity-{}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .env("LOCALAPPDATA", &dir).env_remove("LARP_DATA_DIR")
                .env(FIXTURE, &dir)
                .arg("clarity_round_trip")
                .status().unwrap();
            fs::remove_dir_all(dir).unwrap();
            assert!(status.success());
            return;
        };
        let app = PathBuf::from(dir).join("larp");
        assert_eq!(local_app_data_larp(), app);
        fs::create_dir(&app).unwrap();
        let ini = app.join("vr_settings.ini");
        fs::write(&ini, "stereo_mode = 5\nfoveated_dlss_pct = 35\nvrs_mode = 0\ncustom_key = keep\n").unwrap();
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = app.clone();
        cfg.game_dir.clear();
        assert_eq!(cfg.foveal_scale_index, 0);
        assert!(!cfg.nonlinear_gi && !cfg.foveated_gi && !cfg.clarity_lod && !cfg.clarity_history && !cfg.clarity_periphery);
        for mode in [8, 5, 7, 8, 5] {
            cfg.stereo_mode = mode;
            cfg.save_for_mode(true).unwrap();
            assert_eq!(LauncherConfig::load().stereo_mode, mode);
            assert_eq!(parse_ini_map(&ini)["stereo_mode"].parse::<i32>().unwrap(), if mode == 8 { 5 } else { mode });
        }
        for (idx, pct) in [0, 67, 77, 85, 100].into_iter().enumerate() {
            for mask in 0..32 {
                cfg.foveal_scale_index = idx as i32;
                cfg.foveated_gi = mask & 1 != 0;
                cfg.nonlinear_gi = mask & 16 != 0;
                cfg.clarity_lod = mask & 2 != 0;
                cfg.clarity_history = mask & 4 != 0;
                cfg.clarity_periphery = mask & 8 != 0;
                cfg.save().unwrap();
                let raw = parse_ini_map(&ini);
                assert_eq!(raw["foveal_scale"], pct.to_string());
                assert_eq!(raw["custom_key"], "keep");
                let saved = LauncherConfig::load();
                assert_eq!((saved.stereo_mode, saved.foveated_dlss_pct, saved.vrs_mode), (5, 35, 0));
                assert_eq!(saved.foveal_scale_index, cfg.foveal_scale_index);
                assert_eq!(saved.foveated_gi, cfg.foveated_gi);
                assert_eq!(saved.nonlinear_gi, cfg.nonlinear_gi);
                assert_eq!(saved.clarity_lod, cfg.clarity_lod);
                assert_eq!(saved.clarity_history, cfg.clarity_history);
                assert_eq!(saved.clarity_periphery, cfg.clarity_periphery);
            }
        }
        fs::write(&ini, "foveal_scale = 999\n").unwrap();
        assert_eq!(LauncherConfig::load().foveal_scale_index, 0);
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    #[test]
    fn live_vr_preset_yields_to_an_explicit_launcher_change() {
        let idx = |v| picture_vr_index(Some(v)).unwrap();
        let old = "3072x2848";
        let live = Some("2880X2672");
        assert_eq!(resolution_on_save(old, idx(old) as i32, live), idx("2880x2672"));
        assert_eq!(resolution_on_save(old, 0, live), 0);
        assert_eq!(resolution_on_save(old, -1, None), idx(old));
        assert_eq!(resolution_on_save(old, idx(old) as i32, Some("auto")), idx("auto"));
        assert_eq!(resolution_on_save("auto", idx("auto") as i32, live), idx("2880x2672"));
        assert_eq!(resolution_on_save("auto", idx(old) as i32, Some("auto")), idx(old));
        assert_eq!(resolution_on_save("auto", idx("auto") as i32, Some("2560x1440")), idx("auto"));
        for flat in FLAT_RESOLUTIONS {
            assert_eq!(resolution_on_save(old, idx(old) as i32, Some(flat)), idx(old));
        }
    }

    #[test]
    fn relative_data_override_is_shared_with_settings_lookup() {
        const FIXTURE: &str = "LARP_PR_TEST_ROOT";
        if let Some(root) = std::env::var_os(FIXTURE) {
            let path = PathBuf::from(root).join("profile/7952987A/settings.ini");
            assert_eq!(find_settings_ini(), path);
            assert_eq!(LauncherConfig::load().vr_resolution, "2880x2672");
            return;
        }
        let root = std::env::temp_dir().join(format!("larp-pr-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        fs::create_dir_all(root.join("profile/7952987A")).unwrap();
        fs::create_dir(root.join("larp")).unwrap();
        fs::write(root.join("profile/7952987A/settings.ini"), "resolution = 2880x2672\n").unwrap();
        fs::write(root.join("larp/launcher_env.ini"), "vr_resolution = 3072x2848\n").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(&root).env(FIXTURE, &root).env("LOCALAPPDATA", &root)
            .env("LARP_DATA_DIR", "profile").arg("relative_data_override_is_shared").status().unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(status.success());
    }

    #[test]
    fn existing_aer_profiles_keep_afw_until_osr_is_selected() {
        for mode in ["2", "5"] {
            let mut vr = HashMap::from([("stereo_mode".to_owned(), mode.to_owned())]);
            assert_eq!(reconstruction_from(&vr, 0), 0);
            // A missing file on relaunch must not silently override an OSR selection.
            assert_eq!(reconstruction_from(&vr, 1), 1);
            for (value, expected) in [("1", 1), ("0", 0), ("2", 0), ("-1", 0), ("bad", 0)] {
                vr.insert("reconstruction_framework".into(), value.into());
                assert_eq!(reconstruction_from(&vr, 0), expected);
            }
            vr.insert("reconstruction_framework".into(), "0".into());
            assert_eq!(reconstruction_from(&vr, 1), 0);
        }
    }
}
