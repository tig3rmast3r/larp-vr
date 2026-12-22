# Larp VR (`larp-vr`) — Standalone PCVR Mod

A standalone PCVR (**OpenXR 1.0 + DirectX 12**) stereoscopic VR mod, rebased on **[VODKA (`skuza-oss/vodka` v0.7.3)](https://github.com/skuza-oss/vodka/releases/tag/v0.7.3)** / **Larp (`larp`)** and inspired by **[VIVR (`thenayr/vivr`)](https://github.com/thenayr/vivr)**.

> **No game files are included.** Supply your own game files (`Game` folder). The core components — `larp.exe`, DirectX 12 Agility SDK, all 4 NVIDIA-signed DLSS DLLs (SR, RR, FG, DLSS 5 NR), AMD FSR 3.1.6, and replacement shaders — are bundled in the standalone release zip.

---

## Headset resolution

Select **Auto (OpenXR headset)** under **VR Output Resolution**, or **Auto (OpenXR)** in F10 → VR → Resolution. At the next launch the game queries OpenXR and uses the larger recommendation along each axis for both eyes. The headset must be connected and the runtime ready. If the recommendation is unavailable or unsupported, that launch uses 2688×2496 and records the reason in the VR log. The saved choice stays on Auto.

The fixed sizes, flat mode and upscaler setting are independent. An explicit `LARP_RESOLUTION` takes precedence for the current launch.

## Updating to v0.9.30

Close the game and launcher, back up custom bindings.ini and RealVR.ini files, and extract the full standalone ZIP over your installation. Keep your existing shader cache and PureDark plugin. See [release notes](https://github.com/egaliTechnology/larp-vr/releases/tag/v0.9.30) for the new mode names.

Lucia tracking has been tested with simulated alternate skeletons. In-game confirmation is pending. Hybrid can still show judder in some interiors.

## AER reconstruction

The launcher still runs Nonlinear AFW + DLSS FG from its separate executable. To carry that build forward, pass `-NonlinearPackage` with the path to a trusted dual-executable release ZIP when running `Build-Standalone-Zip.ps1`. Select regular AER to use OSR, OFA or per-eye histories. The launcher remembers those choices while the nonlinear executable runs.

The launcher's optional **OSR cabin correction** applies to first-person vehicles. It starts enabled, as do level recenter and third-person view rotation. Turn each off in the launcher or set its environment variable to 0 for direct launches. Existing preferences are preserved.

In the launcher's VR page, select **AER + Reconstruction** (mode 2) or **AER + Reconstruction + FrameGen** (mode 5). Immediately below, choose **AFW** or **OSR** under **Reconstruction Framework**. Older profiles use AFW until a different choice is saved. You can also switch in **F10 → VR → Reconstruction Framework** during play. Confirm the choice and close the menu. The display worker finishes the current submission and starts fresh reconstruction and interpolation histories. Allow a few real frames for warm-up. Your generator, multiplier and quality stay selected. The choice is saved for the next launch.

OSR comes with this build. Keep `ofxr_osr.dll` and `RealVR.ini` beside `larp.exe`. No separate OFXR installation, OpenXR layer or PureDark provider is needed for OSR. The [OSR source and offline build instructions](vr-package/osr/src/README.md) are included. It receives the same HUD-free color, raw motion and depth as the AFW input. After two continuous alternating frames, check `vr.log` for `history=0x7` and `osr=true`. Gaps restart the history. During warm-up the worker displays real eyes.

**F10 → VR → AER motion recovery** is an experimental live setting for AFW, OSR and Alternate AER with DLSS Super Resolution. It starts on. Toggle it in a fixed scene while following a moving object. The renderer retries same-eye motion only where the usual camera reprojection failed, both raw vectors exist, and neighbouring pixels agree in depth and motion. The first-person cabin correction stays independent. Compare the outline of the object and the background as they separate. The switch leaves the native AFW and OSR inputs unchanged.

For **Alternate AER (OFXR)** (mode 8), select **AER Output** on the VR page of the launcher or in F10. The simulation advances on every eye render. Each eye has its own optical flow history. The runtime keeps the real eye at the target time, fills the other eye from its previous and next real images, and adds the HUD afterward. This requires one later eye render to complete the stereo image. The headset receives each eye's render orientation for timewarp.

- **OFA 1x** and **Hybrid 1x** complete one stereo image per game frame. Existing profiles keep their OFA selection.
- **Hybrid** uses the corrected motion field from DLSS Super Resolution. Each vector already spans two successive renders of the same eye. The shader tests agreement between the two warped colours and uses NVIDIA optical flow where agreement is poor. It shares one optical-flow calculation across all output samples and skips depth search. The HUD is composed separately.
- In first-person vehicles, DLSS Super Resolution checks nearby interior motion separately from the scenery in Alternate AER and AER with AFW or OSR. After three compatible renders, the correction covers surfaces within 1.35 m at the selected world scale. During turns the renderer estimates motion relative to the cabin when the observed vectors support it. Nearby surfaces with good correspondence retain their measured motion even if the overall fit is weak. Alternate Hybrid uses the same result for interpolation.
- To compare during play, open **F10 → VR → AER Output** and keep the same OFA Resolution. After a change, allow a few real frames for the histories to fill. The performance overlay distinguishes **Hybrid AER** from **OFA fallback**. The runtime checks both the DLSS recording order and the actual presentation sequence across all three eye renders. Missing or unverified motion, another upscaler without corrected vectors, or an older provider can cause fallback. The VR log counts guided and optical-only input submissions.
- **OFA 2x** and **Hybrid 2x** also insert an intermediate stereo image. The two eyes use matching quarter and three-quarter samples from consecutive intervals. The mixed image uses a half-step sample and the other eye's real image. Every sample comes directly from real input images.
- **OFA Resolution** controls the Medium flow calculation at 25% or 50%. Both eyes keep their full output dimensions. Use the bundled `ofxr_ofa.dll` with its single-eye entry point. AFW, OSR and DLSS Frame Generation are bypassed. DLSS Super Resolution remains independently available.
- Keep the upscaler hook active (for example DLSS Performance) so the runtime can identify each rendered eye. Without those labels it falls back to regular AER and suspends interpolation.
- During flat cutscenes and menus, Alternate suspends stereo interpolation and requests native 2x frame generation if enabled and supported. This applies to both output rates. At the end of the scene it releases the native generator and starts fresh eye histories with your saved OFA or Hybrid settings.
- At 90 Hz, 2x targets up to 45 alternating renders per second. Check the F9 readout and the `Alternate AER` counters in `vr.log` for actual delivery. Extra images start once both eyes have continuous history. Cuts and missing inputs restart that history.

Mode 5 interpolates the reconstructed stereo pair before the separate HUD is applied. Select **Frame Generation** in the launcher or F10 VR page. The multiplier controls how many headset intervals the game targets per real pair. At 90 Hz, 2× targets 45 fps, 3× targets 30 fps and 4× targets 22.5 fps. Actual delivery depends on GPU headroom.

| Generator | Multiplier | Settings |
| --- | --- | --- |
| OFA | 2×, 3×, 4× | NVIDIA Optical Flow, fixed Medium preset. Choose 25% or 50% input resolution. |
| DLSS FrameGen | 2×, 3× | 3× requires RTX 50 support. Existing DLSS profiles keep their multiplier. |

The [OFA provider](vr-package/framegen/src/README.md) ships as `ofxr_ofa.dll` with RGBA8 stereo inputs and the NVIDIA Optical Flow driver. No separate OFXR app or layer is needed. The real pair remains visible during startup. A missing dependency or unsupported format leaves reconstruction active. A missed stereo deadline skips both synthetic eyes together.

During stereo gameplay, OFA paces real frames at the headset refresh divided by the multiplier. Flat scenes bypass stereo OFA and keep their own presentation cadence. A late XR worker cannot reduce the divisor. A small scheduling delay can be recovered by up to 0.2 ms per frame. Longer stalls restart the clock. If the provider becomes unavailable the optical cap is released.

In `vr.log`, look for `OFA Medium` with `rc=1` and `intermediates=1`, `2` or `3`. Switching generator or quality starts new history. Mode 2 keeps only reconstruction. Kestrel Hybrid keeps its existing DLSS options.
## Per-eye ray tracing history

**Graphics & Advanced → FIX RT GI and Reflection flickering** is on by default and available for Synced Stereo, Alternate AER and both AER reconstruction modes. It keeps separate GI and reflection histories for the two eyes. In Synced Stereo the right eye traces its own screen probes while the two passes can still share world-space caches.

The launcher and **F10 → VR Adv** save the same `rt_per_eye` preference in `vr_settings.ini`. The game reads it on startup, including launches through `Launch-VR.cmd`. Restart after changing the fix or switching into a supported projection from another mode. While the fix is selected the launcher hides **Deferred Command Lists** and the game disables deferred recording automatically. Turning the fix off restores the launcher's saved choice and exposes the original RT history controls in F10.

This mode keeps the original accumulation lengths and bypasses the reflection history length override at startup. It requires the bundled temporal GI replacement and its descriptor tables. Incompatible input layouts fall back to the original pass. Set `RUST_LOG=warn,larp_gpu::xr=info` to check the GI and reflection history messages. A startup message alone does not confirm that the histories were used.

## Quick Start (Standalone — Only the Game Files Needed)

1. Start your PCVR runtime (**SteamVR**, **Virtual Desktop / VDXR**, **Meta/Oculus**, etc.) and connect your headset.
2. Download and extract **`larp-vr-v0.9.8-standalone-win64.zip`** from the [Releases](https://github.com/egaliTechnology/larp-vr/releases) page to any writable folder (you do **not** need to install Larp/VODKA or download DLSS DLLs separately).
3. Double-click **`Launch-VR.cmd`** (or drag and drop your `Game` folder onto it).
   - When using AFW, choose **Y** on first launch to download the separate PureDark plugin directly from GitHub. The installer verifies both SHA-256 checksums. You can also run **`Install-PureDark-AFW.cmd`** later. Without the plugin, native AFW runs without frame generation.
   - If placed next to your `Game\` folder, it launches immediately.
   - Otherwise, paste the path to your `Game` folder (or the game executable) once — `Launch-VR.cmd` saves it automatically to `game_path.txt` and `%LOCALAPPDATA%\larp\game_path.txt` for 1-click launches going forward.

### OpenXR loader

The host tries a nonempty `LARP_OPENXR_LOADER` override first, then the loader next to the executable, System32 and the usual Windows and SteamVR locations. A DLL missing the OpenXR entry point is skipped. Use only trusted x64 loaders. To bundle a verified `target\release\openxr_loader.dll`, pass `-IncludeOpenXRLoader` to `vr-package\Build-Standalone-Zip.ps1`. Default builds omit it.

### Custom data folder

When `LARP_DATA_DIR` is set, the VR launcher reads and writes the picture settings under that folder and passes the same path to the game. With no override, it uses `%LOCALAPPDATA%\larp\data`. The VR configuration and shader cache keep their usual locations. The launcher also respects an existing `RUST_LOG` filter.

## PureDark AFW for LARP VR v0.9.8

**AER + Reconstruction + FrameGen** with **AFW** is the default for new profiles. Existing profiles keep their selection. Change it in **F10 → VR → Stereo Projection**. DLSS FrameGen requires DLSS Super Resolution or DLAA and a compatible NVIDIA GPU. To upgrade, extract the standalone ZIP into a fresh folder. Your saved settings remain in `%LOCALAPPDATA%\larp`.

1. Enable DLSS Super Resolution or DLAA. Use Auto or 1/2 refresh for 2x frame generation.
2. For AFW alone, select **AER + Reconstruction** with **AFW** in **F10 → VR → Stereo Projection**. AFW starts automatically. This original mode keeps DLSS frame generation off. Switching away restores the previous choice.
3. Close the menu, enter head-tracked gameplay and check `%LOCALAPPDATA%\larp\vr.log`. The activation message and periodic `pd_afw=true` indicate that the DLL supplied the other eye. `afw=true` alone also includes native AFW. Menus and startup frames can report false.
4. Existing AER settings (stereo_mode = 2) default to AFW if the framework key is absent. The ofxr_mode setting stores the preference for other stereo modes. If an old file contains 5 or 6, the other modes start with Auto. For the v0.9.5 defaults, select **Synced Stereo (Non-AER)** and **Auto (DLSS-FG)**.

### DLSS frame generation with AFW

Choose **AER + Reconstruction + FrameGen** with **AFW** under **F10 → VR → Stereo Projection**. This is mode 5 (`LARP_VR_STEREO=afw_fg`). The original **AER + Reconstruction** with **AFW** stays at mode 2. Both hide Frame Gen / OFXR. Leave the Picture frame-generation setting alone.

The DLSS option requires the supported PureDark DLL, NVIDIA DLSS Frame Generation support and `dlss\nvngx_dlssg.dll`. Use DLSS Super Resolution or DLAA. After PureDark reconstructs a stereo pair, separate DLSS FG contexts interpolate each eye using its own depth, camera and optical flow. The game’s raw vectors go to AFW only in this step because they point to the opposite eye. The UI is applied after interpolation.

Choose 2× or 3× in **Multiplier**. The second choice needs an RTX 50 GPU. Extra interpolation can increase latency and memory use.

In head-tracked gameplay, check `%LOCALAPPDATA%\larp\vr.log` for **post-AFW DLSS FG** and an increasing `midpoints=` count. The older `fg=0` value tracks the pre-AFW generator, which stays off. Menus, missing guides, resets and discontinuities can skip interpolation. If initialization or evaluation fails, the renderer continues with AFW. Select mode 2 to disable interpolation at any time.

For developers, run the ignored `combined_gpu_readback` test on a compatible GPU with the supported plugin beside the test executable and `LARP_DLSS_PATH` pointing to the DLSS directory. Set `LARP_TEST_FULL_SIZE=1` for 3072 × 2848 or `LARP_TEST_STILL=1` for a static edge. Run the test alone with a temporary LOCALAPPDATA so diagnostic logs stay separate.

### AFW motion and FPS update

Both AFW modes skip the extra single-depth translation after stereo reconstruction. OpenXR still handles rotational timewarp. The DLSS Super Resolution pass compensates for changes in jitter when sampling earlier movement and rejects unrelated depth at silhouettes. This does not remove trails already present in game effects, reflections or transparent surfaces.

At 72 Hz the 2× setting targets 36 game FPS while post-AFW DLSS FG is active. The limiter filters intermittent longer OpenXR intervals. In F9, the first number is game FPS. The FG number (in parentheses on the larger panel) measures distinct real and intermediate stereo pairs successfully submitted to OpenXR over roughly 0.75 seconds. Repeats are excluded. It can be less than twice the game rate. The number only appears after intermediate frames have been submitted. It cannot measure what the headset compositor ultimately displays. The same rate appears as `post_fps` in the log.

In head-tracked **Synced Stereo**, F9 reports stereo pairs per second. For example, 72 eye renders per second appear as 36 FPS and 27.8 ms per pair. The frame generation readout uses the same units. The FPS lock still controls individual game presents. AFW already delivers a stereo pair per game frame, so its rates are unchanged.

### Moving edges

The plugin receives backward motion from the current eye to the previous opposite eye. The renderer aligns depth and motion with upscaled color, rejects inconsistent samples at silhouettes and converts motion into output pixels. DLSS uses a different motion field for its same-eye history. It combines two consecutive motion samples when the previous surface matches in depth.

To reduce trails, each warp clears the previous image. Pixels that were hidden from the source eye are filled from nearby background samples. Thin geometry, transparency and newly visible surfaces can still show seams. Full-resolution depth, motion and the additional color buffer increase GPU memory use and processing time.

### Plugin compatibility

The bridge targets the x64 DLL inside [UEVR nightly AFW beta 6](https://github.com/PureDark/UEVR/releases/download/UEVR_AFW_v1.0-beta.6/UEVR-nightly_AFW_v1.0-beta.6.zip). It loads only that file by SHA-256, from the executable directory. The RE9 and Veyra interfaces differ. The DLL is a separate PureDark component. The source archive and Git patch contain only the adapter and LARP changes. Anyone building from source can extract just `PDAFWPlugin.dll` from the linked archive beside `larp.exe`. Keep the third-party binary out of public source and release packages unless you have redistribution rights.

Expected DLL SHA-256 is `5F3CFC38903AC438241A3C47CB4BC3AC329CB39B056E33A63C20045FE15336F9`.

The adapter uses [Veyra's camera layout and history handling](https://github.com/PureDark/Veyra-GTA6Stereo3D/blob/6e36d91ceef375bc9590fe156a4f1a98bf12370a/src/pipeline/G6AfwPass.cpp) as a reference and speaks the [UEVR beta 6 interface](https://github.com/PureDark/UEVR/blob/fc8de1026622d42d0d1f76c3e9c8bb0d80b11035/dependencies/pd-afwmod/include/PDAFWPlugin.h). It supplies the current game camera and a second view offset by the signed headset baseline. Raw game motion uses the previous opposite eye. A fresh sequence starts with alternate-eye warping and switches to combined warping for consecutive frames. Repeated frames reuse the result. The final LARP pass applies headset motion and UI once. A scoped command-list adapter uses rectangular copies where beta 6 requests a whole-resource copy between differently sized textures.

The plugin path requires valid reverse-Z depth, motion vectors and consecutive eye frames. A GPU pass reads the active render rectangle, converts 16-, 24- or 32-bit depth to R32_FLOAT and converts float or normalized motion vectors to R16G16_FLOAT. The PureDark inputs line in vr.log lists the source dimensions, DXGI formats, projection and signed eye separation. Unsupported inputs use native AFW when possible, then existing stereo compensation. Restart after resolution or graphics runtime changes. The DLL exposes no teardown or resize entry point. Runtime failures inside third-party code can still terminate the game.

| Log code | Meaning |
|---|---|
| -1 | DLL missing, unreadable, wrong hash or failed to load |
| -2 to -4 | Missing exports or initialization failure |
| -5 or -6 | Unsupported color format or camera |
| -7 | Queue or resolution changed. Restart the game |
| -8 or -9 | Invalid output or plugin exception |
| -10 | Input conversion shader or descriptor setup failed |
| -11 | Active render rectangle exceeds the input textures |
| -12 or -13 | Unsupported depth or motion format |

For a GPU smoke test, build `scripts/pd_readback.cpp` using the instructions in the file. Run with --moving to check direction changes, coverage and vector scale. Use --near, --far, --d24 and --d32s8 to check eye separation with converted inputs, including padded depth. It exercises the actual DLL without a headset. Headset visual quality and game performance remain unverified.


### Optional: Updating an Existing Larp/VODKA Folder
- Double-click **`Install-Over-LarpCity.cmd`** (or drag your existing folder onto it) to update `larp.exe`, `Launch-VR.cmd`, `D3D12\`, `dlss\`, `fsr\`, and `shader-replace\` (your original `larp.exe` is backed up to `larp.exe.bak`).
- Run **`Uninstall-VR.cmd`** to restore your backup at any time.

---

### Kestrel Hybrid and camera prediction

Choose either experimental mode in **F10 → VR → Stereo Projection**. Both use alternating real eye renders and need a valid depth buffer. Neither needs the PureDark DLL. These modes are independent of the older **Hybrid edge fill** switch for native AFW.

- **Kestrel Hybrid** (mode 6, `LARP_VR_STEREO=hybrid`) projects the newest eye into the opposite view using depth. The nearer surface wins where pixels overlap. To reduce side-to-side shimmer on stationary edges, Hybrid checks depth and colors in both views before reusing a matching edge from the previous real eye, adjusted for camera movement. For larger horizontal errors, Hybrid uses game motion vectors when available to locate a current-frame sample, checking surface depth and color in both eyes. Slowly moving edges can briefly lag. Uncovered pixels come from the older real view of that eye, adjusted for camera motion. Previously hidden areas can briefly show old detail. During a scene change Hybrid can reconstruct from current depth alone. If depth disappears, both eyes temporarily share one image until stereo recovers.
- **Kestrel Hybrid + DLSS FG** (mode 7, `LARP_VR_STEREO=hybrid_fg`) adds 2× DLSS frame generation independently to each reconstructed eye. Use a DLSS FG capable GPU with DLSS Super Resolution or DLAA. If generation is unavailable, Hybrid continues without generated pairs. Auto FPS lock targets half refresh while interpolation runs.
- **F10 → VR Advanced → Camera Motion Prediction** is off by default. It predicts translation and rotation for Hybrid or PureDark AFW, with or without post-reconstruction FG. It samples the center camera, removes tracked head turns and limits extrapolation to 45 ms. Try it during smooth stick turns. Turn it off if you see shimmer around nearby objects or overshoot on sudden stops.

Check `%LOCALAPPDATA%\larp\vr.log` during gameplay for `hybrid=true`, `prediction=true` and increasing `midpoints` when FG is running. The Hybrid guides log records vector availability, depth parameters and the lateral camera displacement between renders (including movement). Switching modes clears interpolation history. The default remains **AER + Reconstruction + FrameGen** with **AFW**.

This implementation adapts the [Hybrid rendering approach](https://github.com/niansi12580/kestrel-next/blob/021b70bb2b77b07370dcdbe8bb6bfc3242b89d3b/crates/kn-gpu/src/vr.rs#L1885-L1895) and [camera prediction concept](https://github.com/niansi12580/kestrel-next/blob/021b70bb2b77b07370dcdbe8bb6bfc3242b89d3b/crates/kn-gpu/src/vr/motion.rs) from Kestrel Next to LARP's D3D12 renderer.

### Optional VR controls

Open **F10 → VR** for 6DoF Motion Controls and Wrist Pitch. The other options are under **VR Advanced**. These settings save to the current VR profile. HUD follow defaults to Head. Changing them leaves the stereo selection and FPS divider intact.

| Option | How to use it |
|---|---|
| Adaptive LOD | Choose **Grass and clutter** to reduce grass distance and cull more small objects after two consecutive seconds below 96% of the native target. At 72 Hz with Auto and AFW + DLSS FG the target is 36 real FPS. Recovery takes five stable seconds per step. |
| Adaptive LOD → Grass, clutter + distance | Allows two more steps after the six grass and clutter levels. Each takes four more low-rate seconds. Object distance can drop to 80% and then 60% of the selected scale, which can cause pop-in. Individual manual field overrides take precedence. Switching off restores baseline values. Adaptive LOD pauses outside tracked gameplay and is disabled in Synced Stereo. |
| Pacing diagnostics | Every five seconds, check the timing line in `%LOCALAPPDATA%\larp\vr.log`. It records real eye copies per second (two per pair in Synced Stereo), estimated missing intervals in OpenXR predicted times, CPU worker times in microseconds including waits after frame acquisition, over-budget counts and detail tier. Every 90 submissions the log also samples cumulative per-eye RT history counters and OFA CPU submission times including waits. A busy RT counter may read None. Compare counter differences over successive samples. Physical scanout and GPU execution time require separate measurements. |
| HUD follow | **Head** keeps the existing HUD. **Lazy** holds the interface during small turns and follows larger ones. **Room** anchors it to the recentered direction and can move it outside your view. Use F8 to recenter. Only the separately captured gameplay UI moves. Baked-in prompts and the F9 overlay can stay put. |
| Disable AFW up close | PureDark AFW with or without DLSS FG. Off by default. Try 0.75 m to keep the previous real view of each eye for hands and nearby objects. The distance applies to everything within that view depth. Faster movements may show alternating-eye judder. Kestrel and native AFW fallback are unaffected. |
| Hybrid edge fill | Experimental. On the native AFW fallback, compare old-eye depth to nearby current background samples at stereo edges. May produce seams. PureDark reconstruction bypasses this pass. |
| 6DoF Motion Controls | Experimental skeletal IK. Enable **F10 → VR → 6DoF Motion Controls** to switch to first person and save that camera preference. Switching back to third person pauses arm tracking. **Controller Aim (LT)** is a separate option. Changing characters automatically binds tracking to the active player. The mod checks arm lengths and finger branches when a model has extra joints. If tracking fails after a switch, check vr.log for “IK player rig” or “IK cannot identify”. Controller roll twists the forearm and, to a lesser extent, the upper arm. Each wrist follows its OpenXR grip position and pointing orientation on foot. Turn off VR Hand Markers for a clear view. Choose **External mod** when a body mod in `mods\` moves the arms itself: larp-vr's arm IK and Controller Aim turn off, the camera mode stays as it is, and `skeletal_ik = 2` is saved in `vr_settings.ini` so the mod can check it. |
| Wrist Pitch | Start at **Auto (0 deg)**. For controllers with a residual offset, negative values tilt both wrists downward and positive values tilt them upward in 5-degree steps. |

With first-person 6DoF Controller Aim, the game camera follows the visible model's direction when its attachment is available. The red dot shows the game camera's direction in the VR view. It disappears when that sample is unavailable. It does not predict impacts. First-person attachments retain their wrist-relative transform during movement. If a newer controller or camera pose arrives before the model is drawn, the renderer updates its wrist position and rotation together. The HUD center remains hidden while a right-hand model is attached, which can also hide prompts.

The skeletal option starts off. It replaces the earlier glove overlay. The old tracked_hands preference does not turn it on. The game animates the fingers. Separately rendered props attached to the player's hand bones inherit the solved wrist transform. The log line **skeletal IK prop follows** confirms that the renderer matched a hand attachment. The visual transform leaves gameplay and input mapping unchanged. The elbows bend down and outward. A separate first-person parent can match via a child attachment or a nearby hand socket confirmed across three distinct poses. The solver preserves arm lengths, limits shoulder movement to 12 cm and returns each untracked arm to normal animation. It does not change the existing button or aiming controls. Look for **skeletal IK palette callbacks ready** at startup and **skeletal IK active** in vr.log when a player pose has been applied. The startup message alone does not confirm tracking.

These features draw on ideas from [Kestrel Next v0.20.1](https://github.com/niansi12580/kestrel-next/tree/021b70bb2b77b07370dcdbe8bb6bfc3242b89d3b). The player palette layout, calling conventions and adapted quaternion helpers come from [Kestrel’s arm implementation](https://github.com/niansi12580/kestrel-next/blob/021b70bb2b77b07370dcdbe8bb6bfc3242b89d3b/crates/kn-hle/src/arms.rs) and [attachment layout](https://github.com/niansi12580/kestrel-next/blob/021b70bb2b77b07370dcdbe8bb6bfc3242b89d3b/crates/kn-hle/src/aimtarget.rs) under GPL-3.0-or-later. This build uses its own controller sampling, player filtering and two-bone solver.

## Key Features

- **All-in-One Standalone Package** — Bundles `larp.exe`, DirectX 12 Agility SDK, NVIDIA DLSS (Super Resolution, Ray Reconstruction, Frame Generation, and DLSS 5 Neural Rendering), AMD FSR 3.1.6, and DXIL replacement shaders.
- **Updated to VODKA v0.7.3** — Includes Radeon GPU support, background saves, camera controls, sparse alias-pool & streamed texture heap compaction (VRAM savings for 8 GB GPUs), GPU compute BC texture detiling, FIFO async submission, aligned DLSS reflection tiles, and DX12 pipeline upgrades.
- **Stereoscopic PCVR (OpenXR 1.0 + D3D12)** — Supports **AER + Reconstruction + FrameGen (AFW by default, OSR optional)**, **Kestrel Hybrid** with optional DLSS FG, **Synced Sequential**, **Alternating Eye (AER)**, **Halo-Free Depth 3D**, and **Virtual Screen** modes, with automatic live headset IPD from OpenXR, cutscene letterbox removal, and a single `FOV` slider (auto 1:1 horizontal FOV).
- **Eye-Tracked Foveated Rendering**:
  - **CheekyFoveated DLSS** — Runs DLSS (or DLAA) strictly on the eye-tracked foveal subrect with peripheral upscaling and feathering. A highlight filter automatically reduces isolated bright specks outside the sharp region and along the blend. Very small bright details can appear dimmer.
  - **Variable Rate Shading (VRS)** — Color-format-safe foveated VRS (skips integer Visibility Buffers and motion vectors to eliminate peripheral triangle artifacts).
  - **Post-Tonemap DLSS 5 Neural Rendering (DLSS-NR)** — Runs NVIDIA Feature 18 on the display-referred, HUDless sRGB buffer for accurate colors, sharp untouched UI, and eye-tracked foveation.
- **Smooth VR DLSS Frame Generation** — Per-eye GPU-fence-anchored pacing and bit-exact eye tagging; selecting DLSS-FG in `F10 → VR` automatically enables DLSS Frame Generation in the main Picture settings.
- **Clean Ray Tracing Off Mode** — Skips BVH/TLAS builds and binds an empty TLAS with zero stale or overlaid textures.
- **First-Person Head Tracking & Vehicle Turn Follow** — Direct 1:1 head tracking with horizon stabilization and vehicle-turn view following in first person.
- **Per-Eye DLSS-SR & Pass-1 Stereo RT Reuse** — Independent per-eye DLSS-SR temporal histories with motion-vector reprojection in Synced Sequential Stereo, plus Pass-1 RT GI/shadow/reflection reuse to stop stereo shadow jumping and boost Full RT performance.
- **OpenXR Controller Haptics & Configurable D-Pad Modifier** — Full stereo rumble forwarding to VR controllers (`F10 → VR → D-Pad Modifier` chooses between `Thumbrest`, `A + B Touch`, or `Both`).
- **HMD-Matched 1.08:1 Resolutions & Console Profile Toggle** — Dedicated 1.08:1 headset aspect-ratio ladder (default `2688×2496`), adaptive One-Euro micro-jitter smoothing, and `Xbox Series X / Series S` profile toggle.
- **VR Performance Overlay (`F9`) & Quality-of-Life** — Translucent centered VR performance HUD (with accurate Frame Gen FPS), **Time of Day** toggle (Morning / Afternoon / Evening / Night), persistent `vr_settings.ini`, and optional No-Nudity filter.

---

## Controls & Shortcuts

### Keyboard & Gamepad Shortcuts
| Action | Keyboard | Xbox / PlayStation (DualSense) |
|---|---|---|
| Open / Close **VR Settings Menu** | `F10` | `View + Menu` (`Create + Options`) or `LB + RB + View` |
| **Recenter** VR View | `F8` | `LB + RB + Y` (`L1 + R1 + Triangle`) |
| Toggle **First / Third Person** | `F7` | `F10 → VR → Camera Perspective` |
| Toggle **Performance Overlay** | `F9` | `F10 → VR → Performance Overlay` |

**Third-person local yaw** (`LARP_PITCHED_YAW=1`) rotates the on-foot camera around its tilted up axis when looking sideways after stick pitch. Aiming and vehicle cameras retain their original transforms. This and level recentering are independent launch options, both on by default.

**Level recenter** (`LARP_LEVEL_RECENTER=1`) sets the current head position and horizontal forward direction once. Look toward the direction you want to face and press **F8**, use the gamepad shortcut, or select **F10 → VR → Recenter VR View**. The horizon stays level when you straighten your head. A tilted head at reset does not tilt the world. The request waits for fresh tracking and a usable horizontal direction if you are looking straight up or down. SteamVR changes to the OpenXR LOCAL space use the same level origin when the change takes effect.

*(The gamepad menu chord suppresses weapon-wheel / gun draw inputs while opening the menu.)*

### VR Controller Mapping (Quest/Touch, Index, WMR, Vive)
| VR Controller Input | Gamepad Mapping |
|---|---|
| **Left / Right Thumbstick** | Left Stick / Right Stick |
| **Left / Right Stick Click** | `L3` / `R3` |
| **Left / Right Trigger** | `LT` / `RT` (analog). When unarmed on foot with Motion Controls enabled, holding **Trigger** curls that hand into a fist and arms fist-swing melee (swing your hand briskly to punch). `LT` still passes through for lock-on, picking up bodies, and looting. |
| **Left / Right Grip** | `LB` / `RB` (Radial menu switching / cover — does not close fists) |
| **Right A / B** | `A` / `B` (`B` also triggers standard button melee) |
| **Left X / Y** | `X` / `Y` |
| **Left Menu Button** (or **Left Grip + Right Grip + A**) | `MENU` (Pause / hold for Map — use Grips + A on Steam Link) |
| **Right Thumbrest (or capacitive A+B rest) + Left Stick** | **D-Pad** (Up / Down / Left / Right) |
| **Left Grip + Right Grip + X** | `VIEW` / **Toggle F10 VR Menu** |
| **Both Grips + Y** or **D-Pad Modifier + Y** | **Recenter VR View** (left Y on Touch, left B on Index). On controllers without a mapped Y, use F8 or the VR menu. |
| **Right Controller on Map Screen** | **Laser Pointer** — point to aim cursor, tap **Right Trigger** to set a waypoint, hold **Right Trigger + move** to pan, **Right Stick Up/Down** to zoom |

#### Unarmed Melee (Fist-Swing) Tips
- Make sure you are **unarmed (fists equipped)**, on foot, in first person with **Motion Controls** enabled.
- Hold **Right Trigger** (for right-hand punches) or **both Triggers (`LT + RT`)** (boxing guard — clenches both fists and suppresses `LT` so it never pulls out a gun), then **swing either arm briskly** to throw a punch.
- Hold **Left Trigger (`LT`) alone** (without `RT`) whenever you want to loot, pick up bodies, or lock on. You can also tap **B** for button melee.

---

### Pose export for external body mods

Set `LARP_VR_POSE_EXPORT=1` to publish the headset and controller poses every headset frame in the shared memory block `Local\LarpVrPose1`. A native mod in `mods\` can use it to drive a full body, arms and hands (weapons in hand, holsters, finger tracking) from the same poses larp-vr renders with. It is off by default and changes nothing in the renderer. Keep **Motion Controls** set to **Off** or **External mod** while such a mod moves the arms. Layout and reading rules: [docs/vr-pose-export.md](docs/vr-pose-export.md).


**Quest button prompts:** set `LARP_PROMPTS=quest` (or **Prompts → Meta Quest** in the launcher's controls, `Prompts = quest` in `bindings.ini`) to draw Touch controller buttons in the game's on-screen prompts in place of the Xbox pictures: the grips read **LG** / **RG**, and the direction pad shows arrows round a **T** (right thumbrest + left stick). A/B/X/Y, triggers, sticks and Menu keep the game's pictures. Keyboard and PlayStation prompts still switch in automatically as in `auto`.

## Visual effects in F10

Open **F10 → HDR & FX** to change the picture for this title. Existing settings keep their values. Use **Default** to restore each control independently.

| Controls | To match the removal or fix in FUNK | When it takes effect |
| --- | --- | --- |
| Vignette, Depth of field, Lens flare, Dark screen edges, Screen overlay, Aim and speed vignette | Off | Next game start |
| Weather Fix override (F10) | On | Next game start |
| Rain Fix override (F10) | On | Live |
| No filter — vignette, colour filter, film grain, lens effects | On | Live |

Weather and rain follow the launcher on **Default**. No filter neutralizes individual timecycle groups. Its vignette affects the scene gradients separately from the final Vignette pass and the VR comfort vignette. Lens effects targets distortion and chromatic aberration. Lens flare uses the photo mode modifier. Screen overlay targets the scene composite and leaves the HUD controls alone. VR already bypasses depth of field. Restore Dark screen edges if square artifacts appear.

The title hooks target build **1.0.2.1**. F10 reports when another mod such as VISE owns the timecycle update. In that case the No filter choices are saved and can take effect on a compatible launch. The updated shader translator may rebuild cached shaders on first launch.

## Troubleshooting & Logs
- **VR debug log:** `%LOCALAPPDATA%\larp\vr.log`
- **Saved VR settings:** `%LOCALAPPDATA%\larp\vr_settings.ini`
- **Saved game dump path:** `game_path.txt` (next to `Launch-VR.cmd`) and `%LOCALAPPDATA%\larp\game_path.txt`
- **Custom OpenXR loader:** Set `LARP_OPENXR_LOADER` if your OpenXR runtime is not auto-detected.
- **Linux (experimental):** See [VR headset](linux/README.md#vr-headset) in the Linux guide.

---

## Building from Source

Requires Rust (configured via `rust-toolchain.toml`), Visual Studio Build Tools, and Windows SDK (`dxc.exe`).

```powershell
cargo test -p larp-gpu --lib vr::
cargo test -p larp-gpu --lib dlss::
cargo build --release -p larp
```

To package the standalone zip:
```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File vr-package\Build-Standalone-Zip.ps1 -Version v0.9.8
```

---

## Credits
- **[VODKA (`skuza-oss/vodka`)](https://github.com/skuza-oss/vodka/releases/tag/v0.7.3)** & **Larp (`larp`)** — Xbox Series → PC compatibility layer.
- **[VIVR (`thenayr/vivr`)](https://github.com/thenayr/vivr)** — Depth-based stereo warp architecture and VR design baseline.
- **[Rivas1985 (`Rivas1985/larp-vr`)](https://github.com/Rivas1985/larp-vr)** — Tunable **RT Stereo History Fix** and **RT Reflection History** (`F10 → VR Adv`) controls and startup reflection-history inspection.
- **[kagian2 (`kagian2/larp-vr`)](https://github.com/kagian2/larp-vr)** — Halo-free epipolar disocclusion search, 2×2 nearest-depth filtering, and adaptive footprint supersampling for Depth 3D stereo warp.
