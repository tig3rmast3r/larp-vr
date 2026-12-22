float4 current_history_transform(float4 p, uint first);
bool history_ray_unchanged(float2 ndc, float z);

// A tracked third-person character can look camera-locked even after its
// silhouette has moved. Project the *candidate* (not the background) into
// the current real eye. Only a clear view of a farther surface disproves it.
// Leave genuinely near hands/weapons, occluded rays and missing data alone.
bool larp_departed_foreground(float2 ndc, float z, float2 offset, bool stereo, out float2 donor) {
    bool departed = false;
    donor = 0;
    [unroll] do {
        if (!(z > SkyDepth && z < LockedDepth) || !original_is_adjacent()) break;
        if (history_ray_unchanged(ndc,z) && length(offset) <= 1) break;
        const float4 q = mul(float4(ndc,z,1), BackwardSource);
        if (!all(isfinite(q)) || q.w <= 1e-8) break;
        const float2 p = (q.xy/q.w * float2(.5,-.5) + .5) * DepthSize - SourceDejitter;
        const float cutoff = (q.z/q.w) / EdgeRatio - FarDepth;
        if (cutoff <= SkyDepth || any(p < 1.5) || any(p >= float2(DepthSize)-1.5)) break;
        // Prefer a real stereo hit over a contradicted 2x2 history sample.
        // Before opening a new hole require an extra texel of clearance.
        const float2 uv = (floor(p - .5) + 1) / float2(DepthSize);
        const float4 center = SourceDepth.GatherRed(LinearClamp,uv);
        if (!all(center > 0 && center < cutoff)) break;
        if (stereo) { departed = true; break; }
        const float4 a = SourceDepth.GatherRed(LinearClamp,uv,int2(-1,-1));
        const float4 b = SourceDepth.GatherRed(LinearClamp,uv,int2( 1,-1));
        const float4 c = SourceDepth.GatherRed(LinearClamp,uv,int2(-1, 1));
        const float4 d = SourceDepth.GatherRed(LinearClamp,uv,int2( 1, 1));
        const bool clear = all(a > 0 && a < cutoff) && all(b > 0 && b < cutoff) &&
                           all(c > 0 && c < cutoff) && all(d > 0 && d < cutoff);
        departed = clear;
        const float4 hi = max(max(a,b),max(c,d));
        const float4 lo = min(min(a,b),min(c,d));
        if (clear && max(max(hi.x,hi.y),max(hi.z,hi.w)) <=
                        min(min(lo.x,lo.y),min(lo.z,lo.w)) * EdgeRatio + FarDepth)
            donor = q.xy/q.w * float2(.5,-.5) + .5;
    } while (false);
    return departed;
}

// A depth edge in the old eye may belong entirely to the background.
// The current eye cannot validate either side through a nearer occluder.
// Require the centre tap itself to be covered, not a neighbour across the edge.
bool larp_covered(float2 ndc, float z) {
    const float4 q = mul(float4(ndc,z,1), BackwardSource);
    const float2 uv = q.xy / max(q.w,1e-8) * float2(.5,-.5) + .5;
    const int2 t = int2(floor(uv * DepthSize - SourceDejitter));
    const float surface = SourceDepth.Load(int3(clamp(t,0,int2(DepthSize)-1),0));
    return all(isfinite(q)) && q.w > 1e-8 && all(t >= 0) && all(t < int2(DepthSize)) &&
           isfinite(surface) && surface > max(0,q.z/q.w) * 1.18 + FarDepth;
}

bool larp_hidden_history(float2 ndc, uint word, float2 matched, float near_z,
                         out float2 previous_uv) {
    previous_uv = 0;
    bool keep = false;
    [unroll] do {
        const uint required = 4u | 256u | 512u | 262144u;
        const float z = asfloat(word & ~3u);
        if ((Flags & required) != required || (Flags & (4096u | 8192u)) != 0 ||
            (word & HistoryLockedBit) != 0 || !original_is_adjacent() ||
            SceneState[uint2(4,0)] == 0 || z >= LockedDepth || near_z >= LockedDepth) break;
        if (!larp_covered(ndc,z)) break;
        const float4 old = mul(float4(ndc,z,1), BackwardHistory);
        if (!all(isfinite(old)) || old.w <= 1e-8) break;
        previous_uv = old.xy/old.w * float2(.5,-.5) + .5;
        if (any(previous_uv < 0) || any(previous_uv >= 1)) break;
        // HistoryOffset has 1/8-depth-texel granularity. Compare the selected
        // sample to the predicted camera warp, never to an unwarped screen XY.
        const float2 error = (previous_uv - matched / float2(DepthSize)) * ColorSize;
        if (length(error) > .25) break;
        if (near_z > 0) {
            if (!larp_covered(ndc,near_z)) break;
            const float4 edge = mul(float4(ndc,near_z,1), BackwardHistory);
            if (!all(isfinite(edge)) || edge.w <= 1e-8 ||
                length((edge.xy/edge.w - old.xy/old.w) * .5 * ColorSize) > .25) break;
        }
        keep = true;
    } while (false);
    return keep;
}

// Only rescue an already matched sample vetoed by the history halo test.
// A missing foreground splat can be a jitter phase, not a moving edge.
// Check both depths for camera travel, then test the current foreground
// in the *source* eye, accounting for its own stereo disparity.
bool larp_still_edge(float2 ndc, float2 depth_pixel, float2 at_scene, uint word,
                     float z, float foreground, float2 toward) {
    bool still = false;
    LARP_GATE(1u);
    [unroll] do {
        // History first, current motion, adjacent N1 and colour-aligned vectors.
        const uint required = 4u | 256u | 512u | 262144u;
        if ((Flags & required) != required || (Flags & (4096u | 8192u)) != 0 ||
            (word & HistoryLockedBit) != 0 || !original_is_adjacent() ||
            SceneState[uint2(4,0)] == 0 || z <= SkyDepth) break;

        const float2 scale = float2(ColorSize) / float2(DepthSize);
        const float tolerance = 0.125; // output pixels, also covers half-float roundoff
        LARP_GATE(2u);
        if (length((at_scene - depth_pixel) * scale) > tolerance) break;
        LARP_GATE(3u);
        const float4 bg = mul(float4(ndc,z,1), BackwardHistory);
        const float4 fg = mul(float4(ndc,foreground,1), BackwardHistory);
        if (!all(isfinite(bg)) || !all(isfinite(fg)) || bg.w <= 1e-8 || fg.w <= 1e-8 ||
            length((bg.xy/bg.w - ndc) * 0.5 * float2(ColorSize)) > tolerance ||
            length((fg.xy/fg.w - ndc) * 0.5 * float2(ColorSize)) > tolerance) break;

        // Look just inside the occluder, away from mixed edge texels.
        LARP_GATE(4u);
        if (length(toward) < 0.25) break;
        const float2 probe = floor(at_scene - HistoryDejitter) + 0.5 + HistoryDejitter +
                             toward + normalize(toward);
        const float2 uv = probe / float2(DepthSize);
        const float4 src = mul(float4(uv * float2(2,-2) + float2(-1,1), foreground, 1), BackwardSource);
        if (!all(isfinite(src)) || src.w <= 1e-8) break;
        const int2 t = int2(floor((src.xy/src.w * float2(.5,-.5) + .5) * DepthSize - SourceDejitter));
        if (any(t < 0) || any(t >= int2(DepthSize))) break;
        const float depth = SourceDepth.Load(int3(t,0));
        const float expected = src.z/src.w;
        if (!isfinite(depth) || depth <= SkyDepth || depth >= LockedDepth ||
            abs(depth - expected) > DepthTolerance * max(depth, expected) + FarDepth) break;

        // Compare the raw N1 vector against the exact source -> old peer camera.
        // The LARP field is colour-aligned. Jitter affects addresses only.
        LARP_GATE(5u);
        uint w = 0, h = 0; AdjacentMotion.GetDimensions(w,h);
        const int2 address = t + int2(CurrentHistoryData[15].xy);
        if (any(address < 0) || any(address >= int2(w,h))) break;
        const float2 raw = AdjacentMotion.Load(int3(address,0));
        if (!all(isfinite(raw)) || any(abs(raw) >= 65504)) break;
        const float2 here = float2(t) + .5 + SourceDejitter;
        const float2 xy = here / float2(DepthSize) * float2(2,-2) + float2(-1,1);
        const float4 old = current_history_transform(float4(xy,depth,1), 0);
        if (!all(isfinite(old)) || old.w <= 1e-8) break;
        const float2 camera = (old.xy/old.w - xy) * float2(.5,-.5) * DepthSize;
        const float2 residual = raw * CurrentHistoryData[14].xy - camera;
        still = length(residual * scale) <= tolerance;
        LARP_GATE(still ? 7u : 6u);
    } while (false);
    return still;
}

// Only change the reference for a rotation about the viewer. During a
// chase-camera orbit, translation can cancel the turn on the subject.
// Compare the center ray's angular shift with the translation term at the
// existing near-object distance. Include forward travel in that bound.
bool larp_turn_in_place() {
    const float2 turn = BackwardHistory[3].xy;
    const float3 travel = BackwardHistory[2].xyw*LockedDepth;
    const float2 pixels = .5*turn*float2(DepthSize);
    return dot(pixels,pixels) > 1.0 && dot(turn,turn) > 4.0*dot(travel,travel);
}

// A depth match can still cross a moving contour. A rolling tire and
// the bumper above it, for instance, can be at nearly identical depths.
// Only arbitrate a displaced sample against a real, visible stereo hit.
// Occlusions without such a hit and the near/cabin path remain untouched.
bool larp_crossed_contour(float2 source_at, float z, float history_z,
                          float2 ndc, float2 donor,
                          float3 stereo, float3 history, bool fringe, bool tracked) {
    bool crossed = false;
    [unroll] do {
        const uint required = 256u | 512u;
        if ((Flags & required) != required || !original_is_adjacent()) break;
        if (min(z,history_z) <= SkyDepth || max(z,history_z) >= LockedDepth) break;
#ifdef XRFG_LARP_CABIN
        if (cabin_depth(z) || cabin_depth(history_z)) break;
#endif
        const float3 third = 1.0 / 3.0;
        const float gap = dot(abs(stereo-history),third);
        [branch] if (gap <= 4 * ArbiterGap) break;
        // Compare both samples in the previous orientation of this eye.
        // The ray at infinity removes view rotation without applying world
        // translation to a followed object such as the player's vehicle.
        float2 uv = ndc*float2(.5,-.5)+.5;
        [branch] if (larp_turn_in_place()) {
            const float4 ray = mul(float4(ndc,0,1),BackwardHistory);
            if (!all(isfinite(ray)) || ray.w <= 1e-8) break;
            uv = ray.xy/ray.w*float2(.5,-.5)+.5;
            if (any(uv<0) || any(uv>=1)) break;
        }
        const float2 target = uv*float2(DepthSize);
        const float2 shift = donor-target;
        if (dot(shift,shift) <= 1.0) break;
        const float3 local = sample_nearest(HistoryColor,uv).rgb;
        const float agreement = dot(abs(local-stereo),third);
        const float mismatch = min(gap,dot(abs(local-history),third));
        const bool agrees = agreement + ArbiterGap < mismatch;
        // A tracked contour may lie just beyond the stereo silhouette
        // after depth quantization. Check for a depth step in this eye.
        if (agrees && fringe) { crossed = true; break; }
        [branch] if (agrees && tracked) {
            const int2 last = int2(DepthSize)-1;
            const int2 here = clamp(int2(floor(target-HistoryDejitter)),0,last);
            const int2 there = clamp(int2(floor(donor-HistoryDejitter)),0,last);
            const float za = HistoryDepth.Load(int3(here,0));
            const float zb = HistoryDepth.Load(int3(there,0));
            if (min(za,zb)>SkyDepth && abs(za-zb)>DepthTolerance*max(za,zb)+FarDepth) {
                crossed = true; break;
            }
        }
        // At similar depths require a velocity jump of at least one
        // texel and a quarter of the displacement. Compare both endpoints
        // in the same adjacent field to cancel their common stereo shift.
        const int2 a = int2(floor(source_at-SourceDejitter));
        const int2 b = int2(floor(source_at+shift-SourceDejitter));
        if (any(a<0) || any(b<0) || any(a>=int2(DepthSize)) || any(b>=int2(DepthSize))) break;
        const int2 crop = int2(CurrentHistoryData[15].xy);
        const float2 m = AdjacentMotion.Load(int3(a+crop,0));
        const float2 n = AdjacentMotion.Load(int3(b+crop,0));
        if (!all(isfinite(m)) || !all(isfinite(n)) || any(max(abs(m),abs(n))>=65504)) break;
        const float2 delta = (m-n)*CurrentHistoryData[14].xy;
        if (dot(delta,delta) <= max(1.0,0.0625*dot(shift,shift))) break;
        // A rotating surface may also translate slightly. Check whether
        // this eye saw the stereo color nearby, before the motion lookup
        // crossed onto the adjacent surface.
        crossed = agrees;
        [branch] if (!agrees && dot(shift,shift)>9.0) {
            const float2 nearby = (target+1.5*normalize(shift))/float2(DepthSize);
            const float3 support = sample_nearest(HistoryColor,nearby).rgb;
            crossed = dot(abs(support-stereo),third) + ArbiterGap < gap * .5;
        }
    } while (false);
    return crossed;
}
