#pragma once
#include <cmath>
#include <cstdint>
#include <array>
#include <optional>

namespace xrfg {
// OSR (OFXR Stereo Reconstruction), full reconstruction: OFXR renders the peer
// eye itself from the inputs the AFW provider receives. The GPU passes are in
// d3d12/osr_full_warp.hlsl; these are the CPU-side rules.
//
// Persisted values stay stable: 0 AFW (legacy), 2 OSR. Retired band fill
// value 1 migrates to OSR; it is no longer a selectable reconstruction.
enum class OsrReconstruction : int { afw = 0, afw_band_fill = 1, full = 2 };
constexpr int normalize_osr_reconstruction(int value) noexcept {
    return value == static_cast<int>(OsrReconstruction::afw)
        ? static_cast<int>(OsrReconstruction::afw)
        : static_cast<int>(OsrReconstruction::full);
}

// The half interval is valid only for uninterrupted native AER span2.
// Resource histories must describe exactly those publications and camera epoch.
constexpr bool osr_full_current_motion_usable(std::uint64_t current,
    std::uint64_t peer, std::uint64_t same, std::uint64_t native_same,
    unsigned native_span, bool temporal_valid, bool reset,
    bool matching_stream_epoch) noexcept {
    return temporal_valid && !reset && matching_stream_epoch && native_span == 2 &&
        current > 2 && peer == current-1 && same == current-2 && native_same == same;
}

// Native A/B/A producers have per-eye streams and per-stream epochs. Match
// each stored history to ITS immutable producer receipt, never peer to current.
struct OsrFullFrameIdentity {
    std::uint64_t publication{}, stream{}, epoch{};
};
// Original N1 vectors already point at the real peer history. Never infer this
// contract from the default span1 value of an unobserved producer.
constexpr bool osr_full_adjacent_motion_usable(OsrFullFrameIdentity current,
    OsrFullFrameIdentity peer, OsrFullFrameIdentity expected_peer,
    unsigned native_span, bool confirmed, bool temporal_valid, bool reset) noexcept {
    return confirmed && native_span==1 && temporal_valid && !reset &&
        current.publication>2 && current.stream && current.epoch &&
        peer.publication==current.publication-1 && peer.stream && peer.epoch &&
        peer.publication==expected_peer.publication && peer.stream==expected_peer.stream &&
        peer.epoch==expected_peer.epoch;
}
constexpr bool osr_full_current_motion_usable(OsrFullFrameIdentity current,
    OsrFullFrameIdentity peer, OsrFullFrameIdentity same,
    OsrFullFrameIdentity expected_peer, OsrFullFrameIdentity expected_same,
    unsigned native_span, bool temporal_valid, bool reset) noexcept {
    const auto matches = [](OsrFullFrameIdentity stored, OsrFullFrameIdentity expected) {
        return stored.stream != 0 && stored.epoch != 0 &&
            stored.publication == expected.publication && stored.stream == expected.stream &&
            stored.epoch == expected.epoch;
    };
    return osr_full_current_motion_usable(current.publication, peer.publication,
        same.publication, expected_same.publication, native_span, temporal_valid, reset,
        current.stream != 0 && current.epoch != 0 && same.stream == current.stream &&
        same.epoch == current.epoch && matches(same, expected_same) && matches(peer, expected_peer));
}

// Reversed depth is proportional to 1 / distance, so a relative tolerance on
// it is a relative tolerance on distance. A reprojected texel that finds a
// source depth within this of the expected one belongs to that surface.
constexpr float kOsrFullDepthTolerance = 0.03F;
// Longest hole run (colour pixels) the inpaint walks before it treats the run
// as open on that side. Stereo bands are tens of pixels; this bounds the cost.
constexpr std::uint32_t kOsrFullMaxRun = 256;
constexpr float kOsrFullDepthAlignX = 0.36F;
constexpr float kOsrFullDepthAlignY = 0.0F;
inline std::array<float,2> osr_full_depth_dejitter(
    std::array<float,2> window_fraction,std::array<float,2> jitter,
    const std::optional<std::array<float,2>>& native_alignment={}) noexcept {
    const auto alignment=native_alignment.value_or(std::array<float,2>{kOsrFullDepthAlignX,kOsrFullDepthAlignY});
    return {-window_fraction[0]+alignment[0]-jitter[0],-window_fraction[1]+alignment[1]-jitter[1]};
}
// A 3x3 depth-texel neighbourhood whose nearest depth exceeds its farthest by
// this ratio holds a silhouette or thin geometry; there the destination eye's
// own previous frame, motion compensated, replaces the warped source when it
// shows the same surface (osr_full_warp.hlsl EdgeRatio, kept in step).
constexpr float kOsrFullEdgeRatio = 1.10F;
constexpr int kOsrFullHaloRadius = 2;
constexpr float kOsrFullHaloParallax = 0.5F;
constexpr float kOsrFullLockedCameraTexels = 1.0F;
constexpr float kOsrFullLockedRatio = 0.5F;
constexpr float kOsrFullLockedDistanceMetres = 0.6F;
constexpr float osr_full_attachment_depth(float depth, bool world_geometry) noexcept {
    return world_geometry ? 2.0F : depth;
}

// Reversed depth of a point straight ahead at view distance `distance` (game
// units) through a row-vector view_to_clip; 2 (never reached) when unknown.
inline float osr_full_depth_at(const float* view_to_clip, float distance) noexcept {
    float depth = 2.0F;
    if (view_to_clip != nullptr && std::isfinite(distance) && distance > 0.0F) {
        constexpr float signs[2]{1.0F, -1.0F};
        for (const float sign : signs) {
            const float z = sign * distance * view_to_clip[10] + view_to_clip[14];
            const float w = sign * distance * view_to_clip[11] + view_to_clip[15];
            if (w > 0.0F && std::isfinite(z / w) && z / w > 0.0F && z / w <= 1.0F) { depth = z / w; break; }
        }
    }
    return depth;
}
// The destination eye's last real frame may be this many publications old and
// still fill what the source eye cannot see. Osr alternates eyes, so 1 is
// the normal distance; a skipped frame makes it 3.
constexpr std::uint64_t kOsrFullMaxHistoryAge = 4;

inline bool osr_full_history_usable(int effective_mode, std::uint64_t publication,
    std::uint64_t history_publication, std::uint64_t previous_source_publication,
    std::uint64_t max_age = kOsrFullMaxHistoryAge) noexcept {
    if (effective_mode != 2 && effective_mode != 3) return false;
    if (!history_publication || history_publication != previous_source_publication) return false;
    if (history_publication >= publication) return false;
    return publication - history_publication <= max_age;
}

// Full OSR owns colour/depth/camera for each accepted eye. A short missing
// native production does not invalidate that exact receipt. The pinned AFW
// provider still requires contiguous A/B/A and must keep its separate prime.
inline bool osr_full_owned_history_usable(int requested, OsrFullFrameIdentity current,
    OsrFullFrameIdentity stored, OsrFullFrameIdentity accepted,
    bool current_camera_valid, bool reset) noexcept {
    if(reset || !current_camera_valid || !current.stream || !current.epoch ||
        !stored.stream || !stored.epoch || stored.stream!=accepted.stream ||
        stored.epoch!=accepted.epoch) return false;
    return osr_full_history_usable(requested,current.publication,stored.publication,accepted.publication);
}

// Flags handed to the shaders (OsrFullConstants::flags).
constexpr std::uint32_t kOsrFullFlagDebug = 1u;
constexpr std::uint32_t kOsrFullFlagHistory = 2u;
// The previous frame of this eye is the primary source everywhere it shows the
// same surface, not only at silhouettes, bands and sky (osr_full_warp.hlsl).
constexpr std::uint32_t kOsrFullFlagHistoryFirst = 4u;
// History splat only: a camera-attached texel follows the camera it is attached
// to, through the matrix in the BackwardSource slot (history clip -> destination
// clip with that camera held), instead of keeping its screen place. UEVR: the
// weapon hangs on the game camera, which the head turns away from.
constexpr std::uint32_t kOsrFullFlagLockedFollows = 64u;
constexpr std::uint32_t kOsrFullFlagWarpKeepsAttached = 128u;
constexpr std::uint32_t kOsrFullFlagColorAlignedN1 = 262144u;
constexpr std::uint32_t kOsrFullFlagSubpixelEyeDetail = 524288u;
constexpr std::uint32_t kOsrFullFlagPreferCurrentMovingSurface = 1048576u;
constexpr std::uint32_t kOsrFullFlagFoveated = 2097152u;

inline std::uint32_t osr_full_flags(bool debug, bool history, bool history_first = true) noexcept {
    return (debug ? kOsrFullFlagDebug : 0u) | (history ? kOsrFullFlagHistory : 0u) |
        (history && history_first ? kOsrFullFlagHistoryFirst : 0u);
}
}  // namespace xrfg
