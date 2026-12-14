// rt_surface_class.hlsl — the true surface-class mask (sky/cloud/water/opaque).
//
// The G-buffer used to decide "no surface" from the raw reversed-Z depth alone: `depth <= 3e-4`
// is the shared `SkyDepth::FAR_EPSILON` rule, and in a `near/z` depth convention it is also a
// distance cutoff (`depth = near / z`, so `<= 3e-4` means `z >= 0.05 / 3e-4 = 166.7` blocks).
// That is exactly where 26.4's far-plane sky band, the cloud layer and far terrain overlap, so
// every surface beyond ~167 blocks was written with the `linearDepth = 0` sentinel and the Ray
// Regeneration resolve set its visibility to 1 — the direct sun shadow was removed for far
// terrain while the sun-cone mask (ray length 256 blocks) had already computed it.
//
// This pass decides the class from GEOMETRY, not from a depth epsilon:
//
//   * `depth > 0` and `depth > band`      -> opaque surface. Nearer than the ambiguous band, so
//                                            the old rule also called it a surface: identical.
//   * otherwise (far/sky band, or clear 0) -> trace ONE primary ray from the camera to the
//                                            depth-reconstructed point against the scene TLAS
//                                            (+ the water TLAS first). A hit proves the depth
//                                            sample is geometry: the pixel is a surface and
//                                            keeps its real linear depth. A miss proves the
//                                            depth sample is not in the ray-traced scene: it is
//                                            sky, cloud, or uncovered terrain.
//
// The class set is the G-buffer's `GbufSurfaceClass`:
//   0 = no surface (sky / cloud / not in the RT scene)
//   1 = opaque surface
//   2 = water surface (the water TLAS has coverage in front of the depth sample)
//
// Bindings: b0 = SurfaceClassConstants, t0 depth, t1 main TLAS, t2 water TLAS, u0 R32F class.
// The SBT exports are the same `RayGen`/`ClosestHit`/`Miss` names the mask/reflection libraries
// use, so the shared RTPSO builder owns the state object and the 64-byte-aligned SBT.
//
// Risk (reported, not hidden): this mask is only as complete as the RT scene. A pixel whose
// surface is not in the TLAS (unloaded section, entity, block entity) is classified no-surface,
// and the guide then passes it through. That is strictly better than the old depth rule — which
// classified EVERY far pixel no-surface — but it is not a coverage guarantee. The G-buffer keeps
// the depth rule as its fallback when this pass is unavailable, and the provenance line says
// which source produced the classification.
//
// The primary ray is only traced for the ambiguous band (depth <= band), so the pass costs one
// DispatchRays with an early-out for the (majority) near pixels and one ray for the rest.

cbuffer SurfaceClassConstants : register(b0)
{
    float4x4 InvViewProj;    // NDC -> camera-relative world (the mask/G-buffer convention)
    float4 CameraPosition;   // xyz = camera world position, w = 1
    float4 Size;             // xy = render size, zw = 1/size
    float4 Params;           // x = ambiguous reversed-Z band, y = ray tMax slack (blocks),
                             // z = 1 when the water TLAS is bound, w = unused
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
RaytracingAccelerationStructure WaterScene : register(t2);
RWTexture2D<float> ClassOut : register(u0);

#define SURFACE_CLASS_NONE 0.0
#define SURFACE_CLASS_OPAQUE 1.0
#define SURFACE_CLASS_WATER 2.0

struct SurfaceClassPayload
{
    float hit;
};

// Same reconstruction as `rt_sun_cone_shadow.hlsl`: the game renders reversed-Z, the depth is
// used verbatim as NDC z, the matrix is JOML column-major so the transform is `mul(A, v)`, and
// the result is CAMERA-RELATIVE world (the camera sits at the origin of that space).
float3 WorldFromDepth(int2 px, float depth)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    const float2 ndc = float2((float(px.x) + 0.5) / (float)dims.x * 2.0 - 1.0,
                              1.0 - (float(px.y) + 0.5) / (float)dims.y * 2.0);
    const float4 h = mul(InvViewProj, float4(ndc, depth, 1.0));
    float w = h.w;
    if (abs(w) < 1e-6)
    {
        w = (h.w < 0.0) ? -1e-6 : 1e-6;
    }
    return h.xyz / w;
}

[shader("raygeneration")]
void RayGen()
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    const uint2 pix = DispatchRaysIndex().xy;
    if (pix.x >= dims.x || pix.y >= dims.y)
    {
        return;
    }
    const int2 px = (int2)pix;
    const float depth = DepthTex.Load(int3(px, 0));
    // Reversed-Z clear value and any non-finite sample: no surface. There is nothing to trace.
    if (!(depth > 0.0) || !isfinite(depth))
    {
        ClassOut[pix] = SURFACE_CLASS_NONE;
        return;
    }
    // Nearer than the ambiguous band: this is a surface by construction. The old depth rule
    // called the very same texel a surface, so this branch cannot change an image.
    if (depth > Params.x)
    {
        ClassOut[pix] = SURFACE_CLASS_OPAQUE;
        return;
    }

    // Ambiguous band: sky, clouds and far terrain share it. Ask the ray-traced scene.
    const float3 P = WorldFromDepth(px, depth);
    const float distance = length(P);
    if (!(distance > 0.0) || !isfinite(distance))
    {
        ClassOut[pix] = SURFACE_CLASS_NONE;
        return;
    }
    const float3 direction = P / distance;
    RayDesc ray;
    ray.Origin = CameraPosition.xyz;
    ray.Direction = direction;
    ray.TMin = 0.0;
    // The depth sample IS the point we are testing. A tiny slack absorbs the depth-buffer
    // quantisation / pixel-centre reconstruction error; nothing behind the sample is reached.
    ray.TMax = distance + max(Params.y, 0.0);

    if (Params.z > 0.5)
    {
        // Water first: the water TLAS surface is always in front of the opaque depth sample it
        // is drawn over, so a hit inside the sample's distance means the pixel is water.
        SurfaceClassPayload water;
        water.hit = 0.0;
        TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE,
            0xFF, 0, 0, 0, ray, water);
        if (water.hit > 0.5)
        {
            ClassOut[pix] = SURFACE_CLASS_WATER;
            return;
        }
    }

    SurfaceClassPayload surface;
    surface.hit = 0.0;
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE,
        0xFF, 0, 0, 0, ray, surface);
    ClassOut[pix] = surface.hit > 0.5 ? SURFACE_CLASS_OPAQUE : SURFACE_CLASS_NONE;
}

[shader("closesthit")]
void ClosestHit(inout SurfaceClassPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.hit = 1.0;
}

[shader("miss")]
void Miss(inout SurfaceClassPayload payload)
{
    payload.hit = 0.0;
}
