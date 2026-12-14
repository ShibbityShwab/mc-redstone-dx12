// rt_gbuffer.hlsl - canonical RT guide set, one compute dispatch per frame (W4.7).
//
// Binding contract (renderer/docs/RT.md section 17): 10 SRVs at t0..t9 and 6 UAVs at
// u0..u5. The C++ oracle put the UAV range at descriptor-table offset 5 (kUavBase)
// on one merged table, which is the "write u0 and clobber t0" bug class. The Rust
// port binds two named tables (10 SRVs at offset 0, 6 UAVs at offset 0) so every
// slot is addressed by name, never by arithmetic on a base offset.
//
// Outputs (one 3-slot frame ring; each is left in NON_PIXEL_SHADER_RESOURCE):
//   u0 normals       RGBA16F  octahedral RG in [0,1] | roughness | material type id/3
//   u1 diffuseAlbedo RGBA16F  sqrt-encoded rgb (the oracle stores linear albedo)
//   u2 specularAlbedo RGBA16F sqrt-encoded rgb
//   u3 linearDepth   R32F     0 = sky / no surface
//   u4 motion        RGBA16F  prevUV - curUV (xy), prevZ - curZ (z) (unused slots 0)
//   u5 hitCount      R32F     one-visibility-hit counter for the diagnostic status line
//
// The constant block is 56 DWORDs and must match `redstone_rt::gbuffer::GbufConstants`
// word for word:
//   InvVP     0..15  full inverse(view-projection), Java camera block floats 16..31
//   CurVP    16..31  view-projection, Java camera block floats 0..15
//   CameraPos 32..35 world-space camera xyz, w = 1
//   Sun      36..39  xyz = direction toward the sun, w = sun radiance strength
//   Size     40..43  xy = render size, zw = 1/size
//   Flags    44..47  x = frame, y = depth is REAL, z = water mask is REAL,
//                    w = visibility mask is REAL
//   Material 48..51  uint materialRows, tableHashSlots, sectionHashSlots, materialPad
//   PrevW    52..55  W row of the previous frame's world->clip matrix (floats 12..15 of
//                    the Java camera block's prevViewProj), i.e. the C++ oracle's `gPrevW`
//
// Guide provenance: normal = DERIVED from REAL depth (silhouette-guarded);
// albedo = ESTIMATED from the rendered colour divided by the illuminant model
// (real N.L, real sun visibility, ambient); roughness/material = TABLE (water mask
// class 2, LabPBR leaves flag class 1). The REAL depth is the texture the mask dispatch
// already received and the REAL motion is the same frame's shared FSR4 capture MV texture
// (the exact resource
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
    uint materialPad;        // 51
    float4 PrevW;            // 52: W row of the previous world->clip (linear-depth delta)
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
StructuredBuffer<uint> MaterialFlags : register(t9);        // per-row LabPBR flags (bit2 = glass, bit3 = foliage)

RWTexture2D<float4> NormalsOut : register(u0);
RWTexture2D<float4> DiffuseOut : register(u1);
RWTexture2D<float4> SpecularOut : register(u2);
RWTexture2D<float> LinearDepthOut : register(u3);
RWTexture2D<float4> MotionOut : register(u4);
RWTexture2D<float> HitCountOut : register(u5);

// The reversed-Z no-surface epsilon. This is the shared `SkyDepth::FAR_EPSILON` rule
// (`redstone_gpu::contracts`), the same 3e-4 the NRC sky guard (`IsSkyDepth`) uses:
// 26.4 keeps part of the sky at a far-plane depth of ~1.44e-4, and cloud/transparent
// texels sit in the same band (the parity pose's clouds are ~319 blocks out,
// reversed-Z 1.57e-4). A `1e-6` test classifies all of those as opaque surfaces, which
// is what made the Ray Regeneration denoiser run its surface contract on the cloud
// footprint. Clouds closer than ~167 blocks keep the surface path, exactly like the NRC
// composite's accepted limitation.
#define GBUF_SKY_EPS 3e-4
#define GBUF_COLOUR_GAMMA 2.2
#define GBUF_AMBIENT 0.30
#define GBUF_ROUGHNESS_DEFAULT 0.70
#define GBUF_ROUGHNESS_WATER 0.05
// Material type IDs (AMD denoising.md 5.4): 0 = opaque/unknown, 1 = foliage,
// 2 = water. The guide's normals.a stores the normalized fraction id/3 in
// [0,1]; the C++ oracle stored the raw id (2.0) instead.
#define GBUF_MATERIAL_DEFAULT 0.0
#define GBUF_MATERIAL_FOLIAGE (1.0 / 3.0)
#define GBUF_MATERIAL_WATER (2.0 / 3.0)
// Java BlockMaterialLibrary flag bit 3: the block is a leaves/cutout material.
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
    // Mirror `SkyDepth::is_sky`: finite, non-negative and at/below the far epsilon.
    const bool isSky = (depth >= 0.0) && (depth <= GBUF_SKY_EPS);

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
    if (depthR > GBUF_SKY_EPS)
    {
        dX = WorldFromDepth(pxR, depthR) - P;
        okX = true;
    }
    if (depthL > GBUF_SKY_EPS)
    {
        const float3 candidate = P - WorldFromDepth(pxL, depthL);
        if (!okX || dot(candidate, candidate) < dot(dX, dX))
        {
            dX = candidate;
            okX = true;
        }
    }
    if (depthU > GBUF_SKY_EPS)
    {
        dY = WorldFromDepth(pxU, depthU) - P;
        okY = true;
    }
    if (depthD > GBUF_SKY_EPS)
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
    const bool isWater = water > 0.0 && water >= depth;

    const float roughness = isWater ? GBUF_ROUGHNESS_WATER : GBUF_ROUGHNESS_DEFAULT;
    // Unknown/opaque stays class 0. Foliage is only classified from the LabPBR
    // row flag below (never guessed from depth); water wins over foliage.
    uint materialId = 0u;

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
                        if ((MaterialFlags[hashEntry.y] & GBUF_MATERIAL_FLAG_FOLIAGE) != 0u)
                        {
                            materialId = 1u;
                        }
                        break;
                    }
                    tslot = (tslot + 1u) & (tableHashSlots - 1u);
                }
            }
        }
    }

    if (isWater) materialId = 2u;
    const float materialType = materialId == 2u ? GBUF_MATERIAL_WATER
                            : materialId == 1u ? GBUF_MATERIAL_FOLIAGE
                            : GBUF_MATERIAL_DEFAULT;

    // Signed linear view depth (the oracle's `dot(gCurW, (P,1))`; no clamp: a surface
    // behind the camera stays outside the denoiser's absolute bounds and passes through).
    const float4 clip = mul(CurVP, float4(P, 1.0));
    const float linearDepth = clip.w;
    // The previous frame's linear depth for the same world point: the denoiser's
    // `motionVectors.z` contract is PreviousLinearDepth - CurrentLinearDepth (the
    // oracle's `gPrevW` row; see ffx_denoiser.h `motionVectorScale`).
    const float prevLinearDepth = dot(PrevW, float4(P, 1.0));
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
