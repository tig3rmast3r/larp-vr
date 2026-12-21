# OFA stereo provider

This x64 D3D12 provider interpolates completed, HUD-free stereo pairs. It runs
NVIDIA Optical Flow at the Medium preset, with 25% or 50% input dimensions.
The 2×, 3× and 4× modes share a single flow calculation per eye for all
intermediate fractions. The original frame stays under host control.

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
set "OPTIONS=/nologo /std:c++20 /utf-8 /EHsc /MD /O2 /DNDEBUG /DNOMINMAX /DWIN32_LEAN_AND_MEAN"
cl %OPTIONS% /I. /LD "%SOURCE%adapter.cpp" /Fe:ofxr_ofa.dll /link d3d12.lib /OPT:REF,ICF /Brepro
cl %OPTIONS% "%SOURCE%tests.cpp" ofxr_ofa.lib /Fe:ofa_tests.exe
.\ofa_tests.exe
popd
```

This compiles the three shaders, embeds them in `ofxr_ofa.dll` and runs
the CPU tests. These cover the six valid modes, argument rejection, input
geometry, interpolation fractions, repeated frames and history discontinuities.
Place the resulting DLL beside the host executable for testing. At runtime the
provider loads `nvofapi64.dll` from the system directory. It requires a compatible
NVIDIA GPU and driver. Unsupported devices return an error so the host can keep
presenting the reconstructed pair.

Startup and teardown use one FIFO worker. Changing the multiplier or scale
retires both previous driver contexts before the next pair initializes.
The worker waits for the last GPU use, unregisters buffers in reverse order,
then releases textures before destroying each context. The display thread
continues with real pairs during these transitions.

## Integration

Use the two exports in [abi.h](abi.h). One handle belongs to one display thread.
The caller supplies a direct queue and two single-slice RGBA8 textures. Each
successful submission copies both inputs into owned history, then orders packing,
OFA and composition on GPU fences. The caller must retire its display fence
before the next submission or destruction. Never hold a borrowed output across a
new submission. Keep the HUD and the final headset pose outside interpolation.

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
| 1 | Generated stereo pairs available in chronological order |
| 2 | Initialization in progress |
| 3 | Priming history |
| 4 | Previous work outstanding, next input restarts history |
| 5 | Repeated sequence |
| 10–12 | Invalid arguments, input layout or setup failure |
| 20–24 | Driver, pipeline or per-eye initialization failure |
| 30–33 | Device, capture, optical flow or composition failure |

For a hardware check, use a moving scene at both resolutions, vary the
multiplier, and switch reconstruction while generation is running. Check the
first real frame after the switch, stereo alignment, HUD placement and
fallback on an unsupported adapter. The shaders are built into this DLL.
No game shader or pipeline cache invalidation is required.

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
