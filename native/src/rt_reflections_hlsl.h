// GENERATED FILE - do not edit.
// Source: native/shaders/rt_reflections.hlsl
// Regenerate: powershell -ExecutionPolicy Bypass -File .\native\shaders\embed-hlsl.ps1
//
// source sha256 = a97c110555e21d9097f8ce5211581798f184cfd381076109a1835c65c1845496

#pragma once

// SHA-256 of the HLSL source text below (logged by the RT pipeline).
constexpr const char* kRtReflectionsHlslSha256 = "a97c110555e21d9097f8ce5211581798f184cfd381076109a1835c65c1845496";

// Compiled at runtime by DXC into a lib_6_3 DXIL library.
static const char kRtReflectionsHlsl[] = R"RTRF(
// ===========================================================================
// rt_reflections.hlsl - ray-traced water reflections (RTX-Remix port phase 4)
//
// Water identification: vanilla 26.4 does not provide a global ocean water mask
// (its water_mask target is only fed by the boat/feature water-mask phase), so
// this pass finds the water surface itself: one primary ray per pixel against a
// dedicated WATER TLAS (TRANSLUCENT sections, built by the RT scene), then one
// reflection ray against the main chunk TLAS.
//
// Output u0 (RGBA16F, render resolution):
//   rgb = reflected colour (display-encoded, sampled from the world colour)
//   a   = Fresnel weight [0,1] for the composite (0 = not water / no reflection)
//
// Bindings (b0 = ShaderPackUniforms):
//   t0 depth, t1 main TLAS, t2 water TLAS, t3 world-colour copy, u0 output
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
RaytracingAccelerationStructure WaterScene : register(t2);
Texture2D<float4> SceneColor : register(t3);
RWTexture2D<float4> OutReflection : register(u0);

struct ReflectionPayload
{
    float hit;
    float t;
};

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
    const float2 ndc = float2((float(pix.x) + 0.5) * Viewport.z * 2.0 - 1.0,
                              1.0 - (float(pix.y) + 0.5) * Viewport.w * 2.0);
    // Camera basis written by the driver (Options[0..3]); avoids the unreliable InvViewProj
    // inverse basis at large pitches.
    const float3 camRight = Options[0].xyz;
    const float3 camUp = Options[1].xyz;
    const float3 camForward = Options[2].xyz;
    const float2 tanHalf = Options[3].xy;
    const float3 primary = normalize(camForward
        + camRight * (ndc.x * tanHalf.x)
        + camUp * (ndc.y * tanHalf.y));

    ReflectionPayload surface;
    surface.hit = 0.0;
    surface.t = 0.0;
    RayDesc waterRay;
    waterRay.Origin = CameraPosition.xyz;
    waterRay.Direction = primary;
    waterRay.TMin = 0.05;
    waterRay.TMax = 256.0;
    TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE,
        0xFF, 0, 0, 0, waterRay, surface);
    if (surface.hit < 0.5 || surface.t <= 0.0)
    {
        OutReflection[pix] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    const float3 P = waterRay.Origin + primary * surface.t;
    // Still water: flat surface normal. Ripples arrive with the material phase.
    const float3 N = float3(0.0, 1.0, 0.0);
    const float cosT = saturate(dot(-primary, N));
    const float F = saturate(0.02 + 0.98 * pow(1.0 - cosT, 5.0));
    const float3 R = normalize(reflect(primary, N));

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
            const float2 ndcH = clip.xy / clip.w;
            const float2 uv = float2(ndcH.x * 0.5 + 0.5, 0.5 - ndcH.y * 0.5);
            if (uv.x > 0.0 && uv.x < 1.0 && uv.y > 0.0 && uv.y < 1.0)
            {
                const int2 hp2 = (int2)(uv * (float2)dims);
                refl = SceneColor.Load(int3(clamp(hp2, int2(0, 0), (int2)dims - 1), 0)).rgb;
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

