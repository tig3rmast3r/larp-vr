#include "plan.hpp"
#include <cstdio>
#include <cstdlib>
#include <initializer_list>

using namespace larp_ofa;
#define REQUIRE(condition) do { if (!(condition)) { \
    fprintf(stderr, "line %d: %s\n", __LINE__, #condition); std::exit(1); } } while (0)

static void settings() {
    unsigned valid = 0;
    for (unsigned backend = 0; backend < 4; ++backend) {
        for (unsigned n = 0; n <= 6; ++n) {
            for (unsigned quality = 0; quality <= 101; ++quality) {
                LarpOfaFrame f{sizeof(f), backend, n, quality};
                Plan p;
                const bool expected = backend == 1 && n >= 2 && n <= 4 &&
                    (quality == 25 || quality == 50);
                REQUIRE(plan(f, p) == expected);
                if (!expected) continue;
                ++valid;
                REQUIRE(p.count == n - 1);
                REQUIRE(p.packed(3072) == (quality == 25 ? 768 : 1536));
                REQUIRE(p.packed(2848) == (quality == 25 ? 712 : 1424));
                REQUIRE(p.packed(1) == 64 && p.packed(3073) == p.packed(3072) + 4);
                for (unsigned k = 0; k < p.count; ++k) {
                    const UINT fraction = ((k + 1) * 65535 + n / 2) / n;
                    REQUIRE(p.flags(k) == fraction << 8);
                }
            }
        }
    }
    REQUIRE(valid == 6);
}

static void layouts() {
    // Opaque markers only. No driver or COM calls in this CPU test.
    LarpOfaFrame f{sizeof(f), 1, 2, 50};
    auto* a = reinterpret_cast<ID3D12Resource*>(&f);
    auto* b = reinterpret_cast<ID3D12Resource*>(&f.seq);
    unsigned valid = 0;
    for (unsigned n = 0; n <= 6; ++n) {
        for (unsigned quality = 0; quality <= 101; ++quality) {
            f.multiplier = n;
            f.quality = quality;
            const bool expected = (n >= 2 && n <= 4) && (quality == 25 || quality == 50);
            Plan single{}, stereo{};
            REQUIRE(plan(f, single, Layout::Single) == expected);
            if (!expected) continue;
            ++valid;
            REQUIRE(plan(f, stereo));
            REQUIRE(single.eyes == 1 && stereo.eyes == 2);
            REQUIRE(single != stereo);
            REQUIRE(single.count == n - 1 && single.divisor == 100 / quality);
            for (unsigned k = 0; k < single.count; ++k) {
                REQUIRE(single.target_index(0, k) == k);
                REQUIRE(stereo.target_index(0, k) == 2 * k);
                REQUIRE(stereo.target_index(1, k) == 2 * k + 1);
                REQUIRE(single.flags(k) == stereo.flags(k));
            }
            f.color[0] = nullptr;
            f.color[1] = b;
            REQUIRE(!single.valid_inputs(f) && !stereo.valid_inputs(f));
            f.color[0] = a;
            REQUIRE(!single.valid_inputs(f) && stereo.valid_inputs(f));
            f.color[1] = nullptr;
            REQUIRE(single.valid_inputs(f) && !stereo.valid_inputs(f));
        }
    }
    REQUIRE(valid == 6);
}

static void independent_eyes() {
    LarpOfaFrame f{sizeof(f), 1, 4, 25};
    History left, right;
    f.seq = 20;
    left.commit(f.seq);
    REQUIRE(right.next(f) == Step::Prime);
    right.commit(f.seq);
    ++f.seq;
    REQUIRE(left.next(f) == Step::Interpolate && right.next(f) == Step::Interpolate);
    left.commit(f.seq);
    REQUIRE(left.next(f) == Step::Repeat && right.next(f) == Step::Interpolate);
    ++f.seq;
    REQUIRE(left.next(f) == Step::Interpolate && right.next(f) == Step::Prime);
    right.interrupt();
    REQUIRE(left.next(f) == Step::Interpolate && right.next(f) == Step::Prime);
}

static void continuity() {
    LarpOfaFrame f{sizeof(f), 1, 2, 50};
    History history;
    REQUIRE(history.next(f) == Step::Prime);
    history.commit(f.seq);
    REQUIRE(history.next(f) == Step::Repeat);
    ++f.seq;
    REQUIRE(history.next(f) == Step::Interpolate);
    history.interrupt();
    REQUIRE(history.next(f) == Step::Prime);
    history.commit(f.seq);
    f.seq += 2;
    REQUIRE(history.next(f) == Step::Prime);
    history.commit(f.seq);
    ++f.seq;
    f.reset = 1;
    REQUIRE(history.next(f) == Step::Prime);
    f.reset = 0;
    history.commit(UINT64_MAX);
    f.seq = 0;
    REQUIRE(history.next(f) == Step::Prime);
}

static void validation() {
    LarpOfaFrame f{sizeof(f), 1, 2, 50};
    Plan p;
    f.reset = 2;
    REQUIRE(!plan(f, p));
    f.reset = 0;
    f.reserved = 1;
    REQUIRE(!plan(f, p));
    f.reserved = 0;
    --f.size;
    REQUIRE(!plan(f, p));
    ++f.size;
    D3D12_RESOURCE_DESC d{};
    d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    d.Width = 256;
    d.Height = 128;
    d.DepthOrArraySize = d.MipLevels = d.SampleDesc.Count = 1;
    d.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    REQUIRE(supported(d));
    d.DepthOrArraySize = 2;
    REQUIRE(!supported(d));
    d.DepthOrArraySize = 1;
    d.SampleDesc.Count = 2;
    REQUIRE(!supported(d));
    d.SampleDesc.Count = 1;
    d.Format = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
    REQUIRE(!supported(d));

    void* handle{};
    LarpOfaResult result{sizeof(result)};
    REQUIRE(ofxr_ofa_submit_v1(&handle, &f, &result) < 0);
    REQUIRE(!handle && !result.count && result.stage == 10 && result.hr == E_INVALIDARG);
    REQUIRE(ofxr_ofa_submit_v1(&handle, nullptr, &result) < 0);
    REQUIRE(ofxr_ofa_submit_v1(&handle, &f, nullptr) < 0);
    for (auto& pair : result.pairs) {
        pair[0] = pair[1] = reinterpret_cast<ID3D12Resource*>(&f);
    }
    REQUIRE(ofxr_ofa_submit_eye_v1(&handle, &f, &result) < 0);
    REQUIRE(!handle && !result.count && result.stage == 10 && result.hr == E_INVALIDARG);
    for (auto& pair : result.pairs) REQUIRE(!pair[0] && !pair[1]);
    REQUIRE(ofxr_ofa_submit_eye_v1(&handle, nullptr, &result) < 0);
    REQUIRE(ofxr_ofa_submit_eye_v1(&handle, &f, nullptr) < 0);
    --result.size;
    REQUIRE(ofxr_ofa_submit_eye_v1(&handle, &f, &result) < 0);
    ofxr_ofa_destroy_v1(nullptr);
}

static void hybrid_guides() {
    LarpOfaGuide g{sizeof(g), 960, 540, 0, reinterpret_cast<ID3D12Resource*>(&g), {960.f,-540.f}, {.25f,-.5f}};
    REQUIRE(valid_guide(g));
    D3D12_RESOURCE_DESC d{};
    d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    d.Width = 1024;
    d.Height = 560;
    d.DepthOrArraySize = d.MipLevels = d.SampleDesc.Count = 1;
    d.Format = DXGI_FORMAT_R16G16_FLOAT;
    REQUIRE(supports_guide(d, g));
    d.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    REQUIRE(!supports_guide(d, g));
    d.Format = DXGI_FORMAT_R16G16_TYPELESS;
    d.Width = 959;
    REQUIRE(!supports_guide(d, g));
    auto bad = g;
    bad.size -= 1;
    REQUIRE(!valid_guide(bad));
    bad = g; bad.scale[0] = 0.f;
    REQUIRE(!valid_guide(bad));
    bad = g; bad.scale[1] = NAN;
    REQUIRE(!valid_guide(bad));
    bad = g; bad.jitter[0] = INFINITY;
    REQUIRE(!valid_guide(bad));
    bad = g; bad.motion = nullptr;
    REQUIRE(!valid_guide(bad));
    void* handle{};
    LarpOfaResult result{sizeof(result)};
    REQUIRE(ofxr_ofa_begin_hybrid_eye_v1(&handle, nullptr, nullptr, &result) < 0);
    REQUIRE(ofxr_ofa_draw_hybrid_phase_v1(nullptr, 1, 1, nullptr) == E_INVALIDARG);
    REQUIRE(ofxr_ofa_begin_hybrid_eye_v2(&handle, nullptr, &g, nullptr, 1, &result) < 0);
    REQUIRE(ofxr_ofa_draw_hybrid_phase_v2(nullptr, 1, 1, nullptr, nullptr) == E_INVALIDARG);
    REQUIRE(ofxr_ofa_submit_hybrid_eye_v1(&handle, nullptr, nullptr, &result) < 0);
    REQUIRE(!handle && !result.count && result.stage == 10);
}

static void depth_guides() {
    LarpOfaGuide g{sizeof(g), 1520, 1296};
    D3D12_RESOURCE_DESC d{};
    d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    d.Width = 1536;
    d.Height = 1296;
    d.DepthOrArraySize = d.MipLevels = d.SampleDesc.Count = 1;
    d.Format = DXGI_FORMAT_R32_TYPELESS;
    REQUIRE(supports_depth(d, g));
    d.Format = DXGI_FORMAT_R32_FLOAT;
    REQUIRE(supports_depth(d, g));
    REQUIRE(depth_view_format(DXGI_FORMAT_R32_TYPELESS) == DXGI_FORMAT_R32_FLOAT);
    REQUIRE(depth_view_format(DXGI_FORMAT_R32_FLOAT) == DXGI_FORMAT_R32_FLOAT);
    d.Format = DXGI_FORMAT_R32G8X24_TYPELESS;
    d.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
    REQUIRE(supports_depth(d, g));
    REQUIRE(depth_view_format(d.Format) == DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS);
    d.Flags |= D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
    REQUIRE(!supports_depth(d, g));
    d.Flags = D3D12_RESOURCE_FLAG_NONE;
    for (auto fmt : { DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
                       DXGI_FORMAT_X32_TYPELESS_G8X24_UINT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R16G16_FLOAT }) {
        d.Format = fmt;
        REQUIRE(!supports_depth(d, g));
    }
    d.Format = DXGI_FORMAT_R32_FLOAT;
    auto bad = d; bad.Height--;
    REQUIRE(!supports_depth(bad, g));
    bad = d; bad.Width = g.width - 1;
    REQUIRE(!supports_depth(bad, g));
    bad = d; bad.SampleDesc.Count = 2;
    REQUIRE(!supports_depth(bad, g));
    bad = d; bad.MipLevels = 2;
    REQUIRE(!supports_depth(bad, g));
    bad = d; bad.DepthOrArraySize = 2;
    REQUIRE(!supports_depth(bad, g));
    bad = d; bad.Flags = D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE;
    REQUIRE(!supports_depth(bad, g));

    DepthGuide depth{nullptr, 1};
    REQUIRE(depth.flags() == 0u);
    depth.image = reinterpret_cast<ID3D12Resource*>(&d);
    REQUIRE(depth.flags() == 0x80008000u);
    depth.inverted = 0;
    REQUIRE(depth.flags() == 0x8000u);
}

int main() {
    depth_guides();
    hybrid_guides();
    settings();
    layouts();
    independent_eyes();
    continuity();
    validation();
    std::puts("OFA CPU tests passed: stereo, mono, Hybrid guide validation, independent histories, fractions and ABI");
}
