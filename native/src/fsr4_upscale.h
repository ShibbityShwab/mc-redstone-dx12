#pragma once

// AMD FidelityFX Super Resolution 4（FSR 4，ML 超分）接入（ffx-api / DirectX 12）。
//
// 与既有后端的分工（三个后端共用同一份深度/运动矢量捕获）：
//   - ngx_dlss_render.cpp  负责 NGX 的 SR / FG 求值，并**统一**生成每帧的
//                          渲染分辨率深度（R32_FLOAT）与相机运动矢量
//                          （R16G16_FLOAT）捕获；XeSS / FSR 都复用这份捕获。
//   - xess_render.cpp      负责 libxess.dll 的动态加载与 XeSS context 生命周期。
//   - fsr4_upscale.cpp（本文件）负责 amd_fidelityfx_dx12.dll（loader）+ FSR
//                          模块的动态加载、ffx-api context 生命周期、输出纹理
//                          ring 与 ffxDispatch(ffxDispatchDescUpscale) 调用。
//
// 设计要点：
//   - 两个 AMD DLL 全部通过 LoadLibraryW 动态加载（优先 dx12_mc.dll 同目录，
//     可用 DX12_FSR4_DLL_DIR 指定目录）。DLL 缺失时只是 FSR 4 不可用，
//     不影响模组启动，也不影响 DLSS / XeSS。
//   - **默认关闭**：只有环境变量 DX12_UPSCALER=fsr4（或 DX12_FSR4=1）时才启用，
//     避免改变既有的 DLSS / XeSS 行为。
//   - context 用 ffx-api 的“无版本覆盖”路径创建 —— 按 AMD 文档，这会自动选中
//     当前可用的最新实现（本机 = FSR Upscaling 4.1.2 的 ML 模型，若驱动提供了
//     更新的实现则优先用驱动版本）。创建后用 ffxQueryGetProviderVersion 把
//     真正生效的版本 id / 名字写进日志，便于确认跑的是 FSR 4 而不是 FSR 3.1。
//   - 深度为反向 Z（[1..0]），与 DLSS 的 NVSDK_NGX_DLSS_Feature_Flags_DepthInverted、
//     XeSS 的 XESS_INIT_FLAG_INVERTED_DEPTH 保持一致 → FFX_UPSCALE_ENABLE_DEPTH_INVERTED。
//   - 运动矢量是**渲染分辨率像素空间**（ngx_dlss_render.cpp 的 MV compute shader
//     直接输出像素偏移），故 motionVectorScale = (1,1)。

#include <string>

#include "dx12_device.h"

namespace dx12mc {

// Java 侧推送的 FSR 4 配置（与 XessConfig / NgxDlssConfig 同形状）。
struct Fsr4Config {
    bool enabled = false;
    // 0 = Native AA（原生分辨率，等价 DLAA）, 1 = Quality, 2 = Balanced,
    // 3 = Performance, 4 = Ultra Performance
    int quality = 1;
    // RCAS 锐化（默认关闭：SR 输出已是全分辨率，再锐化会破坏时间稳定性）。
    bool enableSharpening = false;
    float sharpness = 0.0f;
};

// 环境变量开关：DX12_UPSCALER=fsr4（或 DX12_FSR4=1）。默认 false。
// 首次调用时求值并缓存；fsr4SetConfig 未显式设置 enabled 时以此为准。
bool fsr4EnabledByEnv();

// Java 侧配置入口。显式设置会在环境变量之上生效（enabled=true 仍需可用设备）。
void fsr4SetConfig(const Fsr4Config& cfg);
Fsr4Config fsr4GetConfig();

// loader + FSR 模块是否加载成功，且当前设备能创建 FSR context。
bool fsr4IsAvailable();

// 当前是否已有初始化完成、可用的 FSR context。
// Java 侧据此决定是否施加 jitter、以及是否让 FSR 接管最终 blit 源。
bool fsr4IsActive();

// 场景切换 / 尺寸变化 / 配置变化：清空时间历史（下一次 dispatch 带 reset）。
void fsr4Reset();

// ---------------------------------------------------------------------------
// 底层入口：在给定命令列表上录制一次 FSR 超分。
//
//   cmdList      录制目标（调用方负责 begin/end；本函数只追加命令）
//   colorTexture 渲染分辨率颜色（必须已是 NON_PIXEL_SHADER_RESOURCE）
//   depthTexture 渲染分辨率深度 R32_FLOAT（同状态）
//   motionVectors 渲染分辨率运动矢量 R16G16_FLOAT，像素空间（同状态）
//   jitterX/Y    相机 jitter（像素）；本函数按 AMD 约定取负后填入 jitterOffset
//   renderW/H    color/depth/mv 的分辨率
//   outW/H       output 分辨率
//   outputTexture 全分辨率输出（必须已是 UNORDERED_ACCESS，需带 UAV flag）
//   resetHistory 场景切换/首帧为 true
//   cameraNear/Far/FovY 当前帧相机参数（来自 ngx_dlss_render 的统一捕获）。
//                 FSR 用它们把反向 Z 深度线性化；以前这里硬编码
//                 0.05/1024/70deg，玩家改 FOV 或渲染距离后时间重投影就会
//                 用到错误的深度尺度（边缘重影）。缺省值与旧行为一致。
//
// 成功返回 true（ffxDispatch 返回 FFX_API_RETURN_OK）。
// 调用方负责在 dispatch 之后把 outputTexture 过渡到 PIXEL_SHADER_RESOURCE。
// ---------------------------------------------------------------------------
bool fsr4Dispatch(ID3D12GraphicsCommandList* cmdList, ID3D12Resource* colorTexture,
    ID3D12Resource* depthTexture, ID3D12Resource* motionVectors, float jitterX,
    float jitterY, UINT renderW, UINT renderH, UINT outW, UINT outH,
    ID3D12Resource* outputTexture, bool resetHistory, std::string& err,
    float cameraNear = 0.05f, float cameraFar = 1024.0f,
    float cameraFovY = 1.2217305f);

// blit 绘制前调用（与 xessEvaluateSr 同形状）。内部管理输出纹理 ring，
// 成功时 outSrTex 指向全分辨率输出纹理，blit 改用它作为源。
bool fsr4EvaluateSr(CommandContext* ctx, Dx12Surface* s, Dx12Object* colorTex,
    ID3D12Resource** outSrTex, std::string& err);

// ---------------------------------------------------------------------------
// 呈现路径入口（present-path upscaling）。
//
// 26.3 直接渲染进 swapchain texture，`blitSurface` 不再是每帧必经之路，所以
// 超分改挂在 Java `GpuSurface.present()`：present 之前把主渲染目标的颜色超分
// 到全分辨率输出纹理，再由调用方把它画进 backbuffer。
//
// 与 fsr4EvaluateSr 的区别：
//   - 不要求本帧存在 NGX 深度/运动矢量捕获；缺失时用 depthOverride（主渲染
//     目标的真实深度）或合成的常量深度，运动矢量用零填充纹理（并在日志里
//     明确标注 real / synthesised）。
//   - 上下文（ffx context）在这里按需创建，不再依赖 fsr4IsActive() 先被
//     fsr4IsAvailable() 预热 —— 旧链路正是因为该前置条件永远不成立而从未
//     真正 dispatch 过。
//
//   ctx            录制目标（调用方负责 begin/end；本函数只追加命令）
//   s              目标 surface（提供输出尺寸 s->width/height）
//   colorTex       渲染分辨率颜色（Dx12Object 包装，状态由本函数过渡）
//   depthOverride  可选：无捕获时使用的主渲染目标深度（Dx12Object*，可为 null）
//                  原生侧会用 MV compute 把它复制成 FSR 要求的 R32_FLOAT
//   renderW/H      渲染分辨率；0 表示按 colorTex 描述推导
//   outSrTex       成功时指向全分辨率输出（已过渡到 PIXEL_SHADER_RESOURCE）
//
// 成功返回 true。失败时 err 里是可直接写日志的原因串。
// ---------------------------------------------------------------------------
bool fsr4EvaluatePresent(CommandContext* ctx, Dx12Surface* s, Dx12Object* colorTex,
    Dx12Object* depthOverride, UINT renderW, UINT renderH,
    ID3D12Resource** outSrTex, std::string& err);

// 一行诊断摘要：本次 present 超分用的是真实捕获还是合成输入。
std::string fsr4LastInputsSummary();

// 一行状态文案（供视频设置页显示）。
std::string fsr4StatusText();

// 设备销毁前调用：等待 GPU 空闲并销毁 context / 输出纹理 / 卸载 DLL。
void fsr4Shutdown();

// ---------------------------------------------------------------------------
// 自检（无 JVM）：创建/复用 D3D12 设备 → 创建 FSR context → 对一张
// 640x360 常量色离屏图做一次 2x 超分（1280x720）→ 读回并校验输出。
// 返回一行结果摘要（含 PASS / FAIL、尺寸、质量档、provider 版本）。
// ---------------------------------------------------------------------------
std::string fsr4SmokeTest();

}  // namespace dx12mc
