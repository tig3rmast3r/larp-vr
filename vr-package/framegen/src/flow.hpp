#pragma once

#include <wrl/client.h>
#include <array>
#include <vector>
#include <algorithm>
#include "nvof/nvOpticalFlowD3D12.h"

namespace larp_ofa {
using Microsoft::WRL::ComPtr;
using Texture = ComPtr<ID3D12Resource>;

inline void check(HRESULT hr) {
    if (FAILED(hr)) throw hr;
}

inline void check_nv(NV_OF_STATUS status) {
    if (status != NV_OF_SUCCESS) {
        throw HRESULT(MAKE_HRESULT(SEVERITY_ERROR, FACILITY_ITF, static_cast<unsigned>(status) & 0xffffu));
    }
}

inline Texture texture(ID3D12Device* device, UINT width, UINT height, DXGI_FORMAT format,
                       D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES state, UINT slices = 1) {
    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_DEFAULT;
    heap.CreationNodeMask = heap.VisibleNodeMask = 1;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = width;
    desc.Height = height;
    desc.DepthOrArraySize = static_cast<UINT16>(slices);
    desc.MipLevels = 1;
    desc.Format = format;
    desc.SampleDesc.Count = 1;
    desc.Flags = flags;
    Texture out;
    check(device->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state,
                                          nullptr, IID_PPV_ARGS(&out)));
    return out;
}

struct Driver {
    HMODULE module{};
    NV_OF_D3D12_API_FUNCTION_LIST api{};

    void load() {
        module = LoadLibraryExW(L"nvofapi64.dll", nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32);
        if (!module) throw HRESULT_FROM_WIN32(GetLastError());
        using Create = NV_OF_STATUS (NVOFAPI*)(uint32_t, NV_OF_D3D12_API_FUNCTION_LIST*);
        auto create = reinterpret_cast<Create>(GetProcAddress(module, "NvOFAPICreateInstanceD3D12"));
        if (!create) throw HRESULT_FROM_WIN32(ERROR_PROC_NOT_FOUND);
        check_nv(create(NV_OF_API_VERSION, &api));
    }
    ~Driver() {
        if (module) FreeLibrary(module);
    }
};

// One independent engine context and fence per eye. Packing and drawing run
// on the host's queue. The driver consumes both registered textures after
// the pack fence and signals its own point before that queue samples flow.
class Flow {
    NV_OF_D3D12_API_FUNCTION_LIST* api{};
    NvOFHandle context{};
    ComPtr<ID3D12Fence> done;
    uint64_t signal{};
    std::array<NvOFGPUBufferHandle, 4> handles{};

    void require_format(NV_OF_BUFFER_USAGE usage, DXGI_FORMAT format) const {
        uint32_t count{};
        check_nv(api->nvOFGetSurfaceFormatCountD3D12(context, usage, NV_OF_MODE_OPTICALFLOW, &count));
        if (!count) throw E_NOTIMPL;
        std::vector<DXGI_FORMAT> supported(count);
        check_nv(api->nvOFGetSurfaceFormatD3D12(context, usage, NV_OF_MODE_OPTICALFLOW, supported.data()));
        if (std::find(supported.begin(), supported.end(), format) == supported.end()) throw E_NOTIMPL;
    }

    void register_resource(ID3D12Fence* initial, ID3D12Resource* resource, size_t index) {
        NV_OF_REGISTER_RESOURCE_PARAMS_D3D12 reg{};
        reg.resource = resource;
        reg.inputFencePoint = {initial, 0};
        reg.hOFGpuBuffer = &handles[index];
        reg.outputFencePoint = {done.Get(), signal + 1};
        check_nv(api->nvOFRegisterResourceD3D12(context, &reg));
        ++signal;
    }

    void wait_for_completion() const noexcept {
        if (signal && done->GetCompletedValue() < signal) {
            done->SetEventOnCompletion(signal, nullptr);
        }
    }

public:
    Texture a, b, vectors, cost;

    void initialize(Driver& driver, ID3D12Device* device, ID3D12Fence* initial, UINT w, UINT h) {
        api = &driver.api;
        check_nv(api->nvCreateOpticalFlowD3D12(device, &context));
        if (!context) throw E_FAIL;
        constexpr auto inputFormat = DXGI_FORMAT_B8G8R8A8_UNORM;
        constexpr auto flowFormat = DXGI_FORMAT_R16G16_SINT;
        constexpr auto costFormat = DXGI_FORMAT_R8_UINT;
        require_format(NV_OF_BUFFER_USAGE_INPUT, inputFormat);
        require_format(NV_OF_BUFFER_USAGE_OUTPUT, flowFormat);
        require_format(NV_OF_BUFFER_USAGE_COST, costFormat);

        NV_OF_INIT_PARAMS options{};
        options.width = w;
        options.height = h;
        options.outGridSize = NV_OF_OUTPUT_VECTOR_GRID_SIZE_4;
        options.mode = NV_OF_MODE_OPTICALFLOW;
        options.perfLevel = NV_OF_PERF_LEVEL_MEDIUM;
        options.enableOutputCost = NV_OF_TRUE;
        options.predDirection = NV_OF_PRED_DIRECTION_FORWARD;
        options.inputBufferFormat = NV_OF_BUFFER_FORMAT_ABGR8;
        check_nv(api->nvOFInit(context, &options));

        constexpr auto flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        constexpr auto state = D3D12_RESOURCE_STATE_COMMON;
        a = texture(device, w, h, inputFormat, flags, state);
        b = texture(device, w, h, inputFormat, flags, state);
        vectors = texture(device, w/4, h/4, flowFormat, flags, state);
        cost = texture(device, w/4, h/4, costFormat, flags, state);
        check(device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&done)));
        register_resource(initial, a.Get(), 0);
        register_resource(initial, b.Get(), 1);
        register_resource(initial, vectors.Get(), 2);
        register_resource(initial, cost.Get(), 3);
        // Only initialization and teardown use CPU waits, off the XR thread.
        wait_for_completion();
        check(device->GetDeviceRemovedReason());
    }

    void execute(ID3D12Fence* packed, uint64_t value) {
        NV_OF_FENCE_POINT source{packed, value}, target{done.Get(), signal + 1};
        NV_OF_EXECUTE_INPUT_PARAMS_D3D12 input{};
        input.inputFrame = handles[1];      // B to A, matching OFXR's backward flow
        input.referenceFrame = handles[0];
        input.disableTemporalHints = NV_OF_TRUE;
        input.numFencePoints = 1;
        input.fencePoint = &source;
        NV_OF_EXECUTE_OUTPUT_PARAMS_D3D12 output{};
        output.outputBuffer = handles[2];
        output.outputCostBuffer = handles[3];
        output.fencePoint = &target;
        check_nv(api->nvOFExecuteD3D12(context, &input, &output));
        ++signal;
    }

    void order_draw(ID3D12CommandQueue* queue) const {
        check(queue->Wait(done.Get(), signal));
    }

    ~Flow() {
        if (!context) return;
        wait_for_completion();
        for (auto it = handles.rbegin(); it != handles.rend(); ++it) {
            auto handle = *it;
            if (handle) {
                NV_OF_UNREGISTER_RESOURCE_PARAMS_D3D12 reg{};
                reg.hOFGpuBuffer = handle;
                api->nvOFUnregisterResourceD3D12(&reg);
            }
        }
        cost.Reset();
        vectors.Reset();
        b.Reset();
        a.Reset();
        api->nvOFDestroy(context);
    }
};
} // namespace larp_ofa
