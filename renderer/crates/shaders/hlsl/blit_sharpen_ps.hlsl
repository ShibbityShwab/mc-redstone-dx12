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
    return float4(saturate(c.rgb + diff), c.a);
}
