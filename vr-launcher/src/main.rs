#![windows_subsystem = "windows"]

mod calibration;
mod config;
mod launch;
mod updater;

use std::sync::{Arc, Mutex};

use slint::{ComponentHandle, Model, VecModel};

use crate::config::{FrameGeneration, LauncherConfig, game_dir_valid, local_app_data_larp, normalize_game_dir};
use crate::updater::{
    ReleaseInfo, cleanup_old_launcher, download_and_install, fetch_latest_kerosene_tag,
    fetch_latest_release, install_kerosene, is_update_available, remove_kerosene,
};

slint::include_modules!();

fn show_handling(ui: &MainWindow, values: [i32; 11]) {
    ui.set_two_hand_grab(values[0]);
    ui.set_virtual_stock(values[1]);
    ui.set_weapon_sync(values[2]);
    ui.set_weapon_fingers(values[3]);
    ui.set_body_ik(values[4]);
    ui.set_aim_dot(values[5]);
    ui.set_barrel_shots(values[6]);
    ui.set_weapon_recoil(values[7]);
    ui.set_manual_reload(values[8]);
    ui.set_revolver_reload(values[9]);
    ui.set_shotgun_pump(values[10]);
}

fn handling_selection(ui: &MainWindow) -> [i32; 11] {
    [
        ui.get_two_hand_grab(),
        ui.get_virtual_stock(),
        ui.get_weapon_sync(),
        ui.get_weapon_fingers(),
        ui.get_body_ik(),
        ui.get_aim_dot(),
        ui.get_barrel_shots(),
        ui.get_weapon_recoil(),
        ui.get_manual_reload(),
        ui.get_revolver_reload(),
        ui.get_shotgun_pump(),
    ]
}

fn load_weapon(ui: &MainWindow, dir: &std::path::Path, model: &str) {
    ui.set_weapon_id(model.into());
    ui.set_calibration_dirty(false);
    ui.set_calibration_reset(false);
    match calibration::load(dir, model) {
        Ok(values) => {
            ui.set_offsets(VecModel::from_slice(&values));
            ui.set_calibration_note("Positive values move forward, up and right, or rotate up, right and clockwise.".into());
        }
        Err(e) => {
            ui.set_offsets(Default::default());
            ui.set_calibration_note(format!("{e:#}").into());
        }
    }
}

fn persist_weapon(ui: &MainWindow, dir: &std::path::Path) -> bool {
    if !ui.get_calibration_dirty() { return true; }
    // The game caches its table until exit and could overwrite a launcher edit.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let result = std::process::Command::new("tasklist.exe")
            .creation_flags(0x08000000)
            .args(["/fi", "IMAGENAME eq larp.exe", "/fo", "csv", "/nh"])
            .output();
        if !result.is_ok_and(|out| out.status.success()
            && !String::from_utf8_lossy(&out.stdout).to_ascii_lowercase().contains("larp.exe")) {
            ui.set_status_error(true);
            ui.set_status_text("Close the game to save calibration.".into());
            ui.set_calibration_note("Close the game before saving. Use Reload to discard these edits.".into());
            return false;
        }
    }
    let id = ui.get_weapon_id();
    let values = ui.get_offsets();
    let offsets = (!ui.get_calibration_reset()).then(|| {
        std::array::from_fn(|i| values.row_data(i).expect("twelve calibration offsets"))
    });
    match calibration::save(dir, &id, offsets) {
        Ok(()) => {
            load_weapon(ui, dir, &id);
            ui.set_status_error(false);
            ui.set_status_text("Weapon calibration saved.".into());
            true
        }
        Err(e) => {
            ui.set_status_error(true);
            ui.set_status_text("Check calibration in Controls.".into());
            ui.set_calibration_note(format!("{e:#}").into());
            false
        }
    }
}

fn wire_controls(ui: &MainWindow, cfg: Arc<Mutex<LauncherConfig>>) {
    ui.set_limits(VecModel::from_slice(&calibration::LIMITS));
    let weak = ui.as_weak();
    let dir = cfg.lock().unwrap().install_dir.clone();
    let folder = dir.clone();
    ui.on_load_weapon(move |id| {
        if let Some(ui) = weak.upgrade() { load_weapon(&ui, &folder, &id); }
    });
    let weak = ui.as_weak();
    let folder = dir.clone();
    ui.on_save_weapon(move || {
        if let Some(ui) = weak.upgrade() { persist_weapon(&ui, &folder); }
    });
    let weak = ui.as_weak();
    ui.on_reset_weapon(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_offsets(VecModel::from_slice(&calibration::DEFAULT));
        ui.set_calibration_reset(true);
        ui.set_calibration_dirty(true);
        ui.set_calibration_note("Save to remove this weapon’s custom calibration, or Reload to undo.".into());
    });
    let weak = ui.as_weak();
    ui.on_open_controls(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut c = cfg.lock().unwrap();
        let selected = handling_selection(&ui);
        let merged = c.refresh_handling(selected);
        for (i, current) in c.handling.iter_mut().enumerate() {
            if selected[i] == *current { *current = merged[i]; }
        }
        show_handling(&ui, merged);
        drop(c);
        if ui.get_calibration_dirty() { return; }
        match calibration::profiles(&dir) {
            Ok(ids) if !ids.is_empty() => {
                let prior = ui.get_weapon_id();
                let id = ids.iter().find(|s| s.as_str() == prior.as_str()).unwrap_or(&ids[0]);
                ui.set_weapon_models(VecModel::from_slice(&ids.iter().map(|s| s.as_str().into()).collect::<Vec<_>>()));
                load_weapon(&ui, &dir, id);
            }
            result => {
                ui.set_offsets(Default::default());
                ui.set_weapon_models(Default::default());
                ui.set_calibration_note(result.err().map_or_else(|| "No saved profiles.".into(), |e| format!("{e:#}").into()));
            }
        }
    });
}

fn sync_cfg_to_ui(cfg: &LauncherConfig, ui: &MainWindow) {
    ui.set_install_dir(cfg.install_dir.to_string_lossy().into_owned().into());
    ui.set_game_dir(cfg.game_dir.clone().into());
    ui.set_game_dir_ok(game_dir_valid(&cfg.game_dir));
    ui.set_has_larp_exe(cfg.has_larp_exe());
    ui.set_has_puredark(cfg.has_puredark_afw());
    ui.set_has_kerosene(cfg.has_kerosene());
    ui.set_installed_version(
        if cfg.installed_version.is_empty() {
            "Not installed".to_string()
        } else {
            cfg.installed_version.clone()
        }
        .into(),
    );

    ui.set_display_mode(cfg.display_mode);
    ui.set_stereo_mode(cfg.stereo_mode);
    ui.set_nonlinear_center_index(cfg.nonlinear_center_index);
    ui.set_nonlinear_outer(cfg.nonlinear_outer);
    ui.set_nonlinear_grid(cfg.nonlinear_grid);
    ui.set_nonlinear_gaze(cfg.nonlinear_gaze);
    ui.set_reconstruction_framework(cfg.reconstruction_framework);
    sync_framegen_to_ui(cfg, ui);
    ui.set_vfov(cfg.vfov);
    ui.set_sharpness_pct(cfg.sharpness_pct);
    ui.set_skeletal_ik(cfg.skeletal_ik);
    show_handling(ui, cfg.handling);
    ui.set_motion_controls(cfg.motion_controls);
    ui.set_foveated_dlss_pct(cfg.foveated_dlss_pct);
    ui.set_foveal_scale_index(cfg.foveal_scale_index);
    ui.set_foveated_gi(cfg.foveated_gi);
    ui.set_nonlinear_gi(cfg.nonlinear_gi);
    ui.set_clarity_lod(cfg.clarity_lod);
    ui.set_clarity_history(cfg.clarity_history);
    ui.set_clarity_periphery(cfg.clarity_periphery);
    ui.set_cheeky_periph_dlaa(cfg.cheeky_periph_dlaa);
    ui.set_vrs_mode(cfg.vrs_mode);
    ui.set_adaptive_lod(cfg.adaptive_lod);
    ui.set_afw_near(cfg.afw_near);
    ui.set_afw_near_veh(cfg.afw_near_veh);
    ui.set_hybrid_reflect(cfg.hybrid_reflect);
    ui.set_dlss_nr_mode(cfg.dlss_nr_mode);
    ui.set_dlss_nr_style(cfg.dlss_nr_style);
    ui.set_rt_mode(cfg.rt_mode);
    ui.set_hair_sync(cfg.hair_sync);
    ui.set_rt_per_eye(cfg.rt_per_eye);
    ui.set_console_profile(cfg.console_profile);
    ui.set_perf_overlay(cfg.perf_overlay);
    ui.set_ipd_tenths((cfg.ipd_mm * 10.0).round() as i32);
    ui.set_roomstep(cfg.roomstep);
    ui.set_veh_tilt_pct(cfg.veh_tilt_pct);
    ui.set_level_recenter(cfg.level_recenter);
    ui.set_pitched_yaw(cfg.pitched_yaw);
    ui.set_osr_cabin(cfg.osr_cabin);
    ui.set_pose_export(cfg.pose_export);
    ui.set_skip_intro(cfg.skip_intro);

    let vr_res_idx = config::VR_RESOLUTIONS
        .iter()
        .position(|r| r.eq_ignore_ascii_case(cfg.vr_resolution.trim()))
        .unwrap_or(7) as i32;
    let flat_res_idx = config::FLAT_RESOLUTIONS
        .iter()
        .position(|r| r.eq_ignore_ascii_case(cfg.flat_resolution.trim()))
        .unwrap_or(3) as i32;
    ui.set_vr_resolution_idx(vr_res_idx);
    ui.set_flat_resolution_idx(flat_res_idx);
    ui.set_upscaler(cfg.upscaler);
    ui.set_upscaler_mode(cfg.upscaler_mode);
    ui.set_upscaler_sharpening(cfg.upscaler_sharpening);
    ui.set_texture_detail(cfg.texture_detail);
    ui.set_texture_distance(cfg.texture_distance);
    ui.set_object_detail_distance(cfg.object_detail_distance);
    ui.set_heat_haze(cfg.heat_haze);
    ui.set_frame_rate(cfg.frame_rate);
    ui.set_neural_rendering(cfg.neural_rendering);
    ui.set_neural_rendering_scale(cfg.neural_rendering_scale);
    ui.set_cpu_cores(cfg.cpu_cores);
    ui.set_cpu_workers(cfg.cpu_workers);
    ui.set_defer_lists(cfg.defer_lists);
    ui.set_mip_bias(cfg.mip_bias);
    ui.set_dlss_preset(cfg.dlss_preset);
    ui.set_rr_preset(cfg.rr_preset);
    ui.set_ram_trim(cfg.ram_trim);
}

fn sync_framegen_to_ui(cfg: &LauncherConfig, ui: &MainWindow) {
    let fg = cfg.framegen;
    let index = |values: &[i32], n| values.iter().position(|&v| v == n).unwrap() as i32;
    ui.set_framegen_backend_idx(index(&config::FG_BACKENDS, fg.backend));
    ui.set_framegen_multiplier_idx(fg.multiplier - 2);
    ui.set_ofa_resolution_idx(index(&config::OFA_RESOLUTIONS, fg.ofa_resolution));
    ui.set_alternate_output_idx(cfg.alternate.output_index());
    ui.set_native_output_idx(cfg.native_output_index());
    ui.set_alternate_resolution_idx(index(&config::OFA_RESOLUTIONS, cfg.alternate.resolution));
    ui.set_dlss_fg_mult(i32::from(cfg.fps_lock == 2));
}

fn sync_vr_preferences(ui: &MainWindow, cfg: &mut LauncherConfig) {
    let framegen = FrameGeneration::from_indices(
        ui.get_framegen_backend_idx(), ui.get_framegen_multiplier_idx(),
        ui.get_ofa_resolution_idx(),
    );
    let alternate = config::AlternateAer::from_indices(
        ui.get_alternate_output_idx(), ui.get_alternate_resolution_idx(),
    );
    cfg.handling = cfg.refresh_handling(handling_selection(ui));
    show_handling(ui, cfg.handling);
    cfg.sync_hair_preference(ui.get_hair_sync());
    cfg.sync_rt_preference(ui.get_rt_per_eye());
    cfg.sync_native_output(ui.get_native_output_idx());
    ui.set_hair_sync(cfg.hair_sync);
    ui.set_rt_per_eye(cfg.rt_per_eye);
    cfg.sync_vr_preferences(
        ui.get_stereo_mode(), ui.get_reconstruction_framework(),
        framegen, ui.get_dlss_fg_mult() + 1, alternate,
    );
    ui.set_stereo_mode(cfg.stereo_mode);
    ui.set_reconstruction_framework(cfg.reconstruction_framework);
    sync_framegen_to_ui(cfg, ui);
}

fn read_ui_into_cfg(ui: &MainWindow, cfg: &mut LauncherConfig) {
    cfg.game_dir = ui.get_game_dir().to_string();
    cfg.display_mode = ui.get_display_mode();
    cfg.nonlinear_center_index = ui.get_nonlinear_center_index();
    cfg.nonlinear_outer = ui.get_nonlinear_outer();
    cfg.nonlinear_grid = ui.get_nonlinear_grid();
    cfg.nonlinear_gaze = ui.get_nonlinear_gaze();
    sync_vr_preferences(ui, cfg);
    cfg.vfov = ui.get_vfov();
    cfg.sharpness_pct = ui.get_sharpness_pct();
    cfg.skeletal_ik = ui.get_skeletal_ik();
    cfg.motion_controls = ui.get_motion_controls();
    cfg.foveated_dlss_pct = ui.get_foveated_dlss_pct();
    cfg.foveal_scale_index = ui.get_foveal_scale_index();
    cfg.foveated_gi = ui.get_foveated_gi();
    cfg.nonlinear_gi = ui.get_nonlinear_gi();
    cfg.clarity_lod = ui.get_clarity_lod();
    cfg.clarity_history = ui.get_clarity_history();
    cfg.clarity_periphery = ui.get_clarity_periphery();
    cfg.cheeky_periph_dlaa = ui.get_cheeky_periph_dlaa();
    cfg.vrs_mode = ui.get_vrs_mode();
    cfg.adaptive_lod = ui.get_adaptive_lod();
    cfg.afw_near = ui.get_afw_near();
    cfg.afw_near_veh = ui.get_afw_near_veh();
    cfg.hybrid_reflect = ui.get_hybrid_reflect();
    cfg.dlss_nr_mode = ui.get_dlss_nr_mode();
    cfg.dlss_nr_style = ui.get_dlss_nr_style();
    cfg.rt_mode = ui.get_rt_mode();
    cfg.console_profile = ui.get_console_profile();
    cfg.perf_overlay = ui.get_perf_overlay();
    cfg.ipd_mm = ui.get_ipd_tenths() as f32 / 10.0;
    cfg.roomstep = ui.get_roomstep();
    cfg.veh_tilt_pct = ui.get_veh_tilt_pct();
    cfg.level_recenter = ui.get_level_recenter();
    cfg.pitched_yaw = ui.get_pitched_yaw();
    cfg.osr_cabin = ui.get_osr_cabin();
    cfg.pose_export = ui.get_pose_export();
    cfg.skip_intro = ui.get_skip_intro();

    let vr_idx = config::sync_vr_resolution(&cfg.vr_resolution, ui.get_vr_resolution_idx());
    cfg.vr_resolution = config::VR_RESOLUTIONS[vr_idx].to_owned();
    ui.set_vr_resolution_idx(vr_idx as i32);
    cfg.flat_resolution = config::FLAT_RESOLUTIONS
        .get(ui.get_flat_resolution_idx() as usize)
        .copied()
        .unwrap_or("2560x1440")
        .to_string();
    cfg.upscaler = ui.get_upscaler();
    cfg.upscaler_mode = ui.get_upscaler_mode();
    cfg.upscaler_sharpening = ui.get_upscaler_sharpening();
    cfg.texture_detail = ui.get_texture_detail();
    cfg.texture_distance = ui.get_texture_distance();
    cfg.object_detail_distance = ui.get_object_detail_distance();
    cfg.heat_haze = ui.get_heat_haze();
    cfg.frame_rate = ui.get_frame_rate();
    cfg.neural_rendering = ui.get_neural_rendering();
    cfg.neural_rendering_scale = ui.get_neural_rendering_scale();
    cfg.cpu_cores = ui.get_cpu_cores();
    cfg.cpu_workers = ui.get_cpu_workers();
    cfg.defer_lists = ui.get_defer_lists();
    cfg.mip_bias = ui.get_mip_bias();
    cfg.dlss_preset = ui.get_dlss_preset();
    cfg.rr_preset = ui.get_rr_preset();
    cfg.ram_trim = ui.get_ram_trim();
}

fn trigger_update_check(
    ui_weak: slint::Weak<MainWindow>,
    latest_store: Arc<Mutex<Option<ReleaseInfo>>>,
    installed_ver: String,
    has_kerosene: bool,
    kerosene_ver: String,
) {
    if let Some(ui) = ui_weak.upgrade() {
        ui.set_latest_version("Checking...".into());
        ui.set_status_error(false);
        ui.set_status_text("Checking GitHub for the latest LARP-VR & Kerosene releases...".into());
    }
    std::thread::spawn(move || {
        let res = fetch_latest_release();
        let k_tag = if has_kerosene {
            fetch_latest_kerosene_tag().ok()
        } else {
            None
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let k_avail = match (&k_tag, has_kerosene) {
                (Some(latest), true) => is_update_available(&kerosene_ver, latest),
                _ => false,
            };
            if let Some(latest) = k_tag.as_ref() {
                ui.set_kerosene_latest_version(latest.clone().into());
            }
            ui.set_kerosene_update_available(k_avail);
            match res {
                Ok(info) => {
                    let avail = is_update_available(&installed_ver, &info.tag);
                    let size_mb = info.size_bytes as f64 / (1024.0 * 1024.0);
                    let header = format!(
                        "{}  ({:.1} MB)\n\n{}",
                        info.title,
                        size_mb,
                        info.notes.trim()
                    );
                    ui.set_latest_version(info.tag.clone().into());
                    ui.set_release_notes(header.into());
                    ui.set_update_available(avail);
                    ui.set_status_error(false);
                    let status = match (avail, k_avail, k_tag.as_deref()) {
                        (true, true, Some(kt)) => {
                            format!("Updates available: LARP-VR {} & Kerosene {kt}!", info.tag)
                        }
                        (true, _, _) => format!("New release {} available on GitHub!", info.tag),
                        (false, true, Some(kt)) => {
                            format!("LARP-VR up to date ({}) — Kerosene {kt} update available!", info.tag)
                        }
                        _ => format!("Up to date ({})", info.tag),
                    };
                    ui.set_status_text(status.into());
                    *latest_store.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
                }
                Err(e) => {
                    *latest_store.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    ui.set_latest_version("Offline".into());
                    ui.set_release_notes(format!("Could not check GitHub releases:\n{e:#}").into());
                    ui.set_update_available(false);
                    ui.set_status_error(true);
                    ui.set_status_text(format!("Update check failed: {e}").into());
                }
            }
        });
    });
}

fn restrict_launcher_dll_search() {
    // Adapted from skuza-oss/vodka v0.8.1 (b6eba2c4): keep mod proxy DLLs
    // (such as ViceHook's xinput1_4.dll or winmm.dll) beside the launcher from
    // loading into the launcher process itself. Child larp.exe keeps normal DLL search.
    #[cfg(windows)]
    unsafe {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetDefaultDllDirectories(directory_flags: u32) -> i32;
        }
        const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

fn main() -> Result<(), slint::PlatformError> {
    restrict_launcher_dll_search();
    cleanup_old_launcher();
    let ui = MainWindow::new()?;
    let cfg = Arc::new(Mutex::new(LauncherConfig::load()));
    let latest_release: Arc<Mutex<Option<ReleaseInfo>>> = Arc::new(Mutex::new(None));

    {
        let c = cfg.lock().unwrap();
        sync_cfg_to_ui(&c, &ui);
    }

    wire_controls(&ui, cfg.clone());

    // Automatic GitHub release check on startup
    {
        let (installed, has_k, k_ver) = {
            let c = cfg.lock().unwrap();
            (c.installed_version.clone(), c.has_kerosene(), c.kerosene_version())
        };
        trigger_update_check(ui.as_weak(), latest_release.clone(), installed, has_k, k_ver);
    }

    // Browse game folder
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        ui.on_browse_game_dir(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            if let Some(folder) = rfd::FileDialog::new()
                .set_title("Select folder containing game_scarlett_master.exe")
                .pick_folder()
            {
                let norm = normalize_game_dir(&folder.to_string_lossy());
                let path_str = norm.to_string_lossy().into_owned();
                let valid = game_dir_valid(&path_str);
                ui.set_game_dir(path_str.clone().into());
                ui.set_game_dir_ok(valid);
                let mut c = cfg.lock().unwrap();
                c.game_dir = path_str;
                if valid {
                    sync_vr_preferences(&ui, &mut c);
                    let _ = c.save();
                    ui.set_status_error(false);
                    ui.set_status_text("Game folder verified and saved.".into());
                } else {
                    ui.set_status_error(true);
                    ui.set_status_text("game_scarlett_master.exe not found in selected folder.".into());
                }
            }
        });
    }

    // Manual update check
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        let latest = latest_release.clone();
        ui.on_check_updates(move || {
            let (installed, has_k, k_ver) = {
                let c = cfg.lock().unwrap();
                (c.installed_version.clone(), c.has_kerosene(), c.kerosene_version())
            };
            trigger_update_check(ui_weak.clone(), latest.clone(), installed, has_k, k_ver);
        });
    }

    // Download & install/update from GitHub
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        let latest = latest_release.clone();
        ui.on_install_update(move || {
            let Some(rel) = latest.lock().unwrap().clone() else {
                return;
            };
            let install_dir = cfg.lock().unwrap().install_dir.clone();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_busy_updating(true);
                ui.set_update_progress(0.0);
                ui.set_update_progress_text(format!("Starting download of {}...", rel.tag).into());
                ui.set_status_error(false);
                ui.set_status_text(format!("Updating to {}...", rel.tag).into());
            }
            let ui_weak2 = ui_weak.clone();
            let cfg2 = cfg.clone();
            std::thread::spawn(move || {
                let ui_prog = ui_weak2.clone();
                let res = download_and_install(&rel, &install_dir, move |frac, msg| {
                    let ui_p = ui_prog.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_p.upgrade() {
                            ui.set_update_progress(frac);
                            ui.set_update_progress_text(msg.into());
                        }
                    });
                });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak2.upgrade() else { return };
                    ui.set_busy_updating(false);
                    match res {
                        Ok(launcher_updated) => {
                            let mut c = cfg2.lock().unwrap();
                            c.installed_version = rel.tag.clone();
                            ui.set_installed_version(rel.tag.clone().into());
                            ui.set_has_larp_exe(c.has_larp_exe());
                            ui.set_has_puredark(c.has_puredark_afw());
                            ui.set_update_available(false);
                            ui.set_status_error(false);
                            if launcher_updated {
                                ui.set_status_text(
                                    format!("Updated to {}! Restarting launcher...", rel.tag)
                                        .into(),
                                );
                                if let Ok(exe) = std::env::current_exe() {
                                    if std::process::Command::new(&exe).spawn().is_ok() {
                                        let _ = slint::quit_event_loop();
                                    } else {
                                        ui.set_status_text(
                                            format!(
                                                "Updated to {}! Please restart the launcher.",
                                                rel.tag
                                            )
                                            .into(),
                                        );
                                    }
                                }
                            } else {
                                ui.set_status_text(
                                    format!(
                                        "Successfully installed {} (shader cache preserved).",
                                        rel.tag
                                    )
                                    .into(),
                                );
                            }
                        }
                        Err(e) => {
                            ui.set_status_error(true);
                            ui.set_status_text(format!("Update failed: {e:#}").into());
                        }
                    }
                });
            });
        });
    }

    // Install PureDark AFW plugin
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        ui.on_install_puredark(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let c = cfg.lock().unwrap();
            match launch::run_puredark_installer(&c) {
                Ok(()) => {
                    ui.set_status_error(false);
                    ui.set_status_text("Launched PureDark AFW plugin installer window.".into());
                }
                Err(e) => {
                    ui.set_status_error(true);
                    ui.set_status_text(format!("{e}").into());
                }
            }
        });
    }

    // Install / Remove optional Kerosene mod menu (kerosene.gg / ViceHook)
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        ui.on_install_kerosene(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let (install_dir, installed) = {
                let c = cfg.lock().unwrap();
                (c.install_dir.clone(), c.has_kerosene())
            };
            let k_update = ui.get_kerosene_update_available();
            if installed && !k_update {
                match remove_kerosene(&install_dir) {
                    Ok(()) => {
                        ui.set_has_kerosene(false);
                        ui.set_kerosene_update_available(false);
                        ui.set_status_error(false);
                        ui.set_status_text("Removed Kerosene & ViceHook from install folder.".into());
                    }
                    Err(e) => {
                        ui.set_status_error(true);
                        ui.set_status_text(format!("Failed to remove Kerosene: {e:#}").into());
                    }
                }
                return;
            }
            ui.set_busy_updating(true);
            ui.set_update_progress(0.05);
            ui.set_update_progress_text("Preparing Kerosene install...".into());
            ui.set_status_error(false);
            ui.set_status_text("Downloading Kerosene mod menu (kerosene.gg)...".into());

            let ui_weak_bg = ui_weak.clone();
            std::thread::spawn(move || {
                let res = install_kerosene(&install_dir, |frac, msg| {
                    let ui_p = ui_weak_bg.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_p.upgrade() {
                            ui.set_update_progress(frac);
                            ui.set_update_progress_text(msg.into());
                        }
                    });
                });
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = ui_weak_bg.upgrade() else { return };
                    ui.set_busy_updating(false);
                    match res {
                        Ok(tag) => {
                            ui.set_has_kerosene(true);
                            ui.set_kerosene_update_available(false);
                            ui.set_kerosene_latest_version(tag.clone().into());
                            ui.set_status_error(false);
                            ui.set_status_text(
                                format!("Installed Kerosene {tag}! Press F4 in-game to open.")
                                    .into(),
                            );
                        }
                        Err(e) => {
                            ui.set_status_error(true);
                            ui.set_status_text(format!("Kerosene install failed: {e:#}").into());
                        }
                    }
                });
            });
        });
    }

    // Refresh on opening Graphics without discarding an unsaved checkbox change.
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        ui.on_refresh_hair_sync(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut c = cfg.lock().unwrap();
            let selected = ui.get_hair_sync();
            if selected == c.hair_sync {
                c.sync_hair_preference(selected);
                ui.set_hair_sync(c.hair_sync);
            }
        });
    }

    // Save settings
    {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        ui.on_save_settings(move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut c = cfg.lock().unwrap();
            if !persist_weapon(&ui, &c.install_dir) { return; }
            read_ui_into_cfg(&ui, &mut c);
            ui.set_game_dir_ok(game_dir_valid(&c.game_dir));
            match c.save() {
                Ok(()) => {
                    ui.set_status_error(false);
                    ui.set_status_text("All VR and graphics settings saved.".into());
                }
                Err(e) => {
                    ui.set_status_error(true);
                    ui.set_status_text(format!("Failed to save settings: {e:#}").into());
                }
            }
        });
    }

    // Launch in VR / Flatscreen
    for vr_mode in [true, false] {
        let ui_weak = ui.as_weak();
        let cfg = cfg.clone();
        let handler = move || {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut c = cfg.lock().unwrap();
            if !persist_weapon(&ui, &c.install_dir) { return; }
            read_ui_into_cfg(&ui, &mut c);
            ui.set_game_dir_ok(game_dir_valid(&c.game_dir));
            match launch::launch_game(&c, vr_mode) {
                Ok(()) => {
                    ui.set_status_error(false);
                    ui.set_status_text(
                        if vr_mode {
                            "Launched in VR! Put on your headset."
                        } else {
                            "Launched in Flatscreen mode."
                        }
                        .into(),
                    );
                }
                Err(e) => {
                    ui.set_status_error(true);
                    ui.set_status_text(format!("Launch failed: {e:#}").into());
                }
            }
        };
        if vr_mode {
            ui.on_launch_vr(handler);
        } else {
            ui.on_launch_flat(handler);
        }
    }

    // Utility buttons
    ui.on_open_vr_log(|| {
        let log_path = local_app_data_larp().join("vr.log");
        if log_path.is_file() {
            launch::open_path_in_explorer(&log_path);
        } else {
            launch::open_path_in_explorer(&local_app_data_larp());
        }
    });
    ui.on_open_data_dir(|| {
        launch::open_path_in_explorer(&local_app_data_larp());
    });

    ui.run()
}

#[cfg(test)]
#[test]
#[ignore = "requires an interactive desktop for the Slint window backend"]
fn controls_tab_syncs_with_f10_and_calibration() {
    let dir = tempfile::tempdir().unwrap();
    let ui = MainWindow::new().unwrap();
    let mut c = LauncherConfig::load();
    c.install_dir = dir.path().to_owned();
    let original = c.handling;
    let cfg = Arc::new(Mutex::new(c));
    sync_cfg_to_ui(&cfg.lock().unwrap(), &ui);
    wire_controls(&ui, cfg.clone());
    ui.invoke_open_controls();
    ui.set_active_tab(3);
    assert_eq!(handling_selection(&ui), original);
    assert_eq!(ui.get_weapon_models().row_count(), 9);
    assert_eq!(ui.get_offsets().row_count(), 12);
    assert_eq!(ui.get_offsets().row_data(0), Some(45));
    ui.set_two_hand_grab(1);
    ui.set_weapon_recoil(3);
    ui.invoke_open_controls();
    assert_eq!(ui.get_two_hand_grab(), 1);
    assert_eq!(ui.get_weapon_recoil(), 3);
    let id = ui.get_weapon_id();
    ui.get_offsets().set_row_data(7, 47);
    ui.set_calibration_dirty(true);
    ui.invoke_save_weapon();
    assert!(!ui.get_calibration_dirty(), "{}", ui.get_calibration_note());
    assert_eq!(calibration::load(dir.path(), &id).unwrap()[7], 47);
    ui.invoke_reset_weapon();
    assert!(ui.get_calibration_dirty());
    ui.invoke_save_weapon();
    assert_eq!(calibration::load(dir.path(), &id).unwrap(), calibration::DEFAULT);
}
