// GENERATED FILE - do not edit.
// Source: native/shaders/rt_lighting.hlsl
// Regenerate: powershell -ExecutionPolicy Bypass -File .\native\shaders\embed-hlsl.ps1
//
// source sha256 = 93a61e95f8a7fc56d397c99daab462bf5e7775e52fe44fed82bcfe9cf1677385

#pragma once

// SHA-256 of the HLSL source text below (logged by the RT pipeline).
constexpr const char* kRtLightingHlslSha256 = "93a61e95f8a7fc56d397c99daab462bf5e7775e52fe44fed82bcfe9cf1677385";

// Compiled at runtime by DXC into a lib_6_3 DXIL library.
static const char kRtLightingHlsl[] = R"RTLC(
// ===========================================================================
// rt_lighting.hlsl - RTGI direct-lighting RADIANCE pass (rt_lighting=1)
//
// Goal (docs/RTGI-RADIANCE-SPEC.md): replace the single sun-visibility MASK
// with a linear RADIANCE signal computed from ALL light sources.  The legacy
// mask is a binary/switching visibility that the Java composite multiplies
// into display-encoded colour; that is the substrate of the owner-reported
// camera-locked light/streak artifact.  This pass produces the signal the
// radiance denoiser (FSR Ray Regeneration DIRECT_DIFFUSE) and the linear
// composite consume instead.
//
// Outputs (both RGBA16F, UAVs u0/u1, render resolution):
//   u0 OutRadiance  : shadowed linear radiance
//                     sun cone * N.L * visibility + sky dome + local block lights
//   u1 OutReference : the SAME model with visibility = 1 everywhere, i.e. the
//                     unshadowed reference.  Radiance / reference is the
//                     per-pixel "fraction of light that reaches the surface",
//                     which is scale invariant: it does not depend on the
//                     absolute sun radiance the caller chooses, and it needs no
//                     albedo (albedo cancels in the ratio).  The denoiser
//                     filters u0; the composite resolves the ratio.
//
// Sky pixels (reversed-Z depth at/below the 26.4 far epsilon, and silhouette
// bands) write 0 to BOTH targets.  The composite's sky guard then leaves the
// sky untouched, exactly like the legacy mask's visibility=1 sky passthrough;
// zeroing here also keeps bright sky out of the denoiser's filter kernel.
//
// Reconstruction conventions are copied from rt_sun_cone_shadow.hlsl: b0 =
// ShaderPackUniforms (the exact layout Dx12ShaderPackRenderer.UNIFORM_HEADER
// documents), t0 = depth, t1 = TLAS, camera-relative world from InvViewProj.
//
// Light sources:
//   t2 structured buffer, 2 float4 per light: (pos.xyz, range), (rgb, intensity)
//      - the native side repacks gRtxLightData (native/src/rtx_lights.h).
//   t3 structured buffer, uint grid: [0, 4096) per-cell light count,
//      [4096, 4096 + 4096*24) per-cell candidate light indices (cap 24).
//      The grid is the Horizon-style candidate grid built by
//      rtxLightsBuildGrid() around the camera.  A pixel looks up its own cell
//      and tests at most RT_LIGHT_MAX of the candidates, so the per-pixel ray
//      budget stays bounded while every nearby source is still reachable.
//
// cbuffer fields owned by this pass: PassParams.w = total light count
// (diagnostics/guard), Misc.y = sky dome strength (relative), Misc.z = sun
// radiance strength (relative).  Misc.x stays the display gamma used by the
// NRC/radiance composites, so the light count lives in the unused PassParams.w.
// ===========================================================================

#ifndef RT_SUN_CONE_SAMPLES
#define RT_SUN_CONE_SAMPLES 2
#endif
#ifndef RT_SUN_ANGLE_DEG
#define RT_SUN_ANGLE_DEG 1.5
#endif
#ifndef RT_LIGHT_MAX
#define RT_LIGHT_MAX 8
#endif
// 26.4 reversed-Z: the far plane / no-material sky keeps a depth around
// 1.44e-4 (see docs/RTGI-RADIANCE-SPEC.md and the NRC IsSkyDepth note), so a
// test of `> 1e-6` is NOT a sky test.  3e-4 is the measured NRC value.
#ifndef RT_SKY_DEPTH_EPS
#define RT_SKY_DEPTH_EPS 3e-4
#endif
#define RT_GRID_CELLS 16
#define RT_GRID_CELL_SIZE 8
#define RT_GRID_SPAN (RT_GRID_CELLS * RT_GRID_CELL_SIZE)
#define RT_GRID_CELL_CAP 24
#define RT_GRID_INDEX_BASE 4096

cbuffer ShaderPackUniforms : register(b0)
{
    float4 Viewport;
    float4 Time;
    float4 CameraPosition;
    float4 SunDirection;
    float4 PassParams;
    float4 Sky;
    float4 SkyColor;
    float4 SunsetColor;
    float4 Misc;        // x = light count, y = sky strength, z = sun strength
    float4x4 InvViewProj;
    float4x4 ViewRotation;
    float4 Options[6];
    float4x4 ViewProj;
    float4x4 PrevViewProj;
    float4 PrevCameraPosition;
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
StructuredBuffer<float4> LightData : register(t2);    // 2 float4 per light
StructuredBuffer<uint> LightGrid : register(t3);      // counts + candidate indices
RWTexture2D<float4> OutRadiance : register(u0);
RWTexture2D<float4> OutReference : register(u1);

struct ShadowPayload
{
    float visible;   // miss shader writes 1.0; any hit leaves 0
};

float3 WorldFromDepth(int2 px, float depth)
{
    const float2 ndc = float2((float(px.x) + 0.5) * Viewport.z * 2.0 - 1.0,
                              1.0 - (float(px.y) + 0.5) * Viewport.w * 2.0);
    const float4 p = mul(float4(ndc, depth, 1.0), InvViewProj);
    return p.xyz / p.w + CameraPosition.xyz;
}

// Sky dome ambient (no rays).  Uses the vanilla sky tint the caller wrote into
// SkyColor so the dome inherits dusk warmth; Misc.y is the relative strength.
float3 SkyDomeRadiance(float3 N)
{
    const float up = saturate(N.y * 0.5 + 0.5);
    return SkyColor.rgb * (0.30 + 0.70 * up * up) * max(Misc.y, 0.0);
}

// Soft sun cone: RT_SUN_CONE_SAMPLES rays inside the sun's angular radius.
// The same dither the legacy mask uses, so the radiance signal carries the same
// stochastic penumbra noise the denoiser is designed to resolve.
float SunConeVisibility(float3 P, float3 N, float3 S, float tmax)
{
    const float theta = radians((float)RT_SUN_ANGLE_DEG);
    const float cosThetaMax = cos(theta);
    float3 helper = (abs(S.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    float3 T = normalize(cross(helper, S));
    float3 B = cross(S, T);
    const uint h = (uint)((P.x * 1931.0) + (P.y * 3347.0) + (P.z * 2749.0));
    const uint frame = (uint)max(Time.y, 0.0);
    float visibleSum = 0.0;
    const uint samples = (uint)RT_SUN_CONE_SAMPLES;
    [loop] for (uint i = 0; i < samples; ++i)
    {
        const float2 u = frac(float2(0.7548776662, 0.5698402910) * (float)(frame * samples + i)
                              + frac(float2(h * 0.6180339887, h * 0.7548776662)));
        const float cosAlpha = cosThetaMax >= 1.0 ? 1.0 : lerp(cosThetaMax, 1.0, u.x);
        const float sinAlpha = sqrt(max(0.0, 1.0 - cosAlpha * cosAlpha));
        const float phi = 6.28318530718 * u.y;
        const float3 dir = S * cosAlpha + (T * cos(phi) + B * sin(phi)) * sinAlpha;
        ShadowPayload p; p.visible = 0.0;
        RayDesc ray; ray.Origin = P; ray.Direction = dir; ray.TMin = 0.0; ray.TMax = tmax;
        TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_CLOSEST_HIT_SHADER
                 | RAY_FLAG_FORCE_OPAQUE, 0xFF, 0, 0, 0, ray, p);
        visibleSum += p.visible;
    }
    return visibleSum / (float)max(samples, 1u);
}

// Gather the block lights that reach this pixel's grid cell and integrate them
// analytically (inverse-square + range falloff), with one TLAS shadow ray each.
// ref receives the same integral WITHOUT the visibility term.
void BlockLightRadiance(float3 P, float3 N, float tmax, out float3 rad, out float3 ref)
{
    rad = 0.0;
    ref = 0.0;
    const int3 c = (int3)floor((P - CameraPosition.xyz + 0.5 * RT_GRID_SPAN)
                               / (float)RT_GRID_CELL_SIZE);
    if (any(c < 0) || any(c >= RT_GRID_CELLS))
    {
        return;   // outside the camera-centred 128-block grid
    }
    const uint cell = (uint)((c.y * RT_GRID_CELLS + c.z) * RT_GRID_CELLS + c.x);
    const uint total = (uint)max(PassParams.w, 0.0);
    const uint count = min(min(LightGrid[cell], (uint)RT_LIGHT_MAX), total);
    const float3 origin = P + N * max(PassParams.z, 0.0);
    [loop] for (uint i = 0; i < count; ++i)
    {
        const uint li = LightGrid[RT_GRID_INDEX_BASE + cell * RT_GRID_CELL_CAP + i];
        if (li >= total) continue;
        const float4 posRange = LightData[li * 2u + 0u];
        const float4 colInt = LightData[li * 2u + 1u];
        const float3 toL = posRange.xyz - P;
        const float d2 = dot(toL, toL);
        if (d2 <= 1e-8) continue;
        const float3 L = toL * rsqrt(d2);
        const float ndl = saturate(dot(N, L));
        if (ndl <= 0.0) continue;
        const float range = max(posRange.w, 0.5);
        const float w = saturate(1.0 - d2 / (range * range));
        const float att = (w * w) / (1.0 + d2);
        const float3 e = colInt.rgb * colInt.w * att * ndl;
        ref += e;
        const float t = min(sqrt(d2) - 1e-3, tmax);
        if (t <= 0.0) continue;
        ShadowPayload p; p.visible = 0.0;
        RayDesc ray; ray.Origin = origin; ray.Direction = L; ray.TMin = 0.0; ray.TMax = t;
        TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_CLOSEST_HIT_SHADER
                 | RAY_FLAG_FORCE_OPAQUE, 0xFF, 0, 0, 0, ray, p);
        rad += e * p.visible;
    }
}

[shader("raygeneration")]
void RadianceRayGen()
{
    const uint2 pix = DispatchRaysIndex().xy;
    const uint2 dims = DispatchRaysDimensions().xy;
    if (pix.x >= dims.x || pix.y >= dims.y) return;
    const int2 px = (int2)pix;
    const int2 maxPx = (int2)(dims - 1u);

    const float depth = DepthTex.Load(int3(px, 0)).r;
    const float depthR = DepthTex.Load(int3(clamp(px + int2(1, 0), int2(0, 0), maxPx), 0)).r;
    const float depthL = DepthTex.Load(int3(clamp(px - int2(1, 0), int2(0, 0), maxPx), 0)).r;
    const float depthU = DepthTex.Load(int3(clamp(px + int2(0, 1), int2(0, 0), maxPx), 0)).r;
    const float depthD = DepthTex.Load(int3(clamp(px - int2(0, 1), int2(0, 0), maxPx), 0)).r;

    // Sky / silhouette: no surface to shade.  Zero both targets; the resolve
    // leaves these pixels untouched (visibility = 1).
    if (!(depth > RT_SKY_DEPTH_EPS) || !(depthR > RT_SKY_DEPTH_EPS)
        || !(depthL > RT_SKY_DEPTH_EPS) || !(depthU > RT_SKY_DEPTH_EPS)
        || !(depthD > RT_SKY_DEPTH_EPS))
    {
        OutRadiance[pix] = float4(0.0, 0.0, 0.0, 0.0);
        OutReference[pix] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    const float3 P = WorldFromDepth(px, depth);
    float3 N = cross(WorldFromDepth(int2(px.x, px.y + 1), depthU) - WorldFromDepth(int2(px.x, px.y - 1), depthD),
                     WorldFromDepth(int2(px.x + 1, px.y), depthR) - WorldFromDepth(int2(px.x - 1, px.y), depthL));
    const float nLen = length(N);
    if (nLen < 1e-12)
    {
        OutRadiance[pix] = float4(0.0, 0.0, 0.0, 0.0);
        OutReference[pix] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    N /= nLen;
    if (dot(N, CameraPosition.xyz - P) < 0.0) N = -N;

    float3 S = SunDirection.xyz;
    const float sLen = length(S);
    S = sLen > 1e-6 ? S / sLen : float3(0.0, 1.0, 0.0);
    const float tmax = max(PassParams.y, 1.0);
    const float ndl = saturate(dot(N, S));

    float3 radiance = 0.0;
    float3 reference = 0.0;

    // Sun: colour (SunsetColor, warm) * relative strength Misc.z.  The absolute
    // scale cancels in radiance/reference; it only changes the diagnostic units.
    const float3 sunColor = SunsetColor.rgb * max(Misc.z, 0.0);
    const float3 biasP = P + N * max(PassParams.z, 0.0);
    if (ndl > 0.0)
    {
        const float vis = SunConeVisibility(biasP, N, S, tmax);
        radiance += sunColor * ndl * vis;
        reference += sunColor * ndl;
    }

    // Sky dome ambient: unoccluded by construction (a sun shadow does not
    // remove the sky), so it appears in both terms and lifts the shadow ratio.
    const float3 dome = SkyDomeRadiance(N);
    radiance += dome;
    reference += dome;

    // Local block lights (the Horizon-style candidate grid).
    float3 blRad, blRef;
    BlockLightRadiance(P, N, tmax, blRad, blRef);
    radiance += blRad;
    reference += blRef;

    OutRadiance[pix] = float4(max(radiance, 0.0), 1.0);
    OutReference[pix] = float4(max(reference, 0.0), 1.0);
}

[shader("closesthit")]
void ClosestHit(inout ShadowPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.visible = 0.0;
}

[shader("miss")]
void Miss(inout ShadowPayload payload)
{
    payload.visible = 1.0;   // reached the sun / a light unobstructed
}
)RTLC";

