// Redstone Render — W4.0 DXR smoke library (`redstone-rt::dxr`).
//
// Compiled at runtime by DXC as `lib_6_3` (RT.md §5). It is deliberately tiny: it proves the
// hardware path (BLAS/TLAS -> RTPSO -> SBT -> DispatchRays -> readback) and the descriptor/state
// contract the real RT passes will reuse, not a visual result.
//
// Scene contract (mirrored by `redstone-rt::dxr::{ndc, ray_hits_scene, expected_counts}`):
//   * every ray starts at (0, 0, -1) with direction (ndc.x, ndc.y, 1);
//   * the only geometry is a quad in the plane z = 0 covering x [-16, 16], y [-16, 0];
//   * the hit point is (ndc.x, ndc.y, 0) at t = 1;
//   * a 64x64 dispatch therefore splits exactly 2048 misses (ndc.y > 0) / 2048 hits (ndc.y < 0).
//
// Output word contract (read back by `dxr::decode_result`):
//   bits  0..7  code:     1 = ClosestHit ran, 2 = Miss ran (0 = TraceRay never returned)
//   bits  8..15 instance: InstanceIndex(), encoded so 0 is a real instance id

struct Payload
{
    uint code;
    uint instance;
};

RaytracingAccelerationStructure gScene : register(t0);
RWStructuredBuffer<uint> gOut : register(u0);

[shader("raygeneration")]
void RayGen()
{
    uint2 pixel = DispatchRaysIndex().xy;
    uint2 dims = DispatchRaysDimensions().xy;

    // Same expression order as `dxr::ndc`: the CPU model is the oracle for this dispatch.
    float2 ndc = float2(
        ((float)pixel.x + 0.5f) / (float)dims.x * 2.0f - 1.0f,
        1.0f - ((float)pixel.y + 0.5f) / (float)dims.y * 2.0f);

    RayDesc ray;
    ray.Origin = float3(0.0f, 0.0f, -1.0f);
    ray.Direction = float3(ndc.x, ndc.y, 1.0f);
    ray.TMin = 0.0f;
    ray.TMax = 1000.0f;

    Payload payload;
    payload.code = 0;
    payload.instance = 0xFFFFFFFFu;

    TraceRay(gScene, RAY_FLAG_FORCE_OPAQUE, 0xFF, 0, 1, 0, ray, payload);

    gOut[pixel.y * dims.x + pixel.x] = payload.code | ((payload.instance & 0xFFu) << 8);
}

[shader("closesthit")]
void ClosestHit(inout Payload payload, in BuiltInTriangleIntersectionAttributes attributes)
{
    payload.code = 1;
    payload.instance = InstanceIndex();
}

[shader("miss")]
void Miss(inout Payload payload)
{
    payload.code = 2;
    payload.instance = 0xFFFFFFFFu;
}
