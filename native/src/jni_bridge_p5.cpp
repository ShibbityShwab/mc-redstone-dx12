// JNI 桥（P5：DXGI swapchain surface）。
// 与 Java 侧 com.xgdt.dx12.dx12.Dx12Native 的 native 声明一一对应。
// 独立文件避免与 jni_bridge.cpp 冲突（IDE 曾锁定该文件）。

#include <jni.h>

#include <cstdint>
#include <cstring>
#include <mutex>
#include <unordered_map>
#include <cstdio>
#include <string>
#include <vector>

#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "dx12_hdr.h"
#include "dx12_rt_scene.h"
#include "rtx_materials_gpu.h"
#include "rtx_lights.h"
#include "amd_fg.h"
#include "fsr4_upscale.h"
#include "ngx_dlss.h"
#include "ngx_dlss_render.h"
#include "xess_render.h"

using namespace dx12mc;

namespace {

Dx12Surface* toSurface(jlong handle) {
    return reinterpret_cast<Dx12Surface*>(static_cast<uintptr_t>(handle));
}

CommandContext* toCtx(jlong handle) {
    return reinterpret_cast<CommandContext*>(static_cast<uintptr_t>(handle));
}

Dx12Object* toObject(jlong handle) {
    return reinterpret_cast<Dx12Object*>(static_cast<uintptr_t>(handle));
}

}  // namespace

extern "C" {

JNIEXPORT jlong JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12CreateSurface(
    JNIEnv* env, jclass, jlong hwnd) {
    std::fprintf(stderr, "[dx12] dx12CreateSurface: JNI hwnd=0x%llx (long=%lld)\n",
        (unsigned long long)hwnd, (long long)hwnd);
    std::string err;
    Dx12Surface* s = createSurface(static_cast<uintptr_t>(hwnd), err);
    if (!s) {
        std::fprintf(stderr, "[dx12] dx12CreateSurface: %s\n", err.c_str());
        return 0;
    }
    return static_cast<jlong>(reinterpret_cast<uintptr_t>(s));
}

JNIEXPORT jintArray JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SurfacePresentModes(
    JNIEnv* env, jclass) {
    std::vector<int> modes = surfacePresentModes();
    jintArray out = env->NewIntArray((jsize)modes.size());
    if (out) {
        env->SetIntArrayRegion(out, 0, (jsize)modes.size(), modes.data());
    }
    return out;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12ConfigureSurface(
    JNIEnv* env, jclass, jlong surface, jint width, jint height, jint presentMode) {
    std::string err;
    if (!configureSurface(toSurface(surface), width, height, presentMode, err)) {
        // 此前仅 fprintf(stderr) -> 不进 dx12-native.log；configure 失败正是
        // MC surfaceIsInvalid -> 画面冻结的根因，必须镜像到 native log。
        dbgLog("dx12ConfigureSurface FAILED %dx%d mode=%d: %s",
            width, height, presentMode, err.c_str());
        return JNI_FALSE;
    }
    dbgLogInfo("dx12ConfigureSurface: ok %dx%d mode=%d", width, height, presentMode);
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12AcquireSurface(
    JNIEnv* env, jclass, jlong surface) {
    std::string err;
    if (!acquireSurface(toSurface(surface), err)) {
        std::fprintf(stderr, "[dx12] dx12AcquireSurface: %s\n", err.c_str());
        return JNI_FALSE;
    }
    // 逐帧诊断（每帧 1 次 stderr+文件 flush）→ DEBUG，需 DX12_LOG_VERBOSE=1 才输出。
    dbgLogDebug("acquireSurface: ok surface=%p", toSurface(surface));
    return JNI_TRUE;
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12BlitSurface(
    JNIEnv* env, jclass, jlong ctx, jlong surface, jlong texture) {
    std::string err;
    if (!blitSurface(toCtx(ctx), toSurface(surface), toObject(texture), err)) {
        std::fprintf(stderr, "[dx12] dx12BlitSurface: %s\n", err.c_str());
        return;
    }
    dbgLogInfo("blitSurface: ok ctx=%p surface=%p texture=%p",
        toCtx(ctx), toSurface(surface), toObject(texture));
}

// HUD-after-upscale：Java 每次 blitSurface 之前推送 GUI 颜色纹理句柄。
// 0 = 关闭覆盖（原生侧完全跳过，行为与旧版一致）。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetHudOverlay(
    JNIEnv*, jclass, jlong texture, jint width, jint height) {
    setHudOverlayTexture((uintptr_t)texture,
        (UINT)(width < 0 ? 0 : width), (UINT)(height < 0 ? 0 : height));
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetUpscaleParams(
    JNIEnv*, jclass, jint mode, jfloat sharpness) {
    setBlitUpscaleParams((int)mode, (float)sharpness);
    dbgLogInfo("dx12SetUpscaleParams: mode=%d sharpness=%.2f", (int)mode, (float)sharpness);
}

// HDR10 呈现（dx12_hdr.h）：mode 0=off / 1=auto / 2=force，paperWhiteNits 为
// SDR 白在 HDR 容器里的绝对亮度（默认 203 nits）。必须在第一个 surface 创建前
// 推送（Dx12Backend.pushHdrConfig）；DLL 可能比 Java 旧 → 调用方 try/catch。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetHdrConfig(
    JNIEnv*, jclass, jint mode, jint paperWhiteNits) {
    dx12mc::hdrSetConfig((int)mode, (int)paperWhiteNits);
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetHdrStatus(
    JNIEnv* env, jclass) {
    return env->NewStringUTF(dx12mc::hdrStatusText().c_str());
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetFrameGenParams(
    JNIEnv*, jclass, jint mode, jfloat weight) {
    setFrameGenParams((int)mode, (float)weight);
    dbgLogInfo("dx12SetFrameGenParams: mode=%d weight=%.2f", (int)mode, (float)weight);
}

// NGX（DLSS）配置推送：设备创建后由 Java 侧调用一次。
// App ID / Project ID 都为空时，原生侧只记一条日志并保持 DLSS 通道关闭。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetNgxConfig(
    JNIEnv* env, jclass, jstring appId, jstring projectId, jstring appDataPath) {
    auto read = [&](jstring s) -> std::string {
        if (!s) {
            return std::string();
        }
        const char* c = env->GetStringUTFChars(s, nullptr);
        std::string out = c ? c : "";
        if (c) {
            env->ReleaseStringUTFChars(s, c);
        }
        return out;
    };
    ngxSetConfig(read(appId), read(projectId), read(appDataPath));
}

// 返回一行 NGX 状态供「图形增强」页显示（详细原因仍写 debug.log）。
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetNgxStatus(
    JNIEnv* env, jclass) {
    NgxState st = ngxGetState();
    std::string text;
    if (!st.configured) {
        text = "NGX: 未配置 App ID，DLSS 关闭";
    } else if (!st.initialized) {
        text = "NGX: 初始化失败（详见 debug.log）";
    } else {
        text = std::string("NGX: 已就绪 · DLSS 超分")
            + (st.dlssAvailable ? "可用" : "不可用") + " · 帧生成"
            + (st.frameGenAvailable ? "可用" : "不可用");
    }
    return env->NewStringUTF(text.c_str());
}

// DLSS 渲染配置：Java 侧每次修改选项后推送。返回 DLSS 超分是否可用。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetDlssConfig(
    JNIEnv*, jclass, jboolean sr, jint quality, jint preset, jboolean fg,
    jint frames) {
    NgxDlssConfig cfg;
    cfg.srEnabled = sr == JNI_TRUE;
    cfg.quality = (int)quality;
    cfg.preset = (int)preset;
    cfg.fgEnabled = fg == JNI_TRUE;
    cfg.fgFrames = (int)frames;
    ngxDlssSetConfig(cfg);
    return ngxDlssIsSrAvailable() ? JNI_TRUE : JNI_FALSE;
}

// 每帧开始：清空捕获状态并推进原生帧号。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssBeginFrame(
    JNIEnv*, jclass, jboolean active, jboolean notRenderingGameFrames) {
    ngxDlssBeginFrame(active == JNI_TRUE, notRenderingGameFrames == JNI_TRUE);
}

// 世界渲染完成、深度尚未清除时捕获深度并生成相机运动矢量。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssCaptureFrame(
    JNIEnv* env, jclass, jlong ctx, jlong surface, jlong depthTex,
    jfloatArray data) {
    if (!data) return JNI_FALSE;
    jsize len = env->GetArrayLength(data);
    if (len <= 0) return JNI_FALSE;
    jfloat* buf = env->GetFloatArrayElements(data, nullptr);
    if (!buf) return JNI_FALSE;
    std::string err;
    bool ok = ngxDlssCaptureFrame(toCtx(ctx), toSurface(surface),
        toObject(depthTex), buf, (int)len, err);
    env->ReleaseFloatArrayElements(data, buf, JNI_ABORT);
    if (!ok && !err.empty()) {
        static std::string lastErr;
        if (err != lastErr) {
            lastErr = err;
            dbgLog("dx12DlssCaptureFrame: %s", err.c_str());
        }
    }
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssReset(
    JNIEnv*, jclass) {
    ngxDlssReset();
    // AMD FG 的时间历史同样失效（场景切换 / 传送 / 配置变化）。
    dx12mc::amdFgReset();
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssIsSrActive(
    JNIEnv*, jclass) {
    return ngxDlssIsSrActive() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssIsFgActive(
    JNIEnv*, jclass) {
    return ngxDlssIsFgActive() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssIsSrAvailable(
    JNIEnv*, jclass) {
    return ngxDlssIsSrAvailable() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DlssIsFgAvailable(
    JNIEnv*, jclass) {
    return ngxDlssIsFgAvailable() ? JNI_TRUE : JNI_FALSE;
}

// XeSS 超分配置：Java 侧每次修改选项后推送。返回 XeSS 是否可用。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetXessConfig(
    JNIEnv*, jclass, jboolean enabled, jint quality) {
    XessConfig cfg;
    cfg.enabled = enabled == JNI_TRUE;
    cfg.quality = (int)quality;
    xessSetConfig(cfg);
    return xessIsAvailable() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12XessIsAvailable(
    JNIEnv*, jclass) {
    return xessIsAvailable() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12XessIsActive(
    JNIEnv*, jclass) {
    return xessIsActive() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetXessStatus(
    JNIEnv* env, jclass) {
    std::string text = xessStatusText();
    return env->NewStringUTF(text.c_str());
}

// ---------------------------------------------------------------------------
// FSR 4 呈现路径：Java `Dx12GpuSurface.present()` 在 dx12PresentSurface 之前调用。
//
// 参数：
//   ctx      当前命令上下文句柄（游戏主列表；0 表示让原生侧用专用上下文）
//   surface  当前 swapchain surface
//   colorTex 主渲染目标颜色纹理（渲染分辨率，Dx12GpuTexture.handle()）
//   depthTex 主渲染目标深度纹理（可为 0 → 原生侧用合成常量深度）
//   mvTex    运动矢量纹理（当前未使用：0 表示由原生侧按捕获/合成规则生成）
//   renderW/H 渲染分辨率（0 → 由颜色纹理描述推导）
//
// 失败时只写文件日志，不影响随后照常进行的 present。
// ---------------------------------------------------------------------------
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12Fsr4Present(
    JNIEnv*, jclass, jlong ctx, jlong surface, jlong colorTex, jlong depthTex,
    jlong mvTex, jint renderW, jint renderH) {
    (void)mvTex;
    // ASYNC 渲染线程持有 Present 时，主线程的 present() 会被 dx12PresentSurface
    // 跳过；此处必须同样跳过，否则会在渲染线程仍在写 back buffer 时插队。
    if (gAsyncOwnsPresent || gAsyncRenderCtx != nullptr) {
        static bool sLogged = false;
        if (!sLogged) {
            sLogged = true;
            diagLogLine("[dx12-fsr] present-path skipped: async render thread owns present");
        }
        return JNI_FALSE;
    }
    std::string err;
    const bool ok = fsr4PresentToBackbuffer(toCtx(ctx), toSurface(surface),
        toObject(colorTex), toObject(depthTex), (UINT)(renderW < 0 ? 0 : renderW),
        (UINT)(renderH < 0 ? 0 : renderH), err);
    if (!ok && !err.empty()) {
        // 逐帧失败由 fsr4PresentToBackbuffer 内部按「原因变化」节流写盘；
        // 这里不再重复，只保证 JNI 层不会静默吞掉。
        dbgLogDebug("dx12Fsr4Present: %s", err.c_str());
    }
    return ok ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12Fsr4IsActive(
    JNIEnv*, jclass) {
    return fsr4IsActive() ? JNI_TRUE : JNI_FALSE;
}

// Java 侧推送主渲染目标的深度句柄与渲染分辨率（只在变化时调用）。
// blitSurfaceReal 在 endRenderPass 之后运行，拿不到深度，必须由这里补上。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12Fsr4SetPresentInputs(
    JNIEnv*, jclass, jlong depthTex, jlong mvTex, jint renderW, jint renderH) {
    fsr4SetPresentInputs((uintptr_t)depthTex, (uintptr_t)mvTex,
        (UINT)(renderW < 0 ? 0 : renderW), (UINT)(renderH < 0 ? 0 : renderH));
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12Fsr4IsAvailable(
    JNIEnv*, jclass) {
    return fsr4IsAvailable() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetFsr4Status(
    JNIEnv* env, jclass) {
    std::string text = fsr4StatusText();
    return env->NewStringUTF(text.c_str());
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12Fsr4SetConfig(
    JNIEnv*, jclass, jboolean enabled, jint quality) {
    Fsr4Config cfg;
    cfg.enabled = enabled == JNI_TRUE;
    cfg.quality = (int)quality;
    fsr4SetConfig(cfg);
    diagLogLine("[dx12-fsr] config pushed: enabled=%d quality=%d",
        (int)cfg.enabled, cfg.quality);
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12PresentSurface(
    JNIEnv*, jclass, jlong surface) {
    // P33 fix（重复 Present 修复）：ASYNC 路径下，渲染线程在 submitCommandList 之后
    // 已经调用 presentSurface() 完成本帧的 Present，并置 gAsyncOwnsPresent=true。
    // Java 侧 GpuSurface.present() 在 encoder.submit() 之后调用本函数，若再 Present
    // 一次，swapchain 会连续 flip 两次，其中一帧的 back buffer 从未被渲染写入
    // → 表现为窗口闪烁各种颜色。这里消费该标记并跳过重复 Present。
    // P61（多帧飞行-延迟结算）：Java 侧 submit() 不再阻塞等渲染线程完成，于是
    // GpuSurface.present()（紧跟 submit()）可能在渲染线程 SetEvent(submitDone) 之前
    // 就执行——此刻 gAsyncOwnsPresent 尚未置位，若只看该标记就会**重复 Present**：
    // 主线程的 Present 与渲染线程的 ExecuteCommandLists/Present 并发操作同一 swapchain
    // → DEVICE_REMOVED 0x887A0005（native.log: "presentSurface: FAILED HRESULT 0x887A0005"）。
    // gAsyncRenderCtx 由 asyncRenderBeginFrame 置为本帧 ctx，直到**下一帧**结算
    // （settlePendingSubmit → dx12AsyncRenderWaitComplete）才清空；因此只要它非空，
    // 就说明本帧已交给渲染线程、Present 必由其完成，主线程必须跳过。
    if (gAsyncOwnsPresent || gAsyncRenderCtx != nullptr) {
        gAsyncOwnsPresent = false;
        // 逐帧诊断（每帧 1 次 stderr+文件 flush）→ DEBUG，需 DX12_LOG_VERBOSE=1 才输出。
        dbgLogDebug("dx12PresentSurface: skipped (async render thread owns present) surface=%p",
            toSurface(surface));
        return;
    }
    presentSurface(toSurface(surface));
    // 注意：present 的真实结果（ok / OCCLUDED / MODE_CHANGED / FAILED）由
    // presentSurface() 内部 dbgLog 打印；此处不再无条件打 "ok"（会掩盖
    // OCCLUDED/MODE_CHANGED 导致 MC 误判 suboptimal 的根因）。
}

// 返回当前 acquire 的 back buffer 原始资源指针，供 Java 侧直接 blit/readback。
JNIEXPORT jlong JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetBackBufferHandle(
    JNIEnv*, jclass, jlong surface) {
    return (jlong)getBackBufferHandle(toSurface(surface));
}

// P6 诊断：读回指定纹理 3x3 采样像素，返回 Java int[]（[r,g,b,a] × 9）。
// 用此函数直接读 render pass 的 colorTexture，判断渲染写入是否成功。
JNIEXPORT jintArray JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12ReadbackTexturePixels(
    JNIEnv* env, jclass, jlong texHandle) {
    std::string err;
    DeviceContext& ctx = deviceContextForJni();
    Dx12Object* tex = toObject(texHandle);
    if (!ctx.device || !ctx.queue || !tex || tex->kind != Dx12Object::Kind::Texture || !tex->resource) {
        std::fprintf(stderr, "[dx12] dx12ReadbackTexturePixels: invalid handle=%p kind=%d\n",
            tex, (int)(tex ? (int)tex->kind : -1));
        return nullptr;
    }
    if (!deviceWaitIdle(err)) {
        std::fprintf(stderr, "[dx12] dx12ReadbackTexturePixels: waitIdle failed: %s\n", err.c_str());
        return nullptr;
    }
    ID3D12Resource* r = tex->resource.Get();
    D3D12_RESOURCE_DESC td = r->GetDesc();
    UINT w = (UINT)td.Width, h = (UINT)td.Height;
    if (w == 0 || h == 0 || w > 16384 || h > 16384) {
        std::fprintf(stderr, "[dx12] dx12ReadbackTexturePixels: bad dims %ux%u\n", w, h);
        return nullptr;
    }
    DXGI_FORMAT fmt = td.Format;
    UINT bpp = 4;
    DXGI_FORMAT fbFmt = DXGI_FORMAT_R8G8B8A8_UNORM;
    switch (fmt) {
        case DXGI_FORMAT_R8G8B8A8_UNORM:
        case DXGI_FORMAT_R8G8B8A8_UINT:
        case DXGI_FORMAT_B8G8R8A8_UNORM:
        case DXGI_FORMAT_R8G8B8A8_SNORM:
        case DXGI_FORMAT_R8G8B8A8_SINT:
            bpp = 4; fbFmt = DXGI_FORMAT_R8G8B8A8_UNORM; break;
        case DXGI_FORMAT_R16G16B16A16_UNORM:
        case DXGI_FORMAT_R16G16B16A16_SNORM:
        case DXGI_FORMAT_R16G16B16A16_UINT:
        case DXGI_FORMAT_R16G16B16A16_SINT:
        case DXGI_FORMAT_R16G16B16A16_FLOAT:
            bpp = 8; fbFmt = DXGI_FORMAT_R16G16B16A16_UNORM; break;
        case DXGI_FORMAT_R32G32B32A32_FLOAT:
        case DXGI_FORMAT_R32G32B32A32_UINT:
        case DXGI_FORMAT_R32G32B32A32_SINT:
            bpp = 16; fbFmt = DXGI_FORMAT_R32G32_FLOAT; break;
        default:
            bpp = 4; fbFmt = DXGI_FORMAT_R8G8B8A8_UNORM; break;
    }
    UINT64 rowBytes = (UINT64)w * bpp;
    UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    UINT64 total = pitch * h;

    static ComPtr<ID3D12Resource> staging;
    static ComPtr<ID3D12CommandAllocator> alloc;
    static ComPtr<ID3D12GraphicsCommandList> cl;
    if (!staging || staging->GetDesc().Width < total) {
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = total; desc.Height = 1; desc.DepthOrArraySize = 1;
        desc.MipLevels = 1; desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        if (FAILED(ctx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) {
            std::fprintf(stderr, "[dx12] readback staging create failed\n");
            return nullptr;
        }
    }
    if (!alloc) {
        ctx.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc));
    }
    if (!cl) {
        ctx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(&cl));
    } else {
        alloc->Reset();
        cl->Reset(alloc.Get(), nullptr);
    }
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = r;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    cl->ResourceBarrier(1, &b);
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = r;
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    src.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = staging.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dst.PlacedFootprint.Offset = 0;
    dst.PlacedFootprint.Footprint.Format = fbFmt;
    dst.PlacedFootprint.Footprint.Width = w;
    dst.PlacedFootprint.Footprint.Height = h;
    dst.PlacedFootprint.Footprint.Depth = 1;
    dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch;
    cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
    cl->ResourceBarrier(1, &b);
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    ctx.queue->ExecuteCommandLists(1, lists);
    UINT64 fv = ++ctx.queueFenceValue;
    ctx.queue->Signal(ctx.queueFence.Get(), fv);
    if (!waitForQueueFenceValue(fv, 5'000'000'000ULL, err)) {
        std::fprintf(stderr, "[dx12] dx12ReadbackTexturePixels: wait timeout\n");
        return nullptr;
    }
    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) {
        std::fprintf(stderr, "[dx12] dx12ReadbackTexturePixels: Map failed\n");
        return nullptr;
    }
    const uint8_t* base = (const uint8_t*)ptr;
    int xs[3] = { 0, (int)w / 2, (int)w - 1 };
    int ys[3] = { 0, (int)h / 2, (int)h - 1 };
    jintArray arr = env->NewIntArray(36);
    if (arr) {
        jint* pixels = env->GetIntArrayElements(arr, nullptr);
        for (int yi = 0; yi < 3; ++yi) {
            for (int xi = 0; xi < 3; ++xi) {
                const uint8_t* p = base + (UINT64)ys[yi] * pitch + (UINT64)xs[xi] * bpp;
                int idx2 = (yi * 3 + xi) * 4;
                pixels[idx2 + 0] = p[0];
                pixels[idx2 + 1] = p[1];
                pixels[idx2 + 2] = p[2];
                pixels[idx2 + 3] = p[3];
            }
        }
        env->ReleaseIntArrayElements(arr, pixels, 0);
        std::fprintf(stderr, "[dx12-java] rbTex %dx%d center=(%d,%d) RGBA=(%d,%d,%d,%d) black=%d\n",
            w, h, xs[1], ys[1],
            base[ys[1]*pitch+xs[1]*bpp], base[ys[1]*pitch+xs[1]*bpp+1],
            base[ys[1]*pitch+xs[1]*bpp+2], base[ys[1]*pitch+xs[1]*bpp+3],
            (base[0]==0&&base[1]==0&&base[2]==0&&base[3]==0) ? 1 : 0);
    }
    staging->Unmap(0, nullptr);
    return arr;
}

// P27 诊断：把指定纹理完整 dump 为 BMP + ASCII 缩略图。
// 复用 dbgReadbackTexturePixels（内部 waitIdle + 独立命令列表拷贝 +
// dbgDumpPixelsToFile 写 dx12_dump_<tag>.bmp，并在日志打印 ASCII 缩略图）。
// 注意：调用时纹理应处于 COMMON 状态（render pass 结束后），否则 barrier 验证失败。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DumpTextureToFile(
    JNIEnv* env, jclass, jlong texHandle, jstring tag) {
    const char* ctag = tag ? env->GetStringUTFChars(tag, nullptr) : nullptr;
    dbgReadbackTexturePixels(toObject(texHandle), ctag ? ctag : "tex");
    if (ctag) env->ReleaseStringUTFChars(tag, ctag);
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12IsSurfaceSuboptimal(
    JNIEnv* env, jclass, jlong surface) {
    Dx12Surface* s = toSurface(surface);
    return s ? (s->suboptimal ? JNI_TRUE : JNI_FALSE) : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DestroySurface(
    JNIEnv*, jclass, jlong surface) {
    destroySurface(toSurface(surface));
}

// P6 诊断：返回当前 active surface 的 native handle（用于 readback 游戏实际画面）。
// getActiveSurface() 在 acquireSurface 时被设置为最近创建/acquire 的 surface。
JNIEXPORT jlong JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetActiveSurfaceHandle(
    JNIEnv*, jclass) {
    Dx12Surface* s = getActiveSurface();
    return s ? static_cast<jlong>(reinterpret_cast<uintptr_t>(s)) : 0L;
}

// P6 诊断：读回当前 back buffer 采样像素，返回 Java int[]（[r,g,b,a] × 9）。
// 用 JNI 直接传值进 Java，避免 fprintf(stderr) 被 PCL 启动器丢弃。
JNIEXPORT jintArray JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12ReadbackSurfacePixels(
    JNIEnv* env, jclass, jlong surface) {
    std::string err;
    DeviceContext& ctx = deviceContextForJni();
    Dx12Surface* s = toSurface(surface);
    if (!ctx.device || !ctx.queue || !s || s->backBuffers.empty()) {
        std::fprintf(stderr, "[dx12] dx12ReadbackSurfacePixels: %s\n",
            (!ctx.device || !ctx.queue) ? "device not initialized" : "surface has no back buffers");
        return nullptr;
    }
    if (!deviceWaitIdle(err)) {
        std::fprintf(stderr, "[dx12] dx12ReadbackSurfacePixels: deviceWaitIdle failed: %s\n", err.c_str());
        return nullptr;
    }
    int idx = s->currentImageIndex;
    if (idx < 0 || idx >= (int)s->backBuffers.size()) {
        if (s->lastBlitIndex >= 0 && s->lastBlitIndex < (int)s->backBuffers.size()) {
            idx = s->lastBlitIndex;
        } else {
            idx = (int)s->swapChain->GetCurrentBackBufferIndex();
        }
    }
    if (idx < 0 || idx >= (int)s->backBuffers.size()) {
        std::fprintf(stderr, "[dx12] dx12ReadbackSurfacePixels: no valid back buffer (idx=%d)\n", idx);
        return nullptr;
    }
    ID3D12Resource* bb = s->backBuffers[(size_t)idx].Get();
    D3D12_RESOURCE_DESC bd = bb->GetDesc();
    UINT w = (UINT)bd.Width, h = bd.Height;
    // P6 诊断：打印当前读回的 surface 地址和尺寸，确认是哪个 surface
    std::fprintf(stderr, "[dx12] readback surf=0x%p idx=%d w=%u h=%u\n",
        (void*)s, idx, w, h);

    // 复用 staging + allocator（静态缓存）
    static ComPtr<ID3D12Resource> staging;
    static ComPtr<ID3D12CommandAllocator> alloc;
    static ComPtr<ID3D12GraphicsCommandList> cl;
    UINT64 rowBytes = (UINT64)w * 4;
    UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    UINT64 total = pitch * h;
    if (!staging || staging->GetDesc().Width < total) {
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = total; desc.Height = 1; desc.DepthOrArraySize = 1;
        desc.MipLevels = 1; desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        if (FAILED(ctx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) {
            std::fprintf(stderr, "[dx12] readback staging create failed\n");
            return nullptr;
        }
    }
    if (!alloc) {
        ctx.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc));
    }
    if (!cl) {
        ctx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(&cl));
    } else {
        alloc->Reset();
        cl->Reset(alloc.Get(), nullptr);
    }
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = bb;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    cl->ResourceBarrier(1, &b);
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = bb;
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    src.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = staging.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dst.PlacedFootprint.Offset = 0;
    dst.PlacedFootprint.Footprint.Format = bd.Format;
    dst.PlacedFootprint.Footprint.Width = w;
    dst.PlacedFootprint.Footprint.Height = h;
    dst.PlacedFootprint.Footprint.Depth = 1;
    dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch;
    cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_PRESENT;
    cl->ResourceBarrier(1, &b);
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    ctx.queue->ExecuteCommandLists(1, lists);
    UINT64 fv = ++ctx.queueFenceValue;
    ctx.queue->Signal(ctx.queueFence.Get(), fv);
    if (!waitForQueueFenceValue(fv, 5'000'000'000ULL, err)) {
        std::fprintf(stderr, "[dx12] readback wait timeout\n");
        return nullptr;
    }
    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) {
        std::fprintf(stderr, "[dx12] readback Map failed\n");
        return nullptr;
    }
    const uint8_t* base = (const uint8_t*)ptr;
    const bool hdrTexels = (bd.Format == kHdrSwapChainFormat);
    int xs[3] = { 0, (int)w / 2, (int)w - 1 };
    int ys[3] = { 0, (int)h / 2, (int)h - 1 };
    jintArray arr = env->NewIntArray(36);  // 9 pixels × 4 components
    if (!arr) {
        std::fprintf(stderr, "[dx12] readback: NewIntArray(36) failed\n");
    } else {
        jint* pixels = env->GetIntArrayElements(arr, nullptr);
        for (int yi = 0; yi < 3; ++yi) {
            for (int xi = 0; xi < 3; ++xi) {
                const uint8_t* p = base + (UINT64)ys[yi] * pitch + (UINT64)xs[xi] * 4;
                uint8_t c[4] = {0, 0, 0, 0};
                hdrDecodeTexelToSdr8(p, bd.Format, c);
                int idx2 = (yi * 3 + xi) * 4;
                pixels[idx2 + 0] = c[0];   // R
                pixels[idx2 + 1] = c[1];   // G
                pixels[idx2 + 2] = c[2];   // B
                pixels[idx2 + 3] = c[3];   // A
            }
        }
        env->ReleaseIntArrayElements(arr, pixels, 0);
        uint8_t centre[4] = {0, 0, 0, 0};
        hdrDecodeTexelToSdr8(base + (UINT64)ys[1] * pitch + (UINT64)xs[1] * 4,
            bd.Format, centre);
        uint8_t corner[4] = {0, 0, 0, 0};
        hdrDecodeTexelToSdr8(base, bd.Format, corner);
        std::fprintf(stderr, "[dx12-java] readback %dx%d%s center=(%d,%d)=(%d,%d,%d,%d) corners=%d black=%d\n",
            w, h, hdrTexels ? " [HDR10 PQ->SDR]" : "", xs[1], ys[1],
            centre[0], centre[1], centre[2], centre[3],
            (!corner[0] || !corner[1] || !corner[2]) ? 1 : 0,
            (!corner[0] && !corner[1] && !corner[2] && !corner[3]) ? 1 : 0);
    }
    staging->Unmap(0, nullptr);
    return arr;
}

// FG presented-frame dump (2026-12-10): writes the CURRENT swapchain back buffer
// - under amd_fg=1 that is the FFX FrameInterpolationSwapchain buffer, i.e. the
// frame that was actually presented (rendered or generated) - to a P6 PPM file.
// Diagnostic only; callers throttle it (see Dx12RtShadowDriver's env trigger).
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12DumpSurfaceToPpm(
    JNIEnv* env, jclass, jlong surface, jstring path) {
    std::string err;
    DeviceContext& ctx = deviceContextForJni();
    Dx12Surface* s = toSurface(surface);
    if (!ctx.device || !ctx.queue || !s || s->backBuffers.empty()) return JNI_FALSE;
    if (!path) return JNI_FALSE;
    if (!deviceWaitIdle(err)) return JNI_FALSE;
    int idx = s->currentImageIndex;
    if (idx < 0 || idx >= (int)s->backBuffers.size()) {
        if (s->lastBlitIndex >= 0 && s->lastBlitIndex < (int)s->backBuffers.size()) {
            idx = s->lastBlitIndex;
        } else {
            idx = (int)s->swapChain->GetCurrentBackBufferIndex();
        }
    }
    if (idx < 0 || idx >= (int)s->backBuffers.size()) return JNI_FALSE;
    ID3D12Resource* bb = s->backBuffers[(size_t)idx].Get();
    const D3D12_RESOURCE_DESC bd = bb->GetDesc();
    const UINT w = (UINT)bd.Width, h = bd.Height;
    if (bd.Format != DXGI_FORMAT_R8G8B8A8_UNORM && bd.Format != DXGI_FORMAT_B8G8R8A8_UNORM
        && bd.Format != kHdrSwapChainFormat) {
        return JNI_FALSE;
    }
    static ComPtr<ID3D12Resource> staging;
    static ComPtr<ID3D12CommandAllocator> alloc;
    static ComPtr<ID3D12GraphicsCommandList> cl;
    const UINT64 rowBytes = (UINT64)w * 4;
    const UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    const UINT64 total = pitch * h;
    if (!staging || staging->GetDesc().Width < total) {
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = total; desc.Height = 1; desc.DepthOrArraySize = 1;
        desc.MipLevels = 1; desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        if (FAILED(ctx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc,
            D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) {
            return JNI_FALSE;
        }
    }
    if (!alloc) ctx.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT, IID_PPV_ARGS(&alloc));
    if (!cl) {
        ctx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(), nullptr,
            IID_PPV_ARGS(&cl));
    } else {
        alloc->Reset();
        cl->Reset(alloc.Get(), nullptr);
    }
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = bb;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    cl->ResourceBarrier(1, &b);
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = bb;
    src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    src.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = staging.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dst.PlacedFootprint.Offset = 0;
    dst.PlacedFootprint.Footprint.Format = bd.Format;
    dst.PlacedFootprint.Footprint.Width = w;
    dst.PlacedFootprint.Footprint.Height = h;
    dst.PlacedFootprint.Footprint.Depth = 1;
    dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch;
    cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_PRESENT;
    cl->ResourceBarrier(1, &b);
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    ctx.queue->ExecuteCommandLists(1, lists);
    const UINT64 fv = ++ctx.queueFenceValue;
    ctx.queue->Signal(ctx.queueFence.Get(), fv);
    if (!waitForQueueFenceValue(fv, 5'000'000'000ULL, err)) return JNI_FALSE;
    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) return JNI_FALSE;
    const char* p = env->GetStringUTFChars(path, nullptr);
    if (!p) {
        staging->Unmap(0, nullptr);
        return JNI_FALSE;
    }
    bool ok = false;
    if (FILE* f = std::fopen(p, "wb")) {
        std::fprintf(f, "P6\n%u %u\n255\n", w, h);
        const uint8_t* base = (const uint8_t*)ptr;
        std::vector<uint8_t> row((size_t)w * 3);
        const bool hdrTexels = (bd.Format == kHdrSwapChainFormat);
        for (UINT y = 0; y < h; ++y) {
            const uint8_t* srow = base + (UINT64)y * pitch;
            for (UINT x = 0; x < w; ++x) {
                const uint8_t* px = srow + (UINT64)x * 4;
                if (hdrTexels) {
                    // HDR10 背缓冲是 PQ 码；解码回 SDR，PPM 与 SDR 会话可直接比较。
                    uint8_t c[4] = {0, 0, 0, 0};
                    hdrDecodeTexelToSdr8(px, bd.Format, c);
                    row[(size_t)x * 3 + 0] = c[0];
                    row[(size_t)x * 3 + 1] = c[1];
                    row[(size_t)x * 3 + 2] = c[2];
                } else {
                    // BGRA and RGBA both land here: swap the first two channels for BGRA.
                    row[(size_t)x * 3 + 0] = bd.Format == DXGI_FORMAT_B8G8R8A8_UNORM ? px[2] : px[0];
                    row[(size_t)x * 3 + 1] = px[1];
                    row[(size_t)x * 3 + 2] = bd.Format == DXGI_FORMAT_B8G8R8A8_UNORM ? px[0] : px[2];
                }
            }
            std::fwrite(row.data(), 1, row.size(), f);
        }
        std::fclose(f);
        ok = true;
    }
    env->ReleaseStringUTFChars(path, p);
    staging->Unmap(0, nullptr);
    return ok ? JNI_TRUE : JNI_FALSE;
}

// RTX-Remix-style local block lights (Remix port phase 1).
// `rtx_lights` switch + cap; the light data itself lands via dx12RtxLightsSet and
// lives in native/src/rtx_lights.h (consumed by NRC GI / RT shadows in later steps).
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxLightsConfigure(
    JNIEnv*, jclass, jboolean enabled, jint maxLights) {
    using namespace dx12mc;
    const bool on = enabled == JNI_TRUE;
    const int cap = (int)maxLights;
    if (on == gRtxLightsNativeEnabled && cap == gRtxLightsNativeMax) return;
    gRtxLightsNativeEnabled = on;
    gRtxLightsNativeMax = cap;
    if (!on) rtxLightsClear();
    diagLogLine("[dx12-rtx] lights config: enabled=%d max=%d (Remix port phase 1)",
        (int)on, cap);
}

// Packed light update from RtxLightCollector: 8 floats per light
// (x,y,z, r,g,b, intensity, range). Logged only when the count changes.
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxLightsSet(
    JNIEnv* env, jclass, jint count, jfloatArray data) {
    using namespace dx12mc;
    if (!gRtxLightsNativeEnabled) return;
    const int cap = (gRtxLightsNativeMax > 0) ? gRtxLightsNativeMax : kRtxMaxLights;
    int stored = 0;
    if (count > 0 && data) {
        const jsize n = env->GetArrayLength(data);
        const int want = (int)count * kRtxFloatsPerLight;
        if (n >= want) {
            jfloat* p = env->GetFloatArrayElements(data, nullptr);
            if (p) {
                stored = rtxLightsSet(reinterpret_cast<const float*>(p), (int)count, cap);
                env->ReleaseFloatArrayElements(data, p, JNI_ABORT);
            }
        }
    } else {
        rtxLightsClear();
    }
    static int lastLogged = -1;
    if (stored != lastLogged) {
        lastLogged = stored;
        if (stored > 0 && (int)count * kRtxFloatsPerLight >= kRtxFloatsPerLight) {
            const float* L = gRtxLightData;
            diagLogLine("[dx12-rtx] lights buffer: count=%d pos=(%.1f,%.1f,%.1f) "
                "rgb=(%.2f,%.2f,%.2f) intensity=%.2f range=%.1f",
                stored, (double)L[0], (double)L[1], (double)L[2], (double)L[3],
                (double)L[4], (double)L[5], (double)L[6], (double)L[7]);
        } else {
            diagLogLine("[dx12-rtx] lights buffer: count=0");
        }
    }
}

// RTGI radiance-pipeline selector (Remix/RTGI rewrite).
// mode 0 = legacy sun-cone visibility mask (shipped), 1 = RTGI radiance mode.
// The latch lives in dx12_rt_scene.cpp so the RT dispatch can read it without a
// second global; it logs the mode change (including the radiance pass state).
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxLightingConfigure(
    JNIEnv*, jclass, jint mode) {
    rtSetLightingMode((mode == 1) ? 1 : 0);
}

// Number of block lights currently stored (0 when rtx_lights is off). The Java
// driver writes it into the radiance pass's uniform (Misc.x) so a pixel's light
// loop can reject stale grid indices after a light disappears.
JNIEXPORT jint JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxLightsCount(
    JNIEnv*, jclass) {
    return gRtxLightsNativeEnabled ? (jint)gRtxLightCount : 0;
}

}  // extern "C"
// ---- LabPBR material table (phase 1b foundation) ---------------------------
// Java resolves per-block linear albedo + _n/_s sidecar flags once (ResourceManager
// textures, any pack) and uploads the compact table here. The block-id grid and the
// true-albedo consumer land in the next slice; this keeps the data native-side.
namespace {
struct RtxBlockMaterialRow {
    int blockId;
    float r;
    float g;
    float b;
    int flags;   // bit0 = _n sidecar, bit1 = _s sidecar
};
std::vector<RtxBlockMaterialRow> gBlockMaterials;
std::mutex gBlockMaterialsMutex;
}  // namespace

extern "C" {
static void uploadMaterialTableGpu(DeviceContext& dev,
                                   const std::vector<RtxBlockMaterialRow>& rows);
static void uploadSectionGridsGpu(DeviceContext& dev);

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxMaterialsSet(
    JNIEnv* env, jclass, jint count, jintArray blockIds, jfloatArray rgb, jintArray flags) {
    std::lock_guard<std::mutex> lk(gBlockMaterialsMutex);
    gBlockMaterials.clear();
    if (count <= 0 || blockIds == nullptr || rgb == nullptr || flags == nullptr) {
        return;
    }
    const jsize idLen = env->GetArrayLength(blockIds);
    const jsize rgbLen = env->GetArrayLength(rgb);
    const jsize flagLen = env->GetArrayLength(flags);
    if (idLen < count || rgbLen < count * 3 || flagLen < count) {
        return;
    }
    jint* ids = env->GetIntArrayElements(blockIds, nullptr);
    jfloat* colours = env->GetFloatArrayElements(rgb, nullptr);
    jint* sidecars = env->GetIntArrayElements(flags, nullptr);
    if (!ids || !colours || !sidecars) {
        if (ids) env->ReleaseIntArrayElements(blockIds, ids, JNI_ABORT);
        if (colours) env->ReleaseFloatArrayElements(rgb, colours, JNI_ABORT);
        if (sidecars) env->ReleaseIntArrayElements(flags, sidecars, JNI_ABORT);
        return;
    }
    gBlockMaterials.reserve((size_t)count);
    int normal = 0;
    int specular = 0;
    for (int i = 0; i < count; ++i) {
        RtxBlockMaterialRow row;
        row.blockId = ids[i];
        row.r = colours[i * 3 + 0];
        row.g = colours[i * 3 + 1];
        row.b = colours[i * 3 + 2];
        row.flags = sidecars[i];
        if (row.flags & 1) ++normal;
        if (row.flags & 2) ++specular;
        gBlockMaterials.push_back(row);
    }
    env->ReleaseIntArrayElements(blockIds, ids, JNI_ABORT);
    env->ReleaseFloatArrayElements(rgb, colours, JNI_ABORT);
    env->ReleaseIntArrayElements(flags, sidecars, JNI_ABORT);
    // LabPBR 1b GPU stage: mirror the CPU table into a structured buffer for the shader side.
    uploadMaterialTableGpu(deviceContextForJni(), gBlockMaterials);
    diagLogLine("[rt-materials] table uploaded: entries=%d labpbr_n=%d labpbr_s=%d",
        (int)gBlockMaterials.size(), normal, specular);
}

JNIEXPORT jint JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxMaterialsCount(
    JNIEnv*, jclass) {
    std::lock_guard<std::mutex> lk(gBlockMaterialsMutex);
    return (jint)gBlockMaterials.size();
}
// ---- LabPBR phase 1b: per-section block material grid ----------------------
// Java writes 16x16x16 block-material ids per section (the same hash ids as the
// table). Native keeps them for the albedo/roughness consumer that follows.
namespace {
std::unordered_map<long long, std::vector<int>> gSectionMaterials;
std::mutex gSectionMaterialsMutex;
}  // namespace

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtSectionMaterials(
    JNIEnv* env, jclass, jlong node, jintArray ids) {
    if (ids == nullptr) {
        return;
    }
    const jsize n = env->GetArrayLength(ids);
    if (n < 4096) {
        return;
    }
    jint* p = env->GetIntArrayElements(ids, nullptr);
    if (!p) {
        return;
    }
    {
        std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
        auto& grid = gSectionMaterials[(long long)node];
        grid.assign(p, p + 4096);
    }
    env->ReleaseIntArrayElements(ids, p, JNI_ABORT);
    uploadSectionGridsGpu(deviceContextForJni());
    static long long logged = 0;
    long long count = 0;
    int probeId = 0;
    int probeCell = -1;
    {
        std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
        count = (long long)gSectionMaterials.size();
        auto it = gSectionMaterials.find((long long)node);
        if (it != gSectionMaterials.end()) {
            for (int i = 0; i < 4096; ++i) {
                if (it->second[i] != 0) { probeId = it->second[i]; probeCell = i; break; }
            }
        }
    }
    if (probeId != 0) {
        float pr = 0.0f, pg = 0.0f, pb = 0.0f;
        bool found = false;
        {
            std::lock_guard<std::mutex> lk(gBlockMaterialsMutex);
            for (const RtxBlockMaterialRow& row : gBlockMaterials) {
                if (row.blockId == probeId) { pr = row.r; pg = row.g; pb = row.b; found = true; break; }
            }
        }
        static bool loggedSelfCheck = false;
        if (!loggedSelfCheck) {
            loggedSelfCheck = true;
            diagLogLine("[rt-materials] grid self-check: node=%lld cell=%d id=%d found=%d albedo=(%.3f,%.3f,%.3f)",
                (long long)node, probeCell, probeId, found ? 1 : 0, (double)pr, (double)pg, (double)pb);
        }
    }
    if (logged == 0 || count % 64 == 0) {
        logged = count;
        diagLogLine("[rt-materials] section grids: %lld (node=%lld)", count, (long long)node);
    }
}

JNIEXPORT jint JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtMaterialSections(
    JNIEnv*, jclass) {
    std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
    return (jint)gSectionMaterials.size();
}

JNIEXPORT jint JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtMaterialAt(
    JNIEnv*, jclass, jint x, jint y, jint z) {
    const int sx = x >> 4;
    const int sy = y >> 4;
    const int sz = z >> 4;
    // Matches Minecraft SectionPos.asLong: x<<42 | z<<20 | y.
    const long long node = ((long long)(sx & 0x3FFFFF) << 42) |
                           ((long long)(sz & 0x3FFFFF) << 20) |
                           (long long)(sy & 0xFFFFF);
    std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
    auto it = gSectionMaterials.find(node);
    if (it == gSectionMaterials.end()) {
        return 0;
    }
    const int lx = x & 15;
    const int ly = y & 15;
    const int lz = z & 15;
    return it->second[(ly * 16 + lz) * 16 + lx];
}
// LabPBR 1b: CPU-side reference lookup (grid -> table -> linear albedo). The GPU consumer
// mirrors exactly this: section node from the world position, 16^3 grid cell, then the table
// row for that block id. Returns {r,g,b,found}.
JNIEXPORT jfloatArray JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtxMaterialAlbedoAt(
    JNIEnv* env, jclass, jint x, jint y, jint z) {
    float out[4] = {0.0f, 0.0f, 0.0f, 0.0f};
    const int sx = x >> 4;
    const int sy = y >> 4;
    const int sz = z >> 4;
    const long long node = ((long long)(sx & 0x3FFFFF) << 42) |
                           ((long long)(sz & 0x3FFFFF) << 20) |
                           (long long)(sy & 0xFFFFF);
    int blockId = 0;
    {
        std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
        auto it = gSectionMaterials.find(node);
        if (it != gSectionMaterials.end()) {
            const int lx = x & 15;
            const int ly = y & 15;
            const int lz = z & 15;
            blockId = it->second[(ly * 16 + lz) * 16 + lx];
        }
    }
    if (blockId != 0) {
        std::lock_guard<std::mutex> lk(gBlockMaterialsMutex);
        for (const RtxBlockMaterialRow& row : gBlockMaterials) {
            if (row.blockId == blockId) {
                out[0] = row.r;
                out[1] = row.g;
                out[2] = row.b;
                out[3] = 1.0f;
                break;
            }
        }
    }
    jfloatArray arr = env->NewFloatArray(4);
    if (arr != nullptr) {
        env->SetFloatArrayRegion(arr, 0, 4, out);
    }
    return arr;
}
// LabPBR 1b GPU stage: the material table as a structured buffer (16 B rows:
// uint blockId, then r/g/b as float bit patterns so the shader can read either way).
namespace {
struct RtxMaterialGpu {
    std::vector<Microsoft::WRL::ComPtr<ID3D12Resource>> retired;  // old buffers frames may still read
    Microsoft::WRL::ComPtr<ID3D12Resource> table;
    Microsoft::WRL::ComPtr<ID3D12Resource> tableHash;
    Microsoft::WRL::ComPtr<ID3D12Resource> flags;
    Microsoft::WRL::ComPtr<ID3D12Resource> grids;
    Microsoft::WRL::ComPtr<ID3D12Resource> hash;
    Microsoft::WRL::ComPtr<ID3D12DescriptorHeap> heap;   // 3 SRVs: table, grids, hash
    UINT rows = 0;
    UINT tableHashSlots = 0;
    UINT gridSections = 0;
    UINT gridCapacitySections = 0;
    UINT gridCells = 0;
    UINT flagCount = 0;
    UINT hashSlots = 0;
};
RtxMaterialGpu gMaterialGpu;

// Rebuild the section-grid buffer and the node hash table from the CPU store.
// Called after every grid upload; grids are small (16 KiB per section), so a full
// rebuild keeps the GPU copy trivially consistent with the CPU one.
}  // namespace

static constexpr UINT kGridCapacitySections = 512;   // 512 * 16 KiB = 8 MiB
static constexpr UINT kSectionHashSlotCount = 4096;

// Stable GPU resources: the section-hash buffer is created once, the grids buffer is
// created/grown rarely. Both are rewritten in place, so the G-buffer's shared descriptor
// heap always points at valid resources (frames in flight can still read the old buffer
// when a growth happens, so it is retained).
static bool ensureMaterialGridBuffers(DeviceContext& dev, UINT sectionsNeeded) {
    if (!dev.device) {
        return false;
    }
    auto makeUpload = [&](UINT64 bytes) -> Microsoft::WRL::ComPtr<ID3D12Resource> {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_UPLOAD;
        hp.CreationNodeMask = 1;
        hp.VisibleNodeMask = 1;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        rd.Width = bytes;
        rd.Height = 1;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.Format = DXGI_FORMAT_UNKNOWN;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        Microsoft::WRL::ComPtr<ID3D12Resource> b;
        if (FAILED(dev.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
                D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&b)))) {
            return nullptr;
        }
        return b;
    };
    if (!gMaterialGpu.heap) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = 5;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        if (FAILED(dev.device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gMaterialGpu.heap)))) {
            return false;
        }
    }
    const UINT inc = dev.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    const D3D12_CPU_DESCRIPTOR_HANDLE base =
        gMaterialGpu.heap->GetCPUDescriptorHandleForHeapStart();
    if (!gMaterialGpu.hash) {
        auto hashBuf = makeUpload((UINT64)kSectionHashSlotCount * 16ull);
        if (!hashBuf) {
            return false;
        }
        D3D12_CPU_DESCRIPTOR_HANDLE h3 = base;
        h3.ptr += (SIZE_T)(inc * 3);
        D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
        sd.Format = DXGI_FORMAT_UNKNOWN;
        sd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
        sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        sd.Buffer.NumElements = kSectionHashSlotCount;
        sd.Buffer.StructureByteStride = 16;
        dev.device->CreateShaderResourceView(hashBuf.Get(), &sd, h3);
        gMaterialGpu.hash = hashBuf;
        gMaterialGpu.hashSlots = kSectionHashSlotCount;
    }
    if (!gMaterialGpu.grids || gMaterialGpu.gridCapacitySections < sectionsNeeded) {
        UINT newCap = kGridCapacitySections;
        while (newCap < sectionsNeeded) {
            newCap *= 2;
        }
        auto grids = makeUpload((UINT64)newCap * 4096ull * 4ull);
        if (!grids) {
            return false;
        }
        if (gMaterialGpu.grids) {
            gMaterialGpu.retired.push_back(gMaterialGpu.grids);
        }
        D3D12_CPU_DESCRIPTOR_HANDLE h2 = base;
        h2.ptr += (SIZE_T)(inc * 2);
        D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
        sd.Format = DXGI_FORMAT_UNKNOWN;
        sd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
        sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        sd.Buffer.NumElements = newCap * 4096u;
        sd.Buffer.StructureByteStride = 4;
        dev.device->CreateShaderResourceView(grids.Get(), &sd, h2);
        gMaterialGpu.grids = grids;
        gMaterialGpu.gridCapacitySections = newCap;
        gMaterialGpu.gridCells = newCap * 4096u;
    }
    return true;
}

static void uploadSectionGridsGpu(DeviceContext& dev) {
    if (!dev.device) {
        return;
    }
    std::vector<long long> nodes;
    std::vector<uint32_t> cells;
    {
        std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
        nodes.reserve(gSectionMaterials.size());
        cells.reserve(gSectionMaterials.size() * 4096u);
        for (const auto& kv : gSectionMaterials) {
            nodes.push_back(kv.first);
            cells.insert(cells.end(), kv.second.begin(), kv.second.end());
        }
    }
    if (nodes.empty()) {
        return;
    }
    if (!ensureMaterialGridBuffers(dev, (UINT)nodes.size())) {
        diagLogLine("[rt-materials] gpu grids: buffer creation failed");
        return;
    }
    auto writeBuf = [](ID3D12Resource* res, const void* data, size_t bytes) {
        if (!res || !data || bytes == 0) {
            return;
        }
        void* p = nullptr;
        if (FAILED(res->Map(0, nullptr, &p)) || p == nullptr) {
            return;
        }
        std::memcpy(p, data, bytes);
        res->Unmap(0, nullptr);
    };
    // In-place rewrite: same resources, so the shared descriptors stay valid.
    writeBuf(gMaterialGpu.grids.Get(), cells.data(), cells.size() * sizeof(uint32_t));
    std::vector<uint32_t> hash((size_t)gMaterialGpu.hashSlots * 4u, 0u);
    for (size_t i = 0; i < nodes.size(); ++i) {
        const uint64_t node = (uint64_t)nodes[i];
        const uint32_t lo = (uint32_t)(node & 0xFFFFFFFFull);
        const uint32_t hi = (uint32_t)(node >> 32);
        uint32_t slot = (lo ^ (hi * 2654435761u)) & (gMaterialGpu.hashSlots - 1u);
        for (UINT probe = 0; probe < gMaterialGpu.hashSlots; ++probe) {
            uint32_t* e = &hash[(size_t)slot * 4u];
            if (e[3] == 0u) {
                e[0] = lo;
                e[1] = hi;
                e[2] = (uint32_t)i;
                e[3] = 1u;
                break;
            }
            slot = (slot + 1u) & (gMaterialGpu.hashSlots - 1u);
        }
    }
    writeBuf(gMaterialGpu.hash.Get(), hash.data(), hash.size() * sizeof(uint32_t));
    gMaterialGpu.gridSections = (UINT)nodes.size();
    static UINT lastLogged = 0xFFFFFFFFu;
    if (gMaterialGpu.gridSections != lastLogged) {
        lastLogged = gMaterialGpu.gridSections;
        diagLogLine("[rt-materials] gpu grids: sections=%u cells=%u hash=%u",
            (unsigned)gMaterialGpu.gridSections, (unsigned)cells.size(),
            (unsigned)gMaterialGpu.hashSlots);
    }
}
static void uploadMaterialTableGpu(DeviceContext& dev,
                                   const std::vector<RtxBlockMaterialRow>& rows) {
    if (!dev.device || rows.empty()) {
        return;
    }
    const UINT64 bytes = (UINT64)rows.size() * 16ull;
    D3D12_HEAP_PROPERTIES heapProps{};
    heapProps.Type = D3D12_HEAP_TYPE_UPLOAD;
    heapProps.CreationNodeMask = 1;
    heapProps.VisibleNodeMask = 1;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    desc.Width = bytes;
    desc.Height = 1;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = DXGI_FORMAT_UNKNOWN;
    desc.SampleDesc.Count = 1;
    desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    desc.Flags = D3D12_RESOURCE_FLAG_NONE;
    Microsoft::WRL::ComPtr<ID3D12Resource> buffer;
    if (FAILED(dev.device->CreateCommittedResource(&heapProps, D3D12_HEAP_FLAG_NONE, &desc,
            D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&buffer)))) {
        diagLogLine("[rt-materials] gpu table: CreateCommittedResource failed");
        return;
    }
    void* mapped = nullptr;
    if (FAILED(buffer->Map(0, nullptr, &mapped)) || mapped == nullptr) {
        diagLogLine("[rt-materials] gpu table: Map failed");
        return;
    }
    auto* out = static_cast<uint32_t*>(mapped);
    for (size_t i = 0; i < rows.size(); ++i) {
        uint32_t r = 0;
        uint32_t g = 0;
        uint32_t b = 0;
        std::memcpy(&r, &rows[i].r, sizeof(float));
        std::memcpy(&g, &rows[i].g, sizeof(float));
        std::memcpy(&b, &rows[i].b, sizeof(float));
        out[i * 4 + 0] = (uint32_t)rows[i].blockId;
        out[i * 4 + 1] = r;
        out[i * 4 + 2] = g;
        out[i * 4 + 3] = b;
    }
    buffer->Unmap(0, nullptr);
    if (!gMaterialGpu.heap) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = 5;   // 0 table, 1 table hash, 2 grids, 3 section hash, 4 flags
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        if (FAILED(dev.device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gMaterialGpu.heap)))) {
            diagLogLine("[rt-materials] gpu table: descriptor heap failed");
            return;
        }
    }
    D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
    sd.Format = DXGI_FORMAT_UNKNOWN;
    sd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    sd.Buffer.FirstElement = 0;
    sd.Buffer.NumElements = (UINT)rows.size();
    sd.Buffer.StructureByteStride = 16;
    dev.device->CreateShaderResourceView(buffer.Get(), &sd,
        gMaterialGpu.heap->GetCPUDescriptorHandleForHeapStart());
    // blockId -> row hash so the shader never linear-scans the table.
    const UINT tableHashSlots = 2048u;
    std::vector<uint32_t> tableHash((size_t)tableHashSlots * 4u, 0u);
    for (size_t i = 0; i < rows.size(); ++i) {
        const uint32_t id = (uint32_t)rows[i].blockId;
        uint32_t slot = (id * 2654435761u) & (tableHashSlots - 1u);
        for (UINT probe = 0; probe < tableHashSlots; ++probe) {
            uint32_t* e = &tableHash[(size_t)slot * 4u];
            if (e[3] == 0u) { e[0] = id; e[1] = (uint32_t)i; e[3] = 1u; break; }
            slot = (slot + 1u) & (tableHashSlots - 1u);
        }
    }
    D3D12_HEAP_PROPERTIES hhp{};
    hhp.Type = D3D12_HEAP_TYPE_UPLOAD;
    hhp.CreationNodeMask = 1;
    hhp.VisibleNodeMask = 1;
    D3D12_RESOURCE_DESC hrd{};
    hrd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    hrd.Width = (UINT64)tableHash.size() * sizeof(uint32_t);
    hrd.Height = 1;
    hrd.DepthOrArraySize = 1;
    hrd.MipLevels = 1;
    hrd.Format = DXGI_FORMAT_UNKNOWN;
    hrd.SampleDesc.Count = 1;
    hrd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    Microsoft::WRL::ComPtr<ID3D12Resource> hashBuf;
    if (SUCCEEDED(dev.device->CreateCommittedResource(&hhp, D3D12_HEAP_FLAG_NONE, &hrd,
            D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&hashBuf)))) {
        void* hp = nullptr;
        if (SUCCEEDED(hashBuf->Map(0, nullptr, &hp)) && hp) {
            std::memcpy(hp, tableHash.data(), tableHash.size() * sizeof(uint32_t));
            hashBuf->Unmap(0, nullptr);
            const UINT inc = dev.device->GetDescriptorHandleIncrementSize(
                D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            D3D12_CPU_DESCRIPTOR_HANDLE h1 = gMaterialGpu.heap->GetCPUDescriptorHandleForHeapStart();
            h1.ptr += (SIZE_T)inc;
            D3D12_SHADER_RESOURCE_VIEW_DESC hsd{};
            hsd.Format = DXGI_FORMAT_UNKNOWN;
            hsd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
            hsd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            hsd.Buffer.NumElements = tableHashSlots;
            hsd.Buffer.StructureByteStride = 16;
            dev.device->CreateShaderResourceView(hashBuf.Get(), &hsd, h1);
            gMaterialGpu.tableHash = hashBuf;
            gMaterialGpu.tableHashSlots = tableHashSlots;
            diagLogLine("[rt-materials] gpu table hash: slots=%u", (unsigned)tableHashSlots);
            // Per-row flags (bit2 = glass-like); the G-buffer uses it for the glass mask.
            std::vector<uint32_t> flags(rows.size(), 0u);
            unsigned glassRows = 0;
            for (size_t i = 0; i < rows.size(); ++i) {
                const uint32_t f = (uint32_t)(rows[i].flags & 0xFFFFu);
                flags[i] = f;
                if ((f & 4u) != 0u) {
                    ++glassRows;
                }
            }
            D3D12_HEAP_PROPERTIES fhp{};
            fhp.Type = D3D12_HEAP_TYPE_UPLOAD;
            D3D12_RESOURCE_DESC frd{};
            frd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
            frd.Width = (UINT64)flags.size() * sizeof(uint32_t);
            frd.Height = 1;
            frd.DepthOrArraySize = 1;
            frd.MipLevels = 1;
            frd.Format = DXGI_FORMAT_UNKNOWN;
            frd.SampleDesc.Count = 1;
            frd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
            Microsoft::WRL::ComPtr<ID3D12Resource> flagsBuf;
            if (SUCCEEDED(dev.device->CreateCommittedResource(&fhp, D3D12_HEAP_FLAG_NONE, &frd,
                    D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&flagsBuf)))) {
                void* fp = nullptr;
                if (SUCCEEDED(flagsBuf->Map(0, nullptr, &fp)) && fp) {
                    std::memcpy(fp, flags.data(), flags.size() * sizeof(uint32_t));
                    flagsBuf->Unmap(0, nullptr);
                    const UINT finc = dev.device->GetDescriptorHandleIncrementSize(
                        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                    D3D12_CPU_DESCRIPTOR_HANDLE fh = gMaterialGpu.heap->GetCPUDescriptorHandleForHeapStart();
                    fh.ptr += (SIZE_T)(finc * 4);
                    D3D12_SHADER_RESOURCE_VIEW_DESC fsd{};
                    fsd.Format = DXGI_FORMAT_UNKNOWN;
                    fsd.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
                    fsd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
                    fsd.Buffer.NumElements = (UINT)flags.size();
                    fsd.Buffer.StructureByteStride = 4;
                    dev.device->CreateShaderResourceView(flagsBuf.Get(), &fsd, fh);
                    gMaterialGpu.flags = flagsBuf;
                    gMaterialGpu.flagCount = (UINT)flags.size();
                    diagLogLine("[rt-materials] gpu table flags: rows=%u glass=%u",
                        (unsigned)flags.size(), glassRows);
                }
            }
        }
    }
    gMaterialGpu.table = buffer;
    gMaterialGpu.rows = (UINT)rows.size();
    diagLogLine("[rt-materials] gpu table: rows=%u bytes=%llu srv=1", (unsigned)gMaterialGpu.rows,
        (unsigned long long)bytes);
}
}  // extern "C" for the LabPBR material table exports

namespace dx12mc {
// GPU view for the G-buffer consumer (C++ linkage, outside the JNI extern "C" block).
// Glass tagging probe: how many of a translucent section's triangles sit on a
// glass-flagged block cell. Used to prove the water pass carries glass geometry.
int rtxGlassTriangleCount(int bx, int by, int bz, const float* positions, std::size_t verts,
                          const std::uint32_t* indices, std::size_t indexCount) {
    std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
    const long long key = ((long long)bx << 42) | ((long long)(bz & 0x3FFFFF) << 20)
        | (long long)(by & 0xFFFFF);
    auto it = gSectionMaterials.find(key);
    if (it == gSectionMaterials.end() || !positions || !indices) {
        return -1;
    }
    std::unordered_set<std::uint32_t> glassIds;
    for (const auto& row : gBlockMaterials) {
        if ((row.flags & 4) != 0) {
            glassIds.insert((std::uint32_t)row.blockId);
        }
    }
    if (glassIds.empty()) {
        return 0;
    }
    const std::vector<int>& grid = it->second;
    int glassTris = 0;
    for (std::size_t i = 0; i + 2 < indexCount; i += 3) {
        const std::uint32_t i0 = indices[i];
        if ((std::size_t)i0 >= verts) {
            continue;
        }
        // Decoded positions are SECTION-LOCAL corner coordinates (0..16).
        const int lx = (int)std::floor(positions[(std::size_t)i0 * 3 + 0]);
        const int ly = (int)std::floor(positions[(std::size_t)i0 * 3 + 1]);
        const int lz = (int)std::floor(positions[(std::size_t)i0 * 3 + 2]);
        if (lx < 0 || lx > 15 || ly < 0 || ly > 15 || lz < 0 || lz > 15) {
            continue;
        }
        const int cell = grid[(std::size_t)((ly * 16 + lz) * 16 + lx)];
        if (cell != 0 && glassIds.count((std::uint32_t)cell) != 0) {
            ++glassTris;
        }
    }
    return glassTris;
}
// Glass triangle collector: grid + glass-id set copied under their locks, triangle
// loop unlocked (holding the grid lock across the loop stalled the upload path).
int rtxCollectGlassTriangles(int bx, int by, int bz, const float* positions, std::size_t verts,
                             const std::uint32_t* indices, std::size_t indexCount,
                             std::vector<float>& out) {
    out.clear();
    if (!positions || !indices) {
        return -1;
    }
    const long long key = ((long long)bx << 42) | ((long long)(bz & 0x3FFFFF) << 20)
        | (long long)(by & 0xFFFFF);
    std::vector<int> grid;
    {
        std::lock_guard<std::mutex> lk(gSectionMaterialsMutex);
        auto it = gSectionMaterials.find(key);
        if (it == gSectionMaterials.end()) {
            return -1;
        }
        grid = it->second;
    }
    std::unordered_set<std::uint32_t> glassIds;
    {
        std::lock_guard<std::mutex> bk(gBlockMaterialsMutex);
        for (const auto& row : gBlockMaterials) {
            if ((row.flags & 4) != 0) {
                glassIds.insert((std::uint32_t)row.blockId);
            }
        }
    }
    if (glassIds.empty()) {
        return 0;
    }
    const float ox = (float)(bx * 16);
    const float oy = (float)(by * 16);
    const float oz = (float)(bz * 16);
    int count = 0;
    for (std::size_t i = 0; i + 2 < indexCount; i += 3) {
        const std::uint32_t i0 = indices[i];
        if ((std::size_t)i0 >= verts) {
            continue;
        }
        const int lx = (int)std::floor(positions[(std::size_t)i0 * 3 + 0]);
        const int ly = (int)std::floor(positions[(std::size_t)i0 * 3 + 1]);
        const int lz = (int)std::floor(positions[(std::size_t)i0 * 3 + 2]);
        if (lx < 0 || lx > 15 || ly < 0 || ly > 15 || lz < 0 || lz > 15) {
            continue;
        }
        const int cell = grid[(std::size_t)((ly * 16 + lz) * 16 + lx)];
        if (cell == 0 || glassIds.count((std::uint32_t)cell) == 0) {
            continue;
        }
        for (int k = 0; k < 3; ++k) {
            const std::uint32_t vi = indices[i + (std::size_t)k];
            if ((std::size_t)vi >= verts) {
                out.insert(out.end(), 3, 0.0f);
                continue;
            }
            out.push_back(positions[(std::size_t)vi * 3 + 0] + ox);
            out.push_back(positions[(std::size_t)vi * 3 + 1] + oy);
            out.push_back(positions[(std::size_t)vi * 3 + 2] + oz);
        }
        ++count;
    }
    return count;
}
RtxMaterialsGpuView rtxMaterialsGpuView() {
    RtxMaterialsGpuView v;
    v.table = gMaterialGpu.table.Get();
    v.tableHash = gMaterialGpu.tableHash.Get();
    v.grids = gMaterialGpu.grids.Get();
    v.sectionHash = gMaterialGpu.hash.Get();
    v.tableRows = gMaterialGpu.rows;
    v.tableHashSlots = gMaterialGpu.tableHashSlots;
    v.gridCells = gMaterialGpu.gridCells;
    v.sectionHashSlots = gMaterialGpu.hashSlots;
    v.flags = gMaterialGpu.flags.Get();
    v.flagCount = gMaterialGpu.flagCount;
    return v;
}
}  // namespace dx12mc
