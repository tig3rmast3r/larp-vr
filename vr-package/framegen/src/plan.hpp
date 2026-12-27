#pragma once
#include "abi.h"
#include <cmath>

namespace larp_ofa {
enum class Layout : UINT { Single = 1, Stereo = 2 };

struct Plan {
    UINT count;
    UINT divisor;
    UINT eyes;

    bool operator==(const Plan&) const = default;

    bool valid_inputs(const LarpOfaFrame& f) const {
        return f.color[0] && (f.color[1] != nullptr) == (eyes == 2);
    }

    UINT target_index(UINT eye, UINT output) const {
        return eyes * output + eye;
    }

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

inline bool plan(const LarpOfaFrame& f, Plan& out, Layout layout = Layout::Stereo) {
    if (f.size != sizeof(f) || f.reserved || f.reset > 1 || f.backend != 1 ||
        f.multiplier < 2 || f.multiplier > 4 || (f.quality != 25 && f.quality != 50)) return false;
    out = {f.multiplier - 1, 100 / f.quality, static_cast<UINT>(layout)};
    return true;
}

inline bool valid_guide(const LarpOfaGuide& g) {
    if (g.size != sizeof(g) || g.reserved || !g.motion || !g.width || !g.height ||
        g.width > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION || g.height > D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION) return false;
    for (UINT i = 0; i < 2; ++i) {
        if (!std::isfinite(g.scale[i]) || g.scale[i] == 0.f ||
            !std::isfinite(g.jitter[i]) || std::abs(g.jitter[i]) > 1.f) return false;
    }
    return true;
}

inline bool supports_guide(const D3D12_RESOURCE_DESC& d, const LarpOfaGuide& g) {
    return d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D &&
           (d.Format == DXGI_FORMAT_R16G16_FLOAT || d.Format == DXGI_FORMAT_R16G16_TYPELESS) &&
           d.Width >= g.width && d.Height >= g.height && d.DepthOrArraySize == 1 && d.MipLevels == 1 &&
           d.SampleDesc.Count == 1 && !(d.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE);
}

// Match the SRV to the resource's format family. D32S8 copies keep their
// stencil plane, but only plane zero carries the floating-point depth.
constexpr DXGI_FORMAT depth_view_format(DXGI_FORMAT resource) {
    switch (resource) {
    case DXGI_FORMAT_R32_TYPELESS:
    case DXGI_FORMAT_R32_FLOAT:
        return DXGI_FORMAT_R32_FLOAT;
    case DXGI_FORMAT_R32G8X24_TYPELESS:
        return DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS;
    default:
        return DXGI_FORMAT_UNKNOWN;
    }
}

inline bool supports_depth(const D3D12_RESOURCE_DESC& d, const LarpOfaGuide& g) {
    return d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D &&
           depth_view_format(d.Format) != DXGI_FORMAT_UNKNOWN &&
           d.Width >= g.width && d.Height >= g.height && d.DepthOrArraySize == 1 && d.MipLevels == 1 &&
           d.SampleDesc.Count == 1 && d.SampleDesc.Quality == 0 &&
           !(d.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE);
}

struct DepthGuide {
    ID3D12Resource* image{};
    uint32_t inverted{};

    // Bits 15 and 31 of GameMotionPadding are free for D3D12's maximum 16K extent.
    UINT flags() const { return image ? 0x8000u | (inverted << 31) : 0u; }
};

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
