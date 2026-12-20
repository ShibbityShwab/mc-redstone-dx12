// ===========================================================================
// nrc_gi.hlsl - GI sampling loop for AMD FidelityFX Radiance Caching (NRC)
//               0.9.0.  Compiled by DXC at runtime (see nrc_gi.cpp), one
//               compute entry point per dispatch.
//
// The record layout is the *proven* one (NRC-BINARY-ANALYSIS.md Â§2):
//   struct NrcInput  { float3 position; float2 normal; float2 viewDir;
//                      float3 diffuseAlbedo; float roughness; };   44 B
//   struct NrcOutput { float3 radiance; };                          12 B
// HLSL structured buffers pack tightly - there is no float3 -> 16 B
// rounding (that rule is cbuffer-only) - so 44 and 12, not 48 and 16.  DXC
// emits exactly these strides, and nrc_contract.cpp asserts the matching C++
// structs.
//
// The position / normal / viewDir *encodings* are not free choices: the
// network learned in AMD's space, so NormalizeCachePosition and
// NormCartesianToNormSpherical below are transcribed from
// Samples/RadianceCaches/FidelityFX_NRC/.../shaders/common/RadianceCache.hlsl
// (NRC-RESEARCH.md Â§3).  A different normalization is a different input
// distribution, not a formatting detail.
//
// Counter discipline (the documented contract): every emitted record takes its
// index from the atomic return value, so sampleCounters[i] is exactly the
// number of valid records and those records occupy [0, sampleCounters[i]).
// Records that must be dropped (sky pixels have no surface position) are
// dropped BEFORE the atomic and leave no hole.
//
// Entry points
//   NrcClearCounters   zero sampleCounters + the metric accumulator
//   NrcEmitGrid        Stage A: one NrcInput per reduced-grid surface sample
//   NrcTraceSamples    Stage A+B: hold-out / training samples + traced targets
//   NrcMetric          measured error: prediction vs traced target
//   NrcCopyPredictions predictionOutputs -> reduced-res RGBA16F texture
//   NrcGiCalib         GI composite calibration sums (albedo / energy match)
//   NrcGiModulate      Stage D2: prediction -> bilateral upsample + albedo +
//                      tonemap-corrected contributor for the composite pass
//
// Stage D2 is the 2026-12-09 visual integration.  The old composite added the
// albedo-free prediction on top of the tonemapped colour, which is not a
// physically meaningful operation: it lifted blacks and every other pixel by
// the same amount.  Stage D2 instead builds, at full render resolution and from
// real geometry (depth buffer), the two terms the composite pass needs:
//   rgb = prediction * albedo * gain        (linear radiance to ADD)
//   a   = 1 - giFraction * gain * mask      (attenuation of what was there)
// i.e. the composite evaluates  out = direct * (1 - giFraction) + pred * albedo,
// the form a diffuse GI cache is supposed to have.  The prediction is applied
// IN PLACE OF a fraction of the existing lighting instead of on top of it, the
// quarter-res bilinear footprint is masked at depth/normal discontinuities (the
// red cloud/horizon bleed), and the composite inverts the display gamma so the
// addition happens in linear radiance and is re-encoded afterwards.
// ===========================================================================

struct NrcInput
{
    float3 position;
    float2 normal;
    float2 viewDir;
    float3 diffuseAlbedo;
    float roughness;
};

struct NrcOutput
{
    float3 radiance;
};

// ---------------------------------------------------------------------------
// Uniforms.  Register layout is fixed; every member is accessed by name only,
// so there are no cbuffer packing surprises (17 x float4 = 272 B, plus the
// local-light block: 8 lights x 2 float4 + LightMisc = 544 B total).
// ---------------------------------------------------------------------------
cbuffer NrcParams : register(b0)
{
    float4x4 InvViewProj;   // NDC(+depth) -> camera-relative world, as uploaded
    float4 CameraPos;       // xyz = camera world position
    float4 SunDir;          // xyz = unit direction TOWARDS the sun
    float4 SunColor;        // rgb = sun irradiance/pi scale
    float4 SkyColor;        // rgb = sky radiance scale
    float4 BoundsLower;     // xyz = scene bbox lower (world)
    float4 BoundsUpper;     // xyz = scene bbox upper (world)
    float4 Dims;            // x=RENDER w   y=RENDER h   z=GRID w   w=GRID h
    float4 Misc0;           // x=roughness  y=albedo     z=frameSeed w=maxRayDist
    float4 Misc1;           // x=gridCount  y=holdout    z=train     w=trainBase
    float4 Misc2;           // x=normalOfs  y=maxRadiance z=holdoutSeed w=doTrain
    float4 Misc3;           // x=giFraction y=maskDepthTol z=maskNormalTh w=displayGamma
    float4 Misc4;           // x=giGain     y=giMaskSky?  z=debugView  w=kAmb
    float4 Misc5;           // x=kSun       y=giRatio      z=bridge gate (ramp*confidence)
                            // w=path-trace bridge flag (Misc5.w > 0.5)
    // RTX-Remix-style local block lights (rtx_lights): position.xyz + range,
    // colour.rgb + intensity. LightMisc.x = active count (0 = disabled).
    float4 LightPosRange[8];
    float4 LightColorInt[8];
    float4 LightMisc;
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
// Display-encoded scene colour (RGBA8_UNORM, sRGB-curve encoded by the game's
// own shaders -- there is no _SRGB view, so the gamma is inverted in shader).
// Stage D2 is the only consumer: it is the "rendered colour / lighting term"
// albedo estimate (see NrcGiModulate).
Texture2D<float4> SceneColor : register(t2);
// Path-trace bridge (rt_path_trace=1 + rt_nrc=1): the path tracer's full-res
// RGBA16F indirect-diffuse signal.  When Misc5.w > 0.5 the cache trains on this
// signal instead of its own approximate 2-bounce TLAS trace, and Stage D2 emits
// a bounded correction (prediction - filtered path signal) for the path
// composite.  The path signal is ONE stochastic sample per pixel, so neither the
// training target nor the correction subtracts a single pixel: both use the
// per-cell filtered value computed in NrcEmitGrid (GridTarget, u16).  Matching
// the target's spatial footprint to the cache's per-cell input is what keeps
// the per-pixel Monte-Carlo variance out of the network AND out of the image.
// Bound as a dummy SRV whenever the bridge is inactive; never read then.
Texture2D<float4> PathIndirect : register(t3);
// Path-trace bridge primary guides (F-013-A): full-res RGBA16F textures written by
// `rt_path_trace.hlsl` on every path-trace dispatch (u4/u5). When Misc5.w > 0.5 each NRC
// input record uses the path primary hit's shading normal, linear diffuse albedo and roughness
// instead of the raster depth-derived normal and the constant Misc0.y/Misc0.x material.
//   t4 PathGuideNormal: rgb = unit shading normal (facing the camera ray), a = 1 when the
//      primary hit covered a surface, 0 when the primary ray missed into sky.
//   t5 PathGuideAlbedo: rgb = linear diffuse albedo, a = roughness.
// A cell whose guide is invalid (alpha 0, non-finite or a zero normal) falls back to the
// raster-derived normal/constant material of the hybrid route. Bound as harmless dummy SRVs
// whenever the bridge is inactive; never read then (hybrid NRC is unchanged).
Texture2D<float4> PathGuideNormal : register(t4);
Texture2D<float4> PathGuideAlbedo : register(t5);

// Everything else is a UAV on purpose: the five provider buffers live in
// D3D12_RESOURCE_STATE_UNORDERED_ACCESS permanently (that is the state the
// provider is handed and the only state in which a UAV read *and* write is
// legal), so our own reads go through RWStructuredBuffer rather than SRVs and
// the frame needs no buffer state transitions at all.
RWStructuredBuffer<uint> Counters : register(u0);
RWStructuredBuffer<NrcInput> PredIn : register(u1);
RWStructuredBuffer<NrcInput> TrainIn : register(u2);
RWStructuredBuffer<NrcOutput> PredOut : register(u3);
RWStructuredBuffer<NrcOutput> TrainTarget : register(u4);
RWStructuredBuffer<NrcOutput> HeldTarget : register(u5);
RWStructuredBuffer<float> MetricBuf : register(u6);
RWTexture2D<float4> PredTex : register(u7);
RWStructuredBuffer<uint> GridSlot : register(u8);     // grid cell  -> pred slot
RWStructuredBuffer<uint> HeldSlot : register(u9);     // hold-out j -> pred slot
RWStructuredBuffer<uint> TrainSlot : register(u10);   // train k    -> pred slot
// Previous frame's held-out target in the SAME slot.  Within a hold-out epoch
// a slot maps to the same grid cell, so |HeldTarget[j] - HeldPrev[j]| is the
// target's own frame-to-frame Monte-Carlo noise for one fixed input: the hard
// floor under any prediction error the cache could achieve.  -1 = no previous
// sample (sky last frame / epoch just changed).
RWStructuredBuffer<NrcOutput> HeldPrev : register(u11);

// ---- Stage D2 (GI composite) registers ------------------------------------
// Per grid cell geometry, written by NrcEmitGrid so the upsampler can do a
// bilateral test without re-deriving 4 surfaces per render pixel.  TWO records
// per cell:
//   GridGeom[2*g + 0] = (world position, 1)
//   GridGeom[2*g + 1] = (unit normal, 0)
// Storing the position (not just a distance) is what lets the upsampler use the
// standard PLANE-DISTANCE test: a grazing ground plane has a large view-distance
// difference between neighbouring pixels but lies exactly in the pixel's tangent
// plane, so a distance test would reject it and switch the composite off in a
// band near the horizon.  dot(P_neighbour - P, N) does not.
RWStructuredBuffer<float4> GridGeom : register(u12);
// Per grid cell sun visibility (1 = unoccluded, 0 = shadowed).  One shadow ray
// per grid cell is what makes the albedo estimate independent of the shadows:
// without it a shadowed surface reads as a dark material.
RWStructuredBuffer<float> GridVis : register(u13);
// Calibration partial sums (see NrcGiCalib / NRC_CAL_*).
RWStructuredBuffer<float> GiCalib : register(u14);
// Full-res composite terms: rgb = linear radiance to add, a = attenuation.
RWTexture2D<float4> GiTex : register(u15);
// Path-trace bridge per-cell target: rgb = filtered path indirect-diffuse
// signal over the cell footprint (linear outgoing radiance), w = 1 when the
// cell is a coherent, finite, outlier-free sample and 0 when it must be
// ignored by training, hold-out and the correction.  Filled by NrcEmitGrid
// every frame (bridge only; zero otherwise).
RWStructuredBuffer<float4> GridTarget : register(u16);

#define NRC_SKY_SLOT 0xFFFFFFFFu

// ---------------------------------------------------------------------------
// AMD's encodings - transcribed from RadianceCache.hlsl (do not "improve").
// ---------------------------------------------------------------------------
#define NRC_BOUND_PADDING 0.05

float3 NormalizeCachePosition(float3 p)
{
    return (((p - BoundsLower.xyz) / (BoundsUpper.xyz - BoundsLower.xyz) - 0.5))
           / (1.0 + NRC_BOUND_PADDING) + 0.5;
}

float2 NormCartesianToNormSpherical(float3 c)
{
    const float kHalfPi = 1.5707963267948966;
    const float kTwoPi = 6.283185307179586;
    float theta = acos(clamp(c.z, -1.0, 1.0)) / kHalfPi;      // [0,2]
    // sqrt warp; the equator (theta == 1) takes the SECOND branch.
    theta = (theta < 1.0) ? sqrt(max(theta, 0.0)) : 2.0 - sqrt(max(2.0 - theta, 0.0));
    return float2(theta * 0.5, atan2(c.y, c.x) / kTwoPi + 0.5);
}

NrcInput ConstructNrcInput(float3 position, float3 normal, float3 viewDir,
                           float3 albedo, float roughness)
{
    NrcInput i;
    i.position = NormalizeCachePosition(position);
    i.normal = NormCartesianToNormSpherical(normal);
    i.viewDir = NormCartesianToNormSpherical(viewDir);
    i.diffuseAlbedo = albedo;
    i.roughness = roughness;
    return i;
}

// ---------------------------------------------------------------------------
// Depth -> world (identical reconstruction to the RT shadow raygen, so the two
// passes agree about the surface).
// ---------------------------------------------------------------------------
float3 WorldFromDepth(int2 px, float depth)
{
    float2 inv = 1.0 / max(Dims.xy, float2(1.0, 1.0));
    float2 ndc = (float2(px) + 0.5) * inv * 2.0 - 1.0;
    ndc.y = -ndc.y;
    float4 h = mul(float4(ndc, depth, 1.0), InvViewProj);
    return h.xyz / max(abs(h.w), 1e-6) + CameraPos.xyz;
}

float LoadDepth(int2 px, int2 maxPx)
{
    return DepthTex.Load(int3(clamp(px, int2(0, 0), maxPx), 0));
}

// The game renders reversed-Z, so sky is 0. 2026-12-09 late: the D2b composite
// terms measured non-neutral in the no-material sky band (a=0.670, r=0.049 where the
// early-out should write 1.0/0.0), so this diagnostic also accepts the standard-Z /
// one convention as sky. Reversed-Z near-plane pixels are < 1 in practice, so the
// extra branch cannot swallow visible geometry.
bool IsSkyDepth(float d)
{
    // 2026-12-09 late: 26.4 does not leave every no-material sky pixel at exactly the
    // 0 clear value - part of the sky keeps a far-plane reversed-Z depth (~5e-5 at
    // near=0.05 / far=1024). A 1e-6 threshold therefore classifies those sky pixels
    // as surfaces, and the D2b composite attenuates them (measured: deep-sky band
    // 7% darker with NRC on). Measured sky depth via debug view 8: ~1.44e-4. Render
    // distance 16 chunks means real geometry is never farther than ~256 blocks ->
    // depth >= 0.05/256 = 1.95e-4. A 1.7e-4 threshold was tested and REGRESSED (some
    // sky/cloud pixels sit above 1.7e-4, deep sky went 0.763 -> 0.689), so the measured
    // working value is 3e-4: it classifies the sky (and cloud pixels) as no-surface,
    // accepting that real surfaces beyond ~167 blocks also take the neutral path.
    // That is beyond the fog/horizon range of the shipped render distance.)
    return !(d > 3e-4f) || d >= 0.99999;
}

// ---------------------------------------------------------------------------
// Hashing / sampling
// ---------------------------------------------------------------------------
uint PcgHash(uint v)
{
    uint state = v * 747796405u + 2891336453u;
    uint word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

// Greatest common divisor (Euclid).  Used once per NrcTraceSamples thread to pick
// the bridge training stride; the loop is at most ~20 iterations for u32.
uint NrcGcd(uint a, uint b)
{
    [loop] while (b != 0u)
    {
        uint t = a % b;
        a = b;
        b = t;
    }
    return a;
}

// Stride between the training cells drawn in ONE frame (path-trace bridge,
// F-013-A 2026-12-20 later).  The host advances trainBase by T every training
// frame (`train_base = (frame * T) % total`), so the selected cells are
//     g = (trainBase + k * stride) % total,  k = 0..T-1.
// With the old stride = total / T this left most of the grid NEVER supervised:
// at 2560x1440, res_div=1 (total = 3,686,400, T = 2048, stride = 1800,
// trainBase = 2048*frame) every selected cell satisfied g % 8 == 0, so 7 of
// every 8 columns were never trained in ANY frame; res_div=2 left half the
// grid trained (even columns only).  The network then extrapolated over the
// unsampled cells and its prediction error was a fixed spatial pattern ->
// blocky/smear patches.
//
// Fix (proof, not a heuristic):
//  * T divides total: with stride s coprime to T and to total, the map
//    (f, k) -> (f*T + k*s) mod total is a bijection on [0,total/T) x [0,T):
//    reducing mod T gives k = k', then (f-f')*T = 0 mod total gives f = f'.
//    So the first total/T training frames train EVERY cell exactly once, and
//    the odd stride keeps each frame's cells spread across the whole image
//    instead of a contiguous strip.
//  * T does not divide total: stride 1.  Frame f then trains the contiguous
//    block [f*T, (f+1)*T) mod total; consecutive frames are adjacent, so the
//    first ceil(total/T) frames cover the whole grid.
uint NrcTrainingStride(uint total, uint T)
{
    if (total <= 1u || T == 0u || T >= total)
    {
        return 1u;
    }
    if (total % T != 0u)
    {
        return 1u;
    }
    uint stride = max(total / max(T, 1u), 1u);
    if ((stride & 1u) == 0u)
    {
        stride += 1u;
    }
    [loop] for (uint k = 0u; k < 64u; ++k)
    {
        if (stride < total && NrcGcd(stride, total) == 1u && NrcGcd(stride, T) == 1u)
        {
            return stride;
        }
        stride += 2u;
    }
    // Stride 1: the T-blocks are contiguous and slide by T, so every cell is
    // reached within ceil(total / T) frames.
    return 1u;
}

float HashToUnit(uint h)
{
    return (h & 0x00FFFFFFu) / 16777216.0;
}

float2 HashToUnit2(uint h)
{
    uint a = PcgHash(h);
    uint b = PcgHash(a ^ 0x9E3779B9u);
    return float2(HashToUnit(a), HashToUnit(b));
}

// Cosine-weighted hemisphere sample around n (pdf = cos/pi), which makes the
// single sampled radiance an unbiased estimator of the albedo-free reflected
// radiance (1/pi)*integral(L_in * cos domega).
float3 CosineHemisphere(float3 n, float2 u)
{
    float r = sqrt(saturate(u.x));
    float phi = 6.28318530718 * u.y;
    float3 t = (abs(n.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    float3 b = normalize(cross(t, n));
    float3 c = cross(n, b);
    return normalize(b * (r * cos(phi)) + c * (r * sin(phi))
                     + n * sqrt(saturate(1.0 - u.x)));
}

// The chunk geometry is a voxel world: every triangle normal is axis aligned.
// RayQuery exposes barycentrics and the object->world matrix but NOT the
// triangle vertices, so the real normal cannot be read without binding every
// section's vertex buffer into the shader.  We therefore snap the reversed
// incoming ray to its dominant axis: exact for an axis-aligned face whenever
// the ray arrives within 45 degrees of that face's normal (about half of the
// cosine-weighted samples) and always at least a legal axis.
float3 SnapAxis(float3 v)
{
    float3 a = abs(v);
    float3 s = float3(v.x >= 0.0 ? 1.0 : -1.0,
                      v.y >= 0.0 ? 1.0 : -1.0,
                      v.z >= 0.0 ? 1.0 : -1.0);
    if (a.x >= a.y && a.x >= a.z) return float3(s.x, 0.0, 0.0);
    if (a.y >= a.z) return float3(0.0, s.y, 0.0);
    return float3(0.0, 0.0, s.z);
}

// ---------------------------------------------------------------------------
// Radiance model
//
// This is NOT a path tracer.  It is a 2-bounce diffuse estimator:
//   * the sky is a smooth vanilla-ish gradient (no sun disc: the sun is handled
//     analytically by next-event estimation so it can never become a firefly);
//   * the sun contributes SunColor * max(dot(N,S),0) * shadowRay, where the
//     shadow ray traces the same TLAS the RT shadow pass uses;
//   * the second bounce's sun term is NOT shadowed (it only adds a soft floor
//     and keeps the target function smooth, which is what a cache needs);
//   * radiance is clamped by max component to Misc2.y (10.0), AMD's firefly
//     control (Renderer.hlsl ClampRadiance).
// ---------------------------------------------------------------------------
float3 SkyRadiance(float3 d)
{
    float up = saturate(d.y * 0.5 + 0.5);
    return SkyColor.rgb * (0.30 + 0.70 * up * up);
}

float3 ClampRadiance(float3 c, float m)
{
    float mx = max(max(c.x, c.y), c.z);
    return (mx > m) ? c * (m / mx) : c;
}

struct NrcHit
{
    bool hit;
    float t;
    float3 P;
};

NrcHit TraceOne(float3 origin, float3 dir, float tmax)
{
    NrcHit h;
    h.hit = false;
    h.t = tmax;
    h.P = origin + dir * tmax;

    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = dir;
    ray.TMin = 0.0;
    ray.TMax = tmax;

    RayQuery<RAY_FLAG_NONE> q;
    q.TraceRayInline(Scene,
        RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
            | RAY_FLAG_SKIP_CLOSEST_HIT_SHADER,
        0xFF, ray);
    q.Proceed();

    if (q.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        h.hit = true;
        h.t = q.CommittedRayT();
        h.P = origin + dir * h.t;
    }
    return h;
}

// Sun visibility from a surface point: one TLAS shadow ray towards the sun.
float SunVisibility(float3 P, float3 N, float3 S, float tmax)
{
    if (dot(N, S) <= 0.0)
    {
        return 0.0;
    }
    float3 o = P + N * max(Misc2.x, 0.0);
    NrcHit h = TraceOne(o, S, tmax);
    return h.hit ? 0.0 : 1.0;
}

// RTX-Remix-style local block lights (rtx_lights, Remix port phase 1): direct
// radiance from the nearest block lights with one TLAS shadow ray each.
// Bounded to 8 by the cbuffer budget; LightMisc.x = 0 keeps this free.
float3 LocalLights(float3 P, float3 N)
{
    uint n = (uint)LightMisc.x;
    float3 r = 0.0;
    [loop] for (uint i = 0; i < n; ++i)
    {
        float3 lp = LightPosRange[i].xyz;
        float range = max(LightPosRange[i].w, 0.5);
        float3 toL = lp - P;
        float d2 = dot(toL, toL);
        if (d2 <= 1e-8)
        {
            continue;
        }
        float d = sqrt(d2);
        float3 Ld = toL / d;
        float ndl = saturate(dot(N, Ld));
        if (ndl <= 0.0)
        {
            continue;
        }
        float tmax = min(d - 1e-3, Misc0.w);
        if (tmax <= 0.0)
        {
            continue;
        }
        // Radius-windowed falloff: smooth 1/(1+d^2) core that vanishes at the
        // light's range, so a torch lights its room instead of the whole frame.
        float r2 = range * range;
        float w = saturate(1.0 - d2 / r2);
        float att = (w * w) / (1.0 + d2);
        float3 o = P + N * max(Misc2.x, 0.0);
        NrcHit h = TraceOne(o, Ld, tmax);
        if (h.hit)
        {
            continue;
        }
        r += LightColorInt[i].rgb * LightColorInt[i].w * att * ndl;
    }
    return r;
}

// Same falloff as LocalLights but without a TLAS shadow ray, so it is cheap
// enough for the full-resolution composite (Stage D2). Used to add the block
// lights as a sharp direct term instead of relying on the quarter-res cache.
float3 LocalLightsDirect(float3 P, float3 N)
{
    uint n = (uint)LightMisc.x;
    float3 r = 0.0;
    [loop] for (uint i = 0; i < n; ++i)
    {
        float3 lp = LightPosRange[i].xyz;
        float range = max(LightPosRange[i].w, 0.5);
        float3 toL = lp - P;
        float d2 = dot(toL, toL);
        if (d2 <= 1e-8)
        {
            continue;
        }
        float3 Ld = toL * rsqrt(d2);
        float ndl = saturate(dot(N, Ld));
        if (ndl <= 0.0)
        {
            continue;
        }
        // Radius-windowed falloff: smooth 1/(1+d^2) core that vanishes at the
        // light's range, so a torch lights its room instead of the whole frame.
        float r2 = range * range;
        float w = saturate(1.0 - d2 / r2);
        float att = (w * w) / (1.0 + d2);
        r += LightColorInt[i].rgb * LightColorInt[i].w * att * ndl;
    }
    return r;
}

// Outgoing radiance of the surface hit at P1 with (snapped) normal N1.  Albedo
// is the constant Misc0.y - there is no material G-buffer in this client.
float3 OutgoingRadianceAtHit(float3 P1, float3 N1, float3 S, float3 albedo,
                             uint seed, float tmax)
{
    float ndl1 = saturate(dot(N1, S));
    float vis1 = (ndl1 > 0.0) ? SunVisibility(P1, N1, S, tmax) : 0.0;
    float3 direct1 = SunColor.rgb * ndl1 * vis1;

    // second diffuse bounce: replaces the flat ambient term with a sampled one
    float2 u2 = HashToUnit2(seed ^ 0x51ED2701u);
    float3 d2 = CosineHemisphere(N1, u2);
    NrcHit h2 = TraceOne(P1 + N1 * max(Misc2.x, 0.0), d2, tmax);
    float3 L2;
    if (!h2.hit)
    {
        L2 = SkyRadiance(d2);
    }
    else
    {
        float3 N2 = SnapAxis(-d2);
        L2 = albedo * (SunColor.rgb * saturate(dot(N2, S)) * 0.5
                       + SkyColor.rgb * 0.5);
    }
    return albedo * (direct1 + L2);
}

// The cache target: albedo-free reflected radiance at the sample point.  With a
// cosine-weighted direction this is simply the incoming radiance along it
// (importance sampling cancels the cos/pi integral).
float3 TraceTargetRadiance(float3 P, float3 N, float3 S, float3 albedo,
                           uint seed, float tmax)
{
    float2 u1 = HashToUnit2(seed);
    float3 d1 = CosineHemisphere(N, u1);
    NrcHit h1 = TraceOne(P + N * max(Misc2.x, 0.0), d1, tmax);

    float3 L;
    if (!h1.hit)
    {
        L = SkyRadiance(d1);
    }
    else
    {
        float3 N1 = SnapAxis(-d1);
        L = OutgoingRadianceAtHit(h1.P, N1, S, albedo, seed, tmax);
    }
    // RTGI: local block lights are part of the traced radiance at the sample
    // point, with one TLAS shadow ray per light (LocalLights). Feeding them into
    // the cache target means the predicted radiance carries the lights WITH
    // occluders (a torch behind a wall no longer lights the wall's front face),
    // which is the RTGI-correct behaviour rather than an unshadowed analytic add.
    L += LocalLights(P, N);
    return ClampRadiance(L, max(Misc2.y, 0.001));
}

// ---------------------------------------------------------------------------
// Sample reconstruction: grid index -> world position / normal / view dir.
// Returns false for sky pixels (dropped from the counters).
//
//   position  - depth buffer + inverse view-projection (real depth, real maths)
//   normal    - central differences of the reconstructed position.  SYNTHESISED:
//               real for flat surfaces, cannot represent a per-pixel material
//               normal (this client has no normal G-buffer)
//   viewDir   - normalize(P - cameraPos) (real)
// ---------------------------------------------------------------------------
// Same maths as SampleFromGrid, but for an arbitrary render pixel.  Stage D2
// needs it at FULL resolution (it runs once per output pixel), which is also
// where the bilateral mask gets the per-pixel depth it compares against.
bool SurfaceAtPixel(int2 px, int2 maxRenderPx, out float3 P, out float3 N,
                    out float3 V)
{
    float depth = LoadDepth(px, maxRenderPx);
    P = float3(0, 0, 0);
    N = float3(0, 1, 0);
    V = float3(0, 0, 1);
    if (IsSkyDepth(depth))
    {
        return false;
    }

    int2 pxR = clamp(int2(px.x + 1, px.y), int2(0, 0), maxRenderPx);
    int2 pxL = clamp(int2(px.x - 1, px.y), int2(0, 0), maxRenderPx);
    int2 pxU = clamp(int2(px.x, px.y + 1), int2(0, 0), maxRenderPx);
    int2 pxD = clamp(int2(px.x, px.y - 1), int2(0, 0), maxRenderPx);
    float dR = LoadDepth(pxR, maxRenderPx);
    float dL = LoadDepth(pxL, maxRenderPx);
    float dU = LoadDepth(pxU, maxRenderPx);
    float dD = LoadDepth(pxD, maxRenderPx);

    P = WorldFromDepth(px, depth);
    V = normalize(P - CameraPos.xyz);

    if (IsSkyDepth(dR) || IsSkyDepth(dL) || IsSkyDepth(dU) || IsSkyDepth(dD))
    {
        // silhouette against the sky: the depth normal is meaningless
        N = -V;
        return true;
    }

    float3 Pr = WorldFromDepth(pxR, dR);
    float3 Pl = WorldFromDepth(pxL, dL);
    float3 Pu = WorldFromDepth(pxU, dU);
    float3 Pd = WorldFromDepth(pxD, dD);
    float3 nn = cross(Pu - Pd, Pr - Pl);
    float len = length(nn);
    if (len < 1e-12)
    {
        N = -V;
        return true;
    }
    N = nn / len;
    if (dot(N, -V) < 0.0)
    {
        N = -N;   // always face the camera
    }
    return true;
}

// The render pixel at the centre of grid cell g (one sample per resDiv x resDiv pixels).
int2 GridCellPixel(uint g, int2 maxRenderPx)
{
    const uint gw = (uint)Dims.z;
    int gx = (int)(g % gw);
    int gy = (int)(g / gw);

    // one sample per resDiv x resDiv render pixels, taken from the block centre
    float resDiv = max(floor((float)Dims.x / max((float)Dims.z, 1.0) + 0.5), 1.0);
    int px = (int)min(floor(((float)gx + 0.5) * resDiv), (float)maxRenderPx.x);
    int py = (int)min(floor(((float)gy + 0.5) * resDiv), (float)maxRenderPx.y);
    return int2(px, py);
}

bool SampleFromGrid(uint g, out float3 P, out float3 N, out float3 V)
{
    const int2 maxRenderPx = (int2)Dims.xy - 1;
    return SurfaceAtPixel(GridCellPixel(g, maxRenderPx), maxRenderPx, P, N, V);
}

// Path-primary guide lookup for grid cell g's centre pixel (bridge mode only). Returns false
// when the guide is invalid (path primary missed into sky, or a non-finite/zero normal), in
// which case the caller keeps the raster-derived normal and constant material fallback.
bool LoadPathGuide(uint g, out float3 guideNormal, out float3 guideAlbedo, out float guideRoughness)
{
    guideNormal = float3(0.0, 1.0, 0.0);
    guideAlbedo = float3(0.0, 0.0, 0.0);
    guideRoughness = 0.5;
    const int2 maxRenderPx = (int2)Dims.xy - 1;
    const int2 px = GridCellPixel(g, maxRenderPx);
    const float4 gn = PathGuideNormal.Load(int3(px, 0));
    const float4 ga = PathGuideAlbedo.Load(int3(px, 0));
    const float len2 = dot(gn.xyz, gn.xyz);
    // NaN-safe validity: alpha must be a covered-surface marker, the normal non-degenerate.
    if (!(gn.w >= 0.5) || !(len2 > 1e-8) || !(ga.a >= 0.0)) return false;
    if (!(ga.r >= 0.0) || !(ga.g >= 0.0) || !(ga.b >= 0.0)) return false;
    guideNormal = gn.xyz * rsqrt(len2);
    guideAlbedo = saturate(ga.rgb);
    guideRoughness = saturate(ga.a);
    return true;
}

// One NRC input record. Hybrid mode (Misc5.w <= 0.5) is the frozen raster-derived normal with
// the constant material (Misc0.y albedo, Misc0.x roughness). In path-trace bridge mode the
// record takes the path primary hit's normal/albedo/roughness from the guide textures, with a
// per-cell fallback to the frozen inputs when the guide is invalid (sky / zero normal).
NrcInput MakeRecord(uint g, float3 P, float3 N, float3 V)
{
    float3 albedo = float3(Misc0.y, Misc0.y, Misc0.y);
    float roughness = Misc0.x;
    if (Misc5.w > 0.5)
    {
        float3 guideNormal;
        float3 guideAlbedo;
        float guideRoughness;
        if (LoadPathGuide(g, guideNormal, guideAlbedo, guideRoughness))
        {
            N = guideNormal;
            albedo = guideAlbedo;
            roughness = guideRoughness;
        }
    }
    return ConstructNrcInput(P, N, V, albedo, roughness);
}

// ---------------------------------------------------------------------------
// Path-trace bridge target (F-013-A tuning, 2026-12-20)
//
// The path tracer writes ONE stochastic indirect-diffuse sample per pixel.  The
// old bridge fed that single sample to the cache as a deterministic training
// target at the cell-centre pixel and then ADDED (prediction - that same noisy
// pixel).  That cannot work visually:
//   * the network learns E[signal | cell], so (prediction - sample) is minus
//     the per-pixel Monte-Carlo noise, which the correction then injects
//     straight back into the image;
//   * a centre sample on a silhouette/crease belongs to another surface than
//     the cell's input record (the depth sample and the path primary can hit
//     different faces), i.e. label noise exactly where blocks are worst;
//   * pred is a low-res cell value while the old target was full-res noise.
// The bridge therefore (a) averages the path signal over a small window
// centred on the cell, (b) rejects cells whose window leaves the plane of the
// cell-centre surface or contains sky (unmasked/mismatched samples), (c)
// clamps each tap to a tighter firefly limit and rejects single-tap spikes, and
// (d) stores the result once per cell in GridTarget so training, hold-out and
// the Stage-D2 correction compare like with like.
// ---------------------------------------------------------------------------
#define PATH_BRIDGE_TAP_CLAMP 8.0
// Correction normalisation (see the bridge branch of NrcGiModulate): the
// correction is a relative modulation of the pixel's decoded display-linear
// value, driven by the dimensionless residual of the indirect signal.
#define PATH_BRIDGE_REL_EPS 0.05
#define PATH_BRIDGE_RESPONSE 0.5
#define PATH_BRIDGE_MAX_REL 0.04

int PathBridgeWindowRadius(float resDiv)
{
    // 3x3 at res_div <= 2 (covers the 2x2 cell and its immediate border), 5x5
    // for coarser grids (covers a 4x4 cell).  Bounded so res_div=64 cannot turn
    // the per-cell work into thousands of taps.
    return resDiv > 2.5 ? 2 : 1;
}

bool PathBridgeCellTarget(uint g, float3 Pc, float3 Nc, out float3 target)
{
    target = float3(0.0, 0.0, 0.0);
    const uint gw = (uint)Dims.z;
    const int2 maxRenderPx = (int2)Dims.xy - 1;
    const float resDiv = max(floor((float)Dims.x / max((float)Dims.z, 1.0) + 0.5), 1.0);
    const int gx = (int)(g % gw);
    const int gy = (int)(g / gw);
    const int cx = (int)min(floor(((float)gx + 0.5) * resDiv), (float)maxRenderPx.x);
    const int cy = (int)min(floor(((float)gy + 0.5) * resDiv), (float)maxRenderPx.y);
    const float dist = max(length(Pc - CameraPos.xyz), 1e-3);
    const float tolD = max(Misc3.y, 1e-5);
    const float limit = min(max(Misc2.y, 0.001), PATH_BRIDGE_TAP_CLAMP);
    const int radius = PathBridgeWindowRadius(resDiv);

    float3 sum = float3(0.0, 0.0, 0.0);
    float maxTap = 0.0;
    float nTaps = 0.0;
    [loop] for (int oy = -radius; oy <= radius; ++oy)
    {
        [loop] for (int ox = -radius; ox <= radius; ++ox)
        {
            const int2 q = clamp(int2(cx + ox, cy + oy), int2(0, 0), maxRenderPx);
            const float dq = LoadDepth(q, maxRenderPx);
            // A window that touches the sky cannot be a coherent surface target.
            if (IsSkyDepth(dq)) return false;
            // Leave the plane of the cell-centre surface -> another face or the
            // far side of a depth discontinuity.  Same plane-distance test as
            // the bilateral upsampler, only one-sided (we already have Nc).
            const float3 Pq = WorldFromDepth(q, dq);
            if (abs(dot(Pq - Pc, Nc)) / dist > tolD) return false;
            float3 s = PathIndirect.Load(int3(q, 0)).rgb;
            if (!(s.x >= 0.0) || !(s.y >= 0.0) || !(s.z >= 0.0)) return false;
            s = min(s, limit);
            sum += s;
            maxTap = max(maxTap, max(max(s.x, s.y), s.z));
            nTaps += 1.0;
        }
    }
    if (nTaps < 1.0) return false;
    target = sum / nTaps;
    // One stochastic firefly must not dominate the cell mean: reject the cell
    // when its brightest tap exceeds the mean of the other taps by 4x + 1.0.
    if (nTaps >= 3.0)
    {
        const float sumL = dot(sum, float3(0.2126, 0.7152, 0.0722));
        const float maxL = maxTap;
        const float others = max((sumL - maxL) / (nTaps - 1.0), 0.0);
        if (maxL > 4.0 * others + 1.0) return false;
    }
    return true;
}

// Bridge mode, normal composite view, correction gate closed
// (Misc5.z = coverage ramp * measured confidence == 0): Stage D2 writes an
// exact zero for every pixel and never reads GridTarget, so the only consumers
// of this frame's filtered targets are the hold-out and training samples.
// EmitGrid then skips PathBridgeCellTarget for the whole grid and
// NrcTraceSamples filters its own <= H + T cells directly.  With the gate open
// every grid cell is read by the upsampler, so the full grid is filtered in
// EmitGrid exactly as before.  Debug views and hybrid NRC always take the full
// path (their consumers read GridTarget/GridVis tables).
bool NrcBridgeDeferredTargets()
{
    return Misc5.w > 0.5 && !(Misc5.z > 0.0) && ((int)(Misc4.z + 0.5) == 0);
}

// ---------------------------------------------------------------------------
// 1) clear counters + metric accumulator
// ---------------------------------------------------------------------------
[numthreads(32, 1, 1)]
void NrcClearCounters(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x == 0)
    {
        Counters[0] = 0u;
        Counters[1] = 0u;
        // Diagnostic canaries: prove this kernel actually ran, and echo the
        // parameters it saw so a host-side mismatch (wrong render size, wrong
        // root CBV) shows up in the readback instead of looking like "no
        // samples were produced".
        Counters[2] = 0x00C0FFEEu;
        Counters[3] = asuint(Misc1.x);          // gridCount as the shader sees it
        MetricBuf[8] = Misc1.x;                 // same, as a float
        MetricBuf[9] = Dims.z;                  // gridW
        MetricBuf[10] = Dims.x;                 // renderW
        MetricBuf[11] = asfloat(asuint(Misc0.y));   // albedo round-trip
    }
    if (tid.x < 8)
    {
        MetricBuf[tid.x] = 0.0;
    }
}

// ---------------------------------------------------------------------------
// 2) Stage A - emit NrcInput for every reduced-grid surface sample.
//
// Also fills the two per-cell tables Stage D2 needs (GridGeom / GridVis).  The
// sun visibility costs one TLAS shadow ray per grid cell; that is the price of
// an albedo estimate that does not mistake a shadow for a dark material.
// ---------------------------------------------------------------------------
[numthreads(64, 1, 1)]
void NrcEmitGrid(uint3 tid : SV_DispatchThreadID)
{
    const uint g = tid.x;
    const uint total = (uint)Dims.z * (uint)Dims.w;
    const bool inRange = g < total;
    float3 P = float3(0.0, 0.0, 0.0);
    float3 N = float3(0.0, 1.0, 0.0);
    float3 V = float3(0.0, 0.0, 0.0);
    bool surface = false;
    if (inRange)
    {
        surface = SampleFromGrid(g, P, N, V);
    }

    // Warp-aggregated emission of inference records.  The old per-thread
    // InterlockedAdd(Counters[0], 1u) hit the SAME address from every grid
    // cell (3.69M threads at 2560x1440, res_div=1) and serialised on one cache
    // line.  One atomic per wave reserves a contiguous run of slots; each
    // emitting lane takes base + its prefix within the wave.  The counter
    // contract is unchanged: Counters[0] is the number of valid records and
    // they occupy [0, Counters[0]); every lane still gets a unique index derived
    // from the atomic result.  The contiguous run also makes the 44-byte PredIn
    // writes coalesced instead of scattered across the whole buffer.
    // All lanes (including out-of-range tail lanes) reach the wave intrinsics;
    // early returns happen only afterwards.
    const bool emits = surface;
    const uint prefix = WavePrefixCountBits(emits);
    const uint waveCount = WaveActiveSum(emits ? 1u : 0u);
    uint waveBase = 0u;
    if (emits && prefix == 0u)
    {
        InterlockedAdd(Counters[0], waveCount, waveBase);
    }
    const uint firstLane = WaveReadLaneFirst(emits ? WaveGetLaneIndex() : 0u);
    waveBase = WaveReadLaneAt(waveBase, firstLane);

    if (!inRange)
    {
        return;
    }
    if (!surface)
    {
        GridSlot[g] = NRC_SKY_SLOT;
        GridVis[g] = 0.0;
        GridGeom[2u * g] = float4(0.0, 0.0, 0.0, 1.0);
        GridGeom[2u * g + 1u] = float4(0.0, 1.0, 0.0, 0.0);
        GridTarget[g] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    // Geometry for the bilateral upsampler (world position + normal).
    GridGeom[2u * g] = float4(P, 1.0);
    GridGeom[2u * g + 1u] = float4(N, 0.0);
    // Sun visibility for the albedo estimate.  Same ray, same bias, same TLAS as
    // the radiance targets, so the composite and the cache agree about shadow.
    // Bridge mode at the normal composite view never reads GridVis: the
    // bridge correction is geometry-masked and display-relative, and its
    // calibration pass is skipped on the host.  Do not trace one shadow ray per
    // grid cell per frame (3.69M rays at res_div=1) that nothing consumes.
    const bool bridgeView = Misc5.w > 0.5 && ((int)(Misc4.z + 0.5) == 0);
    GridVis[g] = bridgeView ? 0.0 : SunVisibility(P, N, SunDir.xyz, Misc0.w);
    // Path-trace bridge: one filtered, validity-checked target per cell.  In
    // hybrid mode the buffer is written as invalid (nothing reads it).  With the
    // correction gate closed and the normal view the targets are filtered on
    // demand in NrcTraceSamples instead (NrcBridgeDeferredTargets).
    float3 bridgeTarget = float3(0.0, 0.0, 0.0);
    bool bridgeValid = false;
    if (Misc5.w > 0.5 && !NrcBridgeDeferredTargets())
    {
        bridgeValid = PathBridgeCellTarget(g, P, N, bridgeTarget);
    }
    GridTarget[g] = float4(bridgeValid ? bridgeTarget : float3(0.0, 0.0, 0.0),
                           bridgeValid ? 1.0 : 0.0);

    const uint slot = waveBase + prefix;
    PredIn[slot] = MakeRecord(g, P, N, V);
    GridSlot[g] = slot;
}

// ---------------------------------------------------------------------------
// 3) Stage A+B - hold-out / training samples + traced target radiance
//
// Prediction records are dense in [0, sampleCounters[0]) in emission order:
// grid first (NrcEmitGrid), then hold-out, then training.  The Slot buffers
// remember where each logical sample landed so the metric and the composite can
// find its prediction again.
// ---------------------------------------------------------------------------
[numthreads(64, 1, 1)]
void NrcTraceSamples(uint3 tid : SV_DispatchThreadID)
{
    uint j = tid.x;
    uint H = (uint)Misc1.y;
    uint T = (uint)Misc1.z;
    if (j >= H + T)
    {
        return;
    }

    uint gw = (uint)Dims.z;
    uint gh = (uint)Dims.w;
    uint total = gw * gh;

    bool isHoldout = (j < H);
    uint localIdx = isHoldout ? j : (j - H);

    // pick the grid cell this sample lives on
    uint g;
    uint seed;
    if (isHoldout)
    {
        // stable within an epoch so the error curve is not dominated by
        // sample-difficulty noise
        uint epoch = (uint)Misc2.z;
        g = PcgHash(localIdx * 2654435761u + epoch) % total;
        seed = PcgHash(g * 1013904223u + epoch + 7u);
    }
    else
    {
        // Strided slice that rotates every frame -> whole-image coverage.
        // In bridge mode `step` must be coprime to `total` (see
        // NrcTrainingStride): the old `total / T` stride shared factors with the
        // host's trainBase and left 7/8 of the columns at res_div=1 never
        // trained.  Hybrid NRC keeps the frozen stride so its learned function
        // is not perturbed by the bridge work.
        uint step = (Misc5.w > 0.5) ? NrcTrainingStride(total, T)
                                    : max(total / max(T, 1u), 1u);
        g = ((uint)Misc1.w + localIdx * step) % total;
        seed = PcgHash(g * 2246822519u + (uint)Misc0.z + 17u);
    }

    float3 P, N, V;
    if (!SampleFromGrid(g, P, N, V))
    {
        if (isHoldout)
        {
            HeldSlot[localIdx] = NRC_SKY_SLOT;
            HeldPrev[localIdx] = NrcOutput(float3(-1.0, -1.0, -1.0));
        }
        return;
    }

    NrcInput rec = MakeRecord(g, P, N, V);
    float3 tgt;
    if (Misc5.w > 0.5)
    {
        // Path-trace bridge: target = the path tracer's indirect-diffuse signal
        // FILTERED over this cell's coherent footprint (NrcEmitGrid), not one
        // noisy centre pixel.  A cell whose window straddles a silhouette, sky
        // or a firefly is dropped instead of being trained on a wrong label.
        // When the correction gate is closed EmitGrid leaves the full-grid
        // target unfiltered, so the few sampled cells filter their own target
        // here with the same function and the same acceptance rules.
        float3 filteredTarget = float3(0.0, 0.0, 0.0);
        bool cellValid;
        if (NrcBridgeDeferredTargets())
        {
            cellValid = PathBridgeCellTarget(g, P, N, filteredTarget);
        }
        else
        {
            const float4 cellTarget = GridTarget[g];
            cellValid = cellTarget.w >= 0.5;
            filteredTarget = cellTarget.rgb;
        }
        if (!cellValid)
        {
            if (isHoldout)
            {
                HeldSlot[localIdx] = NRC_SKY_SLOT;
                HeldPrev[localIdx] = NrcOutput(float3(-1.0, -1.0, -1.0));
            }
            return;
        }
        tgt = max(filteredTarget, 0.0);
        tgt = min(tgt, max(Misc2.y, 0.001));
    }
    else
    {
        tgt = TraceTargetRadiance(P, N, SunDir.xyz, Misc0.y, seed, Misc0.w);
    }

    if (isHoldout)
    {
        uint slot;
        InterlockedAdd(Counters[0], 1u, slot);
        PredIn[slot] = rec;
        // keep this frame's target, hand last frame's to the metric kernel
        HeldPrev[localIdx] = HeldTarget[localIdx];
        HeldTarget[localIdx] = NrcOutput(tgt);
        HeldSlot[localIdx] = slot;
    }
    else
    {
        // The training path is the one place where dense occupancy in
        // [0, counter) is load-bearing (the provider indexes trainInputs by the
        // counter), so pack it with atomics and undo on overflow - exactly the
        // reference sample's discipline (Renderer.hlsl:284-288).
        uint tslot;
        InterlockedAdd(Counters[1], 1u, tslot);
        if (tslot >= max(T, 1u))
        {
            InterlockedAdd(Counters[1], 0xFFFFFFFFu, tslot);   // undo
            return;
        }
        uint slot;
        InterlockedAdd(Counters[0], 1u, slot);
        TrainIn[tslot] = rec;
        TrainTarget[tslot] = NrcOutput(tgt);
        PredIn[slot] = rec;
        TrainSlot[tslot] = slot;
    }
}

// ---------------------------------------------------------------------------
// 4) measured error: prediction vs traced target on hold-out + training sets
//
// One group reduces everything; no atomics means the result is bit-stable for a
// given input.  Records whose sample was dropped are skipped.
// ---------------------------------------------------------------------------
#define NRC_METRIC_THREADS 256

// HLSL requires groupshared storage at file scope.
groupshared float gRelH[NRC_METRIC_THREADS];
groupshared float gAbsH[NRC_METRIC_THREADS];
groupshared float gTgtH[NRC_METRIC_THREADS];
groupshared float gCntH[NRC_METRIC_THREADS];
groupshared float gRelT[NRC_METRIC_THREADS];
groupshared float gAbsT[NRC_METRIC_THREADS];
groupshared float gTgtT[NRC_METRIC_THREADS];
groupshared float gCntT[NRC_METRIC_THREADS];
// target-stability probe (MetricBuf[11] sum, [12] count)
groupshared float gDriftH[NRC_METRIC_THREADS];
groupshared float gDriftN[NRC_METRIC_THREADS];

[numthreads(NRC_METRIC_THREADS, 1, 1)]
void NrcMetric(uint3 tid : SV_DispatchThreadID)
{
    uint H = (uint)Misc1.y;
    // The training set is packed by an atomic, so the number of records that are
    // actually valid is sampleCounters[1], NOT the requested count.  Scoring
    // slots past it would compare a prediction against another frame's target.
    uint T = min((uint)Misc1.z, Counters[1]);
    uint t = tid.x;

    // Target-stability probe.  Within a hold-out epoch slot j is the same grid
    // cell, so |target_t - target_{t-1}| is the per-frame Monte-Carlo noise of
    // the target itself for one fixed input.  MetricBuf[13] remembers the epoch
    // of the previous frame so the first frame of a new epoch is skipped (its
    // slots were re-drawn and HeldPrev holds a different sample).
    uint epochNow = (uint)Misc2.z;
    bool epochMatched = (MetricBuf[13] > 0.0) && ((uint)MetricBuf[13] == epochNow);

    float relH = 0.0, absH = 0.0, tgtH = 0.0, cntH = 0.0;
    float relT = 0.0, absT = 0.0, tgtT = 0.0, cntT = 0.0;
    float driftH = 0.0, driftN = 0.0;

    for (uint j = t; j < H; j += NRC_METRIC_THREADS)
    {
        uint slot = HeldSlot[j];
        if (slot == NRC_SKY_SLOT) continue;
        float3 p = PredOut[slot].radiance;
        float3 x = HeldTarget[j].radiance;
        float3 d = abs(p - x);
        float3 a = abs(x);
        absH += d.x + d.y + d.z;
        tgtH += a.x + a.y + a.z;
        relH += (d.x + d.y + d.z) / (a.x + a.y + a.z + 0.05);
        cntH += 1.0;
        if (epochMatched)
        {
            float3 xp = HeldPrev[j].radiance;
            if (xp.x >= 0.0)   // -1 = no previous sample for this slot
            {
                float3 dd = abs(x - xp);
                driftH += (dd.x + dd.y + dd.z) / (a.x + a.y + a.z + 0.05);
                driftN += 1.0;
            }
        }
    }
    for (uint k = t; k < T; k += NRC_METRIC_THREADS)
    {
        uint slot = TrainSlot[k];
        if (slot == NRC_SKY_SLOT) continue;
        float3 p = PredOut[slot].radiance;
        float3 x = TrainTarget[k].radiance;
        float3 d = abs(p - x);
        float3 a = abs(x);
        absT += d.x + d.y + d.z;
        tgtT += a.x + a.y + a.z;
        relT += (d.x + d.y + d.z) / (a.x + a.y + a.z + 0.05);
        cntT += 1.0;
    }

    gRelH[t] = relH; gAbsH[t] = absH; gTgtH[t] = tgtH; gCntH[t] = cntH;
    gRelT[t] = relT; gAbsT[t] = absT; gTgtT[t] = tgtT; gCntT[t] = cntT;
    gDriftH[t] = driftH; gDriftN[t] = driftN;
    GroupMemoryBarrierWithGroupSync();

    for (uint s = NRC_METRIC_THREADS / 2; s > 0; s >>= 1)
    {
        if (t < s)
        {
            gRelH[t] += gRelH[t + s]; gAbsH[t] += gAbsH[t + s];
            gTgtH[t] += gTgtH[t + s]; gCntH[t] += gCntH[t + s];
            gRelT[t] += gRelT[t + s]; gAbsT[t] += gAbsT[t + s];
            gTgtT[t] += gTgtT[t + s]; gCntT[t] += gCntT[t + s];
            gDriftH[t] += gDriftH[t + s]; gDriftN[t] += gDriftN[t + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (t == 0)
    {
        MetricBuf[0] = gRelH[0];
        MetricBuf[1] = gAbsH[0];
        MetricBuf[2] = gTgtH[0];
        MetricBuf[3] = gCntH[0];
        MetricBuf[4] = gRelT[0];
        MetricBuf[5] = gAbsT[0];
        MetricBuf[6] = gTgtT[0];
        MetricBuf[7] = gCntT[0];
        MetricBuf[11] = gDriftH[0];
        MetricBuf[12] = gDriftN[0];
        // Remember this frame's epoch for the probe above (all threads have
        // read it before the barrier, so this write cannot race).
        MetricBuf[13] = (float)epochNow;
    }
}

// ---------------------------------------------------------------------------
// 5) Stage D - predictionOutputs -> reduced-res texture for the composite.
// Sky cells are written as zero so the composite never adds indirect light to
// empty sky.
// ---------------------------------------------------------------------------
[numthreads(64, 1, 1)]
void NrcCopyPredictions(uint3 tid : SV_DispatchThreadID)
{
    uint g = tid.x;
    uint gw = (uint)Dims.z;
    uint gh = (uint)Dims.w;
    if (g >= gw * gh)
    {
        return;
    }
    uint2 px = uint2(g % gw, g / gw);
    uint slot = GridSlot[g];
    if (slot == NRC_SKY_SLOT)
    {
        PredTex[px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    float3 r = PredOut[slot].radiance;
    // Guard against a garbage prediction (NaN / negative) reaching the screen.
    if (!(r.x >= 0.0) || !(r.y >= 0.0) || !(r.z >= 0.0))
    {
        r = float3(0.0, 0.0, 0.0);
    }
    PredTex[px] = float4(min(r, 8.0), 1.0);
}

// ===========================================================================
// 6) Stage D2a - calibration sums for the GI composite.
//
// Two constants have to be measured, not guessed:
//
//  (1) The albedo estimate needs the illuminant.  The rendered colour is
//      albedo * (ambient + sun*NdotL*visibility), so
//          albedo = colour / (kAmb + kSun * NdotL * vis).
//      kAmb and kSun are estimated per frame from UP-FACING cells only, split
//      by their own RT sun visibility:
//          mean(colour | up-facing, lit)     = albedo * (kAmb + kSun*NdotL)
//          mean(colour | up-facing, shadowed)= albedo * kAmb
//      so with an albedo prior a0:  kAmb = shadowMean / a0, and kSun follows
//      from the lit mean.  That is a real measurement of THIS frame's lighting,
//      which is why a shadow no longer reads as a dark material.
//
//  (2) The composite replaces a fraction `giFraction` of the image's energy, so
//      the prediction must be converted into scene units by a measured ratio:
//          ratio = giFraction * sum(colour luma) / sum((pred*albedo) luma).
//      At the gain this makes the mean of the added term equal the mean of the
//      term that was attenuated -- the DC does not move, only the structure
//      does.  A gain of 0 is therefore EXACTLY the untouched image.
//
// Plus the region sums the verdict is based on (flat lit ground vs shadow vs
// side-facing vs corners), so "is the added light correlated with geometry" is
// answered with numbers in dll-diag.log, not by eyeballing a screenshot.
// ===========================================================================
#define NRC_CAL_THREADS 256
#define NRC_CAL_GROUPS 16
#define NRC_CAL_ACC 20
// accumulator indices
#define CAL_A 0          // sum  luma(pred*albedo)
#define CAL_N 1          // count
#define CAL_S 2          // sum  luma(colour)
#define CAL_LIT 3        // sum  luma(colour) over up-facing lit
#define CAL_NLIT 4
#define CAL_NDL 5        // sum  NdotL over up-facing lit
#define CAL_SH 6         // sum  luma(colour) over up-facing shadowed
#define CAL_NSH 7
#define CAL_FLAT_A 8     // flat lit: sum luma(pred*albedo)
#define CAL_FLAT_N 9
#define CAL_FLAT_S 10    // flat lit: sum luma(colour)
#define CAL_SH_A 11      // shadowed: sum luma(pred*albedo)
#define CAL_SH_N 12
#define CAL_SH_S 13      // shadowed: sum luma(colour)
#define CAL_SIDE_A 14    // side-facing (walls): sum luma(pred*albedo)
#define CAL_SIDE_N 15
#define CAL_SIDE_S 16
#define CAL_COR_A 17     // corner (neighbour normals disagree)
#define CAL_COR_N 18
#define CAL_COR_S 19
// The write region starts after the values the host wrote back this frame.
#define NRC_CAL_OUT 24

groupshared float gCal[NRC_CAL_ACC][NRC_CAL_THREADS];

float NrcLuma(float3 c)
{
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

// albedo estimate at one pixel, from the display-encoded colour and the
// measured illuminant.  Shared by the calibration pass and the modulate pass so
// the energy match is exact.
//
// The ambient term is scaled by (0.5 + 0.5*N.y): a vertical surface sees half
// the sky a floor sees, and the exponent of the rendered colour is not linear in
// irradiance.  kAmb itself is calibrated from up-facing cells (N.y ~ 1, factor
// 1.0), so this only removes a systematic over-estimate on walls.
float3 NrcAlbedoEstimate(float3 sceneDisp, float3 N, float kAmb, float kSun,
                         float vis)
{
    float gamma = max(Misc3.w, 1.0);
    float3 sceneLin = pow(max(sceneDisp, 0.0), gamma);
    float ndl = saturate(dot(N, SunDir.xyz));
    float skyView = 0.5 + 0.5 * saturate(N.y);
    float illum = kAmb * skyView + kSun * ndl * vis;
    float3 albedo = (illum > 1e-4) ? (sceneLin / illum) : (sceneLin * 4.0);
    return clamp(albedo, float3(0.05, 0.05, 0.05), float3(0.95, 0.95, 0.95));
}

[numthreads(NRC_CAL_THREADS, 1, 1)]
void NrcGiCalib(uint3 gid : SV_GroupID, uint3 tid : SV_GroupThreadID)
{
    uint gx = tid.x;
    for (uint k = 0; k < NRC_CAL_ACC; ++k)
    {
        gCal[k][gx] = 0.0;
    }
    GroupMemoryBarrierWithGroupSync();

    const uint gw = (uint)Dims.z;
    const uint gh = (uint)Dims.w;
    const uint total = gw * gh;
    const int2 maxRenderPx = (int2)Dims.xy - 1;
    const float resDiv = max(floor((float)Dims.x / max((float)gw, 1.0) + 0.5), 1.0);
    // The host pushes the illuminant it derived from LAST frame's sums; using it
    // here and in NrcGiModulate keeps the two passes consistent, which is what
    // makes the energy match exact rather than approximate.
    const float kAmb = Misc4.w;
    const float kSun = Misc5.x;

    float acc[NRC_CAL_ACC];
    for (uint i = 0; i < NRC_CAL_ACC; ++i) acc[i] = 0.0;

    const uint stride = NRC_CAL_GROUPS * NRC_CAL_THREADS;
    for (uint g = gid.x * NRC_CAL_THREADS + gx; g < total; g += stride)
    {
        uint slot = GridSlot[g];
        if (slot == NRC_SKY_SLOT) continue;

        int2 px = int2(0, 0);
        px.x = (int)min(floor(((float)(g % gw) + 0.5) * resDiv), (float)maxRenderPx.x);
        px.y = (int)min(floor(((float)(g / gw) + 0.5) * resDiv), (float)maxRenderPx.y);

        float3 N = GridGeom[2u * g + 1u].xyz;
        float vis = GridVis[g];
        // Sanitize the inference output before it enters the calibration sums:
        // an unbounded/inf prediction used to turn the shadowed/side/corner term
        // means into inf (diagnosed 2026-12-11), which also poisoned the composite.
        float3 pred = PredOut[slot].radiance;
        if (!(pred.x >= 0.0) || !(pred.y >= 0.0) || !(pred.z >= 0.0))
        {
            pred = float3(0.0, 0.0, 0.0);
        }
        pred = min(pred, 64.0);
        float3 sceneDisp = SceneColor.Load(int3(px, 0)).rgb;
        float3 albedo = NrcAlbedoEstimate(sceneDisp, N, kAmb, kSun, vis);

        float a = NrcLuma(pred * albedo);
        float s = NrcLuma(pow(max(sceneDisp, 0.0), max(Misc3.w, 1.0)));
        float ndl = saturate(dot(N, SunDir.xyz));

        acc[CAL_A] += a;
        acc[CAL_N] += 1.0;
        acc[CAL_S] += s;

        bool upFacing = N.y > 0.85;
        bool lit = vis > 0.5;
        if (upFacing && lit)
        {
            acc[CAL_LIT] += s;
            acc[CAL_NLIT] += 1.0;
            acc[CAL_NDL] += ndl;
        }
        if (upFacing && !lit)
        {
            acc[CAL_SH] += s;
            acc[CAL_NSH] += 1.0;
        }
        if (upFacing && lit)
        {
            acc[CAL_FLAT_A] += a;
            acc[CAL_FLAT_N] += 1.0;
            acc[CAL_FLAT_S] += s;
        }
        if (!lit)
        {
            acc[CAL_SH_A] += a;
            acc[CAL_SH_N] += 1.0;
            acc[CAL_SH_S] += s;
        }
        if (abs(N.y) < 0.3)
        {
            acc[CAL_SIDE_A] += a;
            acc[CAL_SIDE_N] += 1.0;
            acc[CAL_SIDE_S] += s;
        }
        // Corner proxy: the neighbouring cells' normals disagree with this one.
        // A voxel world is piecewise flat, so this isolates the concave/convex
        // creases where a GI term should be most visible.
        int cx = (int)(g % gw);
        int cy = (int)(g / gw);
        float3 nAcc = 0.0;
        float nCnt = 0.0;
        if (cx > 0 && GridSlot[g - 1] != NRC_SKY_SLOT)
        { nAcc += GridGeom[2u * (g - 1u) + 1u].xyz; nCnt += 1.0; }
        if (cx + 1 < (int)gw && GridSlot[g + 1] != NRC_SKY_SLOT)
        { nAcc += GridGeom[2u * (g + 1u) + 1u].xyz; nCnt += 1.0; }
        if (cy > 0 && GridSlot[g - gw] != NRC_SKY_SLOT)
        { nAcc += GridGeom[2u * (g - gw) + 1u].xyz; nCnt += 1.0; }
        if (cy + 1 < (int)gh && GridSlot[g + gw] != NRC_SKY_SLOT)
        { nAcc += GridGeom[2u * (g + gw) + 1u].xyz; nCnt += 1.0; }
        if (nCnt > 0.5 && dot(N, nAcc / nCnt) < 0.9)
        {
            acc[CAL_COR_A] += a;
            acc[CAL_COR_N] += 1.0;
            acc[CAL_COR_S] += s;
        }
    }

    for (uint j = 0; j < NRC_CAL_ACC; ++j)
    {
        gCal[j][gx] = acc[j];
    }
    GroupMemoryBarrierWithGroupSync();

    // reduce this group's 256 lanes, one accumulator at a time
    for (uint s = NRC_CAL_THREADS / 2; s > 0; s >>= 1)
    {
        if (gx < s)
        {
            for (uint j2 = 0; j2 < NRC_CAL_ACC; ++j2)
            {
                gCal[j2][gx] += gCal[j2][gx + s];
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (gx == 0)
    {
        for (uint j3 = 0; j3 < NRC_CAL_ACC; ++j3)
        {
            GiCalib[NRC_CAL_OUT + gid.x * NRC_CAL_ACC + j3] = gCal[j3][0];
        }
    }
}

// ===========================================================================
// 7) Stage D2b - full-resolution composite terms.
//
// Per output pixel:
//   * reconstruct the real surface (depth) so the quarter-res prediction can be
//     bilaterally upsampled: each of the 4 footprint cells is weighted by its
//     bilinear weight times a depth-similarity times a normal-similarity term.
//     A footprint that straddles a depth/normal discontinuity keeps almost no
//     weight -> `mask` -> 0, which is what removes the red cloud/horizon bleed
//     instead of hiding it.
//   * sky pixels get no term and no attenuation.
//   * the prediction is multiplied by the per-pixel albedo estimate (measured,
//     not the old constant) and by the measured scene-unit ratio.
//   * rgb = linear radiance to ADD, a = 1 - giFraction*gain*mask: the composite
//     pass adds rgb to a*(de-gamma'd scene) and re-encodes, so the whole
//     operation happens in linear light rather than on top of the tonemapped
//     colour.
// Debug modes (Misc4.z) write a display-ready value with a = 0, so the same
// composite shader shows it:
//   1 prediction (bilateral-masked, exp tonemapped)  2 albedo
//   3 masking weight                                 4 raw bilinear prediction
//   5 GI term only                                   6 surface normal
//   7 sun visibility
// ===========================================================================
[numthreads(8, 8, 1)]
void NrcGiModulate(uint3 tid : SV_DispatchThreadID)
{
    int2 maxPx = (int2)Dims.xy - 1;
    int2 px = int2(tid.xy);
    if (px.x > maxPx.x || px.y > maxPx.y)
    {
        return;
    }
    const int debugMode = (int)(Misc4.z + 0.5);
    const float gamma = max(Misc3.w, 1.0);
    const float gain = max(Misc4.x, 0.0);
    const float giFraction = saturate(Misc3.x);
    const float kAmb = Misc4.w;
    const float kSun = Misc5.x;
    const float ratio = Misc5.y;

    // Debug view 8 (added 2026-12-09 late): sky-detection probe. The composite
    // re-encodes with 1/gamma, so store pow(value, gamma):
    //   r = IsSkyDepth(raw depth) ? 1 : 0
    //   g = surface (= !IsSkyDepth) ? 1 : 0
    //   b = raw depth value (0..1)
    // Reading r/g at a known sky pixel tells whether the shader classifies the
    // no-material sky as sky with the depth buffer it is actually given.
    if (debugMode == 8)
    {
        const float d = LoadDepth(px, maxPx);
        const float sky = IsSkyDepth(d) ? 1.0 : 0.0;
        // Raw depth goes in alpha: the band readback prints alpha directly (no
        // gamma round-trip), so this is the exact depth value the shader classified.
        GiTex[px] = float4(pow(sky, gamma), pow(1.0 - sky, gamma), 0.0, saturate(d));
        return;
    }

    // Path-trace bridge with the correction gate closed (ramp * confidence
    // == 0): the bridge branch below would multiply every delta by zero.  Skip
    // the surface reconstruction and the 4-cell footprint completely.  The
    // composite reads gi.rgb * saturate(gi.a), so black with alpha 1 is the
    // same contribution the bridge branch would write.
    if (debugMode == 0 && Misc5.w > 0.5 && !(Misc5.z > 0.0))
    {
        GiTex[px] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }

    float3 P, N, V;
    if (!SurfaceAtPixel(px, maxPx, P, N, V))
    {
        // Sky: untouched by the composite (a = 1), black in every debug view.
        GiTex[px] = float4(0.0, 0.0, 0.0, debugMode == 0 ? 1.0 : 0.0);
        return;
    }

    const uint gw = (uint)Dims.z;
    const uint gh = (uint)Dims.w;
    const float resDiv = max(floor((float)Dims.x / max((float)gw, 1.0) + 0.5), 1.0);
    const float dist = max(length(P - CameraPos.xyz), 1e-3);
    const float tolD = max(Misc3.y, 1e-5);
    const float thN = clamp(Misc3.z, 0.0, 0.999);
    const float normScale = 1.0 / (1.0 - thN);

    // Continuous grid-space coordinate of this pixel's sample footprint.
    float gxf = ((float)px.x + 0.5) / resDiv - 0.5;
    float gyf = ((float)px.y + 0.5) / resDiv - 0.5;
    float fx0 = floor(gxf);
    float fy0 = floor(gyf);
    float fx = gxf - fx0;
    float fy = gyf - fy0;
    int gx0 = (int)fx0;
    int gy0 = (int)fy0;

    float3 acc = float3(0.0, 0.0, 0.0);
    float3 tgtAcc = float3(0.0, 0.0, 0.0);
    float3 rawAcc = float3(0.0, 0.0, 0.0);
    float visAcc = 0.0;
    float wSum = 0.0;
    float rawSum = 0.0;

    [unroll] for (int dy = 0; dy < 2; ++dy)
    {
        [unroll] for (int dx = 0; dx < 2; ++dx)
        {
            float wb = (dx == 0 ? (1.0 - fx) : fx) * (dy == 0 ? (1.0 - fy) : fy);
            if (wb <= 1e-6) continue;
            int gx = clamp(gx0 + dx, 0, (int)gw - 1);
            int gy = clamp(gy0 + dy, 0, (int)gh - 1);
            uint g = (uint)(gy * (int)gw + gx);
            uint slot = GridSlot[g];
            float3 pred = float3(0.0, 0.0, 0.0);
            float3 cellTarget = float3(0.0, 0.0, 0.0);
            float vis = 0.0;
            if (slot != NRC_SKY_SLOT)
            {
                // Same sanitize as the calibration: never let inf/NaN inference reach
                // the composite (it showed as a sun-tracking bright band).
                pred = PredOut[slot].radiance;
                if (!(pred.x >= 0.0) || !(pred.y >= 0.0) || !(pred.z >= 0.0))
                {
                    pred = float3(0.0, 0.0, 0.0);
                }
                pred = min(pred, 64.0);
                vis = GridVis[g];
                if (Misc5.w > 0.5)
                {
                    // Bridge: only cells with a coherent path target take part
                    // in BOTH blends (prediction and target), so the correction
                    // compares like with like.  Invalid cells (silhouette,
                    // sky in the window, outlier) drop out of predM, tgtM and
                    // mask alike, so no prediction is paired with a missing
                    // target near geometry edges.
                    const float4 gt = GridTarget[g];
                    if (gt.w < 0.5) continue;
                    cellTarget = max(gt.rgb, 0.0);
                }
            }
            rawAcc += wb * pred;
            rawSum += wb;
            if (slot == NRC_SKY_SLOT) continue;

            float4 gpos = GridGeom[2u * g];
            float3 Nc = GridGeom[2u * g + 1u].xyz;
            // Plane-distance bilateral test, both directions.  A neighbouring
            // sample on the same surface lies in this pixel's tangent plane
            // (and vice versa) even at a grazing angle; a sample across a depth
            // discontinuity does not, in at least one direction.  Scaled by the
            // view distance so the tolerance is scale free.
            float pdThis = abs(dot(gpos.xyz - P, N)) / dist;
            float pdThat = abs(dot(P - gpos.xyz, Nc)) / dist;
            float pd = max(pdThis, pdThat);
            float wd = saturate(1.0 - pd / tolD);
            wd *= wd;
            float wn = saturate((dot(Nc, N) - thN) * normScale);
            wn *= wn;
            float w = wb * wd * wn;
            if (w <= 0.0) continue;
            acc += w * pred;
            tgtAcc += w * cellTarget;
            visAcc += w * vis;
            wSum += w;
        }
    }

    float bilFrac = (rawSum > 1e-6) ? saturate(wSum / rawSum) : 0.0;
    // A coherent footprint keeps wSum/rawSum ~ 1; one that straddles a
    // discontinuity keeps ~0.5 or less.  Ramp from there to zero so no partial
    // footprint leaks light across a silhouette.
    float mask = saturate((bilFrac - 0.5) / 0.45);
    mask *= mask;
    float3 predM = (wSum > 1e-6) ? acc / wSum : float3(0.0, 0.0, 0.0);
    float3 tgtM = (wSum > 1e-6) ? tgtAcc / wSum : float3(0.0, 0.0, 0.0);
    float3 predRaw = (rawSum > 1e-6) ? rawAcc / rawSum : float3(0.0, 0.0, 0.0);
    float vis = (wSum > 1e-6) ? saturate(visAcc / wSum) : 0.0;

    // Path-trace bridge correction.  It is placed before the hybrid albedo
    // estimate on purpose: the bridge delta needs only predM, tgtM, the
    // geometry mask and the decoded scene value, so it loads SceneColor and
    // raises it to gamma ONCE instead of also computing the unused hybrid
    // albedo/ratio term (which loaded and decoded the same pixel a second time).
    if (debugMode == 0 && Misc5.w > 0.5)
    {
        // Path-trace bridge (F-013-A, 2026-12-20 second investigation): the
        // cache contributes a bounded correction between its cell prediction and
        // the SAME filtered path target it was trained on.  The first tuning
        // added `(pred - tgt)` in raw path-indirect radiance units to the
        // path preview's LINEARISED DISPLAY value - two different unit systems.
        // The preview never adds indirect radiance to the image: it drives
        // `diffuseGain = clamp(0.66 + 0.95*diffuseLum, 0.78, 1.55)` and a 30 %
        // tint on the raster carrier, then an ACES fit and sRGB encode.  A
        // 0.05 radiance delta added to a 0.3 display-linear value is a 17 %
        // display change, and its sign/space is unrelated to the screen
        // quantity NRC_PATH_ADD_PS adds to (`baseLin = pow(preview, gamma)`).
        // What is well-defined in both domains is the DIMENSIONLESS residual:
        //     relErr = (pred - tgt) / (tgt + 0.05)
        // and the correction is applied as a relative modulation of the pixel's
        // own decoded display-linear value (SceneColor is the raster scene the
        // path preview's ACES/sRGB output replaced; its decode is the local
        // luminance scale in the same units the driver adds to):
        //     displayLin = pow(SceneColor, gamma)
        //     delta      = displayLin * clamp(0.5 * relErr, -4%, +4%)
        //                  * agree^2 * clamp(gain, 0, 1) * mask * ramp
        // Layers, all independent:
        //   1. relative residual -> no absolute path-radiance gain leaks into
        //      the display; delta is zero on black and colour-proportional;
        //   2. agreement gate agree = saturate(1 - |relErr|)^2: an untrained
        //      cell (pred ~ 0 -> |relErr| -> 1) or diverging cache contributes 0;
        //      the product relErr * agree^2 peaks at |relErr| = 1/3;
        //   3. bridge gain is capped at 1.0, so a large giGain (25/100) cannot
        //      amplify the correction;
        //   4. ramp (Misc5.z) = host smoothstep over measured TRAINING COVERAGE
        //      (train_steps * train_samples / grid_count) times the held-out
        //      confidence (noise floor / prediction error);
        //   5. hard bound: at most 4 % of the pixel's own display-linear value,
        //      which is <= 0.04 absolute because SceneColor is RGBA8 [0,1].
        // The correction is SIGNED.  The composite must add it as written
        // (out = baseLin + gi.rgb); clamping negative parts away turns an
        // unbiased error into a one-sided brightening bias.
        const float ramp = saturate(Misc5.z);
        const float3 predB = clamp(predM, 0.0, 64.0);
        const float3 tgtB = clamp(tgtM, 0.0, 64.0);
        const float3 relErr = (predB - tgtB) / (tgtB + PATH_BRIDGE_REL_EPS);
        float3 agree = saturate(1.0 - abs(relErr));
        agree *= agree;
        const float gainB = clamp(gain, 0.0, 1.0);
        const float3 bridgeDisp = SceneColor.Load(int3(px, 0)).rgb;
        const float3 displayLin = pow(max(bridgeDisp, 0.0), gamma);
        float3 delta = displayLin
            * clamp(relErr * PATH_BRIDGE_RESPONSE, -PATH_BRIDGE_MAX_REL, PATH_BRIDGE_MAX_REL)
            * agree * (gainB * mask * ramp);
        if (any(isnan(delta)) || any(isinf(delta)))
        {
            delta = float3(0.0, 0.0, 0.0);
        }
        GiTex[px] = float4(delta, 1.0);
        return;
    }

    float3 sceneDisp = SceneColor.Load(int3(px, 0)).rgb;
    float3 albedo = NrcAlbedoEstimate(sceneDisp, N, kAmb, kSun, vis);

    float3 gi = predM * albedo * ratio * gain * mask;
    // Final belt-and-braces clamp: the composite adds this straight to the image, and a
    // single inf/NaN pixel is a saturated band that follows the shadow boundary.
    if (!(gi.x >= 0.0) || !(gi.y >= 0.0) || !(gi.z >= 0.0))
    {
        gi = float3(0.0, 0.0, 0.0);
    }
    gi = min(gi, 64.0);
    float atten = 1.0 - giFraction * gain * mask;
    if (atten < 0.0) atten = 0.0;

    if (debugMode == 0)
    {
        // RTGI: local block lights are traced into the cache target (shadowed,
        // see TraceTargetRadiance) and arrive here through the predicted
        // radiance. No extra unshadowed analytic add: that would double count
        // and would let light leak through occluders.
        GiTex[px] = float4(gi, atten);
        return;
    }

    // Debug views: D is the value that should appear on screen; the composite
    // pass re-encodes with 1/gamma, so store pow(D, gamma).
    float3 D = float3(0.0, 0.0, 0.0);
    if (debugMode == 1)
    {
        // exp tonemap so the full predicted range is legible (radiance ~0.2..8)
        D = 1.0 - exp(-predM);
    }
    else if (debugMode == 2)
    {
        D = albedo;
    }
    else if (debugMode == 3)
    {
        D = float3(mask, mask, mask);
    }
    else if (debugMode == 4)
    {
        // the OLD behaviour: plain bilinear tap, no bilateral mask, no sky fix
        D = 1.0 - exp(-predRaw);
    }
    else if (debugMode == 5)
    {
        // GI term alone on black.  x8 so the structure is visible at small gains.
        D = saturate(gi * 8.0);
    }
    else if (debugMode == 9)
    {
        // Local block lights alone on black (noise-free probe: the term is
        // analytic per pixel, independent of NRC training). With rtx_lights=0
        // this view is black; with lights on it shows their falloff/pools.
        D = 1.0 - exp(-LocalLightsDirect(P, N) * 4.0);
    }
    else if (debugMode == 6)
    {
        D = saturate(N * 0.5 + 0.5);
    }
    else
    {
        D = float3(vis, vis, vis);
    }
    GiTex[px] = float4(pow(saturate(D), gamma), 0.0);
}
