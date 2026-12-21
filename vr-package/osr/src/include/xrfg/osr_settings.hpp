#pragma once
#include <cstdint>

namespace xrfg::embedded {
struct OsrSettings {
    int mode{3}; // 0 off, 1 alternate eye, 2 previous frame, 3 combined
    bool debug{};
    bool clear_before_warping{};
    float ignore_motion_threshold{2.5F};
    int shading_rate{}; // beta6 Combined: 0=1x1, 1=1x2, ... 8=4x4
    int depth_dilate_mode{}; // 0 off, 1 horizontal 1x3, 2 square 3x3
    int osr{2}; // 2 OSR (default), 0 AFW (legacy); retired value 1 migrates to OSR
};

constexpr std::uint32_t afw_shading_rate(int index) noexcept {
    constexpr std::uint32_t rates[]{9,10,12,17,18,20,33,34,36};
    return rates[index >= 0 && index < 9 ? index : 0];
}

} // namespace xrfg::embedded
