// OFXR Bridge, frame_synthesis.hlsl. See README.md for source and license.
Texture2DArray<float4> PreviousFrame : register(t0);
Texture2DArray<float4> CurrentFrame : register(t1);
Texture2D<int2> BackwardFlow : register(t2);

RWTexture2D<float4> NvidiaPreviousColor : register(u1);
RWTexture2D<float4> NvidiaCurrentColor : register(u2);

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

// Djules 08bcfc40 / V416: sRGB source views return linear light. Preserve
// linear filtering and composition; encode only the optical-flow pack output.
float4 pack_flow_input_color(float4 color) {
    float4 packed = saturate(color);
    if ((SynthesisFlags & 2u) != 0u) {
        float3 low = packed.rgb * 12.92;
        float3 high = 1.055 * pow(max(packed.rgb, 0.0), 1.0 / 2.4) - 0.055;
        packed.rgb = packed.rgb <= 0.0031308 ? low : high;
    }
    return packed;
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

float4 bilinear_previous_source(float2 coordinate, uint slice) {
    float2 bounded = clamp(
        coordinate,
        float2(0.0, 0.0),
        float2(float(Width - 1), float(Height - 1)));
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

float4 bilinear_current_source(float2 coordinate, uint slice) {
    float2 bounded = clamp(
        coordinate,
        float2(0.0, 0.0),
        float2(float(Width - 1), float(Height - 1)));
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

// Derive the uniform scale from the aligned OFA input width.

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

// The view whose target rectangle holds this pixel, for the pack, which runs
// per slice rather than per view. An array swapchain gives each view its own
// slice with the same rectangle, so among the views that contain the pixel
// the one on this slice wins; a double-wide has disjoint rectangles on one
// slice. 2 when no view claims the pixel.
uint pack_view_for_pixel(float2 target_coordinate, uint slice) {
    uint view = 2u;
    [unroll] for (uint v = 0; v < 2; ++v) {
        float4 rect = PreviousMappings[v].TargetRect;
        float2 minimum = rect.xy - 0.5;
        float2 maximum = rect.xy + rect.zw - 0.5;
        bool inside = rect.z > 0.0 && rect.w > 0.0 &&
            target_coordinate.x >= minimum.x && target_coordinate.y >= minimum.y &&
            target_coordinate.x <= maximum.x && target_coordinate.y <= maximum.y;
        if (inside && (view == 2u || v == slice)) {
            view = v;
        }
    }
    return view;
}

[numthreads(8, 8, 1)]
void PackNvidiaFlowInput(uint3 thread_id : SV_DispatchThreadID) {
    if (thread_id.x >= PackedWidth || thread_id.y >= PackedHeight) {
        return;
    }

    float4 previous_color = float4(0.0, 0.0, 0.0, 1.0);
    float4 current_color = float4(0.0, 0.0, 0.0, 1.0);
    uint slice = Slice;
    bool downscaled = PackedWidth < Width || PackedHeight < Height;
    // The previous frame reaches the engine warped into the current camera
    // through the OpenXR pose delta, so what it estimates is the residual
    // scene motion rather than the head rotation with the scene motion on
    // top. Head turns no longer exceed its search, its cost no longer reads
    // "large displacement" everywhere under rotation, and the previous
    // pair's vectors (temporal hints) stay small and correlated. The
    // composition reads the previous endpoint through the same mapping, so
    // the two agree by construction. Where this camera sees beyond the
    // previous frame, fill previous_color from current_color (zero residual)
    // instead of leaving a solid-black cliff that corrupts NVIDIA OFA's
    // pyramid and bleeds bogus vectors inward across the periphery/corners;
    // the composition already skips flow where previous_coverage.valid < 0.5.
    if ((SynthesisFlags & 4u) != 0u && slice < ArraySize) {
        float2 target_coordinate = downscaled
            ? (float2(thread_id.xy) + 0.5) / flow_input_scale() - 0.5
            : float2(thread_id.xy);
        if (target_coordinate.x < float(Width) &&
            target_coordinate.y < float(Height)) {
            current_color = downscaled
                ? bilinear_current_source(target_coordinate, slice)
                : CurrentFrame.Load(int4(int2(thread_id.xy), int(slice), 0));
            uint view_index = pack_view_for_pixel(target_coordinate, slice);
            if (view_index < 2u) {
                CameraSample previous = sample_previous_target(
                    target_coordinate, slice, view_index);
                previous_color = previous.valid >= 0.5
                    ? previous.color
                    : current_color;
            } else {
                previous_color =
                    bilinear_previous_source(target_coordinate, slice);
            }
        }
    } else if (slice < ArraySize && downscaled) {
        float2 source_coordinate =
            (float2(thread_id.xy) + 0.5) / flow_input_scale() - 0.5;
        previous_color = bilinear_previous_source(source_coordinate, slice);
        current_color = bilinear_current_source(source_coordinate, slice);
    } else if (thread_id.x < Width && slice < ArraySize &&
               thread_id.y < Height) {
        previous_color = PreviousFrame.Load(
            int4(int2(thread_id.xy), int(slice), 0));
        current_color = CurrentFrame.Load(
            int4(int2(thread_id.xy), int(slice), 0));
    }
    NvidiaPreviousColor[thread_id.xy] = pack_flow_input_color(previous_color);
    NvidiaCurrentColor[thread_id.xy] = pack_flow_input_color(current_color);
}

float2 load_backward_flow_clamped(
    int2 coordinate,
    int2 minimum,
    int2 maximum) {
    return float2(BackwardFlow.Load(int3(clamp(coordinate, minimum, maximum), 0)));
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

float rgb_error(float4 a, float4 b) {
    float3 difference = abs(a.rgb - b.rgb);
    return max(difference.r, max(difference.g, difference.b));
}

struct FullscreenVertex {
    float4 position : SV_Position;
};

FullscreenVertex FullscreenTriangleVS(uint vertex_id : SV_VertexID) {
    FullscreenVertex output;
    float2 position = vertex_id == 0 ? float2(-1.0, -1.0)
                     : vertex_id == 1 ? float2(-1.0, 3.0)
                                      : float2(3.0, -1.0);
    output.position = float4(position, 0.0, 1.0);
    return output;
}

static float last_disagreement = 1.0;
float panel_error(CameraSample a,CameraSample b) {
    return a.valid>=.5 && b.valid>=.5 ? max(rgb_error(a.color,b.color),abs(a.color.a-b.color.a)) : 1.e6;
}
void consider_panel_motion(float2 pixel,float2 motion,float t,inout float error,inout float4 best) {
    CameraSample a=sample_previous_target(pixel+motion*t,Slice,ViewIndex);
    CameraSample b=sample_current_target(pixel-motion*(1-t),Slice,ViewIndex);
    float e=panel_error(a,b);
    if(e+1./255.<error){error=e;best=lerp(a.color,b.color,t);}
}
float4 synthesize_panel(float2 pixel,float value_scale,bool nvidia) {
    const float t=synthesis_fraction();
    float2 motion=repeated_capture_flag()!=0?float2(0,0):flow_for_pixel(pixel,Slice,ViewIndex,value_scale,nvidia);
    CameraSample a=sample_previous_target(pixel+motion*t,Slice,ViewIndex);
    CameraSample b=sample_current_target(pixel-motion*(1-t),Slice,ViewIndex);
    float error=panel_error(a,b);
    float4 best=lerp(a.color,b.color,t);
    if(repeated_capture_flag()==0 && error>2./255.) {
        CameraSample still_a=sample_previous_target(pixel,Slice,ViewIndex);
        CameraSample still_b=sample_current_target(pixel,Slice,ViewIndex);
        float still_error=panel_error(still_a,still_b);
        if(still_error+1./255.<error){error=still_error;best=lerp(still_a.color,still_b.color,t);}
        // Raster UI edges often move in whole texels. Keep the fractional
        // estimate unless the neighbouring integer estimate actually agrees
        // better in both colour and alpha; never quantize all panel motion.
        consider_panel_motion(pixel,round(motion),t,error,best);
        static const float2 directions[8]={float2(1,0),float2(-1,0),float2(0,1),float2(0,-1),
            float2(.7071,.7071),float2(-.7071,.7071),float2(.7071,-.7071),float2(-.7071,-.7071)};
        static const float reach[4]={6,12,24,40};
        float2 tried[3]={motion,float2(0,0),float2(1.e6,1.e6)};
        for(uint ring=0;ring<4&&error>2./255.;++ring)for(uint direction=0;direction<8;++direction) {
            float2 candidate=flow_for_pixel(pixel+directions[direction]*reach[ring],Slice,ViewIndex,value_scale,nvidia);
            if(length(candidate)<.5 || length(candidate-tried[0])<.5 ||
                length(candidate-tried[1])<.5 || length(candidate-tried[2])<.5)continue;
            tried[2]=tried[1];tried[1]=candidate;
            consider_panel_motion(pixel,candidate,t,error,best);
            if(error>2./255. && length(candidate-round(candidate))>.05)
                consider_panel_motion(pixel,round(candidate),t,error,best);
        }
    }
    last_disagreement=error;return saturate(best);
}

float4 synthesize_midpoint(FullscreenVertex input, bool input_pose_compensated) {
    const float flow_value_scale = 1.0 / 32.0;
    const bool use_nvidia_cost = true;
    float4 output_color = float4(0.0, 0.0, 0.0, 1.0);
    uint2 integer_pixel = uint2(input.position.xy);
    bool in_bounds = integer_pixel.x < Width && integer_pixel.y < Height &&
        Slice < ArraySize;
    OutputSource source = output_source(float2(integer_pixel));
    if (in_bounds && source.from_previous) {
        output_color = saturate(source.previous);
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
        if (previous_coverage.valid >= 0.5) {
            float2 raw_backward;
            CameraSample previous_sample, current_sample;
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
            previous_sample = sample_previous_target(
                pixel + residual_backward * synthesis_fraction(), Slice, ViewIndex);
            current_sample = sample_current_target(
                pixel - residual_backward * (1.0 - synthesis_fraction()),
                Slice,
                ViewIndex);
            if (previous_sample.valid >= 0.5 && current_sample.valid >= 0.5) {
                float4 flow_midpoint = lerp(
                    previous_sample.color, current_sample.color, synthesis_fraction());
                float disagreement = max(
                    abs(previous_sample.color.r - current_sample.color.r),
                    max(
                        abs(previous_sample.color.g - current_sample.color.g),
                        abs(previous_sample.color.b - current_sample.color.b)));
                float4 stable_previous =
                    sample_previous_target(pixel, Slice, ViewIndex).color;
                float4 stable_midpoint = lerp(
                    stable_previous, current_fallback.color, synthesis_fraction());
                float stable_error = rgb_error(stable_previous, current_fallback.color);
                // Optical flow is not trusted as the game's vectors
                // are. Whichever explains both frames better is taken:
                // the flow, or the camera alone - a still scene under a
                // turning head. The flow keeps a tie. On recorded game
                // frames this beat the flow's own confidence measures -
                // NVIDIA's cost, the fast preset's endpoint check and
                // the forward flow's consistency - which all leaned on
                // the camera-only blend where the game had moved.
                float confidence = saturate(1.0 +
                    (stable_error - disagreement) * 8.0);
                output_color = saturate(lerp(stable_midpoint, flow_midpoint, confidence));
            } else if (input_pose_compensated) {
                // Do not stamp an unverified single-endpoint optical-flow
                // warp when one endpoint leaves the viewport; fall back
                // cleanly to head-pose reprojection at this pixel.
                float4 stable_previous =
                    sample_previous_target(pixel, Slice, ViewIndex).color;
                output_color = saturate(lerp(
                    stable_previous, current_fallback.color, synthesis_fraction()));
            }
        }
    }
    return output_color;
}

// The NVIDIA variants read flow in signed S10.5 fixed point, and from a
// previous input the pack warped into the current camera (PackNvidiaFlowInput).
float4 SynthesizeNvidiaMidpointPS(FullscreenVertex input) : SV_Target {
    if((SynthesisFlags&128u)!=0u)return synthesize_panel(floor(input.position.xy),1.0/32.0,true);
    return synthesize_midpoint(input, (SynthesisFlags & 4u) != 0u);
}
