// First-person vehicles only. The original, colour-aligned N1 field goes
// from this real eye to the preceding image of the eye we must reconstruct.
// Classify once in group zero of Clear, before either history splat.
// Fixed-span LARP does not use the interval classifier's four receipt words.
static const uint CabinFlag = 4194304u;
static const uint CabinWorld = 0x7f800000u;
static const uint CabinStationary = 0x7f800001u;
static const uint CabinUnknown = 0x7f800002u;
// Fitted offsets are bounded by 0.35. Half-float bit 14 of the
// constant X offset is free, including in the three sentinel words.
static const uint CabinLocalBit = 0x4000u;

bool cabin_depth(float z) {
    // LockedDepth represents 60 cm in the current world scale. 1.35 m is
    // just the sample envelope, not a command to lock everything in it.
    return (Flags & CabinFlag) != 0 && z >= LockedDepth * (0.6/1.35) && z <= 1;
}

uint cabin_pack(float2 a) { return f32tof16(a.x) | (f32tof16(a.y)<<16u); }
float2 cabin_coeff(uint i) {
    uint v = SceneState[uint2(i,0)];
    if(i==5u) v &= ~CabinLocalBit;
    return float2(f16tof32(v & 65535u), f16tof32(v >> 16u));
}
float2 cabin_uv(float4 q) { return q.xy/q.w * float2(.5,-.5)+.5; }

// Fit the remaining displacement after removing camera rotation against
// position and inverse depth. This gives hidden dashboard surfaces the same
// motion as their visible neighbours when steering and looking around.
groupshared float4 CabA[64], CabB[64], CabC[64], CabD[64], CabE[64];
groupshared uint2 CabVotes[64];
groupshared float2 CabEnergy[64];
groupshared float4 CabLocalX[64], CabLocalY[64];
groupshared uint CabLocal;
groupshared float2 CabPrior[4];
groupshared float CabSupport;
void cabin_fit(uint lane, bool refine) {
    float4 a=0,b=0,c=0,d=0,e=0;
    uint2 votes=0;
    float2 energy=0;
    float4 localX=0,localY=0;
    const float2 size=float2(DepthSize);
    const uint count=(!refine || CabSupport>0) ? 576u : 0u;
    [loop] for(uint i=lane;i<count;i+=64) {
        const float2 uv=(float2(i%32u,i/32u)+.5)/float2(32,18);
        const int2 t=int2(uv*size);
        const float z=SourceDepth.Load(int3(t,0));
        if(!cabin_depth(z))continue;
        const float2 xy=float2(t)+.5+SourceDejitter;
        const float2 raw=AdjacentMotion.Load(int3(t+int2(CurrentHistoryData[15].xy),0))*CurrentHistoryData[14].xy;
        const float2 at=xy+raw;
        if(!all(isfinite(at))||any(at<1)||any(at>=size-1))continue;
        const float4 src=float4((xy/size-.5)*float2(2,-2),z,1);
        const float4 peer=mul(src,Forward);
        const float4 world=mul(peer,BackwardHistory);
        if(!all(isfinite(peer))||peer.w<=1e-6)continue;
        const float2 dst=cabin_uv(peer);
        const float old=HistoryDepth.Load(int3(int2(at-HistoryDejitter),0));
        if(!cabin_depth(old)||abs(old-z)>.22*max(old,z))continue;
        // Exact world reprojection wins on head turns while parked. Pure
        // stereo disparity wins on an attached dashboard in forward travel.
        const float4 ray=mul(float4(dst*float2(2,-2)+float2(-1,1),0,1),BackwardHistory);
        if(!all(isfinite(ray))||ray.w<=1e-6)continue;
        votes.x+=uint(world.w>1e-6 && length(cabin_uv(world)*size-at)<1.25);
        votes.y+=uint(length(dst*size-at)<1.25);
        // The driver can be looking straight ahead while the vehicle
        // turns. Compare the observed motion in cabin coordinates with
        // the residual after undoing the full world-camera rotation.
        const float2 localMotion=dst-at/size;
        const float2 rotated=cabin_uv(ray)-at/size;
        const float2 dl=localMotion*size, dr=rotated*size;
        energy+=float2(dot(dl,dl),dot(dr,dr));
        const float2 residual=(refine && CabLocal!=0) ? localMotion : rotated;
        const float4 w=float4(1,at/size-.5,clamp(old/LockedDepth,0,4)-1);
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
                        SceneState[uint2(6,0)]=cabin_pack(k1);
                        SceneState[uint2(7,0)]=cabin_pack(k2);
                        SceneState[uint2(8,0)]=cabin_pack(k3);
                    }
                }
            }
        }
        if(refine || CabSupport==0)SceneState[uint2(5,0)]=mode;
    }
}

void cabin_measure(uint lane) {
    if(lane==0) { CabSupport=0; CabLocal=0; }
    GroupMemoryBarrierWithGroupSync();
    cabin_fit(lane,false);
    GroupMemoryBarrierWithGroupSync();
    cabin_fit(lane,true);
}

bool cabin_landing(float2 origin, float z, out float2 now, out bool attached) {
    now=origin;
    const uint mode=SceneState[uint2(5,0)];
    bool valid=mode!=CabinUnknown;
    attached=mode!=CabinWorld;
    [branch] if(valid && attached && mode!=CabinStationary) {
        const float2 uv=origin/float2(DepthSize);
        const float2 correction=cabin_coeff(5)+(uv.x-.5)*cabin_coeff(6)+(uv.y-.5)*cabin_coeff(7)
            +(min(z/LockedDepth,4)-1)*cabin_coeff(8);
        float4 ray=float4((uv+correction-.5)*float2(2,-2),0,1);
        if((mode & CabinLocalBit)==0) ray=mul(ray,Forward);
        now=cabin_uv(ray)*float2(DepthSize);
        valid=all(isfinite(ray))&&ray.w>1e-6&&all(abs(now-origin)<.45*float2(DepthSize));
    }
    return valid;
}
