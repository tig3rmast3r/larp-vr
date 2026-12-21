#pragma once

#include "xrfg/osr_view.hpp"
#include "xrfg/dlss_motion_vectors.hpp"
#include "xrfg/osr_settings.hpp"

#include <mutex>
#include <d3d12.h>
#include <dxgi1_4.h>
#include <wrl/client.h>

#include <cstdint>
#include <filesystem>
#include <memory>

namespace xrfg {

// OSR spatial stereo completion. The host remains the
// alternating-eye producer; this object consumes one final real eye plus the
// matching DLSS depth/motion bundle and writes only the missing peer eye.
struct OsrVerifiedPeer {
    ID3D12Resource* color{};
    const DlssMotionVectorFrame* guide{};
    std::uint32_t decoded_token{};
};

class OsrSynthesizer final {
public:
    OsrSynthesizer() noexcept;
    ~OsrSynthesizer();

    OsrSynthesizer(const OsrSynthesizer&) = delete;
    OsrSynthesizer& operator=(const OsrSynthesizer&) = delete;

    [[nodiscard]] HRESULT initialize(ID3D12Device* device, ID3D12CommandQueue* queue) noexcept;
    [[nodiscard]] HRESULT synthesize(
        ID3D12Resource* source_color,
        ID3D12Resource* destination_color,
        const DlssMotionVectorFrame& guide,
        const D3D12ReprojectionView& source_view,
        const D3D12ReprojectionView& destination_view,
        std::uint32_t source_eye,
        float xr_eye_baseline,
        const embedded::OsrSettings& settings,
        bool native_peer_camera=false,
        std::optional<Vec3>* reconstructed_position=nullptr,
        const OsrVerifiedPeer* verified_peer=nullptr) noexcept;

private:
    struct Impl;
    HRESULT initialize_locked(ID3D12Device*, ID3D12CommandQueue*) noexcept;
    static HRESULT create_impl(ID3D12Device*,ID3D12CommandQueue*,std::unique_ptr<Impl>&) noexcept;
    mutable std::mutex mutex_;
    std::unique_ptr<Impl> impl_;
};

}  // namespace xrfg
