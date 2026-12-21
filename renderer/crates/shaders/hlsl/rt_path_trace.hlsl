// ===========================================================================
// rt_path_trace.hlsl - opt-in offscreen DXR path-tracing prototype
//
// This is deliberately NOT wired into the shipped client. It is the smallest
// executable contract for a path-traced replacement of the sun-mask/direct-
// radiance + water-reflection passes:
//
//   * primary rays trace the EXISTING main TLAS (opaque terrain + dynamic entity/item/particle/
//     block-entity/held-item proxy cubes, P-021b/P-021c) and water TLAS (layer-2 translucent
//     terrain) and select the nearest hit;
//   * every hit is shaded with a block-grid geometric normal, a per-instance
//     material row (albedo/roughness; F0 is dielectric), cosine/GGX sampling,
//     NEE for the sun (soft cone) and the existing camera-centred block-light
//     grid, and up to PathParams.x indirect bounces;
//   * output is split into the four signals AMD Ray Regeneration 1.2.1 accepts:
//       u0 DirectDiffuse, u1 IndirectDiffuse, u2 DirectSpecular, u3 IndirectSpecular
//     so RR can denoise a path-traced image instead of denoising a shadow mask
//     or a direct-only radiance ratio.
//
// RR 1.2.1 albedo-free contract (denoising.md 5.1.1 / PT-02):
//   * The FIRST-bounce diffuse albedo and specular F0 reflectance are removed from all four
//     signal RGB values: direct diffuse carries irradiance/pi only, direct specular carries the
//     GGX lobe without F0, indirect diffuse/specular remove the bounce-0 throughput factor but
//     keep every later-bounce albedo/F0.
//   * The removed first-bounce guide is written to a DEDICATED full-resolution RGBA8_UNORM
//     texture (u6 `OutPrimaryGuide`) that is never read or written by RR:
//       rgb = linear diffuse albedo (8-bit), a = 128 | round(saturate(F0) * 127) on a covered
//       primary hit, and the all-zero texel is the sky/uncovered sentinel. The coverage bit 128
//       makes covered (a >= 128) and sky (a == 0) distinguishable even for a black guide.
//     Java copies u6 after the native path-trace dispatch (`dx12RtPathTraceGuideCopy`) into its
//     own preview target and the composite/preview shaders read the guide from that texture.
//     Round 16 showed that the RR provider does NOT carry the in-band guide through its passes:
//     direct alpha input is documented as undefined, and most pixels come back with both direct
//     alphas zero. The alpha side channel below is therefore kept only as a legacy FALLBACK
//     (RR-skipped raw frames and older DLLs that lack the dedicated guide copy):
//       DirectDiffuse.a  = low 16-bit half word of the packed guide payload
//       DirectSpecular.a = high 16-bit half word of the packed guide payload
//     The payload is 31 bits: diffuse R8 | G8 | B8<<16 | specular F0 scalar (7 bits)<<24. Payload 0
//     marks primary sky/uncovered; a covered surface payload is clamped to >= 1. Half words only
//     use normal codes (exponent 1..30, see `RT_PATH_GUIDE_CODE_COUNT`) or the zero word, so
//     they round-trip through RGBA16F without denormals or NaN. `path_trace.rs`
//     (`primary_guide_payload` / `primary_guide_words` / `primary_guide_from_words`) is the
//     CPU mirror and the Java composite decodes the same layout in
//     `Dx12PathTracePass.COMPOSITE_PS`.
//   * IndirectDiffuse.a / IndirectSpecular.a = first-continuation ray hit distance, 0 when the
//     first continuation missed (sky) or no continuation ran (water/glass primary, maxBounces=0).
//   * Primary emission is additive and cannot be re-modulated by the first-bounce guide, so it
//     is NOT added to any RR signal and never passes through RR. It is written to a dedicated
//     full-resolution RGBA16F linear-HDR channel (u10 `OutPrimaryEmission`): terrain uses the
//     resolved `LoadMaterial`/LabPBR `scalar * albedo * 4` value and proxy cubes use their
//     `albedo * emission * 4` value, clamped to `RT_PATH_PRIMARY_EMISSION_MAX` (64). Sky and
//     primary dielectric entries write zero; alpha is 1 on covered primary hits and 0 on sky.
//     Java copies u10 into a pass-owned target (`dx12RtPathTraceEmissionCopy`) and the preview
//     adds it as linear light before exposure/ACES or the guided display encode. Emission at
//     later bounce vertices stays in the indirect signals (it is subsequent-bounce radiance).
//   * Primary sky keeps the physical `SkyRadiance()` in DirectDiffuse.rgb (with the sky guide
//     sentinel in the direct alphas: both direct alphas are 0), so uncovered pixels are not
//     re-modulated and keep the carrier sky.
//   * Coloured-metal F0 slice: the primary BRDF/signals stay scalar-demodulated (the GGX lobe
//     without F0, unchanged), but the first-bounce specular guide is now full RGB. The resolved
//     `f0` (which LoadMaterial / ApplyLabPbrTextures already build as albedo-tinted metal F0) is
//     written sqrt-encoded per channel to u9; the preview re-applies it per channel, so gold/
//     copper metal keeps its tint in full-primary and in RR's specular-albedo guide. u6's alpha
//     and the legacy in-band payload keep the scalar `f0.x` for backward-compatible fallback.
//
// This file is a research prototype, not the final renderer:
//   * normals prefer per-face hit attributes; without them they fall back to
//     block-grid faces (wrong for arbitrary meshes);
//   * materials come from the packed LabPBR block lookup, per-hit atlas UVs and the LabPBR
//     sidecar atlases where bound; dynamic proxies are flat/tinted 12-triangle AABB proxy cubes
//     (no skinning, no held-item/block-entity/item meshes, no textured quads or UVs);
//   * dynamic proxy boxes (entities, dropped items, particles, block entities, first-person held
//     items) are real main-TLAS instances of one shared unit-cube
//     BLAS (6 faces / 12 triangles), one per captured AABB with a scale+translate transform.
//     Because they live in `Scene`, primary, shadow (NEE sun + block lights), GI, water
//     reflection and transmission rays all see them. The closest-hit payload identifies a proxy
//     through the hit-attribute instance table (reserved[0] = RT_PATH_PROXY_INSTANCE_TAG), and
//     the proxy's six face records carry kind / flat colour / emission / thickness. Proxies are
//     shaded flat and opaque (SOLID opaque hit group); they never sample the block atlas or
//     LabPBR sidecars;
//   * P-022a primary dielectric transport: layer-2 hits consume the explicit optical
//     class in material flags bits 4..7 (water/flowing water, glass, stained/tinted
//     glass, ice) with per-class IOR/roughness/absorption, exact unpolarised Fresnel,
//     real face normals (attributes, then block-face fallback; no hardcoded +Y),
//     a bounded TIR/exit loop and a same-medium exit check. P-022b extends every
//     secondary reflection / post-exit transmission / GI continuation ray to test
//     both Scene and WaterScene and evaluate one bounded Fresnel reflection +
//     transmission event on a nearer dielectric hit (same exit/TIR loop, same-family
//     exit check, Beer-Lambert absorption). Secondary branches trace only the opaque
//     TLAS/sky after that one dielectric event (no recursive dielectric entries), so
//     layered/adjacent media beyond the entered exit and non-TIR exit reflection are
//     still outside this slice;
//   * the sun/block lights are direct NEE at every path vertex. Environment is
//     the shared single-scattering Rayleigh/Mie atmosphere (SkyRadiance: sun
//     disk + glow + night stars, no clouds or textures) used by primary sky
//     misses and by every secondary sky lookup;
//   * temporal accumulation is expected to be RR plus a future path-history
//     texture; this pass is one path per pixel.
//
// Bindings (PathTracePipeline in rtpso.rs / redstone-rt::path_trace):
//   b0 PathTraceConstants
//   t0 Scene (main TLAS)
//   t1 WaterScene (water TLAS)
//   t2 Materials: StructuredBuffer<float4> (rgb albedo, w roughness), per instance
//   t3 LightData: StructuredBuffer<float4>, 2 float4 per light (same as radiance)
//   t4 LightGrid: StructuredBuffer<uint>, counts + candidate indices (same grid)
//   t5 MaterialData: StructuredBuffer<uint>, packed LabPBR block-albedo lookup
//      (12-word header + table/table-hash/flags/grids/section-hash words; uploaded from the
//      material store's current snapshot by the native bridge). Bits 4..7 of each row's
//      flags carry the explicit optical class consumed by the primary dielectric branch.
//   t6 EntityBoxes: StructuredBuffer<float4>, scoped dynamic proxy AABB records (entities, items,
//      particles, block entities, held items; header + 16 floats/box)
//      (diagnostic mirror of the capture; the shader no longer intersects them analytically —
//      the proxies are main-TLAS cube instances described by t7/t8 instead)
//   t7 HitAttributes: StructuredBuffer<HitAttributeRecord>, main-TLAS 112 B per-face records
//   t8 HitAttributeInstances: StructuredBuffer<HitAttributeInstance>, main-TLAS 16 B per instance
//   t9 WaterHitAttributes: water-TLAS face records
//   t10 WaterHitAttributeInstances: water-TLAS instance table
//   t11 BlockAtlas: Texture2D<float4>, the Minecraft block atlas SRV supplied by the Java
//       adapter (Dx12GpuTextureView of AtlasIds.BLOCKS); NULL when unavailable
//   t12 BlockSpecularAtlas: Texture2D<float4>, per-texel LabPBR `_s` sidecar atlas (RGBA8_UNORM,
//       same stitched layout/dimensions as BlockAtlas, neutral-filled); NULL when the pack has no
//       `_s` sidecars
//   t13 BlockNormalAtlas: Texture2D<float4>, per-texel LabPBR `_n` sidecar atlas (same layout,
//       neutral-filled); NULL when the pack has no `_n` sidecars
//   t14 BlockEmissiveAtlas: Texture2D<float4>, per-texel LabPBR emissive atlas derived from the
//       `_s` alpha byte: R=G=B=alpha (0 none, 1..254 emissive/255, 255 ignored sentinel), A=255
//       unused. RGBA8_UNORM, same layout/dimensions/UVs as BlockSpecularAtlas; NULL when the
//       pack has no `_s` sidecars. Read through `.r` so emission never depends on the sampled
//       `_s` `.a` channel (which measured near-zero at runtime despite correct uploaded bytes).
//   Hit groups (P-020d): HitGroup (ClosestHit only) for SOLID and the water TLAS, and
//       CutoutHitGroup (CutoutAnyHit + ClosestHit) selected by cutout instance descriptors.
//       The AnyHit alpha-tests CUTOUT terrain against the filtered BlockAtlas alpha at the
//       interpolated UV (same filtered sample as the base-colour path, cutoff 0.5).
//   b1 PathTraceHitAttributeCounts: uint4(main instance count, water instance count,
//       atlas bound 0/1, atlas SRV linearizes on read 0/1) root constants
//   b2 PathTraceLabPbrFlags: uint4 (x bit 0 = t12 `_s` atlas bound, bit 1 = t13 `_n` atlas bound,
//       bit 2 = t14 emissive atlas bound; bits 8..15 = opt-in raw sample probe mode)
//   u0..u3 the four RGBA16F signal targets
//   u4 PathGuideNormal: RGBA16F, rgb = path-primary shading normal (unit, facing the camera ray),
//      a = 1 on a covered primary hit, 0 on primary sky.  This and u5 are the F-013-A
//      path-primary guide hand-off consumed by nrc_gi.hlsl (PathGuideNormal t4): NRC's bridge
//      inputs use the primary hit's normal/albedo/roughness instead of raster-derived guides.
//      The four RR signal outputs above are unchanged (the RR albedo-free contract is untouched;
//      these are separate outputs, never read by RR).
//   u5 PathGuideAlbedo: RGBA16F, rgb = primary linear diffuse albedo (for a dielectric entry:
//      the 1-F diffuse-side interface reflectance), a = primary roughness (LabPBR/atlas material
//      for opaque/proxy hits, the optical-class roughness for water/glass/ice).
//   u6 PrimaryGuide: RGBA8_UNORM (write as float4), the dedicated full-resolution first-bounce
//      guide consumed by the Java preview/composite after RR: rgb = linear diffuse albedo,
//      a = (128 | round(saturate(F0) * 127)) / 255 on a covered primary hit, zero = sky/uncovered.
//      Written for every pixel on every dispatch; never read or modified by RR.
//   u7 RRGuideNormal: RGBA16F in the AMD RR guide layout: RG = octahedral primary shading normal
//      in [0,1], B = linear primary roughness, A = normalised material type (0 opaque/proxy,
//      1/3 foliage/cutout, 2/3 water). Sky writes the shared G-buffer's neutral guide
//      (up normal, roughness 1, material 0), not the NRC zero sentinel.
//   u8 RRGuideDiffuse: RGBA16F, rgb = sqrt(saturate(primary linear diffuse albedo)), a = 1.
//   u9 RRGuideSpecular: RGBA16F, rgb = sqrt(saturate(primary specular F0)) FULL RGB (the
//      resolved `ResolveHitSurface` F0, so LabPBR metals keep their albedo-tinted F0; water/
//      glass/ice write the scalar interface Fresnel F replicated across RGB), a = 1. u7..u9 are
//      written by every raygen path and consumed by the path-trace RR dispatch
//      (`redstone_ffx::rayregen::dispatch_path_trace`) as the FFX specular-albedo guide; the four
//      RR signals stay albedo-free. u9 is ALSO the source of the optional full-RGB F0 preview
//      guide: `dx12RtPathTraceSpecularGuideCopy` copies it (RGBA16F, after RR -- the provider
//      only reads guides) into the Java preview target sampled at t8, and the preview squares
//      each channel to recover F0. When that copy is unavailable the preview keeps the scalar
//      7-bit F0 from u6 / the legacy alphas replicated across RGB (the pre-colour behaviour).
//   u10 PrimaryEmission: RGBA16F, rgb = linear-HDR primary emission (terrain LoadMaterial/LabPBR
//      or proxy emission, clamped to [0,64]), a = 1 on a covered primary hit, 0 on primary sky.
//      Never read or written by RR/NRC/FSR4/FG; copied to Java by `dx12RtPathTraceEmissionCopy`.
//   * NRC-only signal work mode (`DX12_PT_SIGNAL_MODE=auto|nrc`, carried in b2
//      `LabPbrAtlasFlags.x` bit 16; eligible only when guided modulation, full-primary, debug
//      views, the LabPBR probe and `DX12_PT_RR_ALLOW` are all off): emit the raw
//      IndirectDiffuse signal (u1, bit-identical estimator/RNG stream), the path-primary NRC
//      guide pair (u4/u5), the dedicated preview guide (u6, with legacy guide alphas in u0/u2),
//      and additive primary emission (u10). Primary NEE/direct shading, first-lobe-specular
//      continuations, water/glass secondary transport, IndirectSpecular (u3) and RR guide writes
//      (u7..u9) are skipped because the default guided-passthrough preview and NRC path bridge
//      have no consumer for them. `full`/`all` and every non-eligible consumer keep the previous
//      four-signal behavior.
// ===========================================================================

#ifndef RT_PATH_LIGHT_MAX
#define RT_PATH_LIGHT_MAX 8
#endif
#define RT_PATH_MATERIAL_MAX 4096
#define RT_PATH_PI 3.14159265358979323846
#define RT_PATH_TMAX_DEFAULT 128.0
#define RT_PATH_BIAS 0.002
#define RT_PATH_SHADOW_BIAS 0.01
// Conservative outward expansion of the water-family AABB used by the slab test. A ray that
// only grazes the reported section bounds is still traced, so float rounding can never turn a
// real boundary hit into a culled miss. Mirrors `WATER_BOUNDS_EPSILON` in path_trace.rs.
#define RT_PATH_WATER_BOUNDS_EPSILON 0.001
// Half-float codes with exponent 1..30 only: 30 exponents x 1024 mantissas x 2 signs.
#define RT_PATH_GUIDE_CODE_COUNT 61440u
#define RT_PATH_GUIDE_HALF_CODES 30720u
// Dedicated RGBA8 guide (u6): alpha = covered bit 128 | 7-bit scalar F0; all-zero = sky.
#define RT_PATH_GUIDE_COVERED_BIT 128u
// AMD RR guide material types (denoising.md 5.4, id / 3). The path-owned guides always use the
// normalised encoding; the shared G-buffer keeps its own default/opt-in behaviour.
#define RT_PATH_RR_MATERIAL_OPAQUE 0.0
#define RT_PATH_RR_MATERIAL_FOLIAGE (1.0 / 3.0)
// RR indirect-signal alpha is the first-continuation hit distance. A miss is at infinity, not
// at distance zero: AMD's FSR RR sample initialises/writes this channel to FP16 max (65504) on
// a miss and only overwrites it with the ray length on a hit. Reporting zero made the denoiser
// treat every sky continuation as a hit coincident with the primary surface.
#define RT_PATH_RR_HIT_DISTANCE_MISS 65504.0
#define RT_PATH_RR_MATERIAL_WATER (2.0 / 3.0)
#define RT_PATH_RR_MATERIAL_FLAG_FOLIAGE 8u
// Sky specular guide value matching rt_gbuffer.hlsl: 0.04 * (1 - 0.5 * roughness=1).
#define RT_PATH_RR_SKY_SPECULAR_F0 0.02
// AnyHit has no legal derivative op in lib_6_3; its primary-ray mip hint approximates the
// Minecraft atlas density as 16 mip-0 texels per world-unit block face.
#define RT_PATH_ATLAS_TEXELS_PER_BLOCK 16.0
// Dynamic proxy cubes (P-021b/P-021c). Every proxy box is one instance of the shared
// unit-cube BLAS in the main TLAS (scale+translate AABB transform, SOLID opaque hit group). Its
// hit-attribute instance-table entry carries this tag in reserved[0] (terrain entries keep 0);
// the value is ASCII "PRXY" little-endian and mirrors
// `redstone_rt::hit_attributes::HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`.
#define RT_PATH_PROXY_INSTANCE_TAG 0x59585250u
#define RT_PATH_PROXY_KIND_ENTITY 0u
#define RT_PATH_PROXY_KIND_ITEM 1u
#define RT_PATH_PROXY_KIND_PARTICLE 2u
#define RT_PATH_PROXY_KIND_BLOCK_ENTITY 3u
#define RT_PATH_PROXY_KIND_HELD_ITEM 4u
// Flat proxy micro-surface: neutral dielectric boxes, rougher block entities, slightly smoother
// held items, rougher particles, roughest thin cards.
#define RT_PATH_PROXY_ROUGHNESS 0.62
#define RT_PATH_PROXY_BLOCK_ENTITY_ROUGHNESS 0.68
#define RT_PATH_PROXY_HELD_ITEM_ROUGHNESS 0.55
#define RT_PATH_PROXY_PARTICLE_ROUGHNESS 0.80
#define RT_PATH_PROXY_THIN_ROUGHNESS 0.90
// Thin-box threshold on the smallest AABB extent (world units).
#define RT_PATH_PROXY_THIN_EXTENT 0.25
// Proxy emission scale, matching the LabPBR block emissive decode (`emissiveCode / 255 * 4`).
#define RT_PATH_PROXY_EMISSION_SCALE 4.0
// Additive primary-emission channel clamp (linear-HDR scene radiance, before preview tone-map).
#define RT_PATH_PRIMARY_EMISSION_MAX 64.0

cbuffer PathTraceConstants : register(b0)
{
    float4 Viewport;        // xy = render size, zw = 1/size
    float4 CameraPos;       // xyz = world camera, w = 1
    float4 CameraRight;     // xyz = normalised right, w = tanHalfX
    float4 CameraUp;        // xyz = normalised up, w = tanHalfY
    float4 CameraForward;   // xyz = normalised forward, w = frame index
    float4 SunDirection;    // xyz = direction toward the sun, w = strength
    float4 SunColor;        // rgb = sun radiance, w = cos(cone half-angle)
    float4 SkyZenith;       // rgb = zenith colour, w = strength
    float4 SkyHorizon;      // rgb = horizon colour, w = strength
    float4 PathParams;      // x = max bounces, y = tMax, z = firefly clamp, w = seed
    float4 SurfaceDefaults; // rgb = default albedo, w = default roughness
    float4 SurfaceParams;   // x = dielectric F0, y = min roughness, z/w = pSpec clamp
    float4 Counts;          // x = material count, y = light count, zw reserved
    float4 LightParams;     // x = gridCells, y = cellSize, z = cellCap, w = indexBase
    float4x4 CameraInvViewProj; // jittered/bobbed clip -> world; matches capture MVs + RR jitter
};

// Root constants b1 (`SetComputeRoot32BitConstants`, four DWORDs). A zero count means the family
// has no attribute snapshot (or no faces) and keeps the explicit block-average material fallback.
// z == 0 means no block-atlas SRV is bound (t11 is a NULL SRV) and the atlas sample is skipped.
// w == 1 means the SRV format converts sRGB to linear on read; w == 0 means the texels are
// sRGB-encoded (RGBA8_UNORM) and the shader applies the manual EOTF.
cbuffer PathTraceHitAttributeCounts : register(b1)
{
    uint4 HitAttributeInstanceCounts; // x = main family, y = water family, z = atlas, w = atlas-linear
};

// Root constants b2 (`SetComputeRoot32BitConstants`, four DWORDs). x bit 0 = the t12 LabPBR `_s`
// sidecar atlas is bound; bit 1 = the t13 LabPBR `_n` sidecar atlas is bound; bit 2 = the t14
// derived emissive atlas is bound (when set, LabPBR emission is read from its R channel and the
// sampled `_s` alpha is only a fallback); bit 16 = NRC-only signal work mode. All bits clear
// keeps the exact block-average material path (vanilla runtime has zero `_s`/`_n` sidecars).
cbuffer PathTraceLabPbrFlags : register(b2)
{
    uint4 LabPbrAtlasFlags;
}

// Root constants b3 (`SetComputeRoot32BitConstants`, eight DWORDs). `WaterBoundsMin.w == 1`
// means the water family is present (instance count > 0) AND `water_bounds()` produced a
// conservative world-space AABB covering every active water section cube; 0 means the family is
// absent/empty or its bounds are unavailable, so every WaterScene trace is skipped. The bounds
// are the union of full 16-world-unit section boxes (a superset of the water/glass/ice geometry),
// forwarded from `AccelScene::water_bounds()` through `path_trace::dispatch`.
cbuffer PathTraceWaterBounds : register(b3)
{
    float4 WaterBoundsMin; // xyz = conservative family AABB lower, w = available flag (1 = trace)
    float4 WaterBoundsMax; // xyz = conservative family AABB upper, w reserved
};

RaytracingAccelerationStructure Scene : register(t0);
RaytracingAccelerationStructure WaterScene : register(t1);
StructuredBuffer<float4> Materials : register(t2);
StructuredBuffer<float4> LightData : register(t3);
StructuredBuffer<uint> LightGrid : register(t4);
StructuredBuffer<uint> MaterialData : register(t5);
// Stage-C scoped dynamic proxies (entities / items / particles / block entities / held items):
// header float4(count,0,0,0) followed by 4 float4 per box: (min.xyz, kind), (max.xyz,0),
// (rgb, emission), reserved. P-021b: this is now only the diagnostic mirror of the capture bound
// for the descriptor layout; the shader does not read it. The proxy boxes are main-TLAS instances
// of the shared unit-cube BLAS (one per box, scale+translate to the AABB) and are identified
// through the hit-attribute instance table below.
StructuredBuffer<float4> EntityBoxes : register(t6);
// Per-face hit attributes (P-020b), owned and uploaded by redstone-rt::accel per TLAS slot.
// 112 B record = seven float4 rows (uv01, uv23, lightmap01, lightmap23, brightness, rgb, normal);
// 16 B instance entry = u32 first_face, u32 face_count, two reserved u32 words. Buffer layout and
// the PrimitiveIndex() -> (face, triangle corners) mapping are pinned by
// renderer/crates/rt/src/hit_attributes.rs and documented in renderer/docs/HIT-ATTRIBUTES.md.
struct HitAttributeRecord
{
    float4 uv01;       // u0, v0, u1, v1
    float4 uv23;       // u2, v2, u3, v3
    float4 lightmap01; // x0, y0, x1, y1 (normalized)
    float4 lightmap23; // x2, y2, x3, y3 (normalized)
    float4 brightness; // b0, b1, b2, b3 (normalized)
    float4 rgb;        // per-face RGB tint (normalized), w reserved
    float4 normal;     // per-face geometric normal, w reserved
};
struct HitAttributeInstance
{
    uint first_face;
    uint face_count;
    uint reserved0;    // 0 for terrain; RT_PATH_PROXY_INSTANCE_TAG for a dynamic proxy cube
    uint reserved1;    // 0 for terrain; proxy box index for a dynamic proxy cube
};
StructuredBuffer<HitAttributeRecord> HitAttributes : register(t7);
StructuredBuffer<HitAttributeInstance> HitAttributeInstances : register(t8);
StructuredBuffer<HitAttributeRecord> WaterHitAttributes : register(t9);
StructuredBuffer<HitAttributeInstance> WaterHitAttributeInstances : register(t10);
// Minecraft block atlas (P-020c). UVs are Minecraft baked-quad atlas UVs: top-left origin,
// +u right, +v down, already normalised to the stitched atlas. D3D12 `Load` row 0 is the top
// row, so the V axis is used as-is (no flip). No sampler is bound: the shader filters the
// full mip chain manually with GetDimensions + Load (see Block-atlas filtering below).
Texture2D<float4> BlockAtlas : register(t11);
// LabPBR sidecar atlases (P-020c): same stitched 2048x2048 layout and UV convention as BlockAtlas,
// raw RGBA8_UNORM texels copied from `<namespace>:textures/<path>_s.png` / `_n.png`. They carry
// linear material data (no sRGB decode) and are sampled with the same explicit footprint-driven
// bilinear/trilinear helper as the base-colour atlas (no hardware sampler).
Texture2D<float4> BlockSpecularAtlas : register(t12);
Texture2D<float4> BlockNormalAtlas : register(t13);
// Emissive atlas derived from the `_s` alpha byte (R=G=B=alpha, A=255). Sampled through `.r`
// with the same explicit-footprint helper as t12/t13; see LabPbrSampleEmissiveSidecar.
Texture2D<float4> BlockEmissiveAtlas : register(t14);
RWTexture2D<float4> OutDirectDiffuse : register(u0);
RWTexture2D<float4> OutIndirectDiffuse : register(u1);
RWTexture2D<float4> OutDirectSpecular : register(u2);
RWTexture2D<float4> OutIndirectSpecular : register(u3);
// Path-primary guides for the NRC bridge (F-013-A). Written for every pixel (sky = zero) on
// every dispatch, independently of the four RR signals; see the bindings header above.
RWTexture2D<float4> OutGuideNormal : register(u4);
RWTexture2D<float4> OutGuideAlbedo : register(u5);
// Dedicated full-resolution first-bounce guide (RGBA8_UNORM): rgb = diffuse albedo (8-bit),
// a = 128|F0_7 on a covered primary hit, zero = sky/uncovered. Never touched by RR; the Java
// preview reads a copy of this texture instead of the RR-denoised direct alphas.
RWTexture2D<float4> OutPrimaryGuide : register(u6);
// Path-primary guides in the exact layouts FFX Ray Regeneration 1.2.1 consumes (u7..u9).
RWTexture2D<float4> OutRRGuideNormal : register(u7);
RWTexture2D<float4> OutRRGuideDiffuse : register(u8);
RWTexture2D<float4> OutRRGuideSpecular : register(u9);
// Dedicated full-resolution linear-HDR primary emission (RGBA16F): rgb = terrain/proxy primary
// emission clamped to [0,64], a = 1 on a covered primary hit, 0 on primary sky. Additive; never
// touched by RR. Java copies it to its preview target.
RWTexture2D<float4> OutPrimaryEmission : register(u10);

// Payload convention shared by surface and shadow rays (24 B, inside DXR's 32 B limit):
//   ClosestHit: instance = InstanceID() + 1, primitive_index = PrimitiveIndex(),
//               barycentrics = attr.barycentrics, t = RayTCurrent()
//   Miss:       instance = 0, other fields 0, t = 0
//   atlas_footprint: input world-space pixel footprint at the ray origin for CutoutAnyHit
//               (unchanged by ClosestHit/Miss). < 0 means "primary camera ray, use only the
//               ray-cone growth in AnyHit"; >= 0 is the footprint at the launching vertex.
// A shadow ray starts at t = -1 and SKIP_CLOSEST_HIT_SHADER:
//   unblocked -> Miss sets t = 0 (visible)
//   blocked   -> neither export runs, t stays -1 (occluded)
// Surface rays are hits iff instance != 0, so a blocked shadow ray can never
// be mistaken for a surface hit.
struct PathPayload
{
    uint instance;          // byte 0: InstanceID() + 1 (0 = no hit / unresolved shadow test)
    uint primitive_index;   // byte 4
    float2 barycentrics;    // byte 8 (DXR b1, b2)
    float t;                // byte 16
    float atlas_footprint;  // byte 20: AnyHit origin footprint (< 0 = primary ray); sizeof = 24
};

// Fresh payload for a surface/shadow trace: instance/primitive/barycentrics zero, t = -1 so a
// blocked shadow ray (no hit/miss export) keeps t < 0 while a Miss writes t = 0.
PathPayload MakePayload()
{
    PathPayload payload;
    payload.instance = 0u;
    payload.primitive_index = 0u;
    payload.barycentrics = float2(0.0, 0.0);
    payload.t = -1.0;
    payload.atlas_footprint = -1.0;
    return payload;
}

// ---------------------------------------------------------------------------
// Random numbers: PCG hash, faithful to the CPU mirror in path_trace.rs.
// ---------------------------------------------------------------------------
uint PcgNext(inout uint state)
{
    state = state * 747796405u + 2891336453u;
    uint word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

float Rand(inout uint state)
{
    return (float)(PcgNext(state) >> 8u) * (1.0 / 16777216.0);
}

// ---------------------------------------------------------------------------
// First-bounce guide side channel (AMD RR 1.2.1 albedo-free contract)
//
// The denoiser never sees this payload: direct signal alpha is "Undefined" on input and
// "Preserved" on output in ffx_denoiser.h. It is a 31-bit packed guide written to the
// DirectDiffuse (low word) and DirectSpecular (high word) alphas so that the Java preview
// composite can decode the exact first-bounce reflectance after RR has denoised the RGB
// signals. `path_trace.rs` packs/unpacks the same layout on the CPU; keep the two in step.
// ---------------------------------------------------------------------------
uint GuideWordFromCode(uint code)
{
    if (code == 0u) return 0u; // zero alpha = sky/uncovered, and the zero word is not normal
    const uint c = code - 1u;
    const uint sign = (c >= RT_PATH_GUIDE_HALF_CODES) ? 0x8000u : 0u;
    const uint r = c - ((sign != 0u) ? RT_PATH_GUIDE_HALF_CODES : 0u);
    // Exponent 1..30 (never 0/denormal and never 31/NaN-Inf), mantissa r & 1023.
    return sign | (((r >> 10u) + 1u) << 10u) | (r & 1023u);
}

uint GuideCodeFromWord(uint word)
{
    if (word == 0u) return 0u;
    const uint sign = word & 0x8000u;
    const uint exponent = (word >> 10u) & 31u;
    const uint mantissa = word & 1023u;
    return 1u + ((sign != 0u) ? RT_PATH_GUIDE_HALF_CODES : 0u)
        + ((exponent - 1u) << 10u) + mantissa;
}

// Store a 16-bit half word as the RGBA16F alpha value whose f32tof16 bits equal `word`.
float GuideHalfValue(uint code)
{
    return f16tof32(GuideWordFromCode(code));
}

// payload = R8 | G8<<8 | B8<<16 | F0_7<<24; payload 0 is reserved for sky/uncovered.
uint PrimaryGuidePayload(float3 diffuseAlbedo, float specularF0)
{
    const float3 a = saturate(diffuseAlbedo);
    const uint r = (uint)round(a.r * 255.0);
    const uint g = (uint)round(a.g * 255.0);
    const uint b = (uint)round(a.b * 255.0);
    const uint s = (uint)round(saturate(specularF0) * 127.0);
    return max(r | (g << 8u) | (b << 16u) | (s << 24u), 1u);
}

// Low/high alpha values for a covered primary hit.
void EncodePrimaryGuide(float3 diffuseAlbedo, float specularF0, out float lowAlpha, out float highAlpha)
{
    const uint payload = PrimaryGuidePayload(diffuseAlbedo, specularF0);
    lowAlpha = GuideHalfValue(payload % RT_PATH_GUIDE_CODE_COUNT);
    highAlpha = GuideHalfValue(payload / RT_PATH_GUIDE_CODE_COUNT);
}

// Dedicated RGBA8_UNORM guide (u6) written for every covered primary hit. The alpha byte keeps
// the 7-bit scalar F0 in bits 0..6 and sets bit 7 as the coverage flag, so a covered hit can
// never encode as the all-zero sky sentinel even when diffuseAlbedo and F0 are both zero.
float4 PrimaryGuideDedicated(float3 diffuseAlbedo, float specularF0)
{
    const float3 a = saturate(diffuseAlbedo);
    const uint s = RT_PATH_GUIDE_COVERED_BIT | (uint)round(saturate(specularF0) * 127.0);
    return float4(a, float(s) / 255.0);
}

void WritePrimaryGuide(uint2 pix, float3 diffuseAlbedo, float specularF0)
{
    OutPrimaryGuide[pix] = PrimaryGuideDedicated(diffuseAlbedo, specularF0);
}

// AMD's octahedral normal encoder (denoising.md 5.3.1), identical to rt_gbuffer.hlsl's
// SignNotZero/OctEncode so the path-primary normal guide lands in the same [0,1] RG layout.
float2 RRGuideSignNotZero(float2 v)
{
    return float2(v.x >= 0.0 ? 1.0 : -1.0, v.y >= 0.0 ? 1.0 : -1.0);
}

float2 RRGuideOctEncode(float3 n)
{
    n /= max(abs(n.x) + abs(n.y) + abs(n.z), 1e-8);
    const float2 p = n.xy;
    const float2 encoded = n.z >= 0.0 ? p : (1.0 - abs(p.yx)) * RRGuideSignNotZero(p);
    return encoded * 0.5 + 0.5;
}

// RR normals guide: RG = octa normal, B = linear roughness, A = normalised material type.
float4 RRGuideNormal(float3 n, float roughness, float materialType)
{
    return float4(RRGuideOctEncode(n), saturate(roughness), saturate(materialType));
}

// RR albedo guides (diffuse and specular share this sqrt transfer, with no hardware sRGB view;
// FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO stays clear for the path-trace context).
float4 RRGuideAlbedo(float3 linearAlbedo)
{
    return float4(sqrt(saturate(linearAlbedo)), 1.0);
}

// ---------------------------------------------------------------------------
// Geometry and material helpers
// ---------------------------------------------------------------------------

// The prototype's TLASes carry positions only (the existing BLAS stride is
// float3 = 12 B), so a hit has no vertex normal. Minecraft terrain faces are
// axis-aligned block boundaries; infer the dominant boundary from the world
// hit point and make it face the incoming ray. This is exact for a block face
// and documented to be wrong for arbitrary meshes / slopes.
float3 BlockFaceNormal(float3 P, float3 D)
{
    float3 q = P - floor(P);
    float3 edge = min(q, 1.0 - q);
    float3 N = float3(0.0, 0.0, 0.0);
    if (edge.x <= edge.y && edge.x <= edge.z)
        N.x = (q.x < 0.5) ? -1.0 : 1.0;
    else if (edge.y <= edge.z)
        N.y = (q.y < 0.5) ? -1.0 : 1.0;
    else
        N.z = (q.z < 0.5) ? -1.0 : 1.0;
    if (dot(N, D) > 0.0) N = -N;
    return N;
}

// Interpolated per-face hit attributes for one DXR hit. `instancePlusOne` is the payload's
// InstanceID()+1, `primitiveIndex` its PrimitiveIndex() and `barycentrics` DXR's (b1, b2).
// The family's instance count (root constants b1) makes the absent-attributes path explicit and
// keeps every table read in bounds: no binding / no faces -> valid == false; the caller then keeps
// the block-average material lookup and BlockFaceNormal fallback and applies no tint/attenuation.
// P-021b dynamic proxy cubes reuse the same record stream: their instance-table entry sets
// reserved0 = RT_PATH_PROXY_INSTANCE_TAG and face_count = 6, and each of the six face records
// (PrimitiveIndex() >> 1) carries: rgb.xyz = flat tint colour, rgb.w = emission, normal.xyz =
// world-axis cube face normal, normal.w = kind, uv01.x = thickness (smallest AABB extent),
// lightmap/brightness = 1.0. When `proxy` is true the caller takes the flat proxy shading branch
// and never samples the block atlas or LabPBR sidecars.
struct HitAttributesSample
{
    float2 uv;
    float2 lightmap;
    float brightness;
    float3 rgb;
    float3 normal;
    bool valid;
    bool proxy;
    uint kind;
    float3 color;
    float emission;
    float thickness;
};

HitAttributesSample SampleHitAttributes(uint instancePlusOne, uint primitiveIndex,
                                        float2 barycentrics, bool waterFamily)
{
    HitAttributesSample result;
    result.uv = float2(0.0, 0.0);
    result.lightmap = float2(0.0, 0.0);
    result.brightness = 0.0;
    result.rgb = float3(1.0, 1.0, 1.0);
    result.normal = float3(0.0, 0.0, 0.0);
    result.valid = false;
    result.proxy = false;
    result.kind = RT_PATH_PROXY_KIND_ENTITY;
    result.color = float3(0.0, 0.0, 0.0);
    result.emission = 0.0;
    result.thickness = 0.0;

    const uint instanceCount = waterFamily ? HitAttributeInstanceCounts.y
                                           : HitAttributeInstanceCounts.x;
    if (instancePlusOne == 0u || instancePlusOne > instanceCount) return result;
    const uint instanceIndex = instancePlusOne - 1u;
    HitAttributeInstance inst;
    if (waterFamily)
        inst = WaterHitAttributeInstances[instanceIndex];
    else
        inst = HitAttributeInstances[instanceIndex];
    const bool isProxy = !waterFamily && inst.reserved0 == RT_PATH_PROXY_INSTANCE_TAG;
    const uint face = primitiveIndex >> 1u;
    if (face >= inst.face_count) return result;
    const uint recordIndex = inst.first_face + face;
    HitAttributeRecord rec;
    if (waterFamily)
        rec = WaterHitAttributes[recordIndex];
    else
        rec = HitAttributes[recordIndex];

    // DXR barycentrics (b1, b2) weight the ordered triangle corners
    // (1 - b1 - b2, b1, b2). QUAD_INDICES expands a face to (0,1,2) and (2,3,0), so the even
    // primitive uses corners [0,1,2] and the odd primitive corners [2,3,0].
    const float3 w = float3(1.0 - barycentrics.x - barycentrics.y,
                            barycentrics.x, barycentrics.y);
    const float2 uv0 = rec.uv01.xy;
    const float2 uv1 = rec.uv01.zw;
    const float2 uv2 = rec.uv23.xy;
    const float2 uv3 = rec.uv23.zw;
    const float2 lm0 = rec.lightmap01.xy;
    const float2 lm1 = rec.lightmap01.zw;
    const float2 lm2 = rec.lightmap23.xy;
    const float2 lm3 = rec.lightmap23.zw;
    if ((primitiveIndex & 1u) != 0u)
    {
        result.uv = uv2 * w.x + uv3 * w.y + uv0 * w.z;
        result.lightmap = lm2 * w.x + lm3 * w.y + lm0 * w.z;
        result.brightness = rec.brightness.z * w.x + rec.brightness.w * w.y
                          + rec.brightness.x * w.z;
    }
    else
    {
        result.uv = uv0 * w.x + uv1 * w.y + uv2 * w.z;
        result.lightmap = lm0 * w.x + lm1 * w.y + lm2 * w.z;
        result.brightness = rec.brightness.x * w.x + rec.brightness.y * w.y
                          + rec.brightness.z * w.z;
    }
    // RGB and the geometric face normal are per-face constants.
    result.rgb = rec.rgb.rgb;
    result.normal = rec.normal.xyz;
    result.valid = true;
    if (isProxy)
    {
        result.proxy = true;
        result.kind = (uint)max(rec.normal.w, 0.0);
        result.color = rec.rgb.rgb;
        result.emission = max(rec.rgb.w, 0.0);
        result.thickness = max(rec.uv01.x, 0.0);
    }
    return result;
}

// Face the hit normal against the incoming ray and fall back to the block-grid normal when the
// attributes are absent or the Newell normal is degenerate ([0,0,0]) / non-finite.
float3 ResolveHitNormal(HitAttributesSample attributes, float3 P, float3 D, float3 fallback)
{
    float3 N = fallback;
    if (attributes.valid)
    {
        const float n2 = dot(attributes.normal, attributes.normal);
        if (n2 > 1e-8 && isfinite(n2))
            N = attributes.normal * rsqrt(n2);
    }
    if (dot(N, D) > 0.0) N = -N;
    return N;
}

// Per-face shaded attenuation from Minecraft's baked brightness and light-map coordinates.
// Without the light-map texture (P-020c) the two normalized coordinates collapse to their larger
// component; 1.0 is unattenuated and 0.0 (synthetic/zeroed attributes) would be pitch black.
float HitAttributeAttenuation(HitAttributesSample attributes)
{
    if (!attributes.valid) return 1.0;
    const float light = saturate(max(attributes.lightmap.x, attributes.lightmap.y));
    return saturate(attributes.brightness) * light;
}

// Exact piecewise sRGB EOTF for the RGBA8_UNORM atlas texels. Minecraft's stitched block
// atlas keeps its PNG sRGB encoding; RenderPearl's GpuFormat has no sRGB variant, so the SRV is
// R8G8B8A8_UNORM and the linear radiance path must decode explicitly. Skipped when the SRV
// format already linearizes on read (b1.w == 1).
float3 AtlasSrgbToLinear(float3 c)
{
    const float3 low = c / 12.92;
    const float3 high = pow((c + 0.055) / 1.055, 2.4);
    return lerp(low, high, step(0.04045, c));
}

// ===========================================================================
// Block-atlas filtering (P-020c quality follow-up)
// ===========================================================================
// No sampler is bound to `t11`; every tap is an explicit `Texture2D.Load`:
//   * UVs are clamped to [0,1] (never wrapped), top-left origin, +v down, no V flip;
//   * the mip level is the D3D Tex2D LOD formula on screen-space UV derivatives:
//       rho = max(length(duvDx * size), length(duvDy * size))
//       lod = log2(max(rho, 1)), clamped to [0, mipCount - 1]
//     where `size` and `mipCount` come from `BlockAtlas.GetDimensions` (zero or NaN
//     derivative footprint selects mip 0, +Inf selects the last mip). DXR lib_6_3 forbids
//     derivative ops (`ddx`/`ddy`) in every ray-tracing stage, so the UV derivatives are
//     estimated explicitly from screen-space ray footprints:
//       - primary hits: camera ray differentials (CameraRight/CameraUp * 2*tanHalf/size)
//         projected onto the surface tangent plane and converted to UV using Minecraft's
//         density of 16 mip-0 texels per world-unit block (`AtlasPrimaryFootprint`);
//       - secondary hits and AnyHit: a ray-cone world footprint (origin footprint +
//         RayTCurrent() * camera pixel angle) with the same 16-texels-per-block density;
//   * each mip level is a manual bilinear filter over four `Load` taps whose indices are
//     clamped to that mip's extent (clamp addressing, never wrap);
//   * the exact sRGB EOTF is applied to every RGB tap BEFORE the bilinear/trilinear blend
//     (the RGBA8_UNORM atlas texels are sRGB-encoded); alpha stays linear and is blended raw;
//   * trilinear blends the two adjacent mip levels with the fractional LOD.

// Clamp the atlas UV to [0,1]. Any NaN component selects (0,0) instead of propagating NaN;
// +/-Inf clamps to the corresponding edge. No wrap: a UV of 1.0 stays at the last texel.
float2 AtlasClampUv(float2 uv)
{
    if (any(isnan(uv))) return float2(0.0, 0.0);
    return clamp(uv, float2(0.0, 0.0), float2(1.0, 1.0));
}

// Size of a mip level: max(1, floor(size / 2^mip)), matching D3D's mip dimension rule.
float2 AtlasMipDimensions(uint width, uint height, uint mip)
{
    return float2((float)max(width >> mip, 1u), (float)max(height >> mip, 1u));
}

// D3D Tex2D LOD formula on explicit UV derivatives, clamped to the available mip chain.
// Zero/NaN derivatives -> mip 0; +Inf -> the last mip.
float AtlasMipLodFromDerivatives(float2 duvDx, float2 duvDy, uint width, uint height,
                                 uint mipCount)
{
    if (width == 0u || height == 0u || mipCount == 0u) return 0.0;
    const float2 size = float2((float)width, (float)height);
    const float rho = max(length(duvDx * size), length(duvDy * size));
    const float maxLod = (float)(mipCount - 1u);
    if (!(rho > 0.0)) return 0.0; // zero or NaN footprint
    if (isinf(rho)) return maxLod;
    return clamp(log2(rho), 0.0, maxLod);
}

// Mip LOD from an isotropic world-space pixel footprint at the hit (longer screen axis).
// The Minecraft atlas density (16 mip-0 texels per world-unit block) converts the footprint
// to an estimated normalized-UV screen derivative magnitude; the D3D rho formula above then
// maps it to the clamped mip level. Zero/negative/NaN footprint -> mip 0; +Inf -> last mip.
float AtlasMipLodFromFootprint(float worldFootprint, uint width, uint height, uint mipCount)
{
    if (width == 0u || height == 0u || mipCount == 0u) return 0.0;
    if (!(worldFootprint > 0.0)) return 0.0;
    const float texelFootprint = worldFootprint * RT_PATH_ATLAS_TEXELS_PER_BLOCK;
    const float2 duvDx = float2(texelFootprint / (float)width, 0.0);
    return AtlasMipLodFromDerivatives(duvDx, float2(0.0, 0.0), width, height, mipCount);
}

// One atlas tap at `texel` on `mip`: index clamped to the mip extent, RGB sRGB-decoded per
// tap unless the SRV format already linearizes on read (b1.w == 1), alpha left linear.
float4 AtlasLoadLinear(int2 texel, uint mip, int2 maximum)
{
    const float4 tap = BlockAtlas.Load(int3(clamp(texel, int2(0, 0), maximum), (int)mip));
    const float3 rgb = saturate(tap.rgb);
    return float4((HitAttributeInstanceCounts.w == 0u) ? AtlasSrgbToLinear(rgb) : rgb,
                  saturate(tap.a));
}

// Manual bilinear filter at one mip level. `uv` is clamped first; texel centres sit at
// (i + 0.5) / mipSize, so the sample position is uv * mipSize - 0.5. The four taps are
// clamped independently to [0, mipSize - 1] (standard clamp addressing, no wrap), and the
// already-linear RGB and raw alpha are blended with the same bilinear weights.
float4 AtlasBilinear(float2 uv, uint width, uint height, uint mip)
{
    const float2 size = AtlasMipDimensions(width, height, mip);
    const float2 texelPos = AtlasClampUv(uv) * size - 0.5;
    const float2 base = floor(texelPos);
    const float2 f = texelPos - base;
    const int2 i0 = int2(base);
    const int2 maximum = int2((int)size.x - 1, (int)size.y - 1);
    const float4 t00 = AtlasLoadLinear(int2(i0.x, i0.y), mip, maximum);
    const float4 t10 = AtlasLoadLinear(int2(i0.x + 1, i0.y), mip, maximum);
    const float4 t01 = AtlasLoadLinear(int2(i0.x, i0.y + 1), mip, maximum);
    const float4 t11 = AtlasLoadLinear(int2(i0.x + 1, i0.y + 1), mip, maximum);
    return lerp(lerp(t00, t10, f.x), lerp(t01, t11, f.x), f.y);
}

// Trilinear sample at an explicit LOD. The LOD is sanitized here (NaN/negative -> 0,
// +Inf -> last mip), so callers may pass raw derivative or ray-cone estimates. With a
// single-level atlas (mipCount == 1) this is exactly the bilinear mip-0 sample.
float4 AtlasSampleFiltered(float2 uv, float lod, uint width, uint height, uint mipCount)
{
    const float maxLod = (float)(max(mipCount, 1u) - 1u);
    if (!(lod >= 0.0)) lod = 0.0;
    const float clampedLod = min(lod, maxLod);
    const uint mip0 = (uint)floor(clampedLod);
    const uint mip1 = min(mip0 + 1u, (uint)maxLod);
    const float blend = clampedLod - (float)mip0;
    const float4 s0 = AtlasBilinear(uv, width, height, mip0);
    if (mip1 == mip0 || blend <= 0.0) return s0;
    const float4 s1 = AtlasBilinear(uv, width, height, mip1);
    return lerp(s0, s1, blend);
}

// Camera pixel angular size (world footprint per pixel at unit distance).
float AtlasCameraPixelAngle()
{
    const float angleX = 2.0 * abs(CameraRight.w) / max(Viewport.x, 1.0);
    const float angleY = 2.0 * abs(CameraUp.w) / max(Viewport.y, 1.0);
    return max(angleX, angleY);
}

// World-space footprint across one camera pixel of a ray differential `dD` for the ray
// direction `D` hitting a plane of normal `N` at distance `t`. Differentiating the plane
// constraint N.(O + t D) = const gives dP = t * (dD - D * (N.dD)/(N.D)); the denominator
// is clamped away from zero so grazing rays do not explode the footprint.
float AtlasTangentFootprint(float3 D, float3 dD, float3 N, float t)
{
    const float ndd = dot(N, D);
    const float ndDelta = dot(N, dD);
    const float denom = (abs(ndd) < 0.05) ? (ndd >= 0.0 ? 0.05 : -0.05) : ndd;
    const float3 dP = t * (dD - D * (ndDelta / denom));
    return length(dP);
}

// Primary-hit screen footprint from the camera ray differentials: linear perspective gives
// dD/dpixel = CameraRight * 2*tanHalfX/width and -CameraUp * 2*tanHalfY/height.
float AtlasPrimaryFootprint(float3 D, float3 N, float t)
{
    const float3 dDdx = CameraRight.xyz * (2.0 * abs(CameraRight.w) / max(Viewport.x, 1.0));
    const float3 dDdy = -CameraUp.xyz * (2.0 * abs(CameraUp.w) / max(Viewport.y, 1.0));
    return max(AtlasTangentFootprint(D, dDdx, N, t),
               AtlasTangentFootprint(D, dDdy, N, t));
}

// Sample the stitched block atlas for a valid hit-attribute UV and return linear RGB times the
// per-face RGB tint as diffuse albedo. `atlasFootprint` is the world-space pixel footprint at
// the hit from the ray-differential/ray-cone estimate. Returns false (keep the caller's
// block-average albedo, then apply only the tint) when the attributes are absent, no atlas SRV
// is bound or the atlas has zero dimensions.
bool SampleAtlasAlbedo(HitAttributesSample attributes, float atlasFootprint, out float3 albedo)
{
    albedo = float3(0.0, 0.0, 0.0);
    if (!attributes.valid || HitAttributeInstanceCounts.z == 0u) return false;
    uint atlasWidth;
    uint atlasHeight;
    uint atlasMips;
    BlockAtlas.GetDimensions(0, atlasWidth, atlasHeight, atlasMips);
    if (atlasWidth == 0u || atlasHeight == 0u) return false;
    atlasMips = max(atlasMips, 1u);
    const float atlasLod = AtlasMipLodFromFootprint(
        atlasFootprint, atlasWidth, atlasHeight, atlasMips);
    const float4 sample = AtlasSampleFiltered(
        attributes.uv, atlasLod, atlasWidth, atlasHeight, atlasMips);
    albedo = saturate(saturate(sample.rgb) * saturate(attributes.rgb));
    return true;
}

// P-020d: Minecraft 26.4 CUTOUT alpha cutoff. Alpha >= cutoff is opaque (the breakpoint is
// inclusive, matching the CUTOUT variant's alpha test); alpha < cutoff is discarded.
#define RT_PATH_CUTOUT_ALPHA_CUTOFF 0.5

// AnyHit alpha test for the cutout hit group. Only CUTOUT terrain instances select this hit
// group; SOLID geometry keeps its opaque BLAS flag and the closest-hit-only HitGroup, so its
// texels (whose packed alpha may be 0) are never tested. A missing atlas or missing hit-attribute
// sidecar has no alpha to test and keeps the opaque fallback. The alpha comes from the SAME
// filtered trilinear sample as the base-colour path (`AtlasSampleFiltered`). The world-space
// footprint at the hit is the ray-gen origin footprint hint in PathPayload plus the ray-cone
// growth RayTCurrent() * camera pixel angle; a primary ray has no origin hint (< 0) and uses
// only the ray-cone term. Derivatives are not valid in an AnyHit shader.
bool CutoutAlphaPasses(uint instancePlusOne, uint primitiveIndex, float2 barycentrics,
                       float atlasFootprintHint)
{
    if (HitAttributeInstanceCounts.z == 0u) return true;
    const HitAttributesSample attributes = SampleHitAttributes(
        instancePlusOne, primitiveIndex, barycentrics, false);
    if (!attributes.valid) return true;
    uint atlasWidth;
    uint atlasHeight;
    uint atlasMips;
    BlockAtlas.GetDimensions(0, atlasWidth, atlasHeight, atlasMips);
    if (atlasWidth == 0u || atlasHeight == 0u) return true;
    atlasMips = max(atlasMips, 1u);
    float footprint = max(RayTCurrent(), 0.0) * AtlasCameraPixelAngle();
    if (atlasFootprintHint >= 0.0) footprint += atlasFootprintHint;
    const float atlasLod = AtlasMipLodFromFootprint(
        footprint, atlasWidth, atlasHeight, atlasMips);
    const float alpha = AtlasSampleFiltered(
        attributes.uv, atlasLod, atlasWidth, atlasHeight, atlasMips).a;
    return alpha >= RT_PATH_CUTOUT_ALPHA_CUTOFF;
}

// Atlas-sampled albedo when available; otherwise the exact previous per-face tint of the
// block-average material lookup (no atlas -> unchanged fallback). `atlasFootprint` is the
// world-space pixel footprint at the hit; primary and secondary hits share this exact path.
void ResolveAtlasAlbedo(HitAttributesSample attributes, float atlasFootprint, inout float3 albedo)
{
    float3 sampled;
    if (SampleAtlasAlbedo(attributes, atlasFootprint, sampled))
        albedo = sampled;
    else if (attributes.valid)
        albedo = saturate(albedo * saturate(attributes.rgb));
}

// ---------------------------------------------------------------------------
// LabPBR per-texel sidecars (P-020c)
//
// Two aligned sidecar atlases are built by the Java adapter from the active resource pack:
//   `_s` (t12, raw RGBA8_UNORM, LabPBR 1.3): R = perceptual smoothness (roughness =
//        (1 - smoothness)^2), G = 0..229/255 linear dielectric F0 = G/255 * 0.08 and
//        >= 230/255 a LabPBR metal id (we use the custom-metal path: F0 = albedo), B = 0..64
//        porosity / 65..255 subsurface scattering, A = emissive (255 = ignored/no emission).
//   `_n` (t13): RG = tangent-space normal XY in DirectX Y-down convention (-1..1), Z is
//        reconstructed as sqrt(1 - x^2 - y^2) per the LabPBR standard (B is material AO, A is
//        height). (128,128,255,255) is the neutral fill.
// The base-colour atlas keeps its sRGB EOTF and per-face tint; sidecars are linear data and are
// never sRGB-decoded. Both use the same explicit-footprint bilinear/trilinear helper as t11.
// ---------------------------------------------------------------------------

// Opt-in raw `_s` sample probe (`DX12_PT_LABPBR_DEBUG`, carried in LabPbrAtlasFlags.x bits 8..15
// so the b2 root-constant layout stays unchanged). 0 = off; 1 = raw RGB; 2 = LabPBR alpha
// replicated into RGB (the derived t14 emissive atlas R channel when it is bound, otherwise the
// sampled `_s` alpha); 3 = green (LabPBR dielectric F0 / metal) replicated into RGB. The probe
// replaces the opaque primary hit's emission RGB only; u10 alpha stays 1 (covered-hit sentinel).
#define RT_PATH_LABPBR_DEBUG_SHIFT 8u
#define RT_PATH_LABPBR_DEBUG_MASK 0xFFu
#define RT_PATH_LABPBR_DEBUG_RGB 1u
#define RT_PATH_LABPBR_DEBUG_ALPHA 2u
#define RT_PATH_LABPBR_DEBUG_METAL 3u

uint LabPbrDebugMode()
{
    return (LabPbrAtlasFlags.x >> RT_PATH_LABPBR_DEBUG_SHIFT) & RT_PATH_LABPBR_DEBUG_MASK;
}

// NRC-only path-signal mode (`DX12_PT_SIGNAL_MODE=auto|nrc` when eligible; root constant b2
// bit 16). This is a uniform branch for the whole dispatch: no ABI/layout change and the flag
// stays clear for the previous full four-signal behavior.
#define RT_PATH_SIGNAL_MODE_NRC_ONLY_BIT 0x00010000u
bool NrcOnlySignalMode()
{
    return (LabPbrAtlasFlags.x & RT_PATH_SIGNAL_MODE_NRC_ONLY_BIT) != 0u;
}

// LabPBR atlas selector for the shared explicit-footprint sampler: 0 = t12 `_s`, 1 = t13 `_n`,
// 2 = t14 derived emissive atlas. All three are RGBA8_UNORM with the same stitched layout,
// dimension and UV convention; only the resource differs.
#define RT_PATH_LABPBR_ATLAS_SPECULAR 0u
#define RT_PATH_LABPBR_ATLAS_NORMAL 1u
#define RT_PATH_LABPBR_ATLAS_EMISSIVE 2u

float4 LabPbrLoad(int2 texel, uint mip, int2 maximum, uint atlasKind)
{
    const int3 location = int3(clamp(texel, int2(0, 0), maximum), (int)mip);
    if (atlasKind == RT_PATH_LABPBR_ATLAS_NORMAL) return BlockNormalAtlas.Load(location);
    if (atlasKind == RT_PATH_LABPBR_ATLAS_EMISSIVE) return BlockEmissiveAtlas.Load(location);
    return BlockSpecularAtlas.Load(location);
}

float4 LabPbrBilinear(float2 uv, uint width, uint height, uint mip, uint atlasKind)
{
    const float2 size = AtlasMipDimensions(width, height, mip);
    const float2 texelPos = AtlasClampUv(uv) * size - 0.5;
    const float2 f = frac(texelPos);
    const int2 i0 = (int2)floor(texelPos);
    const int2 maximum = int2((int)size.x - 1, (int)size.y - 1);
    const float4 t00 = LabPbrLoad(int2(i0.x, i0.y), mip, maximum, atlasKind);
    const float4 t10 = LabPbrLoad(int2(i0.x + 1, i0.y), mip, maximum, atlasKind);
    const float4 t01 = LabPbrLoad(int2(i0.x, i0.y + 1), mip, maximum, atlasKind);
    const float4 t11 = LabPbrLoad(int2(i0.x + 1, i0.y + 1), mip, maximum, atlasKind);
    return lerp(lerp(t00, t10, f.x), lerp(t01, t11, f.x), f.y);
}

float4 LabPbrSampleFiltered(float2 uv, float lod, uint width, uint height, uint mipCount,
                            uint atlasKind)
{
    if (width == 0u || height == 0u) return float4(0.0, 0.0, 0.0, 0.0);
    const uint lastMip = max(mipCount, 1u) - 1u;
    if (!(lod > 0.0)) return LabPbrBilinear(uv, width, height, 0u, atlasKind);
    if (lod >= (float)lastMip)
        return LabPbrBilinear(uv, width, height, lastMip, atlasKind);
    const uint mip0 = (uint)floor(lod);
    const uint mip1 = min(mip0 + 1u, lastMip);
    const float blend = saturate(lod - (float)mip0);
    const float4 s0 = LabPbrBilinear(uv, width, height, mip0, atlasKind);
    const float4 s1 = LabPbrBilinear(uv, width, height, mip1, atlasKind);
    return lerp(s0, s1, blend);
}

// One LabPBR atlas sample with the exact bound-bit check, dimensions, footprint LOD and filter
// used for shading, exposed so the diagnostic probe cannot drift from the material path.
// `atlasKind` selects the resource (t12 `_s`, t13 `_n` or t14 emissive) and `boundBit` is the
// matching `LabPbrAtlasFlags.x` bit. `valid` is false when attributes are absent, the atlas is
// unbound, or its dimensions are empty.
float4 LabPbrSampleAtlasSidecar(HitAttributesSample attributes, float atlasFootprint,
                                uint atlasKind, uint boundBit, out bool valid)
{
    valid = false;
    if (!attributes.valid || (LabPbrAtlasFlags.x & boundBit) == 0u)
        return float4(0.0, 0.0, 0.0, 0.0);
    uint width;
    uint height;
    uint mips;
    if (atlasKind == RT_PATH_LABPBR_ATLAS_EMISSIVE)
        BlockEmissiveAtlas.GetDimensions(0, width, height, mips);
    else if (atlasKind == RT_PATH_LABPBR_ATLAS_NORMAL)
        BlockNormalAtlas.GetDimensions(0, width, height, mips);
    else
        BlockSpecularAtlas.GetDimensions(0, width, height, mips);
    if (width == 0u || height == 0u) return float4(0.0, 0.0, 0.0, 0.0);
    mips = max(mips, 1u);
    const float lod = AtlasMipLodFromFootprint(atlasFootprint, width, height, mips);
    valid = true;
    return LabPbrSampleFiltered(attributes.uv, lod, width, height, mips, atlasKind);
}

// The exact `_s` sample used for shading and for the raw RGB / green debug probes.
float4 LabPbrSampleSpecularSidecar(HitAttributesSample attributes, float atlasFootprint,
                                   out bool valid)
{
    return LabPbrSampleAtlasSidecar(attributes, atlasFootprint, RT_PATH_LABPBR_ATLAS_SPECULAR,
                                    1u, valid);
}

// The dedicated emissive atlas sample (t14, bound bit 2): R=G=B carry the LabPBR emissive byte
// replicated from `_s` alpha, so `.r` is the emissive signal. Same UV clamp, dimensions,
// footprint LOD and bilinear/trilinear filter as the `_s` sample. `valid` is false when the t14
// atlas is absent/unbound, in which case callers fall back to the sampled `_s` alpha.
float4 LabPbrSampleEmissiveSidecar(HitAttributesSample attributes, float atlasFootprint,
                                   out bool valid)
{
    return LabPbrSampleAtlasSidecar(attributes, atlasFootprint, RT_PATH_LABPBR_ATLAS_EMISSIVE,
                                    4u, valid);
}

struct LabPbrTexel
{
    bool validSpecular;
    bool validNormal;
    float roughness;
    float f0;
    float metalness;
    float emissive;
    float porosity;
    float sss;
    float3 normalTS;
    float ao;
    float height;
};

// Conservative RedstonePBR 1.1.0 shading inputs decoded from the LabPBR sidecars. The neutral
// defaults (AO=1, SSS=0, porosity=0, height=1) keep absent/unbound sidecars bit-equivalent to the
// block-average path. `ao` is cavity AO with at most a 10% height-gated recovery, never a global
// darkening.
struct LabPbrExtras
{
    float ao;
    float sss;
    float porosity;
    float height;
};

LabPbrExtras DefaultLabPbrExtras()
{
    LabPbrExtras extras;
    extras.ao = 1.0;
    extras.sss = 0.0;
    extras.porosity = 0.0;
    extras.height = 1.0;
    return extras;
}

LabPbrTexel SampleLabPbrSidecars(HitAttributesSample attributes, float atlasFootprint)
{
    LabPbrTexel result;
    result.validSpecular = false;
    result.validNormal = false;
    result.roughness = 1.0;
    result.f0 = SurfaceParams.x;
    result.metalness = 0.0;
    result.emissive = 0.0;
    result.porosity = 0.0;
    result.sss = 0.0;
    result.normalTS = float3(0.0, 0.0, 1.0);
    result.ao = 1.0;
    result.height = 1.0;
    if (!attributes.valid) return result;

    if ((LabPbrAtlasFlags.x & 1u) != 0u)
    {
        bool specularValid;
        const float4 s = LabPbrSampleSpecularSidecar(attributes, atlasFootprint, specularValid);
        if (specularValid)
        {
            // R: LabPBR perceptual smoothness -> linear roughness = (1 - smoothness)^2.
            const float smoothness = saturate(s.r);
            result.roughness = clamp((1.0 - smoothness) * (1.0 - smoothness), 0.04, 1.0);
            // G: below 230/255 is linear dielectric F0 scaled to the 0..8% range; 230..255 are
            // predefined/custom LabPBR metals (albedo-tinted F0, no diffuse).
            const float gByte = s.g * 255.0;
            if (gByte < 229.5)
            {
                result.f0 = saturate(s.g * 0.08);
                result.metalness = 0.0;
            }
            else
            {
                result.f0 = 1.0;
                result.metalness = 1.0;
            }
            // A: emissive 0..254; 255 is the ignored/no-emission sentinel. Prefer the derived
            // t14 emissive atlas (`.r` = the `_s` alpha byte replicated into RGB) whenever it is
            // bound; fall back to the sampled `_s` alpha only when the emissive atlas is absent,
            // so packs uploaded without t14 keep the previous emission path exact.
            float rawEmissive = s.a;
            if ((LabPbrAtlasFlags.x & 4u) != 0u)
            {
                bool emissiveValid;
                const float4 e =
                    LabPbrSampleEmissiveSidecar(attributes, atlasFootprint, emissiveValid);
                if (emissiveValid) rawEmissive = e.r;
            }
            result.emissive = (rawEmissive >= 0.9995) ? 0.0 : saturate(rawEmissive);
            // B: 0..64/255 porosity, 65..255/255 subsurface scattering. The two ranges are
            // mutually exclusive; channel bytes are linear LabPBR data.
            if (s.b <= (64.0 / 255.0))
            {
                result.porosity = saturate(s.b * (255.0 / 64.0));
                result.sss = 0.0;
            }
            else
            {
                result.porosity = 0.0;
                result.sss = saturate((s.b * 255.0 - 65.0) / 190.0);
            }
            result.validSpecular = true;
        }
    }

    if ((LabPbrAtlasFlags.x & 2u) != 0u)
    {
        uint width;
        uint height;
        uint mips;
        BlockNormalAtlas.GetDimensions(0, width, height, mips);
        if (width > 0u && height > 0u)
        {
            mips = max(mips, 1u);
            const float lod = AtlasMipLodFromFootprint(atlasFootprint, width, height, mips);
            const float4 n = LabPbrSampleFiltered(attributes.uv, lod, width, height, mips,
                                                  RT_PATH_LABPBR_ATLAS_NORMAL);
            const float2 xy = n.rg * 2.0 - 1.0;
            // LabPBR reconstructs Z from XY; blue is material AO, not a normal component.
            const float z = sqrt(saturate(1.0 - dot(xy, xy)));
            result.normalTS = float3(xy, z);
            result.ao = saturate(n.b);
            result.height = saturate(n.a);
            result.validNormal = true;
        }
    }
    return result;
}

// Apply the per-texel LabPBR sidecars to a shaded hit. Called AFTER LoadMaterial and
// ResolveAtlasAlbedo, so when both sidecar atlases are unbound (vanilla packs have zero `_s`/`_n`
// sidecars) this function is a no-op and the block-average roughness/F0/metal/emission and the
// geometric normal stay bit-exact. The normal perturbation is bounded to a 35% blend toward the
// mapped detail normal and only accepted in the geometric normal's hemisphere, so ray-origin
// offsets along N stay on the visible side of the surface.
//
// Default Minecraft cube-face UV axes in world space (+u = tangent, +v = bitangent, DirectX Y-down
// LabPBR normal map; T x B = -N). A plain abs(N) box frame matches only the UP face: it inverts
// the bitangent on DOWN and all four vertical faces, and also inverts the tangent on NORTH/EAST.
void LabPbrFaceUVTangentBasis(float3 N, out float3 T, out float3 B)
{
    const float3 an = abs(N);
    float3 t0;
    float3 b0;
    if (an.y >= an.x && an.y >= an.z)
    {
        // UP: T=+X, B=+Z; DOWN: T=+X, B=-Z.
        t0 = float3(1.0, 0.0, 0.0);
        b0 = N.y < 0.0 ? float3(0.0, 0.0, -1.0) : float3(0.0, 0.0, 1.0);
    }
    else if (an.x >= an.z)
    {
        // WEST (-X): T=+Z; EAST (+X): T=-Z; both B=-Y.
        t0 = N.x < 0.0 ? float3(0.0, 0.0, 1.0) : float3(0.0, 0.0, -1.0);
        b0 = float3(0.0, -1.0, 0.0);
    }
    else
    {
        // NORTH (-Z): T=-X; SOUTH (+Z): T=+X; both B=-Y.
        t0 = N.z < 0.0 ? float3(-1.0, 0.0, 0.0) : float3(1.0, 0.0, 0.0);
        b0 = float3(0.0, -1.0, 0.0);
    }
    // Keep an orthonormal right-signed basis in the shading plane for tilted/rotated normals
    // (Gram-Schmidt B against T, preserving the +v sign). On the six axis-aligned faces the
    // projection is a no-op and the vectors stay exact unit axes.
    T = normalize(t0 - N * dot(N, t0));
    const float3 bPerp = b0 - N * dot(N, b0);
    B = normalize(bPerp - T * dot(T, bPerp));
}

void ApplyLabPbrTextures(HitAttributesSample attributes, float atlasFootprint, inout float3 N,
                         inout float3 albedo, inout float roughness, inout float3 f0,
                         inout float3 emission, out LabPbrExtras extras)
{
    const LabPbrTexel texel = SampleLabPbrSidecars(attributes, atlasFootprint);
    // Material AO is the `_n.B` cavity term with a bounded height-gated recovery: high points
    // recover up to 10% of existing cavity darkening (`_n.A`), and `ao == 1` stays exactly 1 for
    // every height. Without a valid `_n` sample the neutral default stays exactly 1.0.
    extras.ao = texel.validNormal
        ? saturate(texel.ao + 0.10 * texel.height * (1.0 - texel.ao))
        : 1.0;
    extras.sss = texel.sss;
    extras.porosity = texel.porosity;
    extras.height = texel.height;
    const float3 baseAlbedo = albedo;
    if (texel.validSpecular)
    {
        roughness = clamp(texel.roughness, max(SurfaceParams.y, 0.0), 1.0);
        // RedstonePBR 1.1.0: porosity nudges roughness upward, bounded by saturate and exactly a
        // no-op when porosity is zero (the default for absent/unbound `_s` sidecars).
        roughness = saturate(roughness + 0.08 * texel.porosity * (1.0 - roughness));
        if (texel.metalness > 0.5)
        {
            f0 = saturate(baseAlbedo);
            albedo = baseAlbedo * (1.0 - texel.metalness);
        }
        else
        {
            f0 = float3(texel.f0, texel.f0, texel.f0);
        }
        // Same 4x scale as the block-average contract (LabPbrSidecar.EMISSIVE_RADIANCE_SCALE);
        // emissive colour is the base albedo, before the metal diffuse removal.
        emission = saturate(baseAlbedo) * texel.emissive * 4.0;
    }
    if (texel.validNormal)
    {
        // Sign-correct Minecraft default-cube face tangent frame (+u right, +v down,
        // DirectX Y-down normal map, T x B = -N). The basis is projected into the shading plane
        // for non-axis-aligned normals; custom per-face UV rotations are still a documented limit.
        float3 T;
        float3 B;
        LabPbrFaceUVTangentBasis(N, T, B);
        const float3 mapped = normalize(T * texel.normalTS.x + B * texel.normalTS.y
                                        + N * texel.normalTS.z);
        const float3 perturbed = normalize(lerp(N, mapped, 0.35));
        if (dot(perturbed, N) > 0.05) N = perturbed;
    }
}

uint4 MaterialWord4(uint wordOffset, uint index)
{
    const uint base = wordOffset + index * 4u;
    return uint4(MaterialData[base], MaterialData[base + 1u],
                 MaterialData[base + 2u], MaterialData[base + 3u]);
}

// Per-hit LabPBR block-albedo lookup by world block position. The packed layout is built by
// PathTracePipeline::upload_material_snapshot from the existing MaterialStore snapshot; the
// hash rules match rt_gbuffer.hlsl (section node split, 8-probe hashes, 16^3 cell grid).
bool LookupLabPbrAlbedo(float3 P, out float3 albedo, out uint flags)
{
    albedo = float3(0.0, 0.0, 0.0);
    flags = 0u;
    const uint tableRows = MaterialData[0];
    const uint tableHashSlots = MaterialData[1];
    const uint sectionHashSlots = MaterialData[2];
    const uint gridSections = MaterialData[3];
    if (tableRows == 0u || tableHashSlots == 0u || sectionHashSlots == 0u || gridSections == 0u)
        return false;

    const uint tableOffset = MaterialData[4];
    const uint tableHashOffset = MaterialData[5];
    const uint gridsOffset = MaterialData[6];
    const uint sectionHashOffset = MaterialData[7];
    const uint flagsOffset = MaterialData[8];
    const uint flagCount = MaterialData[9];
    const int3 wb = (int3)floor(P);
    const uint z22 = (uint)(wb.z >> 4) & 0x3FFFFFu;
    const uint y20 = (uint)(wb.y >> 4) & 0xFFFFFu;
    const uint x22 = (uint)(wb.x >> 4) & 0x3FFFFFu;
    const uint lo = (z22 << 20) | y20;
    const uint hi = (x22 << 10) | (z22 >> 12);
    uint slot = (lo ^ (hi * 2654435761u)) & (sectionHashSlots - 1u);
    int gridIndex = -1;
    [loop] for (uint probe = 0u; probe < 8u; ++probe)
    {
        const uint4 entry = MaterialWord4(sectionHashOffset, slot);
        if (entry.w == 0u) break;
        if (entry.x == lo && entry.y == hi)
        {
            gridIndex = (int)entry.z;
            break;
        }
        slot = (slot + 1u) & (sectionHashSlots - 1u);
    }
    if (gridIndex < 0 || (uint)gridIndex >= gridSections) return false;

    const int lx = wb.x & 15;
    const int ly = wb.y & 15;
    const int lz = wb.z & 15;
    const uint cell = (uint)((ly * 16 + lz) * 16 + lx);
    const uint blockId = MaterialData[gridsOffset + (uint)gridIndex * 4096u + cell];
    if (blockId == 0u) return false;
    uint tslot = (blockId * 2654435761u) & (tableHashSlots - 1u);
    [loop] for (uint rowProbe = 0u; rowProbe < 8u; ++rowProbe)
    {
        const uint4 hashEntry = MaterialWord4(tableHashOffset, tslot);
        if (hashEntry.w == 0u) break;
        if (hashEntry.x == blockId)
        {
            const uint rowBase = tableOffset + hashEntry.y * 4u;
            if (rowBase + 3u < tableOffset + tableRows * 4u)
            {
                albedo = float3(asfloat(MaterialData[rowBase + 1u]),
                                asfloat(MaterialData[rowBase + 2u]),
                                asfloat(MaterialData[rowBase + 3u]));
                if (hashEntry.y < flagCount)
                    flags = MaterialData[flagsOffset + hashEntry.y];
                return true;
            }
            return false;
        }
        tslot = (tslot + 1u) & (tableHashSlots - 1u);
    }
    return false;
}

void LoadMaterial(float3 P, uint instancePlusOne, out float3 albedo, out float roughness,
                  out float3 f0, out float3 emission)
{
    albedo = SurfaceDefaults.rgb;
    roughness = SurfaceDefaults.w;
    f0 = float3(SurfaceParams.x, SurfaceParams.x, SurfaceParams.x);
    emission = float3(0.0, 0.0, 0.0);

    float3 blockAlbedo;
    uint blockFlags = 0u;
    const bool hasBlockAlbedo = LookupLabPbrAlbedo(P, blockAlbedo, blockFlags);
    if (hasBlockAlbedo)
    {
        albedo = saturate(blockAlbedo);
        // Sidecar-flag driven micro-surface stratification (not a texture fetch): LabPBR rows
        // carrying a specular or glass sidecar are treated as smoother/lower-roughness
        // dielectrics; glass also gets a slightly higher dielectric F0. Rows without flags keep
        // the neutral defaults. True normal/roughness/metal/emissive maps are not in the
        // material store yet.
        if ((blockFlags & 6u) != 0u) // FLAG_SPECULAR(2) or FLAG_GLASS(4)
        {
            const bool glass = (blockFlags & 4u) != 0u;
            roughness = min(roughness, glass ? 0.14 : 0.38);
            f0 = float3(max(f0.x, glass ? 0.07 : 0.055),
                        max(f0.y, glass ? 0.07 : 0.055),
                        max(f0.z, glass ? 0.07 : 0.055));
        }
        // Captured per-block PBR averages from the Java LabPBR _s sidecar (high flag bits):
        // bits 8..15 roughness, 16..19 metalness, 20..27 emissive. Zero means "not captured"
        // and keeps the defaults/heuristic above. These are per-block averages, not atlas maps.
        const uint roughnessCode = (blockFlags >> 8u) & 0xFFu;
        const uint metalCode = (blockFlags >> 16u) & 0xFu;
        const uint emissiveCode = (blockFlags >> 20u) & 0xFFu;
        if (roughnessCode != 0u)
            roughness = clamp((float)roughnessCode / 255.0, max(SurfaceParams.y, 0.0), 1.0);
        if (emissiveCode != 0u)
            emission = saturate(albedo) * ((float)emissiveCode / 255.0) * 4.0;
        if (metalCode != 0u)
        {
            const float metal = saturate((float)metalCode / 15.0);
            f0 = lerp(f0, saturate(albedo), metal);
            albedo *= (1.0 - metal);
        }
    }

    const uint count = min((uint)max(Counts.x, 0.0), (uint)RT_PATH_MATERIAL_MAX);
    if (!hasBlockAlbedo && count > 0u && instancePlusOne > 0u)
    {
        const uint index = min(instancePlusOne - 1u, count - 1u);
        const float4 row = Materials[index];
        const float3 rgb = saturate(row.rgb);
        if (rgb.r + rgb.g + rgb.b > 1e-5)
            albedo = rgb;
        if (row.w > 0.0)
            roughness = row.w;
    }
    roughness = saturate(roughness);
    roughness = clamp(roughness, max(SurfaceParams.y, 0.0), 1.0);
}

// Flat/tinted shading inputs for a dynamic main-TLAS proxy cube (P-021b). The six proxy face
// records already carry the capture's flat colour, emission, kind and thickness, so proxies
// never touch the block material grid, the LabPBR sidecar atlases or the block atlas.
// Emission is scaled like the LabPBR emissive decode (x4) and, exactly like terrain emission,
// contributes only at continuation vertices: the primary four signals stay albedo-free and
// primary emission remains outside them (RR 1.2.1 contract, see the file header).
void ResolveProxySurface(HitAttributesSample attributes, out float3 albedo, out float roughness,
                         out float3 f0, out float3 emission)
{
    albedo = saturate(attributes.color);
    // Neutral dielectric box. Particles get a rougher lobe, block entities slightly rougher than
    // the generic entity proxy and held items slightly smoother; paper-thin boxes (particle
    // sprites / tiny dropped items, smallest AABB extent below RT_PATH_PROXY_THIN_EXTENT) are
    // rougher still.
    roughness = RT_PATH_PROXY_ROUGHNESS;
    if (attributes.kind == RT_PATH_PROXY_KIND_PARTICLE)
        roughness = RT_PATH_PROXY_PARTICLE_ROUGHNESS;
    else if (attributes.kind == RT_PATH_PROXY_KIND_BLOCK_ENTITY)
        roughness = RT_PATH_PROXY_BLOCK_ENTITY_ROUGHNESS;
    else if (attributes.kind == RT_PATH_PROXY_KIND_HELD_ITEM)
        roughness = RT_PATH_PROXY_HELD_ITEM_ROUGHNESS;
    if (attributes.thickness > 0.0 && attributes.thickness < RT_PATH_PROXY_THIN_EXTENT)
        roughness = max(roughness, RT_PATH_PROXY_THIN_ROUGHNESS);
    f0 = float3(0.04, 0.04, 0.04);
    emission = albedo * max(attributes.emission, 0.0) * RT_PATH_PROXY_EMISSION_SCALE;
}

// Resolve the shading inputs of one hit. Dynamic proxy cubes take the flat/tinted branch above;
// terrain keeps the exact existing LoadMaterial -> atlas -> LabPBR sidecar chain, including its
// normal-map perturbation of N.
void ResolveHitSurface(float3 P, uint instancePlusOne, HitAttributesSample attributes,
                       float footprint, inout float3 N, out float3 albedo, out float roughness,
                       out float3 f0, out float3 emission, out LabPbrExtras extras)
{
    if (attributes.proxy)
    {
        ResolveProxySurface(attributes, albedo, roughness, f0, emission);
        extras = DefaultLabPbrExtras();
        return;
    }
    LoadMaterial(P, instancePlusOne, albedo, roughness, f0, emission);
    ResolveAtlasAlbedo(attributes, footprint, albedo);
    ApplyLabPbrTextures(attributes, footprint, N, albedo, roughness, f0, emission, extras);
}

// Material type for the path-primary RR guide. Proxies stay opaque; terrain uses the LabPBR
// foliage/cutout flag (the same block-table lookup LoadMaterial used) for AMD's 1/3 class.
float PrimaryRRMaterialType(float3 P, HitAttributesSample attributes)
{
    if (attributes.proxy) return RT_PATH_RR_MATERIAL_OPAQUE;
    float3 unusedAlbedo;
    uint flags = 0u;
    if (LookupLabPbrAlbedo(P, unusedAlbedo, flags)
        && (flags & RT_PATH_RR_MATERIAL_FLAG_FOLIAGE) != 0u)
        return RT_PATH_RR_MATERIAL_FOLIAGE;
    return RT_PATH_RR_MATERIAL_OPAQUE;
}

// ---------------------------------------------------------------------------
// Shared sky / atmosphere radiance (linear HDR, one field everywhere).
//
// Ported from SKY_REPLACE_PS (Dx12RtShadowDriver.java) into one function used by
// primary sky misses, indirect diffuse/specular escape rays and the dielectric
// reflection/transmission misses. renderer/crates/rt/src/path_trace.rs holds the
// CPU oracle (sky_radiance) and its unit tests; keep the two in step.
//
// Physical model: spherical exponential atmosphere (Rg=6360 km, Ra=6420 km,
// Hr=8 km, Hm=1.2 km), Rayleigh + Mie (Henyey-Greenstein g=0.76) single
// scattering integrated with 12 view samples x 4 sun-path samples, a constant
// multiple-scattering fill and Beer-Lambert transmittance. No clouds, ozone or
// ground bounce; twilight and the night sky are explicitly art-directed.
//
// Art-directed, NOT radiometry (inherited from SKY_REPLACE_PS):
//   * extinction is scaled down to 0.06x Rayleigh and 0.05x Mie so the noon
//     horizon stays pale without a full multiple-scattering solve;
//   * SKY_MS = 0.06 is a constant fill fraction, not second-order transport;
//   * the twilight band, the warm glow and the hash star field are look terms;
//   * the blue sky gradient uses the cbuffer SkyZenith/SkyHorizon * strength.
//
// Radiometric anchor for the sun: AddDirect() treats SunColor.rgb *
// max(SunDirection.w, 0) as the irradiance perpendicular to the rays of its
// cone with half-angle acos(SunColor.w). The disk here therefore has radiance
// L = E / (pi sin^2 A), so integrating it over that cone reproduces exactly
// the NEE irradiance. Secondary BSDF hits on the disk and NEE are two
// independent estimators of the same sun integral (no double count; the
// firefly clamp bounds both). The glow is pure sky radiance that NEE never
// samples. SunDirection.w is the relative sun strength (Java passes 4.0);
// SKY_SUN_E = 20.0 is calibrated to that value, and the disk is clamped to
// SKY_SUN_DISK_MAX so RGBA16F outputs stay finite even for tiny user sun angles.
// ---------------------------------------------------------------------------
static const float SKY_PI = 3.14159265358979323846;
static const float SKY_RG = 6360000.0;
static const float SKY_RA = 6420000.0;
static const float SKY_HR = 8000.0;
static const float SKY_HM = 1200.0;
static const float3 SKY_BETA_R = float3(5.802e-6, 13.558e-6, 33.1e-6) * 0.06;
static const float SKY_BETA_M = 21e-6 * 0.05;
static const float SKY_SUN_E = 20.0;
static const float SKY_MS = 0.06;
static const float SKY_MIE_G = 0.76;
static const float SKY_SUN_DISK_MAX = 60000.0;
static const int SKY_VIEW_SAMPLES = 12;
static const int SKY_SUN_SAMPLES = 4;

// Irradiance perpendicular to the sun rays delivered by the NEE cone (also the
// radiometric normalisation of the visible sun disk).
float3 SunIrradiance()
{
    return SunColor.rgb * max(SunDirection.w, 0.0);
}

// Visible sun-disk radiance that makes the cone carry exactly SunIrradiance().
float3 SkySunDiskRadiance()
{
    const float cosCone = clamp(SunColor.w, -1.0, 1.0);
    const float sin2Cone = saturate(1.0 - cosCone * cosCone);
    if (cosCone <= 0.0 || sin2Cone <= 1e-8) return float3(0.0, 0.0, 0.0);
    const float denom = max(SKY_PI * sin2Cone, 1e-8);
    return min(SunIrradiance() / denom,
               float3(SKY_SUN_DISK_MAX, SKY_SUN_DISK_MAX, SKY_SUN_DISK_MAX));
}

// Single-scattering Rayleigh/Mie atmosphere plus the constant MS fill, ported 1:1 from
// SKY_REPLACE_PS::atmosphere (see the assumptions above). `o` is the planet-centre-relative
// camera position, `d` the view direction, `s` the unit vector toward the sun.
float3 SkyAtmosphere(float3 o, float3 d, float3 s)
{
    const float b = dot(o, d);
    const float c = dot(o, o) - SKY_RA * SKY_RA;
    const float disc = b * b - c;
    if (disc <= 0.0) return float3(0.0, 0.0, 0.0);
    float tMax = -b + sqrt(disc);
    const float cg = dot(o, o) - SKY_RG * SKY_RG;
    const float dg = b * b - cg;
    if (dg > 0.0)
    {
        const float tg = -b - sqrt(dg);
        if (tg > 0.0) tMax = min(tMax, tg);
    }
    const float ds = tMax / (float)SKY_VIEW_SAMPLES;
    const float mu = dot(d, s);
    const float phR = 3.0 / (16.0 * SKY_PI) * (1.0 + mu * mu);
    const float phM = 3.0 / (8.0 * SKY_PI) * ((1.0 - SKY_MIE_G * SKY_MIE_G) * (1.0 + mu * mu))
        / pow(max(1.0 + SKY_MIE_G * SKY_MIE_G - 2.0 * SKY_MIE_G * mu, 1e-4), 1.5);
    float3 L = float3(0.0, 0.0, 0.0);
    float tauR = 0.0;
    float tauM = 0.0;
    [loop] for (int i = 0; i < SKY_VIEW_SAMPLES; ++i)
    {
        const float t = ((float)i + 0.5) * ds;
        const float3 p = o + d * t;
        const float h = max(p.y - SKY_RG, 0.0);
        const float rhoR = exp(-h / SKY_HR);
        const float rhoM = exp(-h / SKY_HM);
        tauR += rhoR * ds;
        tauM += rhoM * ds;
        // Sun-path optical depth; skip samples whose sun ray is blocked by the planet.
        const float b2 = dot(p, s);
        const float c2 = dot(p, p) - SKY_RA * SKY_RA;
        const float disc2 = b2 * b2 - c2;
        if (disc2 <= 0.0) continue;
        const float tExit = -b2 + sqrt(disc2);
        const float c2g = dot(p, p) - SKY_RG * SKY_RG;
        const float d2g = b2 * b2 - c2g;
        if (d2g > 0.0)
        {
            const float tg2 = -b2 - sqrt(d2g);
            if (tg2 > 0.0 && tg2 < tExit) continue;
        }
        const float dss = tExit / (float)SKY_SUN_SAMPLES;
        float sR = 0.0;
        float sM = 0.0;
        [loop] for (int j = 0; j < SKY_SUN_SAMPLES; ++j)
        {
            const float3 q = p + s * dss * ((float)j + 0.5);
            const float hh = max(q.y - SKY_RG, 0.0);
            sR += exp(-hh / SKY_HR) * dss;
            sM += exp(-hh / SKY_HM) * dss;
        }
        const float3 Tsun = exp(-(SKY_BETA_R * sR + SKY_BETA_M * sM));
        L += (SKY_BETA_R * rhoR * (phR + SKY_MS) + SKY_BETA_M * rhoM * (phM + SKY_MS))
            * Tsun * SKY_SUN_E * ds;
    }
    return L * exp(-(SKY_BETA_R * tauR + SKY_BETA_M * tauM));
}

float SkyHash13(float3 p)
{
    p = frac(p * 0.1031);
    p += dot(p, p.yzx + 33.33);
    return frac((p.x + p.y) * p.z);
}

// One linear-HDR sky radiance field for every miss: primary background, indirect
// diffuse/specular escape rays and dielectric reflection/transmission misses.
float3 SkyRadiance(float3 dir)
{
    const float3 d = dir * rsqrt(max(dot(dir, dir), 1e-12));
    const float3 S = normalize(SunDirection.xyz);
    const float sunY = S.y;
    // Java passes 4.0 for the shipped path-trace sun; weaker suns scale the sky day terms.
    const float relativeSun = saturate(SunDirection.w * 0.25);
    const float altitude = max(CameraPos.y, 0.0);
    const float3 origin = float3(0.0, SKY_RG + altitude, 0.0);

    // Physical single scattering + MS fill (ported from SKY_REPLACE_PS::atmosphere).
    float3 L = SkyAtmosphere(origin, d, S) * relativeSun;

    // Art-directed day gradient in the cbuffer sky colours; replaces the old two-colour
    // lerp and fades out as the sun sets. SkyZenith/SkyHorizon .w are the strengths.
    const float day = saturate(sunY * 3.0 + 0.20) * relativeSun;
    const float3 zenith = SkyZenith.rgb * SkyZenith.w;
    const float3 horizon = SkyHorizon.rgb * SkyHorizon.w;
    L += lerp(horizon, zenith, saturate(d.y)) * (0.55 + 0.45 * d.y * d.y) * day;

    // Sun disk: radiometrically tied to the NEE cone above; a hard edge keeps its solid
    // angle equal to 2*pi*(1 - cosCone). Fades at the horizon like SKY_REPLACE_PS.
    const float cosCone = clamp(SunColor.w, -1.0, 1.0);
    const float mu = dot(d, S);
    const float disk = (cosCone > 0.0 && mu >= cosCone) ? 1.0 : 0.0;
    L += SkySunDiskRadiance() * disk * saturate(sunY * 20.0 + 0.5);

    // Forward glow around the sun (art-directed, ported from SKY_REPLACE_PS).
    L += float3(1.0, 0.55, 0.25) * pow(saturate(mu), 400.0) * 0.8
        * saturate(sunY * 5.0 + 0.2) * relativeSun;

    // Warm twilight band hugging the horizon on the sun's side.
    const float3 flatDir = normalize(float3(d.x, 0.0, d.z) + 1e-5);
    const float3 flatSun = normalize(float3(S.x, 0.0, S.z) + 1e-5);
    const float towardSun = saturate(0.5 + 0.5 * dot(flatDir, flatSun));
    const float twilight = saturate(1.0 - abs(sunY) * 6.0) * towardSun;
    L += float3(1.0, 0.35, 0.10) * twilight * exp(-max(d.y, 0.0) * 6.0) * 0.30 * relativeSun;

    // Night: fade to a dark blue sky with a sparse procedural star field.
    const float night = saturate((-sunY - 0.06) / 0.10);
    float3 nightSky = float3(0.004, 0.008, 0.018) * (0.6 + 0.4 * saturate(d.y));
    const float h = SkyHash13(floor(d * 420.0));
    nightSky += pow(h, 90.0) * 1.2;
    L = lerp(L, nightSky, night);
    return max(L, float3(0.0, 0.0, 0.0));
}

// ---------------------------------------------------------------------------
// BRDF: Schlick Fresnel + isotropic GGX. The CPU mirror in path_trace.rs
// computes the same functions for energy/reciprocity tests.
// ---------------------------------------------------------------------------
float FresnelSchlick(float f0, float cosTheta)
{
    const float m = saturate(1.0 - cosTheta);
    const float m2 = m * m;
    return f0 + (1.0 - f0) * m2 * m2 * m;
}

// Dielectric transport constants mirrored by the CPU contract in path_trace.rs.
static const float WATER_IOR = 1.33;
static const float GLASS_IOR = 1.50;
static const float ICE_IOR = 1.31;
static const float WATER_ROUGHNESS = 0.02;
static const float FLOWING_WATER_ROUGHNESS = 0.04;
static const float GLASS_ROUGHNESS = 0.06;
static const float STAINED_GLASS_ROUGHNESS = 0.08;
static const float ICE_ROUGHNESS = 0.16;
static const float3 WATER_ABSORPTION = float3(0.55, 0.22, 0.12);
static const float3 GLASS_ABSORPTION = float3(0.04, 0.035, 0.03);
static const float3 STAINED_GLASS_ABSORPTION = float3(0.08, 0.07, 0.06);
static const float3 ICE_ABSORPTION = float3(0.10, 0.05, 0.025);
static const float WATER_MAX_THICKNESS = 6.0;
static const float GLASS_MAX_THICKNESS = 1.0;
static const float ICE_MAX_THICKNESS = 2.0;
// Explicit optical class in material flags bits 4..7 (shared with Java/native materials.rs).
#define RT_PATH_OPTICAL_CLASS_SHIFT 4u
#define RT_PATH_OPTICAL_CLASS_MASK 0xFu
#define RT_PATH_OPTICAL_UNKNOWN 0u
#define RT_PATH_OPTICAL_OPAQUE 1u
#define RT_PATH_OPTICAL_WATER 2u
#define RT_PATH_OPTICAL_FLOWING_WATER 3u
#define RT_PATH_OPTICAL_GLASS 4u
#define RT_PATH_OPTICAL_STAINED_GLASS 5u
#define RT_PATH_OPTICAL_ICE 6u
#define RT_PATH_OPTICAL_LEAVES_CUTOUT 7u
// Bounded primary dielectric exit loop: every iteration is one translucent TLAS hit, either a
// TIR reflection or the accepted exit interface. Exhausting the loop abandons the ray inside.
#define RT_PATH_DIELECTRIC_MAX_EXIT 4

struct DielectricOptics
{
    uint opticalClass;
    float ior;
    float roughness;
    float3 sigma;
    float maxThickness;
};

// Explicit class selection for the layer-2 primary dielectric branch. Missing class bits keep
// legacy compatibility: the old FLAG_GLASS bit means glass, everything else defaults to water.
// Opaque/leaves classes cannot physically be layer-2 dielectric geometry; if they arrive here
// they keep the legacy water fallback rather than inventing a new transport path.
uint ResolveOpticalClass(uint blockFlags, bool hasBlock)
{
    if (!hasBlock) return RT_PATH_OPTICAL_WATER;
    uint cls = (blockFlags >> RT_PATH_OPTICAL_CLASS_SHIFT) & RT_PATH_OPTICAL_CLASS_MASK;
    if (cls == RT_PATH_OPTICAL_UNKNOWN)
        cls = ((blockFlags & 4u) != 0u) ? RT_PATH_OPTICAL_GLASS : RT_PATH_OPTICAL_WATER;
    if (cls == RT_PATH_OPTICAL_OPAQUE || cls == RT_PATH_OPTICAL_LEAVES_CUTOUT)
        cls = RT_PATH_OPTICAL_WATER;
    return cls;
}

DielectricOptics SelectDielectricOptics(uint blockFlags, bool hasBlock)
{
    DielectricOptics o;
    o.opticalClass = ResolveOpticalClass(blockFlags, hasBlock);
    o.ior = WATER_IOR;
    o.roughness = WATER_ROUGHNESS;
    o.sigma = WATER_ABSORPTION;
    o.maxThickness = WATER_MAX_THICKNESS;
    if (o.opticalClass == RT_PATH_OPTICAL_GLASS)
    {
        o.ior = GLASS_IOR;
        o.roughness = GLASS_ROUGHNESS;
        o.sigma = GLASS_ABSORPTION;
        o.maxThickness = GLASS_MAX_THICKNESS;
    }
    else if (o.opticalClass == RT_PATH_OPTICAL_STAINED_GLASS)
    {
        o.ior = GLASS_IOR;
        o.roughness = STAINED_GLASS_ROUGHNESS;
        o.sigma = STAINED_GLASS_ABSORPTION;
        o.maxThickness = GLASS_MAX_THICKNESS;
    }
    else if (o.opticalClass == RT_PATH_OPTICAL_ICE)
    {
        o.ior = ICE_IOR;
        o.roughness = ICE_ROUGHNESS;
        o.sigma = ICE_ABSORPTION;
        o.maxThickness = ICE_MAX_THICKNESS;
    }
    else if (o.opticalClass == RT_PATH_OPTICAL_FLOWING_WATER)
    {
        o.roughness = FLOWING_WATER_ROUGHNESS;
    }
    return o;
}

// Medium families for the exit-face check: source/flowing water are one medium, clear/stained
// glass are one medium, ice is its own. An exit face of another family is not crossed as air.
uint OpticalMediumFamily(uint opticalClass)
{
    if (opticalClass == RT_PATH_OPTICAL_WATER || opticalClass == RT_PATH_OPTICAL_FLOWING_WATER)
        return RT_PATH_OPTICAL_WATER;
    if (opticalClass == RT_PATH_OPTICAL_GLASS || opticalClass == RT_PATH_OPTICAL_STAINED_GLASS)
        return RT_PATH_OPTICAL_GLASS;
    if (opticalClass == RT_PATH_OPTICAL_ICE) return RT_PATH_OPTICAL_ICE;
    return RT_PATH_OPTICAL_UNKNOWN;
}

// Validate that the exit face's material row belongs to the medium entered at the primary hit.
// Sample just inside the translucent block (Pe + Ne * eps points back toward the incoming side);
// without a material grid/row keep the legacy single-interface fallback.
bool ExitMatchesPrimaryMedium(uint entryClass, float3 Pe, float3 Ne)
{
    float3 exitAlbedo;
    uint exitFlags = 0u;
    const bool hasExitBlock = LookupLabPbrAlbedo(Pe + Ne * 0.01, exitAlbedo, exitFlags);
    if (!hasExitBlock) return true;
    const DielectricOptics exitOptics = SelectDielectricOptics(exitFlags, true);
    return OpticalMediumFamily(entryClass) == OpticalMediumFamily(exitOptics.opticalClass);
}

float DielectricF0(float ior)
{
    const float r = (ior - 1.0) / (ior + 1.0);
    return r * r;
}

// Snell refraction for an incident direction I from a medium of relative eta toward the
// denser medium (eta = n_from/n_to; entering water from air is 1/1.33). N must face against I.
bool RefractDirection(float3 I, float3 N, float eta, out float3 T)
{
    const float cosI = saturate(-dot(N, I));
    const float k = 1.0 - eta * eta * (1.0 - cosI * cosI);
    if (k < 0.0)
    {
        T = float3(0.0, 0.0, 0.0);
        return false; // total internal reflection
    }
    T = normalize(eta * I + (eta * cosI - sqrt(k)) * N);
    return true;
}

// Exact unpolarised Fresnel reflectance for a dielectric interface. `eta = n_from / n_to`
// (entry air->glass is 1/1.5; exit glass->air is 1.5). Total internal reflection returns 1.
float DielectricFresnel(float eta, float cosI)
{
    const float cosTheta = saturate(cosI);
    const float sin2T = eta * eta * (1.0 - cosTheta * cosTheta);
    if (sin2T >= 1.0) return 1.0;
    const float cosT = sqrt(saturate(1.0 - sin2T));
    const float rs = (eta * cosTheta - cosT) / max(eta * cosTheta + cosT, 1e-5);
    const float rp = (cosTheta - eta * cosT) / max(cosTheta + eta * cosT, 1e-5);
    return saturate(0.5 * (rs * rs + rp * rp));
}

// Beer-Lambert absorption through a bounded medium slab. Distance is clamped to the medium's
// maximum path so a missing bottom face cannot create an unbounded black ray.
float3 AbsorbThrough(float3 radiance, float distance, float3 sigma, float maxThickness)
{
    const float d = clamp(distance, 0.0, maxThickness);
    return radiance * exp(-sigma * d);
}

float DistributionGgx(float ndoth, float alpha)
{
    const float a2 = alpha * alpha;
    const float denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    return a2 / max(RT_PATH_PI * denom * denom, 1e-8);
}

float SmithG1(float ndotv, float alpha)
{
    const float a2 = alpha * alpha;
    return (2.0 * max(ndotv, 0.0)) /
        max(ndotv + sqrt(a2 + (1.0 - a2) * ndotv * ndotv), 1e-8);
}

float SmithG2(float ndotv, float ndotl, float alpha)
{
    return SmithG1(ndotv, alpha) * SmithG1(ndotl, alpha);
}

float DirectSpecular(float3 N, float3 V, float3 L, float roughness, float f0)
{
    const float ndotl = saturate(dot(N, L));
    const float ndotv = saturate(dot(N, V));
    if (ndotl <= 0.0 || ndotv <= 0.0) return 0.0;
    const float3 H = normalize(V + L);
    const float ndoth = saturate(dot(N, H));
    const float vdoth = saturate(dot(V, H));
    const float alpha = max(roughness * roughness, 1e-4);
    const float D = DistributionGgx(ndoth, alpha);
    const float F = FresnelSchlick(f0, vdoth);
    const float G = SmithG2(ndotv, ndotl, alpha);
    return D * F * G / max(4.0 * ndotv * ndotl, 1e-6);
}

// Direct GGX lobe with the first-bounce Fresnel/F0 term removed. The primary specular signal
// emits this, and the Java composite multiplies the denoised specular bucket by the F0 guide.
// Secondary vertices keep `DirectSpecular` (their F0 belongs to the subsequent-bounce radiance).
float DirectSpecularWithoutF0(float3 N, float3 V, float3 L, float roughness)
{
    const float ndotl = saturate(dot(N, L));
    const float ndotv = saturate(dot(N, V));
    if (ndotl <= 0.0 || ndotv <= 0.0) return 0.0;
    const float3 H = normalize(V + L);
    const float ndoth = saturate(dot(N, H));
    const float alpha = max(roughness * roughness, 1e-4);
    const float D = DistributionGgx(ndoth, alpha);
    const float G = SmithG2(ndotv, ndotl, alpha);
    return D * G / max(4.0 * ndotv * ndotl, 1e-6);
}

float3 SampleCosineHemisphere(float3 N, float u1, float u2)
{
    const float r = sqrt(saturate(u1));
    const float phi = 2.0 * RT_PATH_PI * u2;
    const float x = r * cos(phi);
    const float y = r * sin(phi);
    const float z = sqrt(saturate(1.0 - u1));
    const float3 helper = (abs(N.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    const float3 T = normalize(cross(helper, N));
    const float3 B = cross(N, T);
    return normalize(T * x + B * y + N * z);
}

bool SampleGgxHalfVector(float3 N, float roughness, float u1, float u2, out float3 H)
{
    const float alpha = max(roughness * roughness, 1e-4);
    const float a2 = alpha * alpha;
    const float cosTheta = sqrt(saturate((1.0 - u1) / max(1.0 + (a2 - 1.0) * u1, 1e-6)));
    const float sinTheta = sqrt(saturate(1.0 - cosTheta * cosTheta));
    const float phi = 2.0 * RT_PATH_PI * u2;
    const float3 helper = (abs(N.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    const float3 T = normalize(cross(helper, N));
    const float3 B = cross(N, T);
    H = normalize(T * cos(phi) * sinTheta + B * sin(phi) * sinTheta + N * cosTheta);
    return cosTheta > 0.0;
}

// RedstonePBR 1.1.0: bounded LabPBR subsurface-scattering wrap for the sun's direct diffuse
// lobe only. `ndotl` is the raw dot(N, L); sss == 0 reduces exactly to saturate(ndotl), and
// the result stays in [0, 1]. Specular lobes keep the plain cosine.
float SubsurfaceWrappedNdotL(float ndotl, float sss)
{
    const float wrap = 0.10 * saturate(sss);
    return saturate((ndotl + wrap) / (1.0 + wrap));
}

// ---------------------------------------------------------------------------
// Direct lighting: next-event estimation at sampled sun direction + block lights
// ---------------------------------------------------------------------------
bool TraceShadow(float3 origin, float3 direction, float tmax, float atlasFootprintHint)
{
    PathPayload payload = MakePayload();
    payload.atlas_footprint = atlasFootprintHint;
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = 0.0;
    ray.TMax = max(tmax, 0.0);
    // No RAY_FLAG_FORCE_OPAQUE: cutout instances must reach CutoutAnyHit so transparent
    // texels do not block sun/local-light shadow rays. SOLID instances are opaque geometry.
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
             | RAY_FLAG_SKIP_CLOSEST_HIT_SHADER,
             0xFF, 0, 0, 0, ray, payload);
    return payload.t >= 0.0;
}

// Uniform-in-solid-angle direction inside the sun's angular cone. The cone is
// the area light's sampling PDF, not a visibility-only mask: the caller
// evaluates N.L, diffuse and GGX at this sampled direction L so terminator and
// glossy-highlight penumbrae follow the real integrand. (Using N.S and the
// centre-direction BRDF with only a scalar visibility fraction biases both.)
float3 SampleSunDirection(float3 S, float cosMax, float u1, float u2)
{
    if (cosMax >= 0.999999) return S;
    const float cosA = lerp(cosMax, 1.0, u1);
    const float sinA = sqrt(saturate(1.0 - cosA * cosA));
    const float phi = 2.0 * RT_PATH_PI * u2;
    const float3 helper = (abs(S.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
    const float3 T = normalize(cross(helper, S));
    const float3 B = cross(S, T);
    return normalize(S * cosA + (T * cos(phi) + B * sin(phi)) * sinA);
}

// Diffuse-only local block lights (the prototype does not spend rays on
// analytic GGX highlights from every grid light). Formula and grid are the
// existing rt_lighting.hlsl conventions.
float3 LocalBlockLight(float3 P, float3 N, float atlasFootprintHint, inout uint rng)
{
    float3 sum = float3(0.0, 0.0, 0.0);
    const uint total = (uint)max(Counts.y, 0.0);
    if (total == 0u) return sum;

    const int cells = max((int)LightParams.x, 1);
    const float cellSize = max(LightParams.y, 1.0);
    const uint cap = (uint)max(LightParams.z, 1.0);
    const uint indexBase = (uint)max(LightParams.w, 0.0);
    const float span = (float)cells * cellSize;
    const int3 c = (int3)floor((P - CameraPos.xyz + 0.5 * span) / cellSize);
    if (any(c < 0) || any(c >= cells)) return sum;

    const uint cell = (uint)((c.y * cells + c.z) * cells + c.x);
    const uint count = min(min(LightGrid[cell], cap), min(total, (uint)RT_PATH_LIGHT_MAX));
    [loop] for (uint i = 0u; i < count; ++i)
    {
        const uint li = LightGrid[indexBase + cell * cap + i];
        if (li >= total) continue;
        const float4 posRange = LightData[li * 2u + 0u];
        const float4 colInt = LightData[li * 2u + 1u];
        const float3 toL = posRange.xyz - P;
        const float d2 = dot(toL, toL);
        if (d2 <= 1e-8) continue;
        const float3 L = toL * rsqrt(d2);
        const float ndl = saturate(dot(N, L));
        if (ndl <= 0.0) continue;
        const float range = max(posRange.w, 0.5);
        const float w = saturate(1.0 - d2 / (range * range));
        const float att = (w * w) / (1.0 + d2);
        const float3 e = colInt.rgb * colInt.w * att * ndl;
        const float t = sqrt(d2) - 1e-3;
        if (t <= 0.0) continue;
        if (TraceShadow(P + N * RT_PATH_SHADOW_BIAS, L, t, atlasFootprintHint))
            sum += e;
    }
    return sum;
}

void AddDirect(float3 P, float3 N, float3 V, float3 albedo, float roughness,
               float3 f0, float ao, float sss, bool includeLocal, float atlasFootprintHint,
               inout uint rng, out float3 dDiffuse, out float3 dSpecular)
{
    dDiffuse = float3(0.0, 0.0, 0.0);
    dSpecular = float3(0.0, 0.0, 0.0);
    const float3 S = normalize(SunDirection.xyz);
    // SunIrradiance() is the irradiance the angular sun delivers perpendicular to
    // its rays (the existing directional-light energy unit). Sampling L over the
    // cone turns the old "fraction of a point sun" approximation into a proper
    // single-sample NEE estimator integrated over that cone; the PDF normalisation
    // is folded into the irradiance unit. SkyRadiance()'s visible sun disk is
    // defined as exactly this irradiance divided by the cone's projected solid
    // angle, so BSDF hits on the disk and this NEE term share one sun energy.
    const float3 sunIrradiance = SunIrradiance();
    const float cosMax = clamp(SunColor.w, -1.0, 1.0);
    // Consume RNG in an explicit order; HLSL does not guarantee argument
    // evaluation order.
    const float sunU1 = Rand(rng);
    const float sunU2 = Rand(rng);
    const float3 L = SampleSunDirection(S, cosMax, sunU1, sunU2);
    const float rawNdotL = dot(N, L);
    const float ndl = saturate(rawNdotL);
    const float ndlDiffuse = SubsurfaceWrappedNdotL(rawNdotL, sss);
    if (ndl > 0.0 || ndlDiffuse > 0.0)
    {
        const float3 shadowOrigin = P + N * RT_PATH_SHADOW_BIAS;
        if (TraceShadow(shadowOrigin, L,
                        max(PathParams.y, RT_PATH_TMAX_DEFAULT), atlasFootprintHint))
        {
            dDiffuse += albedo * (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;
            const float spec = DirectSpecular(N, V, L, roughness, f0.x);
            dSpecular += sunIrradiance * ndl * spec;
        }
    }
    if (includeLocal)
    {
        const float3 local = LocalBlockLight(P, N, atlasFootprintHint, rng);
        // Material AO attenuates local block-light diffuse only; direct sun and emission are
        // intentionally left unattenuated.
        dDiffuse += albedo * (1.0 / RT_PATH_PI) * local * saturate(ao);
    }
}

// Albedo-free primary NEE (AMD RR 1.2.1 denoising.md 5.1.1).
// Direct diffuse = irradiance/pi (no diffuse albedo). Direct specular = GGX lobe without F0.
// The first-bounce guide removed here (albedo, f0.x) is packed into the direct alpha side
// channel by EncodePrimaryGuide and re-applied after RR in Dx12PathTracePass.COMPOSITE_PS.
void AddDirectPrimary(float3 P, float3 N, float3 V, float roughness, float ao, float sss,
                      bool includeLocal, float atlasFootprintHint, inout uint rng,
                      out float3 dDiffuse, out float3 dSpecular)
{
    dDiffuse = float3(0.0, 0.0, 0.0);
    dSpecular = float3(0.0, 0.0, 0.0);
    const float3 S = normalize(SunDirection.xyz);
    const float3 sunIrradiance = SunIrradiance();
    const float cosMax = clamp(SunColor.w, -1.0, 1.0);
    const float sunU1 = Rand(rng);
    const float sunU2 = Rand(rng);
    const float3 L = SampleSunDirection(S, cosMax, sunU1, sunU2);
    const float rawNdotL = dot(N, L);
    const float ndl = saturate(rawNdotL);
    const float ndlDiffuse = SubsurfaceWrappedNdotL(rawNdotL, sss);
    if (ndl > 0.0 || ndlDiffuse > 0.0)
    {
        const float3 shadowOrigin = P + N * RT_PATH_SHADOW_BIAS;
        if (TraceShadow(shadowOrigin, L,
                        max(PathParams.y, RT_PATH_TMAX_DEFAULT), atlasFootprintHint))
        {
            dDiffuse += (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;
            dSpecular += sunIrradiance * ndl * DirectSpecularWithoutF0(N, V, L, roughness);
        }
    }
    if (includeLocal)
    {
        const float3 local = LocalBlockLight(P, N, atlasFootprintHint, rng);
        dDiffuse += (1.0 / RT_PATH_PI) * local * saturate(ao);
    }
}

// NRC-only diagnostic/fast path: primary NEE/direct shading is unused, but AddDirectPrimary
// consumes exactly two RNG draws for its sun-cone sample (LocalBlockLight draws none). Advance
// those two draws without tracing any shadow rays so the subsequent indirect-diffuse lobe choice,
// direction sample, bounce shading and throughput stay on the exact same RNG stream as the full
// four-signal path. This preserves the raw IndirectDiffuse estimator bit-for-bit.
void SkipDirectPrimaryRng(inout uint rng)
{
    rng = PcgNext(rng);
    rng = PcgNext(rng);
}

// ---------------------------------------------------------------------------
// P-022b: bounded secondary dielectric transport
// ---------------------------------------------------------------------------

// P-022c: conservative water-family culling for every WaterScene trace.
//
// `WaterBoundsMin.w == 0` (no water instances / no bounds) disables the family completely. With a
// valid AABB, a ray segment [origin + tmin*direction, origin + tmax*direction] that cannot touch
// the AABB is guaranteed to miss every water/glass/ice instance, so WaterScene is not traced.
// The slab test is inclusive at the box faces (a touching ray is traced) and falls back to
// "may hit" for any non-finite input or an invalid/inverted box, so it can only remove traces
// that provably miss. The CPU mirror is `WaterFamilyBounds::ray_may_hit` in path_trace.rs.
bool WaterRayMayHit(float3 origin, float3 direction, float tmin, float tmax)
{
    if (WaterBoundsMin.w < 0.5) return false;
    const float3 rawLo = WaterBoundsMin.xyz;
    const float3 rawHi = WaterBoundsMax.xyz;
    // Conservative fallback: never cull when the inputs cannot be proven finite/ordered.
    if (any(isnan(origin)) || any(isinf(origin)) || any(isnan(direction)) || any(isinf(direction))
        || any(isnan(rawLo)) || any(isinf(rawLo)) || any(isnan(rawHi)) || any(isinf(rawHi))
        || isnan(tmin) || isinf(tmin) || isnan(tmax) || isinf(tmax) || any(rawLo > rawHi))
        return true;
    const float3 lo = rawLo - RT_PATH_WATER_BOUNDS_EPSILON;
    const float3 hi = rawHi + RT_PATH_WATER_BOUNDS_EPSILON;
    float tNear = max(tmin, 0.0);
    float tFar = tmax;
    if (tNear > tFar) return false;
    [unroll] for (int axis = 0; axis < 3; ++axis)
    {
        const float o = origin[axis];
        const float d = direction[axis];
        if (abs(d) < 1e-12)
        {
            // Effectively parallel to this slab: cull only when the whole (tiny) motion range on
            // this axis stays outside the slab. Any overflow takes the conservative branch.
            const float o0 = o + d * tNear;
            const float o1 = o + d * tFar;
            if (!isfinite(o0) || !isfinite(o1)) return true;
            if (max(o0, o1) < lo[axis] || min(o0, o1) > hi[axis]) return false;
        }
        else
        {
            const float invD = 1.0 / d;
            const float t0 = (lo[axis] - o) * invD;
            const float t1 = (hi[axis] - o) * invD;
            tNear = max(tNear, min(t0, t1));
            tFar = min(tFar, max(t0, t1));
            if (tNear > tFar) return false;
        }
    }
    return tNear <= tFar;
}

// Effective upper end of a water candidate segment: when Scene already hit opaque geometry at
// `opaque.t`, a water hit can only win if it is strictly nearer (`water.t < opaque.t`), so the
// slab test only needs [tmin, opaque.t]. A tie loses to the opaque hit and remains traced, so
// cutting the segment at opaque.t is conservative. A non-finite/negative opaque distance keeps
// the original tmax.
float WaterTraceTMax(float tmax, PathPayload opaque)
{
    return (opaque.instance != 0u && opaque.t >= 0.0) ? min(tmax, opaque.t) : tmax;
}

// Trace both TLAS families for one secondary ray. Scene keeps its SOLID/CUTOUT and proxy
// families (the cutout AnyHit is unchanged), and WaterScene supplies the layer-2 dielectric
// family. A tie keeps the opaque hit, matching the primary selection rule. Return true when the
// nearer hit belongs to WaterScene; the caller then shades it through ShadeDielectricSecondary.
bool TraceSecondaryNearest(float3 origin, float3 direction, float tmin, float tmax,
                           float atlasFootprintHint, out PathPayload opaque, out PathPayload water)
{
    opaque = MakePayload();
    opaque.atlas_footprint = atlasFootprintHint;
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = tmin;
    ray.TMax = tmax;
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
             0xFF, 0, 0, 0, ray, opaque);

    water = MakePayload();
    water.atlas_footprint = atlasFootprintHint;
    // Cull the water family when it is absent/empty or the segment cannot reach its conservative
    // AABB, or when the opaque distance already rules out a strictly nearer water hit. A skipped
    // trace leaves `water.instance == 0`, exactly like a miss.
    if (WaterRayMayHit(origin, direction, tmin, WaterTraceTMax(tmax, opaque)))
    {
        TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                 0xFF, 0, 0, 0, ray, water);
    }
    return water.instance != 0u && (opaque.instance == 0u || water.t < opaque.t);
}

// Opaque/sky background for one secondary dielectric branch. This deliberately traces only
// Scene: the secondary ray has already spent its one bounded dielectric event, so it must not
// recurse into WaterScene. SUN/local-light NEE, proxy shading, atlas/LabPBR material resolution
// and cutout AnyHit stay on the same shared helpers as every other opaque hit.
float3 TraceOpaqueSecondaryRadiance(float3 origin, float3 direction, float tmin, float tmax,
                                    float originFootprint, inout uint rng)
{
    PathPayload hit = MakePayload();
    hit.atlas_footprint = originFootprint;
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = tmin;
    ray.TMax = tmax;
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
             0xFF, 0, 0, 0, ray, hit);
    if (hit.instance == 0u) return SkyRadiance(direction);

    const float3 H = origin + direction * hit.t;
    const HitAttributesSample attributes = SampleHitAttributes(
        hit.instance, hit.primitive_index, hit.barycentrics, false);
    float3 N = ResolveHitNormal(attributes, H, direction, BlockFaceNormal(H, direction));
    float3 albedo;
    float roughness;
    float3 f0;
    float3 emission;
    LabPbrExtras extras;
    const float footprint = originFootprint + hit.t * AtlasCameraPixelAngle();
    ResolveHitSurface(H, hit.instance, attributes, footprint, N, albedo, roughness, f0,
                      emission, extras);
    float3 dd;
    float3 ds;
    AddDirect(H, N, -direction, albedo, roughness, f0, extras.ao, extras.sss, true, footprint,
              rng, dd, ds);
    return dd + ds + emission;
}

// Resolve one secondary dielectric hit completely (entry Fresnel split, reflected branch,
// transmitted branch with bounded same-family exit/TIR loop and Beer-Lambert absorption). This
// returns full radiance, unlike the primary-water branch whose entry F / (1-F) is carried in the
// RR first-bounce guide. Both branches end in TraceOpaqueSecondaryRadiance (Scene/sky only), so
// each secondary ray resolves at most one new dielectric interface; RT_PATH_DIELECTRIC_MAX_EXIT
// bounds the exit probes and there is no recursive dielectric entry.
float3 ShadeDielectricSecondary(float3 origin, float3 direction, float tmax, PathPayload wet,
                                float originFootprint, inout uint rng)
{
    const float3 P = origin + direction * wet.t;
    const HitAttributesSample wetAttributes = SampleHitAttributes(
        wet.instance, wet.primitive_index, wet.barycentrics, true);
    const float3 N = ResolveHitNormal(wetAttributes, P, direction, BlockFaceNormal(P, direction));
    float3 blockAlbedo;
    uint blockFlags = 0u;
    const bool hasBlock = LookupLabPbrAlbedo(P - N * 0.01, blockAlbedo, blockFlags);
    const DielectricOptics optics = SelectDielectricOptics(blockFlags, hasBlock);
    const float ior = optics.ior;
    const float pixelAngle = AtlasCameraPixelAngle();
    const float wetFootprint = originFootprint + wet.t * pixelAngle;
    const float cosI = saturate(dot(N, -direction));
    const float F = clamp(DielectricFresnel(1.0 / ior, cosI), 0.0, 1.0);

    // Reflected branch: class-roughness GGX perturbation matches the primary reflection lobe.
    float3 R = reflect(direction, N);
    if (optics.roughness > 0.0)
    {
        const float ru1 = Rand(rng);
        const float ru2 = Rand(rng);
        float3 Hr;
        if (SampleGgxHalfVector(N, optics.roughness, ru1, ru2, Hr))
        {
            const float3 sampledR = reflect(direction, Hr);
            if (dot(sampledR, N) > 0.0) R = sampledR;
        }
    }
    const float3 reflected = TraceOpaqueSecondaryRadiance(
        P + N * RT_PATH_BIAS, R, 1e-3, tmax, wetFootprint, rng);
    float3 radiance = F * reflected;

    // Transmitted branch: refract into the entered medium, then follow at most
    // RT_PATH_DIELECTRIC_MAX_EXIT same-family exit/TIR faces in WaterScene.
    float3 T;
    if (RefractDirection(direction, N, 1.0 / ior, T))
    {
        float3 exitOrigin = P - N * RT_PATH_BIAS;
        float3 exitDirection = T;
        float exitDistance = 0.0;
        bool exited = false;
        bool blockedByOtherMedium = false;
        bool loopCompleted = true;
        float exitTransmission = 1.0;
        [loop] for (int internalBounce = 0;
                    internalBounce < RT_PATH_DIELECTRIC_MAX_EXIT; ++internalBounce)
        {
            PathPayload exitHit = MakePayload();
            RayDesc er;
            er.Origin = exitOrigin;
            er.Direction = exitDirection;
            er.TMin = 1e-3;
            er.TMax = tmax;
            // A segment that cannot touch the conservative water family AABB is a guaranteed
            // WaterScene miss; a skipped trace keeps `exitHit.instance == 0`.
            if (WaterRayMayHit(exitOrigin, exitDirection, er.TMin, er.TMax))
            {
                TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                         0xFF, 0, 0, 0, er, exitHit);
            }
            if (exitHit.instance == 0u)
            {
                loopCompleted = false;
                break;
            }
            const float3 Pe = exitOrigin + exitDirection * exitHit.t;
            exitDistance += exitHit.t;
            const HitAttributesSample exitAttributes = SampleHitAttributes(
                exitHit.instance, exitHit.primitive_index, exitHit.barycentrics, true);
            const float3 Ne = ResolveHitNormal(
                exitAttributes, Pe, exitDirection, BlockFaceNormal(Pe, exitDirection));
            if (!ExitMatchesPrimaryMedium(optics.opticalClass, Pe, Ne))
            {
                blockedByOtherMedium = true;
                loopCompleted = false;
                break;
            }
            float3 T2;
            if (RefractDirection(exitDirection, Ne, ior, T2))
            {
                const float cosExit = saturate(dot(Ne, -exitDirection));
                const float exitF = clamp(DielectricFresnel(ior, cosExit), 0.0, 1.0);
                exitOrigin = Pe - Ne * RT_PATH_BIAS;
                exitDirection = T2;
                exitTransmission = 1.0 - exitF;
                exited = true;
                loopCompleted = false;
                break;
            }
            else
            {
                exitOrigin = Pe + Ne * RT_PATH_BIAS;
                exitDirection = reflect(exitDirection, Ne);
            }
        }
        if (loopCompleted || blockedByOtherMedium)
            exitTransmission = 0.0;
        if (!exited && exitDistance <= 0.0)
            exitDistance = optics.maxThickness;

        if (exitTransmission > 0.0)
        {
            float3 transmitted = TraceOpaqueSecondaryRadiance(
                exitOrigin, exitDirection, 1e-3, tmax,
                wetFootprint + exitDistance * pixelAngle, rng);
            transmitted = AbsorbThrough(transmitted, exitDistance, optics.sigma,
                                        optics.maxThickness);
            radiance += (1.0 - F) * exitTransmission * transmitted;
        }
    }
    return radiance;
}

// ---------------------------------------------------------------------------
// Ray-gen
// ---------------------------------------------------------------------------
[shader("raygeneration")]
void PathTraceRayGen()
{
    const uint2 pix = DispatchRaysIndex().xy;
    const uint2 dims = DispatchRaysDimensions().xy;
    if (pix.x >= dims.x || pix.y >= dims.y) return;

    const float2 ndc = float2((float(pix.x) + 0.5) * Viewport.z * 2.0 - 1.0,
                              1.0 - (float(pix.y) + 0.5) * Viewport.w * 2.0);
    const float3 rayOrigin = CameraPos.xyz;
    // Use the exact same jittered/bobbed inverse view-projection as the raster capture.
    // NDC z=1 is the reversed-Z near plane; the direction from the camera is the ray. This
    // registers path-trace primary hits to the raster depth/MV guides and RR jitterOffsets
    // through dynamic FOV, view bob and FSR4 subpixel jitter (the old raw option-FOV basis did not).
    const float4 worldH = mul(CameraInvViewProj, float4(ndc, 1.0, 1.0));
    const float3 primary = normalize(worldH.xyz / max(worldH.w, 1e-6) - rayOrigin);
    const float tmax = max(PathParams.y, RT_PATH_TMAX_DEFAULT);
    const float pixelAngle = AtlasCameraPixelAngle();

    uint rng = (uint)pix.x * 1973u + (uint)pix.y * 9277u
        + (uint)max(CameraForward.w, 0.0) * 26699u
        + (uint)max(PathParams.w, 0.0) * 314159u + 0x9E3779B9u;
    rng = PcgNext(rng);

    // Trace the opaque and translucent TLASes independently and keep the nearer
    // surface. The main TLAS excludes layer-2, so this is also the water mask. Dynamic
    // entity/particle proxy cubes are instances of the main TLAS (P-021b), so they arrive here
    // as ordinary opaque nearest hits with no separate analytic pass and no double hits.
    PathPayload opaque = MakePayload();
    RayDesc ray;
    ray.Origin = rayOrigin;
    ray.Direction = primary;
    ray.TMin = 0.01;
    ray.TMax = tmax;
    // Cutout alpha is resolved by CutoutAnyHit before the nearest hit is committed.
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
             0xFF, 0, 0, 0, ray, opaque);

    PathPayload wet = MakePayload();
    // Skip the primary water trace for an absent/empty family, for a ray whose segment cannot
    // touch the conservative water-family AABB, or when opaque geometry is already nearer than
    // the water family could be (a tie keeps the opaque hit). Semantics are unchanged: a skipped
    // trace has instance == 0, the same as a Miss.
    if (WaterRayMayHit(ray.Origin, ray.Direction, ray.TMin, WaterTraceTMax(ray.TMax, opaque)))
    {
        TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                 0xFF, 0, 0, 0, ray, wet);
    }

    const bool opaqueHit = opaque.instance != 0u;
    const bool waterHit = wet.instance != 0u;
    const bool nrcOnly = NrcOnlySignalMode();
    if (!opaqueHit && !waterHit)
    {
        // Primary sky: the same SkyRadiance() the secondary lookups use, in the
        // diffuse-background slot. DirectDiffuse.rgb carries the sky and the direct alphas
        // stay 0 (payload 0 = sky/uncovered), so the preview composite keeps the carrier for
        // this pixel and a linear-HDR background consumer can add .rgb directly, without an
        // albedo reapply. The firefly clamp bounds the sun disk just like every surface signal.
        const float firefly = max(PathParams.z, 1.0);
        const float3 sky = min(max(SkyRadiance(primary), 0.0), float3(firefly, firefly, firefly));
        const float4 zero = float4(0.0, 0.0, 0.0, 0.0);
        // NRC-only: DirectDiffuse.rgb has no NRC/emission consumer; keep only zero guide alphas
        // so the legacy fallback guide still decodes this pixel as sky. Full mode keeps sky.
        if (nrcOnly)
            OutDirectDiffuse[pix] = zero;
        else
            OutDirectDiffuse[pix] = float4(sky, 0.0);
        OutIndirectDiffuse[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);
        OutDirectSpecular[pix] = zero;
        if (!nrcOnly)
            OutIndirectSpecular[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);
        OutGuideNormal[pix] = zero;
        OutGuideAlbedo[pix] = zero;
        OutPrimaryGuide[pix] = zero;
        OutPrimaryEmission[pix] = zero;
        if (!nrcOnly)
        {
            // RR does not treat the sky as an uncovered sentinel: use the same neutral guide the
            // shared G-buffer writes (up normal, roughness 1, white diffuse, F0 0.02).
            OutRRGuideNormal[pix] = RRGuideNormal(float3(0.0, 1.0, 0.0), 1.0,
                                                  RT_PATH_RR_MATERIAL_OPAQUE);
            OutRRGuideDiffuse[pix] = float4(1.0, 1.0, 1.0, 1.0);
            OutRRGuideSpecular[pix] = RRGuideAlbedo(float3(
                RT_PATH_RR_SKY_SPECULAR_F0, RT_PATH_RR_SKY_SPECULAR_F0,
                RT_PATH_RR_SKY_SPECULAR_F0));
        }
        return;
    }
    const bool useWater = waterHit && (!opaqueHit || wet.t < opaque.t);
    const float primaryT = useWater ? wet.t : opaque.t;
    const uint primaryInstance = useWater ? wet.instance : opaque.instance;
    float3 P = rayOrigin + primary * primaryT;
    float3 N;
    float3 albedo;
    float roughness;
    float3 f0;
    float3 emission;
    LabPbrExtras primaryExtras;
    float3 directDiffuse = float3(0.0, 0.0, 0.0);
    float3 directSpecular = float3(0.0, 0.0, 0.0);
    // Primary baked brightness/light-map attenuation (1.0 when attributes are absent).
    float primaryAttenuation = 1.0;
    // First-bounce reflectance removed from the four signals and packed into the direct alphas.
    // `primarySpecularF0` is the scalar channel of the legacy in-band payload / u6 alpha (f0.x for
    // opaque hits, the interface Fresnel F for dielectrics); `primarySpecularF0RGB` is the full
    // coloured F0 written sqrt-encoded to the RR specular guide u9 and re-applied by the preview.
    float3 primaryDiffuseAlbedo = float3(0.0, 0.0, 0.0);
    float primarySpecularF0 = 0.0;
    float3 primarySpecularF0RGB = float3(0.0, 0.0, 0.0);
    // First-continuation ray hit distance for the indirect signal alphas. A miss / no
    // continuation is FP16 max (65504), matching the RR sample; a hit writes next.t.
    float firstContinuationDistance = RT_PATH_RR_HIT_DISTANCE_MISS;
    // World-space screen-pixel footprint at the current shading vertex. It is the AnyHit
    // origin footprint for the next ray from this vertex, and secondary-hit LODs grow it by
    // `hitDistance * pixelAngle` along the ray (primary AnyHit uses the ray-cone-only branch).
    float surfaceFootprint = 0.0;
    if (useWater)
    {
        // P-022a primary dielectric transport. The explicit optical class in material flags
        // bits 4..7 selects IOR/roughness/absorption/thickness; the real geometric face normal
        // comes from the layer-2 hit attributes and falls back to BlockFaceNormal (never +Y).
        // Entry is split by exact dielectric Fresnel F into reflection and (1-F) transmission;
        // the exit is found through the same medium family with a bounded TIR/exit loop and
        // the transmitted radiance is multiplied by (1 - F_exit) and Beer-Lambert absorption.
        // Secondary water/glass and exit internal reflection remain outside this slice.
        const HitAttributesSample waterAttributes = SampleHitAttributes(
            wet.instance, wet.primitive_index, wet.barycentrics, true);
        const float3 waterFallback = BlockFaceNormal(P, primary);
        N = ResolveHitNormal(waterAttributes, P, primary, waterFallback);
        surfaceFootprint = AtlasPrimaryFootprint(primary, N, primaryT);
        float3 blockAlbedo;
        uint blockFlags = 0u;
        // Sample just inside the entered block so a face exactly on an integer boundary looks
        // up the translucent medium instead of the air/opaque block on the other side.
        const bool hasBlock = LookupLabPbrAlbedo(P - N * 0.01, blockAlbedo, blockFlags);
        const DielectricOptics optics = SelectDielectricOptics(blockFlags, hasBlock);
        const float ior = optics.ior;
        const float3 sigma = optics.sigma;
        const float maxThickness = optics.maxThickness;
        const float cosI = saturate(dot(N, -primary));
        const float F = clamp(DielectricFresnel(1.0 / ior, cosI), 0.0, 1.0);
        // First-interface reflectance is the first-bounce guide: the reflection signal carries
        // the reflected radiance without F, the transmission signal the transmitted radiance
        // without (1-F). Re-applying (F, 1-F) after RR reproduces the Fresnel split exactly.
        primaryDiffuseAlbedo = float3(1.0 - F, 1.0 - F, 1.0 - F);
        primarySpecularF0 = F;
        primarySpecularF0RGB = float3(F, F, F);
        // NRC-only: primary water/glass/ice reflection and transmission rays only feed the
        // direct-specular/direct-diffuse buckets (RR bypassed, guided modulation off) and are not
        // part of the raw IndirectDiffuse signal (this slice writes zero for dielectric primary).
        // Skip both secondary transport blocks; the shared water-exit writes below keep the NRC
        // guides, dedicated preview guide, legacy guide alphas and emission covered-alpha marker.
        if (!nrcOnly)
        {
        // Reflection ray into both TLAS families. The class roughness perturbs the mirror
        // direction with a GGX half-vector (water is nearly a mirror; ice is noticeably rough).
        // A nearer WaterScene hit resolves one secondary dielectric event; an opaque hit keeps
        // the exact existing opaque shading path.
        {
            float3 R = reflect(primary, N);
            if (optics.roughness > 0.0)
            {
                const float ru1 = Rand(rng);
                const float ru2 = Rand(rng);
                float3 Hr;
                if (SampleGgxHalfVector(N, optics.roughness, ru1, ru2, Hr))
                {
                    const float3 sampledR = reflect(primary, Hr);
                    if (dot(sampledR, N) > 0.0) R = sampledR;
                }
            }
            PathPayload rp = MakePayload();
            PathPayload rw = MakePayload();
            RayDesc rr;
            rr.Origin = P + N * RT_PATH_BIAS;
            rr.Direction = R;
            rr.TMin = 1e-3;
            rr.TMax = tmax;
            const bool reflectionHitsWater = TraceSecondaryNearest(
                rr.Origin, rr.Direction, rr.TMin, rr.TMax, surfaceFootprint, rp, rw);
            float3 radiance;
            if (reflectionHitsWater)
            {
                radiance = ShadeDielectricSecondary(
                    rr.Origin, rr.Direction, tmax, rw, surfaceFootprint, rng);
            }
            else if (rp.instance != 0u)
            {
                const float3 Pr = rr.Origin + R * rp.t;
                const HitAttributesSample reflectionAttributes = SampleHitAttributes(
                    rp.instance, rp.primitive_index, rp.barycentrics, false);
                float3 Nr = ResolveHitNormal(
                    reflectionAttributes, Pr, R, BlockFaceNormal(Pr, R));
                float3 albR, f0R, emR;
                float roughR;
                LabPbrExtras extrasR;
                const float reflectionFootprint = surfaceFootprint + rp.t * pixelAngle;
                ResolveHitSurface(Pr, rp.instance, reflectionAttributes, reflectionFootprint, Nr,
                                  albR, roughR, f0R, emR, extrasR);
                float3 ddR, dsR;
                AddDirect(Pr, Nr, -R, albR, roughR, f0R, extrasR.ao, extrasR.sss, true,
                          reflectionFootprint, rng, ddR, dsR);
                radiance = ddR + dsR + emR;
            }
            else
            {
                radiance = SkyRadiance(R);
            }
            directSpecular += radiance;
        }

        // Refracted ray from just inside the medium. Find an exit face in the same optical
        // medium family in WaterScene; TIR faces are reflected and retried up to
        // RT_PATH_DIELECTRIC_MAX_EXIT iterations. An unrelated medium family or an exhausted
        // TIR loop is not treated as air: that transmitted path contributes zero radiance.
        float3 T;
        if (RefractDirection(primary, N, 1.0 / ior, T))
        {
            float3 exitOrigin = P - N * RT_PATH_BIAS;
            float3 exitDirection = T;
            float exitDistance = 0.0;
            bool exited = false;
            bool blockedByOtherMedium = false;
            bool loopCompleted = true;
            float exitTransmission = 1.0;
            [loop] for (int internalBounce = 0;
                        internalBounce < RT_PATH_DIELECTRIC_MAX_EXIT; ++internalBounce)
            {
                PathPayload exitHit = MakePayload();
                RayDesc er;
                er.Origin = exitOrigin;
                er.Direction = exitDirection;
                er.TMin = 1e-3;
                er.TMax = tmax;
                if (WaterRayMayHit(exitOrigin, exitDirection, er.TMin, er.TMax))
                {
                    TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                             0xFF, 0, 0, 0, er, exitHit);
                }
                if (exitHit.instance == 0u)
                {
                    loopCompleted = false;
                    break;
                }
                const float3 Pe = exitOrigin + exitDirection * exitHit.t;
                exitDistance += exitHit.t;
                const HitAttributesSample exitAttributes = SampleHitAttributes(
                    exitHit.instance, exitHit.primitive_index, exitHit.barycentrics, true);
                // Faces against the inside ray, matching BlockFaceNormal's convention.
                const float3 Ne = ResolveHitNormal(
                    exitAttributes, Pe, exitDirection, BlockFaceNormal(Pe, exitDirection));
                if (!ExitMatchesPrimaryMedium(optics.opticalClass, Pe, Ne))
                {
                    blockedByOtherMedium = true;
                    loopCompleted = false;
                    break;
                }
                float3 T2;
                if (RefractDirection(exitDirection, Ne, ior, T2))
                {
                    const float cosExit = saturate(dot(Ne, -exitDirection));
                    const float exitF = clamp(DielectricFresnel(ior, cosExit), 0.0, 1.0);
                    // Exit into the less-dense exterior: offset to the outward side (-Ne).
                    exitOrigin = Pe - Ne * RT_PATH_BIAS;
                    exitDirection = T2;
                    exitTransmission = 1.0 - exitF;
                    exited = true;
                    loopCompleted = false;
                    break;
                }
                else
                {
                    // Total internal reflection at the exit face: stay inside with the reflected
                    // direction and try the next exit face.
                    exitOrigin = Pe + Ne * RT_PATH_BIAS;
                    exitDirection = reflect(exitDirection, Ne);
                }
            }
            if (loopCompleted || blockedByOtherMedium)
                exitTransmission = 0.0;
            if (!exited && exitDistance <= 0.0)
                exitDistance = maxThickness;

            if (exitTransmission > 0.0)
            {
                PathPayload tp = MakePayload();
                PathPayload tw = MakePayload();
                RayDesc tr;
                tr.Origin = exitOrigin;
                tr.Direction = exitDirection;
                tr.TMin = 1e-3;
                tr.TMax = tmax;
                const bool transmissionHitsWater = TraceSecondaryNearest(
                    tr.Origin, tr.Direction, tr.TMin, tr.TMax, surfaceFootprint, tp, tw);
                float3 radiance;
                if (transmissionHitsWater)
                {
                    radiance = ShadeDielectricSecondary(
                        tr.Origin, tr.Direction, tmax, tw, surfaceFootprint, rng);
                }
                else if (tp.instance != 0u)
                {
                    const float3 Pt = tr.Origin + exitDirection * tp.t;
                    const HitAttributesSample transmissionAttributes = SampleHitAttributes(
                        tp.instance, tp.primitive_index, tp.barycentrics, false);
                    float3 Nt = ResolveHitNormal(
                        transmissionAttributes, Pt, exitDirection, BlockFaceNormal(Pt, exitDirection));
                    float3 albT, f0T, emT;
                    float roughT;
                    LabPbrExtras extrasT;
                    const float transmissionFootprint = surfaceFootprint + tp.t * pixelAngle;
                    ResolveHitSurface(Pt, tp.instance, transmissionAttributes,
                                      transmissionFootprint, Nt, albT, roughT, f0T, emT,
                                      extrasT);
                    float3 ddT, dsT;
                    AddDirect(Pt, Nt, -exitDirection, albT, roughT, f0T, extrasT.ao, extrasT.sss,
                              true, transmissionFootprint, rng, ddT, dsT);
                    radiance = ddT + dsT + emT;
                }
                else
                {
                    radiance = SkyRadiance(exitDirection);
                }
                radiance = AbsorbThrough(radiance, exitDistance, sigma, maxThickness);
                radiance *= exitTransmission;
                directDiffuse += radiance;
            }
        }
        }

        float waterGuideLow;
        float waterGuideHigh;
        EncodePrimaryGuide(primaryDiffuseAlbedo, primarySpecularF0, waterGuideLow, waterGuideHigh);
        WritePrimaryGuide(pix, primaryDiffuseAlbedo, primarySpecularF0);
        OutDirectDiffuse[pix] = float4(min(max(directDiffuse, 0.0), float3(64.0, 64.0, 64.0)), waterGuideLow);
        OutDirectSpecular[pix] = float4(min(max(directSpecular, 0.0), float3(64.0, 64.0, 64.0)), waterGuideHigh);
        OutIndirectDiffuse[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);
        if (!nrcOnly)
            OutIndirectSpecular[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);
        // Dielectric primary guide: the interface normal; the diffuse-side (1-F) interface
        // reflectance and optical-class roughness stand in for the diffuse albedo/roughness the
        // NRC input expects (water's indirect signal is zero in this slice).
        OutGuideNormal[pix] = float4(N, 1.0);
        OutGuideAlbedo[pix] = float4(saturate(primaryDiffuseAlbedo), saturate(optics.roughness));
        if (!nrcOnly)
        {
            // Path-primary RR guides for the dielectric entry: the interface normal/roughness,
            // the (1-F) diffuse-side and F specular-side first-interface reflectance in sqrt
            // encoding.
            OutRRGuideNormal[pix] = RRGuideNormal(N, optics.roughness, RT_PATH_RR_MATERIAL_WATER);
            OutRRGuideDiffuse[pix] = RRGuideAlbedo(primaryDiffuseAlbedo);
            // Full RGB specular guide: the dielectric entry Fresnel F is neutral (replicated), so
            // this is the same texel as the old scalar form for water/glass/ice.
            OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);
        }
        // The entry interface itself is not emissive; reflected/transmitted secondary emission
        // remains part of the RR signals above and is not primary emission.
        OutPrimaryEmission[pix] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }
    // Path-primary guides captured before any continuation vertex overwrites N/albedo/roughness.
    float3 primaryGuideNormal = N;
    float3 primaryGuideAlbedo = float3(0.0, 0.0, 0.0);
    float primaryGuideRoughness = 0.0;
    float primaryGuideMaterialType = RT_PATH_RR_MATERIAL_OPAQUE;
    {
        // Primary opaque/terrain OR dynamic proxy cube hit. `primaryAttributes.proxy` selects the
        // flat proxy branch inside ResolveHitSurface; the box face normal comes from the proxy
        // face record (ResolveHitNormal), and proxies never sample the block atlas/LabPBR maps.
        const HitAttributesSample primaryAttributes = SampleHitAttributes(
            primaryInstance, opaque.primitive_index, opaque.barycentrics, false);
        N = ResolveHitNormal(primaryAttributes, P, primary, BlockFaceNormal(P, primary));
        surfaceFootprint = AtlasPrimaryFootprint(primary, N, primaryT);
        ResolveHitSurface(P, primaryInstance, primaryAttributes, surfaceFootprint, N, albedo,
                          roughness, f0, emission, primaryExtras);
        // Opt-in raw `_s` probe: replace the opaque primary hit's emission RGB with the exact
        // raw sidecar sample (or one of its channels) for the `DX12_PT_EMISSION_DEBUG` view.
        // Off by default; proxies/unbound sidecars produce black. The covered-hit alpha written
        // to u10 below stays 1.0, because the Java preview uses u10 alpha as its sky sentinel.
        if (LabPbrDebugMode() != 0u)
        {
            bool specularValid;
            const float4 raw = LabPbrSampleSpecularSidecar(primaryAttributes, surfaceFootprint,
                                                           specularValid);
            const uint debugMode = LabPbrDebugMode();
            float3 probe = float3(0.0, 0.0, 0.0);
            if (specularValid)
            {
                if (debugMode == RT_PATH_LABPBR_DEBUG_ALPHA)
                {
                    // Alpha mode reads the dedicated t14 emissive atlas R channel when it is
                    // bound (the reliable path); the sampled `_s` alpha is only the fallback
                    // for atlases uploaded without the derived emissive atlas.
                    bool emissiveValid;
                    const float4 emissiveRaw = LabPbrSampleEmissiveSidecar(
                        primaryAttributes, surfaceFootprint, emissiveValid);
                    probe = emissiveValid ? emissiveRaw.rrr : raw.aaa;
                }
                else if (debugMode == RT_PATH_LABPBR_DEBUG_METAL) probe = raw.ggg;
                else if (debugMode == RT_PATH_LABPBR_DEBUG_RGB) probe = raw.rgb;
            }
            emission = probe;
        }
        // Capture the path-primary shading normal (after LabPBR `_n` perturbation) and the
        // resolved linear albedo/roughness for the NRC bridge guide (u4/u5).
        primaryGuideNormal = N;
        primaryGuideAlbedo = albedo;
        primaryGuideRoughness = roughness;
        primaryGuideMaterialType = PrimaryRRMaterialType(P, primaryAttributes);
        // Proxy face records carry lightmap/brightness = 1.0, so this is 1.0 for proxies too.
        primaryAttenuation = HitAttributeAttenuation(primaryAttributes);
    }
    primaryDiffuseAlbedo = albedo;
    // Legacy scalar guide (u6 alpha / in-band payload): keep f0.x exactly as before so the
    // fallback preview is unchanged. The full coloured F0 (LoadMaterial/ApplyLabPbrTextures
    // already lerp f0 toward the block albedo for LabPBR metals) goes to the RGB specular guide
    // u9, which both RR and the full-primary/guided preview consume.
    primarySpecularF0 = f0.x;
    primarySpecularF0RGB = f0;
    // Primary emission is additive and must not be multiplied by the first-bounce guide after
    // RR, so it is intentionally not added to any RR signal (see the header comment). Capture
    // the resolved terrain/LabPBR or proxy emission for the dedicated additive u10 channel.
    const float3 primaryEmission = min(max(emission, 0.0),
        float3(RT_PATH_PRIMARY_EMISSION_MAX, RT_PATH_PRIMARY_EMISSION_MAX,
               RT_PATH_PRIMARY_EMISSION_MAX));
    if (nrcOnly)
    {
        // DirectDiffuse/DirectSpecular are not read by NRC, the default passthrough preview or
        // emission. Skip the primary sun/local shadow rays and direct BRDF work while consuming
        // the same two RNG draws so the indirect estimator below is unchanged.
        SkipDirectPrimaryRng(rng);
    }
    else
    {
        AddDirectPrimary(P, N, -primary, roughness, primaryExtras.ao, primaryExtras.sss, true,
                         surfaceFootprint, rng, directDiffuse, directSpecular);
        directDiffuse *= primaryAttenuation;
        directSpecular *= primaryAttenuation;
    }

    float3 indirectDiffuse = float3(0.0, 0.0, 0.0);
    float3 indirectSpecular = float3(0.0, 0.0, 0.0);
    // Material AO is a diffuse-visibility approximation: it must not dim primary indirect
    // specular/reflection/transmission throughput. The primary diffuse indirect lobe is
    // attenuated once after the path loop; continuation vertices apply their own AO/SSS
    // through ResolveHitSurface and AddDirect.
    const float primaryAO = primaryExtras.ao;
    float3 throughput = float3(1.0, 1.0, 1.0);
    float3 V = -primary;
    bool specularOnly = useWater;
    int firstLobe = 0; // 0 = diffuse, 1 = specular
    const int maxBounces = clamp((int)PathParams.x, 0, 4);

    [loop] for (int bounce = 0; bounce < maxBounces; ++bounce)
    {
        // Choose one continuation lobe. At bounce 0 this choice defines which
        // indirect signal owns the whole rest of the path.
        const float ndotv = saturate(dot(N, V));
        float pSpec = clamp(FresnelSchlick(f0.x, ndotv), SurfaceParams.z, SurfaceParams.w);
        if (specularOnly || albedo.r + albedo.g + albedo.b <= 1e-5)
            pSpec = 1.0;
        if (pSpec <= 0.0) pSpec = 1e-4;
        const bool chooseSpecular = (Rand(rng) < pSpec);
        const int lobe = chooseSpecular ? 1 : 0;
        if (bounce == 0) firstLobe = lobe;
        if (bounce == 0 && nrcOnly && chooseSpecular)
        {
            // Bounce-0 lobe probability is kept exactly. A specular-first path contributes only
            // to IndirectSpecular, which has no consumer in NRC-only mode, so stop before its GGX
            // sample/continuation. Diffuse-first paths keep the identical RNG stream and work.
            break;
        }

        float3 L;
        if (chooseSpecular)
        {
            float3 H;
            // Consume RNG in an explicit order; HLSL does not guarantee function-argument
            // evaluation order, so passing Rand() twice inline would not be portable.
            const float su1 = Rand(rng);
            const float su2 = Rand(rng);
            if (!SampleGgxHalfVector(N, roughness, su1, su2, H))
                break;
            L = reflect(-V, H);
            const float ndotl = saturate(dot(N, L));
            const float ndoth = saturate(dot(N, H));
            const float vdoth = saturate(dot(V, H));
            if (ndotl <= 0.0 || ndotv <= 0.0 || vdoth <= 0.0 || ndoth <= 1e-5)
                break;
            const float alpha = max(roughness * roughness, 1e-4);
            const float G = SmithG2(ndotv, ndotl, alpha);
            // NDF-sampled GGX weight, after dividing by the lobe probability. Bounce 0 removes
            // the first-bounce F0/Fresnel factor (re-applied by the Java composite through the
            // specular guide); later bounces keep their own F0 in the subsequent-bounce radiance.
            float weight = G * vdoth / max(ndotv * ndoth, 1e-6);
            if (bounce > 0) weight *= FresnelSchlick(f0.x, vdoth);
            throughput *= float3(weight, weight, weight) / pSpec;
        }
        else
        {
            const float du1 = Rand(rng);
            const float du2 = Rand(rng);
            L = SampleCosineHemisphere(N, du1, du2);
            // Bounce 0 removes the first-bounce diffuse albedo (re-applied by the Java
            // composite through the diffuse guide). Bounce 0 still needs the 1/(1-pSpec)
            // lobe-probability weight so the albedo-free indirect diffuse is unbiased; later
            // bounces additionally keep their own albedo.
            if (bounce > 0) throughput *= albedo / max(1.0 - pSpec, 1e-4);
            else throughput *= 1.0 / max(1.0 - pSpec, 1e-4);
        }
        const float firefly = max(PathParams.z, 1.0);
        throughput = min(throughput, float3(firefly, firefly, firefly));
        V = -L;

        // Offset the secondary origin along the geometric normal.
        const float3 nextOrigin = P + N * RT_PATH_BIAS;
        PathPayload next = MakePayload();
        PathPayload nextWater = MakePayload();
        RayDesc nextRay;
        nextRay.Origin = nextOrigin;
        nextRay.Direction = L;
        nextRay.TMin = 1e-4;
        nextRay.TMax = tmax;
        const bool nextHitsWater = TraceSecondaryNearest(
            nextRay.Origin, nextRay.Direction, nextRay.TMin, nextRay.TMax,
            surfaceFootprint, next, nextWater);
        if (bounce == 0)
            firstContinuationDistance = (next.instance != 0u) ? next.t : RT_PATH_RR_HIT_DISTANCE_MISS;
        if (bounce == 0 && nextHitsWater)
            firstContinuationDistance = nextWater.t;

        if (nextHitsWater)
        {
            // The secondary continuation sees a dielectric surface: resolve its bounded
            // reflection/transmission split (including exits and absorption), add it to the
            // first-lobe signal bucket, and terminate this path because the helper's two
            // branches already traced their opaque/sky background.
            const float3 radiance = throughput * ShadeDielectricSecondary(
                nextRay.Origin, nextRay.Direction, tmax, nextWater, surfaceFootprint, rng);
            if (firstLobe == 0) indirectDiffuse += radiance;
            else indirectSpecular += radiance;
            break;
        }

        if (next.instance == 0u)
        {
            // Environment terminates the path; classification stays that of
            // the first scattering lobe.
            const float3 radiance = throughput * SkyRadiance(L);
            if (firstLobe == 0) indirectDiffuse += radiance;
            else indirectSpecular += radiance;
            break;
        }

        P = nextOrigin + L * next.t;
        const HitAttributesSample bounceAttributes = SampleHitAttributes(
            next.instance, next.primitive_index, next.barycentrics, false);
        N = ResolveHitNormal(bounceAttributes, P, L, BlockFaceNormal(P, L));
        float3 bounceEmission;
        LabPbrExtras bounceExtras;
        surfaceFootprint += next.t * pixelAngle;
        ResolveHitSurface(P, next.instance, bounceAttributes, surfaceFootprint, N, albedo,
                          roughness, f0, bounceEmission, bounceExtras);
        specularOnly = false;
        float3 dd, ds;
        AddDirect(P, N, V, albedo, roughness, f0, bounceExtras.ao, bounceExtras.sss, true,
                  surfaceFootprint, rng, dd, ds);
        const float3 radiance = throughput * (dd + ds + bounceEmission);
        if (firstLobe == 0) indirectDiffuse += radiance;
        else indirectSpecular += radiance;
    }

    // AO attenuates only the primary diffuse indirect lobe (the bucket owned by a diffuse first
    // scattering lobe). Indirect specular/reflections and water/glass transmission keep their
    // throughput; secondary hit local block light already applied its own AO in AddDirect.
    indirectDiffuse *= primaryAO;
    const float firefly = max(PathParams.z, 1.0);
    directDiffuse = min(max(directDiffuse, 0.0), float3(firefly, firefly, firefly));
    indirectDiffuse = min(max(indirectDiffuse, 0.0), float3(firefly, firefly, firefly));
    directSpecular = min(max(directSpecular, 0.0), float3(firefly, firefly, firefly));
    indirectSpecular = min(max(indirectSpecular, 0.0), float3(firefly, firefly, firefly));
    float guideLow;
    float guideHigh;
    EncodePrimaryGuide(primaryDiffuseAlbedo, primarySpecularF0, guideLow, guideHigh);
    WritePrimaryGuide(pix, primaryDiffuseAlbedo, primarySpecularF0);
    OutPrimaryEmission[pix] = float4(primaryEmission, 1.0);
    if (nrcOnly)
    {
        // Only the raw IndirectDiffuse signal and the NRC/emission guides have default
        // passthrough consumers. Write deterministic zero direct RGB with the legacy guide
        // alphas (fallback when the dedicated u6 copy is unavailable) and skip the unused
        // IndirectSpecular and RR-guide (u7..u9) writes entirely.
        OutDirectDiffuse[pix] = float4(0.0, 0.0, 0.0, guideLow);
        OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);
        OutDirectSpecular[pix] = float4(0.0, 0.0, 0.0, guideHigh);
    }
    else
    {
        OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);
        OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);
        OutDirectSpecular[pix] = float4(directSpecular, guideHigh);
        OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);
    }
    OutGuideNormal[pix] = float4(primaryGuideNormal, 1.0);
    OutGuideAlbedo[pix] = float4(saturate(primaryGuideAlbedo), saturate(primaryGuideRoughness));
    if (!nrcOnly)
    {
        // Path-primary RR guides (u7..u9): resolved shading normal/roughness/material type and
        // sqrt-encoded first-bounce diffuse/specular reflectance. The four RR signals above remain
        // albedo-free; these are separate outputs consumed by RR's guide descriptors (`u9` is
        // also copied to the preview as the full RGB F0 guide). `u9` carries the full coloured F0
        // so gold/copper LabPBR metal keeps its tint in the RR specular guide and the preview.
        OutRRGuideNormal[pix] = RRGuideNormal(primaryGuideNormal, primaryGuideRoughness,
                                              primaryGuideMaterialType);
        OutRRGuideDiffuse[pix] = RRGuideAlbedo(primaryGuideAlbedo);
        OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);
    }
}

[shader("closesthit")]
void ClosestHit(inout PathPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.instance = InstanceID() + 1u;
    payload.primitive_index = PrimitiveIndex();
    payload.barycentrics = attr.barycentrics;
    payload.t = RayTCurrent();
}

// P-020d cutout hit group AnyHit: reject transparent CUTOUT texels so the ray continues to the
// next geometry (or the miss shader). Accepted hits fall through to ClosestHit for the payload.
[shader("anyhit")]
void CutoutAnyHit(inout PathPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    if (!CutoutAlphaPasses(InstanceID() + 1u, PrimitiveIndex(), attr.barycentrics,
                           payload.atlas_footprint))
        IgnoreHit();
}

[shader("miss")]
void Miss(inout PathPayload payload)
{
    payload.instance = 0u;
    payload.primitive_index = 0u;
    payload.barycentrics = float2(0.0, 0.0);
    payload.t = 0.0;
}
