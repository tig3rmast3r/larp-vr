#include "plan.hpp"
#include <cstdio>
#include <cstdlib>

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
    ofxr_ofa_destroy_v1(nullptr);
}

int main() {
    settings();
    continuity();
    validation();
    std::puts("OFA CPU tests passed: six modes, scales, fractions, continuity, ABI validation");
}
