struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };
Texture2D<float4> prevTex : register(t0, space0);
Texture2D<float4> curTex : register(t1, space0);
SamplerState fgSampler : register(s0, space0);
cbuffer FrameGenParams : register(b0, space0) {
    float weight;
    float3 pad;
};
float PqToLinear1(float pq) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float p = pow(max(pq, 0.0), 1.0 / m2);
    float num = max(p - c1, 0.0);
    float den = c2 - c3 * p;
    return pow(num / max(den, 1e-6), 1.0 / m1);
}
float LinearToPq1(float y) {
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float yp = pow(max(y, 0.0), m1);
    return pow(max((c1 + c2 * yp) / (1.0 + c3 * yp), 0.0), m2);
}
float4 main(VS_OUT IN) : SV_Target {
    float3 a = prevTex.Sample(fgSampler, IN.tc).rgb;
    float3 b = curTex.Sample(fgSampler, IN.tc).rgb;
    float3 linA = float3(PqToLinear1(a.r), PqToLinear1(a.g), PqToLinear1(a.b));
    float3 linB = float3(PqToLinear1(b.r), PqToLinear1(b.g), PqToLinear1(b.b));
    float3 lin = lerp(linA, linB, weight);
    return float4(LinearToPq1(lin.r), LinearToPq1(lin.g), LinearToPq1(lin.b), 1.0f);
}
