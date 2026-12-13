// Redstone Render — W4.1 sun-visibility mask probe (`redstone-rt::sun_mask`).
//
// This is the *synthetic* mask kernel: it proves the dispatch half of the sun-mask path (RTPSO from
// DXC -> SBT -> DispatchRays over the built TLAS -> RGBA/R32 readback) before the authored
// `rt_sun_cone_shadow.hlsl` (depth unprojection + 336-byte ShaderPackUniforms + per-sample cone)
// is wired in W4.3. The receiver grid and sun direction are root constants, so the probe's CPU
// model is exact:
//
//   receiver point  = (uv.x * scale, originY, uv.y * scale)       in world space
//   sun ray         = from the receiver toward normalize(sunDir)
//   output          = 1.0 lit (no hit), 0.0 shadowed (any hit)
//
// Root signature (ComputeRootPlan::new(1, 1, 8)):
//   b0  32-bit constants: p0 = sunDir.xyz (+pad), p1 = (originY, scale, tMax, 0)
//   table slot 0: t0 = the TLAS SRV
//   table slot 1: u0 = the R32_FLOAT output texture

struct Payload
{
    uint shadowed;
};

cbuffer MaskParams : register(b0)
{
    float4 p0; // sun direction (normalized on the CPU)
    float4 p1; // originY, scale, tMax, unused
};

RaytracingAccelerationStructure gScene : register(t0);
RWTexture2D<float> gVisibility : register(u0);

[shader("raygeneration")]
void RayGen()
{
    uint2 pixel = DispatchRaysIndex().xy;
    uint2 dims = DispatchRaysDimensions().xy;
    float2 uv = float2((float)pixel.x + 0.5f, (float)pixel.y + 0.5f);

    RayDesc ray;
    ray.Origin = float3(uv.x / (float)dims.x * p1.y, p1.x, uv.y / (float)dims.y * p1.y);
    ray.Direction = normalize(p0.xyz);
    ray.TMin = 0.0f;
    ray.TMax = p1.z;

    Payload payload;
    payload.shadowed = 0;
    TraceRay(gScene, RAY_FLAG_FORCE_OPAQUE, 0xFF, 0, 1, 0, ray, payload);

    gVisibility[pixel] = payload.shadowed != 0 ? 0.0f : 1.0f;
}

[shader("closesthit")]
void ClosestHit(inout Payload payload, in BuiltInTriangleIntersectionAttributes attributes)
{
    payload.shadowed = 1;
}

[shader("miss")]
void Miss(inout Payload payload)
{
    payload.shadowed = 0;
}
