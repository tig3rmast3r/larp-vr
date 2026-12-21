#pragma once

#include "abi.h"
#include "xrfg/osr_renderer.hpp"
#include "xrfg/osr_depth_format.hpp"
#include "xrfg/osr_native_motion.hpp"
#include "xrfg/osr_full_warp.hpp"

#include <array>
#include <cmath>
#include <cstdint>
#include <memory>

namespace larp {

// The submitting thread serializes push/synthesize and waits for completion.
// Rust keeps the three snapshots leased from its Arc pool during the call.
// COM ownership by itself doesn't stop that pool from recycling a texture.
class Guides {
    using Frame = xrfg::DlssMotionVectorFrame;
    using Snapshot = std::shared_ptr<const Frame>;

    Snapshot last_, older_;
    uint64_t epoch_{};
    uint32_t last_eye_{};
    DXGI_FORMAT color_format_{}, depth_format_{}, motion_format_{};

    bool reject(uint32_t why) noexcept {
        last_.reset();
        older_.reset();
        guide = {};
        history = 0;
        error = why;
        return false;
    }

    static bool texture(const D3D12_RESOURCE_DESC& d) noexcept {
        return d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D &&
               d.DepthOrArraySize == 1 && d.SampleDesc.Count == 1 &&
               d.Width && d.Height && d.Width <= D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION &&
               d.Height <= D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION &&
               !(d.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE);
    }

    static bool owned_by(ID3D12DeviceChild* object, ID3D12Device* device) noexcept {
        Microsoft::WRL::ComPtr<ID3D12Device> owner;
        return SUCCEEDED(object->GetDevice(IID_PPV_ARGS(&owner))) && owner.Get() == device;
    }

    bool camera(const LarpFrame& f) noexcept {
        // grcViewport rows are right, up, back, position. Use an equivalent
        // +Z-forward projection so the scene and native-motion paths both
        // decode the same axes with the standard Osr camera configuration.
        const auto dot = [&](int i, int j) {
            double sum = 0;
            for (int k = 0; k < 3; ++k)
                sum += double(f.camera[i*4+k]) * f.camera[j*4+k];
            return sum;
        };
        for (int i = 0; i < 3; ++i) {
            if (!std::isfinite(f.camera[12+i])) return false;
            for (int j = 0; j <= i; ++j)
                if (!(std::abs(dot(i, j) - (i == j ? 1.0 : 0.0)) < 0.02)) return false;
            guide.camera_right[i] = f.camera[i];
            guide.camera_up[i] = f.camera[4+i];
            guide.camera_forward[i] = -f.camera[8+i];
            guide.camera_position[i] = f.camera[12+i];
        }

        const double n = f.near_z, z = f.far_z;
        if (!(n > 0 && z > n && std::isfinite(z) && f.fov_rad > 0.01F &&
              f.fov_rad < 3.1F && f.baseline > 0 && std::isfinite(f.baseline) &&
              f.ipd_metres >= 0.01F && f.ipd_metres <= 0.20F)) return false;
        const double aspect = double(guide.output_width) / guide.output_height;
        const double t = std::tan(0.5 * f.fov_rad);
        const double a = f.inverted ? -n/(z-n) : z/(z-n);
        const double b = f.inverted ? n*z/(z-n) : -n*z/(z-n);
        guide.camera_view_to_clip = {
            float(1/(t*aspect)),0,0,0, 0,float(1/t),0,0,
            0,0,float(a),1, 0,0,float(b),0};
        guide.camera_clip_to_view = {
            float(t*aspect),0,0,0, 0,float(t),0,0,
            0,0,0,float(1/b), 0,0,1,float(-a/b)};
        for (float v : guide.camera_view_to_clip) if (!std::isfinite(v)) return false;
        for (float v : guide.camera_clip_to_view) if (!std::isfinite(v)) return false;

        guide.camera_near = f.near_z;
        guide.camera_far = f.far_z;
        guide.camera_fov_vertical = f.fov_rad;
        guide.depth_inverted = f.inverted != 0;
        guide.camera_data_valid = guide.camera_matrices_valid = true;
        guide.calibrated_game_eye_baseline = f.baseline;

        // Both views are parallel in the game's full, pre-OpenXR image.
        // The producer already included rotation and the source eye offset.
        const float h = float(std::atan(t * aspect)), v = 0.5F * f.fov_rad;
        source = {};
        source.fov = {-h,h,v,-v};
        source.logical_eye = f.eye;
        source.array_slice = 0;
        source.image_rect = {0,0,guide.output_width,guide.output_height};
        source.pose.position.x = (f.eye ? 0.5F : -0.5F) * f.ipd_metres;
        destination = source;
        destination.logical_eye = 1 - f.eye;
        destination.pose.position.x = -source.pose.position.x;
        return true;
    }

public:
    Frame guide{};
    xrfg::D3D12ReprojectionView source{}, destination{};
    xrfg::embedded::OsrSettings settings{};
    uint32_t history{}, error{};

    // A valid guide can be a warm-up. Bit 4 means the unmodified Osr
    // motion composer accepts the exact current, opposite and same-eye trio.
    [[nodiscard]] bool push(const LarpFrame& f) {
        history = error = 0;
        guide = {};
        settings = {};
        settings.mode = 3;
        settings.osr = static_cast<int>(xrfg::OsrReconstruction::full);
        if (f.size != sizeof(f) || f.eye > 1 || !f.seq || !f.device || !f.queue ||
            !f.color || !f.depth || !f.motion || f.motion == f.depth ||
            f.color == f.motion || f.color == f.depth) return reject(1);
        if (!owned_by(f.queue, f.device) || !owned_by(f.color, f.device) ||
            !owned_by(f.depth, f.device) || !owned_by(f.motion, f.device)) return reject(2);
        const auto c = f.color->GetDesc(), d = f.depth->GetDesc(), m = f.motion->GetDesc();
        if (!texture(c) || !texture(d) || !texture(m) ||
            !f.render[0] || !f.render[1] || d.Width < f.render[0] || d.Height < f.render[1] ||
            m.Width < f.render[0] || m.Height < f.render[1]) return reject(3);
        if (xrfg::osr_depth_format(d.Format).srv == DXGI_FORMAT_UNKNOWN ||
            xrfg::osr_motion_srv_format(m.Format) == DXGI_FORMAT_UNKNOWN) return reject(4);
        if (f.jittered || !std::isfinite(f.frame_ms) || f.frame_ms <= 0 ||
            !std::isfinite(f.scale[0]) || !std::isfinite(f.scale[1]) ||
            !f.scale[0] || !f.scale[1] ||
            !std::isfinite(f.jitter[0]) || !std::isfinite(f.jitter[1])) return reject(5);

        guide.output_width = static_cast<uint32_t>(c.Width);
        guide.output_height = c.Height;
        guide.depth_width = guide.motion_width = f.render[0];
        guide.depth_height = guide.motion_height = f.render[1];
        if (!camera(f)) return reject(6);

        const bool adjacent = last_ && !last_->reset && !f.reset && last_eye_ != f.eye &&
            last_->publication + 1 == f.seq && last_->producer_queue.Get() == f.queue &&
            last_->verified_producer_device.Get() == f.device &&
            last_->output_width == c.Width && last_->output_height == c.Height &&
            last_->motion_width == f.render[0] && last_->motion_height == f.render[1] &&
            last_->scale_x == f.scale[0] && last_->scale_y == f.scale[1] &&
            last_->depth_inverted == guide.depth_inverted &&
            c.Format == color_format_ && d.Format == depth_format_ && m.Format == motion_format_;
        if (!adjacent) {
            older_.reset();
            last_.reset();
            ++epoch_;
        }
        if (last_ && (last_->motion_vectors.Get() == f.motion || last_->depth.Get() == f.depth))
            return reject(7);

        guide.stream = reinterpret_cast<uintptr_t>(f.queue);
        guide.epoch = epoch_;
        guide.serial = guide.publication = guide.native_production_sequence = f.seq;
        guide.camera_frame_token = uint32_t((f.seq - 1) % UINT32_MAX + 1);
        guide.camera_frame_token_valid = true;
        guide.producer_queue = f.queue;
        guide.verified_producer_device = f.device;
        guide.output = f.color;
        guide.motion_vectors = f.motion;
        guide.depth = f.depth;
        guide.depth_snapshot_device = guide.motion_snapshot_device = f.device;
        guide.motion_retention = std::make_shared<xrfg::DlssSnapshotRetention>();
        guide.depth_retention = std::make_shared<xrfg::DlssSnapshotRetention>();
        guide.resource_state = guide.depth_resource_state = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        guide.frame_time_delta_ms = f.frame_ms;
        guide.scale_x = f.scale[0];
        guide.scale_y = f.scale[1];
        // LARP samples the render grid at color / ratio - jitter. Osr's
        // full-eye depth offset is alignment - guide jitter. There is no
        // cropped Osr viewport here, so make that offset exactly +LARP jitter.
        guide.osr_depth_alignment = std::array<float, 2>{0.F, 0.F};
        guide.jitter_x = -f.jitter[0];
        guide.jitter_y = -f.jitter[1];
        guide.jittered = f.jittered != 0;
        // Only unjittered N1 input is admitted above. Its displacement is
        // already between resolved colors. The raster lookup alone needs
        // current - previous LARP jitter when sampling the opposite guide.
        guide.raw_motion_color_aligned = true;
        guide.reset = f.reset != 0;
        guide.raw_motion_native_span = 1;
        guide.raw_motion_native_span_confirmed = true;
        guide.compose_native_object_history = true;
        guide.raw_camera_motion_included = 1;

        // Save a plain producer receipt before attaching any links. The
        // synthesizer owns its color history, only the guides are reused.
        auto current = std::make_shared<Frame>(guide);
        current->output.Reset();
        if (last_) {
            guide.previous_opposite_guide = last_;
            guide.previous_jitter_x = last_->jitter_x;
            guide.previous_jitter_y = last_->jitter_y;
            history |= 1;
        }
        if (older_) {
            guide.previous_same_guide = older_;
            guide.previous_same_native_camera = xrfg::dlss_native_camera_history(*older_);
            guide.previous_serial = older_->serial;
            history |= 2;
            xrfg::OsrNativeMotionConstants constants{};
            unsigned failure{};
            if (!xrfg::osr_native_motion_constants(guide, 0, 0, constants, failure))
                return reject(100 + failure);
            history |= 4;
        }
        older_ = std::move(last_);
        last_ = std::move(current);
        last_eye_ = f.eye;
        color_format_ = c.Format;
        depth_format_ = d.Format;
        motion_format_ = m.Format;
        return true;
    }
};

} // namespace larp
