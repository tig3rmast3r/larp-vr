// Adapter for the x64 UEVR AFW beta 6 ABI only. Veyra's newer command
// context and renderer interface are not binary compatible with this DLL.
#define NOMINMAX
#include <windows.h>

#include <DirectXMath.h>
#include <bcrypt.h>
#include <cmath>
#include <cstddef>
#include <d3d12.h>
#include <d3dcompiler.h>
#include <wrl/client.h>
#pragma comment(lib, "d3dcompiler.lib")
#include <string>
#include <vector>

#pragma comment(lib, "bcrypt.lib")

namespace
{
using namespace DirectX;
using Resource = ID3D12Resource;
using List = ID3D12GraphicsCommandList;
using State = D3D12_RESOURCE_STATES;
constexpr State readState = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
constexpr State inputState = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

#include "pd_list.inl"

struct DeviceArgs
{
    void *unused[2];
    ID3D12Device *device;
    ID3D12CommandQueue *queue;
    void *adapter;
};
struct InitArgs
{
    int w, h;
    DXGI_FORMAT eye, back;
};
struct Texture
{
    int type = 0;
    Resource *tex = nullptr;
    int srv = -1, uav = -1;
    UINT64 gpuSrv = 0, gpuUav = 0, cpu = 0;
    State state = D3D12_RESOURCE_STATE_COMMON;
};
struct Frame
{
    Texture color, depth, motion;
};
struct Pair
{
    Frame eyes[2];
};
struct View
{
    XMFLOAT4X4 worldToView, viewToWorld, viewToClip, clipToView;
};
struct Cameras
{
    View dest, src, ui;
};
struct Eval
{
    List *list;
    Frame *input, *output;
    Texture *ui;
    float uiScale[2] = {1, 1}, uiPos[3] = {0, 0, -1}, motionScale[2];
    int mode, eye;
    Cameras *camera;
    bool clear = false;
    float threshold = 2.5f;
    bool hudless = true;
    int motionType = 1; // FromOtherEye, before LARP's per-eye SR correction
    bool debug = false, foveated = false;
    RECT rect{};
    Texture *velocity = nullptr;
    bool use64 = false;
    unsigned rate = 9;
    float reserved[12]{};
};
static_assert(sizeof(Texture) == 56 && sizeof(Pair) == 336 && sizeof(Cameras) == 768);
static_assert(offsetof(Eval, camera) == 72 && offsetof(Eval, velocity) == 120 && sizeof(Eval) == 184);
using Initialize = void *(*)(DeviceArgs);
using Allocate = Pair (*)(InitArgs);
using Evaluate = void (*)(Eval &);
using MakeTexture = bool (*)(void *, int, int, DXGI_FORMAT, State, Texture &, bool);

// Keep the verified file locked from hashing through LoadLibraryEx.
HMODULE load()
{
    wchar_t path[32768];
    DWORD n = GetModuleFileNameW(nullptr, path, 32768);
    if (!n || n >= 32768)
        return nullptr;
    std::wstring file(path, n);
    file.resize(file.find_last_of(L'\\') + 1);
    file += L"PDAFWPlugin.dll";
    HANDLE h = CreateFileW(file.c_str(), GENERIC_READ, FILE_SHARE_READ, nullptr, OPEN_EXISTING, 0, nullptr);
    if (h == INVALID_HANDLE_VALUE)
        return nullptr;
    constexpr BYTE expected[] = {0x5F, 0x3C, 0xFC, 0x38, 0x90, 0x3A, 0xC4, 0x38, 0x24, 0x1A, 0x3C,
                                 0x47, 0xCB, 0x4B, 0xC3, 0xAC, 0x32, 0x9C, 0xB3, 0x9B, 0x05, 0x6E,
                                 0x33, 0xA6, 0x3C, 0x20, 0x04, 0x5F, 0xE1, 0x53, 0x36, 0xF9};
    BYTE digest[32]{};
    DWORD got = 0;
    std::vector<BYTE> buf(565248);
    BCRYPT_ALG_HANDLE alg = nullptr;
    HMODULE lib = nullptr;
    if (GetFileSize(h, nullptr) == buf.size() && ReadFile(h, buf.data(), DWORD(buf.size()), &got, nullptr) &&
        got == buf.size() && BCryptOpenAlgorithmProvider(&alg, BCRYPT_SHA256_ALGORITHM, nullptr, 0) == 0)
    {
        if (BCryptHash(alg, nullptr, 0, buf.data(), got, digest, 32) == 0 && !memcmp(expected, digest, 32))
            lib =
                LoadLibraryExW(file.c_str(), nullptr, LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR);
        BCryptCloseAlgorithmProvider(alg, 0);
    }
    CloseHandle(h);
    return lib;
}

#include "pd_prepare.inl"

struct Session
{
    Prepare prepare;
    Pair pair{};
    Texture filled{};
    Frame inputs[2]{};
    Evaluate evaluate = nullptr;
    ID3D12CommandQueue *queue = nullptr;
    UINT w, h, rw, rh;
    DXGI_FORMAT fmt;
    float prevX = 0, prevY = 0, prevFov = 0;
    UINT64 seq = 0;
    int eye = -1;
    int reflMode = 0;
    Resource *result = nullptr;
    int status = 0;
};
Session s; // Plugin owns process-global state and has no shutdown export.

int init(ID3D12Device *device, ID3D12CommandQueue *queue, UINT w, UINT h, UINT rw, UINT rh, DXGI_FORMAT fmt)
{
    auto lib = load();
    if (!lib)
        return -1;
    auto start = reinterpret_cast<Initialize>(GetProcAddress(lib, "InitDevice"));
    auto alloc = reinterpret_cast<Allocate>(GetProcAddress(lib, "InitFrameWarp"));
    s.evaluate = reinterpret_cast<Evaluate>(GetProcAddress(lib, "EvaluateFrameWarp"));
    if (!start || !alloc || !s.evaluate)
        return -2;
    if (!s.prepare.init(device))
        return -10;
    auto api = start({{}, device, queue, nullptr});
    if (!api)
        return -3;
    s.pair = alloc({int(w), int(h), fmt, fmt});
    // CreateTexture is slot 16 in the pinned D3D12RendererAPI.
    auto create = reinterpret_cast<MakeTexture>((*reinterpret_cast<void ***>(api))[16]);
    for (int i = 0; i < 2; i++)
    {
        Frame &f = s.inputs[i];
        f.color = s.pair.eyes[i].color;
        if (!f.color.tex || f.color.tex->GetDesc().Format != fmt ||
            !create(api, w, h, DXGI_FORMAT_R32_FLOAT, readState, f.depth, true) ||
            !create(api, w, h, DXGI_FORMAT_R16G16_FLOAT, readState, f.motion, true) || !f.motion.tex || !f.depth.tex)
            return -4;
    }
    if (!create(api, w, h, fmt, readState, s.filled, true) || !s.filled.tex)
        return -4;
    s.queue = queue;
    s.w = w;
    s.h = h;
    s.rw = rw;
    s.rh = rh;
    s.fmt = fmt;
    return 1;
}

void setView(View &v, XMMATRIX world, XMMATRIX proj)
{
    // Veyra convention: native row-vector bytes equal GLM column-major bytes.
    XMStoreFloat4x4(&v.viewToWorld, world);
    XMStoreFloat4x4(&v.worldToView, XMMatrixInverse(nullptr, world));
    XMStoreFloat4x4(&v.viewToClip, proj);
    XMStoreFloat4x4(&v.clipToView, XMMatrixInverse(nullptr, proj));
}
} // namespace

// The VR worker has retired the previous display submission. Keep the
// process-global plugin and its allocations, but never replay the old pair or
// carry jitter across a framework switch, even for an identical sequence.
extern "C" void larp_pd_invalidate() noexcept
{
    s.result = nullptr;
    s.seq = 0;
    s.eye = -1;
    s.reflMode = 0;
    s.prevX = s.prevY = s.prevFov = 0;
}

extern "C" int larp_pd_warp(ID3D12Device *device, ID3D12CommandQueue *queue, List *list, Resource *color,
                            Resource *depth, Resource *motion, UINT rw, UINT rh, const float *matrix, float fov,
                            float nearZ, float farZ, float baseline, float scaleX, float scaleY, int eye, UINT64 seq,
                            Resource **out, float jx = 0, float jy = 0, int jittered = 0,
                            Resource *prior = nullptr, Resource *priorDepth = nullptr, float cutoff = 0,
                            float oldX = 0, float oldY = 0, const float *reflParams = nullptr) noexcept
{
    try
    {
        if (s.status < 0)
            return s.status;
        const auto c = color->GetDesc(), d = depth->GetDesc(), m = motion->GetDesc();
        UINT w = UINT(c.Width), h = c.Height;
        auto fmt = c.Format;
        if (fmt == DXGI_FORMAT_R8G8B8A8_TYPELESS || fmt == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB)
            fmt = DXGI_FORMAT_R8G8B8A8_UNORM;
        if (fmt == DXGI_FORMAT_R10G10B10A2_TYPELESS)
            fmt = DXGI_FORMAT_R10G10B10A2_UNORM;
        if (fmt != DXGI_FORMAT_R8G8B8A8_UNORM && fmt != DXGI_FORMAT_R10G10B10A2_UNORM &&
            fmt != DXGI_FORMAT_R16G16B16A16_FLOAT)
            return -5;
        if (!rw || !rh || rw > d.Width || rh > d.Height || rw > m.Width || rh > m.Height)
            return -11;
        auto df = d.Format;
        switch (df)
        {
        case DXGI_FORMAT_R32_TYPELESS:
            df = DXGI_FORMAT_R32_FLOAT;
            break;
        case DXGI_FORMAT_R16_TYPELESS:
            df = DXGI_FORMAT_R16_UNORM;
            break;
        case DXGI_FORMAT_R24G8_TYPELESS:
            df = DXGI_FORMAT_R24_UNORM_X8_TYPELESS;
            break;
        case DXGI_FORMAT_R32G8X24_TYPELESS:
            df = DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS;
            break;
        case DXGI_FORMAT_R16_UNORM:
        case DXGI_FORMAT_R16_FLOAT:
        case DXGI_FORMAT_R32_FLOAT:
        case DXGI_FORMAT_R24_UNORM_X8_TYPELESS:
        case DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS:
            break;
        default:
            return -12;
        }
        auto mv = m.Format;
        switch (mv)
        {
        case DXGI_FORMAT_R16G16_TYPELESS:
            mv = DXGI_FORMAT_R16G16_FLOAT;
            break;
        case DXGI_FORMAT_R32G32_TYPELESS:
            mv = DXGI_FORMAT_R32G32_FLOAT;
            break;
        case DXGI_FORMAT_R16G16B16A16_TYPELESS:
            mv = DXGI_FORMAT_R16G16B16A16_FLOAT;
            break;
        case DXGI_FORMAT_R16G16_FLOAT:
        case DXGI_FORMAT_R32G32_FLOAT:
        case DXGI_FORMAT_R16G16B16A16_FLOAT:
        case DXGI_FORMAT_R16G16_SNORM:
        case DXGI_FORMAT_R16G16_UNORM:
            break;
        default:
            return -13;
        }
        if (!(nearZ > 0 && farZ > nearZ && std::isfinite(farZ) && fov > 0.01f && fov < 3.1f))
            return -6;
        XMFLOAT4X4 data;
        memcpy(&data, matrix, sizeof(data));
        data._14 = data._24 = data._34 = 0;
        data._44 = 1;
        auto world = XMLoadFloat4x4(&data);
        if (XMMatrixIsNaN(world) || XMMatrixIsInfinite(world) ||
            fabsf(XMVectorGetX(XMMatrixDeterminant(world)) - 1) > 0.05f)
            return -6;
        if (!s.status)
            s.status = init(device, queue, w, h, rw, rh, fmt);
        if (s.status < 0)
            return s.status;
        if (s.queue != queue || s.w != w || s.h != h || s.rw != rw || s.rh != rh || s.fmt != fmt)
            return -7;
        const int curRefl = reflParams ? int(reflParams[16] + 0.5f) : 0;
        if (s.seq == seq && s.eye == eye && s.reflMode == curRefl && s.result)
        {
            *out = s.result;
            return 2;
        }
        Cameras cam{};
        auto proj = XMMatrixPerspectiveFovRH(fov, float(w) / h, farZ, nearZ);
        setView(cam.src, world, proj);
        auto other = world;
        other.r[3] = XMVectorMultiplyAdd(world.r[0], XMVectorReplicate(eye == 0 ? baseline : -baseline), world.r[3]);
        setView(cam.dest, other, proj);
        cam.ui = cam.src;
        auto &f = s.inputs[eye];
        bool continuous = s.eye == 1 - eye && seq == s.seq + 1 && fabsf(fov - s.prevFov) < .01f;
        const float dx = continuous && jittered ? s.prevX - jx : 0;
        const float dy = continuous && jittered ? s.prevY - jy : 0;
        s.prepare.record(device, list, depth, motion, df, mv, f, rw, rh, color, fmt, w, h, jx, jy, scaleX, scaleY, dx,
                         dy);
        Eval e{};
        WarpList scoped(list);
        e.list = &scoped;
        e.input = &f;
        e.eye = eye;
        e.camera = &cam;
        e.motionScale[0] = 1;
        e.motionScale[1] = 1;

        e.mode = continuous ? 3 : 1;
        e.clear = true; // Previous color must never leak into a newly uncovered pixel.
        s.evaluate(e);
        if (!e.output || !e.output->color.tex || e.output->color.tex != s.pair.eyes[1 - eye].color.tex)
            return s.status = -8;
        if (!e.output->depth.tex)
            return s.status = -8;
        s.prepare.record(device, list, e.output->depth.tex, e.output->color.tex, DXGI_FORMAT_R32_FLOAT, fmt, f, 0, 0,
                         color, fmt, w, h, 0, 0, 1, 1, 0, 0, s.filled.tex, prior, priorDepth, df, cutoff, rw, rh, oldX,
                         oldY, reflParams);
        s.prevX = jx;
        s.prevY = jy;
        s.prevFov = fov;
        s.seq = seq;
        s.eye = eye;
        s.reflMode = curRefl;
        s.result = *out = s.filled.tex;
        return continuous ? 3 : 1;
    }
    catch (...)
    {
        return s.status = -9;
    }
}

// Borrow only the completed, HUD-less pair on the same worker/list as larp_pd_warp.
// Layout: L/R color, L/R full-resolution reverse-Z, motion (scale zero for OFA).
extern "C" bool larp_pd_pair(UINT64 seq, int eye, Resource **out) noexcept
{
    if (eye < 0 || eye > 1 || s.seq != seq || s.eye != eye || !s.result || s.status < 0)
        return false;
    auto &f = s.inputs[eye];
    out[eye] = f.color.tex;
    out[1 - eye] = s.result;
    out[2 + eye] = f.depth.tex;
    out[3 - eye] = s.pair.eyes[1 - eye].depth.tex;
    out[4] = f.motion.tex;
    for (int i = 0; i < 5; ++i)
    {
        if (!out[i])
            return false;
        const auto d = out[i]->GetDesc();
        if (d.Width != s.w || d.Height != s.h || (i < 2 && d.Format != s.fmt) ||
            ((i == 2 || i == 3) && d.Format != DXGI_FORMAT_R32_FLOAT))
            return false;
    }
    return true;
}
