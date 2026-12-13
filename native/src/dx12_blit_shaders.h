#pragma once

// ---------------------------------------------------------------------------
// Blit / present shader sources.
//
// These live in a header (rather than in dx12_device.cpp) so the off-box
// harness native/tests/hdr_swapchain_harness.cpp can compile the *same* text
// the game compiles and prove the SDR->HDR10 transfer function against a CPU
// reference. If the shader changes, the harness must be re-run.
// ---------------------------------------------------------------------------

namespace dx12mc {

// VS: 把 2D 位置直接作为 SV_Position 输出；texcoord 透传给 PS。
inline constexpr char kBlitVS[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "VS_OUT main(float2 pos : POSITION, float2 tc : TEXCOORD0) {\n"
    "    VS_OUT o;\n"
    "    o.pos = float4(pos, 0.0f, 1.0f);\n"
    "    o.tc = tc;\n"
    "    return o;\n"
    "}\n";

// PS: 对源纹理线性采样，输出到 backbuffer；GPU 光栅器自动处理格式转换。
// 注意：'sampler' 是 HLSL 保留字，不能作变量名；PS 单独编译，须自带 VS_OUT 定义。
inline constexpr char kBlitPS[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> srcTex : register(t0, space0);\n"
    "SamplerState blitSampler : register(s0, space0);\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    return srcTex.Sample(blitSampler, IN.tc);\n"
    "}\n";

// PS: 锐化上采样（渲染缩放 < 100% 时使用）。以源像素尺寸做 5 抽头 unsharp mask，
// 抵消双线性放大带来的模糊。参数由根常量 b0 提供。
inline constexpr char kBlitSharpenPS[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> srcTex : register(t0, space0);\n"
    "SamplerState blitSampler : register(s0, space0);\n"
    "cbuffer BlitParams : register(b0, space0) {\n"
    "    float sharpness;\n"
    "    float2 texelSize;\n"
    "    float pad;\n"
    "};\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    float4 c = srcTex.Sample(blitSampler, IN.tc);\n"
    "    float3 n = srcTex.Sample(blitSampler, IN.tc + float2(0.0, -texelSize.y)).rgb;\n"
    "    float3 s = srcTex.Sample(blitSampler, IN.tc + float2(0.0,  texelSize.y)).rgb;\n"
    "    float3 e = srcTex.Sample(blitSampler, IN.tc + float2( texelSize.x, 0.0)).rgb;\n"
    "    float3 w = srcTex.Sample(blitSampler, IN.tc + float2(-texelSize.x, 0.0)).rgb;\n"
    "    float3 blur = (n + s + e + w) * 0.25;\n"
    "    float3 diff = clamp((c.rgb - blur) * sharpness, -0.15, 0.15);\n"
    "    return float4(saturate(c.rgb + diff), c.a);\n"
    "}\n";

// HUD-after-upscale：GUI 目标以透明黑清空，GUI 元素按 SRC_ALPHA/INV_SRC_ALPHA
// 混合写入，因此目标里的 RGB 已经是「预乘 alpha」颜色。覆盖到 swapchain 时
// 直接输出，并用 (ONE, INV_SRC_ALPHA) 做 over 合成；若改用 SrcAlpha 会把
// alpha 乘两次，文字/图标出现暗边。
inline constexpr char kBlitHudPS[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> srcTex : register(t0, space0);\n"
    "SamplerState blitSampler : register(s0, space0);\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    return srcTex.Sample(blitSampler, IN.tc);\n"
    "}\n";

// ---------------------------------------------------------------------------
// HDR10：SDR -> Rec.2020 + SMPTE ST 2084 PQ。
//
// 输入纹理是 SDR（RGBA8，世界着色器已经做过 gamma 编码），因此这里做的是
// 「把 SDR 图像按参考白映射进 HDR10 容器」：
//   1. sRGB EOTF 解码到线性光；
//   2. Rec.709 -> Rec.2020 基色矩阵；
//   3. 线性光 * 纸白（默认 203 nits）= 绝对亮度；
//   4. ST 2084 逆 EOTF（PQ）编码，写入 R10G10B10A2_UNORM。
// 这是 Windows 对 SDR 内容在 HDR 桌面上所做的同一件事；它不会凭空创造高光
// 余量（世界仍然是 SDR 渲染），但呈现的是正确色域/传递函数的 HDR10 信号。
// 参数由根常量 b1 提供（setBlitHdrParams）。
// ---------------------------------------------------------------------------
inline constexpr char kHdrPrelude[] =
    "cbuffer HdrParams : register(b1, space0) {\n"
    "    float paperWhiteNits;\n"
    "    float displayPeakNits;\n"
    "    float hdrEnabled;\n"
    "    float hdrPad;\n"
    "};\n"
    "float3 SrgbToLinear(float3 c) {\n"
    "    float3 lo = c / 12.92;\n"
    "    float3 hi = pow((c + 0.055) / 1.055, 2.4);\n"
    "    return lerp(hi, lo, step(c, float3(0.04045, 0.04045, 0.04045)));\n"
    "}\n"
    "float3 Rec709ToRec2020(float3 c) {\n"
    "    return float3(dot(c, float3(0.6274040, 0.3292820, 0.0433136)),\n"
    "                  dot(c, float3(0.0690970, 0.9195400, 0.0113612)),\n"
    "                  dot(c, float3(0.0163916, 0.0880132, 0.8955950)));\n"
    "}\n"
    "float LinearToPqScalar(float nits) {\n"
    "    const float m1 = 0.1593017578125;\n"
    "    const float m2 = 78.84375;\n"
    "    const float c1 = 0.8359375;\n"
    "    const float c2 = 18.8515625;\n"
    "    const float c3 = 18.6875;\n"
    "    float y = max(nits, 0.0) / 10000.0;\n"
    "    float yp = pow(y, m1);\n"
    "    return pow(max((c1 + c2 * yp) / (1.0 + c3 * yp), 0.0), m2);\n"
    "}\n"
    "float3 SdrToPq2020(float3 c) {\n"
    "    float3 lin2020 = Rec709ToRec2020(SrgbToLinear(saturate(c)));\n"
    "    float3 nits = lin2020 * paperWhiteNits;\n"
    "    return float3(LinearToPqScalar(nits.r), LinearToPqScalar(nits.g),\n"
    "                  LinearToPqScalar(nits.b));\n"
    "}\n";

inline constexpr char kBlitHdrBody[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> srcTex : register(t0, space0);\n"
    "SamplerState blitSampler : register(s0, space0);\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    float4 s = srcTex.Sample(blitSampler, IN.tc);\n"
    "    return float4(SdrToPq2020(s.rgb), s.a);\n"
    "}\n";

inline constexpr char kBlitHdrSharpenBody[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> srcTex : register(t0, space0);\n"
    "SamplerState blitSampler : register(s0, space0);\n"
    "cbuffer BlitParams : register(b0, space0) {\n"
    "    float sharpness;\n"
    "    float2 texelSize;\n"
    "    float pad;\n"
    "};\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    float4 c = srcTex.Sample(blitSampler, IN.tc);\n"
    "    float3 n = srcTex.Sample(blitSampler, IN.tc + float2(0.0, -texelSize.y)).rgb;\n"
    "    float3 s = srcTex.Sample(blitSampler, IN.tc + float2(0.0,  texelSize.y)).rgb;\n"
    "    float3 e = srcTex.Sample(blitSampler, IN.tc + float2( texelSize.x, 0.0)).rgb;\n"
    "    float3 w = srcTex.Sample(blitSampler, IN.tc + float2(-texelSize.x, 0.0)).rgb;\n"
    "    float3 blur = (n + s + e + w) * 0.25;\n"
    "    float3 diff = clamp((c.rgb - blur) * sharpness, -0.15, 0.15);\n"
    "    float3 sharp = saturate(c.rgb + diff);\n"
    "    return float4(SdrToPq2020(sharp), c.a);\n"
    "}\n";

// HUD：源是预乘 alpha 的 SDR 纹理。先解预乘再转 PQ，最后按预乘重新乘回 alpha
// 以便 (ONE, INV_SRC_ALPHA) 混合继续成立（AA 边缘在 PQ 空间的混合是行业通行
// 近似；不透明像素完全精确）。
inline constexpr char kBlitHdrHudBody[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> srcTex : register(t0, space0);\n"
    "SamplerState blitSampler : register(s0, space0);\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    float4 c = srcTex.Sample(blitSampler, IN.tc);\n"
    "    float a = saturate(c.a);\n"
    "    float3 straight = (a > 1e-5) ? (c.rgb / a) : float3(0.0, 0.0, 0.0);\n"
    "    float3 pq = SdrToPq2020(straight);\n"
    "    return float4(pq * a, a);\n"
    "}\n";

// ---------------------------------------------------------------------------
// Custom frame generation（frame_gen=1，自研线性插值；与 AMD FSR FG 无关）。
//
// 历史纹理 = backbuffer 的副本，所以格式跟随 swapchain：
//   - SDR（R8G8B8A8）：直接对显示编码值做 lerp；
//   - HDR10（R10G10B10A2）：历史纹理是 PQ 码，先解码回线性亮度再混合，最后
//     重新编码（直接 lerp PQ 码会在中间调压暗）。
// ---------------------------------------------------------------------------
inline constexpr char kFrameGenPS[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> prevTex : register(t0, space0);\n"
    "Texture2D<float4> curTex : register(t1, space0);\n"
    "SamplerState fgSampler : register(s0, space0);\n"
    "cbuffer FrameGenParams : register(b0, space0) {\n"
    "    float weight;\n"
    "    float3 pad;\n"
    "};\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    float4 a = prevTex.Sample(fgSampler, IN.tc);\n"
    "    float4 b = curTex.Sample(fgSampler, IN.tc);\n"
    "    return float4(lerp(a.rgb, b.rgb, weight), 1.0f);\n"
    "}\n";

inline constexpr char kFrameGenHdrPS[] =
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n"
    "Texture2D<float4> prevTex : register(t0, space0);\n"
    "Texture2D<float4> curTex : register(t1, space0);\n"
    "SamplerState fgSampler : register(s0, space0);\n"
    "cbuffer FrameGenParams : register(b0, space0) {\n"
    "    float weight;\n"
    "    float3 pad;\n"
    "};\n"
    "float PqToLinear1(float pq) {\n"
    "    const float m1 = 0.1593017578125;\n"
    "    const float m2 = 78.84375;\n"
    "    const float c1 = 0.8359375;\n"
    "    const float c2 = 18.8515625;\n"
    "    const float c3 = 18.6875;\n"
    "    float p = pow(max(pq, 0.0), 1.0 / m2);\n"
    "    float num = max(p - c1, 0.0);\n"
    "    float den = c2 - c3 * p;\n"
    "    return pow(num / max(den, 1e-6), 1.0 / m1);\n"
    "}\n"
    "float LinearToPq1(float y) {\n"
    "    const float m1 = 0.1593017578125;\n"
    "    const float m2 = 78.84375;\n"
    "    const float c1 = 0.8359375;\n"
    "    const float c2 = 18.8515625;\n"
    "    const float c3 = 18.6875;\n"
    "    float yp = pow(max(y, 0.0), m1);\n"
    "    return pow(max((c1 + c2 * yp) / (1.0 + c3 * yp), 0.0), m2);\n"
    "}\n"
    "float4 main(VS_OUT IN) : SV_Target {\n"
    "    float3 a = prevTex.Sample(fgSampler, IN.tc).rgb;\n"
    "    float3 b = curTex.Sample(fgSampler, IN.tc).rgb;\n"
    "    float3 linA = float3(PqToLinear1(a.r), PqToLinear1(a.g), PqToLinear1(a.b));\n"
    "    float3 linB = float3(PqToLinear1(b.r), PqToLinear1(b.g), PqToLinear1(b.b));\n"
    "    float3 lin = lerp(linA, linB, weight);\n"
    "    return float4(LinearToPq1(lin.r), LinearToPq1(lin.g), LinearToPq1(lin.b), 1.0f);\n"
    "}\n";

}  // namespace dx12mc
