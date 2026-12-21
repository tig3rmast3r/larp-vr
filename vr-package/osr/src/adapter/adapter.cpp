#define OFXR_LARP_EXPORTS
#include "guide.hpp"
#ifdef XRFG_LARP_CAPTURE
#include "xrfg/two_frame_capture.hpp"
#endif
#include <mutex>

namespace {
using Microsoft::WRL::ComPtr;
constexpr auto read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

int fail(LarpReceipt& r, unsigned stage, HRESULT hr) noexcept {
    r.status = stage;
    r.hr = hr;
    return -1;
}

// One VR worker. All lists, including the consumer, run on the same direct
// queue. Retire only on reuse, never block between synthesis and presentation.
struct Context {
    larp::Guides inputs;
    xrfg::OsrSynthesizer renderer;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList> before, after;
    ComPtr<ID3D12Fence> fence;
    ComPtr<ID3D12Resource> output;
    UINT64 ticket{};
    bool produced{};
    bool cabin{};

    HRESULT retire() const {
        if (!ticket) return S_OK;
        const auto value = fence->GetCompletedValue();
        if (value == UINT64_MAX) return DXGI_ERROR_DEVICE_REMOVED;
        if (value >= ticket) return S_OK;
        HANDLE done = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!done) return HRESULT_FROM_WIN32(GetLastError());
        HRESULT hr = fence->SetEventOnCompletion(ticket, done);
        if (SUCCEEDED(hr) && WaitForSingleObject(done, 2000) != WAIT_OBJECT_0)
            hr = HRESULT_FROM_WIN32(ERROR_TIMEOUT);
        CloseHandle(done);
        return hr;
    }

    HRESULT open(const LarpFrame& f) {
        queue = f.queue;
        if (queue->GetDesc().Type != D3D12_COMMAND_LIST_TYPE_DIRECT) return E_INVALIDARG;
        HRESULT hr = f.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence));
        if (FAILED(hr)) return hr;
        hr = f.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&allocator));
        if (FAILED(hr)) return hr;
        for (auto list : {&before, &after}) {
            hr = f.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
                allocator.Get(), nullptr, IID_PPV_ARGS(list));
            if (FAILED(hr)) return hr;
            hr = (*list)->Close();
            if (FAILED(hr)) return hr;
        }
        return renderer.initialize(f.device, f.queue);
    }

    HRESULT prepare(const LarpFrame& f) {
        auto desc = f.color->GetDesc();
        if (!output || output->GetDesc().Width != desc.Width ||
            output->GetDesc().Height != desc.Height || output->GetDesc().Format != desc.Format) {
            const D3D12_HEAP_PROPERTIES heap{D3D12_HEAP_TYPE_DEFAULT};
            desc.MipLevels = 1;
            desc.Flags = D3D12_RESOURCE_FLAG_NONE;
            desc.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
            desc.Alignment = 0;
            HRESULT hr = f.device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE,
                &desc, read, nullptr, IID_PPV_ARGS(output.ReleaseAndGetAddressOf()));
            if (FAILED(hr)) return hr;
        }
        HRESULT hr = allocator->Reset();
        if (FAILED(hr)) return hr;
        // The stock layer takes both colours in COMMON and leaves them there.
        // Prepare the matching restore list before submitting anything.
        for (auto list : {before.Get(), after.Get()}) {
            hr = list->Reset(allocator.Get(), nullptr);
            if (FAILED(hr)) return hr;
            D3D12_RESOURCE_BARRIER barriers[2]{};
            for (int i = 0; i != 2; ++i) {
                auto& b = barriers[i].Transition;
                b = {i ? output.Get() : f.color, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    read, D3D12_RESOURCE_STATE_COMMON};
                if (list == after.Get()) std::swap(b.StateBefore, b.StateAfter);
            }
            list->ResourceBarrier(2, barriers);
            hr = list->Close();
            if (FAILED(hr)) return hr;
        }
        return S_OK;
    }

    int run(LarpFrame f, LarpReceipt& r, bool requested_cabin) {
        if (cabin != requested_cabin) f.reset = 1;
        const auto& g = inputs.guide;
        if (!f.reset && g.publication == f.seq && queue.Get() == f.queue &&
            g.output.Get() == f.color && g.depth.Get() == f.depth &&
            g.motion_vectors.Get() == f.motion && inputs.source.logical_eye == f.eye) {
            r.history = inputs.history;
            if (!produced) return 0;
            r.status = 1;
            r.output = output.Get();
            return 1;
        }
        HRESULT hr = retire();
        if (FAILED(hr)) return fail(r, 4, hr);
        produced = false;
        if (!inputs.push(f)) return fail(r, 100 + inputs.error, E_INVALIDARG);
        cabin = requested_cabin;
        inputs.guide.osr_native_cabin_motion = cabin;
        r.history = inputs.history;
        if (!(r.history & 4)) return 0;
        hr = prepare(f);
        if (FAILED(hr)) return fail(r, 5, hr);
#ifdef XRFG_LARP_CAPTURE
        struct Capture {
            std::uint32_t frame = xrfg::two_frame_capture_begin_end_frame();
            ~Capture() { xrfg::two_frame_capture_finish_end_frame(frame); }
        } capture;
#endif
        ID3D12CommandList* list = before.Get();
        queue->ExecuteCommandLists(1, &list);
        hr = renderer.synthesize(f.color, output.Get(), g, inputs.source,
            inputs.destination, f.eye, f.ipd_metres, inputs.settings);
        list = after.Get();
        queue->ExecuteCommandLists(1, &list);
        const HRESULT signal = queue->Signal(fence.Get(), ++ticket);
        if (FAILED(signal)) return fail(r, 6, signal);
        if (hr == HRESULT_FROM_WIN32(ERROR_NOT_READY)) return 0;
        if (hr != S_OK) return fail(r, 7, hr);
#ifdef XRFG_LARP_CAPTURE
        if (capture.frame) xrfg::two_frame_capture_mark_evaluation();
#endif
        produced = true;
        r.status = 0;
        r.output = output.Get();
        return 1;
    }
};
} // namespace

extern "C" int __cdecl ofxr_osr_v1(const LarpFrame* f, LarpReceipt* out) noexcept {
#ifdef XRFG_LARP_CABIN
    return ofxr_osr_v2(f, out, 0);
}

extern "C" int __cdecl ofxr_osr_v2(const LarpFrame* f, LarpReceipt* out, uint32_t flags) noexcept {
#else
    constexpr uint32_t flags = 0, LarpFirstPersonCabin = 0;
#endif
    if (!out || out->size != sizeof(*out)) return -1;
    *out = {sizeof(*out), 2};
    if ((flags & ~LarpFirstPersonCabin) || !f || f->size != sizeof(*f) || !f->device || !f->queue || !f->seq ||
        !f->color || !f->depth || !f->motion || f->eye > 1)
        return fail(*out, 3, E_INVALIDARG);
    try {
        static std::mutex guard;
        static std::unique_ptr<Context> ctx;
        std::scoped_lock lock(guard);
        if (!ctx || ctx->queue.Get() != f->queue) {
            if (ctx) {
                const auto hr = ctx->retire();
                if (FAILED(hr) && hr != DXGI_ERROR_DEVICE_REMOVED) return fail(*out, 4, hr);
            }
            auto next = std::make_unique<Context>();
            const auto hr = next->open(*f);
            if (FAILED(hr)) return fail(*out, 8, hr);
            ctx = std::move(next);
        }
        return ctx->run(*f, *out, (flags & LarpFirstPersonCabin) != 0);
    } catch (const std::bad_alloc&) {
        return fail(*out, 9, E_OUTOFMEMORY);
    } catch (...) {
        return fail(*out, 9, E_FAIL);
    }
}
