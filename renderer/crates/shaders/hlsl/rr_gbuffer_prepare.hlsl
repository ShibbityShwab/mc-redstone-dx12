cbuffer Params : register(b0)
{
    float4 gSize;    // xy = render size, zw = 1/size
    float4 gSun;     // xyz = towards the sun (unit), w = sun radiance scale
    float4 gParams;  // x = mode (0 = prepare, 1 = resolve), y = epsilon
    float4 gPad;     // x = 1 when the DX12_RT_COMPOSITE opt-in is enabled, else 0
};

Texture2D<float4> tNormals  : register(t0);   // octa RG, roughness B, material A
Texture2D<float4> tDiffAlb  : register(t1);   // sqrt(diffuse albedo)
Texture2D<float4> tVis      : register(t2);   // raw RT sun visibility
Texture2D<float4> tRawRad   : register(t3);   // resolve: raw radiance
Texture2D<float4> tDenRad   : register(t4);   // resolve: denoised radiance
Texture2D<float4> tRadiance : register(t6);   // radiance mode: RTGI radiance (shadowed)

RWTexture2D<float4> uRad    : register(u0);
RWTexture2D<float>  uVisOut : register(u1);

// Octahedral decode, inverse of the encode in rt_gbuffer.cpp.
float3 NormalFromOctahedronUv(float2 e)
{
    e = e * 2.0 - 1.0;
    float3 N = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-N.z);
    N.x += (N.x >= 0.0) ? -t : t;
    N.y += (N.y >= 0.0) ? -t : t;
    return normalize(N);
}

[numthreads(8, 8, 1)]
void CSMain(uint3 tid : SV_DispatchThreadID)
{
    const uint w = (uint)gSize.x;
    const uint h = (uint)gSize.y;
    if (tid.x >= w || tid.y >= h) return;
    const int2 px = int2((int)tid.x, (int)tid.y);

    const float4 g = tNormals.Load(int3(px, 0));
    const float3 N = NormalFromOctahedronUv(g.rg);
    const float3 S = normalize(gSun.xyz);
    const float ndl = saturate(dot(N, S));

    // gParams.w = 1 selects the radiance mode: the RTGI pass already integrated
    // ALL light sources (sun cone + sky dome + block lights) into t6.
    const float radianceMode = gParams.w;
    float3 L;
    if (radianceMode > 0.5)
    {
        L = max(tRadiance.Load(int3(px, 0)).rgb, 0.0);
    }
    else
    {
        const float vis = saturate(tVis.Load(int3(px, 0)).x);
        L = ndl * vis * gSun.w;
    }
    // Default (gPad.x == 0): the shipped oracle-parity signal carries the
    // first-bounce albedo, and the resolve divides by the same albedo model.
    // Opt-in `DX12_RT_COMPOSITE=1` (gPad.x == 1): AMD's DIRECT_DIFFUSE contract
    // (denoising.md 5.1.1) requires the first-bounce albedo to be ABSENT from
    // the radiance; it stays a separate guide. The resolve then inverts the
    // albedo-free model. One artifact, one uniform branch; default is unchanged.
    if (gPad.x > 0.5)
    {
        uRad[px] = float4(L, 1.0);
    }
    else
    {
        // The guide stores sqrt(albedo) so an 8-bit format would keep precision;
        // the legacy radiance needs the linear value.
        float3 albedo = saturate(tDiffAlb.Load(int3(px, 0)).rgb);
        albedo = albedo * albedo;
        uRad[px] = float4(albedo * L, 1.0);
    }
}
