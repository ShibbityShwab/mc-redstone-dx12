// rt_hand_denoise_spatial.hlsl - pass A of the hand denoiser (W4.8).
//
// 5x5 cross-bilateral average of the visibility mask, guided by the G-buffer normals
// when they exist and by raw depth otherwise (filter.w = guide source). The output is
// R16F-like RGBA16F; pass B (temporal) reads it as t0.
//
// Bindings (named slots, no base-offset arithmetic):
//   t0 raw mask RGBA16F, t1 depth R32F, t2 normals RGBA16F (fallback: raw depth),
//   t3 motion RG | depth R (unused here), t4 history (unused here)
//   u0 spatial RGBA16F, u1 output/history write (unused here)

cbuffer HandConstants : register(b0)
{
    float4x4 InvVP;
    float4x4 CurVP;
    float4 CameraPos;
    float4 Size;      // xy = size, zw = 1/size
    float4 Filter;    // x = radius px, y = sigma (visibility), z = guide scale, w = guide source (1 = normals, 0 = depth)
    float4 Temporal;  // x = history blend, y = reset flag, z = motion threshold, w = parity
};

Texture2D<float4> RawMask : register(t0);
Texture2D<float> DepthTex : register(t1);
Texture2D<float4> GuideTex : register(t2);
Texture2D<float2> MotionTex : register(t3);
Texture2D<float4> HistoryTex : register(t4);

RWTexture2D<float4> SpatialOut : register(u0);
RWTexture2D<float4> OutputOut : register(u1);

[numthreads(8, 8, 1)]
void CSMain(uint3 id : SV_DispatchThreadID)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    if (id.x >= dims.x || id.y >= dims.y) return;
    const int2 px = (int2)id.xy;
    const int2 maxPx = (int2)(dims - 1u);
    const float centerDepth = DepthTex.Load(int3(px, 0));
    const float3 centerGuide = GuideTex.Load(int3(px, 0)).rgb;
    const float radius = clamp(Filter.x, 1.0, 3.0);
    const float sigma = max(Filter.y, 1e-4);
    const bool useNormals = Filter.w > 0.5;

    float sum = 0.0;
    float weightSum = 0.0;
    const int r = (int)radius;
    for (int dy = -r; dy <= r; ++dy)
    {
        for (int dx = -r; dx <= r; ++dx)
        {
            const int2 q = clamp(px + int2(dx, dy), int2(0, 0), maxPx);
            const float qDepth = DepthTex.Load(int3(q, 0));
            if (!(qDepth > 1e-6) || abs(qDepth - centerDepth) > 0.02)
                continue;
            float guideWeight;
            if (useNormals)
            {
                const float3 qGuide = GuideTex.Load(int3(q, 0)).rgb;
                guideWeight = saturate(dot(centerGuide, qGuide) * 0.5 + 0.5);
                guideWeight *= guideWeight;
            }
            else
            {
                guideWeight = 1.0 - saturate(abs(qDepth - centerDepth) / max(Filter.z, 1e-5));
            }
            const float spatial = exp(-float(dx * dx + dy * dy) / (2.0 * radius * radius));
            const float w = spatial * guideWeight;
            sum += RawMask.Load(int3(q, 0)).r * w;
            weightSum += w;
        }
    }
    const float value = weightSum > 1e-6 ? sum / weightSum : RawMask.Load(int3(px, 0)).r;
    SpatialOut[id.xy] = float4(value, centerGuide.x, centerGuide.y, centerGuide.z);
    OutputOut[id.xy] = 0.0;
}
