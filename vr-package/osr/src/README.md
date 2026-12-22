# OFXR stereo reconstruction for LARP

This folder builds the x64 D3D12 spatial reconstruction provider from source. It consumes an alternating real eye and its depth, motion and camera inputs. It produces only the missing eye. The host owns temporal frame generation, HUD composition and OpenXR presentation.

## Build and test

Use an **x64 Native Tools Command Prompt for Visual Studio 2022** with C++20 and the Windows SDK installed. The SDK supplies `fxc.exe`. Run from this directory and choose a separate, empty output directory.

Run these commands in order and stop if a step fails.

```bat
set "ROOT=%CD%\"
mkdir "%TEMP%\larp-osr-build"
pushd "%TEMP%\larp-osr-build"
set "D3D=%ROOT%d3d12"
set "HOST=%ROOT%adapter"
set "CAPTURE=/DXRFG_LARP_CAPTURE=1 /DXRFG_LARP_CABIN=1"
set FXC=fxc.exe /nologo /T cs_5_1 /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /I "%HOST%" /I "%D3D%"
set "EDGE=/DXRFG_LARP_STILL_EDGE=1 %CAPTURE%"
%FXC% /E ConvertOsrDepth /Fh osr_depth_convert_shader.hpp /Vn g_xrfg_osr_depth_convert_shader "%D3D%\osr_depth_convert.hlsl"
%FXC% /E CalibrateOsrDepth /Fh osr_depth_calibrate_shader.hpp /Vn g_xrfg_osr_depth_calibrate_shader "%D3D%\osr_depth_convert.hlsl"
%FXC% /E ScaleColor /Fh osr_color_scale_shader.hpp /Vn g_xrfg_osr_color_scale_shader "%D3D%\osr_color_scale.hlsl"
%FXC% /E ComposeOsrSameEyeMotion /Fh osr_compose_motion_shader.hpp /Vn g_xrfg_osr_compose_motion_shader "%D3D%\osr_compose_motion.hlsl"
%FXC% /E OsrFullClear %EDGE% /Fh osr_full_clear_shader.hpp /Vn g_xrfg_osr_full_clear_shader "%D3D%\osr_full_warp.hlsl"
%FXC% /E OsrFullSplat /Fh osr_full_splat_shader.hpp /Vn g_xrfg_osr_full_splat_shader "%D3D%\osr_full_warp.hlsl"
%FXC% /E OsrFullSplatHistory %EDGE% /Fh osr_full_splat_history_shader.hpp /Vn g_xrfg_osr_full_splat_history_shader "%D3D%\osr_full_warp.hlsl"
%FXC% /E OsrFullSplatOffset %EDGE% /Fh osr_full_splat_offset_shader.hpp /Vn g_xrfg_osr_full_splat_offset_shader "%D3D%\osr_full_warp.hlsl"
%FXC% /E OsrFullResolve %EDGE% /Fh osr_full_resolve_shader.hpp /Vn g_xrfg_osr_full_resolve_shader "%D3D%\osr_full_warp.hlsl"
%FXC% /E OsrFullInpaint /DXRFG_LARP_MOVED_FILL=1 /Fh osr_full_inpaint_shader.hpp /Vn g_xrfg_osr_full_inpaint_shader "%D3D%\osr_full_warp.hlsl"
set FLAGS=/nologo /EHsc /std:c++20 /utf-8 /MD /O2 /D_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR /DNOMINMAX /DWIN32_LEAN_AND_MEAN /I"%ROOT%include" /I"." %CAPTURE%
cl %FLAGS% /DNDEBUG /LD "%HOST%\adapter.cpp" "%D3D%\osr_renderer.cpp" "%ROOT%capture\two_frame_capture.cpp" /Fe:ofxr_osr.dll /link d3d12.lib dxgi.lib user32.lib /OPT:REF,ICF /Brepro
cl %FLAGS% "%HOST%\guide_test.cpp" ofxr_osr.lib /Fe:guide_test.exe
if not exist RealVR.ini (
    >RealVR.ini echo [LARP]
    >>RealVR.ini echo WorldScale=1.0
)
guide_test.exe
guide_test.exe --submit
popd
```

This compiles ten compute shaders, embeds them in `ofxr_osr.dll`, builds `guide_test.exe` and runs it twice. The fixture uses Microsoft's software adapter for guide validation and for D3D12 command submission. The second run exercises the two ABI versions, sequence gaps, replay and vehicle camera changes. The test uses synthetic inputs and needs no headset or game files. Run `guide_test.exe --hardware` separately to exercise the same submissions on the default D3D12 adapter.

A successful build writes the DLL and a neutral `RealVR.ini` in the output directory. For a package update place the tested DLL in the parent `vr-package/osr` folder before building the host. Keep the existing neutral configuration there. The application requires both files next to its executable. Generated headers, object files and test binaries stay outside the source tree. No OFXR installation, prebuilt library or external AFW renderer is required to build or load OSR.

## Source layout

- [ABI](adapter/abi.h), [adapter](adapter/adapter.cpp) and [fixture](adapter/guide_test.cpp) define the host contract.
- [Guide conversion](adapter/guide.hpp) checks continuity, binds the two earlier samples and converts the host camera convention.
- [Renderer](d3d12/osr_renderer.cpp) and [warp pass](d3d12/osr_full_warp_pass.hpp) submit the [reconstruction shaders](d3d12/osr_full_warp.hlsl).
- [Stationary edges](adapter/still_edge.hlsli), [moving silhouettes](adapter/moved_fill.hlsli) and [first-person cabins](adapter/cabin.hlsli) extend the full-resolution pass. During turns the cabin fit compares direct motion within the vehicle against motion after camera rotation. A direct fit keeps the missing part of the dashboard aligned with visible surfaces. The host's experimental AER motion recovery switch affects DLSS inputs separately.
- [Capture](capture/two_frame_capture.cpp) provides the optional Ctrl+Home diagnostics.

## ABI

`ofxr_osr_v1` accepts a 184-byte frame and a 24-byte receipt. `ofxr_osr_v2` accepts the same pair and a third 32-bit argument. Set bit 0 for first-person vehicle cameras. Leave other bits clear. A mode transition invalidates history.

Serialize calls on one direct queue. Keep each snapshot and its resources alive until the consumer fence retires. Submit the real color, matching depth and unjittered adjacent-eye motion in `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`. The output is borrowed in that same state. Retire the display list before reusing or replacing the inputs or output. The host supplies physical IPD and the scaled stereo baseline separately. The `[LARP]` entry `WorldScale=1.0` preserves this convention.

A positive return supplies a new peer (status 0) or a cached peer (1). Zero indicates warm-up (2). Negative returns include a failure stage and HRESULT. History bits 1, 2 and 4 indicate the opposite guide, earlier same-eye guide and successful admission by the motion composer.

When projected history crosses a moving contour, the full-resolution pass can use the current stereo color if this eye's recent image supports it. The check requires a visible stereo sample and evidence of a silhouette, depth step or change in velocity. It skips close objects and the active cabin range. Missing stereo samples still use the existing history and fill paths.

When rotation dominates camera travel, OSR compares colors in the same eye's previous orientation. It ignores motion from a nearer silhouette if a depth footprint reaches the background but the motion texel belongs to the foreground. Camera orbits with substantial translation keep the original screen reference.

## Diagnostics

Ctrl+Home starts a local capture on the next distinct publication. The recorder saves two full evaluations and the next real color reference. It writes an `ofxr-capture-v23286-*` directory beside the executable or under `%LOCALAPPDATA%\ofxr-bridge\Captures`. Keep captures private. Wait for writes to finish before closing the game and disable captures for timing measurements.

The original `afw_` stage names are retained for capture readers. Compare `afw_generated_eye` with that eye's `osr_history_color` and the following `afw_source_color`. Inspect row pitch and serial continuity in `manifest.tsv`. The `osr_choice` buffer stores the following channels before inpaint.

- R records fill (0), opposite eye (1), history (2) or subpixel blend (3). A history result can mix candidate positions.
- G records fringe (1), history hit (2), miss (4), aligned history (8), adjacent disocclusion (16), history preferred over stereo (32), stale halo (64) and fallback evaluation (128). Multiple attempts may set both hit and miss.
- B records displacement in sixteenths of an output pixel, clamped to 255.
- A records the edge test reached. Zero means no attempt. Values 1 through 7 indicate prerequisites, history position, camera, foreground, raw motion validity, excessive residual and acceptance. Values 8 and 9 indicate a fractional hidden sample and recovered hidden edge. Value 10 marks a displaced sample replaced by the current stereo color. Value 11 marks a foreground motion texel rejected during a turn. A later selection may overwrite this marker.

## Attribution and license

Adapted from [OFXR-Bridge](https://github.com/tig3rmast3r/OFXR-Bridge), including the V1348 D3D12 renderer, its LARP-specific full-resolution reconstruction shaders and diagnostic recorder. This standalone subset keeps the host input and output contracts and removes unrelated provider loading, standalone telemetry and alternate renderer modes. The combined source uses [GPL version 3](../../../LICENSE). The original OFXR Bridge and Elliot Tate's [OFXR-Bridge fork](https://github.com/elliotttate/OFXR-Bridge) retain their [LGPL version 3 notice](OFXR-LGPL-3.0.txt).
