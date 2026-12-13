cbuffer Params : register(b0)
{
    row_major float4x4 gCurVP;      // world -> clip (current)
    row_major float4x4 gInvVP;      // clip -> world (current)
    row_major float4x4 gPrevVP;     // world -> clip (previous)
    float4 gCameraPos;              // xyz = world camera position
    float2 gRenderSize;
    float  gRoughness;              // synthesised constant (no G-buffer)
    float  gSignalMode;             // 0 = visibility [0,1], 1 = ray hit distance
    float  gDiffuseScalar;          // synthesised (no G-buffer)
    float  gSpecularScalar;         // synthesised (no G-buffer)
    float  gPenumbraPixels;         // radius of the rotated disk tap
    float  gFramePhase;             // animated per frame so history integrates
};

Texture2D<float>   tRawDepth   : register(t0);
Texture2D<float2>  tRawMv      : register(t1);
Texture2D<float4>  tVisibility : register(t2);

RWTexture2D<float>  uLinearDepth : register(u0);
RWTexture2D<float4> uNormals     : register(u1);
RWTexture2D<float4> uMotion      : register(u2);
RWTexture2D<float>  uSignal      : register(u3);
RWTexture2D<float4> uDiffuseAlb  : register(u4);
RWTexture2D<float4> uSpecularAlb : register(u5);

float3 WorldFromPixel(int2 px, float depthValue)
{
    float2 uv = (float2(px) + 0.5) / gRenderSize;
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depthValue, 1.0);
    float4 w = mul(clip, gInvVP);
    if (abs(w.w) < 1e-7) return float3(0.0, 0.0, 0.0);
    return w.xyz / w.w;
}

// Octahedral encoding exactly as documented by AMD (denoising.md 5.3.1).
float2 NormalToOctahedronUv(float3 N)
{
    N.xy /= abs(N.x) + abs(N.y) + abs(N.z);
    float2 k = sign(N.xy);
    if (N.z < 0.0) N.xy = (1.0 - abs(N.yx)) * k;
    return N.xy * 0.5 + 0.5;
}

[numthreads(8, 8, 1)]
void CSMain(uint3 tid : SV_DispatchThreadID)
{

    uint w = (uint)gRenderSize.x;
    uint h = (uint)gRenderSize.y;
    if (tid.x >= w || tid.y >= h) return;
    int2 px = int2((int)tid.x, (int)tid.y);

    float d = tRawDepth.Load(int3(px, 0));

    // Minecraft renders REVERSED-Z: the depth buffer is cleared to 0 and that
    // exact 0 is what a sky pixel (no geometry) keeps. It is NOT a distance:
    // feeding it through invVP yields the FAR-PLANE point (the projection here
    // has far = 1024), so the denoiser used to receive ~1024 blocks of "linear
    // depth" for the sky - a huge finite depth INSIDE its reprojection frustum.
    // The visible result was every sky/far texel - which is exactly the set the
    // mask marks lit - coming back as 0 from the denoiser.
    //
    // The documented way to say "no surface here" is a linear depth OUTSIDE
    // linearDepthBounds: ffx_denoiser.h @post says passthrough is enabled for
    // signal texels whose absolute linear depth is outside the bounds, and for
    // the dominant-light signal the passthrough converts the ray hit distance
    // to visibility (FP16_MAX -> 1). So sky gets depth 0, i.e. passthrough.
    const bool isSky = !(d > 1e-6);

    // --- linear depth: clip.w IS view-space z (AMD denoising.md 5.2.1) ---
    float3 P = WorldFromPixel(px, d);
    float4 curClip = mul(float4(P, 1.0), gCurVP);
    float4 prevClip = mul(float4(P, 1.0), gPrevVP);
    float linZ = isSky ? 0.0 : curClip.w;
    float prevLinZ = isSky ? 0.0 : prevClip.w;
    uLinearDepth[px] = linZ;

    // --- normals derived from depth (central differences in world space) ---
    int2 maxPx = int2((int)w - 1, (int)h - 1);
    int2 zero2 = int2(0, 0);
    int2 pxR = clamp(px + int2(1, 0), zero2, maxPx);
    int2 pxL = clamp(px - int2(1, 0), zero2, maxPx);
    int2 pxU = clamp(px + int2(0, 1), zero2, maxPx);
    int2 pxD = clamp(px - int2(0, 1), zero2, maxPx);
    float3 Pr = WorldFromPixel(pxR, tRawDepth.Load(int3(pxR, 0)));
    float3 Pl = WorldFromPixel(pxL, tRawDepth.Load(int3(pxL, 0)));
    float3 Pu = WorldFromPixel(pxU, tRawDepth.Load(int3(pxU, 0)));
    float3 Pd = WorldFromPixel(pxD, tRawDepth.Load(int3(pxD, 0)));

    float3 n = cross(Pu - Pd, Pr - Pl);
    float len = length(n);
    if (len < 1e-12) {
        n = float3(0.0, 1.0, 0.0);   // degenerate / sky: flat
    } else {
        n /= len;
        // P is camera-RELATIVE: gInvVP is inverse(projection * viewRotation)
        // (the renderer's camera-relative convention, see
        // Dx12ShaderPackRenderer's camera block). The camera therefore sits at
        // the ORIGIN, so the vector from the surface to the camera is -P.
        // Using gCameraPos here mixed camera-relative world space with the
        // absolute world camera position and flipped the normals of roughly
        // half the surfaces (ceilings, and every wall whose outward normal
        // opposed the camera's position vector) - the denoiser then treated
        // those pixels as facing away from the sun and collapsed them to 0.
        if (dot(n, -P) < 0.0) n = -n;   // always face the camera
    }
    // material type 0 (default) -> alpha = 0/3 = 0
    uNormals[px] = float4(NormalToOctahedronUv(n), gRoughness, 0.0);

    // --- motion vectors: XY reused verbatim from the FSR 4 capture, Z derived ---
    float2 mvPx = tRawMv.Load(int3(px, 0));
    uMotion[px] = float4(mvPx / gRenderSize, prevLinZ - linZ, 0.0);

    // --- noisy signal -------------------------------------------------------
    // Our RT pass traces exactly ONE ray per pixel, so the raw mask is a
    // deterministic 0/1 step. AMD's denoisers are edge-preserving and pass such
    // a step through untouched (measured). Sampling the mask at a per-pixel,
    // per-frame rotated disk offset turns the step into a stochastic visibility
    // estimate whose local mean is a soft ramp - real noise for the ML denoiser
    // to remove, resolved temporally into a stable penumbra.
    float2 jitter = float2(0.0, 0.0);
    if (gPenumbraPixels > 0.0) {
        float2 seed = (float2(px) + 0.5) * float2(0.7548776662, 0.5698402910);
        float a = frac(dot(seed, float2(1.0, 1.0)) + gFramePhase * 0.6180339887) * 6.28318530718;
        float rad = gPenumbraPixels * sqrt(frac(seed.x * 7.919 + gFramePhase * 0.4142135624));
        jitter = float2(cos(a), sin(a)) * rad;
    }
    int2 spx = clamp(px + int2(floor(jitter + 0.5)), zero2, maxPx);
    float vis = saturate(tVisibility.Load(int3(spx, 0)).r);
    uSignal[px] = (gSignalMode > 0.5) ? (vis * 65504.0) : vis;

    // Synthesised constant albedo (no G-buffer): required by the
    // dominant-light-visibility contract.
    uDiffuseAlb[px] = float4(gDiffuseScalar, gDiffuseScalar, gDiffuseScalar, 1.0);
    uSpecularAlb[px] = float4(gSpecularScalar, gSpecularScalar, gSpecularScalar, 1.0);
}
