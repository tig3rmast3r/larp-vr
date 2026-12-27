// OFXR Bridge, frame_synthesis.hlsl (5f4b6582), NVIDIA Hybrid pixel shader.
// See README.md and OFXR-LGPL-3.0.txt for source, contributors and license.
// The host supplies same-eye motion in a full render-sized texture. Its
// sampling phase is in GameMotionRect.xy, separate from the displacement.
// Clamp to the texture's integer extent to keep edge texels at any phase.

Texture2DArray<float4> PreviousFrame : register(t0);
Texture2DArray<float4> CurrentFrame : register(t1);
Texture2D<int2> BackwardFlow : register(t2);
Texture2D<uint> FlowAuxiliary : register(t3);
Texture2D<int2> ForwardFlow : register(t4);
Texture2D<uint> ForwardAuxiliary : register(t5);
Texture2DArray<float2> GameMotionVectors : register(t6);
// The 0.2 Hybrid path filtered source colour in hardware. Keep manual
// interpolation for the other reconstruction paths' existing pixel contract.
SamplerState HybridLinearClamp : register(s0);
static bool hybrid_layout = false;
static float2 hybrid_inv_prev_size = float2(1.0, 1.0);
static float2 hybrid_inv_curr_size = float2(1.0, 1.0);

void init_hybrid_current_size() {
    uint cw, ch, cl;
    CurrentFrame.GetDimensions(cw, ch, cl);
    hybrid_inv_curr_size = 1.0 / max(float2(cw, ch), float2(1.0, 1.0));
}

void init_hybrid_frame_sizes() {
    uint pw, ph, pl;
    PreviousFrame.GetDimensions(pw, ph, pl);
    hybrid_inv_prev_size = 1.0 / max(float2(pw, ph), float2(1.0, 1.0));
    init_hybrid_current_size();
}
// FidelityFX Hybrid uses the 0.2 extra-surface budget; other entries keep two.
#ifndef XRFG_HYBRID_MAX_SURFACE_SOLVES
#define XRFG_HYBRID_MAX_SURFACE_SOLVES 2
#endif
// FidelityFX Hybrid uses the 0.2.14.3 agreement threshold (62/255) so DLSS/TAA
// resampling noise does not send large panning regions into the second
// optical-flow synthesis pass; other Hybrid entries keep 0.02.
#ifdef XRFG_HYBRID_RELAXED_AGREE
static const float kHybridAgreeThreshold = 62.0 / 255.0;
#else
static const float kHybridAgreeThreshold = 0.02;
#endif
Texture2DArray<float4> SceneOnlyFrame : register(t7);
// Hybrid's depth search (0.2 V505, V555): the game's depth beside its
// vectors, at their resolution, and the midpoint splat BuildDepthSplat
// writes, this eye's slices, one per synthetic output.
Texture2DArray<float> GameDepth : register(t8);
Texture2DArray<uint> DepthSplat : register(t9);
// Where this eye's depth is in its texture, four floats: x, y, width, height,
// followed by optional eye-tracked foveated inset geometry (bytes 16..95).
ByteAddressBuffer GameDepthRegion : register(t11);
Texture2DArray<float2> InsetMotionVectors : register(t12);
Texture2DArray<float> InsetDepth : register(t13);
// Precomputed 1-bit per-texel silhouette-graze mask (1 = within 1 guide depth
// texel of a nearer moving silhouette in Frame B; slice 0 = base, slice 1 = inset).
Texture2DArray<uint> GrazeMask : register(t14);
// Hybrid's HUD fix (0.2 V559, V573): the still mask BuildStillMask writes, at
// half the output's resolution over the whole image, four slices per image
// slice: 4s the texels whose edge has stayed in place for enough pairs in a
// row (a head-locked HUD's strokes and panel borders), 4s + 1 those grown by a
// texel, 4s + 2 and 4s + 3 the texel's ages in pairs, kept from pair to pair
// (two, read from one and written to the other by the pair's parity, since a
// cockpit stroke's age is read where the stroke was in A, another texel's).
// The composition keeps a masked pixel still and refuses a warped sample that
// lands on the mask, which would paint a copy of the HUD beside its place.
Texture2DArray<uint> StillMask : register(t10);

struct CameraMapping {
    float4 TargetToSourceRotation;
    float4 SourceTangents;
    float4 TargetTangents;
    float4 SourceRect;
    float4 TargetRect;
};

cbuffer SynthesisParameters : register(b0) {
    uint Width;
    uint Height;
    uint ArraySize;
    uint PackedWidth;
    uint PackedHeight;
    uint PackedEyeStride;
    uint FlowWidth;
    uint FlowHeight;
    uint FlowBlockSize;
    uint ViewIndex;
    uint UseGameMotion;
    uint GameMotionPadding;
    float4 GameMotionRect;
    float2 GameMotionScale;
    float2 GameMotionJitterDelta;
    CameraMapping PreviousMappings[2];
    uint Slice;
    // Bit 0 is the repeated-capture flag; bit 1 encodes sRGB flow input.
    // Bits 8-23 carry the synthetic's
    // position between the two captures in 1/65535ths - 0 at the previous
    // capture, 1 at the current. They share a slot because the root signature
    // is full: 62 constants plus two descriptor tables is the whole 64-DWORD
    // budget, leaving no room for a 63rd.
    uint SynthesisFlags;
};

uint repeated_capture_flag() {
    return SynthesisFlags & 1u;
}

// An unset field decodes to 0.5, which is the fixed midpoint this shader
// used before the layer began deriving it.
float synthesis_fraction() {
    uint packed = (SynthesisFlags >> 8) & 0xffffu;
    return packed == 0u ? 0.5 : float(packed) / 65535.0;
}

float3 rotate_by_quaternion(float4 quaternion, float3 input_vector) {
    return input_vector + 2.0 * cross(
        quaternion.xyz,
        cross(quaternion.xyz, input_vector) + quaternion.w * input_vector);
}

struct MappedCoordinate {
    float2 coordinate;
    float valid;
    float padding;
};

MappedCoordinate map_target_to_source(
    float2 target_coordinate,
    CameraMapping mapping) {
    MappedCoordinate output;
    output.coordinate = float2(0.0, 0.0);
    output.valid = 0.0;
    output.padding = 0.0;
    float2 target_minimum = mapping.TargetRect.xy;
    float2 target_extent = mapping.TargetRect.zw;
    float2 target_maximum = target_minimum + target_extent - 1.0;
    bool target_inside =
        target_coordinate.x >= target_minimum.x &&
        target_coordinate.y >= target_minimum.y &&
        target_coordinate.x <= target_maximum.x &&
        target_coordinate.y <= target_maximum.y;

    float2 target_uv =
        (target_coordinate - target_minimum + 0.5) / target_extent;
    float2 target_tangent = float2(
        lerp(mapping.TargetTangents.x, mapping.TargetTangents.y, target_uv.x),
        lerp(mapping.TargetTangents.z, mapping.TargetTangents.w, target_uv.y));
    float3 target_ray = float3(target_tangent, -1.0);
    float3 source_ray = rotate_by_quaternion(
        mapping.TargetToSourceRotation,
        target_ray);
    bool source_in_front = source_ray.z < -1.0e-5;
    float inverse_depth = 1.0 / max(-source_ray.z, 1.0e-5);
    float2 source_tangent = source_ray.xy * inverse_depth;
    float source_width = mapping.SourceTangents.y - mapping.SourceTangents.x;
    float source_height = mapping.SourceTangents.w - mapping.SourceTangents.z;
    bool valid_fov = source_width > 1.0e-7 && abs(source_height) > 1.0e-7;
    source_width = max(source_width, 1.0e-7);
    source_height = source_height < 0.0
                        ? min(source_height, -1.0e-7)
                        : max(source_height, 1.0e-7);
    float2 source_uv = float2(
        (source_tangent.x - mapping.SourceTangents.x) / source_width,
        (source_tangent.y - mapping.SourceTangents.z) / source_height);
    float2 source_minimum = mapping.SourceRect.xy;
    float2 source_extent = mapping.SourceRect.zw;
    float2 source_maximum = source_minimum + source_extent;
    output.coordinate = source_minimum + source_uv * source_extent - 0.5;
    output.valid = target_inside && source_in_front && valid_fov &&
        output.coordinate.x >= source_minimum.x - 0.5 &&
        output.coordinate.y >= source_minimum.y - 0.5 &&
        output.coordinate.x <= source_maximum.x - 0.5 &&
        output.coordinate.y <= source_maximum.y - 0.5
            ? 1.0
            : 0.0;
    return output;
}

MappedCoordinate map_source_to_target(
    float2 source_coordinate,
    CameraMapping mapping) {
    MappedCoordinate output;
    output.coordinate = float2(0.0, 0.0);
    output.valid = 0.0;
    output.padding = 0.0;
    float2 source_minimum = mapping.SourceRect.xy;
    float2 source_extent = mapping.SourceRect.zw;
    float2 source_maximum = source_minimum + source_extent - 1.0;
    bool source_inside =
        source_coordinate.x >= source_minimum.x &&
        source_coordinate.y >= source_minimum.y &&
        source_coordinate.x <= source_maximum.x &&
        source_coordinate.y <= source_maximum.y;

    float2 source_uv =
        (source_coordinate - source_minimum + 0.5) / source_extent;
    float2 source_tangent = float2(
        lerp(mapping.SourceTangents.x, mapping.SourceTangents.y, source_uv.x),
        lerp(mapping.SourceTangents.z, mapping.SourceTangents.w, source_uv.y));
    float3 source_ray = float3(source_tangent, -1.0);
    float4 source_to_target_rotation = float4(
        -mapping.TargetToSourceRotation.xyz,
        mapping.TargetToSourceRotation.w);
    float3 target_ray = rotate_by_quaternion(
        source_to_target_rotation,
        source_ray);
    bool target_in_front = target_ray.z < -1.0e-5;
    float inverse_depth = 1.0 / max(-target_ray.z, 1.0e-5);
    float2 target_tangent = target_ray.xy * inverse_depth;
    float target_width = mapping.TargetTangents.y - mapping.TargetTangents.x;
    float target_height = mapping.TargetTangents.w - mapping.TargetTangents.z;
    bool valid_fov = target_width > 1.0e-7 && abs(target_height) > 1.0e-7;
    target_width = max(target_width, 1.0e-7);
    target_height = target_height < 0.0
                        ? min(target_height, -1.0e-7)
                        : max(target_height, 1.0e-7);
    float2 target_uv = float2(
        (target_tangent.x - mapping.TargetTangents.x) / target_width,
        (target_tangent.y - mapping.TargetTangents.z) / target_height);
    float2 target_minimum = mapping.TargetRect.xy;
    float2 target_extent = mapping.TargetRect.zw;
    float2 target_maximum = target_minimum + target_extent;
    output.coordinate = target_minimum + target_uv * target_extent - 0.5;
    output.valid = source_inside && target_in_front && valid_fov &&
        output.coordinate.x >= target_minimum.x - 0.5 &&
        output.coordinate.y >= target_minimum.y - 0.5 &&
        output.coordinate.x <= target_maximum.x - 0.5 &&
        output.coordinate.y <= target_maximum.y - 0.5
            ? 1.0
            : 0.0;
    return output;
}

// Same projection as map_source_to_target, but keeps valid=1 when the mapped
// Frame-A coordinate lies outside the viewport rectangle (e.g. a fast stick
// turn where Frame B reveals scenery that was off-screen in Frame A). The
// caller checks sample_previous_target().valid / sample_current_target().valid
// to decide between two-endpoint blending and single-endpoint border warping.
MappedCoordinate map_source_to_target_unbounded(
    float2 source_coordinate,
    CameraMapping mapping) {
    MappedCoordinate output;
    output.coordinate = float2(0.0, 0.0);
    output.valid = 0.0;
    output.padding = 0.0;
    float2 source_minimum = mapping.SourceRect.xy;
    float2 source_extent = mapping.SourceRect.zw;
    float2 source_uv =
        (source_coordinate - source_minimum + 0.5) / source_extent;
    float2 source_tangent = float2(
        lerp(mapping.SourceTangents.x, mapping.SourceTangents.y, source_uv.x),
        lerp(mapping.SourceTangents.z, mapping.SourceTangents.w, source_uv.y));
    float3 source_ray = float3(source_tangent, -1.0);
    float4 source_to_target_rotation = float4(
        -mapping.TargetToSourceRotation.xyz,
        mapping.TargetToSourceRotation.w);
    float3 target_ray = rotate_by_quaternion(
        source_to_target_rotation,
        source_ray);
    bool target_in_front = target_ray.z < -1.0e-5;
    float inverse_depth = 1.0 / max(-target_ray.z, 1.0e-5);
    float2 target_tangent = target_ray.xy * inverse_depth;
    float target_width = mapping.TargetTangents.y - mapping.TargetTangents.x;
    float target_height = mapping.TargetTangents.w - mapping.TargetTangents.z;
    bool valid_fov = target_width > 1.0e-7 && abs(target_height) > 1.0e-7;
    target_width = max(target_width, 1.0e-7);
    target_height = target_height < 0.0
                        ? min(target_height, -1.0e-7)
                        : max(target_height, 1.0e-7);
    float2 target_uv = float2(
        (target_tangent.x - mapping.TargetTangents.x) / target_width,
        (target_tangent.y - mapping.TargetTangents.z) / target_height);
    float2 target_minimum = mapping.TargetRect.xy;
    float2 target_extent = mapping.TargetRect.zw;
    output.coordinate = target_minimum + target_uv * target_extent - 0.5;
    output.valid = target_in_front && valid_fov ? 1.0 : 0.0;
    return output;
}

float4 bilinear_previous_source(float2 coordinate, uint slice) {
    float2 bounded = clamp(
        coordinate,
        float2(0.0, 0.0),
        float2(float(Width - 1), float(Height - 1)));
    if (hybrid_layout) {
        return PreviousFrame.SampleLevel(HybridLinearClamp,
            float3((bounded + 0.5) * hybrid_inv_prev_size, float(slice)), 0.0);
    }
    int2 top_left = int2(floor(bounded));
    int2 bottom_right = min(
        top_left + int2(1, 1),
        int2(int(Width) - 1, int(Height) - 1));
    float2 fraction = bounded - float2(top_left);
    float4 top = lerp(
        PreviousFrame.Load(int4(top_left, int(slice), 0)),
        PreviousFrame.Load(int4(bottom_right.x, top_left.y, int(slice), 0)),
        fraction.x);
    float4 bottom = lerp(
        PreviousFrame.Load(int4(top_left.x, bottom_right.y, int(slice), 0)),
        PreviousFrame.Load(int4(bottom_right, int(slice), 0)),
        fraction.x);
    return lerp(top, bottom, fraction.y);
}

float4 bilinear_previous_source_extent(
    float2 coordinate,
    uint slice,
    uint2 extent) {
    extent = max(extent, uint2(1U, 1U));
    float2 bounded = clamp(
        coordinate,
        float2(0.0, 0.0),
        float2(extent - 1U));
    if (hybrid_layout) {
        return PreviousFrame.SampleLevel(HybridLinearClamp,
            float3((bounded + 0.5) * hybrid_inv_prev_size, float(slice)), 0.0);
    }
    int2 top_left = int2(floor(bounded));
    int2 bottom_right = min(
        top_left + int2(1, 1),
        int2(extent) - int2(1, 1));
    float2 fraction = bounded - float2(top_left);
    float4 top = lerp(
        PreviousFrame.Load(int4(top_left, int(slice), 0)),
        PreviousFrame.Load(int4(bottom_right.x, top_left.y, int(slice), 0)),
        fraction.x);
    float4 bottom = lerp(
        PreviousFrame.Load(int4(top_left.x, bottom_right.y, int(slice), 0)),
        PreviousFrame.Load(int4(bottom_right, int(slice), 0)),
        fraction.x);
    return lerp(top, bottom, fraction.y);
}

float4 bilinear_current_source(float2 coordinate, uint slice) {
    float2 bounded = clamp(
        coordinate,
        float2(0.0, 0.0),
        float2(float(Width - 1), float(Height - 1)));
    if (hybrid_layout) {
        return CurrentFrame.SampleLevel(HybridLinearClamp,
            float3((bounded + 0.5) * hybrid_inv_curr_size, float(slice)), 0.0);
    }
    int2 top_left = int2(floor(bounded));
    int2 bottom_right = min(
        top_left + int2(1, 1),
        int2(int(Width) - 1, int(Height) - 1));
    float2 fraction = bounded - float2(top_left);
    float4 top = lerp(
        CurrentFrame.Load(int4(top_left, int(slice), 0)),
        CurrentFrame.Load(int4(bottom_right.x, top_left.y, int(slice), 0)),
        fraction.x);
    float4 bottom = lerp(
        CurrentFrame.Load(int4(top_left.x, bottom_right.y, int(slice), 0)),
        CurrentFrame.Load(int4(bottom_right, int(slice), 0)),
        fraction.x);
    return lerp(top, bottom, fraction.y);
}

// The ratio the flow input was packed at, relative to the source image.
// One when the input is full resolution. Derived from the width alone and
// applied to both axes: the scale is uniform, and the packed height carries
// the stacked eyes on the FidelityFX path, so a height ratio would not
// describe it.
float2 flow_input_scale() {
    float ratio = min(
        1.0,
        float(PackedWidth) / max(float(Width), 1.0));
    return float2(ratio, ratio);
}

float2 flow_input_coordinate(float2 full_resolution_coordinate) {
    return (full_resolution_coordinate + 0.5) *
        flow_input_scale() - 0.5;
}

struct CameraSample {
    float4 color;
    float valid;
    float3 padding;
};

// 0.2 V559: the previous frame at one of its own image pixels, with no pose
// mapping: where a head-locked HUD is, whatever the head did between the
// frames. The world moves across the image on a head turn; the HUD does not.
CameraSample sample_previous_image(
    float2 image_coordinate,
    uint slice,
    uint view_index) {
    CameraSample output;
    output.color = float4(0.0, 0.0, 0.0, 1.0);
    output.valid = 0.0;
    output.padding = float3(0.0, 0.0, 0.0);
    float2 source_minimum = PreviousMappings[view_index].SourceRect.xy;
    float2 source_maximum = source_minimum + PreviousMappings[view_index].SourceRect.zw;
    bool valid = image_coordinate.x >= source_minimum.x - 0.5 &&
        image_coordinate.y >= source_minimum.y - 0.5 &&
        image_coordinate.x <= source_maximum.x - 0.5 &&
        image_coordinate.y <= source_maximum.y - 0.5;
    if (valid) {
        output.color = bilinear_previous_source(image_coordinate, slice);
        output.valid = 1.0;
    }
    return output;
}

CameraSample sample_previous_target(
    float2 target_coordinate,
    uint slice,
    uint view_index) {
    CameraSample output;
    output.color = float4(0.0, 0.0, 0.0, 1.0);
    output.valid = 0.0;
    output.padding = float3(0.0, 0.0, 0.0);
    MappedCoordinate mapped = map_target_to_source(
        target_coordinate,
        PreviousMappings[view_index]);
    if (mapped.valid > 0.5) {
        output.color = bilinear_previous_source(mapped.coordinate, slice);
        output.valid = 1.0;
    }
    return output;
}

CameraSample sample_previous_target_extent(
    float2 target_coordinate,
    uint slice,
    uint view_index,
    uint2 source_extent) {
    CameraSample output;
    output.color = float4(0.0, 0.0, 0.0, 1.0);
    output.valid = 0.0;
    output.padding = float3(0.0, 0.0, 0.0);
    MappedCoordinate mapped = map_target_to_source(
        target_coordinate,
        PreviousMappings[view_index]);
    if (mapped.valid > 0.5) {
        output.color = bilinear_previous_source_extent(
            mapped.coordinate, slice, source_extent);
        output.valid = 1.0;
    }
    return output;
}

CameraSample sample_current_target(
    float2 target_coordinate,
    uint slice,
    uint view_index) {
    CameraSample output;
    output.color = float4(0.0, 0.0, 0.0, 1.0);
    output.valid = 0.0;
    output.padding = float3(0.0, 0.0, 0.0);
    float2 target_minimum = PreviousMappings[view_index].TargetRect.xy;
    float2 target_maximum = target_minimum +
        PreviousMappings[view_index].TargetRect.zw;
    bool valid = target_coordinate.x >= target_minimum.x - 0.5 &&
                 target_coordinate.y >= target_minimum.y - 0.5 &&
                 target_coordinate.x <= target_maximum.x - 0.5 &&
                 target_coordinate.y <= target_maximum.y - 0.5;
    if (valid) {
        output.color = bilinear_current_source(target_coordinate, slice);
        output.valid = 1.0;
    }
    return output;
}

// Bit 4: the synthetic is shown from a camera of its own, C - the head's pose
// at the instant it is shown, which the layer submits it with - rather than
// from B's. The runtime then has nothing to turn back, where B's pose left it
// turning the synthetic back by the head's motion over the periods between,
// with no pixels for the trailing edge. C has B's field of view and
// rectangle, so the turn from C into B is a pure rotation; it rides in the
// other view's mapping, which a view's composition never reads otherwise.
bool synthetic_camera() {
    return (SynthesisFlags & 16u) != 0u;
}

float4 multiply_quaternions(float4 left, float4 right) {
    return float4(
        left.w * right.xyz + right.w * left.xyz + cross(left.xyz, right.xyz),
        left.w * right.w - dot(left.xyz, right.xyz));
}

// C's mapping into B: B's projection on both sides, turned by the rotation.
CameraMapping synthetic_to_current_mapping() {
    CameraMapping own = PreviousMappings[ViewIndex];
    CameraMapping mapping = own;
    mapping.TargetToSourceRotation = PreviousMappings[1 - ViewIndex].TargetToSourceRotation;
    mapping.SourceTangents = own.TargetTangents;
    mapping.SourceRect = own.TargetRect;
    return mapping;
}

// What an output pixel shows. Without a synthetic camera, the synthesis at
// that pixel of B. With one, the synthesis at the point of B the pixel's ray
// meets - every composition below is evaluated at a continuous point already,
// so the turn costs no second resample. A ray that leaves B's view takes A's
// colour where A saw it: the far side of a turn, whose content B has already
// turned away from. Where neither saw it, B's nearest edge is evaluated, so
// no pixel is left without content.
struct OutputSource {
    float2 current;
    float4 previous;
    bool from_previous;
};

OutputSource output_source(float2 pixel) {
    OutputSource output;
    output.current = pixel;
    output.previous = float4(0.0, 0.0, 0.0, 1.0);
    output.from_previous = false;
    if (synthetic_camera()) {
        CameraMapping to_current = synthetic_to_current_mapping();
        MappedCoordinate current = map_target_to_source(pixel, to_current);
        float4 rect = PreviousMappings[ViewIndex].TargetRect;
        output.current = clamp(current.coordinate, rect.xy, rect.xy + rect.zw - 1.0);
        if (current.valid < 0.5) {
            // C into A is C into B, then B into A.
            CameraMapping to_previous = PreviousMappings[ViewIndex];
            to_previous.TargetToSourceRotation = multiply_quaternions(
                to_previous.TargetToSourceRotation, to_current.TargetToSourceRotation);
            MappedCoordinate previous = map_target_to_source(pixel, to_previous);
            if (previous.valid >= 0.5) {
                output.previous = bilinear_previous_source(previous.coordinate, Slice);
                output.from_previous = true;
            }
        }
    }
    return output;
}

// Where a point of B lies in the synthetic's camera, for the mesh warps,
// which move their grid in B and draw it in C.
float2 current_to_output(float2 coordinate) {
    return synthetic_camera()
        ? map_source_to_target(coordinate, synthetic_to_current_mapping()).coordinate
        : coordinate;
}

float2 load_backward_flow_clamped(
    int2 coordinate,
    int2 minimum,
    int2 maximum) {
    return float2(BackwardFlow.Load(int3(clamp(coordinate, minimum, maximum), 0)));
}

float2 load_forward_flow_clamped(
    int2 coordinate,
    int2 minimum,
    int2 maximum) {
    return float2(ForwardFlow.Load(int3(clamp(coordinate, minimum, maximum), 0)));
}

struct FlowGridBounds {
    int2 minimum;
    int2 maximum;
};

FlowGridBounds flow_grid_bounds(
    float4 image_rect,
    uint slice) {
    uint2 image_minimum = uint2(image_rect.xy);
    uint2 image_maximum = image_minimum + uint2(image_rect.zw) - 1U;
    // Always applied: the scale is one when the input is full resolution,
    // so this is the identity on an unscaled path.
    {
        float2 input_scale = flow_input_scale();
        uint2 scaled_minimum = uint2(floor(
            float2(image_minimum) * input_scale));
        uint2 scaled_end = uint2(ceil(
            float2(image_maximum + 1U) * input_scale));
        image_minimum = scaled_minimum;
        image_maximum = max(scaled_minimum, scaled_end - 1U);
    }
    FlowGridBounds bounds;
    bounds.minimum = int2(
        int(image_minimum.x / FlowBlockSize),
        int((slice * PackedEyeStride + image_minimum.y) / FlowBlockSize));
    bounds.maximum = int2(
        int(image_maximum.x / FlowBlockSize),
        int((slice * PackedEyeStride + image_maximum.y) / FlowBlockSize));
    bounds.maximum = min(
        bounds.maximum,
        int2(int(FlowWidth) - 1, int(FlowHeight) - 1));
    return bounds;
}

float2 flow_for_pixel(
    float2 pixel,
    uint slice,
    uint view_index,
    float value_scale,
    bool use_nvidia_input_scale) {
    // The stride is zero where the backend packs eyes separately, so this
    // is the scaled coordinate on that path and the scaled coordinate plus
    // the eye offset on the stacked one.
    float2 scaled = flow_input_coordinate(pixel);
    float2 packed_coordinate = float2(
        scaled.x,
        scaled.y + float(slice * PackedEyeStride));
    float2 flow_coordinate =
        (packed_coordinate + 0.5) / float(FlowBlockSize) - 0.5;
    FlowGridBounds bounds = flow_grid_bounds(
        PreviousMappings[view_index].TargetRect,
        slice);
    float2 bounded = clamp(
        flow_coordinate,
        float2(bounds.minimum),
        float2(bounds.maximum));
    int2 top_left = int2(floor(bounded));
    int2 bottom_right = min(top_left + int2(1, 1), bounds.maximum);
    float2 fraction = bounded - float2(top_left);
    float2 top = lerp(
        load_backward_flow_clamped(
            top_left,
            bounds.minimum,
            bounds.maximum),
        load_backward_flow_clamped(
            int2(bottom_right.x, top_left.y),
            bounds.minimum,
            bounds.maximum),
        fraction.x);
    float2 bottom = lerp(
        load_backward_flow_clamped(
            int2(top_left.x, bottom_right.y),
            bounds.minimum,
            bounds.maximum),
        load_backward_flow_clamped(
            bottom_right,
            bounds.minimum,
            bounds.maximum),
        fraction.x);
    float2 result = lerp(top, bottom, fraction.y) * value_scale;
    // Flow measured on a reduced input has proportionally smaller vectors.
    result /= max(flow_input_scale(), float2(1.0e-6, 1.0e-6));
    float magnitude = length(result);
    return magnitude > 2048.0 ? result * (2048.0 / magnitude) : result;
}

float2 forward_flow_for_pixel(
    float2 pixel,
    uint slice,
    uint view_index,
    float value_scale,
    // True where the previous input was warped into the current camera in
    // the pack: its pixels then lie in the target rectangle, not the source.
    bool warped_previous) {
    float2 input_scale = flow_input_scale();
    float2 packed_coordinate = flow_input_coordinate(pixel);
    float2 flow_coordinate =
        (packed_coordinate + 0.5) / float(FlowBlockSize) - 0.5;
    FlowGridBounds bounds = flow_grid_bounds(
        warped_previous
            ? PreviousMappings[view_index].TargetRect
            : PreviousMappings[view_index].SourceRect,
        slice);
    float2 bounded = clamp(
        flow_coordinate,
        float2(bounds.minimum),
        float2(bounds.maximum));
    int2 top_left = int2(floor(bounded));
    int2 bottom_right = min(top_left + int2(1, 1), bounds.maximum);
    float2 fraction = bounded - float2(top_left);
    float2 top = lerp(
        load_forward_flow_clamped(
            top_left,
            bounds.minimum,
            bounds.maximum),
        load_forward_flow_clamped(
            int2(bottom_right.x, top_left.y),
            bounds.minimum,
            bounds.maximum),
        fraction.x);
    float2 bottom = lerp(
        load_forward_flow_clamped(
            int2(top_left.x, bottom_right.y),
            bounds.minimum,
            bounds.maximum),
        load_forward_flow_clamped(
            bottom_right,
            bounds.minimum,
            bounds.maximum),
        fraction.x);
    float2 result = lerp(top, bottom, fraction.y) * value_scale /
        max(input_scale, float2(1.0e-6, 1.0e-6));
    float magnitude = length(result);
    return magnitude > 2048.0 ? result * (2048.0 / magnitude) : result;
}

// The hybrid composition runs both the game-motion and the optical-flow
// branches, so the flow keeps its constants and the DLSS output rectangle
// travels 16 bits a value in UseGameMotion (x, y) and GameMotionPadding
// (width, height).
// How far the last synthesize_midpoint's two samples disagreed: what the
// hybrid composition chooses by.
static float last_disagreement = 1.0;

// The DLSS output rectangle associated with this eye stream. In the
// game-motion branch the otherwise-unused optical-flow constants carry it.
float4 game_motion_output_rect() {
    if (hybrid_layout) {
        // Bits 15 and 31 are the depth flags (game_depth_available).
        return float4(float(UseGameMotion & 0xffffU), float(UseGameMotion >> 16),
                      float(GameMotionPadding & 0x7fffU), float((GameMotionPadding >> 16) & 0x7fffU));
    }
    return float4(float(FlowWidth), float(FlowHeight), float(FlowBlockSize),
                  float(GameMotionPadding));
}

// Optional eye-tracked foveated inset guide (e.g. MSFS 2024 Quad Views):
// SynthesisFlags bit 30 signals t12/t13 and t11 bytes 16..95 are populated;
// bit 31 signals DepthSplat (t9) carries an inset slice bank in its upper half (PS)
// or selects the inset slice bank during ClearDepthSplat/BuildDepthSplat (CS).
#ifdef XRFG_HYBRID_NO_FOVEATED_INSET
bool foveated_inset_available() { return false; }
bool depth_splat_inset_available() { return false; }
#else
bool foveated_inset_available() { return hybrid_layout && (SynthesisFlags & (1u << 30u)) != 0u; }
bool depth_splat_inset_available() { return (SynthesisFlags & (1u << 31u)) != 0u; }
#endif
bool depth_splat_inset_pass() { return (SynthesisFlags & (1u << 31u)) != 0u; }

float4 inset_output_rect() { return asfloat(GameDepthRegion.Load4(16)); }
float4 inset_motion_rect() { return asfloat(GameDepthRegion.Load4(32)); }
float4 inset_depth_rect() { return asfloat(GameDepthRegion.Load4(48)); }
float4 inset_scale_offset() { return asfloat(GameDepthRegion.Load4(64)); }
float4 inset_extra() { return asfloat(GameDepthRegion.Load4(80)); }
uint inset_flags() { return GameDepthRegion.Load(88); }
bool foveated_inset_only() { return foveated_inset_available() && (inset_flags() & 8u) != 0u; }

bool pixel_in_rect(float2 pixel, float4 rect, out float2 uv) {
    uv = (pixel - rect.xy + 0.5) / max(rect.zw, float2(1.0, 1.0));
    return rect.z > 0.0 && rect.w > 0.0 && uv.x >= 0.0 && uv.x < 1.0 && uv.y >= 0.0 && uv.y < 1.0;
}

float2 inset_depth_splat_extent() { return min(inset_depth_rect().zw, inset_motion_rect().zw); }

float2 inset_motion_for_uv(float2 iuv, out bool valid) {
    float4 mr = inset_motion_rect();
    float2 coordinate = mr.xy + iuv * mr.zw - 0.5;
    float2 maximum = mr.xy + mr.zw - 1.0;
    float2 bounded = clamp(coordinate, mr.xy, maximum);
    int2 top_left = int2(floor(bounded));
    int2 bottom_right = min(top_left + int2(1, 1), int2(maximum));
    float2 fraction = bounded - float2(top_left);
    int2 nearest = int2(fraction.x < 0.5 ? top_left.x : bottom_right.x,
                        fraction.y < 0.5 ? top_left.y : bottom_right.y);
    float2 raw = InsetMotionVectors.Load(int4(nearest, 0, 0));
    valid = all(isfinite(raw));
    raw = valid ? raw : float2(0.0, 0.0);
    float4 so = inset_scale_offset();
    float2 ed = inset_extra().xy;
    float2 result = raw * so.xy + so.zw + iuv * ed;
    float magnitude = length(result);
    return magnitude > 2048.0 ? result * (2048.0 / magnitude) : result;
}

float2 game_motion_for_pixel(float2 pixel, uint slice, uint view_index) {
    float2 result = float2(0.0, 0.0);
    bool handled = false;
    [branch] if (foveated_inset_available()) {
        float2 iuv;
        if (pixel_in_rect(pixel, inset_output_rect(), iuv)) {
            bool valid;
            result = inset_motion_for_uv(iuv, valid);
            handled = true;
        }
    }
    if (!handled && !foveated_inset_only()) {
        float4 output_rect = game_motion_output_rect();
        float2 uv = (pixel - output_rect.xy + 0.5) /
            max(output_rect.zw, float2(1.0, 1.0));
        float2 coordinate = GameMotionRect.xy + uv * GameMotionRect.zw - 0.5;
        float2 minimum = float2(0, 0);
        float2 maximum = GameMotionRect.zw - 1.0;
        float2 bounded = clamp(coordinate, minimum, maximum);
        int2 top_left = int2(floor(bounded));
        int2 bottom_right = min(top_left + int2(1, 1), int2(maximum));
        float2 fraction = bounded - float2(top_left);
        // Each descriptor block owns one eye's independent mono DLSS resource.
        // Rotation produces a spatially varying field, so nearest-neighbour lookup
        // creates an avoidable endpoint error that uniform translation conceals.
        float2 top = lerp(
            GameMotionVectors.Load(int4(top_left, 0, 0)),
            GameMotionVectors.Load(int4(bottom_right.x, top_left.y, 0, 0)),
            fraction.x);
        float2 bottom = lerp(
            GameMotionVectors.Load(int4(top_left.x, bottom_right.y, 0, 0)),
            GameMotionVectors.Load(int4(bottom_right, 0, 0)),
            fraction.x);
        float2 raw = lerp(top, bottom, fraction.y);
        // 0.2 V503, Hybrid's built-in: DLSS vectors are at render resolution, and
        // across a motion edge the blend of a thin bar's vector and the
        // background's is a motion neither surface has: the solve never settles
        // on the bar and the depth search refuses it. The nearest vector instead;
        // the flow covers what that costs under rotation.
        if (hybrid_layout) {
#ifdef XRFG_HYBRID_SINGLE_MOTION_LOAD
            // Select the same nearest texel before reading it. Selecting between
            // four texture loads leaves extra load/selection instructions in the
            // compiled Hybrid solve, repeated for every endpoint iteration.
            int2 nearest = int2(fraction.x < 0.5 ? top_left.x : bottom_right.x,
                                fraction.y < 0.5 ? top_left.y : bottom_right.y);
            raw = GameMotionVectors.Load(int4(nearest, 0, 0));
#else
            raw = fraction.y < 0.5
                ? (fraction.x < 0.5 ? GameMotionVectors.Load(int4(top_left, 0, 0))
                                    : GameMotionVectors.Load(int4(bottom_right.x, top_left.y, 0, 0)))
                : (fraction.x < 0.5 ? GameMotionVectors.Load(int4(top_left.x, bottom_right.y, 0, 0))
                                    : GameMotionVectors.Load(int4(bottom_right, 0, 0)));
#endif
        }
        raw=hybrid_layout && !all(isfinite(raw))?float2(0,0):raw;
        result = raw * GameMotionScale + GameMotionJitterDelta;
        float magnitude = length(result);
        result = magnitude > 2048.0 ? result * (2048.0 / magnitude) : result;
    }
    return result;
}

#ifdef XRFG_HYBRID_SINGLE_MOTION_LOAD
// Single-load Hybrid motion fetch that also reports whether the raw texel was
// finite, avoiding a second identical GameMotionVectors.Load() per solve step.
float2 game_motion_for_pixel_checked(float2 pixel, uint slice, uint view_index, out bool valid) {
    float2 result = float2(0.0, 0.0);
    valid = true;
    bool handled = false;
    [branch] if (foveated_inset_available()) {
        float2 iuv;
        if (pixel_in_rect(pixel, inset_output_rect(), iuv)) {
            result = inset_motion_for_uv(iuv, valid);
            handled = true;
        }
    }
    if (!handled) {
        if (foveated_inset_only()) {
            valid = false;
        } else {
            float4 output_rect = game_motion_output_rect();
            float2 uv = (pixel - output_rect.xy + 0.5) /
                max(output_rect.zw, float2(1.0, 1.0));
            float2 coordinate = GameMotionRect.xy + uv * GameMotionRect.zw - 0.5;
            float2 minimum = float2(0, 0);
            float2 maximum = GameMotionRect.zw - 1.0;
            float2 bounded = clamp(coordinate, minimum, maximum);
            int2 top_left = int2(floor(bounded));
            int2 bottom_right = min(top_left + int2(1, 1), int2(maximum));
            float2 fraction = bounded - float2(top_left);
            int2 nearest = int2(fraction.x < 0.5 ? top_left.x : bottom_right.x,
                                fraction.y < 0.5 ? top_left.y : bottom_right.y);
            float2 raw = GameMotionVectors.Load(int4(nearest, 0, 0));
            valid = all(isfinite(raw));
            raw = valid ? raw : float2(0.0, 0.0);
            result = raw * GameMotionScale + GameMotionJitterDelta;
            float magnitude = length(result);
            result = magnitude > 2048.0 ? result * (2048.0 / magnitude) : result;
        }
    }
    return result;
}
#endif

// The game's vector at the guide texel under pixel, unfiltered: enough to tell
// surfaces apart.
float2 game_motion_texel(float2 pixel) {
    float2 result = float2(0.0, 0.0);
    bool handled = false;
    [branch] if (foveated_inset_available()) {
        float2 iuv;
        if (pixel_in_rect(pixel, inset_output_rect(), iuv)) {
            float4 mr = inset_motion_rect();
            float2 maximum = mr.xy + mr.zw - 1.0;
            int2 texel = int2(clamp(mr.xy + iuv * mr.zw, mr.xy, maximum));
            float2 raw = InsetMotionVectors.Load(int4(texel, 0, 0));
            raw = !all(isfinite(raw)) ? float2(0.0, 0.0) : raw;
            float4 so = inset_scale_offset();
            float2 ed = inset_extra().xy;
            result = raw * so.xy + so.zw + iuv * ed;
            handled = true;
        }
    }
    if (!handled && !foveated_inset_only()) {
        float4 output_rect = game_motion_output_rect();
        float2 uv = (pixel - output_rect.xy + 0.5) /
            max(output_rect.zw, float2(1.0, 1.0));
        float2 maximum = GameMotionRect.zw - 1.0;
        int2 texel = int2(clamp(GameMotionRect.xy + uv * GameMotionRect.zw,
            float2(0, 0), maximum));
        float2 raw=GameMotionVectors.Load(int4(texel,0,0));
        raw=hybrid_layout && !all(isfinite(raw))?float2(0,0):raw;
        result = raw * GameMotionScale;
    }
    return result;
}

bool hybrid_motion_invalid_at(float2 pixel) {
    bool invalid = false;
    bool handled = false;
    [branch] if (foveated_inset_available()) {
        float2 iuv;
        if (pixel_in_rect(pixel, inset_output_rect(), iuv)) {
            float4 mr = inset_motion_rect();
            int2 at = int2(clamp(mr.xy + iuv * mr.zw, mr.xy, mr.xy + mr.zw - 1.0));
            invalid = !all(isfinite(InsetMotionVectors.Load(int4(at, 0, 0))));
            handled = true;
        }
    }
    if (!handled) {
        if (foveated_inset_only()) {
            invalid = true;
        } else {
            float4 rect=game_motion_output_rect();
            float2 uv=(pixel-rect.xy+.5)/max(rect.zw,float2(1,1));
            int2 at = int2(clamp(GameMotionRect.xy + uv * GameMotionRect.zw,
                float2(0, 0), GameMotionRect.zw - 1.0));
            invalid = !all(isfinite(GameMotionVectors.Load(int4(at,0,0))));
        }
    }
    return invalid;
}

// ---- Hybrid's depth search, 0.2's (V505, V544, V555) at its built-in
// values. GameMotionPadding bit 15: the guide's depth is at t8; bit 31: it
// is inverted, larger nearer. SynthesisFlags bit 5: this eye's splat is at
// t9; bits 24-26: synthetic output count (1..5); bits 27-29: which synthetic
// output this draw or splat pass is.
bool game_depth_available() { return (GameMotionPadding & 0x8000u) != 0u; }
#ifdef XRFG_HYBRID_NO_DEPTH_SEARCH
bool depth_splat_available() { return false; }
#else
bool depth_splat_available() { return (SynthesisFlags & 32u) != 0u; }
#endif
uint depth_splat_outputs() { return (SynthesisFlags >> 24u) & 7u; }
uint depth_splat_output() { return (SynthesisFlags >> 27u) & 7u; }
// A surface is nearer than another by this factor, and its own samples in
// A and B must agree within this (0.2's Nearer and Depth agreement).
static const float kDepthNearerFactor = 1.5;
static const float kDepthAgreeLimit = 0.25;

// Native supplies depth and motion from the same render grid. The offset
// is the sampling phase (-jitter), not the lower bound of the texture.
float4 game_depth_region() { return GameMotionRect; }

// Foveated synthesis periphery check (bytes 96..115 of GameDepthRegion):
// [96..111] = normalized eye UV bounds (u0, v0, u1, v1) padded outside the crisp
// fovea; [112] = flags (bit 0 active, bit 1 elliptical). Keeps the single global
// optical flow field and game motion vectors intact while skipping expensive
// per-pixel depth-splat surface solves in peripheral 8x8 warps.
bool pixel_outside_fovea(float2 pixel) {
#ifdef XRFG_HYBRID_NO_FOVEATED_INSET
    return false;
#else
    bool outside = false;
    const uint fflags = GameDepthRegion.Load(112);
    if ((fflags & 1u) != 0u) {
        const float4 bounds = asfloat(GameDepthRegion.Load4(96));
        const float4 output_rect = game_motion_output_rect();
        const float2 uv = (pixel - output_rect.xy + 0.5) / max(output_rect.zw, float2(1.0, 1.0));
        const float2 center = 0.5 * (bounds.xy + bounds.zw);
        const float2 half_ext = max(0.5 * (bounds.zw - bounds.xy), float2(1.0e-4, 1.0e-4));
        const float2 norm = (uv - center) / half_ext;
        outside = ((fflags & 2u) != 0u) ? (dot(norm, norm) > 1.0) : (max(abs(norm.x), abs(norm.y)) > 1.0);
    }
    return outside;
#endif
}

bool uv_outside_fovea_padded(float2 uv, float extra_margin) {
    bool outside = false;
    const uint fflags = GameDepthRegion.Load(112);
    if ((fflags & 1u) != 0u) {
        const float4 bounds = asfloat(GameDepthRegion.Load4(96));
        outside = uv.x < (bounds.x - extra_margin) || uv.y < (bounds.y - extra_margin) ||
                  uv.x > (bounds.z + extra_margin) || uv.y > (bounds.w + extra_margin);
    }
    return outside;
}

// The splat's grid: the smaller of depth and the vectors. Past either's size
// it would add memory and nothing else.
float2 depth_splat_extent() { return min(game_depth_region().zw, GameMotionRect.zw); }

// The depth texel game_nearness reads for `pixel`.
int2 game_depth_texel(float2 pixel) {
    float4 output_rect = game_motion_output_rect();
    float2 uv = (pixel - output_rect.xy + 0.5) / max(output_rect.zw, float2(1.0, 1.0));
    float4 region = game_depth_region();
    return int2(clamp(region.xy + uv * region.zw, float2(0, 0), region.zw - 1.0));
}

// How near the surface B shows at `pixel` is, larger nearer. Only its order
// is used.
float game_nearness(float2 pixel) {
    float result = 0.0;
    bool handled = false;
    [branch] if (foveated_inset_available() && (inset_flags() & 2u) != 0u) {
        float2 iuv;
        if (pixel_in_rect(pixel, inset_output_rect(), iuv)) {
            float4 region = inset_depth_rect();
            float2 maximum = region.xy + region.zw - 1.0;
            int2 texel = int2(clamp(region.xy + iuv * region.zw, region.xy, maximum));
            float depth = InsetDepth.Load(int4(texel, 0, 0));
            result = (inset_flags() & 4u) != 0u ? depth : 1.0 - depth;
            handled = true;
        }
    }
    if (!handled && !foveated_inset_only()) {
        float depth = GameDepth.Load(int4(game_depth_texel(pixel), 0, 0));
        result = (GameMotionPadding & 0x80000000u) != 0u ? depth : 1.0 - depth;
    }
    return result;
}

bool nearer(float a, float b) { return a > b * kDepthNearerFactor + 1.0e-6; }

// The splat's texel for a coordinate of the image: its grid over the output
// rectangle, counted from its origin (0.2's coverage mask grid, V539, was the
// vectors').
int2 coverage_mask_texel(float2 coordinate) {
    float4 output_rect = game_motion_output_rect();
    float2 uv = (coordinate - output_rect.xy + 0.5) / max(output_rect.zw, float2(1.0, 1.0));
    float2 extent = depth_splat_extent();
    float2 limit = max(ceil(extent) - 1.0, float2(0.0, 0.0));
    return int2(clamp(floor(uv * extent), float2(0.0, 0.0), limit));
}

// A splat word: bits 24-31 how near by the game's depth, on a log scale - 8
// steps a doubling of distance over 32 doublings from the near plane (V544:
// as it comes, a building and the terrain behind it tied) - and bits 0-23
// the displacement in half pixels, 12 bits an axis from -1024 to +1024. The
// largest word wins a texel; 0 is an empty one.
float coverage_mask_depth_priority(float nearness) {
    return saturate(1.0 + log2(max(nearness, 2.3283064e-10)) / 32.0);
}

uint coverage_mask_word(float2 motion, float priority) {
    uint2 half_px = uint2(clamp(round(motion * 2.0) + 2048.0, 0.0, 4095.0));
    return (uint(saturate(priority) * 255.0) << 24) | (half_px.x << 12) | half_px.y;
}

float2 coverage_mask_motion(uint word) {
    return (float2(float((word >> 12) & 4095u), float(word & 4095u)) - 2048.0) / 2.0;
}

bool coordinate_inside_rect(float2 coordinate, float4 rect) {
    float2 minimum = rect.xy - 0.5;
    float2 maximum = rect.xy + rect.zw - 0.5;
    return coordinate.x >= minimum.x && coordinate.y >= minimum.y &&
        coordinate.x <= maximum.x && coordinate.y <= maximum.y;
}

float rgb_error(float4 a, float4 b) {
    float3 difference = abs(a.rgb - b.rgb);
    return max(difference.r, max(difference.g, difference.b));
}

// Perceptual (gamma-2.0) channel difference for linear-light SRVs so dark
// surfaces (arms, gloves, weapons, shadowed wood/stone) are compared on an
// sRGB-like scale instead of being compressed 5-10x in linear light.
float3 perceptual_rgb(float4 c) {
    return sqrt(max(c.rgb, 0.0));
}

float perceptual_diff(float3 a_p, float3 b_p) {
    float3 d = abs(a_p - b_p);
    return max(d.r, max(d.g, d.b));
}

float perceptual_error(float4 a, float4 b) {
    return perceptual_diff(perceptual_rgb(a), perceptual_rgb(b));
}

float2 axis_offset(uint dir, float2 step) {
    const float sx = (dir & 1u) != 0u ? -step.x : step.x;
    const float sy = (dir & 1u) != 0u ? -step.y : step.y;
    return dir < 2u ? float2(sx, 0.0) : float2(0.0, sy);
}

// Check whether `ref_p` stayed near `prev_base_coord` (already mapped into
// PreviousFrame image space) allowing micro-sway (+-3 px when disp_len > 16,
// +-9 px when disp_len > 24). Uses a single [loop] and one hardware linear
// fetch site instead of 8 unrolled XR camera projections per call site.
float refine_sway_stay_error(
    float2 prev_base_coord,
    float3 ref_p,
    float stay_p,
    float disp_len,
    float narrow_thresh,
    float early_stop,
    uint slice,
    uint view_index) {
    [branch] if (stay_p >= narrow_thresh && disp_len > 16.0) {
        const uint tap_count = disp_len > 24.0 ? 8u : 4u;
        [loop] for (uint s = 0u; s < tap_count; ++s) {
            if (s == 4u && stay_p < 0.06) {
                break;
            }
            const float radius = s < 4u ? 3.0 : 9.0;
            const float2 offset = axis_offset(s & 3u, float2(radius, radius));
            CameraSample sw = sample_previous_image(
                prev_base_coord + offset, slice, view_index);
            if (sw.valid >= 0.5) {
                stay_p = min(stay_p, perceptual_diff(perceptual_rgb(sw.color), ref_p));
                if (early_stop > 0.0 && stay_p < early_stop) {
                    break;
                }
            }
        }
    }
    return stay_p;
}

// Preserve a stationary neighbourhood after the existing XR camera mapping.
// Testing only the centre is insufficient (a moving edge can cross flat pixels).
bool fast_stationary_patch(float2 pixel, uint slice, float4 current) {
    CameraSample previous = sample_previous_target(pixel, slice, ViewIndex);
    static const float2 offsets[4] = {
        float2(-2, 0), float2(2, 0), float2(0, -2), float2(0, 2)
    };
    bool stationary = previous.valid >= 0.5 &&
        rgb_error(previous.color, current) <= 1.0 / 255.0;
    [unroll] for (uint i = 0; i < 4; ++i) {
        CameraSample a = sample_previous_target(pixel + offsets[i], slice, ViewIndex);
        CameraSample b = sample_current_target(pixel + offsets[i], slice, ViewIndex);
        if (a.valid < 0.5 || b.valid < 0.5 || rgb_error(a.color, b.color) > 1.0 / 255.0) {
            stationary = false;
        }
    }
    return stationary;
}

// ---- Hybrid's HUD fix: 0.2's still mask (V559-V563, V573) at its built-in
// values. A translucent head-locked HUD over a moving background (Star
// Citizen's on a stick turn) changes with what is behind it, so the flow and
// the vectors there follow the background and every synthetic drags the HUD
// along the turn, N-1 copies a side at NX. Its edges do not move: a strong
// luma edge at the same place, with the same orientation and a similar
// strength, in A and in B for pairs in a row is content that stayed. A moving
// world edge coincides with another like it only by chance.
// SynthesisFlags bit 3: the fix is on. Bit 6: the mask is at t10; without one
// (no R8_UINT typed UAV load) the per-pixel stroke test stands in, which sees
// only the pixel before each edge. Hybrid's compositions alone carry them.
bool hud_fix_enabled() { return hybrid_layout && (SynthesisFlags & 8u) != 0u; }
bool still_mask_available() { return hybrid_layout && (SynthesisFlags & 64u) != 0u; }

static const uint kStillMaskSlices = 6u;

bool mapping_is_identity(CameraMapping m) {
    return all(abs(m.TargetToSourceRotation.xyz) < 1.0e-6) &&
        all(abs(m.SourceTangents - m.TargetTangents) < 1.0e-6) &&
        all(abs(m.SourceRect - m.TargetRect) < 1.0e-4);
}

int2 still_mask_texel(float2 coordinate) {
    uint2 limit = (uint2(Width, Height) - uint2(1u, 1u)) >> 1u;
    return clamp(int2(floor(coordinate * 0.5)), int2(0, 0), int2(limit));
}

// Coarse Mip-4 still-mask summary (1 texel = 16x16 Mip-0 texels = 32x32 screen
// pixels): bit 0 = any helmet stroke, bit 1 = any cockpit stroke.
// subslice 0 = exact tile, 1 = 3x3 dilated (+-32 px), 2 = 5x5 dilated (+-64 px),
// subslice 3 at (0, 0) = global OR across the entire image slice.
uint still_mask_coarse(int2 coarse_texel, uint subslice) {
    return StillMask.Load(int4(coarse_texel, int(kStillMaskSlices * Slice + subslice), 4));
}

uint still_mask_global_bits() {
    return StillMask.Load(int4(0, 0, int(kStillMaskSlices * Slice + 3u), 4));
}

// The still mask's byte at a target coordinate, from the slice grown by up to
// two texels or the core slice as built:
//   bit 7 (128): valid Exclude mask
//   bit 6 (64):  tier (0 = helmet, 1 = cockpit)
//   bit 5 (32):  hold-eligible (core + 1-texel inner ring; 0 on +-4 px outer
//                bright-bloom Exclude-only ring)
//   bit 3 (8):   bright/emissive HUD stroke (dilates +-4 px outer Exclude ring)
//   bit 2 (4):   panel step border (!stroke, requires segment-crossing check)
//   bit 0 (1):   age-alive marker in slice 0 only (propagated to Mip-3/4 bit 4
//                so 1-frame contrast sweeps preserve decaying age without
//                disabling the flat-texel early-out on non-HUD tiles)
// Zero: none.
static const uint kStillValidBit = 128u;
static const uint kStillCockpitBit = 64u;
static const uint kStillCoreBit = 32u;
static const uint kStillInnerBit = 16u;
static const uint kStillBrightBit = 8u;
static const uint kStillStepBit = 4u;
static const uint kStillMovingBit = 2u;
static const uint kStillAgeAliveBit = 1u;
static const uint kStillMaskActiveBits = 15u;

uint pack_moving_delta(int2 d) {
    int2 c = clamp(d, int2(-7, -7), int2(7, 7));
    return uint(c.x + 8) | (uint(c.y + 8) << 4u);
}

float2 unpack_moving_delta(uint packed) {
    return float2(float(int(packed & 15u) - 8), float(int((packed >> 4u) & 15u) - 8));
}

uint still_mask_word_texel(int2 texel, bool grown) {
    return StillMask.Load(int4(texel, int(kStillMaskSlices * Slice + (grown ? 1u : 0u)), 0));
}

uint still_mask_word(float2 coordinate, bool grown) {
    return still_mask_word_texel(still_mask_texel(coordinate), grown);
}

// The stroke's tier, the word's top two bits. A helmet's (128) stays at its
// place in the image whatever the head does; a cockpit's (192) - a ship's
// instruments, drawn on its canopy - stays at its place in the cockpit, which
// the head pose maps like the cockpit's own struts. Both stay put while the
// world beyond them turns with the stick.
static const uint kStillHelmet = 128u;
static const uint kStillCockpit = 192u;
uint still_mask_tier(uint word) {
    return word & 192u;
}

uint still_mask_pack_flags(bool cockpit, bool bright, bool is_step) {
    return kStillValidBit | kStillCoreBit | kStillInnerBit |
        (cockpit ? kStillCockpitBit : 0u) |
        (bright ? kStillBrightBit : 0u) |
        (is_step ? kStillStepBit : 0u);
}

// A stroke of the tier (0: either) on the grown Exclude slice.
bool still_mask_at_texel(int2 texel, uint tier) {
    uint word = still_mask_word_texel(texel, true);
    return tier == 0u ? (word & kStillValidBit) != 0u : still_mask_tier(word) == tier;
}

bool still_mask_at(float2 coordinate, uint tier) {
    return still_mask_at_texel(still_mask_texel(coordinate), tier);
}

bool still_mask_step_at_texel(int2 texel, uint tier) {
    uint word = still_mask_word_texel(texel, true);
    bool tier_ok = tier == 0u ? (word & kStillValidBit) != 0u : still_mask_tier(word) == tier;
    return tier_ok && (word & kStillStepBit) != 0u;
}

// Fast landing-first exclusion with step-only segment crossing:
// `c0_coarse` is Mip-4 subslice 2 at `c0`:
//   bits 0..3 = dil5 (+-64 px: helmet, cockpit, helmet_step, cockpit_step)
//   bits 4..5 = exact (c0 tile: helmet, cockpit)
//   bits 6..7 = dil3 (+-32 px: helmet, cockpit)
bool still_mask_excluded_coarse(
    float2 from, float2 to, uint tier, uint global_bits, int2 c0, uint c0_coarse) {
    uint tier_bit = tier == 0u ? 3u : (tier == kStillHelmet ? 1u : 2u);
    int2 to_texel = still_mask_texel(to);
    int2 c1 = to_texel >> 4;
    int max_d = max(abs(c1.x - c0.x), abs(c1.y - c0.y));
    bool near_any = max_d == 0 ? (((c0_coarse >> 4u) & tier_bit) != 0u)
                  : max_d == 1 ? (((c0_coarse >> 6u) & tier_bit) != 0u)
                  : max_d == 2 ? ((c0_coarse & tier_bit) != 0u)
                  : true;
    bool excluded = false;
    [branch] if (near_any) {
        uint c1_exact = max_d == 0 ? ((c0_coarse >> 4u) & 3u) : still_mask_coarse(c1, 0u);
        [branch] if ((c1_exact & tier_bit) != 0u) {
            excluded = still_mask_at_texel(to_texel, tier);
        }
        uint step_bit = tier_bit << 2u;
        [branch] if (!excluded && (global_bits & step_bit) != 0u &&
                     (max_d > 2 || ((c0_coarse & step_bit) != 0u &&
                                    (max_d > 0 || ((c0_coarse >> 4u) & tier_bit) != 0u)))) {
            uint taps = clamp(uint(ceil(length(to - from) / 4.0)), 1u, 24u);
            [loop] for (uint tap = 1u; tap < taps; ++tap) {
                if (still_mask_step_at_texel(
                        still_mask_texel(lerp(from, to, float(tap) / float(taps))), tier)) {
                    excluded = true;
                    break;
                }
            }
        }
    }
    return excluded;
}

// The value a stroke is measured on: luma, or the strongest colour channel
// where that says more - a dark blue HUD stroke on black has almost no luma
// (blue weighs 7% of it) and all of its contrast in colour. Preserves >1.0
// HDR gradients instead of clipping at saturate().
float edge_luma(float4 color) {
    float3 rgb = max(color.rgb, 0.0);
    return max(dot(rgb, float3(0.2126, 0.7152, 0.0722)), 0.6 * max(rgb.r, max(rgb.g, rgb.b)));
}

// Chroma-aware edge channels:
//   x = HDR luma (edge_luma)
//   y = 0.85 * Cg = 0.85 * (G - 0.5*(R + B))  (green/magenta axis: daylight DCS HUDs)
//   z = 0.85 * Co = 0.85 * (0.5*(R - B))      (amber/red vs cyan/blue axis)
// Isoluminant coloured HUD strokes over bright sky or clouds have tiny luma
// deltas after tonemapping but strong Cg/Co edges that stay invariant across
// moving white clouds and blue sky.
float3 edge_channels(float4 color) {
    float3 rgb = max(color.rgb, 0.0);
    float y = max(dot(rgb, float3(0.2126, 0.7152, 0.0722)), 0.6 * max(rgb.r, max(rgb.g, rgb.b)));
    float cg = 0.85 * (rgb.g - 0.5 * (rgb.r + rgb.b));
    float co = 0.85 * (0.5 * (rgb.r - rgb.b));
    return float3(y, cg, co);
}

float select_edge_channel(float3 ch, uint channel) {
    return channel == 1u ? ch.y : (channel == 2u ? ch.z : ch.x);
}

// A stroke probe at a target coordinate in one frame: the dominant luma/chroma
// gradient a pixel either side, its strength, and whether it is a stroke rather
// than a step - the signal that rose across the pixel falls at least half of
// that again within three pixels along the gradient, or had fallen so just
// before. HUD text and lines are strokes; a surface's outline, and a
// repeating texture's steps (which coincide with themselves when the texture
// moves by its period), are steps and stay the flow's.
struct StrokeProbe {
    float2 gradient;
    float strength;
    float2 axis;
    // A strong edge, of either kind; a stroke is one the signal comes back
    // from within three pixels.
    bool edge;
    bool stroke;
    // The share of the rise over five pixels along the axis that happens
    // between the two adjacent ones, 0-1.
    float sharpness;
    // Dominant edge channel: 0 = luma (Y), 1 = Cg, 2 = Co.
    uint channel;
};

// The still mask's built-ins, the values the Star Citizen headset sessions
// settled on. An edge's threshold, 10/255. An edge whose adjacent pixels
// carry kStillSharp of its rise (a HUD's line or text, not a light's glow),
// and dimmer than kStillDim, is a dim HUD element's, judged on its own
// contrast (judge_still_age). Pairs in a row an edge must stay put before it
// is held (a step one more), and the share of the moved reading's error the
// still reading may have.
static const float kStillEdge = 10.0 / 255.0;
static const float kStillSharp = 0.5;
static const float kStillDim = 24.0 / 255.0;
static const uint kStillAgePairs = 2u;
static const float kStillMovedRatio = 0.05;

// Which frame a stroke probe reads: B, A at its own image pixels (a helmet's
// HUD), or A through the head pose (a cockpit's instruments).
static const uint kProbeCurrent = 0u;
static const uint kProbeImage = 1u;
static const uint kProbePose = 2u;

CameraSample probe_sample(float2 pixel, uint slice, uint frame) {
    CameraSample sample;
    if (frame == kProbeImage) {
        sample = sample_previous_image(pixel, slice, ViewIndex);
    } else if (frame == kProbePose) {
        sample = sample_previous_target(pixel, slice, ViewIndex);
    } else {
        sample = sample_current_target(pixel, slice, ViewIndex);
    }
    return sample;
}

StrokeProbe probe_image_stroke(float2 pixel, uint slice, uint frame) {
    StrokeProbe probe;
    probe.gradient = float2(0.0, 0.0);
    probe.strength = 0.0;
    probe.axis = float2(1.0, 0.0);
    probe.edge = false;
    probe.stroke = false;
    probe.sharpness = 0.0;
    probe.channel = 0u;
    // The edge between this pixel and the next, right and down: a difference
    // across adjacent pixels sees a pattern two pixels wide (a HUD panel's
    // scanlines), which one taken either side of the pixel cannot - its two
    // taps are always the same phase of it. A is read at its own image pixels
    // for a helmet's HUD, which sits at the same screen place in both frames
    // however the head moved, or through the pose for a cockpit's.
    CameraSample c = probe_sample(pixel, slice, frame);
    CameraSample r = probe_sample(pixel + float2(1.0, 0.0), slice, frame);
    CameraSample d = probe_sample(pixel + float2(0.0, 1.0), slice, frame);
    float3 ch_c = edge_channels(c.color);
    float3 ch_r = edge_channels(r.color);
    float3 ch_d = edge_channels(d.color);
    float2 gy = float2(ch_r.x - ch_c.x, ch_d.x - ch_c.x);
    float sy = length(gy);
    float2 gcg = float2(ch_r.y - ch_c.y, ch_d.y - ch_c.y);
    float scg = length(gcg);
    float2 gco = float2(ch_r.z - ch_c.z, ch_d.z - ch_c.z);
    float sco = length(gco);
    if (sy >= scg && sy >= sco) {
        probe.gradient = gy;
        probe.strength = sy;
        probe.channel = 0u;
    } else if (scg >= sco) {
        probe.gradient = gcg;
        probe.strength = scg;
        probe.channel = 1u;
    } else {
        probe.gradient = gco;
        probe.strength = sco;
        probe.channel = 2u;
    }
    bool edge = min(c.valid, min(r.valid, d.valid)) >= 0.5 &&
        probe.strength >= kStillEdge;
    probe.edge = edge;
    [branch] if (edge) {
        probe.axis = abs(probe.gradient.x) >= abs(probe.gradient.y)
            ? float2(sign(probe.gradient.x), 0.0)
            : float2(0.0, sign(probe.gradient.y));
        bool forward = probe.axis.x > 0.0 || probe.axis.y > 0.0;
        float val_c = select_edge_channel(ch_c, probe.channel);
        float val_r = select_edge_channel(ch_r, probe.channel);
        float val_d = select_edge_channel(ch_d, probe.channel);
        float val_next = abs(probe.axis.x) > 0.0 ? val_r : val_d;
        float near_plus = forward ? val_next : val_c;
        float near_minus = forward ? val_c : val_next;
        float2 plus_at = forward ? abs(probe.axis) : float2(0.0, 0.0);
        float2 minus_at = forward ? float2(0.0, 0.0) : abs(probe.axis);
        CameraSample far_plus = probe_sample(pixel + plus_at + 2.0 * probe.axis, slice, frame);
        CameraSample far_minus = probe_sample(pixel + minus_at - 2.0 * probe.axis, slice, frame);
        float val_fp = select_edge_channel(edge_channels(far_plus.color), probe.channel);
        float val_fm = select_edge_channel(edge_channels(far_minus.color), probe.channel);
        float bright_stroke = near_plus - val_fp;
        float dark_stroke = val_fm - near_minus;
        probe.stroke = far_plus.valid >= 0.5 && far_minus.valid >= 0.5 &&
            max(bright_stroke, dark_stroke) >= 0.5 * probe.strength;
        float near_rise = near_plus - near_minus;
        float span_rise = val_fp - val_fm;
        probe.sharpness = far_plus.valid >= 0.5 && far_minus.valid >= 0.5
            ? near_rise / max(max(span_rise, near_rise), 1.0e-4)
            : 0.0;
    }
    return probe;
}

// A through the pose at a target pixel is A's image read around the pixel's
// mapped place: one mapping a probe instead of one a tap (the mapping is a
// rotation, near enough a translation over five pixels).
StrokeProbe probe_stroke(float2 pixel, uint slice, uint frame) {
    StrokeProbe probe;
    [branch] if (frame == kProbePose) {
        MappedCoordinate mapped = map_target_to_source(pixel, PreviousMappings[ViewIndex]);
        probe = probe_image_stroke(mapped.coordinate, slice, kProbeImage);
        probe.edge = probe.edge && mapped.valid >= 0.5;
        probe.stroke = probe.stroke && mapped.valid >= 0.5;
    } else {
        probe = probe_image_stroke(pixel, slice, frame);
    }
    return probe;
}

// The same edge in both frames: the same orientation, a similar strength.
// (Not its colour: a translucent stroke's follows what is behind it, which a
// stick turn changes between the frames.) Both at least kStillEdge, the
// weaker at least 40% of the stronger, their orientations within a cosine of
// 0.85.
bool edges_match_tuned(
    StrokeProbe previous, StrokeProbe current,
    float edge_thresh, float match_ratio, bool pose_blurred) {
    float along = dot(previous.gradient, current.gradient) /
        max(previous.strength * current.strength, 1.0e-6);
    // Cockpit head turns sample Frame A bilinearly through the head pose,
    // attenuating 1-px thin strokes by ~30-50%. Relax only Frame A's floor
    // and downward contrast ratio while keeping Frame B strict.
    float min_prev = pose_blurred ? 0.65 * edge_thresh : edge_thresh;
    float along_min = pose_blurred ? 0.82 : 0.85;
    float prev_ratio = pose_blurred ? 0.70 * match_ratio : match_ratio;
    return previous.edge && current.edge &&
        current.strength >= edge_thresh &&
        previous.strength >= min_prev &&
        along >= along_min &&
        previous.strength >= prev_ratio * current.strength &&
        current.strength >= match_ratio * previous.strength;
}

bool edges_match(StrokeProbe previous, StrokeProbe current) {
    return edges_match_tuned(previous, current, kStillEdge, 0.4, false);
}

// The per-pixel form, for a pair without the still mask: a stroke at the same
// image place in A and in B.
bool edge_stationary_patch(float2 pixel, uint slice) {
    StrokeProbe now = probe_stroke(pixel, slice, kProbeCurrent);
    bool stationary = false;
    [branch] if (now.stroke) {
        StrokeProbe before = probe_stroke(pixel, slice, kProbeImage);
        stationary = before.stroke && edges_match(before, now);
    }
    return stationary;
}

// A masked pixel's own colour at this synthetic: A and B blended at `coord`.
// Core + 1-texel inner ring hold; outer +-4 px bright-bloom ring is Exclude-only.
float4 still_mask_color(
    float2 coord, uint word, float2 fallback_pixel, CameraSample fallback_current) {
    float f = synthesis_fraction();
    CameraSample a = probe_sample(coord, Slice,
        still_mask_tier(word) == kStillCockpit ? kProbePose : kProbeImage);
    CameraSample b = fallback_current;
    if (!all(coord == fallback_pixel)) {
        b = sample_current_target(coord, Slice, ViewIndex);
    }
    float4 color = fallback_current.color;
    if (a.valid >= 0.5 && b.valid >= 0.5) {
        color = lerp(a.color, b.color, f);
    } else if (b.valid >= 0.5) {
        color = b.color;
    } else {
        CameraSample previous_at_pixel = sample_previous_target(fallback_pixel, Slice, ViewIndex);
        color = lerp(
            previous_at_pixel.valid >= 0.5 ? previous_at_pixel.color : fallback_current.color,
            fallback_current.color, f);
    }
    return saturate(color);
}

// Where a head-locked HUD shown at this output pixel sits in B's image. In a
// synthetic camera the synthetic is submitted with the head's pose at its own
// instant, so the HUD keeps its image place: the output pixel, not the point
// of B its ray meets. In B's camera (0.2's only case) the compositor warps
// the frame to the head at its display time, so the HUD is placed between A's
// reprojected place and B's by the fraction - the pose shift of this pixel,
// scaled - and reads as steady against the head. On a stick turn the shift
// is zero.
float2 helmet_hud_source(float2 output_pixel, float2 pixel) {
    float2 source = pixel;
    if (synthetic_camera()) {
        source = output_pixel;
    } else if (!mapping_is_identity(PreviousMappings[ViewIndex])) {
        MappedCoordinate shifted = map_source_to_target(pixel, PreviousMappings[ViewIndex]);
        if (shifted.valid >= 0.5) {
            source = pixel - (1.0 - synthesis_fraction()) * (shifted.coordinate - pixel);
        }
    }
    return source;
}

struct FullscreenVertex {
    float4 position : SV_Position;
};

// Content that stayed where it was on screen although the game's vector there
// says it moved: a HUD drawn after DLSS has no vectors of its own. It needs
// both: unchanged at the pixel and its neighbours, and not what the vector
// predicts. Correct vectors explain a moving surface however flat or striped
// it is, so only content they do not describe is kept.
bool game_motion_static_overlay(float2 pixel, float4 current) {
    // The nearest texel: under a synthetic camera the pixel is a point of B
    // between texels.
    int2 texel = int2(pixel + 0.5);
    bool overlay = rgb_error(PreviousFrame.Load(int4(texel, int(Slice), 0)), current) <= 1.0 / 255.0;
    MappedCoordinate moved = (MappedCoordinate)0;
    [branch] if (overlay) {
        // Content its vector holds still is explained without a sample, and in
        // a still scene that is nearly every pixel.
        moved = map_source_to_target(pixel + game_motion_texel(pixel), PreviousMappings[ViewIndex]);
        overlay = moved.valid >= 0.5 && length(moved.coordinate - pixel) >= 0.5;
    }
    // Unchanged across the patch next: what moves fails that cheaply.
    int2 offsets[4] = {int2(2, 0), int2(-2, 0), int2(0, 2), int2(0, -2)};
    float4 around[4] = {current, current, current, current};
    bool flat = true;
    [branch] if (overlay) {
        int2 limit = int2(int(Width) - 1, int(Height) - 1);
        [loop] for (uint i = 0; i < 4; ++i) {
            int2 neighbour = clamp(texel + offsets[i], int2(0, 0), limit);
            around[i] = CurrentFrame.Load(int4(neighbour, int(Slice), 0));
            overlay = overlay && rgb_error(PreviousFrame.Load(int4(neighbour, int(Slice), 0)),
                around[i]) <= 1.0 / 255.0;
            flat = flat && rgb_error(around[i], current) <= 1.0 / 255.0;
        }
    }
    [branch] if (overlay) {
        // Somewhere in it not what the vector predicts. A repeating pattern
        // can match its own shift at one pixel; a flat patch cannot tell, and
        // its centre has already been asked.
        float unexplained = rgb_error(
            sample_previous_target(moved.coordinate, Slice, ViewIndex).color, current);
        if (unexplained <= 0.1 && !flat) {
            [loop] for (uint i = 0; i < 4; ++i) {
                unexplained = max(unexplained, rgb_error(sample_previous_target(
                    moved.coordinate + float2(offsets[i]), Slice, ViewIndex).color, around[i]));
            }
        }
        overlay = unexplained > 0.1;
    }
    return overlay;
}

// The game-motion solve below, from start rather than the pixel, for a second
// surface: true, with its A and B samples, if two steps reach its fixed point.
bool game_motion_surface_at(float2 pixel, float2 start, out float4 previous_color,
    out float4 current_color, out float2 endpoint, out float2 prev_coord) {
    previous_color = float4(0.0, 0.0, 0.0, 1.0);
    current_color = previous_color;
    endpoint = start;
    float2 previous_coordinate = start;
    bool found = true;
    [loop] for (uint step = 0; step < 3; ++step) {
#ifdef XRFG_HYBRID_SINGLE_MOTION_LOAD
        float2 backward;
        if (hybrid_layout) {
            bool mv_valid = true;
            backward = game_motion_for_pixel_checked(endpoint, Slice, ViewIndex, mv_valid);
            found = found && mv_valid;
        } else {
            backward = game_motion_for_pixel(endpoint, Slice, ViewIndex);
        }
#else
        found=found && !(hybrid_layout && hybrid_motion_invalid_at(endpoint));
        float2 backward = game_motion_for_pixel(endpoint, Slice, ViewIndex);
#endif
        MappedCoordinate mapped = map_source_to_target(endpoint + backward, PreviousMappings[ViewIndex]);
        found = found && mapped.valid >= 0.5;
        previous_coordinate = mapped.coordinate;
        float2 next = pixel - (1.0 - synthesis_fraction()) * (mapped.coordinate - endpoint);
        if (step == 2) {
            found = found && length(next - endpoint) < 0.5;
        } else {
            endpoint = next;
        }
    }
    prev_coord = previous_coordinate;
    if (found) {
        CameraSample a = sample_previous_target(previous_coordinate, Slice, ViewIndex);
        CameraSample b = sample_current_target(endpoint, Slice, ViewIndex);
        previous_color = a.color;
        current_color = b.color;
        found = a.valid >= 0.5 && b.valid >= 0.5;
    }
    return found;
}

bool game_motion_surface(float2 pixel, float2 start, out float4 previous_color,
    out float4 current_color) {
    float2 endpoint;
    float2 prev_coord;
    return game_motion_surface_at(pixel, start, previous_color, current_color, endpoint, prev_coord);
}

uint depth_priority_rank(float nearness) {
    return uint(saturate(coverage_mask_depth_priority(nearness)) * 255.0);
}

// The trailing slice of DepthSplat is built at t = 0 (Frame A): every B texel
// splatted to its pose-mapped A coordinate with its depth priority and B-to-A
// displacement. If a nearer surface won that texel in Frame A (by 1.5x depth,
// or strictly nearer in depth with a > 3 px motion jump), then Frame A at
// `a_coord` shows that occluder rather than the surface at B — this pixel is
// trailing-edge disoccluded background and must use B alone without blending
// the occluder from A.
uint load_depth_splat_word(float2 coordinate, uint slice_index, bool frame_a_slice) {
    uint base_slices = max(depth_splat_outputs(), 1u) + 1u;
    bool has_inset = depth_splat_inset_available() && foveated_inset_available();
    uint word = 0u;
    [branch] if (has_inset) {
        float2 iuv;
        if (pixel_in_rect(coordinate, inset_output_rect(), iuv)) {
            float2 ext = inset_depth_splat_extent();
            float2 limit = max(ceil(ext), float2(1.0, 1.0));
            int2 texel = int2(clamp(floor(iuv * ext), float2(0.0, 0.0), limit));
            uint inset_slice = base_slices + (frame_a_slice ? (base_slices - 1u) : slice_index);
            word = DepthSplat.Load(int4(texel, int(inset_slice), 0));
        }
    }
    if (word == 0u && !foveated_inset_only()) {
        uint base_slice = frame_a_slice ? (base_slices - 1u) : slice_index;
        word = DepthSplat.Load(int4(coverage_mask_texel(coordinate), int(base_slice), 0));
    }
    return word;
}

bool a_frame_word_occludes_ranks(uint word, uint far_rank, uint self_rank, float2 b_displacement) {
    bool occluded = false;
    if (word != 0u) {
        const uint a_rank = word >> 24u;
        if (a_rank > self_rank) {
            const float rel_motion = length(coverage_mask_motion(word) - b_displacement);
            occluded = (a_rank >= far_rank) ? (rel_motion > 1.5) : (rel_motion > 3.0);
        }
    }
    return occluded;
}

bool a_frame_word_occludes(uint word, float b_nearness, float2 b_displacement) {
    bool occluded = false;
    if (word != 0u) {
        const uint far_rank = depth_priority_rank(b_nearness * kDepthNearerFactor + 1.0e-6);
        const uint self_rank = depth_priority_rank(b_nearness);
        occluded = a_frame_word_occludes_ranks(word, far_rank, self_rank, b_displacement);
    }
    return occluded;
}

bool a_frame_occluded(float2 a_coord, float b_nearness, float2 b_displacement) {
    return a_frame_word_occludes(
        load_depth_splat_word(a_coord, 0u, true), b_nearness, b_displacement);
}

// When DepthSplat is coarser than the eye image (e.g. Skyrim 2793x2238 motion
// vs 4816x3859 eye), a 1-px AA fringe right outside Frame A's occluder can
// land one coarse splat texel outside `a_frame_occluded`. Called only when
// A and B disagree perceptually.
bool a_frame_occluded_graze(float2 a_coord, float b_nearness, float2 b_displacement) {
    const float4 output_rect = game_motion_output_rect();
    const float2 ext = max(depth_splat_extent(), float2(1.0, 1.0));
    const float2 step = output_rect.zw / ext;
    bool occluded = false;
    [branch] if (step.x > 1.05 || step.y > 1.05) {
        const uint far_rank = depth_priority_rank(b_nearness * kDepthNearerFactor + 1.0e-6);
        const uint self_rank = depth_priority_rank(b_nearness);
        [loop] for (uint d = 0u; d < 4u && !occluded; ++d) {
            occluded = a_frame_word_occludes_ranks(
                load_depth_splat_word(a_coord + axis_offset(d, step), 0u, true),
                far_rank, self_rank, b_displacement);
        }
    }
    return occluded;
}

// True when `coord` sits on background within one guide depth texel of a
// nearer foreground silhouette whose guide motion differs from `coord`'s own.
// Precomputed once per game frame inside BuildDepthSplat into GrazeMask (t14)
// so the synthesis pixel shader pays one R8_UINT load instead of 8-tap loops.
bool b_frame_silhouette_graze_mask(float2 coord) {
    bool grazed = false;
    bool handled = false;
    [branch] if (depth_splat_inset_available() && foveated_inset_available() && (inset_flags() & 2u) != 0u) {
        float2 iuv;
        if (pixel_in_rect(coord, inset_output_rect(), iuv)) {
            float2 ext = inset_depth_splat_extent();
            int2 max_tex = max(int2(ceil(ext)) - int2(1, 1), int2(0, 0));
            int2 texel = clamp(int2(floor(iuv * ext)), int2(0, 0), max_tex);
            grazed = GrazeMask.Load(int4(texel, 1, 0)) != 0u;
            handled = true;
        }
    }
    if (!handled && !foveated_inset_only()) {
        grazed = GrazeMask.Load(int4(game_depth_texel(coord), 0, 0)) != 0u;
    }
    return grazed;
}

// Solve and validate one ring-search candidate surface from `start`.
// Rejects farther background overwriting nearer foreground and bogus
// stationary/micro-swaying viewmodel vectors splatting onto background.
bool try_ring_surface(
    float2 pixel,
    float2 start,
    float4 current_fallback_color,
    float2 previous_coverage_coord,
    out float4 ring_color,
    out float ring_err) {
    ring_color = float4(0.0, 0.0, 0.0, 1.0);
    ring_err = 1.0;
    bool accepted = false;
    float4 a, b;
    float2 ring_end, ring_prev;
    if (game_motion_surface_at(pixel, start, a, b, ring_end, ring_prev)) {
        ring_err = rgb_error(a, b);
        if (ring_err < 0.05) {
            const float3 b_p = perceptual_rgb(b);
            const float ring_pair_p = perceptual_diff(perceptual_rgb(a), b_p);
            if (ring_pair_p < 0.12) {
                ring_color = saturate(lerp(a, b, synthesis_fraction()));
                const bool has_depth = game_depth_available();
                const float ring_end_near = has_depth ? game_nearness(ring_end) : 0.0;
                const float pixel_near = has_depth ? game_nearness(pixel) : 0.0;
                bool ring_ok = !has_depth || !nearer(pixel_near, ring_end_near);
                const float ring_disp_len = length(ring_prev - ring_end);
                if (ring_ok && ring_disp_len > 6.0) {
                    const float3 prev_px_p = perceptual_rgb(
                        bilinear_previous_source(previous_coverage_coord, Slice));
                    const bool px_stat =
                        perceptual_diff(prev_px_p, perceptual_rgb(current_fallback_color)) < 0.04;
                    const bool px_farther = has_depth && nearer(ring_end_near, pixel_near);
                    const bool miss_both =
                        perceptual_diff(prev_px_p, b_p) > 0.08 &&
                        (px_farther ||
                         perceptual_diff(perceptual_rgb(current_fallback_color), b_p) > 0.08);
                    if (px_stat || miss_both || ring_pair_p > 0.03) {
                        const MappedCoordinate re_mapped = map_target_to_source(
                            ring_end, PreviousMappings[ViewIndex]);
                        float ring_stay_p = 1.0;
                        if (re_mapped.valid >= 0.5) {
                            ring_stay_p = perceptual_diff(
                                perceptual_rgb(bilinear_previous_source(
                                    re_mapped.coordinate, Slice)),
                                b_p);
                            ring_stay_p = refine_sway_stay_error(
                                re_mapped.coordinate, b_p, ring_stay_p,
                                ring_disp_len, 0.05,
                                (px_stat || miss_both) ? 0.06 : 0.0,
                                Slice, ViewIndex);
                        }
                        if (ring_stay_p < 0.06 &&
                            (px_stat || miss_both || ring_pair_p > ring_stay_p + 0.03)) {
                            ring_ok = false;
                        }
                    }
                }
                accepted = ring_ok;
            }
        }
    }
    return accepted;
}

// 0.2 V505/V555: query this output's depth splat at `pixel` for a nearer
// surface than `reference_nearness`, solve from its splatted B endpoint, and
// accept it when it is genuinely nearer and its A/B samples agree.
// When `allow_same_depth_rescue` is set (disagreeing silhouette fringe where
// full-res depth and coarse motion grids can disagree by 1-2 px), also accept
// a moving splat at the same-or-nearer depth rank whose displacement differs
// from the base solve and agrees significantly better. Reject bogus splats from
// stationary objects whose own Frame-A/B pixels at `endpoint` did not move.
bool try_depth_splat_surface(
    float2 pixel,
    float reference_nearness,
    bool allow_same_depth_rescue,
    float base_disagreement,
    float2 base_displacement,
    float4 current_fallback_color,
    float2 previous_coverage_coord,
    out float4 color,
    out bool splat_candidate_present) {
    color = float4(0.0, 0.0, 0.0, 1.0);
    bool found = false;
    splat_candidate_present = false;
    const uint word = load_depth_splat_word(pixel, depth_splat_output(), false);
    [branch] if (word != 0u) {
        const uint word_rank = word >> 24u;
        const uint rank = depth_priority_rank(reference_nearness * kDepthNearerFactor + 1.0e-6);
        const bool strictly_nearer_word = word_rank >= rank;
        [branch] if (strictly_nearer_word || allow_same_depth_rescue) {
            const float2 splat_disp = coverage_mask_motion(word);
            const float rel_motion = length(splat_disp - base_displacement);
            const uint self_rank = allow_same_depth_rescue
                ? depth_priority_rank(reference_nearness) : 0u;
            const bool same_depth_moving_word = !strictly_nearer_word &&
                allow_same_depth_rescue && word_rank >= self_rank && rel_motion > 3.0;
            [branch] if (strictly_nearer_word || same_depth_moving_word) {
                splat_candidate_present = strictly_nearer_word;
                const float2 start = pixel - (1.0 - synthesis_fraction()) * splat_disp;
                float4 near_a, near_b;
                float2 endpoint, prev_coord;
                if (game_motion_surface_at(pixel, start, near_a, near_b, endpoint, prev_coord)) {
                    const float end_near = game_nearness(endpoint);
                    const bool far_nearer = nearer(end_near, reference_nearness);
                    const bool closer_moving_ok = strictly_nearer_word && rel_motion > 3.0 &&
                        end_near > reference_nearness * 1.12 + 1.0e-6;
                    const bool nearer_surface = far_nearer || closer_moving_ok;
                    if (!nearer_surface) {
                        splat_candidate_present = false;
                    }
                    const bool depth_ok = nearer_surface ||
                        (allow_same_depth_rescue && depth_priority_rank(end_near) >= self_rank &&
                         rel_motion > 3.0);
                    const float splat_err = rgb_error(near_a, near_b);
                    const float splat_p = perceptual_error(near_a, near_b);
                    const bool agree_ok = nearer_surface
                        ? (splat_err < kDepthAgreeLimit && splat_p < 0.20)
                        : (splat_err < kDepthAgreeLimit && splat_p < min(0.20, base_disagreement * 0.5));
                    if (depth_ok && agree_ok) {
                        bool bogus_stationary_splat = false;
                        const float splat_len = length(splat_disp);
                        [branch] if (splat_len > 16.0) {
                            const float3 near_b_p = perceptual_rgb(near_b);
                            const float3 prev_px_p = perceptual_rgb(
                                bilinear_previous_source(previous_coverage_coord, Slice));
                            const float miss_a = perceptual_diff(prev_px_p, near_b_p);
                            const bool pixel_farther_in_b =
                                nearer(end_near, game_nearness(pixel));
                            const bool missing_from_both =
                                miss_a > 0.06 &&
                                (pixel_farther_in_b ||
                                 perceptual_diff(perceptual_rgb(current_fallback_color), near_b_p) > 0.06);
                            [branch] if (missing_from_both) {
                                const MappedCoordinate end_mapped = map_target_to_source(
                                    endpoint, PreviousMappings[ViewIndex]);
                                if (end_mapped.valid >= 0.5) {
                                    float end_stay_p = perceptual_diff(
                                        perceptual_rgb(bilinear_previous_source(end_mapped.coordinate, Slice)),
                                        near_b_p);
                                    end_stay_p = refine_sway_stay_error(
                                        end_mapped.coordinate, near_b_p, end_stay_p,
                                        splat_len, 0.05, 0.0, Slice, ViewIndex);
                                    if (end_stay_p < 0.06 &&
                                        (miss_a > 0.15 || splat_p > end_stay_p + 0.04)) {
                                        bogus_stationary_splat = true;
                                    }
                                }
                            }
                        }
                        if (!bogus_stationary_splat) {
                            color = saturate(lerp(near_a, near_b, synthesis_fraction()));
                            found = true;
                        }
                    }
                }
            }
        }
    }
    return found;
}

float4 synthesize_midpoint(
    FullscreenVertex input,
    float flow_value_scale,
    bool use_nvidia_cost,
    bool use_nvidia_bidirectional,
    bool validate_fast,
    bool use_game_motion_pipeline,
    // The NVIDIA pack warps the previous frame into the current camera, so
    // its flow is the residual already and every previous endpoint is a
    // target coordinate. FidelityFX keeps its own unwarped history, so its
    // flow still carries the pose term and it is subtracted here.
    bool input_pose_compensated) {
    float4 output_color = float4(0.0, 0.0, 0.0, 1.0);
    // 0.2 V559: a warped sample refused for landing on the still mask; the
    // colour that stands in, applied last so nothing below reads the copy.
    bool hud_exclude = false;
    float4 hud_color = float4(0.0, 0.0, 0.0, 1.0);
    last_disagreement = 1.0;
    uint2 integer_pixel = uint2(input.position.xy);
    bool in_bounds = integer_pixel.x < Width && integer_pixel.y < Height &&
        Slice < ArraySize;
    OutputSource source = output_source(float2(integer_pixel));
    if (in_bounds && source.from_previous) {
        output_color = saturate(source.previous);
        last_disagreement=0.0;

    } else if (in_bounds) {
        float2 pixel = source.current;
        CameraSample current_fallback = sample_current_target(
            pixel,
            Slice,
            ViewIndex);
        output_color = saturate(current_fallback.color);
        MappedCoordinate previous_coverage = map_target_to_source(
            pixel,
            PreviousMappings[ViewIndex]);
        bool scene_changed = repeated_capture_flag() == 0 && !use_game_motion_pipeline &&
            !use_nvidia_cost &&
            (FlowAuxiliary.Load(int3(1, 0, 0)) & 0x0fU) != 0;
        if (previous_coverage.valid >= 0.5 && !scene_changed) {
            // 0.2 V559, V573: the still mask's word for this pixel. A cockpit's
            // stroke is not moved like a helmet's - the frame's pose places
            // the cockpit, as it does the struts - so it is looked for at the
            // pixel itself, where no helmet's stroke is.
            // In Hybrid, the optical-flow fallback pass is only reached when
            // the game-motion pass did not hold the pixel (edge_stationary sets
            // last_disagreement = 0), so own-pixel holding only needs to run on
            // the game-motion pass.
            float2 hud_source = pixel;
            uint still_word = 0u;
            bool edge_stationary = false;
            bool moving_hud_hit = false;
            float4 moving_hud_color = current_fallback.color;
            // Pack global_bits (bits 8..11) + Mip-4 subslice 2 (bits 0..3 = dil5,
            // bits 4..5 = exact, bits 6..7 = dil3) into one scalar so the exclude
            // pass reuses the single Mip-4 load without extra VGPRs.
            uint hud_tile_cache = 0u;
            [branch] if (hud_fix_enabled() && use_game_motion_pipeline) {
                [branch] if (still_mask_available()) {
                    uint global_bits = still_mask_global_bits() & kStillMaskActiveBits;
                    [branch] if (global_bits != 0u) {
                        int2 px_texel = still_mask_texel(pixel);
                        uint px_coarse = still_mask_coarse(px_texel >> 4, 2u);
                        hud_tile_cache = (global_bits << 8u) | (px_coarse & 255u);
                        uint px_exact = (px_coarse >> 4u) & 3u;
                        [branch] if ((global_bits & 1u) != 0u) {
                            float2 pose_d = abs(previous_coverage.coordinate - pixel);
                            float pose_r = max(pose_d.x, pose_d.y);
                            if (pose_r < 1.0e-4 && !synthetic_camera()) {
                                // Pure stick turn / stationary head: hud_source == pixel.
                                [branch] if (px_exact != 0u) {
                                    still_word = still_mask_word_texel(px_texel, true);
                                }
                            } else {
                                bool check_helmet = synthetic_camera() ||
                                    (pose_r < 30.0 ? ((px_coarse & 64u) != 0u)
                                                   : pose_r < 60.0 ? ((px_coarse & 1u) != 0u) : true);
                                if (check_helmet) {
                                    hud_source = helmet_hud_source(float2(integer_pixel), pixel);
                                    int2 hud_texel = still_mask_texel(hud_source);
                                    if (all(hud_texel == px_texel)) {
                                        [branch] if (px_exact != 0u) {
                                            still_word = still_mask_word_texel(px_texel, true);
                                        }
                                    } else {
                                        [branch] if ((still_mask_coarse(hud_texel >> 4, 0u) & 1u) != 0u) {
                                            still_word = still_mask_word_texel(hud_texel, true);
                                        }
                                        if (still_mask_tier(still_word) != kStillHelmet ||
                                            (still_word & kStillInnerBit) == 0u) {
                                            still_word = 0u;
                                            [branch] if ((px_exact & 2u) != 0u) {
                                                uint cockpit_word = still_mask_word_texel(px_texel, true);
                                                still_word = (still_mask_tier(cockpit_word) == kStillCockpit ||
                                                    (cockpit_word & kStillMovingBit) != 0u) ? cockpit_word : 0u;
                                            }
                                        }
                                    }
                                } else if ((px_exact & 2u) != 0u) {
                                    uint cockpit_word = still_mask_word_texel(px_texel, true);
                                    still_word = (still_mask_tier(cockpit_word) == kStillCockpit ||
                                        (cockpit_word & kStillMovingBit) != 0u) ? cockpit_word : 0u;
                                }
                            }
                        } else if ((px_exact & 2u) != 0u) {
                            uint cockpit_word = still_mask_word_texel(px_texel, true);
                            still_word = (still_mask_tier(cockpit_word) == kStillCockpit ||
                                (cockpit_word & kStillMovingBit) != 0u) ? cockpit_word : 0u;
                        }
                        // Core + 1-texel inner ring hold; outer +-4 px bright-bloom
                        // ring (kStillInnerBit == 0) is Exclude-only.
                        bool moving_candidate =
                            (still_word & (kStillMovingBit | kStillInnerBit)) == (kStillMovingBit | kStillInnerBit) &&
                            repeated_capture_flag() == 0 && current_fallback.valid >= 0.5;
                        [branch] if (moving_candidate) {
                            uint packed_d = StillMask.Load(int4(px_texel, int(kStillMaskSlices * Slice + 5u), 0));
                            if (packed_d != 0u) {
                                float2 d = unpack_moving_delta(packed_d);
                                float f = synthesis_fraction();
                                float2 b_coord = pixel - d * (1.0 - f);
                                float2 a_coord = pixel + d * f;
                                int2 b_texel = still_mask_texel(b_coord);
                                bool on_core = (still_mask_word_texel(b_texel, false) & kStillMovingBit) != 0u;
                                if (!on_core) {
                                    // Cover the 1-texel interior of 3-4 px thick moving bars
                                    // without expanding outside the bar edges into clouds.
                                    int2 half_limit = int2((uint2(Width, Height) - uint2(1u, 1u)) >> 1u);
                                    int2 step_t = abs(d.x) >= abs(d.y) ? int2(1, 0) : int2(0, 1);
                                    uint bm = still_mask_word_texel(clamp(b_texel - step_t, int2(0, 0), half_limit), false);
                                    uint bp = still_mask_word_texel(clamp(b_texel + step_t, int2(0, 0), half_limit), false);
                                    on_core = ((bm & kStillMovingBit) != 0u) && ((bp & kStillMovingBit) != 0u);
                                }
                                if (on_core) {
                                    CameraSample a_s = sample_previous_target(a_coord, Slice, ViewIndex);
                                    CameraSample b_s = sample_current_target(b_coord, Slice, ViewIndex);
                                    if (a_s.valid >= 0.5 && b_s.valid >= 0.5) {
                                        moving_hud_color = saturate(lerp(a_s.color, b_s.color, f));
                                        moving_hud_hit = true;
                                    }
                                }
                            }
                        }
                        edge_stationary = !moving_candidate && (still_word & kStillInnerBit) != 0u;
                    }
                } else {
                    hud_source = helmet_hud_source(float2(integer_pixel), pixel);
                    edge_stationary = edge_stationary_patch(hud_source, Slice);
                    still_word = still_mask_pack_flags(false, false, false);
                }
                edge_stationary = edge_stationary && repeated_capture_flag() == 0 &&
                    current_fallback.valid >= 0.5;
            }
            // The mask first: a HUD element over uniform space passes the
            // unchanged-pixel test too, and that would hold it at B's place
            // without the placement above.
            bool preserve_stationary = !edge_stationary && !moving_hud_hit && validate_fast &&
                repeated_capture_flag() == 0 && current_fallback.valid >= 0.5 &&
                fast_stationary_patch(pixel, Slice, current_fallback.color);
            bool static_overlay = !edge_stationary && !moving_hud_hit && !preserve_stationary &&
                use_game_motion_pipeline && repeated_capture_flag() == 0 &&
                current_fallback.valid >= 0.5 &&
                game_motion_static_overlay(pixel, current_fallback.color);
            if (edge_stationary) {
                // A stroke that stayed is read from A at the same image pixel,
                // not through the pose (a head turn moves the world across
                // the image, not a HUD). The answer is the same whichever of
                // Hybrid's branches asks, so the flow need not be.
                output_color = still_mask_color(
                    still_mask_tier(still_word) == kStillCockpit ? pixel : hud_source,
                    still_word, pixel, current_fallback);
                last_disagreement = 0.0;
            } else if (moving_hud_hit) {
                output_color = moving_hud_color;
                last_disagreement = 0.0;
            } else if (preserve_stationary) {
                output_color = saturate(lerp(
                    sample_previous_target(pixel, Slice, ViewIndex).color,
                    current_fallback.color,
                    synthesis_fraction()));
            } else if (static_overlay) {
                output_color = saturate(current_fallback.color);
                last_disagreement = 0.0;
            } else {
                float2 raw_backward = float2(0.0, 0.0);
                CameraSample previous_sample = (CameraSample)0;
                CameraSample current_sample = (CameraSample)0;
                bool endpoints_valid = true;
                // How far the solve below still was from a fixed point, and
                // its final B-to-A displacement.
                float solve_residual = 0.0;
                float2 last_displacement = float2(0.0, 0.0);
                // The prior fixed-point iterate, kept so an oscillating
                // leading-edge solve can pick the farther (covered background)
                // surface regardless of whether `pixel` started inside or
                // outside the occluder.
                float2 previous_step_endpoint = pixel;
                float2 previous_step_displacement = float2(0.0, 0.0);
                float2 step0_prev_coordinate = pixel;
                // Where the A and B samples were taken.
                float2 a_coordinate = pixel, b_coordinate = pixel;
                float2 a_source_coordinate = pixel;
                bool a_source_from_game_motion = false;
                if (use_game_motion_pipeline) {
                    // A B-to-A vector is attached to its B endpoint. Sampling
                    // it once at the desired midpoint is exact only for a
                    // constant translation field. Yaw is spatially varying:
                    // solve cB = midpoint - 0.5 * (cA(cB) - cB), while mapping
                    // cA through the previous OpenXR camera exactly.
                    float2 current_endpoint = pixel;
                    MappedCoordinate previous_endpoint=(MappedCoordinate)0;
                    // Keep the step count odd: see the covered-background
                    // case below.
                    [loop] for (uint iteration = 0; iteration < 3; ++iteration) {
#ifdef XRFG_HYBRID_SINGLE_MOTION_LOAD
                        if (hybrid_layout) {
                            bool mv_valid = true;
                            float2 mv = game_motion_for_pixel_checked(
                                current_endpoint, Slice, ViewIndex, mv_valid);
                            if (!mv_valid) {
                                endpoints_valid = false;
                                break;
                            }
                            raw_backward = repeated_capture_flag() != 0 ? float2(0.0, 0.0) : mv;
                        } else
#endif
                        {
                            if(hybrid_layout && hybrid_motion_invalid_at(current_endpoint)) {
                                endpoints_valid=false;break;
                            }
                            raw_backward = repeated_capture_flag() != 0
                                ? float2(0.0, 0.0)
                                : game_motion_for_pixel(
                                    current_endpoint, Slice, ViewIndex);
                        }
                        previous_endpoint = map_source_to_target_unbounded(
                            current_endpoint + raw_backward,
                            PreviousMappings[ViewIndex]);
                        if (previous_endpoint.valid < 0.5) {
                            endpoints_valid = false;
                            break;
                        }
                        float2 target_displacement =
                            previous_endpoint.coordinate - current_endpoint;
                        if (iteration == 0) {
                            step0_prev_coordinate = previous_endpoint.coordinate;
                        }
                        previous_step_endpoint = current_endpoint;
                        previous_step_displacement = target_displacement;
                        current_endpoint =
                            pixel - (1.0 - synthesis_fraction()) * target_displacement;
                    }
#ifdef XRFG_HYBRID_SINGLE_MOTION_LOAD
                    if (endpoints_valid && hybrid_layout) {
                        bool mv_valid = true;
                        float2 mv = game_motion_for_pixel_checked(
                            current_endpoint, Slice, ViewIndex, mv_valid);
                        if (!mv_valid) {
                            endpoints_valid = false;
                        } else {
                            raw_backward = repeated_capture_flag() != 0 ? float2(0.0, 0.0) : mv;
                        }
                    } else
#endif
                    {
                        if(endpoints_valid && hybrid_layout && hybrid_motion_invalid_at(current_endpoint))endpoints_valid=false;
                        if (endpoints_valid) {
                            raw_backward = repeated_capture_flag() != 0
                                ? float2(0.0, 0.0)
                                : game_motion_for_pixel(
                                    current_endpoint, Slice, ViewIndex);
                        }
                    }
                    if (endpoints_valid) {
                        previous_endpoint = map_source_to_target_unbounded(
                            current_endpoint + raw_backward,
                            PreviousMappings[ViewIndex]);
                        endpoints_valid = previous_endpoint.valid >= 0.5;
                        last_displacement = previous_endpoint.coordinate - current_endpoint;
                        solve_residual = length(pixel -
                            (1.0 - synthesis_fraction()) * last_displacement - current_endpoint);
                    }
                    if (endpoints_valid) {
                        a_coordinate = previous_endpoint.coordinate;
                        b_coordinate = current_endpoint;
                        a_source_coordinate = current_endpoint + raw_backward;
                        a_source_from_game_motion = true;
                        previous_sample = sample_previous_target(
                            previous_endpoint.coordinate, Slice, ViewIndex);
                        current_sample = sample_current_target(
                            current_endpoint, Slice, ViewIndex);
                    }
                } else {
                    raw_backward = repeated_capture_flag() != 0
                        ? float2(0.0, 0.0)
                        : flow_for_pixel(
                            pixel,
                            Slice,
                            ViewIndex,
                            flow_value_scale,
                            use_nvidia_cost);
                    float2 residual_backward = input_pose_compensated
                        ? raw_backward
                        : raw_backward - (previous_coverage.coordinate - pixel);
                    a_coordinate = pixel + residual_backward * synthesis_fraction();
                    b_coordinate = pixel - residual_backward * (1.0 - synthesis_fraction());
                    previous_sample = sample_previous_target(
                        pixel + residual_backward * synthesis_fraction(), Slice, ViewIndex);
                    current_sample = sample_current_target(
                        pixel - residual_backward * (1.0 - synthesis_fraction()),
                        Slice,
                        ViewIndex);
                }
                // 0.2 V559: a warped sample that lands on the still mask - a
                // HUD stroke read from beside its place - would paint a copy
                // of it here. Take the other frame's sample alone; with both
                // on the mask, pick the pose-mapped frame closer in time.
                [branch] if (still_mask_available() && endpoints_valid) {
                    uint global_bits = use_game_motion_pipeline
                        ? (hud_tile_cache >> 8u)
                        : (still_mask_global_bits() & kStillMaskActiveBits);
                    [branch] if (global_bits != 0u) {
                        int2 px_c = use_game_motion_pipeline ? int2(0, 0) : (still_mask_texel(pixel) >> 4);
                        uint px_dil5 = use_game_motion_pipeline
                            ? (hud_tile_cache & 255u)
                            : still_mask_coarse(px_c, 2u);
                        // Exact +-32 px (dil3, bits 6..7) / +-64 px (dil5, bits 0..3)
                        // coarse skip: when no HUD exists within the warped reach of
                        // `pixel`, neither A nor B (nor any connecting segment) can
                        // touch the mask.
                        float2 max_reach = max(
                            max(abs(b_coordinate - pixel), abs(a_coordinate - pixel)),
                            abs(previous_coverage.coordinate - pixel));
                        if (a_source_from_game_motion) {
                            max_reach = max(max_reach, abs(a_source_coordinate - pixel));
                        } else if (!mapping_is_identity(PreviousMappings[ViewIndex])) {
                            max_reach = float2(65.0, 65.0);
                        }
                        float reach = max(max_reach.x, max_reach.y);
                        bool need_exclude = reach < 32.0 ? ((px_dil5 & 192u) != 0u)
                                          : reach < 64.0 ? ((px_dil5 & 3u) != 0u)
                                          : true;
                        [branch] if (need_exclude) {
                            if (use_game_motion_pipeline) {
                                px_c = still_mask_texel(pixel) >> 4;
                            }
                            bool previous_on_mask = false;
                            CameraMapping hud_m = PreviousMappings[ViewIndex];
                            bool hud_identity = mapping_is_identity(hud_m);
                            bool check_prev_primary = hud_identity || (global_bits & 1u) != 0u;
                            [branch] if (check_prev_primary) {
                                float2 prev_from = pixel;
                                float2 prev_to = a_coordinate;
                                uint prev_tier = 0u;
                                int2 prev_c0 = px_c;
                                uint prev_dil5 = px_dil5;
                                bool prev_valid = false;
                                float2 tmin = hud_m.TargetRect.xy;
                                float2 tmax = tmin + hud_m.TargetRect.zw - 1.0;
                                bool a_in_target = a_coordinate.x >= tmin.x && a_coordinate.y >= tmin.y &&
                                    a_coordinate.x <= tmax.x && a_coordinate.y <= tmax.y;
                                if (hud_identity) {
                                    prev_valid = a_in_target;
                                } else {
                                    prev_tier = kStillHelmet;
                                    prev_from = previous_coverage.coordinate;
                                    if (a_source_from_game_motion) {
                                        float2 smin = hud_m.SourceRect.xy - 0.5;
                                        float2 smax = hud_m.SourceRect.xy + hud_m.SourceRect.zw - 0.5;
                                        prev_to = a_source_coordinate;
                                        prev_valid = a_in_target &&
                                            a_source_coordinate.x >= smin.x && a_source_coordinate.y >= smin.y &&
                                            a_source_coordinate.x <= smax.x && a_source_coordinate.y <= smax.y;
                                    } else {
                                        MappedCoordinate previous_source = map_target_to_source(a_coordinate, hud_m);
                                        prev_to = previous_source.coordinate;
                                        prev_valid = previous_source.valid >= 0.5;
                                    }
                                    if (prev_valid) {
                                        prev_c0 = still_mask_texel(prev_from) >> 4;
                                        prev_dil5 = all(prev_c0 == px_c) ? px_dil5 : still_mask_coarse(prev_c0, 2u);
                                    }
                                }
                                if (prev_valid) {
                                    previous_on_mask = still_mask_excluded_coarse(
                                        prev_from, prev_to, prev_tier, global_bits, prev_c0, prev_dil5);
                                }
                            }
                            [branch] if (!hud_identity && !previous_on_mask && (global_bits & 2u) != 0u) {
                                previous_on_mask = still_mask_excluded_coarse(
                                    pixel, a_coordinate, kStillCockpit, global_bits, px_c, px_dil5);
                            }
                            bool current_on_mask = still_mask_excluded_coarse(
                                pixel, b_coordinate, 0u, global_bits, px_c, px_dil5);
                            if (previous_on_mask && current_on_mask) {
                                hud_exclude = true;
                                if (synthesis_fraction() >= 0.5 && current_fallback.valid >= 0.5) {
                                    hud_color = saturate(current_fallback.color);
                                } else {
                                    CameraSample prev_at_px = sample_previous_target(pixel, Slice, ViewIndex);
                                    hud_color = saturate(prev_at_px.valid >= 0.5
                                        ? prev_at_px.color : current_fallback.color);
                                }
                            } else if (previous_on_mask && current_sample.valid >= 0.5) {
                                hud_exclude = true;
                                hud_color = saturate(current_sample.color);
                            } else if (current_on_mask && previous_sample.valid >= 0.5) {
                                hud_exclude = true;
                                hud_color = saturate(previous_sample.color);
                            }
                        }
                    }
                }
                if (hud_exclude) {
                    output_color = hud_color;
                    last_disagreement = 0.0;
                } else {
                    bool run_splat_query = false;
                    float splat_ref_near = 0.0;
                    bool splat_allow_same_depth = false;
                    float splat_base_disagreement = 0.0;
                    bool a_occluded_claimed = false;
                    float pre_occlusion_disagreement = 0.0;
                    if (endpoints_valid) {
                    if (previous_sample.valid >= 0.5 && current_sample.valid >= 0.5) {
                    float4 flow_midpoint = lerp(
                        previous_sample.color, current_sample.color, synthesis_fraction());
                    float disagreement = max(
                        abs(previous_sample.color.r - current_sample.color.r),
                        max(
                            abs(previous_sample.color.g - current_sample.color.g),
                            abs(previous_sample.color.b - current_sample.color.b)));
                    // Game motion's disagreements are mostly resampling at sharp
                    // detail, which a gentle slope keeps on the warp.
                    float confidence = saturate(1.0 - disagreement * 3.0);
                    // Only fetch stable_previous (6K sample + camera mapping)
                    // when the flow branch needs it or the game-motion vector
                    // is near-zero so camera_explains can actually trigger.
                    float4 stable_previous = current_fallback.color;
                    float4 stable_midpoint = current_fallback.color;
                    float stable_error = 1.0;
                    [branch] if (!use_game_motion_pipeline || length(raw_backward) <= 0.1) {
                        stable_previous =
                            sample_previous_target(pixel, Slice, ViewIndex).color;
                        stable_midpoint = lerp(
                            stable_previous, current_fallback.color, synthesis_fraction());
                        stable_error = rgb_error(stable_previous, current_fallback.color);
                    }
                    // The hybrid compares its two branches' samples blurred a
                    // little: sharp detail resampled at a fraction of a pixel
                    // disagrees even where the motion is exact. When single-tap
                    // game-motion disagreement is already below the Hybrid
                    // agreement threshold, the vectors already explain the
                    // pixel and the 8-tap 6K blur can be skipped.
                    float compared = disagreement;
#ifdef XRFG_HYBRID_FAST_AGREE
                    [branch] if (hybrid_layout && (!use_game_motion_pipeline || disagreement >= kHybridAgreeThreshold)) {
#else
                    if (hybrid_layout) {
#endif
                        float4 a_low = 0.0, b_low = 0.0;
                        MappedCoordinate mapped_a = map_target_to_source(a_coordinate, PreviousMappings[ViewIndex]);
                        float2 src_min = PreviousMappings[ViewIndex].SourceRect.xy;
                        float2 src_max = src_min + PreviousMappings[ViewIndex].SourceRect.zw - 1.0;
                        float2 tgt_min = PreviousMappings[ViewIndex].TargetRect.xy;
                        float2 tgt_max = tgt_min + PreviousMappings[ViewIndex].TargetRect.zw - 1.0;
                        [loop] for (uint k = 0; k < 4; ++k) {
                            float2 o = float2((k & 1) != 0 ? 0.5 : -0.5, (k & 2) != 0 ? 0.5 : -0.5);
                            a_low += mapped_a.valid >= 0.5
                                ? bilinear_previous_source(clamp(mapped_a.coordinate + o, src_min, src_max), Slice)
                                : float4(0.0, 0.0, 0.0, 1.0);
                            b_low += bilinear_current_source(clamp(b_coordinate + o, tgt_min, tgt_max), Slice);
                        }
                        compared = rgb_error(a_low, b_low) * 0.25;
                    }
                    last_disagreement = compared;
                    if (!use_game_motion_pipeline) {
                        // Optical flow is not trusted as the game's vectors
                        // are. Whichever explains both frames better is taken:
                        // the flow, or the camera alone - a still scene under a
                        // turning head. The flow keeps a tie. On recorded game
                        // frames this beat the flow's own confidence measures -
                        // NVIDIA's cost, the fast preset's endpoint check and
                        // the forward flow's consistency - which all leaned on
                        // the camera-only blend where the game had moved.
                        confidence = saturate(1.0 +
                            (stable_error - disagreement) * 8.0);
                    }
                    if (use_nvidia_bidirectional && repeated_capture_flag() == 0) {
                        // The bidirectional option still keeps the flow only
                        // where the forward flow leads back.
                        float2 previous_coordinate = pixel + raw_backward;
                        float consistency = 0.0;
                        if (coordinate_inside_rect(
                                previous_coordinate,
                                input_pose_compensated
                                    ? PreviousMappings[ViewIndex].TargetRect
                                    : PreviousMappings[ViewIndex].SourceRect)) {
                            float2 raw_forward = forward_flow_for_pixel(
                                previous_coordinate,
                                Slice,
                                ViewIndex,
                                flow_value_scale,
                                input_pose_compensated);
                            consistency = 1.0 - smoothstep(
                                2.0, 6.0, length(raw_backward + raw_forward));
                        }
                        confidence *= consistency;
                    }
                    if (!use_game_motion_pipeline) {
                        output_color = saturate(lerp(stable_midpoint, flow_midpoint, confidence));
                        last_disagreement = lerp(
                            stable_error,
                            compared, confidence);
                    } else {
                        // OFXR-BRIDGE's XR mapping can explain a head turn
                        // even when the game publishes zero scene motion.
                        // Do not force a mismatching guide warp over that
                        // exact camera result. Moving guides still own the
                        // occlusion and fade solve below.
                        bool camera_explains = length(raw_backward) <= 0.1 &&
                            stable_error +
                                1.0 / 255.0 < disagreement;
                        // The game's vectors are trusted: away from a motion
                        // edge, warped samples that disagree are one surface
                        // whose shading changed - a fade, a flash - and their
                        // motion-compensated blend is the frame between.
                        output_color = saturate(camera_explains ? stable_midpoint : flow_midpoint);
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                        if (camera_explains) {
                            last_disagreement = min(last_disagreement,
                                stable_error);
                        }
#endif
                        // Background a leading edge is covering shows only in
                        // A. There the solve has no fixed point and alternates
                        // between the covered surface and the occluder. With
                        // depth available, pick the farther of the two
                        // alternating endpoints rather than relying on step
                        // parity (which lands on the occluder when the
                        // background moves faster than the foreground).
                        const bool outside_fovea = hybrid_layout && pixel_outside_fovea(pixel);
                        const bool splat_active = hybrid_layout && !outside_fovea && game_depth_available() &&
                            depth_splat_available() && repeated_capture_flag() == 0;
                        float b_near = (splat_active || (!camera_explains && solve_residual >= 0.5 &&
                            hybrid_layout && game_depth_available())) ? game_nearness(b_coordinate) : 0.0;
                        const float pair_p = disagreement > 0.0002
                            ? perceptual_error(previous_sample.color, current_sample.color)
                            : 0.0;
#ifdef XRFG_HYBRID_NO_FOVEATED_INSET
                        const float2 hybrid_out_ext = game_motion_output_rect().zw;
                        const bool high_res_foveated_periph =
                            (SynthesisFlags & (1u << 30u)) != 0u &&
                            (hybrid_out_ext.x * hybrid_out_ext.y) >= 16000000.0;
#else
                        const bool high_res_foveated_periph = false;
#endif
                        if (!camera_explains && solve_residual >= 0.5) {
                            float2 covered_displacement = last_displacement;
                            bool covered_resolved = false;
                            if (hybrid_layout && game_depth_available()) {
                                float prev_near = game_nearness(previous_step_endpoint);
                                if (prev_near < b_near) {
                                    covered_displacement = previous_step_displacement;
                                    b_near = prev_near;
                                }
                                float2 covered_a = pixel + synthesis_fraction() * covered_displacement;
                                if (!outside_fovea && depth_splat_available() && repeated_capture_flag() == 0 &&
                                    a_frame_occluded(covered_a, b_near, covered_displacement)) {
                                    // A at covered_a is occluded by a nearer
                                    // surface. Prefer B at covered_b when B is
                                    // unobstructed; when BOTH A and B are
                                    // occluded (e.g. wing in A, strut in B),
                                    // never stamp the Frame-A occluder onto the
                                    // background — use an unobstructed sample
                                    // at `pixel` itself instead.
                                    float2 covered_b = pixel - (1.0 - synthesis_fraction()) * covered_displacement;
                                    bool b_occluded = nearer(game_nearness(covered_b), b_near);
                                    if (!b_occluded) {
                                        CameraSample covered_current = sample_current_target(
                                            covered_b, Slice, ViewIndex);
                                        if (covered_current.valid >= 0.5) {
                                            output_color = saturate(covered_current.color);
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                                            last_disagreement = 0.0;
#endif
                                            covered_resolved = true;
                                        }
                                    } else {
                                        output_color = saturate(current_fallback.color);
                                        if (!nearer(game_nearness(pixel), b_near)) {
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                                            last_disagreement = 0.0;
#endif
                                        } else {
                                            // `pixel` itself is occluded in B; do not
                                            // keep an inherited 0.0 background agreement.
                                            last_disagreement = max(last_disagreement, 1.0);
                                        }
                                        covered_resolved = true;
                                    }
                                }
                            }
                            if (!covered_resolved) {
                                CameraSample covered = sample_previous_target(
                                    pixel + synthesis_fraction() * covered_displacement, Slice, ViewIndex);
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                                if (covered.valid >= 0.5) {
                                    output_color = saturate(covered.color);
                                    // No surface in B reaches this covered pixel.
                                    // A alone explains it; asking flow again can
                                    // replace that answer with the covering edge.
                                    last_disagreement = 0.0;
                                }
#else
                                if (covered.valid >= 0.5) output_color = saturate(covered.color);
#endif
                            }
                        } else if (!camera_explains && splat_active && disagreement > 0.0002 &&
                                   (a_frame_occluded(a_coordinate, b_near, last_displacement) ||
                                    ((disagreement > 0.02 || pair_p > 0.12) &&
                                     a_frame_occluded_graze(a_coordinate, b_near, last_displacement)))) {
                            // Trailing-edge disocclusion: a nearer surface
                            // occupied a_coordinate in Frame A, so A shows the
                            // occluder rather than this background surface.
                            // B alone explains it unless b_coordinate itself is
                            // grazing a nearer moving silhouette's AA fringe in
                            // B, in which case prefer an unoccluded `pixel` in B.
                            bool use_pixel_fallback = false;
                            [branch] if (disagreement > 0.02 &&
                                         b_frame_silhouette_graze_mask(b_coordinate) &&
                                         !nearer(game_nearness(pixel), b_near) &&
                                         !b_frame_silhouette_graze_mask(pixel)) {
                                use_pixel_fallback = true;
                            }
                            output_color = saturate(use_pixel_fallback ? current_fallback.color : current_sample.color);
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                            pre_occlusion_disagreement = max(compared, disagreement);
                            a_occluded_claimed = true;
                            last_disagreement = 0.0;
#endif
                        } else if (!camera_explains && splat_active &&
                                   (disagreement > 0.02 ||
                                    (disagreement > 0.0002 && pair_p > 0.10)) &&
                                   b_frame_silhouette_graze_mask(b_coordinate)) {
                            // Leading-edge AA fringe: b_coordinate landed within
                            // one guide texel of a nearer moving silhouette in B
                            // while Frame A at a_coordinate is unobstructed
                            // background. Keep A alone so Frame B's upscaled AA
                            // edge does not paint a 1-px silhouette ghost.
                            output_color = saturate(previous_sample.color);
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                            last_disagreement = 0.0;
#endif
                        } else if (!camera_explains &&
                                   (disagreement > 0.1 ||
                                    (splat_active && disagreement > 0.0002 && pair_p > 0.15)) &&
                                   repeated_capture_flag() == 0) {
                            // Where the motion is not uniform - a vector 16
                            // pixels away differs by a tenth of a pixel -
                            // disagreeing samples are two surfaces instead. A's
                            // is usually hidden behind what B shows, background
                            // a trailing edge uncovers, so B's warped sample
                            // stands in. On recorded game frames the tenth beat
                            // a whole pixel: steep but smooth motion, such as
                            // ground rushing past, gains from B's sample too.
                            float2 here = game_motion_texel(
                                pixel - (1.0 - synthesis_fraction()) * last_displacement);
                            bool motion_edge = false;
                            [loop] for (uint probe = 0; probe < 4; ++probe) {
                                float2 offset = probe == 0 ? float2(16, 0) : probe == 1 ? float2(-16, 0)
                                              : probe == 2 ? float2(0, 16) : float2(0, -16);
                                motion_edge = motion_edge ||
                                    length(game_motion_texel(pixel + offset) - here) > 0.1;
                            }
                            if (motion_edge) {
                                // With depth search active, trailing-edge A
                                // occlusions were already handled above. When
                                // coarse motion reads background on a leading-
                                // edge pixel whose full-res B depth is already
                                // nearer than an adjacent coarse texel, Frame A
                                // is unobstructed background — keep Frame A
                                // cleanly instead of stamping B's roof/edge rim
                                // or handing it to quarter-res flow.
                                bool leading_fg_rim = false;
                                if (splat_active) {
                                    const float2 coarse_step =
                                        game_motion_output_rect().zw / max(depth_splat_extent(), float2(1.0, 1.0));
                                    [loop] for (uint d = 0u; d < 4u && !leading_fg_rim; ++d) {
                                        const float2 nbr = b_coordinate + axis_offset(d, coarse_step);
                                        leading_fg_rim = nearer(b_near, game_nearness(nbr)) &&
                                            length(game_motion_texel(nbr) - here) < 1.5;
                                    }
                                }
                                if (leading_fg_rim) {
                                    output_color = saturate(previous_sample.color);
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                                    last_disagreement = 0.0;
#endif
                                } else {
                                    output_color = saturate(lerp(
                                        current_sample.color,
                                        lerp(previous_sample.color, current_sample.color, synthesis_fraction()),
                                        confidence));
                                }
                            }
                            // B's sample may in turn be background that B has
                            // already uncovered but a faster surface in front
                            // still covers at the generated instant. That
                            // surface is another solution of the solve, and the
                            // one whose own A and B samples agree is visible in
                            // both frames, so in front. It is looked for from at
                            // most XRFG_HYBRID_MAX_SURFACE_SOLVES starts on
                            // another surface, nearest first.
#ifndef XRFG_HYBRID_DEPTH_ONLY
#if XRFG_HYBRID_MAX_SURFACE_SOLVES == 1
                            bool found_ring_start = false;
                            float2 ring_start = pixel;
                            // With Depth Search active, `try_depth_splat_surface`
                            // already finds covering nearer/moving surfaces in O(1);
                            // skip the 32-tap spiral motion search.
                            [branch] if (motion_edge && !splat_active && !high_res_foveated_periph) {
                                [loop] for (uint radius_index = 0; radius_index < 4 && !found_ring_start; ++radius_index) {
                                    float radius = 4.0 * float(1u << radius_index);
                                    [loop] for (uint direction = 0; direction < 8 && !found_ring_start; ++direction) {
                                        float angle = float(direction) * 0.78539816;
                                        float2 start = pixel + radius * float2(cos(angle), sin(angle));
                                        if (length(game_motion_texel(start) - here) > 1.0) {
                                            ring_start = start;
                                            found_ring_start = true;
                                        }
                                    }
                                }
                            }
                            [branch] if (found_ring_start) {
                                float4 ring_color;
                                float ring_err;
                                if (try_ring_surface(
                                        pixel, ring_start, current_fallback.color,
                                        previous_coverage.coordinate, ring_color, ring_err)) {
                                    output_color = ring_color;
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                                    last_disagreement = min(last_disagreement, ring_err);
#endif
                                }
                            }
#else
                            uint solves = 0;
                            bool done = !motion_edge;
                            [loop] for (uint radius_index = 0; radius_index < 4 && !done; ++radius_index) {
                                float radius = 4.0 * float(1u << radius_index);
                                [loop] for (uint direction = 0; direction < 8 && !done; ++direction) {
                                    float angle = float(direction) * 0.78539816;
                                    float2 start = pixel + radius * float2(cos(angle), sin(angle));
                                    // A start on the same surface finds B's again.
                                    if (length(game_motion_texel(start) - here) > 1.0) {
                                        ++solves;
                                        float4 ring_color;
                                        float ring_err;
                                        if (try_ring_surface(
                                                pixel, start, current_fallback.color,
                                                previous_coverage.coordinate, ring_color, ring_err)) {
                                            output_color = ring_color;
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                                            last_disagreement = min(last_disagreement, ring_err);
#endif
                                            done = true;
                                        }
                                        done = done || solves >= XRFG_HYBRID_MAX_SURFACE_SOLVES;
                                    }
                                }
                            }
#endif
#endif
                        }
                        // Guard against bogus large motion vectors on stationary
                        // or swaying first-person viewmodels (hands/arms/guns in
                        // UE4+UEVR). Works with BOTH Depth Search ON and OFF
                        // without requiring GameDepth: when a large vector
                        // (>16 px) is not a trailing-edge A-occlusion yet fails
                        // to match Frame A at pixel+d0 perceptually (`mv_p > 0.15`),
                        // or when the pixel stayed near its Frame-A position
                        // (within +-2 px sway) while its vector or neighborhood
                        // disagrees, reject it to optical flow so dark linear-
                        // light surfaces cannot slip under kHybridAgreeThreshold.
                        bool escaped_stationary_fg = false;
#ifdef XRFG_HYBRID_EXPLAINED_SCORING
                        [branch] if (!camera_explains && hybrid_layout &&
                                     !high_res_foveated_periph && repeated_capture_flag() == 0 &&
                                     rgb_error(output_color, current_fallback.color) > 0.0002) {
                            const float3 cur_fb_p = perceptual_rgb(current_fallback.color);
                            const float rep_p = perceptual_diff(perceptual_rgb(output_color), cur_fb_p);
                            [branch] if (rep_p > 0.015) {
                                const float2 out_ext = game_motion_output_rect().zw;
                                const float res_scale = max(1.0, min(out_ext.x, out_ext.y) / 3304.0);
                                const float2 step0_displacement = step0_prev_coordinate - pixel;
                                const float step0_len = length(step0_displacement);
                                const float last_len = length(last_displacement);
                                const bool large_step0 = step0_len > 6.0 * res_scale;
                                const bool jumped_surface = !a_occluded_claimed && solve_residual < 0.5 &&
                                    last_len > 6.0 * res_scale &&
                                    length(last_displacement - step0_displacement) >
                                        max(4.0 * res_scale, 0.25 * max(step0_len, last_len));
                                [branch] if (large_step0 || solve_residual >= 0.5 || jumped_surface) {
                                    const float3 prev_px_p = perceptual_rgb(
                                        bilinear_previous_source(previous_coverage.coordinate, Slice));
                                    const float stay_p = perceptual_diff(prev_px_p, cur_fb_p);
                                    const float px_near = (splat_active && (stay_p < 0.08 || jumped_surface))
                                        ? game_nearness(pixel) : 0.0;
                                    const bool near_escaped = splat_active && stay_p < 0.08 &&
                                        nearer(px_near, b_near);
                                    const bool jumped_to_nearer_fg = splat_active && jumped_surface &&
                                        b_near > px_near * 1.12 + 1.0e-6;
                                    bool bogus_vector = false;
                                    // 1. A foreground surface covering `pixel` in both A and B
                                    //    (`stay_p < 0.08`, without sway taps) cannot become
                                    //    exposed far background (`near_escaped`) at the midpoint.
                                    //    Also catch the 1-depth-texel silhouette rim where
                                    //    coarse depth still reads near at `b_coordinate` while
                                    //    full-res color already reads the far gap behind fingers.
                                    if (near_escaped && stay_p < 0.08) {
                                        bogus_vector = true;
                                    } else if (splat_active && step0_len > 24.0 * res_scale &&
                                               stay_p < 0.06 && rep_p > 0.04) {
                                        const float2 dstep = min(
                                            out_ext / max(depth_splat_extent(), float2(1.0, 1.0)),
                                            float2(2.0, 2.0));
                                        [loop] for (uint d = 0u; d < 4u && !bogus_vector; ++d) {
                                            if (nearer(px_near, game_nearness(b_coordinate + axis_offset(d, dstep)))) {
                                                bogus_vector = true;
                                            }
                                        }
                                    }
                                    // 2. When the fixed-point solve jumped from `pixel` onto a
                                    //    different surface at `b_coordinate` (`jumped_surface`,
                                    //    works with Depth Search ON and OFF), verify that
                                    //    `b_coordinate` is not a stationary/swaying viewmodel
                                    //    with a bogus vector: if `b_coordinate` stayed in place
                                    //    across A and B, interval geometry requires `pixel` to
                                    //    show that surface in either A or B. Check `b_miss_both`
                                    //    first (zero texture fetches) before probing `b_coordinate`.
                                    const float3 cur_s_p = perceptual_rgb(current_sample.color);
                                    if (!bogus_vector && jumped_surface &&
                                        perceptual_diff(prev_px_p, cur_s_p) > 0.08 &&
                                        perceptual_diff(cur_fb_p, cur_s_p) > 0.08) {
                                        const MappedCoordinate b_mapped = map_target_to_source(
                                            b_coordinate, PreviousMappings[ViewIndex]);
                                        float b_stay_p = 1.0;
                                        if (b_mapped.valid >= 0.5) {
                                            b_stay_p = perceptual_diff(
                                                perceptual_rgb(bilinear_previous_source(
                                                    b_mapped.coordinate, Slice)),
                                                cur_s_p);
                                            b_stay_p = refine_sway_stay_error(
                                                b_mapped.coordinate, cur_s_p, b_stay_p,
                                                last_len / res_scale, 0.05, 0.06, Slice, ViewIndex);
                                        }
                                        if (b_stay_p < 0.06) {
                                            bogus_vector = true;
                                        }
                                    }
                                    // With Depth Search active, a moving non-stationary pixel
                                    // (`stay_p >= 0.08`) whose converged A/B pair agrees and
                                    // did not escape foreground depth needs no step0_prev XR
                                    // projection or sway taps.
                                    const bool ds_verified_moving = splat_active &&
                                        !near_escaped && !jumped_surface &&
                                        solve_residual < 0.5 && pair_p <= 0.025 && stay_p >= 0.08;
                                    MappedCoordinate step0_prev_mapped = (MappedCoordinate)0;
                                    float mv_p = 0.0;
                                    if (!bogus_vector && !ds_verified_moving && large_step0) {
                                        step0_prev_mapped = map_target_to_source(
                                            step0_prev_coordinate, PreviousMappings[ViewIndex]);
                                        mv_p = step0_prev_mapped.valid >= 0.5
                                            ? perceptual_diff(
                                                perceptual_rgb(bilinear_previous_source(
                                                    step0_prev_mapped.coordinate, Slice)),
                                                cur_fb_p)
                                            : 1.0;
                                        // On a real leading-edge AA fringe (`solve_residual >= 0.5`),
                                        // B[pixel] is closer to its own moving surface A[pixel+d0]
                                        // than to the background A[pixel] (`mv_p < stay_p`).
                                        // On a bogus viewmodel vector, either A[pixel+d0] misses
                                        // completely (`mv_p > 0.15`), or a converged dark warp
                                        // disagrees perceptually (`pair_p > 0.15`) even though linear
                                        // `rgb_error` slipped below `kHybridAgreeThreshold`.
                                        if (!a_occluded_claimed &&
                                            ((!jumped_to_nearer_fg && mv_p > 0.15 &&
                                              (solve_residual < 0.5 || mv_p > stay_p)) ||
                                             (solve_residual < 0.5 && pair_p > 0.15))) {
                                            bogus_vector = true;
                                        }
                                    }
                                    if (!bogus_vector && !ds_verified_moving &&
                                        (large_step0 || solve_residual >= 0.5)) {
                                        float near_stay_p = stay_p;
                                        // Skip sway taps when `a_occluded_claimed` (near_stay_p is
                                        // unused) or when a moving textured background pixel already
                                        // proved both its step0 vector and converged warp match A.
                                        const bool need_sway_taps = !a_occluded_claimed &&
                                            !(large_step0 && solve_residual < 0.5 &&
                                              mv_p <= 0.015 && pair_p <= 0.02);
                                        if (need_sway_taps) {
                                            near_stay_p = refine_sway_stay_error(
                                                previous_coverage.coordinate, cur_fb_p, near_stay_p,
                                                step0_len / res_scale, 0.04, 0.0, Slice, ViewIndex);
                                        }
                                        if (near_stay_p < 0.08) {
                                            if (!large_step0 && !a_occluded_claimed && !jumped_to_nearer_fg) {
                                                step0_prev_mapped = map_target_to_source(
                                                    step0_prev_coordinate, PreviousMappings[ViewIndex]);
                                                mv_p = step0_prev_mapped.valid >= 0.5
                                                    ? perceptual_diff(
                                                        perceptual_rgb(bilinear_previous_source(
                                                            step0_prev_mapped.coordinate, Slice)),
                                                        cur_fb_p)
                                                    : 1.0;
                                            }
                                            if (!a_occluded_claimed && !jumped_to_nearer_fg && mv_p > near_stay_p + 0.015) {
                                                bogus_vector = true;
                                            }
                                            // Catch dark sleeve-on-sleeve warps and false self-occlusion
                                            // (`a_occluded_claimed` from bogus Frame-A splats): if BOTH
                                            // `pixel` and the warped `b_coordinate` stayed stationary
                                            // while `output_color` disagrees with `pixel` and the warp
                                            // itself was occluded, non-converged, or mismatched.
                                            if (!bogus_vector && stay_p < 0.04 && rep_p > stay_p + 0.008 &&
                                                (a_occluded_claimed || solve_residual >= 0.5 || pair_p > 0.02)) {
                                                const CameraSample prev_at_b = sample_previous_target(
                                                    b_coordinate, Slice, ViewIndex);
                                                const float b_stay_p = prev_at_b.valid >= 0.5
                                                    ? perceptual_diff(perceptual_rgb(prev_at_b.color), cur_s_p)
                                                    : 1.0;
                                                if (b_stay_p < 0.04) {
                                                    bogus_vector = true;
                                                }
                                            }
                                            // Only probe foreground neighbours when `pixel` is truly
                                            // stationary (`stay_p < 0.04`) yet overwritten by a visibly
                                            // different ghost (`rep_p > stay_p + 0.015`). Smooth moving
                                            // sky/cloud/water gradients satisfy `rep_p <= stay_p` and
                                            // skip this 16-fetch neighborhood check completely.
                                            if (!bogus_vector && large_step0 && !a_occluded_claimed &&
                                                !jumped_to_nearer_fg &&
                                                stay_p < 0.04 && rep_p > stay_p + 0.015 && rep_p > 0.02) {
                                                const float2 pixel_mv = game_motion_texel(pixel);
                                                const float fg_step = 8.0 * res_scale;
                                                [loop] for (uint k = 0u; k < 4u && !bogus_vector; ++k) {
                                                    const float2 off = axis_offset(k, float2(fg_step, fg_step));
                                                    const float2 nbr = pixel + off;
                                                    if (length(game_motion_texel(nbr) - pixel_mv) < 2.0) {
                                                        CameraSample nb = sample_current_target(nbr, Slice, ViewIndex);
                                                        CameraSample na = sample_previous_image(
                                                            previous_coverage.coordinate + off, Slice, ViewIndex);
                                                        if (nb.valid >= 0.5 && na.valid >= 0.5) {
                                                            const float3 nb_p = perceptual_rgb(nb.color);
                                                            const float stay_k = perceptual_diff(
                                                                perceptual_rgb(na.color), nb_p);
                                                            if (stay_k < 0.08) {
                                                                CameraSample ma = sample_previous_image(
                                                                    step0_prev_mapped.coordinate + off,
                                                                    Slice, ViewIndex);
                                                                const float mv_k = ma.valid >= 0.5
                                                                    ? perceptual_diff(perceptual_rgb(ma.color), nb_p)
                                                                    : 1.0;
                                                                if (mv_k > stay_k + 0.015) {
                                                                    bogus_vector = true;
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    // When `pixel + mv` lands on a confirmed HUD stroke/bloom in
                                    // Frame A, Frame A at `step0_prev` is occluded by the HUD
                                    // rather than a bogus viewmodel vector. Checked only when
                                    // `bogus_vector` actually fired on a clean converged warp
                                    // (<0.5% of pixels, zero cost on no-HUD frames).
                                    [branch] if (bogus_vector && large_step0 &&
                                                 !near_escaped && !jumped_surface &&
                                                 !(solve_residual < 0.5 && pair_p > 0.15) &&
                                                 still_mask_available()) {
                                        uint gbits = still_mask_global_bits() & 3u;
                                        [branch] if (gbits != 0u) {
                                            bool on_hud = false;
                                            if ((gbits & 1u) != 0u && step0_prev_mapped.valid >= 0.5) {
                                                int2 st = still_mask_texel(step0_prev_mapped.coordinate);
                                                if ((still_mask_coarse(st >> 4, 0u) & 1u) != 0u) {
                                                    on_hud = still_mask_at_texel(st, kStillHelmet);
                                                }
                                            }
                                            if (!on_hud && (gbits & 2u) != 0u) {
                                                int2 st = still_mask_texel(step0_prev_coordinate);
                                                if ((still_mask_coarse(st >> 4, 0u) & 2u) != 0u) {
                                                    on_hud = still_mask_at_texel(st, kStillCockpit);
                                                }
                                            }
                                            if (on_hud) {
                                                bogus_vector = false;
                                            }
                                        }
                                    }
                                    if (bogus_vector) {
                                        escaped_stationary_fg = true;
                                        last_disagreement = 2.0;
                                    }
                                }
                            }
                        }
#endif
                        // 0.2 V505/V555: a nearer surface - a thin bar sweeping
                        // across background both frames show - can reach the
                        // pixel at the generated instant although the answer's
                        // samples agree, and the bar went missing from every
                        // generated frame. The splat names the nearest surface
                        // at this texel at this instant; where it is nearer than
                        // the answer by the margin, one solve from where it is
                        // in B, held to its own agreement.
                        if (splat_active && !escaped_stationary_fg) {
                            const float splat_pair_p = disagreement > 0.03 ? pair_p : 0.0;
                            run_splat_query = true;
                            splat_ref_near = b_near;
                            splat_allow_same_depth = !camera_explains &&
                                solve_residual < 0.5 && splat_pair_p > 0.15;
                            splat_base_disagreement = splat_pair_p;
                        }
                    }
                    } else if (use_game_motion_pipeline && length(raw_backward) > 0.1 &&
                               current_sample.valid >= 0.5) {
                        // Newly revealed viewport border (off-screen in Frame A,
                        // valid warped endpoint in Frame B): warp Frame B cleanly
                        // to the synthetic instant instead of snapping to unwarped
                        // Frame B or handing off to optical flow.
                        output_color = saturate(current_sample.color);
                        if (use_game_motion_pipeline) {
                            bool border_escaped_fg = false;
                            if (hybrid_layout && repeated_capture_flag() == 0) {
                                const float4 prev_at_pixel = bilinear_previous_source(
                                    previous_coverage.coordinate, Slice);
                                const float stay_p = perceptual_error(prev_at_pixel, current_fallback.color);
                                const float rep_p = perceptual_error(output_color, current_fallback.color);
                                const float alt_p = perceptual_error(output_color, prev_at_pixel);
                                border_escaped_fg = stay_p < 0.09 && rep_p > 0.03 && alt_p > 0.03;
                            }
                            last_disagreement = border_escaped_fg ? 2.0 : 0.0;
                        }
                    } else if (use_game_motion_pipeline && length(raw_backward) > 0.1 &&
                               previous_sample.valid >= 0.5) {
                        // Departing viewport border (scrolled off Frame B, valid
                        // warped endpoint in Frame A): keep warped Frame A only
                        // if the pixel's own motion vector actually matches Frame A
                        // (rejects bogus UE4 viewmodel vectors pushing b_coordinate
                        // off-screen and stamping sky over a gun/machete).
                        output_color = saturate(previous_sample.color);
                        if (use_game_motion_pipeline) {
                            bool border_escaped_fg = false;
                            if (hybrid_layout && repeated_capture_flag() == 0) {
                                const CameraSample mv_a = sample_previous_target(
                                    step0_prev_coordinate, Slice, ViewIndex);
                                const float mv_p = mv_a.valid >= 0.5
                                    ? perceptual_error(mv_a.color, current_fallback.color) : 1.0;
                                border_escaped_fg = mv_p > 0.15;
                            }
                            last_disagreement = border_escaped_fg ? 2.0 : 0.0;
                        }
                    } else if (!use_game_motion_pipeline && input_pose_compensated) {
                        // Do not stamp an unverified single-endpoint optical-flow
                        // warp when one endpoint leaves the viewport; fall back
                        // cleanly to head-pose reprojection at this pixel.
                        float4 stable_previous =
                            sample_previous_target(pixel, Slice, ViewIndex).color;
                        output_color = saturate(lerp(
                            stable_previous, current_fallback.color, synthesis_fraction()));
                    }
                } else if (use_game_motion_pipeline && hybrid_layout) {
                    // Signal direct optical-flow fallback (without blending) if
                    // the depth-splat rescue below does not find a valid nearer
                    // surface.
                    last_disagreement = 2.0;
                    float2 splat_iuv;
                    const bool allow_splat = !foveated_inset_only() ||
                        pixel_in_rect(pixel, inset_output_rect(), splat_iuv);
                    if (allow_splat && game_depth_available() && depth_splat_available() &&
                        repeated_capture_flag() == 0 && !pixel_outside_fovea(pixel)) {
                        run_splat_query = true;
                        splat_ref_near = game_nearness(pixel);
                    }
                }
                [branch] if (run_splat_query) {
                    float4 splat_color;
                    bool splat_candidate_present = false;
                    if (try_depth_splat_surface(
                            pixel,
                            splat_ref_near,
                            splat_allow_same_depth,
                            splat_base_disagreement,
                            last_displacement,
                            current_fallback.color,
                            previous_coverage.coordinate,
                            splat_color,
                            splat_candidate_present)) {
                        output_color = splat_color;
                        // Verified by depth and its own samples, so the hybrid
                        // keeps it: the flow, following the background, would
                        // take the bar back.
                        last_disagreement = 0.0;
                    } else if (a_occluded_claimed && splat_candidate_present) {
                        // DepthSplat expected a nearer moving surface here at
                        // time `t`, but the splat surface solve failed; release
                        // the zero-disagreement lock so optical flow can fill
                        // the hole instead of stamping raw Frame-B background.
                        last_disagreement = max(last_disagreement, pre_occlusion_disagreement);
                    }
                }
                }
            }
        }
    }
    return output_color;
}

// The same composition with NVIDIA's optical flow, under the flow settings of
// the Hybrid route: the OFXR engine's flow branch, quality and direction.
float4 synthesize_hybrid_nvidia(FullscreenVertex input, bool bidirectional, bool fast) {
    hybrid_layout = true;
    init_hybrid_frame_sizes();
    float4 vectors = synthesize_midpoint(input, 1.0, false, false, false, true, false);
    float vectors_disagreement = last_disagreement;
    float4 result = vectors;
    // Where the vectors explain both frames, the flow need not be asked.
    [branch] if (vectors_disagreement >= kHybridAgreeThreshold) {
        float4 flow = synthesize_midpoint(input, 1.0 / 32.0, true, bidirectional, fast, false,
            (SynthesisFlags & 4u) != 0u);
        result = vectors_disagreement > 1.5
            ? flow
            : lerp(flow, vectors, saturate(1.0 + (last_disagreement - vectors_disagreement) * 8.0));
    }
    return result;
}

float4 SynthesizeHybridNvidiaMidpointPS(FullscreenVertex input) : SV_Target {
    return synthesize_hybrid_nvidia(input, false, false);
}

#ifdef XRFG_DEPTH_SPLAT
// Native version of OFXR's fused BuildDepthSplat. A submission owns a
// single eye, full render-sized guides, and an identity camera mapping.
// The motion field already includes camera rotation and translation.
RWTexture2DArray<uint> DepthSplatOut : register(u1);
RWTexture2DArray<uint> GrazeMaskOut : register(u2);

[numthreads(8, 8, 1)]
void ClearDepthSplat(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= uint2(GameMotionRect.zw))) return;
    [loop] for (uint s = 0u; s <= depth_splat_outputs(); ++s) {
        DepthSplatOut[uint3(id.xy, s)] = 0u;
    }
}

groupshared float native_near[10][10];

[numthreads(8, 8, 1)]
void BuildDepthSplat(uint3 id : SV_DispatchThreadID,
                     uint3 tid : SV_GroupThreadID, uint3 gid : SV_GroupID) {
    const int2 extent = int2(GameMotionRect.zw);
    const int2 origin = int2(gid.xy) * 8 - 1;
    const bool inverted = (GameMotionPadding & 0x80000000u) != 0u;
    // Load the tile with a one-texel halo before returning padded lanes.
    for (uint i = tid.y * 8u + tid.x; i < 100u; i += 64u) {
        int2 loc = int2(i % 10u, i / 10u);
        int2 p = clamp(origin + loc, int2(0, 0), extent - 1);
        float z = GameDepth.Load(int4(p, 0, 0));
        native_near[loc.y][loc.x] = inverted ? z : 1.0 - z;
    }
    GroupMemoryBarrierWithGroupSync();
    if (any(id.xy >= uint2(extent))) return;

    float2 raw = GameMotionVectors.Load(int4(id.xy, 0, 0));
    float nearness = native_near[tid.y + 1u][tid.x + 1u];
    if (!all(isfinite(raw)) || !isfinite(nearness)) {
        GrazeMaskOut[uint3(id.xy, 0u)] = 0u;
        return;
    }
    float2 motion = raw * GameMotionScale + GameMotionJitterDelta;
    float magnitude = length(motion);
    if (magnitude > 2048.0) motion *= 2048.0 / magnitude;

    // Only the background side of a moving silhouette is grazed. A
    // static depth edge or a motion change on one surface is insufficient.
    bool grazed = false;
    [unroll] for (int dy = -1; dy <= 1; ++dy) {
        [unroll] for (int dx = -1; dx <= 1; ++dx) {
            if ((dx == 0 && dy == 0) || grazed) continue;
            float z = native_near[int(tid.y) + 1 + dy][int(tid.x) + 1 + dx];
            if (nearer(z, nearness)) {
                int2 p = clamp(int2(id.xy) + int2(dx, dy), int2(0, 0), extent - 1);
                float2 other = GameMotionVectors.Load(int4(p, 0, 0));
                grazed = all(isfinite(other)) && length((other - raw) * GameMotionScale) > 1.5;
            }
        }
    }
    GrazeMaskOut[uint3(id.xy, 0u)] = grazed ? 1u : 0u;

    const float priority = coverage_mask_depth_priority(nearness);
    if (nearness <= 1.0e-7 || uint(priority * 255.0) == 0u) return;
    const uint word = coverage_mask_word(motion, priority);
    const uint outputs = depth_splat_outputs();
    // Recover the unjittered centre, then move B back toward A in units
    // of splat texels. The final slice is always A, including still texels.
    float2 center = float2(id.xy) - GameMotionRect.xy;
    float2 delta = motion * GameMotionRect.zw / float2(Width, Height);
    uint first = dot(motion, motion) > 0.25 ? 0u : outputs;
    [loop] for (uint s = first; s <= outputs; ++s) {
        float t = s == outputs ? 0.0 : float(s + 1u) / float(outputs + 1u);
        int2 base = int2(floor(center + (1.0 - t) * delta));
        [unroll] for (uint k = 0u; k < 4u; ++k) {
            int2 p = base + int2(k & 1u, k >> 1u);
            if (all(p >= 0) && all(p < extent)) {
                InterlockedMax(DepthSplatOut[uint3(uint2(p), s)], word);
            }
        }
    }
}
#endif
