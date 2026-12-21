// Only unresolved runs containing rejected foreground come here. The other
// eye sometimes sees the road through a very narrow gap between arm and body.
// Never mirror across that gap onto the other side of the silhouette.
bool larp_fill_tap(int2 p, float z) {
    uint v = Resolved.Load(int3(p,0));
    uint tag = v & 3u;
    float d = asfloat(v & ~3u);
    return (tag == TagStereo || tag == TagHistory) &&
           abs(d-z) <= max(d,z) * .10 + FarDepth;
}

bool larp_moved_fill(int x, int y, int left, int right, float zl, float zr, float4 donor, out float4 fill) {
    fill = 0;
    bool valid = false;
    [unroll] do {
        const int gap = right-left-1;
        if (gap < 3 || gap > 128 || max(zl,zr) >= LockedDepth) break;
        const uint mid = Resolved.Load(int3((left+right)>>1,y,0));
        const float z = min(zl,zr);
        if (z <= SkyDepth) break;
        const bool same = max(zl,zr) <= z * EdgeRatio + FarDepth;
        const int side = zl > zr ? 1 : -1;
        const int edge = side > 0 ? right : left;
        const int dist = abs(x-edge)-1;
        // Prefer a stable exposed patch to folding a narrow strip repeatedly.
        if (gap >= 12 && donor.a > 0) {
            fill = donor;
            valid = true; break;
        }
        const uint inner = Resolved.Load(int3(edge-side*(gap-(gap>>2)),y,0));
        if ((mid & 3u) != TagMoved && (inner & 3u) != TagMoved) break;
        if (same) {
            // Both ends are on the same foreground surface. A ray
            // through a pinhole above or below it is not a background donor.
            if (z < .8 * asfloat(max(mid,inner) & ~3u)) break;
            const int a = larp_fill_tap(int2(left-2,y),zl) ? left-2 : left;
            const int b = larp_fill_tap(int2(right+2,y),zr) ? right+2 : right;
            fill = lerp(Warped.Load(int3(a,y,0)), Warped.Load(int3(b,y,0)),
                        float(x-left) / float(right-left));
            valid = true; break;
        }
        // Skip the AA fringe. Bound the mirror to the contiguous background.
        int last = 0;
        [loop] for (int i=1; i<=min(dist+3,64); ++i) {
            if (!larp_fill_tap(int2(edge+side*i,y),z)) break;
            last = i;
        }
        if (last < 2) {
            if (gap > 16 || z < .7 * max(zl,zr)) break;
            fill = Warped.Load(int3(edge,y,0));
            valid = true; break;
        }
        const int start = min(3,last>>1);
        const int span = last-start;
        const int k = start + span - abs(int(uint(dist) % uint(2*span))-span);
        fill = Warped.Load(int3(edge+side*k,y,0));
        valid = true;
    } while (false);
    return valid;
}
