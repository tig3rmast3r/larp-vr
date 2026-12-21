// AER temporal GI adapted from FUNK stereo_gi for LARP 34fb51b8a0312e82.
// Same root signature, samplers, title inputs, UAVs and coverage. The host
// binds this PSO only for a tagged AER camera. ud[0] holds descriptor indices
// for the write cache, preceding motion, same-eye history and frame constants.
// Frame data: uint4 (stamp, prior, same, reserved), then two row-major
// clip-to-clip matrices for prior and same. Zero means no trusted sample.
// All temporal radiance comes from the same eye. A cross-eye sample can
// contribute velocity but never colour, surface metadata or exposure.

// LARP promotes the title's resources to fixed space1 and space2 bindings.
// The private four indices use only dwords 0..3. Dword 7 retains the
// title's raw SRV byte-offset adjustments from the .srvs declaration.
// Prior lighting comes from the private history, not LARP's shared SRVs.

cbuffer UserData : register(b0, space0)
{
    uint4 ud[2];
};

cbuffer CbMain : register(b128, space1)
{
    uint4 cbMain_d[33];
};

cbuffer CbTile : register(b129, space1)
{
    uint4 cbTile_d[158];
};

cbuffer CbTonemap : register(b131, space1)
{
    uint4 cbTonemap_d[43];
};

ByteAddressBuffer camBuf     : register(t128, space1);
ByteAddressBuffer expBuf     : register(t129, space1);

Texture2D<float4> depthTex       : register(t0,  space2);
Texture2D<float4> tileMaskTex    : register(t1,  space2);
Texture2D<float4> gbufNormTex    : register(t2,  space2);
Texture2D<float4> gbufRoughTex   : register(t3,  space2);
Texture2D<float4> curDiffTex     : register(t4,  space2);
Texture2D<float4> gbufMatTex     : register(t5,  space2);
Texture2D<float4> mvTex          : register(t6,  space2);
Texture2D<float4> halfDepthAoTex : register(t11, space2);
Texture2D<float4> giFlagsTex     : register(t12, space2);
Texture2D<float4> expLutTex      : register(t13, space2);
Texture2D<float4> curSpecTex     : register(t14, space2);
Texture2D<float4> curTransTex    : register(t16, space2);
Texture2D<float4> curHalfTex     : register(t18, space2);

// Output textures: descriptor-table UAVs (`.tuavs`, space2), one per tab1 entry the
// program stores to (uavTab1_<byte offset of the entry>). The host binds the view the
// title's table names there, or a null UAV of the dimension when it holds none.
RWTexture2D<float4> uavTab1_512 : register(u0, space2);
RWTexture2D<float4> uavTab1_544 : register(u1, space2);
RWTexture2D<float4> uavTab1_576 : register(u2, space2);
RWTexture2D<float4> uavTab1_608 : register(u3, space2);
RWTexture2D<float4> uavTab1_640 : register(u4, space2);
RWTexture2D<float4> uavTab1_672 : register(u5, space2);
RWTexture2D<float4> uavTab1_704 : register(u6, space2);
RWTexture2D<float4> uavTab1_736 : register(u7, space2);
RWTexture2D<float4> uavTab1_768 : register(u8, space2);
RWTexture2D<float4> uavTab1_800 : register(u9, space2);
RWTexture2D<float4> uavTab1_832 : register(u10, space2);

SamplerState s0 : register(s0, space0);
SamplerState s1 : register(s1, space0);

static const float3 LUMA_WEIGHTS = float3(0.212500006f, 0.715399981f, 0.0720999986f);

uint srv_bias(uint idx)
{
    return ((ud[1].w >> (idx << 1u)) & 3u) << 2u;
}

float3 decode_oct(float2 e)
{
    float nz = 1.0f - abs(e.x) - abs(e.y);
    float t  = saturate(-nz);
    float2 xy = e + select(e >= 0.0f, -t, t);
    return normalize(float3(xy, nz));
}

float2 encode_oct_unorm(float3 n)
{
    float invL1 = 1.0f / (abs(n.x) + abs(n.y) + abs(n.z));
    float2 oct = n.xy * invL1;
    float negZ = saturate(-n.z * invL1);
    oct += select(oct >= 0.0f, negZ, -negZ);
    return oct * 0.5f + 0.5f;
}

uint pack_rgb9e5(float3 rgb)
{
    float3 c = min(max(rgb, 0.0f), 65408.0f);
    float maxC = max(1.52587891e-05f, max(c.x, max(c.y, c.z)));
    uint e = (asuint(maxC) + 125845504u) & 2139095040u;
    float bias = asfloat(e);
    uint r = asuint(bias + c.x) & 511u;
    uint g = asuint(bias + c.y);
    uint b = asuint(bias + c.z);
    return ((e << 4u) + 268435456u) | (b << 18u) | (g << 9u) | r;
}

float3 tonemap_fwd(float3 c, float s)
{
    return c / mad(s, dot(c, LUMA_WEIGHTS), 1.0f);
}

float3 tonemap_inv(float3 c, float s)
{
    return c / mad(-dot(c, LUMA_WEIGHTS), s, 1.0f);
}

// Private history has one 32-byte record per full-resolution pixel.
// [0..3] stamp, raw Z + signed linear Z (half2), UV velocity (half2),
//         metadata (8 bits) + octahedral world normal (12+12 bits).
// [4..7] pre-exposed diffuse/specular/translucent RGB9E5, then packed 6/5/5
//         at even/even pixels in the low word and world ray (oct 8+8) above.
// A zero depth marks an explicit clear, even if its frame stamp matches.
// The first pixel, even a cleared one, carries the frame-wide cut in its
// velocity word. Both sentinels are outside the allowed UV velocity range.
static const uint INVALID_FLOW = 0x40004000u;
static const uint CAMERA_CUT = 0x42004200u;

uint address_of(uint2 p, uint width) { return (p.y * width + p.x) * 32u; }

uint pack2(float2 v) { return f32tof16(v.x) | (f32tof16(v.y) << 16u); }
float2 unpack2(uint v) { return float2(f16tof32(v), f16tof32(v >> 16u)); }

uint pack_oct(float3 v, uint bits)
{
    uint2 q = uint2(round(saturate(encode_oct_unorm(v)) * float((1u << bits) - 1u)));
    return q.x | (q.y << bits);
}

float2 unpack_oct(uint q, uint bits)
{
    uint mask = (1u << bits) - 1u;
    return float2(uint2(q, q >> bits) & mask) / float(mask);
}

float3 hdr(uint p)
{
    return float3(uint3(p, p >> 9u, p >> 18u) & 511u) * asfloat(((p >> 27u) + 103u) << 23u);
}

float4 transform_clip(float4 clip, ByteAddressBuffer data, uint at)
{
    return clip.x * asfloat(data.Load4(at)) + clip.y * asfloat(data.Load4(at + 16u))
         + clip.z * asfloat(data.Load4(at + 32u)) + asfloat(data.Load4(at + 48u));
}

bool projects(float4 q)
{
    return all(isfinite(q)) && q.w > 1e-6f && q.z >= 0.0f && q.z <= q.w;
}

float2 camera_uv(float4 q)
{
    return q.xy / q.w * float2(0.5f, -0.5f) + 0.5f;
}

// Follow the object's two consecutive motions only across comparable depths.
// Failure of this test does NOT hide the same-eye history. A surface behind
// a thin foreground object can be visible to this eye on both visits.
bool previous_flow(ByteAddressBuffer prior, uint expected, float2 uv, uint2 size,
                   float rawZ, float linearZ, uint material, float3 N, out float2 velocity)
{
    float2 pixel = uv * float2(size) - 0.5f;
    int2 base = int2(floor(pixel));
    float best = 1.0f;
    velocity = 0.0f;
    [unroll] for (int i = 0; i < 4; ++i)
    {
        int2 ij = base + int2(i & 1, i >> 1);
        float2 delta = float2(ij) - pixel;
        float d2 = dot(delta, delta);
        if (d2 < best && all(ij >= 0) && all(ij < int2(size)))
        {
            uint4 h = prior.Load4(address_of(uint2(ij), size.x));
            float2 z = unpack2(h.y);
            float2 flow = unpack2(h.z);
            if (h.x == expected && z.y != 0.0f && ((h.w >> 6u) & 3u) == material &&
                abs(z.x - rawZ) < max(1e-5f, 0.04f * abs(rawZ)) &&
                abs(abs(z.y) - linearZ) < max(0.002f, 0.04f * linearZ) &&
                dot(N, decode_oct(unpack_oct(h.w >> 8u, 12u) * 2.0f - 1.0f)) > 0.75f)
            {
                best = d2;
                velocity = flow;
            }
        }
    }
    return best < 1.0f;
}

[WaveSize(32)]
[numthreads(8, 8, 1)]
void main(uint3 dtid : SV_DispatchThreadID)
{
    const uint2 pix = dtid.xy;
    const float2 pixF = float2(pix);
    // 1. Load main CBV and screen-bounds early-out first so out-of-bounds 8x8 host groups exit immediately.
    float4 screenParams = asfloat(cbMain_d[1]);
    float2 maxCoord = screenParams.xy - 1.0f;
    if ((pixF.x > maxCoord.x) | (pixF.y > maxCoord.y))
    {
        return;
    }

    // All four descriptors belong exclusively to this dispatch. Prove the
    // complete grid fits before computing even the first byte offset.
    RWByteAddressBuffer current = ResourceDescriptorHeap[ud[0].x];
    ByteAddressBuffer prior = ResourceDescriptorHeap[ud[0].y];
    ByteAddressBuffer same = ResourceDescriptorHeap[ud[0].z];
    ByteAddressBuffer frame = ResourceDescriptorHeap[ud[0].w];
    uint curBytes, priorBytes, sameBytes, frameBytes;
    current.GetDimensions(curBytes);
    prior.GetDimensions(priorBytes);
    same.GetDimensions(sameBytes);
    frame.GetDimensions(frameBytes);
    uint2 size = uint2(screenParams.xy);
    bool writeOK = size.x > 0u && size.y > 0u && size.y <= (curBytes / 32u) / max(1u, size.x)
                && all(pix < size) && frameBytes >= 144u;
    uint3 stamps = 0u;
    if (writeOK) stamps = frame.Load3(0u);
    uint dst = address_of(pix, size.x);
    uint needed = size.x * size.y * 32u;

    // 2. Fetch the title constants through LARP's promoted descriptors.
    uint4 cbMain32 = cbMain_d[2];
    const uint enableReproj = cbMain32.x;
    const uint packFlag     = cbMain32.w;
    const uint noFlow = enableReproj != 0u ? INVALID_FLOW : CAMERA_CUT;

    const uint camBias = srv_bias(0u);

    // 3. Depth == 0 or optional 16x16 tile skip mask -> unified early clear.
    // The tile-mask enable is read beside the depth texel, not after it.
    uint2 tileEnable = cbTile_d[157].zw;
    float depth = depthTex.Load(int3(pix, 0)).x;
    bool doClear = (depth == 0.0f);
    if (!doClear)
    {
        if ((tileEnable.x != 0u) & (tileEnable.y != 0u))
        {
            doClear = (asuint(tileMaskTex.Load(int3(pix >> 4u, 0)).x) != 0u);
        }
    }

    if (doClear)
    {
        if (packFlag != 0u)
        {
            RWTexture2D<float4> outDiffP = uavTab1_736;
            RWTexture2D<float4> outSpecP = uavTab1_640;
            outDiffP[pix] = 0.0f;
            outSpecP[pix] = 0.0f;
        }
        else
        {
            RWTexture2D<float4> outDiffU = uavTab1_704;
            RWTexture2D<float4> outSpecU = uavTab1_672;
            outDiffU[pix] = 0.0f;
            outSpecU[pix] = 0.0f;
        }

        float clearDepth = asfloat(camBuf.Load(camBias + 56u));
        RWTexture2D<float4> outLinearDepth = uavTab1_512;
        RWTexture2D<float4> outNormalOct = uavTab1_576;
        outLinearDepth[pix] = clearDepth.xxxx;
        outNormalOct[pix]   = 0.0f;
        if (writeOK)
        {
            current.Store4(dst, uint4(stamps.x, 0u, noFlow, 0u));
            current.Store4(dst + 16u, 0u);
        }
        return;
    }

    const float2 uv = saturate((pixF + 0.5f) * screenParams.zw);

    // 4. Load current G-buffer, exposure, camera basis, and motion vector.

    float2 expCur = asfloat(expBuf.Load2(srv_bias(1u)));

    float3 normRGB   = gbufNormTex.Load(int3(pix, 0)).xyz;
    uint   roughWord = asuint(gbufRoughTex.Load(int3(pix, 0)).x);
    uint   matFlags  = asuint(gbufMatTex.Load(int3(pix, 0)).y);
    float3 curDiff   = curDiffTex.Load(int3(pix, 0)).xyz * expCur.x;
    float2 mv        = mvTex.SampleLevel(s0, uv, 0.0f).xy;

    // Needed by every pixel that reaches here, after the reprojection: fetched now, beside the G-buffer.
    uint giFlags = asuint(giFlagsTex.Load(int3(pix, 0)).y);
    uint packSpecFlag = cbTonemap_d[42].x;
    float tonemapExposure = asfloat(cbTonemap_d[9].x);

    float4 cam8    = asfloat(camBuf.Load4(camBias + 8u));
    float4 cam24   = asfloat(camBuf.Load4(camBias + 24u));
    float3 cam40   = asfloat(camBuf.Load3(camBias + 40u));
    float2 mvScale = asfloat(camBuf.Load2(camBias + 76u));

    // Decode 24-bit packed 12+12 octahedral normal.
    uint3 n8 = uint3(255.0f * normRGB);
    uint n24 = n8.x | (n8.y << 8u) | (n8.z << 16u);
    float2 octRaw = mad(0.000488400517f, float2(n24 & 4095u, (n24 >> 12u) & 4095u), -1.0f);
    float3 N = decode_oct(octRaw);

    // Decode roughness and material surface class (branchless).
    uint roughBits3 = (roughWord >> 4u) & 7u;
    uint roughBits4 = roughWord & 15u;
    bool roughBit7  = ((roughWord >> 7u) & 1u) != 0u;
    float rough3 = (float)roughBits3 * 0.142857149f;
    float rough4 = (float)roughBits4 * 0.0666666701f;

    uint matId3 = matFlags & 7u;
    uint matId2 = matFlags & 3u;
    bool isMat1 = (matId2 == 1u);
    bool isMat2 = (matId3 == 2u);
    bool isMat1Or2 = isMat1 | isMat2;
    uint surfaceClass = select(isMat1, 1u,
        select(isMat2, 2u,
        select((matId3 == 3u) | ((matFlags & 64u) != 0u), 3u, 0u)));

    // Reconstruct linear depth and view/world-relative position.
    float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    float linearZ = cam8.x / ((cam8.y + 1.0f) - depth);
    float3 rayDir = float3(
        mad(cam8.z,  ndc.x, mad(cam8.w,  ndc.y, cam24.x)),
        mad(cam24.y, ndc.x, mad(cam24.z, ndc.y, cam24.w)),
        mad(cam40.x, ndc.x, mad(cam40.y, ndc.y, cam40.z)));
    float3 pos = rayDir * linearZ;

    float2 velocity = mv * mvScale;
    bool validFlow = all(isfinite(velocity)) && all(abs(velocity) < 1.0f);
    bool validSurface = isfinite(linearZ) && linearZ > 0.0f && linearZ < 65504.0f &&
                        isfinite(depth) && depth > 0.0f && depth <= 1.0f &&
                        all(isfinite(N)) && all(isfinite(pos)) && dot(pos, pos) > 0.0f;
    bool canRead = writeOK && stamps.x != 0u && stamps.z != 0u && sameBytes >= needed &&
                   enableReproj != 0u && validSurface;
    if (canRead && stamps.y != 0u && priorBytes >= needed)
    {
        // A cut on the intervening eye also invalidates this eye's old image.
        uint3 first = prior.Load3(0u);
        if (first.x == stamps.y && first.z == CAMERA_CUT) canRead = false;
    }
    float2 prevUV = uv;
    float2 prevCamera = uv;
    float referenceZ = linearZ;
    if (canRead)
    {
        float4 clip = float4(ndc, depth, 1.0f);
        float4 target = transform_clip(clip, frame, 80u);
        canRead = projects(target);
        if (canRead)
        {
            prevCamera = camera_uv(target);
            prevUV = prevCamera;
            referenceZ = linearZ * target.w;
            float4 last = transform_clip(clip, frame, 16u);
            if (stamps.y != 0u && priorBytes >= needed && validFlow && projects(last))
            {
                float2 crossCamera = camera_uv(last);
                float2 intermediate = uv + velocity;
                float2 back = 0.0f;
                bool matched = false;
                if (all(intermediate >= 0.0f) && all(intermediate < 1.0f))
                    matched = previous_flow(prior, stamps.y, intermediate, size,
                        last.z / last.w, linearZ * last.w, surfaceClass, N, back);
                if (matched && all(abs(back) < 1.0f))
                {
                    prevUV = intermediate + back;
                }
                else if (matched)
                {
                    // The surface is known but its older motion is missing.
                    // An occluder instead leaves the camera projection intact.
                    float2 residual = intermediate - crossCamera;
                    if (all(abs(residual * screenParams.xy) <= 2.0f)) prevUV += residual;
                }
            }
        }
    }
    float2 prevPixF = mad(screenParams.xy, prevUV, -0.5f);

    float4 reprojW = 0.0f;
    float3 diffOut = curDiff;
    float blendFactor = 0.0f;
    float specHistFactor = 1.0f;
    int effHistCount = 1;
    float3 oldSpec = 0.0f;
    float3 oldTrans = 0.0f;
    float3 oldRay = 0.0f;
    float specCoverage = 0.0f;
    if (canRead && all(prevUV >= 0.0f) && all(prevUV < 1.0f))
    {
        // Preserve the Gather order (.w top-left, .z top-right).
        int2 basePos = int2(floor(prevPixF));
        uint4 indices;
        float4 gPrevDepth, gPrevNormX, gPrevNormY;
        uint4 gPrevMeta;
        bool4 tapValid, tapSpec;
        [unroll] for (uint i = 0; i < 4; ++i)
        {
            int2 ij = basePos + int2((i == 1 || i == 2) ? 1 : 0, i < 2 ? 1 : 0);
            indices[i] = address_of(uint2(clamp(ij, 0, int2(size) - 1)), size.x);
            uint4 h = same.Load4(indices[i]);
            float z = f16tof32(h.y >> 16u);
            bool ok = all(ij >= 0) && all(ij < int2(size)) && h.x == stamps.z &&
                      (h.w & 15u) != 0u && isfinite(z) && z != 0.0f &&
                      abs(abs(z) - referenceZ) < max(0.002f, 0.075f * referenceZ);
            tapValid[i] = ok;
            tapSpec[i] = z < 0.0f;
            gPrevDepth[i] = ok ? abs(z) : 0.0f;
            float2 oct = unpack_oct(h.w >> 8u, 12u);
            gPrevNormX[i] = oct.x;
            gPrevNormY[i] = oct.y;
            gPrevMeta[i] = h.w & 255u;
        }

        // Issue the remaining independent constant-buffer reads now so their
        // latency overlaps the view-projection reprojection math below.
        float2 cbMain256 = asfloat(cbMain_d[16].zw); // +256 .zw
        float  depthRejSlow = asfloat(cbMain_d[7].w); // +112 .w
        uint3  cbMain128 = cbMain_d[8].yzw; // +128 .yzw
        float uvDiff = length(prevUV - prevCamera);
        float motionFactor = saturate(999.999939f * uvDiff);
        float normalMotionTerm = saturate(250.0f * uvDiff);

        float  depthRejScale = select(motionFactor > 0.5f, cbMain256.x, depthRejSlow);
        float  depthBias = cbMain256.y;

        int   maxHistA = asint(cbMain128.x);
        int   maxHistB = asint(cbMain128.y);
        float normalRejParam = asfloat(cbMain128.z);

        float invSafeZ = 1.0f / max(9.99999975e-06f, referenceZ);
        float4 dz = gPrevDepth - referenceZ;
        float4 relDz = min(abs(dz), abs(dz + depthBias)) * invSafeZ;
        uint4  tapClass = gPrevMeta >> 6u;
        float4 tapRough2 = (float4)((gPrevMeta >> 4u) & 3u) * 0.333333343f;
        float4 tapHist = (float4)(gPrevMeta & 15u);

        float4 disocc = select(tapClass == surfaceClass, saturate(relDz * depthRejScale), 1.0f);
        float accNormalConf = 1.0f;

        if (normalRejParam > 0.0f)
        {
            float4 ex = mad(gPrevNormX, 2.0f, -1.0f);
            float4 ey = mad(gPrevNormY, 2.0f, -1.0f);
            float4 nz = 1.0f - abs(ex) - abs(ey);
            float4 t  = saturate(-nz);
            float4 ox = ex + select(ex >= 0.0f, -t, t);
            float4 oy = ey + select(ey >= 0.0f, -t, t);
            float4 invL = rsqrt(ox * ox + oy * oy + nz * nz);
            float4 ndot = (ox * N.x + oy * N.y + nz * N.z) * invL;
            disocc = select(ndot < 0.75f, 1.0f, disocc);

            float normalMotionScale = normalRejParam * normalMotionTerm;
            float4 nConf = select(tapValid, saturate(100.0f * ((0.00999999978f - normalMotionScale) + ndot)), 0.0f);
            float maxNConf = max(max(nConf.x, nConf.y), max(nConf.z, nConf.w));
            accNormalConf = select((surfaceClass - 1u) < 2u, maxNConf, select(any(tapValid), 1.0f, 0.0f));
        }

        float2 f = frac(prevPixF);
        float2 omf = 1.0f - f;
        float4 bilinW = float4(omf.x * f.y, f.x * f.y, f.x * omf.y, omf.x * omf.y);
        reprojW = select(tapValid, bilinW * (1.0f - disocc), 0.0f);

        float wSum = reprojW.x + reprojW.y + reprojW.z + reprojW.w;
        if (wSum > 0.0f)
        {
            float invWSum = 1.0f / wSum;
            reprojW *= invWSum;

            float histSum = dot(reprojW, tapHist);
            int histCount = (int)mad(histSum, 1.0f, 0.5f) + 1;

            float4 depthPenalty = mad(-0.5f * saturate(64.0f * relDz), motionFactor, 1.0f);
            float reprojConf = dot(reprojW, depthPenalty) * accNormalConf;

            // Accumulated HDR already includes its own frame's exposure.
            float3 prevDiff = 0.0f;
            float transCoverage = 0.0f;
            [unroll] for (uint j = 0; j < 4; ++j)
            {
                uint4 colour = same.Load4(indices[j] + 16u);
                float weight = reprojW[j];
                prevDiff += hdr(colour.x) * weight;
                if (tapSpec[j])
                {
                    oldSpec += hdr(colour.y) * weight;
                    specCoverage += weight;
                }
                if (colour.z != 0u)
                {
                    oldTrans += hdr(colour.z) * weight;
                    transCoverage += weight;
                }
                float2 rayOct = unpack_oct(colour.w >> 16u, 8u);
                oldRay += decode_oct(rayOct * 2.0f - 1.0f) * weight;
            }
            oldSpec /= max(specCoverage, 1e-6f);
            oldTrans /= max(transCoverage, 1e-6f);

            float3 cbMain512 = asfloat(cbMain_d[32].xyz);
            float  useRoughDisocc = asfloat(cbMain_d[13].w); // +208 .w
            float  specHistScale  = asfloat(cbMain_d[30].z); // +480 .z

            float conf = reprojConf;
            if (((matFlags & 23u) != 3u) & (useRoughDisocc > 0.0f) & !roughBit7 & (matId3 != 5u))
            {
                float4 gHalfZ = halfDepthAoTex.GatherGreen(s1, uv);
                float2 halfF = frac(mad(cbMain512.xy, uv, -0.5f));
                float2 halfOmf = 1.0f - halfF;
                float invSafeZ2 = 1.0f / max(0.00100000005f, linearZ);

                float4 halfPass = select(abs(gHalfZ - linearZ) * invSafeZ2 < 0.0500000007f, 1.0f, 0.0f);
                float4 hw = halfPass * float4(
                    halfF.y * halfOmf.x,
                    halfF.x * halfF.y,
                    halfF.x * halfOmf.y,
                    halfOmf.x * halfOmf.y);

                float halfAo = 1.0f;
                if (any(hw > 0.0f))
                {
                    float4 gHalfAo = halfDepthAoTex.GatherRed(s1, uv);
                    halfAo = dot(gHalfAo, hw) / (hw.x + hw.y + hw.z + hw.w);
                }

                float ao1 = saturate(halfAo);
                float ao2 = ao1 * ao1;
                float ao4 = ao2 * ao2;
                float prevRough2 = dot(reprojW, tapRough2);
                float2 cbMain176 = asfloat(cbMain_d[11].zw); // +176 .zw
                float invDenom = 1.0f / (cbMain176.x - cbMain176.y);
                invDenom = select(isinf(invDenom), abs(invDenom), invDenom);
                float roughRamp = saturate((abs(rough3 - prevRough2) - cbMain176.y) * invDenom);
                float roughMod = mad(cbMain512.z, rough3 - 1.0f, 1.0f);
                conf = (reprojConf * ao4) * roughRamp * roughMod;
            }

            float2 cbMain400 = asfloat(cbMain_d[25].xy);
            float roughMod4 = select(isMat1Or2 & (cbMain400.x > 0.0f), mad(cbMain400.y, 1.0f - rough4, rough4), rough4);

            specHistFactor = specHistScale * roughMod4;
            effHistCount = min((int)max(1.0f, 16.0f * conf * specHistFactor), histCount);
            int clampedHist = min(select(isMat1Or2, maxHistB, maxHistA), effHistCount);
            blendFactor = 1.0f - (1.0f / (float)max(1, clampedHist));

            // Perceptually compressed HDR temporal blend for diffuse GI.
            float3 prevComp = select(prevDiff > 1.0f, sqrt(prevDiff), prevDiff);
            float3 curComp  = select(curDiff  > 1.0f, sqrt(curDiff),  curDiff);
            float3 blended  = lerp(curComp, prevComp, blendFactor);
            diffOut = select(blended > 1.0f, blended * blended, blended);
        }
    }

    // 6. Store diffuse GI, signed linear depth, octahedral normal, and packed history metadata.
    float3 diffFinal = diffOut * expCur.y;
    bool hasSpec  = ((giFlags >> 2u) & 1u) != 0u;
    bool hasTrans = (giFlags & 8u) != 0u;

    if (packFlag != 0u)
    {
        RWTexture2D<float4> outDiffP = uavTab1_736;
        outDiffP[pix] = asfloat(pack_rgb9e5(diffFinal)).xxxx;
    }
    else
    {
        RWTexture2D<float4> outDiffU = uavTab1_704;
        outDiffU[pix] = float4(diffFinal, 0.0f);
    }

    RWTexture2D<float4> outLinearDepth = uavTab1_512;
    RWTexture2D<float4> outMeta = uavTab1_544;
    RWTexture2D<float4> outNormalOct = uavTab1_576;

    outLinearDepth[pix] = select(hasSpec, -linearZ, linearZ).xxxx;
    outNormalOct[pix]   = float4(encode_oct_unorm(N), 0.0f, 0.0f);

    uint rough2Packed = (uint)(0.428571463f * (float)roughBits3);
    uint metaWord = (surfaceClass << 6u) | (rough2Packed << 4u) | (uint)min(15, effHistCount);
    outMeta[pix] = asfloat(metaWord).xxxx;

    // Lazily compute shared tonemap parameters and view-ray alignment only when needed.
    float tonemapScale = 0.0f;
    float viewAlign = 0.0f;
    if (hasSpec | (hasTrans & (blendFactor > 0.0f)))
    {
        tonemapScale = tonemapExposure * expLutTex.Load(int3(0, 0, 0)).x;

        if (blendFactor > 0.0f && dot(oldRay, oldRay) > 1e-6f)
            viewAlign = saturate((dot(normalize(pos), normalize(oldRay)) - 0.995f) * 200.0f);
    }

    // 7. Specular GI temporal accumulation.
    float3 specCache = 0.0f;
    if (hasSpec)
    {
        float3 curSpec = curSpecTex.Load(int3(pix, 0)).xyz * expCur.x;
        float3 tmSpec  = tonemap_fwd(curSpec, tonemapScale);

        if (blendFactor > 0.0f && specCoverage > 0.0f)
        {
            float3 tmPrevSpec = tonemap_fwd(oldSpec, tonemapScale);
            tmSpec = lerp(tmSpec, tmPrevSpec, saturate(blendFactor * specHistFactor * viewAlign));
        }
        specCache = tonemap_inv(tmSpec, tonemapScale);
        float3 specFinal = specCache * expCur.y;

        if (packSpecFlag != 0u)
        {
            RWTexture2D<float4> outSpec2P = uavTab1_608;
            outSpec2P[pix] = asfloat(pack_rgb9e5(specFinal)).xxxx;
        }
        else
        {
            RWTexture2D<float4> outSpec2U = uavTab1_800;
            outSpec2U[pix] = float4(specFinal, 0.0f);
        }

        RWTexture2D<float4> outSpecAlways = uavTab1_768;
        outSpecAlways[pix] = float4(specFinal, 0.0f);
    }

    // 8. Secondary specular / translucent GI temporal accumulation.
    float3 transFinal = 0.0f;
    float3 transCache = 0.0f;
    if (hasTrans)
    {
        float3 transVal = curTransTex.Load(int3(pix, 0)).xyz * expCur.x;

        if (blendFactor > 0.0f && any(oldTrans > 0.0f))
        {
            float3 tmTrans = tonemap_fwd(transVal, tonemapScale);
            float3 tmPrevTrans = tonemap_fwd(oldTrans, tonemapScale);
            tmTrans = lerp(tmTrans, tmPrevTrans, saturate(blendFactor * specHistFactor * viewAlign));
            transVal = tonemap_inv(tmTrans, tonemapScale);
        }
        transCache = transVal;
        transFinal = transVal * expCur.y;
    }

    if (packSpecFlag != 0u)
    {
        RWTexture2D<float4> outSpecP = uavTab1_640;
        outSpecP[pix] = select(hasTrans, asfloat(pack_rgb9e5(transFinal)).xxxx, 0.0f);
    }
    else
    {
        RWTexture2D<float4> outSpecU = uavTab1_672;
        outSpecU[pix] = float4(transFinal, 0.0f);
    }

    // 9. Half-resolution 6-5-5 temporal accumulation (even pixels only).
    uint packed16 = 0u;
    if (((pix.x | pix.y) & 1u) == 0u)
    {
        uint2 halfPix = pix >> 1u;
        uint cur16 = asuint(curHalfTex.Load(int3(halfPix, 0)).x);
        float3 c = float3(
            saturate((float)(cur16 & 63u) * 0.0158730168f),
            saturate((float)((cur16 >> 6u) & 31u) * 0.0322580636f),
            saturate((float)((cur16 >> 11u) & 31u) * 0.0322580636f));

        if (blendFactor > 0.0f)
        {
            uint2 hPix = min(uint2(round(max(prevPixF, 0.0f) * 0.5f)) * 2u, (size - 1u) & ~1u);
            uint sampleAt = address_of(hPix, size.x);
            uint2 priorHalf = same.Load2(sampleAt);
            uint prev16 = same.Load(sampleAt + 28u) & 65535u;
            float3 p = float3(
                saturate((float)(prev16 & 63u) * 0.0158730168f),
                saturate((float)((prev16 >> 6u) & 31u) * 0.0322580636f),
                saturate((float)((prev16 >> 11u) & 31u) * 0.0322580636f));
            float hz = abs(f16tof32(priorHalf.y >> 16u));
            if (priorHalf.x == stamps.z && hz > 0.0f && abs(hz - referenceZ) < 0.05f * referenceZ)
                c = lerp(c, p, blendFactor);
        }

        uint p0 = (uint)(63.0f * saturate(c.x));
        uint p1 = (uint)(31.0f * saturate(c.y));
        uint p2 = (uint)(31.0f * saturate(c.z));
        packed16 = p0 | (p1 << 6u) | (p2 << 11u);

        RWTexture2D<float4> outHalfTex = uavTab1_832;
        outHalfTex[halfPix] = asfloat(packed16).xxxx;
    }
    if (writeOK)
    {
        if (validSurface && all(isfinite(diffOut)) && all(isfinite(specCache)) && all(isfinite(transCache)))
        {
            uint z = pack2(float2(depth, hasSpec ? -linearZ : linearZ));
            uint motion = validFlow && enableReproj != 0u ? pack2(velocity) : noFlow;
            uint surface = metaWord | (pack_oct(N, 12u) << 8u);
            uint ray = pack_oct(pos, 8u);
            current.Store4(dst, uint4(stamps.x, z, motion, surface));
            current.Store4(dst + 16u, uint4(pack_rgb9e5(diffOut), pack_rgb9e5(specCache),
                pack_rgb9e5(transCache), packed16 | (ray << 16u)));
        }
        else
        {
            current.Store4(dst, uint4(stamps.x, 0u, noFlow, 0u));
            current.Store4(dst + 16u, 0u);
        }
    }
}
