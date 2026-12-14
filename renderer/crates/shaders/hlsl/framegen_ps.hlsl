struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };
Texture2D<float4> prevTex : register(t0, space0);
Texture2D<float4> curTex : register(t1, space0);
SamplerState fgSampler : register(s0, space0);
cbuffer FrameGenParams : register(b0, space0) {
    float weight;
    float3 pad;
};
float4 main(VS_OUT IN) : SV_Target {
    float4 a = prevTex.Sample(fgSampler, IN.tc);
    float4 b = curTex.Sample(fgSampler, IN.tc);
    return float4(lerp(a.rgb, b.rgb, weight), 1.0f);
}
