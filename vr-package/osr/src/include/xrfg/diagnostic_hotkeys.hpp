#pragma once
#include <Windows.h>
#include <atomic>
namespace xrfg {
inline bool physical_key_down(unsigned key) noexcept {
    return (GetAsyncKeyState(int(key)) & 0x8000) != 0;
}
struct DiagnosticKeyEdge {
    std::atomic_bool down{};
    bool pressed(bool value) noexcept {
        const bool previous = down.exchange(value, std::memory_order_relaxed);
        return value && !previous;
    }
};
}
