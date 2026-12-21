use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const GAME_EXE: &str = "game_scarlett_master.exe";

// Keep the runtime IDs independent of the order in the launcher's dropdowns.
pub const FG_BACKENDS: [i32; 2] = [1, 0]; // OFA, DLSS
pub const OFA_RESOLUTIONS: [i32; 2] = [25, 50];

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

#[derive(Clone, Debug)]
pub struct LauncherConfig {
    // Paths
    pub install_dir: PathBuf,
    pub game_dir: String,
    pub installed_version: String,

    // vr_settings.ini
    pub display_mode: i32,      // 0=VR (Head Tracked), 1..=4=3D Screen (Small/Med/Large/IMAX)
    pub stereo_mode: i32,       // 0..=7
    pub reconstruction_framework: i32, // 0=AFW, 1=OSR
    pub framegen: FrameGeneration,
    pub fps_lock: i32,          // 0=Off, 1=1/2, 2=1/3, 3=1/4 (OFA)
    pub vfov: i32,              // 70..=110
    pub sharpness_pct: i32,     // 0..=100 (saved as 0.00..=1.00)
    pub skeletal_ik: i32,       // 0=Off, 1=Built-in IK, 2=External Mod
    pub motion_controls: bool,  // Controller Aim
    pub foveated_dlss_pct: i32, // 0 = Off (saved as 100), 20..=95 = box size %
    pub cheeky_periph_dlaa: bool,
    pub vrs_mode: i32,          // 0=Off, 1=Quality, 2=Balanced, 3=Performance
    pub adaptive_lod: i32,      // 0=Off, 1=Grass and clutter, 2=Grass, clutter + distance
    pub afw_near: i32,          // 0=Off, 1=0.50m, 2=0.75m, 3=1.00m, 4=1.25m, 5=1.50m
    pub afw_near_veh: bool,     // Vehicle-only 1.35m cockpit AFW bypass
    pub hybrid_reflect: i32,    // 0=Off, 1=On, 2=Debug (Hybrid mirror & reflection fix)
    pub dlss_nr_mode: i32,      // 0=Off, 1=Subtle, 2=Balanced, 3=Strong
    pub dlss_nr_style: i32,     // 0=A, 1=B, 2=C
    pub rt_mode: i32,           // 0=Full, 1=VR Clean, 2=GI Only, 3=Off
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
    pub defer_lists: i32,  // 0=on (1), 1=off (0), 2=auto
    pub mip_bias: i32,     // 0=auto-soft, 1=auto, 2=-1.0, 3=-1.5, 4=-2.0, 5=off
    pub dlss_preset: i32,  // 0=M (default), 1=K, 2=L
    pub ram_trim: i32,     // 0=auto, 1=always, 2=off
    pub pose_export: bool, // LARP_VR_POSE_EXPORT=1
    pub skip_intro: bool,  // -- -skipToIIS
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
            fps_lock: 1,
            vfov: 80,
            sharpness_pct: 40,
            skeletal_ik: 1,
            motion_controls: true,
            foveated_dlss_pct: 0,
            cheeky_periph_dlaa: false,
            vrs_mode: 0,
            adaptive_lod: 2,
            afw_near: 0,
            afw_near_veh: true,
            hybrid_reflect: 0,
            dlss_nr_mode: 0,
            dlss_nr_style: 2,
            rt_mode: 1,
            rt_per_eye: true,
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
            defer_lists: 0,
            mip_bias: 0,
            dlss_preset: 0,
            ram_trim: 0,
            pose_export: false,
            skip_intro: true,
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

pub const VR_RESOLUTIONS: [&str; 17] = [
    "default",
    "1440x1080",
    "1600x1200",
    "1920x1776",
    "2304x2144",
    "2688x2496",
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

// F10 writes the shared picture setting. A subsequent flat launch may have
// replaced it, in which case restore the launcher's separate VR preference.
fn vr_resolution_from<'a>(picture: Option<&'a str>, saved: Option<&'a str>) -> Option<&'a str> {
    picture.filter(|s| VR_RESOLUTIONS[1..].iter().any(|r| r.eq_ignore_ascii_case(s)))
        .or_else(|| saved.filter(|s| !s.trim().is_empty()))
}

// F10 can change settings.ini while the launcher stays open. An explicit
// change in the dropdown takes precedence over that file on the next launch.
fn resolution_on_save(previous: &str, selected: usize, picture: Option<&str>) -> usize {
    let Some(choice) = VR_RESOLUTIONS.get(selected) else { return 6 };
    if !choice.eq_ignore_ascii_case(previous.trim()) {
        return selected;
    }
    vr_resolution_from(picture, None)
        .and_then(|value| VR_RESOLUTIONS.iter().position(|r| r.eq_ignore_ascii_case(value)))
        .unwrap_or(selected)
}

pub fn sync_vr_resolution(previous: &str, selected: i32) -> usize {
    let pic = parse_ini_map(&find_settings_ini());
    resolution_on_save(previous, selected as usize, pic.get("resolution").map(String::as_str))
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

fn rt_per_eye_from(vr: &HashMap<String, String>, previous: bool) -> bool {
    match vr.get("rt_per_eye").map(String::as_str) {
        Some("0") => false,
        Some("1") => true,
        _ => previous,
    }
}

impl LauncherConfig {
    /// The launcher may stay open while F10 saves a change for the next run.
    pub fn sync_vr_preferences(
        &mut self, stereo: i32, selected: i32, rt_per_eye: bool,
        framegen: FrameGeneration, kestrel_lock: i32,
    ) {
        let vr = parse_ini_map(&local_app_data_larp().join("vr_settings.ini"));
        self.stereo_mode = if stereo == self.stereo_mode {
            vr.get("stereo_mode")
                .and_then(|v| v.parse::<i32>().ok())
                .filter(|v| (0..=7).contains(v))
                .unwrap_or(stereo)
        } else {
            stereo.clamp(0, 7)
        };
        self.reconstruction_framework = if selected == self.reconstruction_framework {
            reconstruction_from(&vr, selected)
        } else {
            i32::from(selected == 1)
        };
        self.rt_per_eye = if rt_per_eye == self.rt_per_eye {
            rt_per_eye_from(&vr, rt_per_eye)
        } else {
            rt_per_eye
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
        self.framegen = next;
        let saved_lock = vr.get("fps_lock").and_then(|v| v.parse::<i32>().ok())
            .filter(|v| (0..=3).contains(v)).unwrap_or(self.fps_lock);
        self.fps_lock = match self.stereo_mode {
            5 => next.multiplier - 1,
            7 if kestrel_lock == self.fps_lock.clamp(1, 2) => saved_lock.clamp(1, 2),
            7 => kestrel_lock.clamp(1, 2),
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
        let vr = parse_ini_map(&app_dir.join("vr_settings.ini"));
        let get_i32 = |m: &HashMap<String, String>, k: &str, d: i32| {
            m.get(k).and_then(|v| v.parse::<i32>().ok()).unwrap_or(d)
        };
        let get_f32 = |m: &HashMap<String, String>, k: &str, d: f32| {
            m.get(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(d)
        };
        cfg.display_mode = get_i32(&vr, "display_mode", cfg.display_mode).clamp(0, 4);
        cfg.stereo_mode = get_i32(&vr, "stereo_mode", cfg.stereo_mode).clamp(0, 7);
        cfg.reconstruction_framework = reconstruction_from(&vr, cfg.reconstruction_framework);
        cfg.framegen = FrameGeneration::from_ini(&vr, cfg.framegen);
        cfg.fps_lock = get_i32(&vr, "fps_lock", cfg.fps_lock).clamp(0, 3);
        cfg.vfov = get_i32(&vr, "vfov", cfg.vfov).clamp(60, 120);
        cfg.sharpness_pct = (get_f32(&vr, "sharpness", cfg.sharpness_pct as f32 / 100.0) * 100.0)
            .round()
            .clamp(0.0, 100.0) as i32;
        cfg.skeletal_ik = get_i32(&vr, "skeletal_ik", cfg.skeletal_ik).clamp(0, 2);
        cfg.motion_controls = get_i32(&vr, "motion_controls", 1) != 0;
        let raw_fov_pct = get_i32(&vr, "foveated_dlss_pct", 100);
        cfg.foveated_dlss_pct = if raw_fov_pct >= 100 || raw_fov_pct < 20 {
            0
        } else {
            raw_fov_pct.clamp(20, 95)
        };
        cfg.cheeky_periph_dlaa = get_i32(&vr, "cheeky_periph_dlaa", 0) != 0;
        cfg.vrs_mode = get_i32(&vr, "vrs_mode", cfg.vrs_mode).clamp(0, 3);
        cfg.adaptive_lod = get_i32(&vr, "adaptive_lod", cfg.adaptive_lod).clamp(0, 2);
        cfg.afw_near = get_i32(&vr, "afw_near", cfg.afw_near).clamp(0, 5);
        cfg.afw_near_veh = get_i32(&vr, "afw_near_veh", 0) != 0;
        cfg.hybrid_reflect = get_i32(&vr, "hybrid_reflect", 0).clamp(0, 2);
        cfg.dlss_nr_mode = get_i32(&vr, "dlss_nr_mode", cfg.dlss_nr_mode).clamp(0, 3);
        cfg.dlss_nr_style = get_i32(&vr, "dlss_nr_style", cfg.dlss_nr_style).clamp(0, 2);
        cfg.rt_mode = get_i32(&vr, "rt_mode", cfg.rt_mode).clamp(0, 3);
        cfg.rt_per_eye = rt_per_eye_from(&vr, cfg.rt_per_eye);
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
        if let Some(v) = vr_resolution_from(
            pic.get("resolution").map(String::as_str),
            env.get("vr_resolution").map(String::as_str),
        ) {
            cfg.vr_resolution = v.to_owned();
        }
        if let Some(v) = env.get("flat_resolution")
            && !v.trim().is_empty()
        {
            cfg.flat_resolution = v.clone();
        }
        if cfg.console_profile == 0 && get_i32(&env, "graphics_preset", 0) == 1 {
            cfg.console_profile = 2;
        }
        cfg.roomstep = get_i32(&env, "roomstep", 1) != 0;
        cfg.veh_tilt_pct = get_i32(&env, "veh_tilt_pct", 100).clamp(0, 100);
        cfg.defer_lists = get_i32(&env, "defer_lists", 0).clamp(0, 2);
        cfg.mip_bias = get_i32(&env, "mip_bias", 0).clamp(0, 5);
        cfg.dlss_preset = get_i32(&env, "dlss_preset", 0).clamp(0, 2);
        cfg.ram_trim = get_i32(&env, "ram_trim", 0).clamp(0, 2);
        cfg.pose_export = get_i32(&env, "pose_export", 0) != 0;
        cfg.skip_intro = get_i32(&env, "skip_intro", 1) != 0;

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

        let vr_path = app_dir.join("vr_settings.ini");
        let prev_profile = parse_ini_map(&vr_path)
            .get("console_profile")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);

        update_ini_preserving(
            &vr_path,
            None,
            &[
                ("display_mode", self.display_mode.clamp(0, 4).to_string()),
                ("stereo_mode", self.stereo_mode.to_string()),
                ("reconstruction_framework", self.reconstruction_framework.to_string()),
                ("framegen_backend", self.framegen.backend.to_string()),
                ("framegen_multiplier", self.framegen.multiplier.to_string()),
                ("ofa_resolution", self.framegen.ofa_resolution.to_string()),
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
                ("cheeky_periph_dlaa", i32::from(self.cheeky_periph_dlaa).to_string()),
                ("vrs_mode", self.vrs_mode.to_string()),
                ("adaptive_lod", self.adaptive_lod.to_string()),
                ("afw_near", self.afw_near.clamp(0, 5).to_string()),
                ("afw_near_veh", i32::from(self.afw_near_veh).to_string()),
                ("hybrid_reflect", self.hybrid_reflect.clamp(0, 2).to_string()),
                ("dlss_nr_mode", self.dlss_nr_mode.to_string()),
                ("dlss_nr_style", self.dlss_nr_style.to_string()),
                ("rt_mode", self.rt_mode.to_string()),
                ("rt_per_eye", i32::from(self.rt_per_eye).to_string()),
                ("console_profile", self.console_profile.to_string()),
                ("perf_overlay", self.perf_overlay.to_string()),
                ("ipd_mm", format!("{:.1}", self.ipd_mm)),
                ("world_scale", format!("{:.2}", self.world_scale)),
            ],
        )?;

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

        let env_path = app_dir.join("launcher_env.ini");
        let prev_legacy = parse_ini_map(&env_path)
            .get("graphics_preset")
            .and_then(|v| v.parse::<i32>().ok())
            .unwrap_or(0);
        let was_ps5_pro = prev_profile == 2 || prev_legacy == 1;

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
        } else if was_ps5_pro {
            // Switching away from PS5 Pro (VR-Tuned) restores its keys cleanly
            // without touching manual edits when staying on Series X or S.
            for &(k, _) in PS5_PRO_VR_PRESET {
                pic_updates.push((k, "default".to_string()));
            }
        }

        update_ini_preserving(&find_settings_ini(), Some("picture"), &pic_updates)?;

        update_ini_preserving(
            &env_path,
            None,
            &[
                ("vr_resolution", self.vr_resolution.trim().to_string()),
                ("flat_resolution", self.flat_resolution.trim().to_string()),
                ("graphics_preset", "0".to_string()),
                ("roomstep", if self.roomstep { "1" } else { "0" }.to_string()),
                ("veh_tilt_pct", self.veh_tilt_pct.to_string()),
                ("defer_lists", self.defer_lists.to_string()),
                ("mip_bias", self.mip_bias.to_string()),
                ("dlss_preset", self.dlss_preset.to_string()),
                ("ram_trim", self.ram_trim.to_string()),
                ("pose_export", if self.pose_export { "1" } else { "0" }.to_string()),
                ("skip_intro", if self.skip_intro { "1" } else { "0" }.to_string()),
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
        const CHILD: &str = "LARP_TEST_RT_PREFERENCES";
        if std::env::var_os(CHILD).is_none() {
            let root = std::env::temp_dir().join(format!("larp-vr-prefs-{label}-{}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                .env(CHILD, &root)
                .env("LOCALAPPDATA", &root)
                .env("LARP_DATA_DIR", root.join("data"))
                .output().unwrap();
            fs::remove_dir_all(&root).unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains("1 passed;"),
                "{stdout}{}", String::from_utf8_lossy(&output.stderr));
            return None;
        }

        let root = PathBuf::from(std::env::var_os(CHILD).unwrap());
        assert_eq!(local_app_data_larp(), root.join("larp"));
        assert_eq!(data_dir(), root.join("data"));
        Some((root, local_app_data_larp().join("vr_settings.ini")))
    }

    #[test]
    fn rt_per_eye_roundtrip_keeps_deferred_preference_and_reads_f10_changes() {
        let Some((root, path)) = isolated_preferences("rt") else { return };
        update_ini_preserving(&path, None, &[("stereo_mode", "3".into())]).unwrap();
        let mut cfg = LauncherConfig::load();
        cfg.install_dir = root;
        cfg.game_dir.clear();
        assert!(cfg.rt_per_eye);
        cfg.defer_lists = 2;
        for enabled in [false, true] {
            cfg.sync_vr_preferences(3, 0, enabled, cfg.framegen, cfg.fps_lock);
            cfg.save_for_mode(true).unwrap();
            let saved = LauncherConfig::load();
            assert_eq!(saved.rt_per_eye, enabled);
            assert_eq!(parse_ini_map(&path)["rt_per_eye"], i32::from(enabled).to_string());
            assert_eq!(saved.defer_lists, 2);
        }
        update_ini_preserving(&path, None, &[("rt_per_eye", "0".into()), ("stereo_mode", "2".into())]).unwrap();
        cfg.sync_vr_preferences(3, 1, true, cfg.framegen, cfg.fps_lock);
        assert_eq!(cfg.stereo_mode, 2);
        assert!(!cfg.rt_per_eye);
        assert_eq!(cfg.reconstruction_framework, 1);
        cfg.sync_vr_preferences(5, 1, false, cfg.framegen, cfg.fps_lock);
        assert_eq!(cfg.stereo_mode, 5);
        cfg.save_for_mode(false).unwrap();
        let flat = LauncherConfig::load();
        assert!(!flat.rt_per_eye);
        assert_eq!(flat.defer_lists, 2);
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
            cfg.sync_vr_preferences(5, 1, true, fg, 1);
            cfg.save_for_mode(true).unwrap();
            let saved = LauncherConfig::load();
            assert_eq!(saved.framegen, fg);
            assert_eq!(saved.fps_lock, fg.multiplier - 1);
        }
        let ofa = cfg.framegen;
        cfg.sync_vr_preferences(7, 1, true, ofa, 1);
        cfg.save_for_mode(false).unwrap();
        let hybrid = LauncherConfig::load();
        assert_eq!(hybrid.framegen, ofa);
        assert_eq!(hybrid.fps_lock, 1);
        update_ini_preserving(&path, None, &[
            ("stereo_mode", "2".into()), ("fps_lock", "0".into()),
            ("framegen_backend", "1".into()), ("framegen_multiplier", "3".into()),
            ("ofa_resolution", "75".into()),
        ]).unwrap();
        cfg.sync_vr_preferences(7, 1, true, ofa, 1);
        cfg.save().unwrap();
        let saved = LauncherConfig::load();
        assert_eq!(saved.stereo_mode, 2);
        assert_eq!(saved.fps_lock, 0);
        assert_eq!(saved.framegen, FrameGeneration::from_indices(0, 1, 1));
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

    #[test]
    fn headset_resolution_survives_flat_launch_and_respects_f10_changes() {
        assert_eq!(vr_resolution_from(Some("auto"), Some("3072x2848")), Some("auto"));
        assert_eq!(vr_resolution_from(Some("2560x1440"), Some("auto")), Some("auto"));
        assert_eq!(vr_resolution_from(Some("3072x2848"), Some("auto")), Some("3072x2848"));
        assert_eq!(vr_resolution_from(None, None), None);
        assert!(!FLAT_RESOLUTIONS.contains(&"auto"));
    }

    #[test]
    fn open_launcher_preserves_f10_resolution_unless_dropdown_changed() {
        let index = |s: &str| VR_RESOLUTIONS.iter().position(|&r| r == s).unwrap();
        let auto = index("auto");
        let fixed = index("3072x2848");
        assert_eq!(resolution_on_save("3072x2848", fixed, Some("auto")), auto);
        assert_eq!(resolution_on_save("auto", auto, Some("3072x2848")), fixed);
        assert_eq!(resolution_on_save("auto", fixed, Some("auto")), fixed);
        assert_eq!(resolution_on_save("auto", auto, Some("2560x1440")), auto);
        assert_eq!(resolution_on_save("auto", auto, None), auto);
    }
}
