struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };
VS_OUT main(uint id : SV_VertexID) {
    float2 uv = float2((id << 1) & 2, id & 2);
    VS_OUT o;
    o.pos = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, 0.0f, 1.0f);
    o.tc = uv;
    return o;
}
