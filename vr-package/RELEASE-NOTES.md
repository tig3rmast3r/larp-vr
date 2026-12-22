## LARP VR v0.9.30

This release adds OSR reconstruction and NVIDIA Optical Flow frame generation to the standard renderer. Existing PureDark AFW profiles keep AFW selected.

## Where to find PureDark AFW

The launcher and F10 menu now group AFW and OSR under **Reconstruction**. To keep the previous rendering methods, use these settings.

| Previous mode | Stereo Projection Mode | Reconstruction Framework | Frame Generation |
| --- | --- | --- | --- |
| AER + PureDark AFW | AER + Reconstruction | AFW | Off |
| AER + PureDark AFW + DLSS FG | AER + Reconstruction + FrameGen | AFW | DLSS FrameGen |

Use **Install AFW** in the launcher if you need the separate PureDark plugin. **AFW ✓** means it is installed.

**Nonlinear AFW + DLSS FG** remains a separate experimental launcher option. Both executables are included. Restart from the launcher to switch into or out of nonlinear rendering. The new OSR, OFA and per-eye history options apply to the standard renderer.

## Rendering options

- **OSR** reconstructs the missing eye without requiring the PureDark plugin. Switch between AFW and OSR in **F10 → VR → Reconstruction Framework**. Close the menu and allow a few frames for the new history to build. An optional cabin correction is available for first-person driving.
- **OFA** uses NVIDIA Optical Flow on supported GPUs. Choose 2×, 3× or 4× and 25% or 50% input resolution. DLSS FrameGen remains available at 2× or 3×. DLSS 3× requires a supported RTX 50 series GPU.
- **Per-eye lighting history** separates global illumination and reflections for AER and synced stereo. This optional setting disables deferred command lists while active and requires a restart.
- **Auto (OpenXR headset)** uses the headset’s recommended resolution at startup and falls back to 2688×2496 if unavailable. There is also a fixed 2880×2672 Balanced+ preset. The launcher preserves resolution changes made in F10.

## Stereo alignment and controls

- Standard rendering modes now use the individual left and right fields of view reported by OpenXR to address excessive horizontal separation in the scene and menus. This follows the same approach as nonlinear rendering.
- Fixed cases where buttons or sticks could stay blocked after closing F10. The menu recognizes the VR B button, releasing a modifier no longer sends an unintended X press, and interrupted OpenXR frames clear stale input.
- Added optional level recentering and third-person rotation adjustments for players who use stick pitch.
- Restored launcher installation checkmarks, added custom data and log paths, and improved OpenXR loader checks. Experimental [Proton OpenXR instructions](https://github.com/egaliTechnology/larp-vr/blob/v0.9.30/linux/README.md) are available for Linux users.

## Installation

Download **larp-vr-v0.9.30-standalone-win64.zip**, extract the entire archive, run **LarpVRLauncher.exe**, and select your own Game folder. The separate launcher download is for existing installations. To update manually, close the game and launcher first. Back up any customized bindings.ini or RealVR.ini before extracting over your existing folder. Keep your shader cache, mods and PureDark plugin.

Thanks to @CeleryMan3, @tig3rmast3r and @goingafk for contributions adapted from #8, #17–#27 and #29.

[Full changelog](https://github.com/egaliTechnology/larp-vr/compare/v0.9.29...v0.9.30)
