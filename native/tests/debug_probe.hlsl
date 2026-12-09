// Harness-only debug raygen: proves what the shader actually sees (depth, sun,
// pass params, reconstructed position) instead of guessing from shadows.
// Output channels: r = depth, g = SunDirection.y, b = PassParams.y / 256,
// a = length(reconstructed camera-relative position) / 100.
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
    float4 Options[4];
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
RWTexture2D<float4> OutColor : register(u0);

[shader("raygeneration")]
void RayGen()
{
    uint2 pix = DispatchRaysIndex().xy;
    uint2 dims = DispatchRaysDimensions().xy;
    if (pix.x >= dims.x || pix.y >= dims.y)
    {
        return;
    }
    float depth = DepthTex.Load(int3((int2)pix, 0)).r;
    float2 ndc = ((float2)pix + 0.5) / (float2)dims * 2.0 - 1.0;
    ndc.y = -ndc.y;
    float4 h = mul(float4(ndc, depth, 1.0), InvViewProj);
    float3 rel = h.xyz / max(abs(h.w), 1e-6);
    OutColor[pix] = float4(depth * 1000.0, SunDirection.y, PassParams.y / 256.0,
        length(rel) / 100.0);
}

struct ProbePayload
{
    float v;
};

[shader("closesthit")]
void ClosestHit(inout ProbePayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.v = 0.0;
}

[shader("miss")]
void Miss(inout ProbePayload payload)
{
    payload.v = 1.0;
}
