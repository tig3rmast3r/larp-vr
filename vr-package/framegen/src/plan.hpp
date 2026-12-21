#pragma once
#include "abi.h"

namespace larp_ofa {
struct Plan {
    UINT count;
    UINT divisor;

    // The NVIDIA engine returns one signed vector per 4 x 4 input block.
    // Preserve OFXR's round-up for odd eye dimensions and its 64-pixel floor.
    UINT packed(UINT dimension) const {
        const UINT scaled = (dimension + divisor - 1) / divisor;
        return scaled < 64 ? 64 : (scaled + 3) & ~3u;
    }

    // OFXR SynthesisFlags stores the interpolation fraction in bits 8..23.
    UINT flags(UINT output) const {
        const float fraction = float(output + 1) / float(count + 1);
        return static_cast<UINT>(fraction * 65535.f + .5f) << 8;
    }
};

inline bool plan(const LarpOfaFrame& f, Plan& out) {
    if (f.size != sizeof(f) || f.reserved || f.reset > 1 || f.backend != 1 ||
        f.multiplier < 2 || f.multiplier > 4 || (f.quality != 25 && f.quality != 50)) return false;
    out = {f.multiplier - 1, 100 / f.quality};
    return true;
}

inline bool supported(const D3D12_RESOURCE_DESC& d) {
    return d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D &&
        d.Width && d.Width <= D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION &&
        d.Height && d.Height <= D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION &&
        d.MipLevels == 1 && d.DepthOrArraySize == 1 &&
        d.SampleDesc.Count == 1 && d.SampleDesc.Quality == 0 &&
        d.Format == DXGI_FORMAT_R8G8B8A8_UNORM;
}

enum class Step { Prime, Repeat, Interpolate };

class History {
    bool valid{};
    uint64_t previous{};

public:
    Step next(const LarpOfaFrame& f) const {
        if (!valid || f.reset) return Step::Prime;
        if (f.seq == previous) return Step::Repeat;
        return previous != UINT64_MAX && f.seq == previous + 1 ? Step::Interpolate : Step::Prime;
    }
    void commit(uint64_t seq) { previous = seq; valid = true; }
    void interrupt() { valid = false; }
};
} // namespace larp_ofa
