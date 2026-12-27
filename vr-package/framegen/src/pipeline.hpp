#pragma once

#include <cmath>
#include "flow.hpp"
#include "plan.hpp"
#include "triangle.h"
#include "pack.h"
#include "synthesize.h"
#include "hybrid.h"
#include "ClearSplat.h"
#include "BuildSplat.h"

namespace larp_ofa {
constexpr auto Color = DXGI_FORMAT_R8G8B8A8_UNORM;
constexpr auto Sampled = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
constexpr auto Pixel = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
constexpr auto Both = Sampled | Pixel;

struct Mapping {
    float orientation[4];
    float sourceTangents[4], targetTangents[4];
    float sourceRect[4], targetRect[4];
};

// Each call to the original OFXR renderer received one full-frame mono view.
// Both input cameras are identical. The host applies the interpolated pose.
struct Parameters {
    UINT width, height, arraySize, packedWidth;
    UINT packedHeight, stride, flowWidth, flowHeight;
    UINT blockSize, view, useMotion, padding;
    float motionRect[4], motionScale[2], jitterDelta[2];
    Mapping previous[2];
    UINT slice, flags;

    void set_motion(const LarpOfaGuide& g, DepthGuide depth) {
        // The entire output belongs to this mono eye. Jitter only affects
        // where to sample the render grid. DLSS-SR already corrected motion.
        padding = width | (height << 16) | depth.flags();
        motionRect[0] = -g.jitter[0];
        motionRect[1] = -g.jitter[1];
        motionRect[2] = float(g.width);
        motionRect[3] = float(g.height);
        motionScale[0] = g.scale[0] * float(width) / float(g.width);
        motionScale[1] = g.scale[1] * float(height) / float(g.height);
    }

    static Parameters make(UINT width, UINT height, Plan plan) {
        const UINT w = plan.packed(width), h = plan.packed(height);
        Parameters p{width, height, 1, w, h, 0, w/4, h/4, 4};
        const float t = std::tan(.8f);
        const float x = float(width), y = float(height);
        p.previous[0] = {{0, 0, 0, 1}, {-t, t, t, -t}, {-t, t, t, -t},
                         {0, 0, x, y}, {0, 0, x, y}};
        p.flags = plan.flags(0);
        return p;
    }
};
constexpr UINT ConstantCount = sizeof(Parameters) / sizeof(UINT);
static_assert(ConstantCount == 62);

inline void transition(ID3D12GraphicsCommandList* list, ID3D12Resource* resource,
                       D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after,
                       UINT subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES) {
    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    barrier.Transition = {resource, subresource, before, after};
    list->ResourceBarrier(1, &barrier);
}

// Two tables per eye cover the two orders of the history pair.
// Hybrid adds t6 (SR motion), t8 (optional depth) and null t10/t11.
// Only t6 and t8 change, after the last submission's fence has retired.
struct Pipeline {
    ComPtr<ID3D12RootSignature> root;
    ComPtr<ID3D12PipelineState> pack, draw, hybrid;
    ComPtr<ID3D12DescriptorHeap> descriptors, targets;
    UINT step{}, targetStep{};
    // 0..8: original descriptors. 9,10: depth SRVs. 11,12: matching UAVs.
    static constexpr UINT TableSize = 13;
    ComPtr<ID3D12PipelineState> clearSplat, buildSplat;
    Texture coverage, graze;
    UINT gridW{}, gridH{};


    void initialize(ID3D12Device* device, Plan config, bool guided) {
        D3D12_DESCRIPTOR_RANGE srvs[] = {
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 3, 0, 0, 0},
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 6, 0, 5},
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 8, 0, 6},
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 2, 10, 0, 7},
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 9, 0, 9},
            {D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1, 14, 0, 10},
        };
        D3D12_DESCRIPTOR_RANGE uavs{D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 2, 1, 0, 0};
        D3D12_ROOT_PARAMETER params[3]{};
        params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[0].DescriptorTable = {guided ? 6u : 1u, srvs};
        params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[1].DescriptorTable = {1, &uavs};
        params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[2].Constants = {0, 0, ConstantCount};
        D3D12_STATIC_SAMPLER_DESC sampler{};
        sampler.Filter = D3D12_FILTER_MIN_MAG_LINEAR_MIP_POINT;
        sampler.AddressU = sampler.AddressV = sampler.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
        sampler.ComparisonFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        sampler.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
        sampler.MaxAnisotropy = 1;
        sampler.MaxLOD = D3D12_FLOAT32_MAX;
        D3D12_ROOT_SIGNATURE_DESC signature{3, params, guided ? 1u : 0u, guided ? &sampler : nullptr};
        ComPtr<ID3DBlob> blob;
        check(D3D12SerializeRootSignature(&signature, D3D_ROOT_SIGNATURE_VERSION_1, &blob, nullptr));
        check(device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(),
                                          IID_PPV_ARGS(&root)));

        D3D12_COMPUTE_PIPELINE_STATE_DESC cs{};
        cs.pRootSignature = root.Get();
        cs.CS = {PackShader, sizeof(PackShader)};
        check(device->CreateComputePipelineState(&cs, IID_PPV_ARGS(&pack)));

        if (guided) {
            cs.CS = {ClearSplatShader, sizeof(ClearSplatShader)};
            if (SUCCEEDED(device->CreateComputePipelineState(&cs, IID_PPV_ARGS(&clearSplat)))) {
                cs.CS = {BuildSplatShader, sizeof(BuildSplatShader)};
                if (FAILED(device->CreateComputePipelineState(&cs, IID_PPV_ARGS(&buildSplat)))) clearSplat.Reset();
            }
        }

        D3D12_GRAPHICS_PIPELINE_STATE_DESC ps{};
        ps.pRootSignature = root.Get();
        ps.VS = {TriangleShader, sizeof(TriangleShader)};
        ps.PS = {SynthesizeShader, sizeof(SynthesizeShader)};
        ps.BlendState.RenderTarget[0] = {
            FALSE, FALSE, D3D12_BLEND_ONE, D3D12_BLEND_ZERO, D3D12_BLEND_OP_ADD,
            D3D12_BLEND_ONE, D3D12_BLEND_ZERO, D3D12_BLEND_OP_ADD,
            D3D12_LOGIC_OP_NOOP, D3D12_COLOR_WRITE_ENABLE_ALL
        };
        ps.SampleMask = UINT_MAX;
        ps.RasterizerState.FillMode = D3D12_FILL_MODE_SOLID;
        ps.RasterizerState.CullMode = D3D12_CULL_MODE_NONE;
        ps.RasterizerState.DepthClipEnable = TRUE;
        ps.DepthStencilState.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
        ps.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
        ps.NumRenderTargets = 1;
        ps.RTVFormats[0] = Color;
        ps.SampleDesc.Count = 1;
        check(device->CreateGraphicsPipelineState(&ps, IID_PPV_ARGS(&draw)));
        if (guided) {
            // A shader rejected by the driver must not disable the optical path.
            ps.PS = {HybridShader, sizeof(HybridShader)};
            if (FAILED(device->CreateGraphicsPipelineState(&ps, IID_PPV_ARGS(&hybrid)))) hybrid.Reset();
        }

        const D3D12_DESCRIPTOR_HEAP_DESC desc{D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            2 * config.eyes * TableSize, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE};
        const D3D12_DESCRIPTOR_HEAP_DESC rtv{D3D12_DESCRIPTOR_HEAP_TYPE_RTV, config.eyes * config.count};
        check(device->CreateDescriptorHeap(&desc, IID_PPV_ARGS(&descriptors)));
        check(device->CreateDescriptorHeap(&rtv, IID_PPV_ARGS(&targets)));
        step = device->GetDescriptorHandleIncrementSize(desc.Type);
        targetStep = device->GetDescriptorHandleIncrementSize(rtv.Type);
    }

    D3D12_CPU_DESCRIPTOR_HANDLE target(UINT index) const {
        auto slot = targets->GetCPUDescriptorHandleForHeapStart();
        slot.ptr += size_t(index) * targetStep;
        return slot;
    }

    void bind(ID3D12Device* device, UINT eye, const Texture history[2], const Flow& flow) const {
        auto dst = descriptors->GetCPUDescriptorHandleForHeapStart();
        dst.ptr += size_t(2 * eye * TableSize) * step;
        D3D12_SHADER_RESOURCE_VIEW_DESC color{};
        color.Format = Color;
        color.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
        color.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        color.Texture2DArray.MipLevels = color.Texture2DArray.ArraySize = 1;
        for (UINT i = 0; i < 2; ++i) {
            device->CreateShaderResourceView(history[1-i].Get(), &color, dst);
            dst.ptr += step;
            device->CreateShaderResourceView(history[i].Get(), &color, dst);
            dst.ptr += step;
            device->CreateShaderResourceView(flow.vectors.Get(), nullptr, dst);
            dst.ptr += step;
            device->CreateUnorderedAccessView(flow.a.Get(), nullptr, nullptr, dst);
            dst.ptr += step;
            device->CreateUnorderedAccessView(flow.b.Get(), nullptr, nullptr, dst);
            dst.ptr += step;
            auto guide = color;
            for (auto fmt : { DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_UINT }) {
                guide.Format = fmt;
                device->CreateShaderResourceView(nullptr, &guide, dst);
                dst.ptr += step;
            }
            D3D12_SHADER_RESOURCE_VIEW_DESC raw{};
            raw.Format = DXGI_FORMAT_R32_TYPELESS;
            raw.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
            raw.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            raw.Buffer.NumElements = 24;
            raw.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_RAW;
            device->CreateShaderResourceView(nullptr, &raw, dst);
            dst.ptr += step;
            // Allocate all guided table slots, also for the legacy v1 path.
            for (UINT n = 0; n < 2; ++n) {
                device->CreateShaderResourceView(nullptr, &guide, dst);
                dst.ptr += step;
            }
            dst.ptr += 2 * step; // u1/u2 are used only on depth-enabled submissions
        }
    }

    // The mono context is serialized by the engine's display fence. One
    // slice per intermediate, plus the old real endpoint, lasts all phases.
    bool prepare_depth(ID3D12Device* device, const LarpOfaGuide& g, UINT count) {
        if (!clearSplat || !buildSplat) return false;
        if (gridW == g.width && gridH == g.height) return true;
        constexpr auto flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        constexpr auto format = DXGI_FORMAT_R32_UINT;
        try {
            auto words = texture(device, g.width, g.height, format, flags, Pixel, count + 1);
            auto edges = texture(device, g.width, g.height, format, flags, Pixel);
            coverage = std::move(words);
            graze = std::move(edges);
        } catch (HRESULT) { return false; }
        gridW = g.width;
        gridH = g.height;
        for (UINT order = 0; order < 2; ++order) {
            auto slot = descriptors->GetCPUDescriptorHandleForHeapStart();
            slot.ptr += size_t(order * TableSize + 9) * step;
            for (auto* tex : {coverage.Get(), graze.Get()}) {
                const auto n = tex->GetDesc().DepthOrArraySize;
                D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
                srv.Format = format;
                srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
                srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
                srv.Texture2DArray.MipLevels = 1;
                srv.Texture2DArray.ArraySize = n;
                device->CreateShaderResourceView(tex, &srv, slot);
                D3D12_UNORDERED_ACCESS_VIEW_DESC view{};
                view.Format = format;
                view.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
                view.Texture2DArray.ArraySize = n;
                auto dst = slot;
                dst.ptr += 2 * step;
                device->CreateUnorderedAccessView(tex, nullptr, &view, dst);
                slot.ptr += step;
            }
        }
        return true;
    }

    void record_depth(ID3D12GraphicsCommandList* list, Parameters p, UINT current, UINT count) const {
        constexpr auto uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        transition(list, coverage.Get(), Pixel, uav);
        transition(list, graze.Get(), Pixel, uav);
        p.flags = 32u | (count << 24);
        list->SetComputeRootDescriptorTable(0, table(0, current));
        list->SetComputeRootDescriptorTable(1, table(0, current, 11));
        list->SetComputeRoot32BitConstants(2, ConstantCount, &p, 0);
        list->SetPipelineState(clearSplat.Get());
        list->Dispatch((gridW + 7)/8, (gridH + 7)/8, 1);
        D3D12_RESOURCE_BARRIER sync{};
        sync.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        sync.UAV.pResource = coverage.Get();
        list->ResourceBarrier(1, &sync);
        list->SetPipelineState(buildSplat.Get());
        list->Dispatch((gridW + 7)/8, (gridH + 7)/8, 1);
        transition(list, coverage.Get(), uav, Pixel);
        transition(list, graze.Get(), uav, Pixel);
    }

    // Hybrid is always mono. Rewrite both views even on a missed input.
    void bind_guides(ID3D12Device* device, UINT current, ID3D12Resource* motion,
                     ID3D12Resource* depth) const {
        auto slot = descriptors->GetCPUDescriptorHandleForHeapStart();
        slot.ptr += size_t(current * TableSize + 5) * step;
        D3D12_SHADER_RESOURCE_VIEW_DESC view{};
        view.Format = DXGI_FORMAT_R16G16_FLOAT;
        view.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
        view.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        view.Texture2DArray.MipLevels = view.Texture2DArray.ArraySize = 1;
        device->CreateShaderResourceView(motion, &view, slot);
        slot.ptr += step;
        view.Format = depth ? depth_view_format(depth->GetDesc().Format) : DXGI_FORMAT_R32_FLOAT;
        view.Texture2DArray.PlaneSlice = 0;
        device->CreateShaderResourceView(depth, &view, slot);
    }

    D3D12_GPU_DESCRIPTOR_HANDLE table(UINT eye, UINT current, UINT offset = 0) const {
        auto src = descriptors->GetGPUDescriptorHandleForHeapStart();
        src.ptr += UINT64((2 * eye + current) * TableSize + offset) * step;
        return src;
    }

    void record_pack(ID3D12GraphicsCommandList* list, const Parameters& p, UINT eye,
                     UINT current, const Flow& flow) const {
        constexpr auto common = D3D12_RESOURCE_STATE_COMMON;
        constexpr auto uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        transition(list, flow.a.Get(), common, uav);
        transition(list, flow.b.Get(), common, uav);
        list->SetComputeRootDescriptorTable(0, table(eye, current));
        list->SetComputeRootDescriptorTable(1, table(eye, current, 3));
        list->SetComputeRoot32BitConstants(2, ConstantCount, &p, 0);
        list->Dispatch((p.packedWidth + 7) / 8, (p.packedHeight + 7) / 8, 1);
        transition(list, flow.a.Get(), uav, common);
        transition(list, flow.b.Get(), uav, common);
    }

    void record_draw(ID3D12GraphicsCommandList* list, Parameters p, UINT eye,
                     UINT current, const Flow& flow, const Texture outputs[3], Plan plan,
                     UINT first, UINT end) const {
        transition(list, flow.vectors.Get(), D3D12_RESOURCE_STATE_COMMON, Pixel);
        list->SetGraphicsRootDescriptorTable(0, table(eye, current));
        for (UINT k = first; k < end; ++k) {
            p.flags = plan.flags(k);
            if ((p.padding & 0x8000u) != 0u) {
                p.flags |= 32u | (plan.count << 24) | (k << 27);
            }
            list->SetGraphicsRoot32BitConstants(2, ConstantCount, &p, 0);
            auto view = target(plan.target_index(eye, k));
            auto* image = outputs[k].Get();
            transition(list, image, Sampled, D3D12_RESOURCE_STATE_RENDER_TARGET);
            list->OMSetRenderTargets(1, &view, FALSE, nullptr);
            list->DrawInstanced(3, 1, 0, 0);
            transition(list, image, D3D12_RESOURCE_STATE_RENDER_TARGET, Sampled);
        }
        transition(list, flow.vectors.Get(), Pixel, D3D12_RESOURCE_STATE_COMMON);
    }
};
} // namespace larp_ofa
