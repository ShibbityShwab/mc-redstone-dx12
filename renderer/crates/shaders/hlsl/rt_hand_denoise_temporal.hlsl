// rt_hand_denoise_temporal.hlsl - pass B of the hand denoiser (W4.8).
//
// Temporal reprojection + TAA-style neighbourhood clamp. The previous frame is
// reprojected with the motion vectors, clamped to the 3x3 min/max of the current
// spatial result, and blended with the temporal blend factor. A reset (first frame,
// resize, manual reset, motion-policy reset) bypasses the history; the parity in
// Temporal.w selects which history texture is read (the CPU swaps them each frame).
//
// Bindings: t0 spatial RGBA16F, t1 depth R32F, t2 motion RG2F, t3 history RGBA16F,
// t4 depth stand-in; u0 output RGBA16F, u1 history write RGBA16F.

cbuffer HandConstants : register(b0)
{
    float4x4 InvVP;
    float4x4 CurVP;
    float4 CameraPos;
    float4 Size;
    float4 Filter;    // x = radius, y = sigma, z = guide scale, w = guide source
    float4 Temporal;  // x = history blend, y = reset flag, z = motion threshold, w = parity
};

Texture2D<float4> SpatialTex : register(t0);
Texture2D<float> DepthTex : register(t1);
Texture2D<float2> MotionTex : register(t2);
Texture2D<float4> HistoryTex : register(t3);
Texture2D<float> GuideDepthTex : register(t4);

RWTexture2D<float4> OutputOut : register(u0);
RWTexture2D<float4> HistoryOut : register(u1);

[numthreads(8, 8, 1)]
void CSMain(uint3 id : SV_DispatchThreadID)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    if (id.x >= dims.x || id.y >= dims.y) return;
    const int2 px = (int2)id.xy;
    const int2 maxPx = (int2)(dims - 1u);
    const float4 current = SpatialTex.Load(int3(px, 0));
    const float2 motion = MotionTex.Load(int3(px, 0));
    const bool reset = Temporal.y > 0.5;
    const float2 uv = (float2(px) + 0.5) * Size.zw;
    const float2 prevUv = uv + motion;

    // 3x3 neighbourhood clamp of the current spatial result.
    float lo = current.r;
    float hi = current.r;
    for (int dy = -1; dy <= 1; ++dy)
    {
        for (int dx = -1; dx <= 1; ++dx)
        {
            const int2 q = clamp(px + int2(dx, dy), int2(0, 0), maxPx);
            const float value = SpatialTex.Load(int3(q, 0)).r;
            lo = min(lo, value);
            hi = max(hi, value);
        }
    }

    float result = current.r;
    if (!reset && prevUv.x >= 0.0 && prevUv.x <= 1.0 && prevUv.y >= 0.0 && prevUv.y <= 1.0)
    {
        const int2 prevPx = (int2)(prevUv * Size.xy);
        const float history = HistoryTex.Load(int3(clamp(prevPx, int2(0, 0), maxPx), 0)).r;
        const float clamped = clamp(history, lo, hi);
        const float blend = saturate(Temporal.x);
        result = lerp(current.r, clamped, blend);
    }

    OutputOut[id.xy] = float4(result, current.g, current.b, current.a);
    HistoryOut[id.xy] = float4(result, current.g, current.b, current.a);
}
