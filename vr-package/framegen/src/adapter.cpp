#define OFXR_OFA_BUILD
#include "pipeline.hpp"

#include <atomic>
#include <memory>
#include <new>
#include <utility>
#include <vector>

namespace larp_ofa {
static bool same_device(ID3D12Device* device, ID3D12DeviceChild* object) {
    ComPtr<ID3D12Device> owner;
    return object && SUCCEEDED(object->GetDevice(IID_PPV_ARGS(&owner))) && owner.Get() == device;
}

struct Commands {
    ComPtr<ID3D12CommandAllocator> allocator;
    ComPtr<ID3D12GraphicsCommandList> list;

    void initialize(ID3D12Device* device) {
        constexpr auto type = D3D12_COMMAND_LIST_TYPE_DIRECT;
        check(device->CreateCommandAllocator(type, IID_PPV_ARGS(&allocator)));
        check(device->CreateCommandList(0, type, allocator.Get(), nullptr, IID_PPV_ARGS(&list)));
        check(list->Close());
    }
    ID3D12GraphicsCommandList* begin(ID3D12PipelineState* pipeline) {
        check(allocator->Reset());
        check(list->Reset(allocator.Get(), pipeline));
        return list.Get();
    }
    void submit(ID3D12CommandQueue* queue) {
        check(list->Close());
        ID3D12CommandList* commands[] = {list.Get()};
        queue->ExecuteCommandLists(1, commands);
    }
};

struct Eye {
    Texture history[2];
    Texture outputs[3];
    Flow flow;

    void capture(ID3D12GraphicsCommandList* list, UINT current, ID3D12Resource* input) const {
        auto* dst = history[current].Get();
        transition(list, input, Sampled, D3D12_RESOURCE_STATE_COPY_SOURCE);
        transition(list, dst, Both, D3D12_RESOURCE_STATE_COPY_DEST);
        list->CopyResource(dst, input);
        transition(list, dst, D3D12_RESOURCE_STATE_COPY_DEST, Both);
        transition(list, input, D3D12_RESOURCE_STATE_COPY_SOURCE, Sampled);
    }
};

struct Engine {
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue;
    Plan config;
    bool guided;
    Parameters p;
    Driver driver;
    Pipeline pipeline;
    Commands pack, draw;
    ComPtr<ID3D12Fence> fence;
    uint64_t signal{};
    std::vector<Eye> eyes; // Fixed at construction. Release contexts before the driver.
    History history;
    bool phased{};
    uint64_t phaseSeq{};
    LarpOfaGuide phaseGuide{}; // borrowed from the host, validated again on each draw
    DepthGuide phaseDepth{};
    UINT current{};
    std::atomic_bool stop{};
    std::atomic<HRESULT> startup{S_FALSE};
    std::atomic<UINT> stage{20};

    Engine(const LarpOfaFrame& f, Plan plan, const D3D12_RESOURCE_DESC& d, bool hybrid)
        : device(f.device), queue(f.queue), config(plan), guided(hybrid),
          p(Parameters::make(static_cast<UINT>(d.Width), d.Height, plan)), eyes(plan.eyes) {}

    bool matches(const LarpOfaFrame& f, Plan plan, const D3D12_RESOURCE_DESC& d, bool hybrid) const {
        return f.device == device.Get() && f.queue == queue.Get() &&
               config == plan && guided == hybrid &&
               p.width == d.Width && p.height == d.Height;
    }

    void initialize() {
        driver.load();
        check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&fence)));
        pipeline.initialize(device.Get(), config, guided);
        pack.initialize(device.Get());
        draw.initialize(device.Get());
        for (UINT i = 0; i < config.eyes; ++i) {
            if (stop.load()) throw HRESULT_FROM_WIN32(ERROR_CANCELLED);
            stage.store(21 + 2*i);
            auto& e = eyes[i];
            e.flow.initialize(driver, device.Get(), fence.Get(), p.packedWidth, p.packedHeight);
            stage.store(22 + 2*i);
            for (auto& image : e.history) {
                image = texture(device.Get(), p.width, p.height, Color, D3D12_RESOURCE_FLAG_NONE, Both);
            }
            for (UINT k = 0; k < config.count; ++k) {
                e.outputs[k] = texture(device.Get(), p.width, p.height, Color,
                                       D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, Sampled);
                device->CreateRenderTargetView(e.outputs[k].Get(), nullptr, pipeline.target(config.target_index(i, k)));
            }
            pipeline.bind(device.Get(), i, e.history, e.flow);
        }
    }

    void prepare() noexcept {
        HRESULT hr;
        try { initialize(); hr = S_OK; }
        catch (HRESULT error) { hr = error; }
        catch (const std::bad_alloc&) { hr = E_OUTOFMEMORY; }
        catch (...) { hr = E_FAIL; }
        startup.store(hr, std::memory_order_release);
    }

    void mark() {
        check(queue->Signal(fence.Get(), signal + 1));
        ++signal;
    }

    void generate(const LarpOfaFrame& f, LarpOfaResult& out, const LarpOfaGuide* guide, bool split,
                  DepthGuide depth) {
        phased = false;
        phaseDepth = {};
        out.hr = startup.load(std::memory_order_acquire);
        if (out.hr != S_OK) {
            out.stage = FAILED(out.hr) ? stage.load() : 2;
            return;
        }
        out.hr = S_FALSE;
        out.stage = 30;
        check(device->GetDeviceRemovedReason());
        const Step step = history.next(f);
        if (step == Step::Repeat) {
            out.stage = 5;
            return;
        }
        // Never reuse an allocator or an input while the prior draw is pending.
        // On a miss, the next pair needs fresh history even if the host retries.
        history.interrupt();
        if (fence->GetCompletedValue() < signal) {
            out.hr = HRESULT_FROM_WIN32(ERROR_BUSY);
            out.stage = 4;
            return;
        }
        current = 1 - current;
        // Never mix raw stereo vectors into the optical path. Unavailable
        // motion only changes this submission's shader, not its timeline.
        if (guide && (!pipeline.hybrid || !valid_guide(*guide) ||
            !supports_guide(guide->motion->GetDesc(), *guide) ||
            !same_device(device.Get(), guide->motion))) guide = nullptr;
        if (!guide || !depth.image || depth.inverted > 1 ||
            !supports_depth(depth.image->GetDesc(), *guide) ||
            !same_device(device.Get(), depth.image)) depth = {};
        if (depth.image && !pipeline.prepare_depth(device.Get(), *guide, config.count)) depth = {};
        if (guided) pipeline.bind_guides(device.Get(), current, guide ? guide->motion : nullptr, depth.image);
        out.stage = 31;
        ID3D12DescriptorHeap* heaps[] = {pipeline.descriptors.Get()};
        auto* list = pack.begin(pipeline.pack.Get());
        for (UINT i = 0; i < config.eyes; ++i) eyes[i].capture(list, current, f.color[i]);
        if (step == Step::Interpolate) {
            list->SetDescriptorHeaps(1, heaps);
            list->SetComputeRootSignature(pipeline.root.Get());
            for (UINT i = 0; i < config.eyes; ++i) pipeline.record_pack(list, p, i, current, eyes[i].flow);
            if (depth.image) {
                Parameters projection = p;
                projection.set_motion(*guide, depth);
                pipeline.record_depth(list, projection, current, config.count);
            }
        }
        pack.submit(queue.Get());
        mark();
        if (step == Step::Prime) {
            history.commit(f.seq);
            out.stage = 3;
            return;
        }

        // Queue every pack before waiting. All fractions for a given eye
        // share a single flow calculation, including a single-eye submission.
        out.stage = 32;
        for (auto& eye : eyes) eye.flow.execute(fence.Get(), signal);
        for (auto& eye : eyes) eye.flow.order_draw(queue.Get());
        out.stage = 33;
        synthesize(guide, depth, 0, split ? 1u : config.count);
        if (split) {
            phaseSeq = f.seq;
            phaseGuide = guide ? *guide : LarpOfaGuide{};
            phaseDepth = depth;
            phased = true;
        }
        for (UINT k = 0; k < config.count; ++k) {
            for (UINT i = 0; i < config.eyes; ++i) out.pairs[k][i] = eyes[i].outputs[k].Get();
        }
        history.commit(f.seq);
        out.count = config.count;
        out.hr = S_OK;
        out.stage = depth.image ? 7 : (guided && !guide ? 6 : 1);
    }

    void synthesize(const LarpOfaGuide* guide, DepthGuide depth, UINT first, UINT end) {
        ID3D12DescriptorHeap* heaps[] = {pipeline.descriptors.Get()};
        auto* render = draw.begin(guide ? pipeline.hybrid.Get() : pipeline.draw.Get());
        Parameters synthesis = p;
        if (guide) {
            synthesis.set_motion(*guide, depth);
            transition(render, guide->motion, Sampled, Pixel);
            // Only transition the sampled depth plane. Stencil is never read.
            if (depth.image) transition(render, depth.image, Sampled, Pixel, 0);
        }
        render->SetDescriptorHeaps(1, heaps);
        render->SetGraphicsRootSignature(pipeline.root.Get());
        render->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        const D3D12_VIEWPORT viewport{0, 0, float(p.width), float(p.height), 0.f, 1.f};
        const D3D12_RECT rect{0, 0, LONG(p.width), LONG(p.height)};
        render->RSSetViewports(1, &viewport);
        render->RSSetScissorRects(1, &rect);
        for (UINT i = 0; i < config.eyes; ++i) {
            pipeline.record_draw(render, synthesis, i, current, eyes[i].flow, eyes[i].outputs, config, first, end);
        }
        if (depth.image) transition(render, depth.image, Pixel, Sampled, 0);
        if (guide) transition(render, guide->motion, Pixel, Sampled);
        draw.submit(queue.Get());
        mark();
    }

    HRESULT draw_phase(uint64_t seq, UINT slot, ID3D12Resource* motion, ID3D12Resource* depth) {
        if (!phased || seq != phaseSeq || slot == 0 || slot >= config.count ||
            (phaseDepth.image && phaseDepth.image != depth) ||
            (phaseGuide.motion && phaseGuide.motion != motion)) return E_INVALIDARG;
        check(device->GetDeviceRemovedReason());
        const auto done = fence->GetCompletedValue();
        if (done == UINT64_MAX) return DXGI_ERROR_DEVICE_REMOVED;
        if (done < signal) return HRESULT_FROM_WIN32(ERROR_BUSY);
        // Keep the full plan for the fraction and RTV index. The endpoint
        // images and optical flow remain unchanged until the next begin.
        synthesize(phaseGuide.motion ? &phaseGuide : nullptr, phaseDepth, slot, slot + 1);
        return S_OK;
    }

    ~Engine() {
        if (signal && fence->GetCompletedValue() < signal) {
            fence->SetEventOnCompletion(signal, nullptr);
        }
    }
};

using Handle = std::shared_ptr<Engine>;

// Consecutive settings changes can destroy and recreate the two driver
// contexts in the same display tick. Drain the old generation on a worker
// before initializing the next one. This FIFO also keeps startup and teardown
// ordered when a user changes mode before the first frame is ready.
struct Task {
    HMODULE module{};
    Handle owner;
    bool startup{};
    Task* next{};
};

static SRWLOCK tasks = SRWLOCK_INIT;
static Task* tail{};

static DWORD WINAPI run_task(void* raw) {
    auto task = static_cast<Task*>(raw);
    auto module = task->module;
    while (task) {
        if (task->startup) task->owner->prepare();
        // Last release may drain GPU resources. Do it outside the lock and
        // before starting another generation, including on an aborted warmup.
        task->owner.reset();
        AcquireSRWLockExclusive(&tasks);
        auto* next = task->next;
        if (!next) tail = nullptr;
        ReleaseSRWLockExclusive(&tasks);
        delete task;
        task = next;
    }
    FreeLibraryAndExitThread(module, 0);
}

static bool launch(Handle& owner, bool startup) noexcept {
    auto task = std::unique_ptr<Task>(new (std::nothrow) Task{});
    if (!task) return false;
    task->startup = startup;
    task->owner = startup ? owner : std::move(owner);
    AcquireSRWLockExclusive(&tasks);
    if (tail) {
        tail->next = task.release();
        tail = tail->next;
        ReleaseSRWLockExclusive(&tasks);
        return true;
    }

    HMODULE module{};
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                            reinterpret_cast<LPCWSTR>(&run_task), &module)) {
        ReleaseSRWLockExclusive(&tasks);
        return false;
    }
    task->module = module;
    auto thread = CreateThread(nullptr, 0, &run_task, task.get(), 0, nullptr);
    if (thread) tail = task.release();
    ReleaseSRWLockExclusive(&tasks);
    if (!thread) {
        FreeLibrary(module);
        return false;
    }
    CloseHandle(thread);
    return true;
}

static int32_t submit(Layout layout, void** handle, const LarpOfaFrame* input, LarpOfaResult* out,
                      bool guided = false, const LarpOfaGuide* guide = nullptr, bool split = false,
                      DepthGuide depth = {}) {
    if (!out || out->size != sizeof(*out)) return -1;
    *out = {sizeof(*out), 0, E_INVALIDARG, 10};
    try {
        Plan p;
        if (!handle || !input || !plan(*input, p, layout) || !p.valid_inputs(*input) ||
            !input->device || !input->queue ||
            input->queue->GetDesc().Type != D3D12_COMMAND_LIST_TYPE_DIRECT ||
            !same_device(input->device, input->queue)) return -1;
        const auto d = input->color[0]->GetDesc();
        out->stage = 11;
        if (!supported(d) || !same_device(input->device, input->color[0])) return -1;
        if (layout == Layout::Stereo) {
            const auto r = input->color[1]->GetDesc();
            if (!supported(r) || d.Width != r.Width || d.Height != r.Height ||
                !same_device(input->device, input->color[1])) return -1;
        }
        auto* current = static_cast<Handle*>(*handle);
        if (current && !(*current)->matches(*input, p, d, guided)) {
            ofxr_ofa_destroy_v1(current);
            *handle = current = nullptr;
        }
        if (!current) {
            out->stage = 12;
            auto created = std::make_unique<Handle>(std::make_shared<Engine>(*input, p, d, guided));
            if (!launch(*created, true)) { out->hr = E_FAIL; return -1; }
            *handle = created.release();
            out->stage = 2;
            out->hr = S_FALSE;
            return 0;
        }
        (*current)->generate(*input, *out, guide, split, depth);
        if (out->stage == 4) return 0;
        return FAILED(out->hr) ? -1 : out->count ? 1 : 0;
    } catch (HRESULT hr) { out->hr = hr; }
    catch (const std::bad_alloc&) { out->hr = E_OUTOFMEMORY; }
    catch (...) { out->hr = E_FAIL; }
    return -1;
}

} // namespace larp_ofa

extern "C" int32_t __cdecl ofxr_ofa_submit_v1(void** handle, const LarpOfaFrame* input, LarpOfaResult* out) {
    return larp_ofa::submit(larp_ofa::Layout::Stereo, handle, input, out);
}

extern "C" int32_t __cdecl ofxr_ofa_submit_eye_v1(void** handle, const LarpOfaFrame* input, LarpOfaResult* out) {
    return larp_ofa::submit(larp_ofa::Layout::Single, handle, input, out);
}

extern "C" int32_t __cdecl ofxr_ofa_submit_hybrid_eye_v1(
    void** handle, const LarpOfaFrame* input, const LarpOfaGuide* guide, LarpOfaResult* out) {
    return larp_ofa::submit(larp_ofa::Layout::Single, handle, input, out, true, guide);
}

extern "C" int32_t __cdecl ofxr_ofa_begin_hybrid_eye_v1(
    void** handle, const LarpOfaFrame* input, const LarpOfaGuide* guide, LarpOfaResult* out) {
    return larp_ofa::submit(larp_ofa::Layout::Single, handle, input, out, true, guide, true);
}

extern "C" int32_t __cdecl ofxr_ofa_draw_hybrid_phase_v1(
    void* handle, uint64_t seq, uint32_t slot, ID3D12Resource* motion) {
    return ofxr_ofa_draw_hybrid_phase_v2(handle, seq, slot, motion, nullptr);
}

extern "C" int32_t __cdecl ofxr_ofa_submit_hybrid_eye_v2(
    void** handle, const LarpOfaFrame* input, const LarpOfaGuide* guide, ID3D12Resource* depth,
    uint32_t inverted, LarpOfaResult* out) {
    return larp_ofa::submit(larp_ofa::Layout::Single, handle, input, out, true, guide, false, {depth, inverted});
}

extern "C" int32_t __cdecl ofxr_ofa_begin_hybrid_eye_v2(
    void** handle, const LarpOfaFrame* input, const LarpOfaGuide* guide, ID3D12Resource* depth,
    uint32_t inverted, LarpOfaResult* out) {
    return larp_ofa::submit(larp_ofa::Layout::Single, handle, input, out, true, guide, true, {depth, inverted});
}

extern "C" int32_t __cdecl ofxr_ofa_draw_hybrid_phase_v2(
    void* handle, uint64_t seq, uint32_t slot, ID3D12Resource* motion, ID3D12Resource* depth) {
    try {
        auto* current = static_cast<larp_ofa::Handle*>(handle);
        if (!current || !*current) return E_INVALIDARG;
        return (*current)->draw_phase(seq, slot, motion, depth);
    } catch (HRESULT hr) { return hr; }
    catch (...) { return E_FAIL; }
}

extern "C" void __cdecl ofxr_ofa_destroy_v1(void* handle) {
    using namespace larp_ofa;
    auto owner = std::unique_ptr<Handle>(static_cast<Handle*>(handle));
    if (owner && *owner) {
        (*owner)->stop.store(true);
        launch(*owner, false);
    }
}
