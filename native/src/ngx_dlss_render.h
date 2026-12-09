#pragma once

// DLSS 超分（Super Resolution）与 DLSS 帧生成（DLSS-G）渲染接入。
//
// 与 ngx_dlss.cpp 的分工：
//   ngx_dlss.cpp        只负责 NGX 初始化 / 能力探测 / 配置。
//   ngx_dlss_render.cpp 负责真正的渲染资源、运动矢量生成、SR/FG 求值与
//                       生成帧的呈现（present）。
//
// 设计要点：
//   - 超分在最终 blit 时执行：低分辨率主颜色 + 相机运动矢量 + 深度 → 全分辨率
//     DLSS 输出，再作为 blit 源绘制到 backbuffer。
//   - 帧生成在 blit 之后执行：把已绘制的真实 backbuffer 复制到保留纹理，作为
//     DLSS-G 的 pBackbuffer；求值得到 1..3 张生成帧。渲染线程随后依次把生成帧
//     和真实帧 present 到 swapchain。
//   - 运动矢量由专用 compute shader 用深度 + 当前/上一帧 viewProj 生成，只包含
//     相机运动（没有逐物体 MV），这是本模组当前的已知精度限制。

#include <string>
#include <vector>

#include "dx12_device.h"

namespace dx12mc {

// Java 侧推送的 DLSS 配置。
struct NgxDlssConfig {
    bool srEnabled = false;
    // 0 = DLAA, 1 = Quality, 2 = Balanced, 3 = Performance,
    // 4 = UltraPerformance, 5 = Custom（使用 render_scale）
    int quality = 1;
    // NVSDK_NGX_DLSS_Hint_Render_Preset：0 = Default, 10 = J, 11 = K,
    // 12 = L, 13 = M
    int preset = 11;
    bool fgEnabled = false;
    // 每个真实帧额外生成的帧数（1 = 2x, 2 = 3x, 3 = 4x）。
    int fgFrames = 1;
};

void ngxDlssSetConfig(const NgxDlssConfig& cfg);

// NGX 能力（与配置无关）。
bool ngxDlssIsSrAvailable();
bool ngxDlssIsFgAvailable();

// 当前是否已有可用的 SR / FG feature（Java 侧据此决定是否施加 jitter）。
bool ngxDlssIsSrActive();
bool ngxDlssIsFgActive();

// 每帧开始：递增帧号、清空本帧捕获有效位。
// active=false 表示本帧不做 DLSS（离线渲染/配置关闭/能力不足）。
// notRenderingGameFrames=true 表示当前打开着菜单/界面，DLSS-G 应跳过求值。
void ngxDlssBeginFrame(bool active, bool notRenderingGameFrames);

// 世界渲染完成后调用（深度尚未被手部/GUI 清除）。
// data 布局（float，共 98 个）：
//   [0,16)   viewProj（行主序，行向量约定）
//   [16,32)  invViewProj
//   [32,48)  invViewProjJittered
//   [48,64)  proj
//   [64,80)  invProj
//   [80,83)  cameraPos
//   [83,86)  cameraUp
//   [86,89)  cameraRight
//   [89,92)  cameraFwd
//   [92]     cameraNear
//   [93]     cameraFar
//   [94]     cameraFov（弧度，垂直 FOV）
//   [95]     cameraAspectRatio（渲染宽/高）
//   [96]     jitterPx（渲染像素空间）
//   [97]     jitterPy
bool ngxDlssCaptureFrame(CommandContext* ctx, Dx12Surface* s, Dx12Object* depthTex,
    const float* data, int count, std::string& err);

// 场景切换 / 尺寸变化 / 配置变化时调用：只清时间状态，不立即释放 feature。
void ngxDlssReset();

// 外部超分后端（XeSS）是否需要每帧的深度/运动矢量捕获。
// 捕获管线本身与 NGX 无关，开启后即使 DLSS 关闭也会执行。
void ngxDlssSetExternalCapture(bool enabled);

// 本帧捕获结果（深度 + 相机运动矢量）。供 XeSS 等外部超分后端复用。
struct NgxDlssCapturedInputs {
    ID3D12Resource* depth = nullptr;  // R32_FLOAT，渲染分辨率
    ID3D12Resource* mv = nullptr;     // R16G16_FLOAT，渲染分辨率
    UINT renderW = 0;
    UINT renderH = 0;
    UINT outW = 0;
    UINT outH = 0;
    float jitterPx = 0.0f;
    float jitterPy = 0.0f;
    // 相机参数（AMD FSR Frame Generation 的 PrepareV2 需要）。与深度/MV 同源，
    // 由 Java 侧每帧推送的 98-float 数据解析而来。
    float cameraPos[3] = {};
    float cameraUp[3] = {};
    float cameraRight[3] = {};
    float cameraFwd[3] = {};
    float cameraNear = 0.05f;
    float cameraFar = 1024.0f;
    float cameraFovY = 1.2f;
    // 投影矩阵（row-major / row-vector，与 MV shader 同约定）及其逆。
    // 只读诊断用：让消费方（如 AMD FG 的 prepare）能从投影本身推导真实
    // near/far（判断是否无限远平面），而不是相信 Java 侧透传的 cameraFar。
    float proj[16] = {};
    float invProj[16] = {};
    // 本帧 MV 是否是**合成零矢量**（深度-only 兜底路径 ngxDlssCaptureDepthOnly）。
    // 消费方必须把这一帧当成"没有物体/相机运动信息"，而不是"相机静止"。
    bool syntheticMv = false;
};

// 取当前命令列表槽位本帧的捕获结果；无效（未捕获/槽位不符）返回 false。
bool ngxDlssGetCapturedInputs(CommandContext* ctx, NgxDlssCapturedInputs& out);

// ---------------------------------------------------------------------------
// 每帧相机运动度量（rt_motion_policy.h）+ 时间阶段重置脉冲。
//
// 这里有**唯一**一份运动度量：captureFrame 用与运动矢量 shader 完全相同的
// curVP/prevVP/invVP 计算它，因此它描述的正是本帧 MV 纹理的像素位移量
// （参考平面 4/8/16 格，取 max 与 p99）。任何时间累积阶段（FSR Ray
// Regeneration 降噪器、FSR 4 超分、AMD 帧生成）都可以据此在极端运动时丢弃
// 历史，而不是让残影跨帧累积。
//
// 阶段 id 决定各自的重置节流：每个阶段有独立的历史，因此各有独立冷却，
// 一次极端运动不会让所有阶段在同一帧反复重置。
// ---------------------------------------------------------------------------
#define NGX_MOTION_STAGE_UPSCALER 0   // FSR 4 / DLSS / XeSS 超分
#define NGX_MOTION_STAGE_FRAMEGEN 1   // AMD FSR 帧生成
// P71: 手写降噪器（rt_hand_denoise，先于 FSR Ray Regeneration 运行）。
// 新增 id 是向后兼容的：0/1 的语义与数组布局不变，只在末尾追加，因此已有
// 调用点（fsr4_upscale / amd_fg）行为完全不变，且它拥有独立的历史与冷却。
#define NGX_MOTION_STAGE_HAND_DENOISE 2
// NRC 辐射缓存（rt_nrc）：世界空间的缓存，屏幕空间运动本身不使它失效（相机转
// 身只是换看哪些表面，已学到的表面没有变），所以这里只把"重置脉冲"当作
// **传送**的旁证：真正的瞬移一定同时产生 > resetPx 的像素位移和大的相机平移，
// 而快速转身只有前者。nrc_gi.cpp 用 `motionReset && camDelta > 阈值` 组合判断，
// 因此正常走动/甩视角不会重置缓存。
#define NGX_MOTION_STAGE_NRC 3
#define NGX_MOTION_STAGE_COUNT 4

struct NgxDlssMotionSnapshot {
    bool valid = false;      // 本帧度量是否可计算（矩阵/尺寸合法）
    bool haveFrame = false;  // 至少已经算过一帧
    UINT64 frameId = 0;      // 该度量属于哪个 gFrameCounter
    float maxPx = 0.0f;      // 采样点上的最大 |mv|（渲染像素）
    float p99Px = 0.0f;      // 同一采样集的 99 分位
    float meanPx = 0.0f;
    float nearestPlane = 0.0f;  // 最近参考平面的世界距离（格）
    int samples = 0;
    int planes = 0;
    // 策略视图
    float resetPx = 0.0f;    // 当前阈值（0 = 功能关闭）
    float softPx = 0.0f;     // 渐进拒绝起点
    int cooldownFrames = 0;  // 同一阶段两次重置的最小间隔
    float relax = 1.0f;      // 渐进的拒绝强度（1 = 关闭）
    // MV 有效性计数（诊断用）
    unsigned long long captureFrames = 0;      // 真实相机 MV 帧数
    unsigned long long syntheticMvFrames = 0;  // 合成零 MV 帧数（深度-only 兜底）
    unsigned long long zeroMvFrames = 0;       // prevVP==curVP 的零 MV 首帧
    bool lastCaptureSynthetic = false;
};

// 读取当前帧度量（拷贝，线程安全）。
bool ngxDlssMotionSnapshot(NgxDlssMotionSnapshot& out);

// 该阶段本帧是否应当丢弃时间历史。每个阶段每帧最多推进一次（同一帧重复调用
// 返回缓存值），并且被 cooldown 节流：极端运动期间最多每 cooldown 帧重置一次，
// 其余帧保持累积 —— 这是"不拿永久噪点换残影"的保证。
bool ngxDlssMotionTakeReset(int stage);

// 只读：该阶段在**本帧**已经做出的决策（不推进状态机）。在其它阶段已经调用过
// ngxDlssMotionTakeReset(stage) 的同一帧调用时返回该帧缓存值，因此可以拿它做
// 跨阶段重置耦合诊断（例如"降噪器重置了但帧生成为什么没重置"）。
// 若该阶段本帧还没被问过，则等同于调用一次 ngxDlssMotionTakeReset（会推进）。
bool ngxDlssMotionStageResetThisFrame(int stage);

// 阈值配置（默认 64 px；0 = 关闭）。
void ngxDlssSetMotionResetPixels(float px);
float ngxDlssMotionResetPixels();
void ngxDlssSetMotionPolicy(float resetPx, float softPx, int cooldownFrames);

// 确保捕获所需的深度/MV 纹理已创建（首次或尺寸变化时会 deviceWaitIdle）。
bool ngxDlssEnsureCaptureResources(CommandContext* ctx, std::string& err);

// ---------------------------------------------------------------------------
// 仅深度捕获（供 FSR 在拿不到完整捕获时使用）：
// 用同一套 compute shader 把游戏深度复制成一张 R32_FLOAT 纹理，运动矢量写 0。
// 结果通过 ngxDlssGetCapturedInputs 读取 —— 深度是**真实**的，运动矢量是
// **合成**的（零），与 DLSS/XeSS 的"真实相机 MV"不是一回事，调用方必须在
// 日志里区分。
// ---------------------------------------------------------------------------
bool ngxDlssCaptureDepthOnly(CommandContext* ctx, Dx12Surface* s, Dx12Object* depthTex,
    std::string& err);

// blit 绘制前调用。SR 成功求值时 outSrTex 指向全分辨率输出纹理，
// 调用方应把它作为 blit 源；返回 false 表示继续使用原始 srcTex。
bool ngxDlssEvaluateSr(CommandContext* ctx, Dx12Surface* s, Dx12Object* colorTex,
    ID3D12Resource** outSrTex, std::string& err);

// blit 绘制完成后、backbuffer 切换到 PRESENT 之前调用。
// 复制真实帧并按配置求值 DLSS-G；成功时把待呈现条目压入队列。
void ngxDlssAfterBlit(CommandContext* ctx, Dx12Surface* s, std::string& err);

// 渲染线程在 submit 之后调用：若存在与 mainCtx->fenceValue 匹配的待呈现条目，
// 依次 present 生成帧和保留的真实帧。presentedIndices 返回实际 present 过的
// backbuffer 下标（供渲染线程写 surfacePresentFences）。
// 返回 true 表示本帧已由本函数完成 present，调用方不要再 present。
bool ngxDlssPresentGeneratedFrames(Dx12Surface* s, CommandContext* mainCtx,
    std::vector<int>& presentedIndices, std::string& err);

// NGX Shutdown 之前调用：等待 GPU 空闲并释放全部 DLSS 资源/feature。
void ngxRenderShutdown();

}  // namespace dx12mc
