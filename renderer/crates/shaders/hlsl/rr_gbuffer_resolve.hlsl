cbuffer Params : register(b0)
{
    float4 gSize;
    float4 gSun;     // xyz = towards the sun (unit), w = sun radiance scale
    float4 gParams;  // x = mode, y = expected-radiance epsilon, z = resolve gain
    float4 gPad;     // x = 1 when the DX12_RT_COMPOSITE opt-in is enabled, else 0
};

Texture2D<float4> tNormals  : register(t0);   // octa RG, roughness B, material A
Texture2D<float4> tDiffAlb  : register(t1);   // sqrt(diffuse albedo)
Texture2D<float4> tVis      : register(t2);   // raw RT sun visibility (fallback)
Texture2D<float4> tDenRad   : register(t4);   // denoised direct-diffuse radiance
Texture2D<float>   tLinDepth: register(t5);   // G-buffer signed linear depth (0 = sky)
Texture2D<float4> tReference: register(t7);   // radiance mode: unshadowed reference

RWTexture2D<float> uVisOut : register(u1);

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

    // Rebuild the EXPECTED LIT radiance exactly the way the prepare pass built
    // the input, minus the visibility term. Default (`gPad.x == 0`) is the
    // shipped oracle-parity albedo-modulated forward model; opt-in
    // `DX12_RT_COMPOSITE=1` (`gPad.x == 1`) is the albedo-free DIRECT_DIFFUSE
    // model (AMD denoising.md 5.1.1). Either way denoised/expected is the
    // visibility the denoiser reconstructed.
    const float4 g = tNormals.Load(int3(px, 0));
    const float3 N = NormalFromOctahedronUv(g.rg);
    const float3 S = normalize(gSun.xyz);
    const float ndl = saturate(dot(N, S));
    const float radianceMode = gParams.w;
    float expected;
    if (gPad.x > 0.5)
    {
        // Opt-in unmodulated contract: legacy mode replicates the scalar
        // N.L*vis*sun across RGB (channel sum = 3x); radiance mode uses the
        // channel sum of the RGB RTGI reference directly.
        if (radianceMode > 0.5)
        {
            const float3 refL = max(tReference.Load(int3(px, 0)).rgb, 0.0);
            expected = refL.r + refL.g + refL.b;
        }
        else
        {
            expected = 3.0 * ndl * gSun.w;
        }
    }
    else
    {
        // Shipped default: albedo-modulated forward model. The guide stores
        // sqrt(albedo), so the linear value is albedo*albedo.
        float3 albedo = saturate(tDiffAlb.Load(int3(px, 0)).rgb);
        albedo = albedo * albedo;
        if (radianceMode > 0.5)
        {
            const float3 refL = max(tReference.Load(int3(px, 0)).rgb, 0.0);
            expected = albedo.r * refL.r + albedo.g * refL.g + albedo.b * refL.b;
        }
        else
        {
            expected = (albedo.r + albedo.g + albedo.b) * ndl * gSun.w;
        }
    }

    const float3 den = tDenRad.Load(int3(px, 0)).rgb;
    const float denL = den.r + den.g + den.b;

    // Facing away from the sun (or the legacy albedo is 0): the forward model is
    // not invertible. Keep the raw mask so those pixels are untouched, exactly
    // the behaviour of the previous mapping in its fallback. In radiance mode
    // the raw mask is not the signal (t2 is only a placeholder there), so the
    // safe fallback is "untouched" (1.0) whenever the reference is zero.
    const float v0 = saturate(tVis.Load(int3(px, 0)).x);
    const float v = (expected > gParams.y) ? saturate(gParams.z * denL / expected)
                                           : (radianceMode > 0.5 ? 1.0 : v0);

    // Sky has no surface: the G-buffer stores the 0 linear-depth sentinel there
    // (reversed-Z depth 0), the forward model is not invertible, and the denoiser
    // output must not modulate it. Before this guard the sky picked up a noisy
    // visibility (sky patch 0.828 mean / 0.0375 std all-off -> 0.805 / 0.0670 with
    // RR on) because the estimated albedo of the bright sky made `expected` large
    // enough to take the division path. Visibility 1 = sky untouched by the
    // composite's 1 - s*(1-visibility) term.
    const float linZ = tLinDepth.Load(int3(px, 0));
    const bool isSky = !(abs(linZ) > 1e-6);
    uVisOut[px] = isSky ? 1.0 : v;
}
