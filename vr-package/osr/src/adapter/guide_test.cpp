#include "guide.hpp"
#include "xrfg/osr_guide_window.hpp"

#include <dxgi1_4.h>
#include <cstdio>
#include <stdexcept>

#pragma comment(lib, "d3d12.lib")
#pragma comment(lib, "dxgi.lib")

namespace {
using Microsoft::WRL::ComPtr;

void check(bool ok, const char* message) {
    if (!ok) throw std::runtime_error(message);
}
void api(HRESULT hr) {
    if (FAILED(hr)) {
        std::fprintf(stderr, "D3D12 fixture failed (0x%08lx)\n", static_cast<unsigned long>(hr));
        throw std::runtime_error("WARP setup");
    }
}
bool close(float x, float y) { return std::abs(x-y) < 1e-5F; }

void verify_sampling(const xrfg::DlssMotionVectorFrame& g, const LarpFrame& now,
                     const LarpFrame& prev, std::array<float,2> expected_offset) {
    const auto& middle = *g.previous_opposite_guide;
    constexpr std::array<float,2> zero{};
    check(g.osr_depth_alignment && *g.osr_depth_alignment == zero &&
          middle.osr_depth_alignment && *middle.osr_depth_alignment == zero &&
          g.raw_motion_color_aligned && middle.raw_motion_color_aligned &&
          !g.jittered && !middle.jittered, "full raster, unjittered color motion");
    check(g.motion_vectors.Get() == now.motion && g.depth.Get() == now.depth &&
          g.output.Get() == now.color && middle.motion_vectors.Get() == prev.motion &&
          middle.depth.Get() == prev.depth && g.scale_x == now.scale[0] &&
          g.scale_y == now.scale[1], "unaltered raw LARP N1 resources and scale");
    check(g.jitter_x == -now.jitter[0] && g.jitter_y == -now.jitter[1] &&
          middle.jitter_x == -prev.jitter[0] && middle.jitter_y == -prev.jitter[1] &&
          g.previous_jitter_x == middle.jitter_x && g.previous_jitter_y == middle.jitter_y,
          "LARP jitter converted at both endpoints");

    xrfg::OsrNativeMotionConstants native{};
    unsigned failure{};
    check(xrfg::osr_native_motion_constants(g,0,0,native,failure) &&
          native.padding[0] == 1 && native.padding[1] == 1 &&
          native.jitter_difference == zero, "no jitter displacement in camera-only fallback");
    const auto sampling = xrfg::osr_native_motion_sampling_constants(g,native);
    check(sampling.padding[0] == 1 && sampling.padding[1] == 2 &&
          sampling.jitter_difference == zero && sampling.scale == native.scale &&
          sampling.middle_raster_offset == expected_offset, "stock depth-checked N1 composition");

    const auto dejitter = xrfg::osr_full_depth_dejitter(zero, {g.jitter_x,g.jitter_y},
                                                       g.osr_depth_alignment);
    const auto depth_rect = xrfg::guide_depth_sample_rect(g);
    const auto motion_rect = xrfg::guide_motion_sample_rect(g);
    constexpr float raw_flow[] = {2.F,-1.25F};
    for (unsigned axis=0; axis<2; ++axis) {
        // pd_prepare.inl samples the raster at color / ratio - J. The raw
        // N1 flow is in resolved color coordinates, so the jitter difference
        // belongs only in the lookup of the previous raster.
        check(dejitter[axis] == now.jitter[axis] &&
              depth_rect[axis] == -now.jitter[axis] && motion_rect[axis] == -now.jitter[axis],
              "same color-to-depth and motion lookup as LARP");
        const float raster = 24.5F;
        const float color = raster + dejitter[axis];
        const float flow = raw_flow[axis] * sampling.scale[axis];
        const float prior = raster + flow + sampling.middle_raster_offset[axis];
        check(close(prior, color + flow - prev.jitter[axis]) &&
              close(sampling.middle_raster_offset[axis], now.jitter[axis] - prev.jitter[axis]),
              "current minus previous phase at N1 lookup only");
    }
}

void run(bool submit, bool hardware) {
    // WARP by default. --hardware selects the default GPU. No title resources or headset.
    ComPtr<ID3D12Debug> debug;
    if (submit && SUCCEEDED(D3D12GetDebugInterface(IID_PPV_ARGS(&debug))))
        debug->EnableDebugLayer();
    ComPtr<IDXGIFactory4> factory;
    ComPtr<IDXGIAdapter> adapter;
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue;
    api(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
    if (!hardware) api(factory->EnumWarpAdapter(IID_PPV_ARGS(&adapter)));
    api(D3D12CreateDevice(adapter.Get(), D3D_FEATURE_LEVEL_11_0, IID_PPV_ARGS(&device)));
    D3D12_COMMAND_QUEUE_DESC q{};
    api(device->CreateCommandQueue(&q, IID_PPV_ARGS(&queue)));
    auto make = [&](DXGI_FORMAT format, unsigned width, unsigned height) {
        D3D12_HEAP_PROPERTIES heap{};
        heap.Type = D3D12_HEAP_TYPE_DEFAULT;
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
        desc.Width = width;
        desc.Height = height;
        desc.DepthOrArraySize = desc.MipLevels = 1;
        desc.Format = format;
        desc.SampleDesc.Count = 1;
        ComPtr<ID3D12Resource> resource;
        api(device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, nullptr, IID_PPV_ARGS(&resource)));
        return resource;
    };
    auto color = make(DXGI_FORMAT_R8G8B8A8_UNORM, 192, 144);
    std::array<ComPtr<ID3D12Resource>,3> depth, motion;
    for (auto& d : depth) d = make(DXGI_FORMAT_R32G8X24_TYPELESS, 104, 80);
    for (auto& m : motion) m = make(DXGI_FORMAT_R16G16_FLOAT, 104, 80);

    auto make_frame = [&](unsigned seq) {
        LarpFrame f{};
        f.size = sizeof(f);
        f.seq = seq;
        f.eye = (seq-1) % 2;
        f.device = device.Get();
        f.queue = queue.Get();
        f.color = color.Get();
        f.depth = depth[seq%3].Get();
        f.motion = motion[seq%3].Get();
        f.render[0] = 96;
        f.render[1] = 72;
        f.scale[0] = 1.5F;
        f.scale[1] = -2.F;
        // Distinct nonzero XY phases even across successive real frames of one eye.
        constexpr float phases[][2] = {{0.375F,-0.25F},{-0.5F,0.375F},
                                       {0.25F,-0.125F},{-0.125F,0.25F}};
        f.jitter[0] = phases[(seq-1)%4][0];
        f.jitter[1] = phases[(seq-1)%4][1];
        f.near_z = 0.1F;
        f.far_z = 1000;
        f.fov_rad = 1.570796327F;
        f.baseline = 0.064F;
        f.ipd_metres = 0.064F;
        f.frame_ms = 22;
        f.inverted = 1;
        f.camera[0] = f.camera[5] = f.camera[10] = f.camera[15] = 1;
        f.camera[12] = (f.eye ? 0.5F : -0.5F) * f.baseline;
        // Move toward negative world Z, independent of the stereo offset.
        f.camera[14] = -float(seq) * 0.25F;
        return f;
    };

    larp::Guides guides;
    check(guides.push(make_frame(1)) && guides.history == 0, "A warm-up");
    check(guides.push(make_frame(2)) && guides.history == 1, "B warm-up");
    const auto left = make_frame(3);
    check(guides.push(left) && guides.history == 7, "A/B/A admission");
    const auto& g = guides.guide;
    const auto& p = g.camera_view_to_clip;
    const auto& fov = guides.source.fov;
    const auto window = xrfg::osr_guide_window(p, fov.angle_left, fov.angle_right,
        fov.angle_up, fov.angle_down, g.output_width, g.output_height, g.motion_width,
        g.motion_height, g.output_width, g.output_height);
    check(window && !window->x && !window->y && window->width == 96 && window->height == 72,
        "unchanged full color FOV and exact render subrect");
    check(guides.settings.mode == 3 && guides.settings.osr == 2, "stock combined full OSR");
    check(guides.source.logical_eye == 0 && guides.destination.logical_eye == 1 &&
          close(guides.destination.pose.position.x - guides.source.pose.position.x, 0.064F),
          "parallel eye pair");
    check(g.motion_vectors.Get() == motion[0].Get() && g.depth.Get() == depth[0].Get() &&
          g.previous_opposite_guide->motion_vectors.Get() == motion[2].Get() &&
          g.previous_same_guide->motion_vectors.Get() == motion[1].Get() &&
          g.previous_serial == 1 && g.previous_same_native_camera->publication == 1 &&
          !g.previous_opposite_guide->previous_opposite_guide &&
          !g.previous_same_guide->previous_same_guide, "immutable finite snapshots");
    check(g.raw_motion_native_span == 1 && g.raw_motion_native_span_confirmed &&
          g.compose_native_object_history && !g.raw_motion_variable_interval &&
          !g.gta_headlock && !g.osr_native_cabin_motion,
          "confirmed raw original N1 only");
    verify_sampling(g,left,make_frame(2),{0.75F,-0.5F});

    const auto z = [&](float distance) { return p[10] + p[14] / distance; };
    check(close(z(g.camera_near),1) && close(z(g.camera_far),0), "reversed finite depth");
    xrfg::OsrNativeMotionConstants constants{};
    unsigned failure{};
    check(xrfg::osr_native_motion_constants(g,0,0,constants,failure) &&
          constants.scale[0] == 1.5F && constants.scale[1] == -2.F &&
          constants.padding[0] == 1 && constants.padding[1] == 1, "stock N1 pair accepted");
    const auto verify = [&](const std::array<float,16>& m, float dx, float dz) {
        const float w = z(2)*m[11] + m[15];
        check(close((z(2)*m[8] + m[12])/w, dx*p[0]/(2+dz)) &&
              close((z(2)*m[10] + m[14])/w, z(2+dz)), "native clip transform");
    };
    verify(constants.opposite,-0.064F,0.25F);
    verify(constants.same,0,0.5F);
    verify(constants.stereo,0.064F,0.25F);
    const auto id = [](const auto& frame) {
        return xrfg::OsrFullFrameIdentity{frame.publication,frame.stream,frame.epoch};
    };
    const auto cur = id(g), peer = id(*g.previous_opposite_guide), same = id(*g.previous_same_guide);
    check(xrfg::osr_full_adjacent_motion_usable(cur,peer,peer,g.raw_motion_native_span,
        g.raw_motion_native_span_confirmed,true,g.reset) &&
        xrfg::osr_full_current_motion_usable(cur,peer,same,peer,id(*g.previous_same_native_camera),2,true,false),
        "stock adjacent motion gate with matching retained history");
    const auto right = make_frame(4);
    check(guides.push(right) && guides.history == 7 && g.previous_serial == 2,
        "B/A/B continuity");
    verify_sampling(g,right,left,{-0.375F,0.375F});
    check(guides.push(make_frame(7)) && !guides.history && g.epoch != cur.epoch, "sequence gap");
    auto repeat = make_frame(8);
    repeat.eye = 0;
    check(guides.push(repeat) && !guides.history, "repeated eye");
    auto reset = make_frame(9);
    reset.reset = 1;
    check(guides.push(reset) && g.reset && !guides.history, "explicit reset");
    check(guides.push(make_frame(10)) && !guides.history, "reset excluded from history");
    auto invalid = make_frame(11);
    invalid.camera[0] = 0;
    check(!guides.push(invalid) && guides.error == 6 && !guides.history, "invalid basis");
    invalid = make_frame(12);
    invalid.render[0] = 105;
    check(!guides.push(invalid) && guides.error == 3, "bounds");
    invalid = make_frame(13);
    invalid.jittered = 1;
    check(!guides.push(invalid) && guides.error == 5, "unsupported jittered vectors");
    auto normal = make_frame(14);
    normal.inverted = 0;
    check(guides.push(normal) && !guides.history && close(z(g.camera_near),0) &&
          close(z(g.camera_far),1), "ordinary depth");
    if (!submit) return;
    ComPtr<ID3D12InfoQueue> info;
    device.As(&info);
    auto verify_device = [&] {
        bool ok = true;
        if (info) {
            for (UINT64 i=0; i<info->GetNumStoredMessages(); ++i) {
                SIZE_T size{};
                info->GetMessage(i, nullptr, &size);
                auto storage = std::make_unique<char[]>(size);
                auto msg = reinterpret_cast<D3D12_MESSAGE*>(storage.get());
                api(info->GetMessage(i, msg, &size));
                if (msg->Severity <= D3D12_MESSAGE_SEVERITY_WARNING)
                    std::fprintf(stderr, "%s\n", msg->pDescription);
                if (msg->Severity <= D3D12_MESSAGE_SEVERITY_ERROR) ok = false;
            }
            info->ClearStoredMessages();
        }
        api(device->GetDeviceRemovedReason());
        check(ok, "D3D12 validation");
    };
    std::printf("D3D12 debug layer=%d\n", info ? 1 : 0);
    ComPtr<ID3D12Fence> submitted;
    if (!hardware) api(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&submitted)));
    for (unsigned seq : {1,2,3,4,5,6,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24}) {
        auto f = make_frame(seq);
        f.scale[0] = f.scale[1] = 1;
        f.ipd_metres = 0.068F;
        f.baseline = seq >= 9 ? 3 * f.ipd_metres : f.ipd_metres;
        f.camera[12] = (f.eye ? 0.5F : -0.5F) * f.baseline;
        f.near_z = 0.05F;
        f.fov_rad = 1.3962634F;
        const auto original = f;
        LarpReceipt r{sizeof(r)};
        const auto call = [&]() {
#ifdef XRFG_LARP_CABIN
            if (seq < 13) return ofxr_osr_v1(&f,&r);
            return ofxr_osr_v2(&f,&r, seq < 19 ? LarpFirstPersonCabin : 0u);
#else
            return ofxr_osr_v1(&f,&r);
#endif
        };
        const int rc = call();
        // WARP JIT compilation can exceed the live provider frame budget.
        // Drain the software queue before reusing the input fixtures.
        if (submitted && rc == 1) {
            api(queue->Signal(submitted.Get(), seq));
            api(submitted->SetEventOnCompletion(seq, nullptr));
        }
        check(f.motion == original.motion && f.depth == original.depth && f.color == original.color &&
              f.scale[0] == original.scale[0] && f.scale[1] == original.scale[1] &&
              f.jitter[0] == original.jitter[0] && f.jitter[1] == original.jitter[1],
              "DLL preserves borrowed inputs and raw jitter");
        std::printf("seq=%u eye=%u rc=%d status=%u hr=%08x history=%u\n",
            seq, f.eye, rc, r.status, unsigned(r.hr), r.history);
        std::fflush(stdout);
        verify_device();
        bool warming = seq <= 2 || seq == 9 || seq == 10;
#ifdef XRFG_LARP_CABIN
        // A reset guide cannot be the preceding endpoint of a new pair.
        // Assert that neither side of the mode change reuses those inputs.
        if ((seq>=13 && seq<=15) || (seq>=19 && seq<=21)) {
            warming = true;
            check(r.history == (seq==15 || seq==21 ? 1u : 0u), "cabin change invalidates both guides");
        }
#endif
        if (warming) {
            check(!rc && r.status == 2 && !r.output, "warm-up on startup and gap");
        } else {
            check(rc == 1 && r.status == 0 && r.output && r.output != f.color &&
                  r.history == 7 && r.output->GetDesc().Width == 192 &&
                  r.output->GetDesc().Height == 144, "full OSR output");
            auto* produced = r.output;
            check(call() == 1 && r.status == 1 && r.output == produced,
                "replay reuses synthesis");
        }
    }
    ComPtr<ID3D12Fence> done;
    api(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&done)));
    api(queue->Signal(done.Get(), 1));
    api(done->SetEventOnCompletion(1,nullptr));
    verify_device();
    check(!GetModuleHandleW(L"PDAFWPlugin.dll"), "AFW provider not loaded");
}
} // namespace

int main(int argc, char** argv) {
    try {
        const bool submit = argc == 2 && std::string_view(argv[1]) == "--submit";
        const bool hardware = argc == 2 && std::string_view(argv[1]) == "--hardware";
        check(argc == 1 || submit || hardware, "usage: guide_test [--submit | --hardware]");
        run(submit || hardware, hardware);
        std::puts(hardware ? "LARP full OSR DLL: PASS (D3D12 default adapter)" :
                  submit ? "LARP full OSR DLL: PASS (D3D12 WARP)" :
            "LARP raw guides to stock OSR: PASS (CPU/WARP, no submissions)");
        std::fflush(stdout);
        return 0;
    } catch (const std::exception& e) {
        std::fprintf(stderr, "FAIL: %s\n", e.what());
        return 1;
    }
}
