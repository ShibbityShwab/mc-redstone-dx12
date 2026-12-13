// rt_gbuffer.hlsl - canonical RT guide set, one compute dispatch per frame (W4.7).
//
// Binding contract (renderer/docs/RT.md §14): 10 SRVs at t0..t9 and 6 UAVs at
// u0..u5. The C++ oracle put the UAV range at descriptor-table offset 5 (kUavBase)
// on one merged table, which is the "write u0 and clobber t0" bug class. The Rust
// port binds two named tables (10 SRVs at offset 0, 6 UAVs at offset 0) so every
// slot is addressed by name, never by arithmetic on a base offset.
//
// Outputs (one 3-slot frame ring; each is left in NON_PIXEL_SHADER_RESOURCE):
//   u0 normals       RGBA16F  octahedral RG | roughness | material type
//   u1 diffuseAlbedo RGBA16F  sqrt-encoded rgb (the oracle stores linear albedo)
//   u2 specularAlbedo RGBA16F sqrt-encoded rgb
//   u3 linearDepth   R32F     0 = sky / no surface
//   u4 motion        RGBA16F  prevUV - curUV (xy), prevZ - curZ (z)
//   u5 hitCount      R32F     one-hit counter for the diagnostic status line
//
// The guide provenance matches the oracle's "DERIVED(depth,silhouette-guarded)" and
// "ESTIMATED" tags: the world position comes from the depth buffer, the normal from
// its central differences, and the albedo from the colour copy (no material tables).

cbuffer GbufConstants : register(b0)
{
    float4x4 InvVP;      // 16 dwords: NDC -> camera-relative world
    float4x4 CurVP;      // 16: world -> clip (linear-depth extraction)
    float4x4 PrevVP;     // 16: previous frame (unused by this minimal port)
    float4 CameraPos;    // xyz = camera world position
    float4 Sun;          // xyz = direction toward the sun
    float4 Size;         // xy = render size, zw = 1/size
    float4 Flags;        // x = frame index, y = guide source (1 = real depth), z/w spare
};

Texture2D<float> DepthTex : register(t0);
Texture2D<float2> MotionTex : register(t1);
Texture2D<float4> VisibilityTex : register(t2);
Texture2D<float4> ColourTex : register(t3);
Texture2D<float> WaterTex : register(t4);
Texture2D<float4> Material0 : register(t5);
Texture2D<float4> Material1 : register(t6);
Texture2D<float4> Material2 : register(t7);
Texture2D<float4> Material3 : register(t8);
Texture2D<float4> Material4 : register(t9);

RWTexture2D<float4> NormalsOut : register(u0);
RWTexture2D<float4> DiffuseOut : register(u1);
RWTexture2D<float4> SpecularOut : register(u2);
RWTexture2D<float> LinearDepthOut : register(u3);
RWTexture2D<float4> MotionOut : register(u4);
RWTexture2D<float> HitCountOut : register(u5);

#define GBUF_SKY_EPS 1e-6

float3 WorldFromDepth(int2 px, float depth)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    const float2 ndc = float2((float(px.x) + 0.5) / (float)dims.x * 2.0 - 1.0,
                              1.0 - (float(px.y) + 0.5) / (float)dims.y * 2.0);
    const float4 h = mul(InvVP, float4(ndc, depth, 1.0));
    return h.xyz / h.w + CameraPos.xyz;
}

float2 OctEncode(float3 n)
{
    n /= max(dot(n, n), 1e-8);
    const float2 p = float2(n.x, n.y) / (abs(n.x) + abs(n.y) + abs(n.z));
    return n.z >= 0.0 ? p : (1.0 - abs(p.yx)) * sign(p);
}

[numthreads(8, 8, 1)]
void CSMain(uint3 id : SV_DispatchThreadID)
{
    const uint2 dims = (uint2)max(Size.xy, float2(1.0, 1.0));
    if (id.x >= dims.x || id.y >= dims.y) return;
    const int2 px = (int2)id.xy;
    const int2 maxPx = (int2)(dims - 1u);
    const float depth = DepthTex.Load(int3(px, 0));
    if (!(depth > GBUF_SKY_EPS))
    {
        NormalsOut[id.xy] = 0.0;
        DiffuseOut[id.xy] = 0.0;
        SpecularOut[id.xy] = 0.0;
        LinearDepthOut[id.xy] = 0.0;   // sky / no surface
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

    const float3 P = WorldFromDepth(px, depth);
    float3 N = float3(0.0, 1.0, 0.0);
    // Silhouette guard: a neighbour on the sky is not geometry, so fall back to +Y.
    if (depthR > GBUF_SKY_EPS && depthL > GBUF_SKY_EPS && depthU > GBUF_SKY_EPS
        && depthD > GBUF_SKY_EPS)
    {
        const float3 Pr = WorldFromDepth(pxR, depthR);
        const float3 Pl = WorldFromDepth(pxL, depthL);
        const float3 Pu = WorldFromDepth(pxU, depthU);
        const float3 Pd = WorldFromDepth(pxD, depthD);
        const float3 candidate = cross(Pu - Pd, Pr - Pl);
        if (dot(candidate, candidate) > 1e-12) N = normalize(candidate);
    }
    // Face the camera, exactly like the mask/radiance passes.
    if (dot(N, CameraPos.xyz - P) < 0.0) N = -N;

    const float4 colour = ColourTex.Load(int3(px, 0));
    const float visibility = VisibilityTex.Load(int3(px, 0)).r;
    const float2 motion = MotionTex.Load(int3(px, 0));
    const float water = WaterTex.Load(int3(px, 0)).r;

    // Diffuse albedo is estimated from the colour copy (no LabPBR tables until W4.10);
    // specular is the dielectric F0. Both are sqrt-encoded like the oracle.
    float3 diffuse = saturate(colour.rgb);
    if (water > 0.5) diffuse = saturate(diffuse * 0.6);
    const float3 specular = float3(0.04, 0.04, 0.04);

    const float4 clip = mul(CurVP, float4(P, 1.0));
    const float linearDepth = max(clip.w, 0.0);

    NormalsOut[id.xy] = float4(OctEncode(N), visibility, 0.0);
    DiffuseOut[id.xy] = float4(sqrt(diffuse), 1.0);
    SpecularOut[id.xy] = float4(sqrt(specular), 1.0);
    LinearDepthOut[id.xy] = linearDepth;
    MotionOut[id.xy] = float4(motion, visibility - 0.5, 0.0);
    HitCountOut[id.xy] = visibility < 0.5 ? 1.0 : 0.0;
}
