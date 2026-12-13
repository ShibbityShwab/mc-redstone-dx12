// rt_hand_denoise_spatial.hlsl - pass A of the hand denoiser (W4.8).
//
// 3x3 / 5x5 cross-bilateral average of the visibility mask. The weights come from
// the guides, never from the signal: a signal-gradient stop would preserve exactly
// the stochastic sun-visibility noise this pass is meant to average.
//
// Guide modes (`Filter.w`, chosen by the CPU from what is actually available):
//   0 = no guide   -> constant 1.0 dummy depth, uniform Gaussian (documented fallback)
//   1 = raw depth  -> depth-difference weight, no normal guide
//   2 = raw depth + G-buffer octahedral normals (the shipped path)
//   3 = G-buffer linear depth + octahedral normals (no raw depth for reprojection)
//
// Bindings (named slots, no base-offset arithmetic):
//   t0 raw mask RGBA16F, t1 depth R32F, t2 normals RGBA16F (dummy if absent),
//   t3 motion (unused here, dummy RGBA16F), t4 history (unused here, dummy RGBA16F)
//   u0 spatial RGBA16F, u1 output stand-in (dummy RGBA16F; the Java target is R16F
//   and is only written by pass B)
//
// Constants: 48 root DWORDs, identical layout to the temporal pass:
//   InvVP 0..15, PrevVP 16..31, CameraPos 32..35, Size 36..39,
//   Filter 40..43, Temporal 44..47.

cbuffer HandConstants : register(b0)
{
    float4x4 InvVP;      // clip -> world (absolute)
    float4x4 PrevVP;     // previous world -> clip (reprojection)
    float4 CameraPos;    // xyz = camera world position, w = 1
    float4 Size;         // xy = size, zw = 1/size
    float4 Filter;       // x = radius px, y = sigma, z = depth tolerance, w = guide mode
    float4 Temporal;     // x = history blend, y = reset, z = motion threshold px, w = parity
};

Texture2D<float4> RawMask : register(t0);
Texture2D<float> DepthTex : register(t1);
Texture2D<float4> GuideTex : register(t2);
Texture2D<float4> MotionTex : register(t3);
Texture2D<float4> HistoryTex : register(t4);

RWTexture2D<float4> SpatialOut : register(u0);
RWTexture2D<float4> OutputOut : register(u1);

// The encoder's companion `SignNotZero` (plain `sign` returns 0 at exactly zero, which breaks the
// axis-aligned pole cases) and the inverse of `OctEncode` in rt_gbuffer.hlsl.
float2 SignNotZero(float2 v)
{
    return float2(v.x >= 0.0 ? 1.0 : -1.0, v.y >= 0.0 ? 1.0 : -1.0);
}

float3 OctDecode(float2 uv)
{
    float2 e = uv * 2.0 - 1.0;
    float3 n = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    if (n.z < 0.0) n.xy = (1.0 - abs(n.yx)) * SignNotZero(n.xy);
    return normalize(n);
}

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
    const float depthTolerance = max(Filter.z, 1e-5);
    const float guideMode = Filter.w;
    const bool useNormals = guideMode > 1.5;
    const float3 centerN = useNormals ? OctDecode(centerGuide.xy) : float3(0.0, 0.0, 1.0);

    float sum = 0.0;
    float weightSum = 0.0;
    const int r = (int)radius;
    for (int dy = -r; dy <= r; ++dy)
    {
        for (int dx = -r; dx <= r; ++dx)
        {
            const int2 q = clamp(px + int2(dx, dy), int2(0, 0), maxPx);
            const float qDepth = DepthTex.Load(int3(q, 0));
            if (!(qDepth > 1e-6) || abs(qDepth - centerDepth) > depthTolerance)
                continue;
            float guideWeight = 1.0;
            if (useNormals)
            {
                const float3 qN = OctDecode(GuideTex.Load(int3(q, 0)).rgb.xy);
                guideWeight = saturate(dot(centerN, qN) * 0.5 + 0.5);
                guideWeight *= guideWeight;
            }
            else if (guideMode > 0.5)
            {
                guideWeight = 1.0 - saturate(abs(qDepth - centerDepth) / depthTolerance);
            }
            const float spatial = exp(-float(dx * dx + dy * dy) / (2.0 * radius * radius));
            const float w = spatial * guideWeight;
            sum += RawMask.Load(int3(q, 0)).r * w;
            weightSum += w;
        }
    }
    const float value = weightSum > 1e-6 ? sum / weightSum : RawMask.Load(int3(px, 0)).r;
    // The guide channels travel with the spatial result so the temporal pass can
    // keep the same edge stops without a second guide read.
    SpatialOut[id.xy] = float4(value, centerGuide.x, centerGuide.y, centerGuide.z);
    OutputOut[id.xy] = 0.0;
}
