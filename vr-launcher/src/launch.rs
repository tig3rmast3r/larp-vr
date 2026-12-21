use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::{GAME_EXE, LauncherConfig, data_dir, normalize_game_dir};

pub fn launch_game(cfg: &LauncherConfig, vr_mode: bool) -> Result<()> {
    let larp_exe = cfg.install_dir.join("larp.exe");
    if !larp_exe.is_file() {
        bail!(
            "larp.exe not found in {}. Click Install / Update first.",
            cfg.install_dir.display()
        );
    }
    let game_dir = normalize_game_dir(&cfg.game_dir);
    let game_exe = game_dir.join(GAME_EXE);
    if !game_exe.is_file() {
        bail!(
            "{GAME_EXE} not found in {}. Select your game folder first.",
            game_dir.display()
        );
    }

    cfg.save_for_mode(vr_mode)
        .context("Failed to save settings before launch")?;

    let mut cmd = Command::new(&larp_exe);
    cmd.current_dir(&cfg.install_dir)
        .arg("run")
        .arg(&game_exe)
        .arg("--execute");

    // Bundled shaders & upscaler runtimes
    let shader_dir = cfg.install_dir.join("shader-replace");
    if shader_dir.is_dir() {
        cmd.env("LARP_SHADER_REPLACE", &shader_dir);
    }
    let dlss_dir = cfg.install_dir.join("dlss");
    if dlss_dir.is_dir() {
        cmd.env("LARP_DLSS_PATH", &dlss_dir);
    }
    let fsr_dir = cfg.install_dir.join("fsr");
    if fsr_dir.is_dir() {
        cmd.env("LARP_FSR_PATH", &fsr_dir);
    }

    cmd.env("LARP_DATA_DIR", data_dir());
    cmd.env("LARP_TITLE_WATCHDOG", "0");
    if std::env::var_os("RUST_LOG").is_none_or(|v| v.is_empty()) {
        cmd.env("RUST_LOG", "warn,larp_gpu::vr=info");
    }

    if vr_mode {
        cmd.env("LARP_VR", "1");
        cmd.env("LARP_VR_HEAD", "1");
        cmd.env("LARP_VR_MAX_EYE", "auto");
        cmd.env("LARP_VR_FOV", "auto");
        cmd.env("LARP_VR_ROOMSTEP", if cfg.roomstep { "1" } else { "0" });
        cmd.env(
            "LARP_VR_VEH_TILT",
            format!("{:.2}", cfg.veh_tilt_pct as f32 / 100.0),
        );
        if cfg.pose_export {
            cmd.env("LARP_VR_POSE_EXPORT", "1");
        }
    } else {
        cmd.env("LARP_VR", "0");
    }

    let defer_lists = match cfg.defer_lists {
        1 => "0",
        2 => "auto",
        _ => "1",
    };
    cmd.env("LARP_DEFER_LISTS", defer_lists);

    let mip_bias = match cfg.mip_bias {
        1 => "auto",
        2 => "-1.0",
        3 => "-1.5",
        4 => "-2.0",
        5 => "off",
        _ => "auto-soft",
    };
    cmd.env("LARP_MIP_BIAS", mip_bias);

    let ram_trim = match cfg.ram_trim {
        1 => "1",
        2 => "0",
        _ => "auto",
    };
    cmd.env("LARP_RAM_TRIM", ram_trim);

    cmd.env("LARP_ANISOTROPY", "16");

    let dlss_preset = match cfg.dlss_preset {
        1 => "K",
        2 => "L",
        _ => "M",
    };
    cmd.env("LARP_DLSS_PRESET", dlss_preset);

    // Enable mimalloc 2 MB Large OS Pages on systems with > 16 GiB RAM (safe fallback if
    // SeLockMemoryPrivilege is not granted; adapted from larp-more-better v0.8.0).
    if system_ram_gb() > 16 && std::env::var_os("MIMALLOC_ALLOW_LARGE_OS_PAGES").is_none() {
        cmd.env("MIMALLOC_ALLOW_LARGE_OS_PAGES", "1");
    }

    if cfg.skip_intro {
        cmd.arg("--").arg("-skipToIIS");
    }

    cmd.spawn()
        .with_context(|| format!("Failed to start {}", larp_exe.display()))?;
    Ok(())
}

pub fn run_puredark_installer(cfg: &LauncherConfig) -> Result<()> {
    let script = cfg.install_dir.join("Install-PureDark-AFW.cmd");
    if !script.is_file() {
        bail!(
            "Install-PureDark-AFW.cmd not found in {}",
            cfg.install_dir.display()
        );
    }
    Command::new("cmd")
        .current_dir(&cfg.install_dir)
        .args(["/C", "start", "", "cmd", "/C"])
        .arg(&script)
        .spawn()
        .context("Failed to start PureDark AFW installer")?;
    Ok(())
}

pub fn open_path_in_explorer(path: &std::path::Path) {
    let _ = Command::new("explorer").arg(path).spawn();
}

#[cfg(windows)]
fn system_ram_gb() -> u64 {
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut ms = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) } != 0 {
        ms.ull_total_phys / (1024 * 1024 * 1024)
    } else {
        0
    }
}

#[cfg(not(windows))]
fn system_ram_gb() -> u64 {
    0
}
