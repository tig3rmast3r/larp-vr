// Private prepass for the original temporal reflection resolves. At frame n
// the title exposes the completed n-1 image as SRVs. Save those values now,
// so the next dispatch can read n-1 as its same-eye history. Never write to
// the title textures. The only cross-eye data used for motion is flow and Z.
//
// Compile twice as cs_6_6, with REFLECTION_ALPHA=0 and REFLECTION_ALPHA=1.
//   dw  0..3  title SRVs T1[8,9,10,5] (opaque) or T1[9,3] (alpha)
//   dw  4     title SRV T0[66], native velocity
//   dw  5..8  snapshot UAVs in the same order as the SRVs
//   dw  9,10  velocity/depth cache UAV n, SRV n-1 or UINT_MAX
//   dw 11     raw constants: composed velocity UAV, float2 UV scale,
//             T0[94] depth SRV or UINT_MAX, two row-major clip transforms
//             n -> n-1 and n -> n-2 at byte offsets 16 and 80. Byte 144
//             has the T0[129] raw SRV (UINT_MAX for alpha), byte offset,
//             scratch UAV and prior scratch SRV (or UINT_MAX). Byte 160
//             has the current stamp, expected prior stamp or 0, eye, 0.
//             Byte 176 has a raw SRV with two concatenated table sets,
//             the number of DWORDs in one set, 0, 0. Each set is T0, T1.
cbuffer Snapshot : register(b0)
{
    uint4 data[3];
};

static const uint ABSENT = 0xffffffffu;
static const uint NATIVE_RAYS = 800u;
static const uint STATUS = 864u;
static const uint TABLES = 1024u;
static const uint MAX_WORDS = 768u;
static const uint STAMP_OK = 1u;
static const uint RANGE_OK = 2u;
static const uint RAYS_OK = 4u;
static const uint REQUESTED = 8u;
static const uint MATCHED = 16u;
static const uint PRIOR_OK = 32u;
static const uint CURRENT_OK = STAMP_OK | RANGE_OK | RAYS_OK;
static const uint READY = CURRENT_OK | REQUESTED | MATCHED | PRIOR_OK;

// Use the status written on the actual queue. CPU recording order alone
// cannot tell whether an older command list reached this pass.
uint check_history(uint4 resources, uint4 stamps, out uint observed)
{
    uint flags = stamps.x != 0u && stamps.z <= 1u ? STAMP_OK : 0u;
    observed = 0u;
    if (stamps.y != 0u) flags |= REQUESTED;
    if (resources.w != ABSENT)
    {
        ByteAddressBuffer prior = ResourceDescriptorHeap[resources.w];
        uint bytes;
        prior.GetDimensions(bytes);
        if (bytes >= STATUS + 16u)
        {
            uint4 old = prior.Load4(STATUS);
            observed = old.x;
            if (stamps.y != 0u && old.x == stamps.y && old.w == (stamps.z ^ 1u))
            {
                flags |= MATCHED;
                if ((old.z & CURRENT_OK) == CURRENT_OK) flags |= PRIOR_OK;
            }
        }
    }
    return flags;
}

#if !REFLECTION_ALPHA
bool valid_basis(ByteAddressBuffer src, uint at)
{
    // The title reads only XYZ. The fourth component can contain padding.
    float3 a = asfloat(src.Load3(at));
    float3 b = asfloat(src.Load3(at + 16u));
    float3 c = asfloat(src.Load3(at + 32u));
    float3 delta = asfloat(src.Load3(at + 48u));
    float3 length2 = a * a + b * b + c * c;
    return all(isfinite(delta)) && all(isfinite(length2)) && all(length2 >= 1.17549435e-38f);
}

uint copy_camera(uint lane, uint4 resources, RWByteAddressBuffer scratch, uint flags)
{
    // The translated shader's last access is Load2(768). The host decodes
    // the tagged T0[129] word into an SRV index and a raw byte offset.
    if (resources.x == ABSENT) return flags;
    ByteAddressBuffer src = ResourceDescriptorHeap[resources.x];
    uint bytes;
    src.GetDimensions(bytes);
    uint base = resources.y;
    if (bytes < 776u || base > bytes - 776u || (base & 3u) != 0u) return flags;
    flags |= RANGE_OK;
    if (valid_basis(src, base + 432u)) flags |= RAYS_OK;
    float3 delta = 0.0f;
    if (flags == READY)
    {
        ByteAddressBuffer prior = ResourceDescriptorHeap[resources.w];
        delta = asfloat(src.Load3(base + 480u)) + asfloat(prior.Load3(NATIVE_RAYS + 48u));
        if (!all(isfinite(delta)) || !valid_basis(prior, NATIVE_RAYS)) flags &= ~PRIOR_OK;
    }
    uint at = lane * 16u;
    if (at < 768u)
    {
        uint4 row = src.Load4(base + at);
        if (at >= 432u && at <= 480u)
        {
            // Keep the unmodified basis and origin delta separate from the
            // two-frame version. Never recursively accumulate past n-2.
            scratch.Store4(NATIVE_RAYS + at - 432u, row);
            if (flags == READY)
            {
                ByteAddressBuffer prior = ResourceDescriptorHeap[resources.w];
                if (at == 480u) row.xyz = asuint(delta);
                else row.xyz = prior.Load3(NATIVE_RAYS + at - 432u);
            }
        }
        scratch.Store4(at, row);
    }
    else if (at == 768u) scratch.Store2(at, src.Load2(base + at));
    return flags;
}
#endif

// Select the complete set of descriptors on the same queue that produced
// the stamp. The next resolve binds a raw SRV starting at byte 1024 as
// t252, so stale history cannot redirect any texture or camera binding.
uint select_tables(uint lane, uint2 tables, RWByteAddressBuffer scratch, uint capacity, uint flags)
{
    uint count = tables.y;
    if (tables.x == ABSENT || count == 0u || count > MAX_WORDS ||
        capacity < TABLES + 4u * count) return flags & ~STAMP_OK;
    ByteAddressBuffer input = ResourceDescriptorHeap[tables.x];
    uint bytes;
    input.GetDimensions(bytes);
    if (bytes < 4u * count) return flags & ~STAMP_OK;
    if (bytes < 8u * count) flags &= ~STAMP_OK;
    uint start = flags == READY ? 4u * count : 0u;
    [loop] for (uint i = lane; i < count; i += 64u)
        scratch.Store(TABLES + 4u * i, input.Load(start + 4u * i));
    return flags;
}

// The first 8x8 group owns scratch. All reads and writes for each 16-byte
// row belong to one lane. No inter-group synchronization is necessary.
void save_status(uint lane, uint4 resources, uint4 stamps, uint2 tables, uint observed, uint flags)
{
    RWByteAddressBuffer scratch = ResourceDescriptorHeap[resources.z];
    uint bytes;
    scratch.GetDimensions(bytes);
    if (bytes < STATUS + 16u) return;
#if REFLECTION_ALPHA
    flags |= RANGE_OK | RAYS_OK;
#else
    flags = copy_camera(lane, resources, scratch, flags);
#endif
    flags = select_tables(lane, tables, scratch, bytes, flags);
    if (lane == 0u) scratch.Store4(STATUS, uint4(stamps.x, observed, flags, stamps.z));
}

// Different slots can have different extents, notably the alpha tile mask.
// Preserve the original texel coordinates and zero the unused output area.
void save_history(uint2 p)
{
    Texture2D<float4> color = ResourceDescriptorHeap[data[0].x];
    RWTexture2D<float4> outColor = ResourceDescriptorHeap[data[1].y];
    uint2 src, dst;
    color.GetDimensions(src.x, src.y);
    outColor.GetDimensions(dst.x, dst.y);
    if (all(p < dst))
    {
        float4 value = 0.0f;
        if (all(p < src)) value = color.Load(int3(p, 0));
        outColor[p] = value;
    }

#if REFLECTION_ALPHA
    Texture2D<uint> mask = ResourceDescriptorHeap[data[0].y];
    RWTexture2D<uint> outMask = ResourceDescriptorHeap[data[1].z];
#else
    // Opaque Z carries a sign bit. Octahedral normal bytes are UNORM in
    // both the source and destination, including the fourth channel.
    Texture2D<float> depth = ResourceDescriptorHeap[data[0].y];
    RWTexture2D<float> outDepth = ResourceDescriptorHeap[data[1].z];
    depth.GetDimensions(src.x, src.y);
    outDepth.GetDimensions(dst.x, dst.y);
    if (all(p < dst))
    {
        float value = 0.0f;
        if (all(p < src)) value = depth.Load(int3(p, 0));
        outDepth[p] = value;
    }

    Texture2D<float4> normal = ResourceDescriptorHeap[data[0].z];
    RWTexture2D<float4> outNormal = ResourceDescriptorHeap[data[1].w];
    normal.GetDimensions(src.x, src.y);
    outNormal.GetDimensions(dst.x, dst.y);
    if (all(p < dst))
    {
        float4 value = 0.0f;
        if (all(p < src)) value = normal.Load(int3(p, 0));
        outNormal[p] = value;
    }
    Texture2D<uint> mask = ResourceDescriptorHeap[data[0].w];
    RWTexture2D<uint> outMask = ResourceDescriptorHeap[data[2].x];
#endif
    mask.GetDimensions(src.x, src.y);
    outMask.GetDimensions(dst.x, dst.y);
    if (all(p < dst))
    {
        uint value = 0u;
        if (all(p < src)) value = mask.Load(int3(p, 0));
        outMask[p] = value;
    }
}

float4 transform_clip(float3 p, ByteAddressBuffer frame, uint offset)
{
    return p.x * asfloat(frame.Load4(offset)) + p.y * asfloat(frame.Load4(offset + 16u))
         + p.z * asfloat(frame.Load4(offset + 32u)) + asfloat(frame.Load4(offset + 48u));
}

bool projects(float4 q)
{
    return all(isfinite(q)) && q.w > 1e-6f && q.z >= 0.0f && q.z <= q.w;
}

float2 camera_uv(float4 q)
{
    return q.xy / q.w * float2(0.5f, -0.5f) + 0.5f;
}

bool valid_flow(float2 v)
{
    return all(isfinite(v)) && all(abs(v) < 1.0f);
}

// Use the nearest matching surface within one pixel. Bilinear filtering
// across a silhouette would mix foreground and background velocity. Cache
// both raw Z and 1-Z to retain precision at either end of the half range.
bool previous_flow(uint2 size, float2 uv, bool testZ, float z, out float2 velocity)
{
    velocity = 0.0f;
    if (data[2].z == ABSENT || any(uv < 0.0f) || any(uv >= 1.0f)) return false;
    Texture2D<float4> prior = ResourceDescriptorHeap[data[2].z];
    uint2 dims;
    prior.GetDimensions(dims.x, dims.y);
    if (any(dims != size)) return false;
    float2 pixel = uv * float2(size) - 0.5f;
    int2 base = int2(floor(pixel));
    float best = 1.0f;
    float threshold = max(1e-6f, 0.04f * min(z, 1.0f - z));
    [unroll] for (int i = 0; i < 4; ++i)
    {
        int2 ij = base + int2(i & 1, i >> 1);
        float2 delta = float2(ij) - pixel;
        float distance2 = dot(delta, delta);
        if (distance2 < best && all(ij >= 0) && all(ij < int2(size)))
        {
            float4 sample = prior.Load(int3(ij, 0));
            float oldZ = z < 0.5f ? sample.z : 1.0f - sample.w;
            bool matches = all(sample.zw >= 0.0f) && abs(oldZ - z) <= threshold;
            if ((!testZ || matches) && valid_flow(sample.xy))
            {
                best = distance2;
                velocity = sample.xy;
            }
        }
    }
    return best < 1.0f;
}

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID, uint lane : SV_GroupIndex)
{
    uint2 p = tid.xy;
    ByteAddressBuffer frame = ResourceDescriptorHeap[data[2].w];
    uint bytes;
    frame.GetDimensions(bytes);
    if (bytes < 192u) return;
    uint4 resources = frame.Load4(144u);
    uint4 stamps = frame.Load4(160u);
    uint observed;
    uint flags = check_history(resources, stamps, observed);
    if (all(p < 8u)) save_status(lane, resources, stamps, frame.Load2(176u), observed, flags);
    save_history(p);

    RWTexture2D<float4> cache = ResourceDescriptorHeap[data[2].y];
    uint2 size;
    cache.GetDimensions(size.x, size.y);
    if (any(p >= size)) return;
    uint4 params = frame.Load4(0u);
    float2 scale = asfloat(params.yz);
    bool scaleOK = all(isfinite(scale)) && all(abs(scale) > 1e-10f);
    Texture2D<float2> motion = ResourceDescriptorHeap[data[1].x];
    uint2 dims;
    motion.GetDimensions(dims.x, dims.y);
    float2 flow = 2.0f;
    if (scaleOK && all(p < dims)) flow = motion.Load(int3(p, 0)) * scale;
    bool flowOK = valid_flow(flow);

    float z = 0.0f;
    if (params.w != ABSENT)
    {
        Texture2D<float> rawZ = ResourceDescriptorHeap[params.w];
        rawZ.GetDimensions(dims.x, dims.y);
        if (all(p < dims)) z = rawZ.Load(int3(p, 0));
    }
    bool depthOK = isfinite(z) && z > 0.0f && z <= 1.0f;
    cache[p] = float4(flowOK ? flow : float2(2.0f, 2.0f),
                      depthOK ? float2(z, 1.0f - z) : float2(-1.0f, -1.0f));

    RWTexture2D<float2> composed = ResourceDescriptorHeap[params.x];
    composed.GetDimensions(dims.x, dims.y);
    if (any(p >= dims)) return;
    float2 uv = (float2(p) + 0.5f) / float2(size);
    float3 clip = float3(uv * float2(2.0f, -2.0f) + float2(-1.0f, 1.0f), z);
    float4 last = transform_clip(clip, frame, 16u);
    float4 same = transform_clip(clip, frame, 80u);

    // The same-eye projection remains valid when an intervening object
    // covers the surface in the opposite eye. Never clamp onto that object.
    // For a non-projectable point use an offscreen UV so the title rejects it.
    float2 result = 0.0f;
    if (depthOK) result = projects(same) ? camera_uv(same) - uv : float2(2.0f, 2.0f);
    if ((flags & (STAMP_OK | PRIOR_OK)) == (STAMP_OK | PRIOR_OK) && flowOK &&
        (!depthOK || (projects(last) && projects(same))))
    {
        float2 back;
        float expected = depthOK ? last.z / last.w : 0.0f;
        if (previous_flow(size, uv + flow, depthOK, expected, back))
            result = flow + back;
    }
    // The native shader applies the current scale after loading T0[66].
    // Never saturate an offscreen result to an in-bounds coordinate.
    float2 native = scaleOK ? result / scale : float2(0.0f, 0.0f);
    composed[p] = clamp(native, -65504.0f, 65504.0f);
}
