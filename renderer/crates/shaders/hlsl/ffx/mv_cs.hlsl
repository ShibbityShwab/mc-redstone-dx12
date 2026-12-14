// Shared capture motion-vector + depth-copy compute shader.
// Ported field-for-field from native/src/ngx_dlss_render.cpp:294-345 (`kMvShader`).

cbuffer Params : register(b0, space0)
{
    row_major float4x4 curVP;
    row_major float4x4 invVPJittered;
    row_major float4x4 prevVP;
    float2 renderSize;
    float2 pad;
};

Texture2D<float> inDepth : register(t0, space0);
RWTexture2D<float> outDepth : register(u0, space0);
RWTexture2D<float2> outMv : register(u1, space0);

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint w = (uint)renderSize.x;
    uint h = (uint)renderSize.y;
    if (tid.x >= w || tid.y >= h) return;

    uint2 px = uint2(tid.x, tid.y);
    float d = inDepth.Load(int3(tid.x, tid.y, 0));
    outDepth[px] = d;

    float2 uv = (float2(tid.xy) + 0.5) / renderSize;
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, d, 1.0);
    float4 world = mul(clip, invVPJittered);
    if (abs(world.w) < 1e-7) {
        outMv[px] = float2(0.0, 0.0);
        return;
    }
    world /= world.w;

    float4 curClip = mul(world, curVP);
    float4 prevClip = mul(world, prevVP);
    if (abs(curClip.w) < 1e-7 || abs(prevClip.w) < 1e-7) {
        outMv[px] = float2(0.0, 0.0);
        return;
    }

    float2 curNdc = curClip.xy / curClip.w;
    float2 prevNdc = prevClip.xy / prevClip.w;
    // Official convention: current -> previous, render pixels, screen-space y down.
    float2 mv = (prevNdc - curNdc) * float2(0.5 * renderSize.x, -0.5 * renderSize.y);
    outMv[px] = mv;
}
