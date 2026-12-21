#pragma once
#include "xrfg/pose.hpp"
#include <cstdint>
#include <limits>
#include <optional>
#include <span>

namespace xrfg {
struct D3D12FieldOfView {
    float angle_left{};
    float angle_right{};
    float angle_up{};
    float angle_down{};
};

struct D3D12ImageRect {
    std::uint32_t offset_x{};
    std::uint32_t offset_y{};
    std::uint32_t width{};
    std::uint32_t height{};
};

struct D3D12ReprojectionView {
    Pose pose{};
    D3D12FieldOfView fov{};
    // A zero-sized rectangle preserves the legacy full-resource contract for
    // direct synthesizer callers. The OpenXR layer always supplies the exact
    // submitted XrSwapchainSubImage rectangle.
    D3D12ImageRect image_rect{};
    // OpenXR callers provide the physical texture-array slice explicitly.
    // The sentinel preserves the legacy direct-call contract where one view
    // per array slice is supplied in slice order.
    std::uint32_t array_slice{
        std::numeric_limits<std::uint32_t>::max()};
    std::int64_t display_time{};
    std::uint32_t logical_eye{std::numeric_limits<std::uint32_t>::max()};
};
} // namespace xrfg
