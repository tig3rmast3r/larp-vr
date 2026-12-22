// AER, first-person vehicle. Adapted from the robust fit in
// vr-package/osr/src/adapter/cabin.hlsli. The samples here span N to N-2
// in the same eye. SR and Alternate Hybrid can sample the same result.
#define RS "RootConstants(num32BitConstants=42, b0), DescriptorTable(SRV(t0, numDescriptors=3), UAV(u0, numDescriptors=2))"

cbuffer PC : register(b0) {
    row_major float4x4 m_true;   // current -> previous same-eye clip
    row_major float4x4 m_back;   // previous same-eye -> current clip
    uint ren_w;
    uint ren_h;
    float mv_scale_x;
    float mv_scale_y;
    float locked_depth;        // 0.60 m in reversed Z
    float far_depth;           // 1.35 m in reversed Z
    float2 jitter;             // current raster -> resolved, render pixels
    float2 history_offset;     // current jitter minus previous jitter
};

Texture2D<float2> base_mv : register(t0);
Texture2D<float4> curr_flow : register(t1); // raw pixel motion, depth, valid
Texture2D<float4> prev_flow : register(t2);
RWTexture2D<float2> hybrid_mv : register(u0);
RWTexture2D<uint> model : register(u1);     // mode or four packed float2s

static const uint CabinWorld = 0x7f800000u;
static const uint CabinStationary = 0x7f800001u;
static const uint CabinUnknown = 0x7f800002u;
// Fitted offsets are bounded by 0.35. Half-float bit 14 of the
// constant X offset is free, including in the three sentinel words.
static const uint CabinLocalBit = 0x4000u;

bool cabin_depth(float z) {
    return far_depth > 0 && locked_depth > far_depth && z >= far_depth && z <= 1;
}

uint cabin_pack(float2 a) { return f32tof16(a.x) | (f32tof16(a.y)<<16u); }
float2 cabin_coeff(uint i) {
    uint v = model[uint2(i,0)];
    if(i==0u) v &= ~CabinLocalBit;
    return float2(f16tof32(v & 65535u), f16tof32(v >> 16u));
}
float2 cabin_uv(float4 q) { return q.xy/q.w * float2(.5,-.5)+.5; }
float4 cabin_clip(float2 uv, float z) { return float4((uv-.5)*float2(2,-2),z,1); }

// Both raw fields describe resolved images. Only the address used to
// follow the first field into the middle raster needs a jitter offset.
bool cabin_match(float2 raster, float4 cur, float2 size, out float2 mv, out float dz) {
    mv=0;
    dz=1;
    const float2 mid=raster+cur.xy+history_offset;
    bool valid=false;
    if(cur.w>=.5 && all(isfinite(mid)) && all(mid>=0) && all(mid<size)) {
        const float4 prior=prev_flow.Load(int3(int2(mid),0));
        if(prior.w>=.5 && cabin_depth(prior.z)) {
            dz=abs(prior.z-cur.z)/max(prior.z,cur.z);
            mv=cur.xy+prior.xy;
            const float2 at=raster+jitter+mv;
            valid=dz<=.22 && all(isfinite(mv)) && all(at>=0) && all(at<size);
        }
    }
    return valid;
}

groupshared float4 CabA[64], CabB[64], CabC[64], CabD[64], CabE[64];
groupshared uint2 CabVotes[64];
groupshared float2 CabEnergy[64];
groupshared float4 CabLocalX[64], CabLocalY[64];
groupshared uint CabLocal;
groupshared float2 CabPrior[4];
groupshared float CabSupport;

// A parked interior follows the world camera. A dashboard moving with
// the camera can be stationary in the image. Otherwise fit the residual
// after undoing the old eye's rotation, as a function of XY and inverse Z.
void cabin_fit(uint lane, bool refine) {
    float4 a=0,b=0,c=0,d=0,e=0;
    uint2 votes=0;
    float2 energy=0;
    float4 localX=0,localY=0;
    const float2 size=float2(ren_w,ren_h);
    const uint count=(!refine || CabSupport>0) ? 576u : 0u;
    [loop] for(uint i=lane;i<count;i+=64) {
        const int2 t=int2((float2(i%32u,i/32u)+.5)/float2(32,18)*size);
        const float4 cur=curr_flow.Load(int3(t,0));
        if(!cabin_depth(cur.z)) continue;
        const float2 raster=float2(t)+.5;
        float2 mv;
        float dz;
        if(!cabin_match(raster,cur,size,mv,dz)) continue;
        const float2 uv=(raster+jitter)/size;
        const float2 at=raster+jitter+mv;
        const float4 ray=mul(cabin_clip(at/size,0),m_back);
        if(!all(isfinite(ray)) || ray.w<=1e-6) continue;
        const float4 world=mul(cabin_clip(uv,cur.z),m_true);
        votes.x+=uint(world.w>1e-6 && length(cabin_uv(world)*size-at)<1.25);
        votes.y+=uint(length(mv)<1.25);
        // The driver can be looking straight ahead while the vehicle
        // turns. Compare the observed motion in cabin coordinates with
        // the residual after undoing the full world-camera rotation.
        const float2 localMotion=mv/size;
        const float2 rotated=cabin_uv(ray)-uv;
        const float2 dl=localMotion*size, dr=rotated*size;
        energy+=float2(dot(dl,dl),dot(dr,dr));
        const float2 residual=(refine && CabLocal!=0) ? localMotion : rotated;
        const float4 w=float4(1,uv-.5,min(cur.z/locked_depth,4)-1);
        float weight=1;
        if(refine) {
            // A hand crossing the wheel should not move the dashboard.
            const float2 err=(CabPrior[0]+w.y*CabPrior[1]+w.z*CabPrior[2]+w.w*CabPrior[3]-residual)*size;
            weight=rcp(1+dot(err,err)/16);
        }
        // Both candidate fits share a normal matrix on the first pass.
        // Only the winning fit needs the second, robust weighting pass.
        if(!refine) {
            localX+=w*localMotion.x;
            localY+=w*localMotion.y;
        }
        float4 v=w*weight;
        // Upper triangle of the normal matrix. The unused entries below
        // the diagonal hold the two remaining RHS cross products.
        a+=v;
        b+=float4(v.z*residual.x,v.y*w.yzw);
        c+=float4(v.z*residual.y,0,v.z*w.zw);
        d+=float4(v.w*residual,0,v.w*w.w);
        e+=float4(residual.xx,residual.yy)*v.xyxy;
    }
    if(!refine) {
        CabEnergy[lane]=energy;
        CabLocalX[lane]=localX;
        CabLocalY[lane]=localY;
    }
    CabA[lane]=a;CabB[lane]=b;CabC[lane]=c;CabD[lane]=d;CabE[lane]=e;CabVotes[lane]=votes;
    GroupMemoryBarrierWithGroupSync();
    [unroll] for(uint j=32;j>0;j>>=1) {
        if(lane<j) {
            if(!refine) {
                CabEnergy[lane]+=CabEnergy[lane+j];
                CabLocalX[lane]+=CabLocalX[lane+j];
                CabLocalY[lane]+=CabLocalY[lane+j];
            }
            CabA[lane]+=CabA[lane+j];CabB[lane]+=CabB[lane+j];
            CabC[lane]+=CabC[lane+j];CabD[lane]+=CabD[lane+j];
            CabE[lane]+=CabE[lane+j];CabVotes[lane]+=CabVotes[lane+j];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if(lane==0 && count>0) {
        a=CabA[0];b=CabB[0];c=CabC[0];d=CabD[0];e=CabE[0];
        votes=CabVotes[0];
        uint mode=CabinUnknown;
        if(a.x>=16 && (!refine || a.x>=.3*CabSupport)) {
            if(!refine && float(votes.x)>=.7*a.x && votes.x>=votes.y)mode=CabinWorld;
            else if(!refine && float(votes.y)>=.7*a.x) mode=CabinStationary;
            else {
                // Ridge-stabilized normal equations with a shared 4x4
                // matrix for the two screen axes. Constant term unpenalized.
                const float ridge=.0002*a.x;
                float2 rhs0=e.xz, rhs1=e.yw;
                float2 rhs2=float2(b.x,c.x);
                float2 rhs3=d.xy;
                if(!refine) {
                    // A small coherent shift may be larger than the apparent
                    // rotation at screen centre. Compare spatial variation
                    // after subtracting the mean shift in each reference frame.
                    const float4 x=CabLocalX[0], y=CabLocalY[0];
                    const float2 meanLocal=float2(x.x,y.x)*size/a.x;
                    const float2 meanRotated=rhs0*size/a.x;
                    const float2 variance=max(0,CabEnergy[0]/a.x-
                        float2(dot(meanLocal,meanLocal),dot(meanRotated,meanRotated)));
                    // Prefer the known camera rotation on a subpixel tie.
                    if(variance.x+.01<variance.y) {
                        CabLocal=1;
                        rhs0=float2(x.x,y.x);
                        rhs1=float2(x.y,y.y);
                        rhs2=float2(x.z,y.z);
                        rhs3=float2(x.w,y.w);
                    }
                }
                float3 r1=b.yzw-a.y*a.yzw/a.x; r1.x+=ridge;
                float2 r2=c.zw-a.z*a.zw/a.x; r2.x+=ridge;
                float r3=d.w-a.w*a.w/a.x+ridge;
                rhs1-=a.y*rhs0/a.x;rhs2-=a.z*rhs0/a.x;rhs3-=a.w*rhs0/a.x;
                r2-=r1.y*r1.yz/r1.x; r3-=r1.z*r1.z/r1.x;
                rhs2-=r1.y*rhs1/r1.x;rhs3-=r1.z*rhs1/r1.x;
                float2 k3=(rhs3-r2.y*rhs2/r2.x)/(r3-r2.y*r2.y/r2.x);
                float2 k2=(rhs2-r2.y*k3)/r2.x;
                float2 k1=(rhs1-r1.y*k2-r1.z*k3)/r1.x;
                float2 k0=(rhs0-a.y*k1-a.z*k2-a.w*k3)/a.x;
                if(all(abs(k0)<.35)&&all(abs(k1)<1)&&all(abs(k2)<1)&&all(abs(k3)<.35)) {
                    if(!refine) {
                        CabPrior[0]=k0;CabPrior[1]=k1;CabPrior[2]=k2;CabPrior[3]=k3;
                        CabSupport=a.x;
                    } else {
                        mode=cabin_pack(k0) | (CabLocal!=0 ? CabinLocalBit : 0u);
                        model[uint2(1,0)]=cabin_pack(k1);
                        model[uint2(2,0)]=cabin_pack(k2);
                        model[uint2(3,0)]=cabin_pack(k3);
                    }
                }
            }
        }
        if(refine || CabSupport==0)model[uint2(0,0)]=mode;
    }
}

[RootSignature(RS)]
[numthreads(64, 1, 1)]
void CS_CabinMeasure(uint lane : SV_GroupIndex) {
    if(lane==0) { CabSupport=0; CabLocal=0; }
    GroupMemoryBarrierWithGroupSync();
    cabin_fit(lane,false);
    GroupMemoryBarrierWithGroupSync();
    cabin_fit(lane,true);
}

// Keep measured local motion (hands and steering wheel). A surface
// hidden in the middle image has no such correspondence, so project it
// with the cabin model only when the visible samples support one.
void cabin_guide(uint2 p, inout float2 base) {
    const uint mode=model[uint2(0,0)];
    const float4 cur=curr_flow.Load(int3(p,0));
    // SR already found a depth-compatible neighbour for this silhouette.
    // The central match alone would discard motion along the wheel or hand.
    if(cur.w>1.5 || !cabin_depth(cur.z)) return;
    const float2 size=float2(ren_w,ren_h);
    const float2 scale=float2(mv_scale_x,mv_scale_y);
    const float2 raster=float2(p)+.5;
    float2 measured;
    float dz;
    if(cabin_match(raster,cur,size,measured,dz)) {
        // A reliable local match survives even when there is too little
        // support for a global fit. Keep genuine steering-wheel motion.
        if(dz<=.04) { base=measured/scale; return; }
        if(all(abs(base*scale-measured)<=.125+.001*abs(measured))) return;
    }
    if(mode==CabinUnknown) return;
    if(mode==CabinStationary) { base=0; return; }
    const float2 uv=(raster+jitter)/size;
    float4 dst;
    [branch] if(mode==CabinWorld) {
        dst=mul(cabin_clip(uv,cur.z),m_true);
    } else {
        const float2 correction=cabin_coeff(0)+(uv.x-.5)*cabin_coeff(1)+(uv.y-.5)*cabin_coeff(2)
            +(min(cur.z/locked_depth,4)-1)*cabin_coeff(3);
        dst=cabin_clip(uv+correction,0);
        if((mode & CabinLocalBit)==0) dst=mul(dst,m_true);
    }
    if(!all(isfinite(dst)) || dst.w<=1e-6) return;
    const float2 delta=cabin_uv(dst)-uv;
    if(any(abs(delta)>=.45)) return;
    base=delta*size/scale;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void CS_CabinApply(uint3 tid : SV_DispatchThreadID) {
    if(tid.x>=ren_w || tid.y>=ren_h) return;
    float2 motion=base_mv.Load(int3(tid.xy,0));
    cabin_guide(tid.xy,motion);
    hybrid_mv[tid.xy]=motion;
}
