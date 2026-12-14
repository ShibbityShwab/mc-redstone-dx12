// rt_gbuffer.hlsl - canonical RT guide set, one compute dispatch per frame (W4.7).
//
// Binding contract (renderer/docs/RT.md section 17): 11 SRVs at t0..t10 and 6 UAVs at
// u0..u5. The C++ oracle put the UAV range at descriptor-table offset 5 (kUavBase)
// on one merged table, which is the "write u0 and clobber t0" bug class. The Rust
// port binds two named tables (11 SRVs at offset 0, 6 UAVs at offset 0) so every
// slot is addressed by name, never by arithmetic on a base offset.
//
// Outputs (one 3-slot frame ring; each is left in NON_PIXEL_SHADER_RESOURCE):
//   u0 normals       RGBA16F  octahedral RG in [0,1] | roughness | material type
//                              (legacy raw id default; opt-in `DX12_RT_COMPOSITE=1` id/3)
//   u1 diffuseAlbedo RGBA16F  sqrt-encoded rgb (the oracle stores linear albedo)
//   u2 specularAlbedo RGBA16F sqrt-encoded rgb
//   u3 linearDepth   R32F     0 = sky / no surface
//   u4 motion        RGBA16F  prevUV - curUV (xy), prevZ - curZ (z) (unused slots 0)
//   u5 hitCount      R32F     one-visibility-hit counter for the diagnostic status line
//
// The constant block is 60 DWORDs and must match `redstone_rt::gbuffer::GbufConstants`
// word for word:
//   InvVP     0..15  full inverse(view-projection), Java camera block floats 16..31
//   CurVP    16..31  view-projection, Java camera block floats 0..15
//   CameraPos 32..35 world-space camera xyz, w = 1
//   Sun      36..39  xyz = direction toward the sun, w = sun radiance strength
//   Size     40..43  xy = render size, zw = 1/size
//   Flags    44..47  x = frame, y = depth is REAL, z = water mask is REAL,
//                    w = visibility mask is REAL
//   Material 48..51  uint materialRows, tableHashSlots, sectionHashSlots,
//                    rtComposite (opt-in `DX12_RT_COMPOSITE=1`; 0 = shipped path)
//   PrevW    52..55  W row of the previous frame's world->clip matrix (floats 3/7/11/15 of
//                    the Java camera block's column-major prevViewProj)
//   Flags2   56..59  x = the surface-class mask is REAL,
//                    yzw = previous camera position - current camera position (world blocks)
//
// # Surface class, not a depth epsilon
//
// The no-surface decision is the classifier's `SurfaceClassTex.r` (0 = none, 1 = opaque,
// 2 = water) produced by `rt_surface_class.hlsl` from ONE primary-coverage ray for the
// reversed-Z far band. The old rule (`depth <= 3e-4`) is a 166.7-block reversed-Z distance
// cutoff: it classified the far-plane sky band, the cloud layer AND far terrain as no surface,
// so AMD's Ray Regeneration passthrough neutralised the sun visibility the mask had computed
// there (docs/PRIOR-ART-RT-2026-12-14.md §5.2/§9.1). Every real surface now keeps its real
// linear depth, and the depth fallback is used only when the classifier is unavailable.
//
// # Linear depth
//
// `clip.w` IS the view-space linear depth for this camera layout: `CurVP` is JOML column-major
// `projection * viewRotation` (no translation), the projection's W row is `(0,0,-1,0)`, so
// `mul(CurVP, (P,1)).w = -z_view` = the view-axis distance in blocks (`P` is camera-relative).
// The previous frame's depth is the previous W row dotted with the point in the previous
// camera's frame: `P - (cam_prev - cam_cur)`, with the camera delta in `Flags2.yzw` because
// Java writes `prevViewProj` translation-free. Both are pinned by
// `gbuffer::tests::the_guide_depth_is_the_view_axis_distance`.
//
// Guide provenance: normal = DERIVED from REAL depth (silhouette-guarded);
// albedo = ESTIMATED from the rendered colour divided by the illuminant model
// (real N.L, real sun visibility, ambient); roughness/material = TABLE (legacy raw
// water id 2.0 by default; opt-in `DX12_RT_COMPOSITE=1` writes AMD's normalized
// id/3, water 2/3, foliage 1/3 from the LabPBR leaves flag, unknown 0).
// The REAL depth is the texture the mask dispatch already received and the
// REAL motion is the same frame's shared FSR4 capture MV texture (the exact resource
// native/src/rt_gbuffer.cpp consumes); when no capture exists for the frame the motion
// guide is zero and the provenance line reports `motion=MISSING`.

cbuffer GbufConstants : register(b0)
{
    float4x4 InvVP;      // 16 dwords: clip -> world (absolute)
    float4x4 CurVP;      // 16: world -> clip (linear-depth extraction)
    float4 CameraPos;    // 4: xyz = camera world position, w = 1
    float4 Sun;          // 4: xyz = direction toward the sun, w = strength
    float4 Size;         // 4: xy = render size, zw = 1/size
    float4 Flags;        // 4: frame, depth-real, water-real, visibility-real
    uint materialRows;       // 48
    uint tableHashSlots;     // 49
    uint sectionHashSlots;   // 50
    uint rtComposite;        // 51: 1 = opt-in RT-composite material encoding (DX12_RT_COMPOSITE)
    float4 PrevW;            // 52: W row of the previous world->clip (linear-depth delta)
    float4 Flags2;           // 56: x = surface class real, yzw = prev - cur camera position
};

Texture2D<float> DepthTex : register(t0);
Texture2D<float2> MotionTex : register(t1);
Texture2D<float4> VisibilityTex : register(t2);
Texture2D<float4> ColourTex : register(t3);
Texture2D<float> WaterTex : register(t4);
// LabPBR structured buffers (the oracle's gMatTable/gMatTableHash/gGrids/gSectionHash/gMatFlags).
StructuredBuffer<uint4> MaterialTable : register(t5);       // (blockId, r, g, b) as float bits
StructuredBuffer<uint4> MaterialTableHash : register(t6);   // (blockId, row, 0, valid)
StructuredBuffer<uint> MaterialGrids : register(t7);        // 16^3 cell ids per section
StructuredBuffer<uint4> MaterialSectionHash : register(t8); // (nodeLo, nodeHi, gridIndex, valid)
StructuredBuffer<uint> MaterialFlags : register(t9);        // per-row LabPBR flags (bit2 = glass)
Texture2D<float> SurfaceClassTex : register(t10);           // 0 = none, 1 = opaque, 2 = water

RWTexture2D<float4> NormalsOut : register(u0);
RWTexture2D<float4> DiffuseOut : register(u1);
RWTexture2D<float4> SpecularOut : register(u2);
RWTexture2D<float> LinearDepthOut : register(u3);
RWTexture2D<float4> MotionOut : register(u4);
RWTexture2D<float> HitCountOut : register(u5);

// The depth fallback: used ONLY when this frame has no surface-class mask
// (`Flags2.x == 0`). It is the shared `SkyDepth::FAR_EPSILON` rule and keeps the pass
// running (fail-open to the old behaviour) while the classifier is unavailable. It is not
// the classification when the mask is present.
#define GBUF_DEPTH_FALLBACK_EPS 3e-4
// The classifier's class values (`redstone_rt::surface_class::SurfaceClass`).
#define GBUF_SURFACE_NONE 0.0
#define GBUF_SURFACE_OPAQUE 1.0
#define GBUF_SURFACE_WATER 2.0
#define GBUF_COLOUR_GAMMA 2.2
#define GBUF_AMBIENT 0.30
#define GBUF_ROUGHNESS_DEFAULT 0.70
#define GBUF_ROUGHNESS_WATER 0.05
// Legacy shipped encoding (DX12_RT_COMPOSITE off): raw id, water = 2.0, everything else 0.0.
#define GBUF_MATERIAL_WATER_LEGACY 2.0
// AMD denoising.md 5.4 normalized material type (`id / 3`). Only written when the
// `rtComposite` constant is nonzero; the default-off path above is unchanged.
// 0 = opaque/unknown, 1 = foliage/cutout, 2 = water. Java BlockMaterialLibrary bit 3
// marks the foliage rows; water wins over foliage.
#define GBUF_MATERIAL_DEFAULT 0.0
#define GBUF_MATERIAL_FOLIAGE (1.0 / 3.0)
#define GBUF_MATERIAL_WATER (2.0 / 3.0)
#define GBUF_MATERIAL_FLAG_FOLIAGE 8u

float3 WorldFromDepth(int2 px, float depth)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    const float2 ndc = float2((float(px.x) + 0.5) / (float)dims.x * 2.0 - 1.0,
                              1.0 - (float(px.y) + 0.5) / (float)dims.y * 2.0);
    const float4 h = mul(InvVP, float4(ndc, depth, 1.0));
    return h.xyz / h.w;
}

// AMD's octahedral encoding (denoising.md 5.3.1); the result is in [0,1]. `SignNotZero` is the
// reference implementation's sign: plain HLSL `sign` returns 0 at an exactly-zero component,
// which collapses axis-aligned ceiling/floor normals (common in Minecraft) onto the wrong corner.
float2 SignNotZero(float2 v)
{
    return float2(v.x >= 0.0 ? 1.0 : -1.0, v.y >= 0.0 ? 1.0 : -1.0);
}

float2 OctEncode(float3 n)
{
    n /= max(abs(n.x) + abs(n.y) + abs(n.z), 1e-8);
    const float2 p = n.xy;
    const float2 encoded = n.z >= 0.0 ? p : (1.0 - abs(p.yx)) * SignNotZero(p);
    return encoded * 0.5 + 0.5;
}

[numthreads(8, 8, 1)]
void CSMain(uint3 id : SV_DispatchThreadID)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    if (id.x >= dims.x || id.y >= dims.y) return;
    const int2 px = (int2)id.xy;
    const int2 maxPx = (int2)(dims - 1u);
    const float depth = DepthTex.Load(int3(px, 0));
    // The classifier's class (0 none, 1 opaque, 2 water); -1 = no mask this frame.
    const bool classReal = Flags2.x > 0.5;
    const float surfaceClass = classReal ? SurfaceClassTex.Load(int3(px, 0)) : -1.0;
    // No surface = the classifier says so. The depth rule is the documented fallback only.
    const bool isSky = classReal
        ? !(surfaceClass > GBUF_SURFACE_NONE + 0.5)
        // Fail-open to the exact old rule: only a non-negative depth at/below the epsilon is
        // no-surface (negative/NaN stay surfaces, like the shipped build).
        : (depth >= 0.0) && (depth <= GBUF_DEPTH_FALLBACK_EPS);

    if (isSky)
    {
        // No surface. The oracle keeps the albedo/specular neutral for the
        // upscaler (white / F0) while every surface-only guide is zero.
        const float3 skyN = float3(0.0, 1.0, 0.0);
        NormalsOut[id.xy] = float4(OctEncode(skyN), 1.0, 0.0);
        DiffuseOut[id.xy] = float4(1.0, 1.0, 1.0, 1.0);
        const float skyF0 = 0.04 * (1.0 - 0.5 * 1.0);
        SpecularOut[id.xy] = float4(sqrt(skyF0), sqrt(skyF0), sqrt(skyF0), 1.0);
        LinearDepthOut[id.xy] = 0.0;   // sky / no surface sentinel
        MotionOut[id.xy] = 0.0;
        HitCountOut[id.xy] = 0.0;
        return;
    }

    const int2 pxR = clamp(px + int2(1, 0), int2(0, 0), maxPx);
    const int2 pxL = clamp(px - int2(1, 0), int2(0, 0), maxPx);
    const int2 pxU = clamp(px + int2(0, 1), int2(0, 0), maxPx);
    const int2 pxD = clamp(px - int2(0, 1), int2(0, 0), maxPx);
    const float depthR = DepthTex.Load(int3(pxR, 0));
    const float depthL = DepthTex.Load(int3(pxL, 0));
    const float depthU = DepthTex.Load(int3(pxU, 0));
    const float depthD = DepthTex.Load(int3(pxD, 0));

    // P (and every WorldFromDepth result below) is CAMERA-RELATIVE: the camera
    // block's InvVP is inverse(projection * viewRotation) with no translation, so
    // the camera sits at the origin of this space. Every camera-space operation
    // must therefore use -P, and anything that needs world coordinates (the
    // LabPBR section grid) must add CameraPos explicitly. Mixing the two spaces
    // flips normals per pixel depending on where the camera is in the world and
    // makes the material grid miss - both were measured against the oracle
    // (native/src/rt_gbuffer.cpp:301-344, 403-410).
    const float3 P = WorldFromDepth(px, depth);
    const float viewLen = length(P);
    const float3 V = viewLen > 1e-12 ? P / viewLen : float3(0.0, 0.0, -1.0);

    // Normals: the oracle's depth-derived derivation with a per-axis
    // nearest-neighbour silhouette guard. A neighbour on the sky is not
    // geometry, so that side of an axis is dropped (the opposite side, if any,
    // is used instead); with both axes gone the view vector supplies the
    // fallback. Requiring all four neighbours - as this port used to - fell
    // back to +Y along every cutout silhouette, which changed N.L and therefore
    // the albedo estimate the RR radiance signal is built from.
    float3 dX = float3(0.0, 0.0, 0.0);
    float3 dY = float3(0.0, 0.0, 0.0);
    bool okX = false;
    bool okY = false;
    // A neighbour is geometry when the classifier says so; the depth rule is the fallback.
    // This matters for far terrain: its depth is inside the old epsilon band, but the
    // classifier proves it is a surface, so it must contribute to the normal again.
    const bool okR = classReal ? (SurfaceClassTex.Load(int3(pxR, 0)) > GBUF_SURFACE_NONE + 0.5)
                               : (depthR > GBUF_DEPTH_FALLBACK_EPS);
    const bool okL = classReal ? (SurfaceClassTex.Load(int3(pxL, 0)) > GBUF_SURFACE_NONE + 0.5)
                               : (depthL > GBUF_DEPTH_FALLBACK_EPS);
    const bool okU = classReal ? (SurfaceClassTex.Load(int3(pxU, 0)) > GBUF_SURFACE_NONE + 0.5)
                               : (depthU > GBUF_DEPTH_FALLBACK_EPS);
    const bool okD = classReal ? (SurfaceClassTex.Load(int3(pxD, 0)) > GBUF_SURFACE_NONE + 0.5)
                               : (depthD > GBUF_DEPTH_FALLBACK_EPS);
    if (okR)
    {
        dX = WorldFromDepth(pxR, depthR) - P;
        okX = true;
    }
    if (okL)
    {
        const float3 candidate = P - WorldFromDepth(pxL, depthL);
        if (!okX || dot(candidate, candidate) < dot(dX, dX))
        {
            dX = candidate;
            okX = true;
        }
    }
    if (okU)
    {
        dY = WorldFromDepth(pxU, depthU) - P;
        okY = true;
    }
    if (okD)
    {
        const float3 candidate = P - WorldFromDepth(pxD, depthD);
        if (!okY || dot(candidate, candidate) < dot(dY, dY))
        {
            dY = candidate;
            okY = true;
        }
    }
    float3 n = float3(0.0, 0.0, 0.0);
    if (okX && okY) n = cross(dY, dX);
    else if (okX) n = cross(dX, V);
    else if (okY) n = cross(dY, V);
    float nLen = length(n);
    if (nLen < 1e-12)
    {
        n = -V;
        nLen = length(n);
    }
    float3 N = nLen > 1e-12 ? n / nLen : float3(0.0, 1.0, 0.0);
    // Always face the camera (the camera is the origin of camera-relative space).
    if (dot(N, -V) < 0.0) N = -N;

    const float4 colour = ColourTex.Load(int3(px, 0));
    const float visibility = Flags.w > 0.5 ? saturate(VisibilityTex.Load(int3(px, 0)).r) : 1.0;
    const float2 motionPx = MotionTex.Load(int3(px, 0));
    const float water = Flags.z > 0.5 ? WaterTex.Load(int3(px, 0)).r : 0.0;
    // The oracle's water test: the mask stores the water SURFACE depth (reversed-Z,
    // 0 = no water at this pixel), and water is at or in front of the opaque surface.
    // The classifier's water class covers far water where the frontend mask is absent.
    const bool maskWater = water > 0.0 && water >= depth;
    const bool isWater = maskWater || (surfaceClass > GBUF_SURFACE_OPAQUE + 0.5);

    const float roughness = isWater ? GBUF_ROUGHNESS_WATER : GBUF_ROUGHNESS_DEFAULT;
    // Legacy: water -> raw id 2.0, opaque -> 0.0. Opt-in: the id/3 fractions below
    // (foliage from the LabPBR leaves flag; water still wins).
    float materialType = isWater ? GBUF_MATERIAL_WATER_LEGACY : GBUF_MATERIAL_DEFAULT;

    // Albedo estimate: a lit pixel is sun * N.L * visibility + ambient, so dividing
    // the de-gamma'd rendered colour by that model recovers a reflectance field with
    // the real per-pixel chroma the denoiser must not bleed across. Water is tinted
    // translucency, so the table wins there.
    float3 albedo = float3(1.0, 1.0, 1.0);
    {
        float3 c = saturate(colour.rgb);
        c = pow(c, float3(GBUF_COLOUR_GAMMA, GBUF_COLOUR_GAMMA, GBUF_COLOUR_GAMMA));
        const float3 S = normalize(Sun.xyz);
        const float ndl = saturate(dot(N, S));
        const float illum = saturate(Sun.w) * ndl * visibility + GBUF_AMBIENT;
        c = saturate(c / max(illum, 0.10));
        if (isWater) c = float3(0.10, 0.20, 0.30);
        albedo = c;
    }

    // LabPBR: replace the estimate with the true block albedo when the per-section material grid
    // covers this pixel. Hash layouts and the lookups are the oracle's (`rt_gbuffer.cpp:406-453`):
    // the section node splits into (lo, hi), the table hash maps the cell's block id to a row.
    if (materialRows > 0u && tableHashSlots > 0u && sectionHashSlots > 0u)
    {
        // P is camera-relative; the section grid is keyed by WORLD block
        // coordinates (rt_gbuffer.cpp:408-411 adds gCameraPos here).
        const int3 wb = (int3)floor(P + CameraPos.xyz);
        const uint z22 = (uint)(wb.z >> 4) & 0x3FFFFFu;
        const uint y20 = (uint)(wb.y >> 4) & 0xFFFFFu;
        const uint x22 = (uint)(wb.x >> 4) & 0x3FFFFFu;
        const uint lo = (z22 << 20) | y20;
        const uint hi = (x22 << 10) | (z22 >> 12);
        uint slot = (lo ^ (hi * 2654435761u)) & (sectionHashSlots - 1u);
        int gridIndex = -1;
        [loop] for (uint probe = 0u; probe < 8u; ++probe)
        {
            const uint4 entry = MaterialSectionHash[slot];
            if (entry.w == 0u) break;
            if (entry.x == lo && entry.y == hi)
            {
                gridIndex = (int)entry.z;
                break;
            }
            slot = (slot + 1u) & (sectionHashSlots - 1u);
        }
        if (gridIndex >= 0)
        {
            const int lx = wb.x & 15;
            const int ly = wb.y & 15;
            const int lz = wb.z & 15;
            const uint cell = (uint)((ly * 16 + lz) * 16 + lx);
            const uint blockId = MaterialGrids[(uint)gridIndex * 4096u + cell];
            if (blockId != 0u)
            {
                uint tslot = (blockId * 2654435761u) & (tableHashSlots - 1u);
                [loop] for (uint rowProbe = 0u; rowProbe < 8u; ++rowProbe)
                {
                    const uint4 hashEntry = MaterialTableHash[tslot];
                    if (hashEntry.w == 0u) break;
                    if (hashEntry.x == blockId)
                    {
                        const uint4 row = MaterialTable[hashEntry.y];
                        albedo = float3(asfloat(row.y), asfloat(row.z), asfloat(row.w));
                        if (rtComposite != 0u
                            && (MaterialFlags[hashEntry.y] & GBUF_MATERIAL_FLAG_FOLIAGE) != 0u)
                        {
                            materialType = GBUF_MATERIAL_FOLIAGE;
                        }
                        break;
                    }
                    tslot = (tslot + 1u) & (tableHashSlots - 1u);
                }
            }
        }
    }

    if (isWater)
    {
        materialType = rtComposite != 0u ? GBUF_MATERIAL_WATER : GBUF_MATERIAL_WATER_LEGACY;
    }

    // Signed linear view depth. `CurVP` is translation-free `projection * viewRotation`, so its
    // W row dotted with the camera-relative P is exactly `-z_view` = the view-axis distance in
    // blocks (see the header). No clamp: a point behind the camera stays outside the denoiser's
    // absolute bounds and passes through.
    const float4 clip = mul(CurVP, float4(P, 1.0));
    const float linearDepth = clip.w;
    // The previous frame's linear depth for the same WORLD point. `PrevW` is the W row of the
    // previous `projection * viewRotation` — Java writes `prevViewProj` translation-free — so it
    // describes the previous frame's view AXES, and the point must be expressed in the previous
    // camera's frame: `P_prev = P - (previous - current)` (`Flags2.yzw`). `motionVectors.z` is
    // PreviousLinearDepth - CurrentLinearDepth (ffx_denoiser.h `motionVectorScale.z`).
    const float3 prevRelative = P - Flags2.yzw;
    const float prevLinearDepth = dot(PrevW, float4(prevRelative, 1.0));
    // Motion vectors are in pixels; the guide stores UV-space deltas (the oracle's
    // `mvPx * Size.zw`). The ABI has no MV handle in W4.7, so this is zero in-game
    // and a real handle can be wired without a shader change.
    const float2 motionUv = motionPx * Size.zw;

    NormalsOut[id.xy] = float4(OctEncode(N), roughness, materialType);
    DiffuseOut[id.xy] = float4(sqrt(albedo), 1.0);
    const float3 f0 = (float3)(0.04 * (1.0 - 0.5 * roughness));
    SpecularOut[id.xy] = float4(sqrt(f0), 1.0);
    LinearDepthOut[id.xy] = linearDepth;
    MotionOut[id.xy] = float4(motionUv, prevLinearDepth - linearDepth, 0.0);
    HitCountOut[id.xy] = (Flags.w > 0.5 && visibility < 0.5) ? 1.0 : 0.0;
}
