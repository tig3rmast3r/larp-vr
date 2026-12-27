# OFA stereo provider

This x64 D3D12 provider interpolates HUD-free stereo pairs or one eye at a
time. NVIDIA Optical Flow runs at the Medium preset with 25% or 50% input
dimensions. All intermediate fractions reuse one flow calculation for each
submitted eye. The host controls the final presentation of the real frame.

Native Stereo can spread Hybrid 3x and 4x across display intervals. The
optional begin export produces the first intermediate for one eye. Draw
each later slot after the previous display fence with the same sequence
and motion resource. A new submission cancels outstanding slots. Hosts
without these exports can still use the original all-at-once path.

## Build and check

From this directory, in a Visual Studio 2022 x64 developer prompt with the
Windows SDK and `fxc.exe` available, choose a separate build directory.

Run these commands in order and stop if a step fails.

```bat
set "SOURCE=%CD%\"
mkdir "%TEMP%\larp-ofa"
pushd "%TEMP%\larp-ofa"
fxc.exe /nologo /T vs_5_1 /E FullscreenTriangleVS /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /Vn TriangleShader /Fh triangle.h "%SOURCE%ofa.hlsl"
fxc.exe /nologo /T cs_5_1 /E PackNvidiaFlowInput /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /Vn PackShader /Fh pack.h "%SOURCE%ofa.hlsl"
fxc.exe /nologo /T ps_5_1 /E SynthesizeNvidiaMidpointPS /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /Vn SynthesizeShader /Fh synthesize.h "%SOURCE%ofa.hlsl"
fxc.exe /nologo /T cs_5_1 /E ClearDepthSplat /D XRFG_DEPTH_SPLAT=1 /D XRFG_HYBRID_EXPLAINED_SCORING=1 /D XRFG_HYBRID_MAX_SURFACE_SOLVES=1 /D XRFG_HYBRID_SINGLE_MOTION_LOAD=1 /D XRFG_HYBRID_RELAXED_AGREE=1 /D XRFG_HYBRID_FAST_AGREE=1 /D XRFG_HYBRID_NO_FOVEATED_INSET=1 /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /Vn ClearSplatShader /Fh ClearSplat.h "%SOURCE%hybrid.hlsl"
fxc.exe /nologo /T cs_5_1 /E BuildDepthSplat /D XRFG_DEPTH_SPLAT=1 /D XRFG_HYBRID_EXPLAINED_SCORING=1 /D XRFG_HYBRID_MAX_SURFACE_SOLVES=1 /D XRFG_HYBRID_SINGLE_MOTION_LOAD=1 /D XRFG_HYBRID_RELAXED_AGREE=1 /D XRFG_HYBRID_FAST_AGREE=1 /D XRFG_HYBRID_NO_FOVEATED_INSET=1 /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /Vn BuildSplatShader /Fh BuildSplat.h "%SOURCE%hybrid.hlsl"
fxc.exe /nologo /T ps_5_1 /E SynthesizeHybridNvidiaMidpointPS /D XRFG_HYBRID_EXPLAINED_SCORING=1 /D XRFG_HYBRID_MAX_SURFACE_SOLVES=1 /D XRFG_HYBRID_SINGLE_MOTION_LOAD=1 /D XRFG_HYBRID_RELAXED_AGREE=1 /D XRFG_HYBRID_FAST_AGREE=1 /D XRFG_HYBRID_NO_FOVEATED_INSET=1 /O3 /WX /Ges /Qstrip_debug /Qstrip_reflect /Vn HybridShader /Fh hybrid.h "%SOURCE%hybrid.hlsl"
set "OPTIONS=/nologo /std:c++20 /utf-8 /EHsc /MD /O2 /DNDEBUG /DNOMINMAX /DWIN32_LEAN_AND_MEAN"
cl %OPTIONS% /I. /LD "%SOURCE%adapter.cpp" /Fe:ofxr_ofa.dll /link d3d12.lib /OPT:REF,ICF /Brepro
cl %OPTIONS% "%SOURCE%tests.cpp" ofxr_ofa.lib /Fe:ofa_tests.exe
.\ofa_tests.exe
popd
```

This compiles the six shaders, embeds them in `ofxr_ofa.dll` and runs
the CPU tests. They cover six stereo and six single-eye configurations,
input validation, render target indexing, interpolation fractions, repeated
frames and separate history discontinuities for each eye.
Place the resulting DLL beside the host executable for testing. At runtime the
provider loads `nvofapi64.dll` from the system directory. It requires a compatible
NVIDIA GPU and driver. Unsupported devices return an error so the host can keep
presenting real images.

Startup and teardown use one FIFO worker. Changing the multiplier, scale
or number of eyes retires the old handle's contexts before initialization.
The worker waits for the last GPU use, unregisters buffers in reverse order,
then releases textures before destroying each context. The display thread
continues with real pairs during these transitions.

## Integration

The [ABI](abi.h) keeps both frame and result structures at 64 bytes.
Use one display thread per handle. Start each handle at null and release it
with `ofxr_ofa_destroy_v1`. Inputs and outputs are single-slice RGBA8 textures
in `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE` on a direct queue.

- `ofxr_ofa_submit_v1` takes the left and right eyes together and returns stereo
  pairs in `pairs[k][0]` and `pairs[k][1]`. It supports 2×, 3× and 4×.
- `ofxr_ofa_submit_eye_v1` takes one real eye in `color[0]`. Set `color[1]`
  to null. Use **two distinct handles**, one for each physical eye. Each owns
  one optical flow context, two history images and its own output textures.
  Results occupy `pairs[k][0]` only. The other column remains null. The 2×
  mode returns the halfway image. The 4× mode returns quarter, half and
  three-quarter images in that order. A 3× request returns two images.
- `ofxr_ofa_submit_hybrid_eye_v1` has the same mono timing. Its optional
  40-byte guide describes the fresh eye's corrected SR motion field in
  non-pixel shader resource state. The provider reads it directly on the
  same queue and restores its state before signaling. The source remains
  leased through the display fence. A missing or unsuitable guide uses
  ordinary optical interpolation on the same history.

The optional v2 calls add the same eye's render-resolution depth buffer and
a reverse-Z flag. Native Stereo uses the phased API at 3× and 4×. Native 2×
and Alternate AER use the batch API. The depth and corrected motion leases
must share the same eye, render extent and sampling phase. Both enter and
leave the provider in NON_PIXEL_SHADER_RESOURCE. Keep them through the last
display fence and supply the same resources for every phase of a pair.

With valid R32_FLOAT, R32_TYPELESS or R32G8X24_TYPELESS depth, the provider
reads only the floating-point depth plane and projects the
nearest surfaces onto each intermediate and the previous real image once
per pair. It marks background samples bordering a nearer moving surface.
The pixel shader uses those maps to reject occluded color and to resolve
motion across depth edges. A missing depth buffer retains guided Hybrid.
A missing motion guide falls back to optical flow.
The host validates the intervening eye and pose tag against the pair actually
presented. Raw motion from the previous opposite eye cannot be substituted.
The single guide is shared by all fractions. Scale converts raw motion
to output pixels and the jitter shifts the sampling grid only. The shader
clamps to the active render extent even when the allocation has padding.
Inset, HUD mask and synthetic camera passes stay disabled.

Increment `seq` by one per real input **on that handle**. For alternating
eyes, pass L1, R1, L2, R2 with sequences 1, 1, 2, 2. A gap or reset primes
the affected history. Set `reset` on both handles after a scene cut.
Switching a handle between entry points starts a fresh history.

The provider orders capture, packing, optical flow and composition with
GPU fences. Retain the input until the queue finishes its work, including
after a failed call. Finish all reads of borrowed outputs and retire the
display fence before the next submission to that handle or its destruction.
A submission for the other eye leaves these outputs intact. Composite the
HUD and apply the final headset pose after interpolation.

The OFXR projection checks that both optical-flow samples lie inside the
image. At the outermost texels, even identity reprojection can round a
coordinate just outside the image. In this case the shader keeps the current
real color. In a software rasterizer check at 3072 × 2848 with zero vectors,
5,919 of 8,749,056 pixels used this fallback, all on the outer border.
The remaining pixels matched the expected fractional blend within one UNORM
step. This check covers the pack and draw shaders, with synthetic zero
vectors in place of driver-generated flow.

| Stage | Meaning |
| --- | --- |
| 1 | Generated images available in chronological order |
| 2 | Initialization in progress |
| 3 | Priming history |
| 4 | Previous work outstanding, next input restarts history |
| 5 | Repeated sequence |
| 6 | Hybrid returned optical-only images in chronological order |
| 7 | Hybrid used same-eye motion and depth (v2) |
| 10–12 | Invalid arguments, input layout or setup failure |
| 20–24 | Driver, pipeline or per-eye initialization failure |
| 30–33 | Device, capture, optical flow or composition failure |

For a hardware check, use a moving scene at both resolutions, vary the
multiplier, and switch reconstruction while generation is running. Check the
first real frame after the switch, stereo alignment, HUD placement and
fallback on an unsupported adapter. For alternating eyes, verify that each
eye's outputs survive the other eye's submission and that a skipped sequence
only restarts the affected handle. The shaders are built into this DLL.
The embedded shaders do not replace game shaders. A new host executable can cause a pipeline cache warm-up.

## Sources and licenses

The provider adapts the Direct3D 12 frame synthesizer and
`frame_synthesis.hlsl` from [OFXR Bridge](https://github.com/tig3rmast3r/OFXR-Bridge)
by tig3rmast3r and contributors, including djules75's optical flow work.
The combined source is distributed under [GPL version 3](../../../LICENSE).
The original OFXR Bridge and contributions from
[elliotttate](https://github.com/elliotttate/OFXR-Bridge) and
[djules75](https://github.com/djules75/OFXR-Bridge)
retain their [LGPL notice](OFXR-LGPL-3.0.txt).

The [interface headers](nvof) come from NVIDIA Optical Flow SDK 5.0.7,
Copyright © 2018–2023 NVIDIA Corporation. Each contains its MIT notice.
The NVIDIA driver is supplied separately by NVIDIA.
