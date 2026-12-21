#pragma once
#include <d3d12.h>
#include <stdint.h>

#if defined(OFXR_OFA_BUILD)
#pragma comment(linker, "/EXPORT:ofxr_ofa_destroy_v1,@1")
#pragma comment(linker, "/EXPORT:ofxr_ofa_submit_v1,@2")
#define OFXR_OFA_API
#else
#define OFXR_OFA_API __declspec(dllimport)
#endif

#ifdef __cplusplus
extern "C" {
#endif

// Both input textures are HUD-free RGBA8 stereo endpoints, in left/right
// order and in NON_PIXEL_SHADER_RESOURCE state on the supplied direct queue.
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
OFXR_OFA_API void __cdecl ofxr_ofa_destroy_v1(void* handle);

#ifdef __cplusplus
}
static_assert(sizeof(LarpOfaFrame) == 64 && sizeof(LarpOfaResult) == 64);
#endif
