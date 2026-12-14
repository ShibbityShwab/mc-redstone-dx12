cbuffer HdrParams : register(b1, space0) {
    float paperWhiteNits;
    float displayPeakNits;
    float hdrEnabled;
    float hdrPad;
};
float3 SrgbToLinear(float3 c) {
    float3 lo = c / 12.92;
    float3 hi = pow((c + 0.055) / 1.055, 2.4);
    return lerp(hi, lo, step(c, float3(0.04045, 0.04045, 0.04045)));
}
float3 Rec709ToRec2020(float3 c) {
    return float3(dot(c, float3(0.6274040, 0.3292820, 0.0433136)),
                  dot(c, float3(0.0690970, 0.9195400, 0.0113612)),
                  dot(c, float3(0.0163916, 0.0880132, 0.8955950)));
}
float LinearToPqScalar(float nits) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float y = max(nits, 0.0) / 10000.0;
    float yp = pow(y, m1);
    return pow(max((c1 + c2 * yp) / (1.0 + c3 * yp), 0.0), m2);
}
float3 SdrToPq2020(float3 c) {
    float3 lin2020 = Rec709ToRec2020(SrgbToLinear(saturate(c)));
    float3 nits = lin2020 * paperWhiteNits;
    return float3(LinearToPqScalar(nits.r), LinearToPqScalar(nits.g),
                  LinearToPqScalar(nits.b));
}
struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };
Texture2D<float4> srcTex : register(t0, space0);
SamplerState blitSampler : register(s0, space0);
cbuffer BlitParams : register(b0, space0) {
    float sharpness;
    float2 texelSize;
    float pad;
};
float4 main(VS_OUT IN) : SV_Target {
    float4 c = srcTex.Sample(blitSampler, IN.tc);
    float3 n = srcTex.Sample(blitSampler, IN.tc + float2(0.0, -texelSize.y)).rgb;
    float3 s = srcTex.Sample(blitSampler, IN.tc + float2(0.0,  texelSize.y)).rgb;
    float3 e = srcTex.Sample(blitSampler, IN.tc + float2( texelSize.x, 0.0)).rgb;
    float3 w = srcTex.Sample(blitSampler, IN.tc + float2(-texelSize.x, 0.0)).rgb;
    float3 blur = (n + s + e + w) * 0.25;
    float3 diff = clamp((c.rgb - blur) * sharpness, -0.15, 0.15);
    float3 sharp = saturate(c.rgb + diff);
    return float4(SdrToPq2020(sharp), c.a);
}
