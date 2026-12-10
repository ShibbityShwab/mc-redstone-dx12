// GENERATED FILE - do not edit.
// Source: native/shaders/rt_sun_cone_shadow.hlsl
// Regenerate: powershell -ExecutionPolicy Bypass -File .\native\shaders\embed-hlsl.ps1
//
// source sha256 = bf0ea4ec027aed5a5b2277df2adde71af80efa8f497e2d511994e9d3482bd58d

#pragma once

// SHA-256 of the HLSL source text below (logged by the RT pipeline).
constexpr const char* kRtSunConeHlslSha256 = "bf0ea4ec027aed5a5b2277df2adde71af80efa8f497e2d511994e9d3482bd58d";

// Compiled at runtime by DXC into a lib_6_3 DXIL library.
static const char kRtSunConeHlsl[] = R"RTSC(
// ===========================================================================
// rt_sun_cone_shadow.hlsl - physically behaving sun-cone (soft) RT shadows.
//
// Compiled at runtime by DXC (lib_6_3) inside dx12_rt_scene.cpp and used in
// place of the old embedded DXIL blob (rt_shadow_bytes.h).  The blob had no
// HLSL source in the tree and traced exactly ONE ray to a point sun, so the
// only visible penumbra came from a fixed-pixel-radius dither invented
// downstream in fsr_ray_regeneration.cpp.
//
// What this library does instead:
//   * reconstructs the world position from the depth buffer with the SAME
//     conventions the embedded shader used (b0 = ShaderPackUniforms,
//     t0 = depth, t1 = TLAS, u0 = output; InvViewProj maps NDC to a
//     CAMERA-RELATIVE world position, so CameraPosition.xyz is added back);
//   * traces RT_SUN_CONE_SAMPLES rays per pixel sampled uniformly in solid
//     angle inside a cone of half-angle RT_SUN_ANGLE_DEG around the sun
//     direction, and writes the MEAN visibility (fractional, not 0/1);
//   * rotates the sample set per pixel (interleaved gradient noise) and per
//     frame (R2 / golden-ratio low-discrepancy sequence) so the residual
//     noise is white in space and decorrelated in time - exactly the input
//     AMD's FSR Ray Regeneration denoiser needs to integrate a stable,
//     physically sized penumbra.
//
// Physical consequence: penumbra half-width on a receiver = d * tan(theta),
// where d is the distance between the occluder edge and the receiver. A
// 1-block-high wall casts a ~0.03 block penumbra at 1 block distance and a
// ~0.6 block penumbra at 24 blocks. The old 1-ray shader produced 0 in both
// cases (plus a fixed 3 px dither), i.e. it could not express this at all.
//
// RT_SUN_ANGLE_DEG = 0 collapses the cone to a single direction and gives the
// old hard-shadow behaviour back (graceful degeneration).
// ===========================================================================

#ifndef RT_SUN_CONE_SAMPLES
#define RT_SUN_CONE_SAMPLES 2
#endif

#ifndef RT_SUN_ANGLE_DEG
#define RT_SUN_ANGLE_DEG 1.5
#endif

// ---------------------------------------------------------------------------
// Uniforms: byte-for-byte prefix of Dx12ShaderPackRenderer.UNIFORM_HEADER.
// Offsets the raygen reads: CameraPosition@32, SunDirection@48, PassParams@64,
// Time@16, InvViewProj@144. Everything else is declared only to keep the
// layout aligned with the shader-pack path (nothing beyond ViewRotation is
// written by the RT driver, so nothing beyond it may be read).
// ---------------------------------------------------------------------------
cbuffer ShaderPackUniforms : register(b0)
{
    float4 Viewport;        // xy = width/height, zw = 1/width/height
    float4 Time;            // x = seconds, y = FRAME INDEX, z = dt, w = world time
    float4 CameraPosition;  // xyz = camera world position, w = 1
    float4 SunDirection;    // xyz = direction TOWARDS the sun (world, unit-ish)
    float4 PassParams;      // x = shadow strength, y = max ray length, z = normal offset
    float4 Sky;             // x = sun angle (rad, time of day), ...
    float4 SkyColor;
    float4 SunsetColor;
    float4 Misc;
    float4x4 InvViewProj;   // inverse(projection * viewRotation): NDC -> camera-relative world
    float4x4 ViewRotation;  // world -> camera (rotation only)
    float4 Options[4];      // keeps the cbuffer prefix at 336 B, like the old DXIL
};

Texture2D<float> DepthTex : register(t0);
RaytracingAccelerationStructure Scene : register(t1);
RWTexture2D<float4> OutColor : register(u0);

// 0 = completely occluded by scene geometry, 1 = reaches the sun cone.
struct ShadowPayload
{
    float visible;
};

// Channel layout of the mask UAV.  Only .r is consumed (fsr_ray_regeneration and
// rt_hand_denoise both read `.r`), so the other three channels carry diagnostics
// that rtMaskStats() aggregates into dll-diag.log.  They answer "why is this pixel
// shadowed?" without another dispatch:
//   .r  visibility in [0,1]  - the mask itself
//   .g  guaranteed-miss probe result (1 = the miss path is alive)
//   .b  N.L used for the bias (-1 = sky pixel, no surface)
//   .a  1.0 (left as before; nothing may depend on it being otherwise)
#define RT_SHADOW_MASK_RGBA(v, probe, ndl) float4((v), (probe), (ndl), 1.0)
// Sky / no-surface pixels: lit, probe trivially 1, N.L marked "absent".
#define RT_SHADOW_MASK_SKY() float4(1.0, 1.0, -1.0, 1.0)

// Same reconstruction as the embedded shader: x/y are pixel centres, the y
// axis is flipped into D3D NDC, depth is used verbatim as NDC z (the game
// renders reversed-Z, so sky is 0), and the matrix result is camera-relative.
//
// IMPORTANT - matrix convention. The uniform is JOML column-major
// (Dx12ShaderPackRenderer writes `invViewProj.get(float[])`), i.e. the stored
// logical matrix is the column-vector form A with p = A * v. The transformation
// must therefore be written as mul(A, v). Writing mul(v, A) multiplies by the
// transpose, which collapses the reconstructed position onto the view ray: the
// symptom was long dark streaks radiating from the player and buildings failing
// to occlude. This is byte-for-byte the same operation the proven embedded DXIL
// performs (it reads cbuffer float4 slots 0 of registers 9/10/11/12 = mem[0],
// mem[4], mem[8], mem[12]).
float3 WorldFromDepth(int2 px, float depth)
{
    uint2 dims = DispatchRaysDimensions().xy;
    float2 inv = 1.0 / max(float2(dims), float2(1.0, 1.0));
    float2 ndc = (float2(px) + 0.5) * inv * 2.0 - 1.0;
    ndc.y = -ndc.y;
    float4 h = mul(InvViewProj, float4(ndc, depth, 1.0));
        // Divide by w EXACTLY as the known-good embedded shader does (its dxc disassembly shows
    // `fdiv h.xyz, h.w` and contains no fabs at all). An earlier revision used
    // `max(abs(h.w), 1e-6)`, which destroys the sign of w: with this projection w can be
    // negative, and |w| mirrors every reconstructed point through the camera, so shadow rays
    // start behind the viewer instead of on the surface -- visible as streaks radiating from
    // the player and as buildings failing to occlude. Guard the zero case without abs().
    float w = h.w;
    if (abs(w) < 1e-6)
    {
        w = (h.w < 0.0) ? -1e-6 : 1e-6;
    }
    return h.xyz / w + CameraPosition.xyz;
}

float LoadDepth(int2 px, int2 maxPx)
{
    return DepthTex.Load(int3(clamp(px, int2(0, 0), maxPx), 0));
}

// ---------------------------------------------------------------------------
// Per-pixel sample rotation.
//
// This MUST be spatially decorrelated. An earlier revision used interleaved
// gradient noise here: IGN is a smooth function of pixel coordinates, so its
// diagonal iso-contours made the per-pixel cone rotation constant along
// diagonal lines. With few samples the visibility quantises to {0, 1/N, ...,
// 1}, so those contours turned into screen-anchored diagonal banding ("streaks
// on the ground that rotate with the view, as if grass cast them"). The noise
// was structured, so the denoiser treated it as signal and kept it.
//
// A 32-bit PCG hash gives every pixel an independent rotation: the residual
// noise is white in screen space, which is exactly what the temporal denoiser
// is built to average away. Temporal decorrelation is unaffected - it comes
// from the per-frame R2 advance below, not from this rotation.
// ---------------------------------------------------------------------------
uint PcgHash(uint v)
{
    uint state = v * 747796405u + 2891336453u;
    uint word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

// 24 significant bits -> [0,1); exactly representable in float.
float HashToUnit(uint h)
{
    return (float)(h >> 8) * (1.0 / 16777216.0);
}

float2 PixelRotation(uint2 pix)
{
    uint h = PcgHash(pix.x * 1973u + PcgHash(pix.y * 9277u + 0x9E3779B9u));
    h ^= 0x85EBCA6Bu;
    uint h2 = PcgHash(h);
    return float2(HashToUnit(h), HashToUnit(h2));
}

[shader("raygeneration")]
void RayGen()
{
    uint2 pix = DispatchRaysIndex().xy;
    uint2 dims = DispatchRaysDimensions().xy;
    if (pix.x >= dims.x || pix.y >= dims.y)
    {
        return;
    }
    int2 px = (int2)pix;
    int2 maxPx = (int2)(dims - 1u);

    float depth = DepthTex.Load(int3(px, 0)).r;
    // Reversed-Z sky, exactly the embedded shader's test.
    if (!(depth > 1e-6))
    {
        OutColor[pix] = RT_SHADOW_MASK_SKY();
        return;
    }

    // Neighbourhood must be geometry too, otherwise the depth-derived normal is
    // meaningless; the embedded shader treated those pixels as lit and so do we
    // (it is a one-pixel band along silhouettes against the sky).
    int2 pxR = clamp(px + int2(1, 0), int2(0, 0), maxPx);
    int2 pxL = clamp(px - int2(1, 0), int2(0, 0), maxPx);
    int2 pxU = clamp(px + int2(0, 1), int2(0, 0), maxPx);
    int2 pxD = clamp(px - int2(0, 1), int2(0, 0), maxPx);
    float depthR = LoadDepth(pxR, maxPx);
    float depthL = LoadDepth(pxL, maxPx);
    float depthU = LoadDepth(pxU, maxPx);
    float depthD = LoadDepth(pxD, maxPx);
    if (!(depthR > 1e-6 && depthL > 1e-6 && depthU > 1e-6 && depthD > 1e-6))
    {
        OutColor[pix] = RT_SHADOW_MASK_SKY();
        return;
    }

    float3 P = WorldFromDepth(px, depth);

    // Surface normal from central differences of the reconstructed positions.
    // Same estimator the FSR Ray Regeneration prepare pass uses for its guide
    // normals, so the raygen and the denoiser agree about the surface.
    float3 Pr = WorldFromDepth(pxR, depthR);
    float3 Pl = WorldFromDepth(pxL, depthL);
    float3 Pu = WorldFromDepth(pxU, depthU);
    float3 Pd = WorldFromDepth(pxD, depthD);
    float3 N = cross(Pu - Pd, Pr - Pl);
    float nLen = length(N);
    if (nLen < 1e-12)
    {
        OutColor[pix] = RT_SHADOW_MASK_SKY();
        return;
    }
    N /= nLen;
    if (dot(N, CameraPosition.xyz - P) < 0.0)
    {
        N = -N;   // always face the camera
    }

    float3 S = SunDirection.xyz;
    float sLen = length(S);
    if (sLen < 1e-6)
    {
        OutColor[pix] = RT_SHADOW_MASK_SKY();
        return;
    }
    S /= sLen;

    // Sun below the horizon: no direct light to occlude (embedded behaviour).
    if (S.y <= 0.0)
    {
        OutColor[pix] = RT_SHADOW_MASK_SKY();
        return;
    }

    // Bias along the normal (PassParams.z, 0.05 blocks) prevents self-shadowing
    // acne. Widened slightly at grazing incidence, where a cone sample can
    // otherwise re-hit the very triangle the pixel came from.
    float normalOffset = max(PassParams.z, 0.0);
    float nDotL = saturate(dot(N, S));
    float3 origin = P + N * (normalOffset + 0.05 * (1.0 - nDotL));
    float tMax = max(PassParams.y, 1.0);

    // ---- sun cone ---------------------------------------------------------
    // Uniform in solid angle inside a cone of half-angle theta: cos(alpha) is
    // uniform in [cos(theta), 1]. theta is a REAL angular quantity, so the
    // penumbra this shader produces grows with occluder distance.
    float theta = radians((float)RT_SUN_ANGLE_DEG);
    float cosThetaMax = cos(theta);

    float3 helper = (abs(S.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    float3 T = normalize(cross(helper, S));
    float3 B = cross(S, T);

    // Per-pixel decorrelated rotation (Cranley-Patterson) + per-frame
    // low-discrepancy advance: the hash makes the residual noise white in
    // screen space (no diagonal banding), while the R2 sequence advance makes
    // the pattern change every frame so the denoiser's history integrates the
    // whole cone instead of a fixed offset.
    float2 rotation = PixelRotation(pix);

    uint samples = (uint)RT_SUN_CONE_SAMPLES;
#ifdef RT_SUN_STATIC_PATTERN
    // Temporally stable pattern: the per-pixel hash alone picks the cone
    // offset, so a static camera gets a FIXED dither instead of a mask that
    // flips between hard/sharp and soft/noisy every frame. The temporal advance
    // below is the source of the owner-reported camera-locked streaks: it makes
    // the visibility signal change state frame to frame, and a mask-multiply
    // composite preserves exactly that structure. With the denoiser on, the
    // static pattern is integrated spatially instead of being chased temporally.
    uint frameIndex = 0u;
#else
    // 1024-frame wrap keeps the sequence argument small enough that float
    // frac() stays precise (~1e-4) instead of quantising to ~0.06.
    uint frameIndex = (uint)max(Time.y, 0.0) & 1023u;
#endif
    uint baseIndex = frameIndex * samples;

    float visibleSum = 0.0;
    [loop]
    for (uint i = 0; i < samples; ++i)
    {
        uint idx = baseIndex + i;
        float2 u = frac(float2(0.7548776662, 0.5698402910) * (float)idx + rotation);

        float cosAlpha = cosThetaMax >= 1.0 ? 1.0
            : lerp(cosThetaMax, 1.0, u.x);
        float sinAlpha = sqrt(max(0.0, 1.0 - cosAlpha * cosAlpha));
        float phi = 6.28318530718 * u.y;
        float3 dir = S * cosAlpha + (T * cos(phi) + B * sin(phi)) * sinAlpha;

        ShadowPayload payload;
        payload.visible = 0.0;   // a hit leaves it at 0 (closest-hit skipped)

        RayDesc ray;
        ray.Origin = origin;
        ray.Direction = dir;
        ray.TMin = 0.0;
        ray.TMax = tMax;

        TraceRay(Scene,
            RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH |
            RAY_FLAG_SKIP_CLOSEST_HIT_SHADER |
            RAY_FLAG_FORCE_OPAQUE,
            0xFF, 0, 0, 0, ray, payload);

        visibleSum += payload.visible;
    }

    float visibility = visibleSum / (float)samples;

    // ---- diagnostics -------------------------------------------------------
    // A ray that cannot hit anything: 400 blocks above the surface, pointing
    // straight up, 1 block long.  With a sane TLAS this always misses, so the
    // miss shader must report 1.0.  A 0 here means the "reached the sun" path is
    // not being delivered (bad SBT / miss shader / acceleration structure), which
    // would make EVERY traced ray look occluded - the exact failure mode this
    // mask was showing.  rtMaskStats() reports the mean of this channel.
    ShadowPayload probe;
    probe.visible = 0.0;
    RayDesc probeRay;
    probeRay.Origin = P + float3(0.0, 400.0, 0.0);
    probeRay.Direction = float3(0.0, 1.0, 0.0);
    probeRay.TMin = 0.0;
    probeRay.TMax = 1.0;
    TraceRay(Scene,
        RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH |
        RAY_FLAG_SKIP_CLOSEST_HIT_SHADER |
        RAY_FLAG_FORCE_OPAQUE,
        0xFF, 0, 0, 0, probeRay, probe);

    OutColor[pix] = RT_SHADOW_MASK_RGBA(visibility, probe.visible, nDotL);
}

// Exported for the hit group. With RAY_FLAG_SKIP_CLOSEST_HIT_SHADER this never
// runs, but D3D12 still requires the export (same shape as the old library).
[shader("closesthit")]
void ClosestHit(inout ShadowPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.visible = 0.0;
}

[shader("miss")]
void Miss(inout ShadowPayload payload)
{
    payload.visible = 1.0;
}
)RTSC";

