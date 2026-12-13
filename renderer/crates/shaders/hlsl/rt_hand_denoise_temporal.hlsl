// rt_hand_denoise_temporal.hlsl - pass B of the hand denoiser (W4.8).
//
// Temporal reprojection + TAA-style neighbourhood clamp. The previous frame is
// reprojected with camera-only motion vectors derived from the raw reversed-Z depth
// and the current/previous world->clip matrices (the W4.8 ABI passes no MV texture;
// this is the same camera motion the FSR capture carries in the oracle), clamped to
// the 3x3 min/max of the current spatial result, and blended with the history
// weight. A reset (first frame, resize, manual reset) bypasses the history; the CPU
// swaps the two history textures by parity every frame.
//
// The output target is the Java-owned R16_FLOAT hand target, so u0/u1 are
// single-channel views; the spatial pass's guide channels (gba) are not carried into
// the history (the signal is single-channel visibility).
//
// Bindings: t0 spatial RGBA16F, t1 depth R32F, t2 motion stand-in (dummy RGBA16F),
// t3 history R16F, t4 depth stand-in (dummy R32F); u0 output R16F, u1 history R16F.

cbuffer HandConstants : register(b0)
{
    float4x4 InvVP;      // clip -> world (absolute)
    float4x4 PrevVP;     // previous world -> clip (reprojection)
    float4 CameraPos;    // xyz = camera world position, w = 1
    float4 Size;         // xy = size, zw = 1/size
    float4 Filter;       // x = radius, y = sigma, z = depth tolerance, w = guide mode
    float4 Temporal;     // x = history blend, y = reset, z = motion threshold px, w = parity
};

Texture2D<float4> SpatialTex : register(t0);
Texture2D<float> DepthTex : register(t1);
Texture2D<float4> MotionTex : register(t2);
Texture2D<float> HistoryTex : register(t3);
Texture2D<float> GuideDepthTex : register(t4);

RWTexture2D<float> OutputOut : register(u0);
RWTexture2D<float> HistoryOut : register(u1);

[numthreads(8, 8, 1)]
void CSMain(uint3 id : SV_DispatchThreadID)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    if (id.x >= dims.x || id.y >= dims.y) return;
    const int2 px = (int2)id.xy;
    const int2 maxPx = (int2)(dims - 1u);
    const float4 current = SpatialTex.Load(int3(px, 0));
    const bool reset = Temporal.y > 0.5;
    const float2 uv = (float2(px) + 0.5) * Size.zw;

    // Camera-only motion: the guide modes 1 and 2 carry raw reversed-Z depth, which
    // reconstructs the world point through InvVP and reprojects through PrevVP.
    // Modes 0 (no depth) and 3 (linear guide depth) cannot reconstruct clip space.
    const float guideMode = Filter.w;
    const float depth = DepthTex.Load(int3(px, 0));
    float2 motion = float2(0.0, 0.0);
    if (guideMode > 0.5 && guideMode < 2.5 && depth > 1e-6)
    {
        const float2 ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
        const float4 h = mul(InvVP, float4(ndc, depth, 1.0));
        if (abs(h.w) > 1e-7)
        {
            const float3 world = h.xyz / h.w;
            const float4 prevClip = mul(PrevVP, float4(world, 1.0));
            if (prevClip.w > 1e-6)
            {
                const float2 prevUv = float2(prevClip.x / prevClip.w * 0.5 + 0.5,
                                             0.5 - prevClip.y / prevClip.w * 0.5);
                motion = prevUv - uv;
            }
        }
    }
    // A large motion vector is a reprojection discontinuity, not a valid history
    // lookup; the motion threshold (pixels) turns it into a reset for this pixel.
    const float motionPx = length(motion * Size.xy);
    const bool rejectMotion = motionPx > max(Temporal.z, 1e-4);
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
    if (!reset && !rejectMotion
        && prevUv.x >= 0.0 && prevUv.x <= 1.0 && prevUv.y >= 0.0 && prevUv.y <= 1.0)
    {
        const int2 prevPx = (int2)(prevUv * Size.xy);
        const float history = HistoryTex.Load(int3(clamp(prevPx, int2(0, 0), maxPx), 0));
        const float clamped = clamp(history, lo, hi);
        const float blend = saturate(Temporal.x);
        result = lerp(current.r, clamped, blend);
    }

    OutputOut[id.xy] = result;
    HistoryOut[id.xy] = result;
}
