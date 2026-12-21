#pragma once
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <optional>

namespace xrfg {
struct OsrGtaHeadlock {
    std::uintptr_t owner{};
    std::uint64_t render{};
    std::int32_t mode{};
    float yaw_offset{};
    // Optional diagnostic receipt captured with this original SR production.
    // Four producer tracking records, each quaternion XYZW + position XYZ.
    // These never select a camera or affect AFW admission.
    bool tracking_valid{};
    std::array<float,28> tracking{};
    [[nodiscard]] bool active() const noexcept { return mode==2; }
};
} // namespace xrfg
