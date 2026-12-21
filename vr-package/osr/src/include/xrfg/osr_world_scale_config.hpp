#pragma once
#include "xrfg/osr_pose_camera.hpp"
#include <Windows.h>
#include <cmath>
#include <cwchar>
#include <filesystem>

namespace xrfg {
struct OsrGameCameraConfig {
    float world_scale{};
    OsrProducerCameraAxes axes{OsrProducerCameraAxes::view};
};

// The host supplies the scaled baseline separately. This value sets the
// conversion between host units and metres for near-geometry thresholds.
inline OsrGameCameraConfig osr_game_camera_config_from_ini(
    const std::filesystem::path& ini) noexcept {
    wchar_t value[64]{};
    const DWORD count = GetPrivateProfileStringW(L"LARP", L"WorldScale", L"",
        value, 64, ini.c_str());
    if (!count || count >= 63) return {};
    wchar_t* end{};
    const float scale = std::wcstof(value, &end);
    if (end == value || *end != L'\0' || !std::isfinite(scale) ||
        scale < 0.2F || scale > 5.0F) return {};
    return {scale, OsrProducerCameraAxes::view};
}
} // namespace xrfg
