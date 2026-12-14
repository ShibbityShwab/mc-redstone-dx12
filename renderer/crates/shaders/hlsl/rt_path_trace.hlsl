// ===========================================================================
// rt_path_trace.hlsl - opt-in offscreen DXR path-tracing prototype
//
// This is deliberately NOT wired into the shipped client. It is the smallest
// executable contract for a path-traced replacement of the sun-mask/direct-
// radiance + water-reflection passes:
//
//   * primary rays trace the EXISTING main TLAS (opaque terrain) and water TLAS
//     (layer-2 translucent terrain) and select the nearest hit;
//   * every hit is shaded with a block-grid geometric normal, a per-instance
//     material row (albedo/roughness; F0 is dielectric), cosine/GGX sampling,
//     NEE for the sun (soft cone) and the existing camera-centred block-light
//     grid, and up to PathParams.x indirect bounces;
//   * output is split into the four signals AMD Ray Regeneration 1.2.1 accepts:
//       u0 DirectDiffuse, u1 IndirectDiffuse, u2 DirectSpecular, u3 IndirectSpecular
//     so RR can denoise a path-traced image instead of denoising a shadow mask
//     or a direct-only radiance ratio. Sky pixels are zero/alpha=0 in all four.
//
// This file is a research prototype, not the final renderer:
//   * normals are inferred from block-grid faces (wrong for arbitrary meshes);
//   * materials are one proxy row per TLAS instance, not yet the LabPBR grid or
//     atlas texture per hit;
//   * the water TLAS only seeds a primary Fresnel-reflecting surface. Water
//     refraction/transmission and secondary water are not modelled;
//   * the sun/block lights are direct NEE at every path vertex. Environment is
//     a two-colour sky gradient (no clouds, sun disc or textures);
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
//      material store's current snapshot by the native bridge)
//   u0..u3 the four RGBA16F signal targets
// ===========================================================================

#ifndef RT_PATH_LIGHT_MAX
#define RT_PATH_LIGHT_MAX 8
#endif
#define RT_PATH_MATERIAL_MAX 4096
#define RT_PATH_PI 3.14159265358979323846
#define RT_PATH_TMAX_DEFAULT 128.0
#define RT_PATH_BIAS 0.002
#define RT_PATH_SHADOW_BIAS 0.01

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
    float4 Counts;          // x = material count, y = light count, z = cloud strength, w reserved
    float4 LightParams;     // x = gridCells, y = cellSize, z = cellCap, w = indexBase
};

RaytracingAccelerationStructure Scene : register(t0);
RaytracingAccelerationStructure WaterScene : register(t1);
StructuredBuffer<float4> Materials : register(t2);
StructuredBuffer<float4> LightData : register(t3);
StructuredBuffer<uint> LightGrid : register(t4);
StructuredBuffer<uint> MaterialData : register(t5);
// Stage-C scoped dynamic proxies (entities / particles): header float4(count,0,0,0) followed by
// 4 float4 per box: (min.xyz, kind), (max.xyz,0), (rgb, emission), reserved. Analytic AABB
// intersection only (no TLAS mesh / no skinning); zero count when nothing was uploaded.
StructuredBuffer<float4> EntityBoxes : register(t6);
RWTexture2D<float4> OutDirectDiffuse : register(u0);
RWTexture2D<float4> OutIndirectDiffuse : register(u1);
RWTexture2D<float4> OutDirectSpecular : register(u2);
RWTexture2D<float4> OutIndirectSpecular : register(u3);

// Payload convention shared by surface and shadow rays:
//   ClosestHit: instance = InstanceID() + 1, t = RayTCurrent()
//   Miss:       instance = 0, t = 0
// A shadow ray starts at t = -1 and SKIP_CLOSEST_HIT_SHADER:
//   unblocked -> Miss sets t = 0 (visible)
//   blocked   -> neither export runs, t stays -1 (occluded)
// Surface rays are hits iff instance != 0, so a blocked shadow ray can never
// be mistaken for a surface hit.
struct PathPayload
{
    uint instance;
    float t;
};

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

// Deterministic direction-based procedural sky: Rayleigh-like zenith/horizon gradient, sun disk
// + halo, and bounded value-noise cloud coverage. No temporal input; identical for a given
// direction/flags frame. CPU mirror: PathTraceConstants/sky_radiance in path_trace.rs.
float SkyHash(float2 p)
{
    p = frac(p * float2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return frac(p.x * p.y);
}

float SkyValueNoise(float2 p)
{
    const float2 i = floor(p);
    const float2 f = frac(p);
    const float2 u = f * f * (3.0 - 2.0 * f);
    const float a = SkyHash(i);
    const float b = SkyHash(i + float2(1.0, 0.0));
    const float c = SkyHash(i + float2(0.0, 1.0));
    const float d = SkyHash(i + float2(1.0, 1.0));
    return lerp(lerp(a, b, u.x), lerp(c, d, u.x), u.y);
}

float SkyFbm(float2 p)
{
    float value = 0.0;
    float amplitude = 0.5;
    [loop] for (int octave = 0; octave < 4; ++octave)
    {
        value += amplitude * SkyValueNoise(p);
        p = p * 2.03 + float2(17.1, 9.2);
        amplitude *= 0.5;
    }
    return value;
}

float3 SkyRadiance(float3 dir)
{
    dir = normalize(dir);
    const float3 zenith = SkyZenith.rgb * SkyZenith.w;
    const float3 horizon = SkyHorizon.rgb * SkyHorizon.w;
    const float up = saturate(dir.y);
    const float horizonWeight = pow(1.0 - up, 3.0);
    float3 sky = lerp(zenith, horizon, horizonWeight);
    if (dir.y < 0.0)
        sky *= lerp(1.0, 0.25, saturate(-dir.y));

    // Sun disk (angular radius from the sun-cone cosine) plus tight and broad halos.
    const float3 sunDir = normalize(SunDirection.xyz);
    const float cosSun = saturate(dot(dir, sunDir));
    const float cosRadius = clamp(SunColor.w, 0.0, 1.0);
    const float disk = smoothstep(cosRadius - 0.0004, cosRadius + 0.0004, cosSun);
    const float tightHalo = pow(cosSun, 300.0) * 0.35;
    const float broadHalo = pow(cosSun, 12.0) * 0.12;
    const float sunVisible = saturate(sunDir.y * 4.0);
    sky += SunColor.rgb * SunDirection.w * (disk * 1.6 + tightHalo + broadHalo) * sunVisible;

    // Optional clouds: Counts.z is the cloud strength (0 = clear sky, default in probe). The
    // noise is projected from direction onto a virtual plane; the horizon is faded to avoid
    // stretch singularities. Final radiance is hard-bounded well below the firefly clamp.
    const float cloudStrength = saturate(Counts.z);
    if (cloudStrength > 0.0 && dir.y > 0.0)
    {
        const float2 cloudUV = dir.xz / max(dir.y, 0.08) * 1.35 + float2(3.1, 1.7);
        const float density = SkyFbm(cloudUV);
        const float coverage = smoothstep(0.50, 0.78, density);
        const float horizonFade = smoothstep(0.02, 0.22, dir.y);
        const float3 cloudLit = lerp(float3(0.55, 0.58, 0.64), float3(0.95, 0.94, 0.90),
                                     saturate(density * 1.2))
            + SunColor.rgb * 0.15 * saturate(dot(dir, sunDir));
        sky = lerp(sky, cloudLit, coverage * horizonFade * cloudStrength * 0.85);
    }
    return min(max(sky, 0.0), float3(32.0, 32.0, 32.0));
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
static const float3 WATER_ABSORPTION = float3(0.55, 0.22, 0.12);
static const float3 GLASS_ABSORPTION = float3(0.04, 0.035, 0.03);
static const float WATER_MAX_THICKNESS = 6.0;
static const float GLASS_MAX_THICKNESS = 1.0;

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

// Beer-Lambert absorption through a bounded medium slab. Distance is clamped to the medium's
// maximum path so a missing bottom face cannot create an unbounded black ray.
float3 AbsorbThrough(float3 radiance, float distance, float3 sigma, float maxThickness)
{
    const float d = clamp(distance, 0.0, maxThickness);
    return radiance * exp(-sigma * d);
}

// Analytic primary-ray intersection against the scoped dynamic AABB proxies uploaded by Java
// (entities / particles, bounded by the 32-box path-trace capacity). Not a TLAS mesh, no
// skinning/texture/UV, no secondary proxy intersections.
bool IntersectEntityBoxes(float3 origin, float3 dir, float tmin, float tmax,
                          out float tHit, out float3 hitColor, out float hitEmission,
                          out float3 hitNormal)
{
    tHit = tmax;
    hitColor = float3(0.0, 0.0, 0.0);
    hitEmission = 0.0;
    hitNormal = float3(0.0, 1.0, 0.0);
    const uint count = min((uint)max(EntityBoxes[0].x, 0.0), 32u);
    if (count == 0u) return false;
    const float3 safeDir = float3(
        abs(dir.x) < 1e-6 ? (dir.x >= 0.0 ? 1e-6 : -1e-6) : dir.x,
        abs(dir.y) < 1e-6 ? (dir.y >= 0.0 ? 1e-6 : -1e-6) : dir.y,
        abs(dir.z) < 1e-6 ? (dir.z >= 0.0 ? 1e-6 : -1e-6) : dir.z);
    const float3 inv = 1.0 / safeDir;
    bool hit = false;
    [loop] for (uint index = 0u; index < count; ++index)
    {
        const uint base = 1u + index * 4u;
        const float3 bmin = EntityBoxes[base].xyz;
        const float3 bmax = EntityBoxes[base + 1u].xyz;
        const float3 t0 = (bmin - origin) * inv;
        const float3 t1 = (bmax - origin) * inv;
        const float3 tn = min(t0, t1);
        const float3 tf = max(t0, t1);
        const float tNear = max(max(tn.x, tn.y), max(tn.z, tmin));
        const float tFar = min(min(tf.x, tf.y), min(tf.z, tHit));
        if (tNear <= tFar && tNear > 0.0 && tNear < tHit)
        {
            tHit = tNear;
            hitColor = EntityBoxes[base + 2u].rgb;
            hitEmission = EntityBoxes[base + 2u].w;
            if (tNear == tn.x) hitNormal = float3(dir.x > 0.0 ? -1.0 : 1.0, 0.0, 0.0);
            else if (tNear == tn.y) hitNormal = float3(0.0, dir.y > 0.0 ? -1.0 : 1.0, 0.0);
            else hitNormal = float3(0.0, 0.0, dir.z > 0.0 ? -1.0 : 1.0);
            hit = true;
        }
    }
    return hit;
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

// ---------------------------------------------------------------------------
// Direct lighting: sun cone visibility + the existing block-light grid
// ---------------------------------------------------------------------------
bool TraceShadow(float3 origin, float3 direction, float tmax)
{
    PathPayload payload;
    payload.instance = 0u;
    payload.t = -1.0;
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = direction;
    ray.TMin = 0.0;
    ray.TMax = max(tmax, 0.0);
    TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
             | RAY_FLAG_SKIP_CLOSEST_HIT_SHADER | RAY_FLAG_FORCE_OPAQUE,
             0xFF, 0, 0, 0, ray, payload);
    return payload.t >= 0.0;
}

// One stochastic sun-cone ray per call. The BRDF is evaluated at the cone's
// centre direction S (same convention as rt_lighting.hlsl), so the cone only
// contributes the soft-shadow visibility fraction.
float SunVisibility(float3 P, float3 N, float3 S, inout uint rng)
{
    const float cosMax = clamp(SunColor.w, -1.0, 1.0);
    const float u1 = Rand(rng);
    const float u2 = Rand(rng);
    float3 L = S;
    if (cosMax < 0.999999)
    {
        const float cosA = lerp(cosMax, 1.0, u1);
        const float sinA = sqrt(saturate(1.0 - cosA * cosA));
        const float phi = 2.0 * RT_PATH_PI * u2;
        const float3 helper = (abs(S.y) < 0.999) ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
        const float3 T = normalize(cross(helper, S));
        const float3 B = cross(S, T);
        L = normalize(S * cosA + (T * cos(phi) + B * sin(phi)) * sinA);
    }
    if (dot(N, L) <= 0.0) return 0.0;
    return TraceShadow(P + N * RT_PATH_SHADOW_BIAS, L, max(PathParams.y, 1.0)) ? 1.0 : 0.0;
}

// Diffuse-only local block lights (the prototype does not spend rays on
// analytic GGX highlights from every grid light). Formula and grid are the
// existing rt_lighting.hlsl conventions.
float3 LocalBlockLight(float3 P, float3 N, inout uint rng)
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
        if (TraceShadow(P + N * RT_PATH_SHADOW_BIAS, L, t))
            sum += e;
    }
    return sum;
}

void AddDirect(float3 P, float3 N, float3 V, float3 albedo, float roughness,
               float3 f0, bool includeLocal, inout uint rng,
               out float3 dDiffuse, out float3 dSpecular)
{
    dDiffuse = float3(0.0, 0.0, 0.0);
    dSpecular = float3(0.0, 0.0, 0.0);
    const float3 S = normalize(SunDirection.xyz);
    const float3 sunRadiance = SunColor.rgb * max(SunDirection.w, 0.0);
    const float ndl = saturate(dot(N, S));
    if (ndl > 0.0)
    {
        const float visibility = SunVisibility(P, N, S, rng);
        if (visibility > 0.0)
        {
            dDiffuse += albedo * (1.0 / RT_PATH_PI) * sunRadiance * ndl * visibility;
            const float spec = DirectSpecular(N, V, S, roughness, f0.x);
            dSpecular += sunRadiance * (ndl * spec) * visibility;
        }
    }
    if (includeLocal)
    {
        const float3 local = LocalBlockLight(P, N, rng);
        dDiffuse += albedo * (1.0 / RT_PATH_PI) * local;
    }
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
    const float3 primary = normalize(CameraForward.xyz
        + CameraRight.xyz * (ndc.x * CameraRight.w)
        + CameraUp.xyz * (ndc.y * CameraUp.w));
    const float3 rayOrigin = CameraPos.xyz;
    const float tmax = max(PathParams.y, RT_PATH_TMAX_DEFAULT);

    uint rng = (uint)pix.x * 1973u + (uint)pix.y * 9277u
        + (uint)max(CameraForward.w, 0.0) * 26699u
        + (uint)max(PathParams.w, 0.0) * 314159u + 0x9E3779B9u;
    rng = PcgNext(rng);

    // Trace the opaque and translucent TLASes independently and keep the nearer
    // surface. The main TLAS excludes layer-2, so this is also the water mask.
    PathPayload opaque;
    opaque.instance = 0u;
    opaque.t = -1.0;
    RayDesc ray;
    ray.Origin = rayOrigin;
    ray.Direction = primary;
    ray.TMin = 0.01;
    ray.TMax = tmax;
    TraceRay(Scene, RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
             0xFF, 0, 0, 0, ray, opaque);

    PathPayload wet;
    wet.instance = 0u;
    wet.t = -1.0;
    TraceRay(WaterScene, RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
             0xFF, 0, 0, 0, ray, wet);

    const bool opaqueHit = opaque.instance != 0u;
    const bool waterHit = wet.instance != 0u;
    float entityT;
    float3 entityColor;
    float entityEmission;
    float3 entityNormal;
    const bool entityHit = IntersectEntityBoxes(rayOrigin, primary, 0.01, tmax,
                                                entityT, entityColor, entityEmission, entityNormal);
    if (!opaqueHit && !waterHit && !entityHit)
    {
        const float4 zero = float4(0.0, 0.0, 0.0, 0.0);
        OutDirectDiffuse[pix] = zero;
        OutIndirectDiffuse[pix] = zero;
        OutDirectSpecular[pix] = zero;
        OutIndirectSpecular[pix] = zero;
        return;
    }
    const bool useWater = waterHit && (!opaqueHit || wet.t < opaque.t)
        && (!entityHit || wet.t < entityT);
    const bool useEntity = entityHit && (!opaqueHit || entityT < opaque.t)
        && (!waterHit || entityT < wet.t);
    const float primaryT = useWater ? wet.t : (useEntity ? entityT : opaque.t);
    const uint primaryInstance = useWater ? wet.instance : (useEntity ? 0u : opaque.instance);
    float3 P = rayOrigin + primary * primaryT;
    float3 N;
    float3 albedo;
    float roughness;
    float3 f0;
    float3 emission;
    float3 directDiffuse = float3(0.0, 0.0, 0.0);
    float3 directSpecular = float3(0.0, 0.0, 0.0);
    if (useWater)
    {
        // Stage-C water/glass transport: dielectric Fresnel split between an outward reflection
        // ray and an inward refracted ray through the medium to the first opaque hit (or sky),
        // with Beer-Lambert absorption over the inside path. This is single-interface primary
        // transport (not full exit-interface/caustic transport) and is bounded by the medium's
        // maximum thickness below. Water and glass are distinguished by the LabPBR glass flag.
        float3 blockAlbedo;
        uint blockFlags = 0u;
        const bool hasBlock = LookupLabPbrAlbedo(P, blockAlbedo, blockFlags);
        const bool isGlass = hasBlock && ((blockFlags & 4u) != 0u);
        const float ior = isGlass ? GLASS_IOR : WATER_IOR;
        const float3 sigma = isGlass ? GLASS_ABSORPTION : WATER_ABSORPTION;
        const float maxThickness = isGlass ? GLASS_MAX_THICKNESS : WATER_MAX_THICKNESS;
        N = isGlass ? BlockFaceNormal(P, primary) : float3(0.0, 1.0, 0.0);
        if (dot(N, primary) > 0.0) N = -N;
        const float dielectricF0 = DielectricF0(ior);
        const float cosI = saturate(dot(N, -primary));
        const float F = clamp(FresnelSchlick(dielectricF0, cosI), 0.0, 1.0);

        // Reflection ray into the opaque scene / sky.
        {
            const float3 R = reflect(primary, N);
            PathPayload rp;
            rp.instance = 0u;
            rp.t = -1.0;
            RayDesc rr;
            rr.Origin = P + N * RT_PATH_BIAS;
            rr.Direction = R;
            rr.TMin = 1e-3;
            rr.TMax = tmax;
            TraceRay(Scene, RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                     0xFF, 0, 0, 0, rr, rp);
            float3 radiance = SkyRadiance(R);
            if (rp.instance != 0u)
            {
                const float3 Pr = rr.Origin + R * rp.t;
                const float3 Nr = BlockFaceNormal(Pr, R);
                float3 albR, f0R, emR;
                float roughR;
                LoadMaterial(Pr, rp.instance, albR, roughR, f0R, emR);
                float3 ddR, dsR;
                AddDirect(Pr, Nr, -R, albR, roughR, f0R, true, rng, ddR, dsR);
                radiance = ddR + dsR + emR;
            }
            directSpecular += F * radiance;
        }

        // Refracted ray from just inside the medium. First find the medium's exit interface in
        // WaterScene (real two-interface path for a pane/pond); refract out there, then shade the
        // first opaque hit or sky through the exited ray. With no exit hit, fall back to the
        // bounded single-interface ray from the entry point.
        float3 T;
        if (RefractDirection(primary, N, 1.0 / ior, T))
        {
            float3 exitOrigin = P - N * RT_PATH_BIAS;
            float3 exitDirection = T;
            float exitDistance = 0.0;
            bool exited = false;
            // Up to two internal reflections at TIR exit faces before accepting the current
            // inside direction. This is still a bounded single-medium approximation (no
            // caustics), but avoids immediately treating a TIR reflection as an exterior ray.
            [loop] for (int internalBounce = 0; internalBounce < 2; ++internalBounce)
            {
                PathPayload exitHit;
                exitHit.instance = 0u;
                exitHit.t = -1.0;
                RayDesc er;
                er.Origin = exitOrigin;
                er.Direction = exitDirection;
                er.TMin = 1e-3;
                er.TMax = tmax;
                TraceRay(WaterScene, RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                         0xFF, 0, 0, 0, er, exitHit);
                if (exitHit.instance == 0u)
                    break;
                const float3 Pe = exitOrigin + exitDirection * exitHit.t;
                exitDistance += exitHit.t;
                const float3 Ne = BlockFaceNormal(Pe, exitDirection); // faces against the inside ray
                float3 T2;
                if (RefractDirection(exitDirection, Ne, ior, T2))
                {
                    // Exit into the less-dense exterior: offset to the outward side (-Ne).
                    exitOrigin = Pe - Ne * RT_PATH_BIAS;
                    exitDirection = T2;
                    exited = true;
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
            if (!exited && exitDistance <= 0.0)
                exitDistance = maxThickness;

            PathPayload tp;
            tp.instance = 0u;
            tp.t = -1.0;
            RayDesc tr;
            tr.Origin = exitOrigin;
            tr.Direction = exitDirection;
            tr.TMin = 1e-3;
            tr.TMax = tmax;
            TraceRay(Scene, RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                     0xFF, 0, 0, 0, tr, tp);
            float3 radiance;
            if (tp.instance != 0u)
            {
                const float3 Pt = tr.Origin + exitDirection * tp.t;
                const float3 Nt = BlockFaceNormal(Pt, exitDirection);
                float3 albT, f0T, emT;
                float roughT;
                LoadMaterial(Pt, tp.instance, albT, roughT, f0T, emT);
                float3 ddT, dsT;
                AddDirect(Pt, Nt, -exitDirection, albT, roughT, f0T, true, rng, ddT, dsT);
                radiance = ddT + dsT + emT;
            }
            else
            {
                radiance = SkyRadiance(exitDirection);
            }
            radiance = AbsorbThrough(radiance, exitDistance, sigma, maxThickness);
            directDiffuse += (1.0 - F) * radiance;
        }

        OutDirectDiffuse[pix] = float4(min(max(directDiffuse, 0.0), float3(64.0, 64.0, 64.0)), 1.0);
        OutDirectSpecular[pix] = float4(min(max(directSpecular, 0.0), float3(64.0, 64.0, 64.0)), 1.0);
        OutIndirectDiffuse[pix] = float4(0.0, 0.0, 0.0, 0.0);
        OutIndirectSpecular[pix] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    if (useEntity)
    {
        // Scoped proxy shading: primary visibility + direct light + emission, neutral roughness/F0.
        // Entity proxies are not in a BLAS/TLAS, so they do not appear in secondary GI/reflection/
        // refraction rays yet; the hybrid carrier still supplies their real raster appearance.
        N = entityNormal;
        albedo = saturate(entityColor);
        roughness = 0.62;
        f0 = float3(0.04, 0.04, 0.04);
        emission = albedo * entityEmission;
    }
    else
    {
        N = BlockFaceNormal(P, primary);
        LoadMaterial(P, primaryInstance, albedo, roughness, f0, emission);
    }
    AddDirect(P, N, -primary, albedo, roughness, f0, true, rng,
              directDiffuse, directSpecular);
    directDiffuse += emission;

    float3 indirectDiffuse = float3(0.0, 0.0, 0.0);
    float3 indirectSpecular = float3(0.0, 0.0, 0.0);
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
            const float F = FresnelSchlick(f0.x, vdoth);
            // NDF-sampled GGX weight, after dividing by the lobe probability.
            const float weight = F * G * vdoth / max(ndotv * ndoth, 1e-6);
            throughput *= float3(weight, weight, weight) / pSpec;
        }
        else
        {
            const float du1 = Rand(rng);
            const float du2 = Rand(rng);
            L = SampleCosineHemisphere(N, du1, du2);
            throughput *= albedo / max(1.0 - pSpec, 1e-4);
        }
        const float firefly = max(PathParams.z, 1.0);
        throughput = min(throughput, float3(firefly, firefly, firefly));
        V = -L;

        // Offset the secondary origin along the geometric normal.
        const float3 nextOrigin = P + N * RT_PATH_BIAS;
        PathPayload next;
        next.instance = 0u;
        next.t = -1.0;
        RayDesc nextRay;
        nextRay.Origin = nextOrigin;
        nextRay.Direction = L;
        nextRay.TMin = 1e-4;
        nextRay.TMax = tmax;
        TraceRay(Scene, RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
                 0xFF, 0, 0, 0, nextRay, next);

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
        N = BlockFaceNormal(P, L);
        float3 bounceEmission;
        LoadMaterial(P, next.instance, albedo, roughness, f0, bounceEmission);
        specularOnly = false;
        float3 dd, ds;
        AddDirect(P, N, V, albedo, roughness, f0, true, rng, dd, ds);
        const float3 radiance = throughput * (dd + ds + bounceEmission);
        if (firstLobe == 0) indirectDiffuse += radiance;
        else indirectSpecular += radiance;
    }

    const float firefly = max(PathParams.z, 1.0);
    directDiffuse = min(max(directDiffuse, 0.0), float3(firefly, firefly, firefly));
    indirectDiffuse = min(max(indirectDiffuse, 0.0), float3(firefly, firefly, firefly));
    directSpecular = min(max(directSpecular, 0.0), float3(firefly, firefly, firefly));
    indirectSpecular = min(max(indirectSpecular, 0.0), float3(firefly, firefly, firefly));
    OutDirectDiffuse[pix] = float4(directDiffuse, 1.0);
    OutIndirectDiffuse[pix] = float4(indirectDiffuse, 1.0);
    OutDirectSpecular[pix] = float4(directSpecular, 1.0);
    OutIndirectSpecular[pix] = float4(indirectSpecular, 1.0);
}

[shader("closesthit")]
void ClosestHit(inout PathPayload payload, in BuiltInTriangleIntersectionAttributes attr)
{
    payload.instance = InstanceID() + 1u;
    payload.t = RayTCurrent();
}

[shader("miss")]
void Miss(inout PathPayload payload)
{
    payload.instance = 0u;
    payload.t = 0.0;
}
