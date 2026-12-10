// ===========================================================================
// rt_lighting.hlsl - RTGI direct-lighting RADIANCE pass (DRAFT, not wired yet)
//
// Status: source only. Not compiled or bound by dx12_rt_scene.cpp yet; the
// shipped path is still the sun-cone visibility mask (rt_lighting=0).
//
// Goal (docs/RTGI-RADIANCE-SPEC.md): replace the single sun-visibility mask
// with a linear radiance signal computed from ALL light sources, so the
// composite can add light in linear space instead of multiplying display-
// encoded colour by a mask (that mask multiply is where the owner-reported
// camera-locked streaks survive).
//
// Reuses the exact reconstruction conventions of rt_sun_cone_shadow.hlsl:
//   b0 = ShaderPackUniforms, t0 = depth, t1 = TLAS, u0 = output
//   InvViewProj maps NDC -> CAMERA-RELATIVE world, CameraPosition added back.
// Bindings added for the light grid (to be wired):
//   t2 = StructuredBuffer<float4> LightData  (2 float4 per light: pos+range,
//        colour+intensity), t3 = StructuredBuffer<uint> grid cell lists
//        (packed light indices), with counts passed through cbuffer Misc.
//
// Output: linear radiance (sun cone + sky dome + block lights), RGBA16F.
// Alpha carries the coverage/mask term for debugging.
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
    float4 Misc;        // x = block-light count, y = sky dome strength, z,w spare
    float4x4 InvViewProj;
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
StructuredBuffer<float4> LightData : register(t2);   // pos.xyz + range, colour.rgb + intensity
StructuredBuffer<uint> LightGrid : register(t3);     // candidate light indices per cell
RWTexture2D<float4> OutRadiance : register(u0);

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

float3 SnapAxis(float3 v)
{
    float3 a = abs(v);
    float3 s = float3(v.x >= 0.0 ? 1.0 : -1.0, v.y >= 0.0 ? 1.0 : -1.0, v.z >= 0.0 ? 1.0 : -1.0);
    if (a.x >= a.y && a.x >= a.z) return float3(s.x, 0.0, 0.0);
    if (a.y >= a.z) return float3(0.0, s.y, 0.0);
    return float3(0.0, 0.0, s.z);
}

float3 SkyDomeRadiance(float3 d)
{
    const float up = saturate(d.y * 0.5 + 0.5);
    // Vanilla-ish gradient; a physical atmosphere belongs to the sky phase.
    return SkyColor.rgb * (0.30 + 0.70 * up * up) * max(Misc.y, 0.0);
}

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

// Direct radiance from the candidate block lights for this cell (one shadow ray each).
float3 BlockLightRadiance(float3 P, float3 N, float tmax)
{
    const uint count = (uint)max(Misc.x, 0.0);
    float3 sum = 0.0;
    [loop] for (uint i = 0; i < count && i < (uint)RT_LIGHT_MAX; ++i)
    {
        const float4 posRange = LightData[i * 2u + 0u];
        const float4 colInt = LightData[i * 2u + 1u];
        const float3 toL = posRange.xyz - P;
        const float d2 = dot(toL, toL);
        if (d2 <= 1e-8) continue;
        const float3 L = toL * rsqrt(d2);
        const float ndl = saturate(dot(N, L));
        if (ndl <= 0.0) continue;
        const float range = max(posRange.w, 0.5);
        const float w = saturate(1.0 - d2 / (range * range));
        const float att = (w * w) / (1.0 + d2);
        const float3 origin = P + N * max(PassParams.z, 0.0);
        ShadowPayload p; p.visible = 0.0;
        RayDesc ray; ray.Origin = origin; ray.Direction = L; ray.TMin = 0.0;
        ray.TMax = min(sqrt(d2) - 1e-3, tmax);
        if (ray.TMax <= 0.0) continue;
        TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_CLOSEST_HIT_SHADER
                 | RAY_FLAG_FORCE_OPAQUE, 0xFF, 0, 0, 0, ray, p);
        sum += colInt.rgb * colInt.w * att * ndl * p.visible;
    }
    return sum;
}

[shader("raygeneration")]
void RadianceRayGen()
{
    const uint2 pix = DispatchRaysIndex().xy;
    const uint2 dims = DispatchRaysDimensions().xy;
    if (pix.x >= dims.x || pix.y >= dims.y) return;
    const int2 px = (int2)pix;
    const float depth = DepthTex.Load(int3(px, 0)).r;
    // Reversed-Z sky: emit the sky radiance instead of a light mask.
    if (!(depth > 1e-6))
    {
        const float2 ndc = float2((px.x + 0.5) * Viewport.z * 2.0 - 1.0,
                                  1.0 - (px.y + 0.5) * Viewport.w * 2.0);
        const float4 p = mul(float4(ndc, 1.0, 1.0), InvViewProj);
        const float3 dir = normalize(p.xyz / p.w);
        OutRadiance[pix] = float4(SkyDomeRadiance(dir), 1.0);
        return;
    }
    const int2 maxPx = (int2)(dims - 1u);
    const float depthR = DepthTex.Load(int3(clamp(px + int2(1, 0), int2(0, 0), maxPx), 0)).r;
    const float depthL = DepthTex.Load(int3(clamp(px - int2(1, 0), int2(0, 0), maxPx), 0)).r;
    const float depthU = DepthTex.Load(int3(clamp(px + int2(0, 1), int2(0, 0), maxPx), 0)).r;
    const float depthD = DepthTex.Load(int3(clamp(px - int2(0, 1), int2(0, 0), maxPx), 0)).r;
    if (!(depthR > 1e-6 && depthL > 1e-6 && depthU > 1e-6 && depthD > 1e-6))
    {
        OutRadiance[pix] = float4(0.0, 0.0, 0.0, 0.0);   // silhouette band: no unreconstructed normal
        return;
    }
    const float3 P = WorldFromDepth(px, depth);
    float3 N = cross(WorldFromDepth(int2(px.x, px.y + 1), depthU) - WorldFromDepth(int2(px.x, px.y - 1), depthD),
                     WorldFromDepth(int2(px.x + 1, px.y), depthR) - WorldFromDepth(int2(px.x - 1, px.y), depthL));
    const float nLen = length(N);
    if (nLen < 1e-12) { OutRadiance[pix] = float4(0.0, 0.0, 0.0, 0.0); return; }
    N /= nLen;
    if (dot(N, CameraPosition.xyz - P) < 0.0) N = -N;
    float3 S = SunDirection.xyz;
    const float sLen = length(S);
    S = sLen > 1e-6 ? S / sLen : float3(0.0, 1.0, 0.0);
    const float tmax = max(PassParams.y, 1.0);
    const float ndl = saturate(dot(N, S));
    const float sunVis = ndl > 0.0 ? SunConeVisibility(P + N * max(PassParams.z, 0.0), N, S, tmax) : 0.0;
    float3 radiance = SkyColor.rgb * ndl * sunVis;      // sun: colour set by caller (irradiance/pi)
    radiance += SkyDomeRadiance(N);                     // ambient dome
    radiance += BlockLightRadiance(P, N, tmax);         // shadowed block lights
    OutRadiance[pix] = float4(radiance, 1.0);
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