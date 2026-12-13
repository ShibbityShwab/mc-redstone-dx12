#pragma once

// AMD FSR Frame Generation 4.0.2（ffx-api，swapchain 变体）接入。
//
// 设计约束（来自任务书，每条都在下面的实现里有对应处理）：
//   1. 用 ffxCreateContextDescFrameGenerationSwapChainWrapDX12 包装我们自己的
//      IDXGISwapChain4，之后所有 Present 都走包装后的 swapchain；
//   2. frameID 每个**呈现帧**必须严格 +1，任何其它增量都会让 FG 重置插值；
//   3. 作为 UAV 绑定的资源必须带 D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
//      （否则 Close() 返回 E_INVALIDARG 且没有任何线索指向原因）；
//   4. create desc 的生命周期必须长于 context —— 一律堆分配，destroy 时释放；
//   5. 首次 CreateContext 可能触发驱动着色器编译（~20s）：在 surface 配置阶段
//      （**首帧之前**）预热，绝不在第一帧里创建；
//   6. HUD 绝不能参与插值：默认在 FG 的 presentCallback 里把「本帧图像 + 预乘
//      alpha 的 HUD」写到 outputSwapChainBuffer（每个上屏帧都会调用一次，包括
//      插值帧）；blit 里不再把 HUD 画进 backbuffer。uiResource 是另一条可选路径
//      （注册在 swapchain context 上）。见下方「HUD 合成路径」；
//   7. 运动矢量：渲染分辨率像素空间（1715x964）。见 amd_fg.cpp 顶部的
//      「运动矢量空间」说明：交给 FG 内部做 render->display 换算，
//      motionVectorScale=(1,1)，不开 DISPLAY_RESOLUTION_MOTION_VECTORS。
//   8. 任何一步失败都只写日志并回落普通 Present，绝不崩溃。
//
// 开关：Dx12Config.amd_fg（默认 0）。为 0 时本模块的所有入口立即返回，
// 不加载 DLL、不建 context、不包装 swapchain、不改动呈现路径。

#include <cstdint>
#include <string>

#include "dx12_device.h"

namespace dx12mc {

// ---- 开关 --------------------------------------------------------------
// Java 配置推入（Dx12Config.amd_fg）。环境变量 DX12_AMD_FG=1 也能打开，
// 便于离线探针 / 不依赖 Java 的 A/B。
void amdFgSetConfig(bool enabled);
bool amdFgConfiguredOn();
bool amdFgEnvOn();

// 运动闸门阈值（Java 配置 fg_interp_gate_px，默认 0 = 关闭）。
// 逐帧像素位移 >= 该值时**不生成插值帧**（只呈现真实帧），用来消除"移动很快时
// 生成帧上的阴影/边缘鬼影"。0 = 关闭，最大值 512。
// 环境变量 DX12_FG_INTERP_GATE_PX 若设置则**覆盖**此值（供离线 A/B）。
void amdFgSetInterpGatePx(float px);
float amdFgInterpGatePx();

// 当前是否已完整就绪（swapchain 已包装 + FG context 已建），可执行插值。
bool amdFgIsActive();

// HDR10：FI swapchain 拒绝 PQ/P2020 色彩空间时为 true —— 本进程不再尝试 HDR FG，
// surface 侧据此跳过 FG 接管（普通 HDR swapchain 继续呈现）。SDR 不受影响。
bool amdFgHdrUnsupported();

// 本帧是否真的在插值（= 已喂过深度/运动矢量且 configure 成功）。HUD 只在这条
// 成立时交给 FG 的 uiResource 合成；否则仍由 blit 合成（保证画面不缺 HUD）。
bool amdFgInterpolating();

// FG 是否真的会在最终输出帧上合成 HUD。为真时 blit 不再把 HUD 画进 backbuffer
// （避免 UI 参与插值）。callback 路径只有在**第一次成功合成之后**才为真：
// 在拿到证据之前 blit 仍然画 HUD，任何失败都会让它重新变回 false —— 保证
// 永远不会出现"没人画 HUD"的帧。
bool amdFgCompositesHud();

// ---- 生命周期 ----------------------------------------------------------

// surface 配置路径调用（ResizeBuffers 之后、GetBuffer 之前）：
// 首次调用把 swapchain 换成 FG 包装后的 swapchain；之后幂等。
// 失败时 sync 保持原样（未包装），err 带原因。
bool amdFgWrapSwapchain(Dx12Surface* s, ID3D12CommandQueue* gameQueue, std::string& err);

// 本机 4.0.2 + Adrenalin 26.11.2 实测：wrap provider 对 HWND / composition 两种
// swapchain 都返回 runtime error，而 FFX **自己创建** FrameInterpolationSwapchain
// （ForHwnd 变体）完整可用（context + prepare + 插值 dispatch 全 OK）。因此
// 配置路径在 wrap 失败后回退到这条路径；成功后 s->swapChain 指向 FFX 创建的 FI
// swapchain，s->fgWrapped=true，之后的 Present 由 FG 负责插值。
bool amdFgCreateSwapchainForHwnd(Dx12Surface* s, IDXGIFactory* factory,
    ID3D12CommandQueue* gameQueue, UINT width, UINT height, std::string& err);
bool amdFgOwnsSwapchain();

// 用 surface 当前尺寸创建/更新 FG context（display = surface 尺寸，
// maxRenderSize 也取 surface 尺寸；backbuffer 固定 RGBA8）。
bool amdFgEnsureContextForSurface(Dx12Surface* s, std::string& err);

// display/maxRender 尺寸确定后创建 FG context（耗时操作，只在尺寸变化时重做）。
bool amdFgEnsureContext(UINT displayW, UINT displayH, UINT maxRenderW, UINT maxRenderH,
    uint32_t backBufferFormat, std::string& err);

// 场景切换 / 尺寸变化 / 配置变化：下一帧带 reset。
void amdFgReset();

// 销毁 context 与包装（surface 销毁 / swapchain 重建前调用）。
void amdFgShutdown();

// ---- 每帧 --------------------------------------------------------------

// 在游戏命令列表关闭之前调用（blitSurface 尾部）。内部按顺序做：
//   frameID++ -> configure(swapchain, callbacks, frameID) -> 注册 uiResource
//   -> 取本帧深度/运动矢量 -> dispatch(PrepareV2)。
// 返回 true 表示本帧已成功给 FG 喂过输入。
bool amdFgPrepare(CommandContext* ctx, Dx12Surface* s, std::string& err);

// HUD 目标句柄（由 setHudOverlayTexture 转发）。0 = 无 HUD（不做 UI 合成）。
void amdFgSetHudTexture(uintptr_t tex, UINT w, UINT h);

// ---------------------------------------------------------------------------
// HUD 合成路径（DX12_FG_HUD=callback|ui|off，默认 callback）
//
// callback：在 FG 的 presentCallback 里把 currentBackBuffer 拷进
//   outputSwapChainBuffer 再以预乘 alpha 画 HUD（swapchain 不会替我们拷贝）。
// ui：把 HUD 注册成 swapchain context 的 uiResource（不是 FG context 的 pNext），
//   由 FFX 的 UI 合成 pass 覆盖到每个上屏帧。
// off：保持旧行为，blit 阶段（插值之前）合成 HUD。
//
// 所有路径都必须满足：任何一步失败只记一次日志并永久回落到 blit 合成，
// 绝不让某一帧缺 HUD 或让世界消失。
// ---------------------------------------------------------------------------

// callback 路径：在**游戏队列**的帧命令列表里把 HUD 纹理拷贝到私有影子纹理环
// （callback 在 FFX 的 present 队列上执行，直接采样引擎每帧重写的 HUD 纹理会与
// 下一帧 GUI pass 竞态）。非 callback 路径 / 无 HUD 时立即返回，无副作用。
// 返回 false 表示本模块已回落到 blit 合成（只记一次日志）。
bool amdFgHudShadowCopy(CommandContext* ctx, Dx12Object* hudTex, std::string& err);

// 当前 HUD 合成路径的可读名称（诊断用）："blit" / "callback" / "ui"。
const char* amdFgHudRouteName();

// 每秒一次的统计行（rendered / generated / presented / frameID）。
std::string amdFgStatsLine();

// 每 ~5 秒写一行 rendered vs presented 的帧率统计（uplift 证据），供 present 调用。
void amdFgLogStatsIfDue();

// ---- 诊断 --------------------------------------------------------------
std::string amdFgStatusText();

// 独立探针（不依赖 JVM / Minecraft）：建设备 + 窗口 + swapchain + 包装 +
// context + 若干帧 prepare/present，全过程写 diag log。返回 0 表示 PASS。
// strategy：0=先包装再建 context，1=包装不链版本 desc，2=先建 context 再包装，
//           3=composition swapchain，4=包装时链 backend desc，5=FFX 自己创建
//           FI swapchain（ForHwnd），6=同 5 但 HDR10（R10G10B10A2 + PQ + HDR
//           context 标志 + PQ dispatch），<0=自动跑 0 与 3。
int amdFgProbeStandalone(int strategy);

}  // namespace dx12mc
