// GENERATED FILE - do not edit.
// Source: native/shaders/rt_reflections.hlsl
// Regenerate: powershell -ExecutionPolicy Bypass -File .\native\shaders\embed-hlsl.ps1
//
// source sha256 = 71790b53fa7004a26a7cea42bd23985479db146247b741bb028a6a4a6919df5a

#pragma once

// SHA-256 of the HLSL source text below (logged by the RT pipeline).
constexpr const char* kRtReflectionsHlslSha256 = "71790b53fa7004a26a7cea42bd23985479db146247b741bb028a6a4a6919df5a";

// Compiled at runtime by DXC into a lib_6_3 DXIL library.
static const char kRtReflectionsHlsl[] = R"RTRF(
// ===========================================================================
// rt_reflections.hlsl - ray-traced water reflections (RTX-Remix port phase 4)
//
// One reflection ray per WATER pixel, against the same chunk TLAS the sun and
// radiance passes already use. The water surface is located from the frontend's
// R32_FLOAT water mask (reversed-Z surface depth), NOT from the depth buffer:
// water is translucent and does not write depth, so the depth buffer at those
// pixels belongs to whatever opaque geometry is behind the water.
//
// Hit shading samples the already-rendered world-colour copy at the hit's
// projected screen position (screen-space probe of the ray hit). This gives
// real reflections of the terrain without a second material pass, at the cost
// of missing off-screen geometry (falls back to the sky for those hits).
//
// Output u0 (RGBA16F, render resolution):
//   rgb = reflected colour (display-encoded, sampled from the world colour)
//   a   = Fresnel weight [0,1] for the composite (0 = not water / no reflection)
//
// Bindings mirror the radiance pass layout (b0 = ShaderPackUniforms):
//   t0 depth, t1 TLAS, t2 water mask, t3 world-colour copy, u0 output
// ===========================================================================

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
    float4 Misc;
    float4x4 InvViewProj;
    float4x4 ViewRotation;
    float4 Options[6];
    float4x4 ViewProj;
    float4x4 PrevViewProj;
    float4 PrevCameraPosition;
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
Texture2D<float> WaterMask : register(t2);
Texture2D<float4> SceneColor : register(t3);
RWTexture2D<float4> OutReflection : register(u0);

struct ReflectionPayload
{
    float hit;
    float t;
};

float3 WorldFromDepth(int2 px, float depth)
{
    const float2 ndc = float2((float(px.x) + 0.5) * Viewport.z * 2.0 - 1.0,
                              1.0 - (float(px.y) + 0.5) * Viewport.w * 2.0);
    const float4 p = mul(float4(ndc, depth, 1.0), InvViewProj);
    return p.xyz / p.w + CameraPosition.xyz;
}

// Cheap sky for rays that leave the scene: the same relative sun/dome colours
// the radiance pass uses, so a reflection of the sky reads as sky.
float3 SkyRadiance(float3 dir)
{
    const float3 S = normalize(SunDirection.xyz);
    const float up = saturate(dir.y * 0.5 + 0.5);
    float3 c = SkyColor.rgb * (0.30 + 0.70 * up * up) * max(Misc.y, 0.0);
    c += SunsetColor.rgb * max(Misc.z, 0.0) * 0.25
        * pow(saturate(dot(dir, S)), 8.0);
    return c;
}

[shader("raygeneration")]
void ReflectionRayGen()
{
    const uint2 pix = DispatchRaysIndex().xy;
    const uint2 dims = DispatchRaysDimensions().xy;
    if (pix.x >= dims.x || pix.y >= dims.y) return;
    const int2 px = (int2)pix;

    // Not sky? (reversed-Z far epsilon, same rule as the radiance pass.)
    const float depth = DepthTex.Load(int3(px, 0)).r;
    if (!(depth > 3e-4))
    {
        OutReflection[pix] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    // Only water reflects in this phase. The mask stores the water surface
    // depth (reversed-Z); > 0 means a water surface is present at this pixel.
    const float surfaceDepth = WaterMask.Load(int3(px, 0)).r;
    if (!(surfaceDepth > 0.0))
    {
        OutReflection[pix] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    const float3 P = WorldFromDepth(px, surfaceDepth);
    const float3 V = normalize(P - CameraPosition.xyz);
    // Still water: flat surface normal. Ripples arrive with the material phase.
    const float3 N = float3(0.0, 1.0, 0.0);
    float3 R = reflect(V, N);
    R = normalize(R);

    // Fresnel: F0 = 0.02 for water; Schlick. This is the blend weight the
    // composite will use, and the probe's coverage signal.
    const float cosT = saturate(dot(-V, N));
    const float F = saturate(0.02 + 0.98 * pow(1.0 - cosT, 5.0));

    ReflectionPayload payload;
    payload.hit = 0.0;
    payload.t = 0.0;
    RayDesc ray;
    ray.Origin = P + N * 0.02;
    ray.Direction = R;
    ray.TMin = 0.0;
    ray.TMax = 256.0;
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE,
        0xFF, 0, 0, 0, ray, payload);

    float3 refl = SkyRadiance(R);
    if (payload.hit > 0.5 && payload.t > 0.0)
    {
        const float3 H = ray.Origin + R * payload.t;
        const float4 clip = mul(float4(H - CameraPosition.xyz, 1.0), ViewProj);
        if (clip.w > 1e-5)
        {
            const float2 ndc = clip.xy / clip.w;
            const float2 uv = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
            if (uv.x > 0.0 && uv.x < 1.0 && uv.y > 0.0 && uv.y < 1.0)
            {
                const int2 hp = (int2)(uv * (float2)dims);
                refl = SceneColor.Load(int3(clamp(hp, int2(0, 0), (int2)dims - 1), 0)).rgb;
            }
        }
    }

    OutReflection[pix] = float4(refl * F, F);
}

[shader("closesthit")]
void ClosestHit(inout ReflectionPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.hit = 1.0;
    payload.t = RayTCurrent();
}

[shader("miss")]
void Miss(inout ReflectionPayload payload)
{
    payload.hit = 0.0;
    payload.t = 0.0;
}
)RTRF";

