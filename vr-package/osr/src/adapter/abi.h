#pragma once
#include <d3d12.h>
#include <cstdint>
struct LarpFrame {
    uint32_t size, eye;
    uint64_t seq;
    ID3D12Device* device;
    ID3D12CommandQueue* queue;
    ID3D12Resource* color;
    ID3D12Resource* depth;
    ID3D12Resource* motion;
    uint32_t render[2];
    float scale[2], jitter[2];
    float near_z, far_z, fov_rad, baseline, frame_ms, ipd_metres;
    uint32_t inverted, jittered, reset;
    float camera[16];
};
static_assert(sizeof(LarpFrame)==184);
struct LarpReceipt {
    uint32_t size, status;
    int32_t hr;
    uint32_t history;
    ID3D12Resource* output;
};
static_assert(sizeof(LarpReceipt)==24);
#ifdef OFXR_LARP_EXPORTS
#define OFXR_LARP_API __declspec(dllexport)
#else
#define OFXR_LARP_API __declspec(dllimport)
#endif
extern "C" OFXR_LARP_API int __cdecl ofxr_osr_v1(const LarpFrame*, LarpReceipt*) noexcept;
#ifdef XRFG_LARP_CABIN
inline constexpr uint32_t LarpFirstPersonCabin = 1u;
extern "C" OFXR_LARP_API int __cdecl ofxr_osr_v2(const LarpFrame*, LarpReceipt*, uint32_t flags) noexcept;
#endif
