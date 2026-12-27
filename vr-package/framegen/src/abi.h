#pragma once
#include <d3d12.h>
#include <stdint.h>

#if defined(OFXR_OFA_BUILD)
#pragma comment(linker, "/EXPORT:ofxr_ofa_destroy_v1,@1")
#pragma comment(linker, "/EXPORT:ofxr_ofa_submit_v1,@2")
#pragma comment(linker, "/EXPORT:ofxr_ofa_submit_eye_v1,@3")
#pragma comment(linker, "/EXPORT:ofxr_ofa_submit_hybrid_eye_v1,@4")
#pragma comment(linker, "/EXPORT:ofxr_ofa_begin_hybrid_eye_v1,@5")
#pragma comment(linker, "/EXPORT:ofxr_ofa_draw_hybrid_phase_v1,@6")
#pragma comment(linker, "/EXPORT:ofxr_ofa_begin_hybrid_eye_v2,@7")
#pragma comment(linker, "/EXPORT:ofxr_ofa_draw_hybrid_phase_v2,@8")
#pragma comment(linker, "/EXPORT:ofxr_ofa_submit_hybrid_eye_v2,@9")
#define OFXR_OFA_API
#else
#define OFXR_OFA_API __declspec(dllimport)
#endif

#ifdef __cplusplus
extern "C" {
#endif

// Inputs are HUD-free RGBA8 endpoints in NON_PIXEL_SHADER_RESOURCE state
// on the supplied direct queue. Stereo submissions use left/right order.
typedef struct LarpOfaFrame {
    uint32_t size;
    uint32_t backend;       // 1 = OFA
    uint32_t multiplier;    // 2, 3 or 4
    uint32_t quality;       // 25 or 50 percent per dimension
    uint32_t reset;         // scene change, missing frame or discontinuity
    uint32_t reserved;
    uint64_t seq;
    ID3D12Device* device;
    ID3D12CommandQueue* queue;
    ID3D12Resource* color[2];
} LarpOfaFrame;

typedef struct LarpOfaResult {
    uint32_t size;
    uint32_t count;
    int32_t hr;
    uint32_t stage;
    ID3D12Resource* pairs[3][2];  // borrowed, increasing fraction, then eye
} LarpOfaResult;

// A handle starts at NULL and is accessed serially from one thread.
// 1 = complete set, 0 = display the real endpoint, -1 = disable provider.
// Outputs are ready on the caller's queue in NON_PIXEL_SHADER_RESOURCE.
// Keep inputs alive until the queue passes all work appended by submit,
// even on failure. Retire the display fence before resubmitting or destroying.
OFXR_OFA_API int32_t __cdecl ofxr_ofa_submit_v1(void** handle, const LarpOfaFrame*, LarpOfaResult*);
// Use one handle per physical eye. Submit only color[0], with color[1] null.
// Increment seq by 1 per real endpoint of THIS eye. 2x, 3x and 4x are valid. Alternate AER requests only 2x or 4x.
// Generated images occupy pairs[k][0]. All pairs[k][1] remain null.
OFXR_OFA_API int32_t __cdecl ofxr_ofa_submit_eye_v1(void** handle, const LarpOfaFrame*, LarpOfaResult*);
// Corrected, unjittered motion of the *same* eye from current to previous.
// Sampling phase is separate from motion. The original source is already
// in NON_PIXEL_SHADER_RESOURCE and must survive the display queue fence.
typedef struct LarpOfaGuide {
    uint32_t size, width, height, reserved; // active render extent, not allocation
    ID3D12Resource* motion;                 // R16G16_FLOAT, one mip and one layer
    float scale[2];                        // raw to render pixels, signed
    float jitter[2];                       // subtract from render texel coordinates
} LarpOfaGuide;

// Same ownership and timeline as submit_eye_v1. Pass null when no reliable
// guide is available. Stage 1 = guided, stage 6 = optical fallback on success.
OFXR_OFA_API int32_t __cdecl ofxr_ofa_submit_hybrid_eye_v1(
    void** handle, const LarpOfaFrame*, const LarpOfaGuide*, LarpOfaResult*);
// Optional phased mono path. Begin returns the usual borrowed slots, but
// only pairs[0][0] is ready. Before sampling any later zero-based slot,
// call draw with the same sequence and motion after the prior display fence.
// A new submission cancels all remaining phases. Draw returns S_OK on success.
OFXR_OFA_API int32_t __cdecl ofxr_ofa_begin_hybrid_eye_v1(
    void** handle, const LarpOfaFrame*, const LarpOfaGuide*, LarpOfaResult*);
OFXR_OFA_API int32_t __cdecl ofxr_ofa_draw_hybrid_phase_v1(
    void* handle, uint64_t seq, uint32_t slot, ID3D12Resource* motion);
// Optional depth for the same eye, render extent and sampling grid as motion.
// R32_FLOAT, R32_TYPELESS or R32G8X24_TYPELESS (depth plane only)
// in NON_PIXEL_SHADER_RESOURCE. Inverted = 1 for
// reverse Z. Missing or unsupported depth preserves motion-only Hybrid.
// Both resources are borrowed through the last phase's display fence.
OFXR_OFA_API int32_t __cdecl ofxr_ofa_submit_hybrid_eye_v2(
    void** handle, const LarpOfaFrame*, const LarpOfaGuide*, ID3D12Resource* depth,
    uint32_t inverted, LarpOfaResult*);
OFXR_OFA_API int32_t __cdecl ofxr_ofa_begin_hybrid_eye_v2(
    void** handle, const LarpOfaFrame*, const LarpOfaGuide*, ID3D12Resource* depth,
    uint32_t inverted, LarpOfaResult*);
OFXR_OFA_API int32_t __cdecl ofxr_ofa_draw_hybrid_phase_v2(
    void* handle, uint64_t seq, uint32_t slot, ID3D12Resource* motion, ID3D12Resource* depth);
OFXR_OFA_API void __cdecl ofxr_ofa_destroy_v1(void* handle);

#ifdef __cplusplus
}
static_assert(sizeof(LarpOfaGuide) == 40);
static_assert(sizeof(LarpOfaFrame) == 64 && sizeof(LarpOfaResult) == 64);
#endif
