// dx12-mc 原生 D3D12 层（C++）
// P5 目标：DXGI swapchain（GpuSurfaceBackend 对应物）。
// 设计参考：官方 com.mojang.blaze3d.vulkan.VulkanGpuSurface。
//
// PresentMode 序数 = 官方枚举 ordinal：
//   IMMEDIATE=0, MAILBOX=1, FIFO=2, FIFO_RELAXED=3
// DXGI FLIP 模型支持 {IMMEDIATE, FIFO, FIFO_RELAXED}（MAILBOX 无直接对应）。

#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "dx12_hdr.h"
#include "ngx_dlss_render.h"
#include "xess_render.h"
#include "fsr4_upscale.h"
#include "amd_fg.h"

#include <dxgi.h>
#include <dxgi1_2.h>
#include <dxgi1_4.h>

#include <cstdio>
#include <cstring>
#include <cstdlib>
#include <sstream>
// Diagnostic: fill backbuffer with colored clear instead of copying src texture.
// Uncomment to test whether the backbuffer通路 itself works.
// 屏幕变绿 => 通路正常，问题在 src 纹理内容；仍黑屏 => 跳到第三阶段检查 Present。
// 启用方式：改为 #define DIAG_CLEAR_BACKBUFFER_TO_GREEN 1 并重新编译。
// 注意：DIAG_CLEAR 路径仅应在 selfTestSurface / testRenderLoop 中临时启用。
// 游戏正常流程必须保持为 0，否则每帧清屏会覆盖渲染内容。
#define DIAG_CLEAR_BACKBUFFER_TO_GREEN 0
// P20: 启用后每 30 帧在 blit 前读回源纹理像素，诊断着色器输出颜色。
// 结论（已获取）：纯绿 = shader 正确；全黑 = shader 未写入或深度/裁剪问题；旧数据 = 渲染 pass 未执行。
// P49：默认关闭。该诊断每次执行都 deviceWaitIdle（整卡同步）+ 分配一整个 back buffer
// 大小的 staging 缓冲 + 9 条 dbgLog（每条含 stderr 与日志文件 flush），且在 Release 中
// 每 30 帧无条件触发——会周期性打断 P48 多帧飞行的 CPU/GPU 重叠。需要时改为 1 重编译。
#define DIAG_READBACK_COLOR_TEX 0

#include <string>
#include <vector>
#include <thread>
#include <chrono>

namespace dx12mc {

namespace {

std::string hrText(HRESULT hr) {
    char buf[64];
    snprintf(buf, sizeof(buf), "HRESULT 0x%08lX", (unsigned long)hr);
    return buf;
}

// 把当前线程消息队列抽干 ms 毫秒。CreateSwapChainForHwnd 返回 E_ACCESSDENIED
// (0x80070005) 时多为瞬态：窗口刚由 GLFW 创建、DWM 尚未完成重定向，或被第三方
// 覆盖层/输入法短暂占用。泵消息 + 短等待后重试即可成功（本机实测偶发，重试必成）。
void pumpWindowMessages(int ms) {
    const DWORD deadline = GetTickCount() + (DWORD)(ms > 0 ? ms : 0);
    MSG msg;
    for (;;) {
        while (PeekMessageW(&msg, nullptr, 0, 0, PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if (GetTickCount() >= deadline) break;
        Sleep(8);
    }
}

// swapchain 创建结果（含 DirectComposition 回退资源）。
struct SwapChainBundle {
    ComPtr<IDXGISwapChain1> swapChain;
    bool composition = false;   // true = 由 CreateSwapChainForComposition 创建
    bool allowTearing = false;  // 仅 HWND + ALLOW_TEARING tier 为 true
    DXGI_FORMAT format = DXGI_FORMAT_R8G8B8A8_UNORM;  // 实际创建的格式
    bool hdr = false;           // true = R10G10B10A2 + PQ/P2020 已生效
    ComPtr<IDCompositionDevice> dcompDevice;
    ComPtr<IDCompositionTarget> dcompTarget;
    ComPtr<IDCompositionVisual> dcompVisual;
};

// 动态解析 dcomp.dll 的 DCompositionCreateDevice（避免链接期依赖 dcomp.lib）。
typedef HRESULT(WINAPI* PFN_DCompositionCreateDevice)(IUnknown*, REFIID, void**);
PFN_DCompositionCreateDevice resolveDCompCreateDevice() {
    static PFN_DCompositionCreateDevice fn = []() -> PFN_DCompositionCreateDevice {
        HMODULE mod = LoadLibraryW(L"dcomp.dll");
        if (!mod) return nullptr;
        return reinterpret_cast<PFN_DCompositionCreateDevice>(
            GetProcAddress(mod, "DCompositionCreateDevice"));
    }();
    return fn;
}

// 解绑/绑定 composition visual 的内容。DirectComposition 会持有 swapchain 的
// backbuffer 引用，因此在 ResizeBuffers / 释放 swapchain 前必须先
// SetContent(nullptr) + Commit，否则 ResizeBuffers 返回 DXGI_ERROR_INVALID_CALL。
bool setCompositionContent(IDCompositionVisual* visual, IDCompositionDevice* dev,
    IUnknown* content, std::string& err) {
    if (!visual || !dev) { err = "composition visual/device null"; return false; }
    HRESULT hr = visual->SetContent(content);
    if (FAILED(hr)) { err = "IDCompositionVisual::SetContent failed " + hrText(hr); return false; }
    hr = dev->Commit();
    if (FAILED(hr)) { err = "IDCompositionDevice::Commit failed " + hrText(hr); return false; }
    return true;
}

// 为本 HWND 建立 DirectComposition 合成链（device/target/visual）。
bool initComposition(HWND win, SwapChainBundle& b, std::string& err) {
    PFN_DCompositionCreateDevice createDevice = resolveDCompCreateDevice();
    if (!createDevice) {
        err = "dcomp.dll / DCompositionCreateDevice unavailable";
        return false;
    }
    HRESULT hr = createDevice(nullptr, __uuidof(IDCompositionDevice),
        reinterpret_cast<void**>(b.dcompDevice.GetAddressOf()));
    if (FAILED(hr)) { err = "DCompositionCreateDevice failed " + hrText(hr); return false; }
    hr = b.dcompDevice->CreateTargetForHwnd(win, TRUE, b.dcompTarget.GetAddressOf());
    if (FAILED(hr)) { err = "IDCompositionDevice::CreateTargetForHwnd failed " + hrText(hr); return false; }
    hr = b.dcompDevice->CreateVisual(b.dcompVisual.GetAddressOf());
    if (FAILED(hr)) { err = "IDCompositionDevice::CreateVisual failed " + hrText(hr); return false; }
    hr = b.dcompTarget->SetRoot(b.dcompVisual.Get());
    if (FAILED(hr)) { err = "IDCompositionTarget::SetRoot failed " + hrText(hr); return false; }
    return true;
}

// 创建 composition swapchain 并把内容绑定到 visual 上。
bool createCompositionSwapChain(IDXGIFactory2* factory2, ID3D12CommandQueue* queue,
    UINT width, UINT height, DXGI_FORMAT format, SwapChainBundle& b,
    std::string& err) {
    DXGI_SWAP_CHAIN_DESC1 sd{};
    sd.Width = width > 0 ? width : 1;
    sd.Height = height > 0 ? height : 1;
    sd.Format = format;
    sd.Stereo = FALSE;
    sd.SampleDesc.Count = 1;
    sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    sd.BufferCount = kSurfaceBufferCount;
    sd.Scaling = DXGI_SCALING_STRETCH;                 // composition 仅支持 STRETCH
    sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL;  // composition 支持 SEQUENTIAL/DISCARD
    sd.AlphaMode = DXGI_ALPHA_MODE_PREMULTIPLIED;      // composition 不接受 UNSPECIFIED
    sd.Flags = 0;                                      // composition 不支持 ALLOW_TEARING
    HRESULT hr = factory2->CreateSwapChainForComposition(queue, &sd, nullptr, &b.swapChain);
    if (FAILED(hr)) { err = "CreateSwapChainForComposition failed " + hrText(hr); return false; }
    if (!setCompositionContent(b.dcompVisual.Get(), b.dcompDevice.Get(), b.swapChain.Get(), err))
        return false;
    b.composition = true;
    b.allowTearing = false;
    return true;
}

// 给刚创建的 swapchain 设置 DXGI 色彩空间。HDR 用 PQ/P2020（HDR10），SDR 用
// 显式的 sRGB/P709（与旧版默认值相同，只是不再依赖默认值）。
// 返回 false 表示 HDR 色彩空间不被呈现路径接受 —— 调用方必须回退到 SDR 的
// 8-bit swapchain：一个 R10G10B10A2 背缓冲如果按 SDR 传递函数合成，画面会明显
// 偏暗，比直接 SDR 更糟。
bool finalizeSwapChainColorSpace(IDXGISwapChain1* sc1, DXGI_FORMAT format, bool hdr,
    SwapChainBundle& b, std::string& err) {
    ComPtr<IDXGISwapChain3> sc3;
    if (FAILED(sc1->QueryInterface(IID_PPV_ARGS(&sc3)))) {
        err = "swapchain is not IDXGISwapChain3";
        return false;
    }
    std::string csErr;
    if (!hdrApplyColorSpace(sc3.Get(), hdr, csErr)) {
        err = csErr;
        return false;
    }
    b.format = format;
    b.hdr = hdr;
    return true;
}

// 为窗口创建 swapchain：
//   1) 首选 CreateSwapChainForHwnd：多 tier（FLIP_DISCARD±TEARING / FLIP_SEQUENTIAL）
//      并重试 3 轮（E_ACCESSDENIED 多为瞬态）；
//   2) 全部被拒时回退 CreateSwapChainForComposition + DirectComposition（不绑定 HWND）。
// reuse 非空且已是 composition 模式时直接复用其 composition 对象重建——对同一 HWND
// 重复 CreateTargetForHwnd 会返回 DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED。
//
// HDR10（format=R10G10B10A2_UNORM, hdr=true）：创建成功后尝试 PQ/P2020 色彩空间；
// 被拒绝时释放并按 SDR 重新创建一次（见 finalizeSwapChainColorSpace 注释）。
bool createSwapChainForWindow(IDXGIFactory4* factory, ID3D12CommandQueue* queue,
    HWND win, UINT width, UINT height, DXGI_FORMAT format, bool hdr,
    const SwapChainBundle* reuse, SwapChainBundle& out, std::string& err) {
    static constexpr struct { DXGI_SWAP_EFFECT effect; UINT flags; const char* label; } kTiers[] = {
        { DXGI_SWAP_EFFECT_FLIP_DISCARD,    DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING, "FLIP_DISCARD+TEARING" },
        { DXGI_SWAP_EFFECT_FLIP_DISCARD,    0,                                  "FLIP_DISCARD"         },
        { DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, 0,                                  "FLIP_SEQUENTIAL"      },
    };

    if (!reuse || !reuse->composition) {
        DXGI_SWAP_CHAIN_DESC1 sd{};
        // 用调用方给的实际尺寸创建（重建 swapchain 时即为目标尺寸）。之前固定 1x1 占位，
        // 依赖 configureSurface 再 ResizeBuffers；一旦重建分支走完就再也不会 Resize，
        // 1x1 的 backbuffer 被 DWM 拉伸到整个窗口 → 纯灰屏。
        sd.Width = width > 0 ? width : 1;
        sd.Height = height > 0 ? height : 1;
        sd.Format = format;
        sd.Stereo = FALSE;
        sd.SampleDesc.Count = 1;
        sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
        sd.BufferCount = kSurfaceBufferCount;
        sd.Scaling = DXGI_SCALING_STRETCH;
        sd.AlphaMode = DXGI_ALPHA_MODE_UNSPECIFIED;

        const int kPasses = 3;
        HRESULT lastHr = E_FAIL;
        for (int pass = 0; pass < kPasses && !out.swapChain; ++pass) {
            if (pass > 0) {
                dbgLog("createSwapChainForWindow: all HWND tiers failed (last hr=0x%08X), "
                    "retry pass=%d (pump %dms)", (unsigned)lastHr, pass, pass * 60);
                pumpWindowMessages(pass * 60);
            }
            for (const auto& tier : kTiers) {
                sd.SwapEffect = tier.effect;
                sd.Flags = tier.flags;
                HRESULT hr = factory->CreateSwapChainForHwnd(queue, win, &sd, nullptr, nullptr,
                    &out.swapChain);
                if (SUCCEEDED(hr)) {
                    out.allowTearing = (tier.flags & DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING) != 0;
                    std::fprintf(stderr, "[dx12] swapchain OK (tier=%s pass=%d fmt=%d hdr=%d)\n",
                        tier.label, pass, (int)format, (int)hdr);
                    break;
                }
                lastHr = hr;
                std::fprintf(stderr, "[dx12] swapchain tier %s failed hr=%08X (pass=%d)\n",
                    tier.label, (unsigned)hr, pass);
            }
        }
    } else {
        dbgLog("createSwapChainForWindow: composition surface -> recreate composition directly");
    }

    if (!out.swapChain) {
        // DirectComposition 回退
        if (win == nullptr) {
            err = "swapchain creation failed: HWND invalid, cannot use composition fallback";
            return false;
        }
        ComPtr<IDXGIFactory2> factory2;
        if (FAILED(factory->QueryInterface(IID_PPV_ARGS(&factory2)))) {
            err = "swapchain creation failed (HWND tiers) and factory lacks IDXGIFactory2";
            return false;
        }

        std::string cErr;
        if (reuse && reuse->composition) {
            out.dcompDevice = reuse->dcompDevice;
            out.dcompTarget = reuse->dcompTarget;
            out.dcompVisual = reuse->dcompVisual;
            setCompositionContent(out.dcompVisual.Get(), out.dcompDevice.Get(), nullptr, cErr);
        } else if (!initComposition(win, out, cErr)) {
            err = "swapchain HWND tiers failed; composition fallback failed: " + cErr;
            return false;
        }
        if (!createCompositionSwapChain(factory2.Get(), queue, width, height, format, out, cErr)) {
            err = "swapchain HWND tiers failed; composition fallback failed: " + cErr;
            return false;
        }
        std::fprintf(stderr, "[dx12] composition swapchain OK (%ux%u fmt=%d hdr=%d)\n",
            width, height, (int)format, (int)hdr);
    }

    // HDR10：设置色彩空间。失败时按 SDR 重建一次（递归深度最多 1）。
    std::string csErr;
    if (!finalizeSwapChainColorSpace(out.swapChain.Get(), format, hdr, out, csErr)) {
        if (hdr) {
            diagLogLine("[dx12-hdr] HDR colour space rejected (%s); recreating SDR swapchain",
                csErr.c_str());
            std::fprintf(stderr, "[dx12] HDR colour space rejected (%s), falling back to SDR\n",
                csErr.c_str());
            // 清除本次创建的 swapchain；composition 对象若已建立必须保留并复用
            // （对同一 HWND 重复 CreateTargetForHwnd 会返回 WINDOW_ALREADY_COMPOSED）。
            SwapChainBundle reuseForRetry;
            const bool retryComposition = out.composition;
            if (retryComposition) {
                reuseForRetry.composition = true;
                reuseForRetry.dcompDevice = out.dcompDevice;
                reuseForRetry.dcompTarget = out.dcompTarget;
                reuseForRetry.dcompVisual = out.dcompVisual;
                if (out.dcompVisual && out.dcompDevice) {
                    std::string uErr;
                    setCompositionContent(out.dcompVisual.Get(), out.dcompDevice.Get(),
                        nullptr, uErr);
                }
            } else {
                // HWND 路径重试：清掉可能残留的 composition 标记与对象。
                out.composition = false;
                out.dcompDevice.Reset();
                out.dcompTarget.Reset();
                out.dcompVisual.Reset();
            }
            out.swapChain.Reset();
            out.format = DXGI_FORMAT_R8G8B8A8_UNORM;
            out.hdr = false;
            const SwapChainBundle* retryReuse = retryComposition
                ? &reuseForRetry
                : (reuse && !reuse->composition ? reuse : nullptr);
            return createSwapChainForWindow(factory, queue, win, width, height,
                DXGI_FORMAT_R8G8B8A8_UNORM, false, retryReuse, out, err);
        }
        // SDR 色彩空间设置失败不是致命错误：旧版从不显式设置，继续即可。
        diagLogLine("[dx12-hdr] SDR colour space not set (%s); continuing (pre-HDR behaviour)",
            csErr.c_str());
        out.format = format;
        out.hdr = false;
    }
    return true;
}

// 取 surface 的 back buffer index 对应的 RTV（blit 后可用；P5 自检不用）。
}  // namespace

Dx12Surface* createSurface(uintptr_t hwnd, std::string& err) {
    DeviceContext& ctx = deviceContextForJni();
    if (!ctx.device || !ctx.queue) {
        err = "device not initialized (call dx12CreateDevice first)";
        return nullptr;
    }

    // P33 诊断：清空调试层消息（防止自测期间累积的旧消息干扰本次判断）
    if (ctx.infoQueue) {
        UINT64 n = ctx.infoQueue->GetNumStoredMessages();
        if (n > 0) {
            for (UINT64 i = 0; i < n; ++i) {
                SIZE_T len = 0;
                if (FAILED(ctx.infoQueue->GetMessage((UINT)i, nullptr, &len))) continue;
                std::vector<char> buf(len > 0 ? len : 1);
                D3D12_MESSAGE* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
                if (SUCCEEDED(ctx.infoQueue->GetMessage((UINT)i, msg, &len))) {
                    const char* sev = "?";
                    switch (msg->Severity) {
                        case D3D12_MESSAGE_SEVERITY_CORRUPTION: sev = "CORRUPTION"; break;
                        case D3D12_MESSAGE_SEVERITY_ERROR:    sev = "ERROR";    break;
                        case D3D12_MESSAGE_SEVERITY_WARNING:  sev = "WARNING";  break;
                        default: break;
                    }
                    std::fprintf(stderr, "[dx12] PreSwapInfoQueue[%s] %s\n",
                        sev, msg->pDescription ? msg->pDescription : "");
                }
            }
            ctx.infoQueue->ClearStoredMessages();
        }
    }
    DXGI_ADAPTER_DESC devDesc{};
    if (!ctx.adapter) {
        err = "createSurface: ctx.adapter is null";
        return nullptr;
    }
    ctx.adapter->GetDesc(&devDesc);
    std::fprintf(stderr, "[dx12] createSurface: devLuid=%08X%08X desc=%S\n",
        devDesc.AdapterLuid.LowPart, devDesc.AdapterLuid.HighPart, devDesc.Description);
    std::fflush(stderr);
    // #region debug-point A:hwnd-validation
    HWND win = nullptr;
    LONG_PTR classStyle = 0;
    if (hwnd != 0) {
        win = reinterpret_cast<HWND>(hwnd);
        DWORD wndPid = 0;
        DWORD wndTid = GetWindowThreadProcessId(win, &wndPid);
        RECT rc{};
        BOOL hasRect = GetClientRect(win, &rc);
        wchar_t className[256]{};
        GetClassNameW(win, className, 255);
        classStyle = GetClassLongPtrW(win, GCL_STYLE);
        std::fprintf(stderr,
            "[dx12] createSurface: isWindow=%d wndTid=%lu wndPid=%lu curTid=%lu curPid=%lu clientRect=%ld,%ld-%ld,%ld hasRect=%d classStyle=0x%llx CS_OWNDC=%d CS_CLASSDC=%d CS_PARENTDC=%d class=%S\n",
            IsWindow(win) ? 1 : 0,
            (unsigned long)wndTid,
            (unsigned long)wndPid,
            (unsigned long)GetCurrentThreadId(),
            (unsigned long)GetCurrentProcessId(),
            (long)rc.left, (long)rc.top, (long)rc.right, (long)rc.bottom,
            hasRect ? 1 : 0,
            (unsigned long long)classStyle,
            (classStyle & CS_OWNDC) ? 1 : 0,
            (classStyle & CS_CLASSDC) ? 1 : 0,
            (classStyle & CS_PARENTDC) ? 1 : 0,
            className);
    }
    // #endregion

    // P33：CreateSwapChainForHwnd 在部分环境下对所有 tier 返回 E_ACCESSDENIED
    // (0x80070005，见 Issue #11)。GLFW 窗口类固定带 CS_OWNDC，此处仅作信息记录；
    // 真正的兜底是 createSwapChainForWindow() 内的多 tier 重试 + Composition 回退。
    if (win != nullptr && (classStyle & CS_OWNDC) != 0) {
        std::fprintf(stderr, "[dx12] createSurface: window class has CS_OWNDC (GLFW); "
            "composition fallback available if HWND tiers are denied\n");
    }

    ComPtr<IDXGIFactory4> factory;
    // 诊断：上一次运行在「CS_OWNDC 提示」之后、configureSurface 打印之前静默中断且无任何
    // 错误输出（见 debug.log）。此处按步骤打点并 fflush，以便把中断位置精确定位到
    // 具体调用（CreateDXGIFactory1 / EnumAdapters / ctx.adapter 赋值）。
    std::fprintf(stderr, "[dx12] createSurface: step=CreateDXGIFactory1 begin\n");
    std::fflush(stderr);
    HRESULT hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
    std::fprintf(stderr, "[dx12] createSurface: step=CreateDXGIFactory1 done hr=%08X\n",
        (unsigned)hr);
    std::fflush(stderr);
    if (FAILED(hr)) {
        err = "CreateDXGIFactory1 failed " + hrText(hr);
        return nullptr;
    }
    // 确保 factory 能访问 device 所在的 adapter（防止多 GPU 系统上 factory/adapter 不匹配）
    {
        LUID devLuid = ctx.device->GetAdapterLuid();
        for (UINT i = 0; ; ++i) {
            ComPtr<IDXGIAdapter> adj;
            if (FAILED(factory->EnumAdapters(i, &adj))) break;
            DXGI_ADAPTER_DESC desc{};
            if (SUCCEEDED(adj->GetDesc(&desc)) &&
                desc.AdapterLuid.LowPart == devLuid.LowPart &&
                desc.AdapterLuid.HighPart == devLuid.HighPart) {
                ctx.adapter = adj;
                break;
            }
        }
    }
    std::fprintf(stderr, "[dx12] createSurface: step=adapter-scan done adapter=%p\n",
        (void*)ctx.adapter.Get());
    std::fflush(stderr);

    // P3.1 诊断：打印 SwapChain 格式，确认不是深度/单通道格式（HDR10 时是 10-bit）
    // 实际格式在下方按 HDR 探测结果决定。此处的旧日志已改为创建后打印。

    // P33：诊断——打印 HWND 值，帮助排查 E_ACCESSDENIED 问题。
    std::fprintf(stderr, "[dx12] dx12CreateSurface: hwnd=0x%llx queue=0x%p\n",
        (unsigned long long)hwnd, (void*)ctx.queue.Get());
    std::fflush(stderr);

    // 初始尺寸：composition 回退路径需要真实客户区尺寸；HWND 路径仍用 1x1 占位
    // （由 configureSurface 的 ResizeBuffers 调整到目标尺寸）。
    UINT initW = 1, initH = 1;
    if (win != nullptr) {
        RECT crc{};
        if (GetClientRect(win, &crc) && crc.right > crc.left && crc.bottom > crc.top) {
            initW = (UINT)(crc.right - crc.left);
            initH = (UINT)(crc.bottom - crc.top);
        }
    }

    // HDR10：选择 swapchain 格式（R10G10B10A2 + PQ/P2020 或 R8G8B8A8 SDR）。
    // 决策依据是窗口所在显示器当前的色彩空间（hdr=auto 时），见 dx12_hdr.h。
    bool wantHdr = false;
    std::string hdrNote;
    DXGI_FORMAT scFormat = hdrChooseSwapChainFormat(win, &wantHdr, hdrNote);
    if (win == nullptr) {
        // 无窗口（自检/隐藏 surface）：不启用 HDR，避免在没有呈现目标时选 10-bit。
        scFormat = DXGI_FORMAT_R8G8B8A8_UNORM;
        wantHdr = false;
        hdrNote = "no window: SDR swapchain";
    }

    // P33：CreateSwapChainForHwnd 在部分环境（Issue #11：NVIDIA 独显 + Intel 核显
    // 笔记本，所有 tier 返回 E_ACCESSDENIED 0x80070005）会被拒绝。先多 tier + 重试，
    // 仍失败则回退 CreateSwapChainForComposition + DirectComposition（不绑定 HWND）。
    SwapChainBundle bundle;
    std::string scErr;
    if (!createSwapChainForWindow(factory.Get(), ctx.queue.Get(), win,
            initW, initH, scFormat, wantHdr, nullptr, bundle, scErr)) {
        // 打印调试层消息辅助诊断
        if (ctx.infoQueue) {
            UINT64 n = ctx.infoQueue->GetNumStoredMessages();
            for (UINT64 i = 0; i < n && i < 20; ++i) {
                SIZE_T len = 0;
                if (FAILED(ctx.infoQueue->GetMessage((UINT)i, nullptr, &len))) continue;
                std::vector<char> buf(len > 0 ? len : 1);
                D3D12_MESSAGE* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
                if (SUCCEEDED(ctx.infoQueue->GetMessage((UINT)i, msg, &len))) {
                    std::fprintf(stderr, "[dx12] InfoQueue[%u] %s\n",
                        (unsigned)i, msg->pDescription ? msg->pDescription : "");
                }
            }
            ctx.infoQueue->ClearStoredMessages();
        }
        err = scErr;
        return nullptr;
    }
    ComPtr<IDXGISwapChain1> swapChain1 = bundle.swapChain;

    ComPtr<IDXGISwapChain3> swapChain3;
    if (FAILED(swapChain1.As(&swapChain3))) {
        err = "swapchain does not support IDXGISwapChain3";
        return nullptr;
    }

    Dx12Surface* s = new Dx12Surface();
    s->hwnd = hwnd;
    s->swapChain = swapChain3;
    s->compositionMode = bundle.composition;
    s->dcompDevice = bundle.dcompDevice;
    s->dcompTarget = bundle.dcompTarget;
    s->dcompVisual = bundle.dcompVisual;
    s->format = bundle.format;
    s->hdr = bundle.hdr;
    // P65：记录实际创建是否带 ALLOW_TEARING（composition swapchain 不支持 tearing）。
    s->allowTearing = bundle.allowTearing;
    if (s->hdr) {
        diagLogLine("[dx12-hdr] surface created: fmt=%d hdr=1 (R10G10B10A2 PQ/P2020) "
                    "bbCount=%u", (int)s->format, (unsigned)kSurfaceBufferCount);
    } else {
        diagLogLine("[dx12-hdr] surface created: fmt=%d hdr=0 (SDR R8G8B8A8); %s",
            (int)s->format, hdrNote.c_str());
    }
    // 注意：不在此处 setActiveSurface！surface 必须在 configureSurface 完成后
    // 才设为 active，否则渲染线程会在 backBuffers 为空时尝试 acquire 导致无限循环。
    return s;
}

std::vector<int> surfacePresentModes() {
    // IMMEDIATE=0, FIFO=2, FIFO_RELAXED=3（MAILBOX=1 在 DXGI FLIP 下无直接对应）
    return {0, 2, 3};
}

bool configureSurface(Dx12Surface* s, int width, int height, int presentMode,
    std::string& err) {
    DeviceContext& ctx = deviceContextForJni();
    if (!s || !s->swapChain) {
        err = "surface not created";
        return false;
    }
    // 窗口最小化/边框切换瞬间 WM_SIZE 可能传 0 尺寸——ResizeBuffers 对 0 尺寸
    // 返回 DXGI_ERROR_INVALID_CALL (0x887A0001)，保持旧尺寸继续，不视为错误。
    // 非 0 尺寸时也偶发 INVALID_CALL（DWM 仍持有 backbuffer 引用，与 NOT_CURRENTLY_AVAILABLE
    // 同源竞态），交由下方重试循环处理。
    if (width <= 0 || height <= 0) {
        s->presentMode = presentMode;
        return true;
    }
    // 防御：glfwGetFramebufferSize 在某些时机（DWM 切换/显示器热插拔瞬间）会返回错误
    // 尺寸（如 854x1048 而非实际的 854x480）。若新高度相对旧高度偏差超过 2 倍且宽度
    // 未变化，视为无效回调，保留旧尺寸避免 swapchain 重建为错误比例导致黑屏。
    if (s->width > 0 && s->height > 0
        && width == s->width && height > static_cast<int>(s->height) * 2) {
        dbgLog("configureSurface: rejecting invalid height %d (current %d), keeping old",
            height, s->height);
        s->presentMode = presentMode;
        return true;
    }
    s->presentMode = presentMode;

    // HDR10：swapchain 的格式与色彩空间只能在创建时决定，改动必须重建。
    // 每次 configure 重新探测一次显示状态（dx12_hdr 内部 2s 缓存），因此用户在
    // Windows 里开关 HDR 后，下一次 configure（窗口尺寸变化等）就会生效。
    bool wantHdr = false;
    std::string hdrNote;
    const DXGI_FORMAT wantFormat = s->hwnd
        ? hdrChooseSwapChainFormat(reinterpret_cast<HWND>(s->hwnd), &wantHdr, hdrNote)
        : DXGI_FORMAT_R8G8B8A8_UNORM;
    const bool formatChanged = (wantFormat != s->format);
    if (formatChanged) {
        diagLogLine("[dx12-hdr] surface format change %d -> %d (hdr=%d): recreating swapchain",
            (int)s->format, (int)wantFormat, (int)wantHdr);
        s->presentMode = presentMode;
    }

    // 新尺寸与当前 swapchain 一致时，无需 ResizeBuffers（避免已重建的 swapchain
    // 被错误尺寸锁死后再调 ResizeBuffers 仍报 INVALID_CALL）。格式变化时仍必须重建。
    if (!formatChanged && (UINT)width == s->width && (UINT)height == s->height) {
        dbgLog("configureSurface: size unchanged %dx%d, skip ResizeBuffers", width, height);
        return true;
    }

    // ResizeBuffers 前必须等 GPU 完全空闲：FLIP model 下 backbuffer 仍被
    // 上一帧命令队列引用时，ResizeBuffers 返回 DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
    // (0x887A0001)——游戏启动/窗口调整时多次 configure 失败即此原因。
    // deviceWaitIdle 现已确保等待一个绝对高于 GPU 已完成值的 fence，
    // 避免提前返回导致 DWM 仍持有 backbuffer 引用而失败（DXGI_ERROR_INVALID_CALL）。
    // 镜像官方 VulkanGpuSurface 调整 swapchain 前的 waitIdle 语义。
    if (!deviceWaitIdle(err)) {
        err = "deviceWaitIdle before ResizeBuffers failed: " + err;
        return false;
    }
    dbgLog("configureSurface: idle ok, ResizeBuffers %dx%d mode=%d", width, height, presentMode);
    // 防御：vanilla 在 acquire 与 present 之间若被窗口事件触发 configure，
    // 会残留"已 acquire 未 present"的 backbuffer；ResizeBuffers 对其返回
    // DXGI_ERROR_NOT_CURRENTLY_AVAILABLE -> MC surfaceIsInvalid=true -> 之后
    // 不再 acquire/blit/present -> 画面冻结（渲染仍继续）。先 Present 释放。
    if (s->currentImageIndex >= 0) {
        dbgLog("configureSurface: releasing acquired backbuffer idx=%d before ResizeBuffers",
            s->currentImageIndex);
        s->swapChain->Present(0, 0);
        s->currentImageIndex = -1;
    }
    // composition 模式：DirectComposition 持有 backbuffer 引用，ResizeBuffers /
    // 释放 swapchain 前必须先解绑 visual 内容并 Commit，否则报 INVALID_CALL。
    if (s->compositionMode) {
        std::string uErr;
        if (!setCompositionContent(s->dcompVisual.Get(), s->dcompDevice.Get(), nullptr, uErr)) {
            dbgLog("configureSurface: unbind composition content failed: %s", uErr.c_str());
        }
    }
    // 使用 swap chain 实际的创建格式（SDR = R8G8B8A8_UNORM，HDR10 = R10G10B10A2）。
    // ResizeBuffers 的格式必须与创建时一致，否则返回 DXGI_ERROR_INVALID_CALL。
    const DXGI_FORMAT scFmt = s->format;
    // composition swapchain 不支持 ALLOW_TEARING，ResizeBuffers 必须传 0。
    const UINT scFlags = s->compositionMode ? 0 : DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
    // D3D12 flip-model 硬性要求：ResizeBuffers 前必须释放对旧 back buffer 的所有引用，
    // 否则返回 DXGI_ERROR_INVALID_CALL，且重试永远不会成功（DWM 竞争与引用计数无关）。
    // 之前此处保留了 backBuffers 的 ComPtr 与 rtvHandles，导致窗口第一次放大时
    // ResizeBuffers 必然失败 → 走重建分支 → 重建出的 swapchain 是 1x1 占位尺寸 →
    // 画面被拉伸成一片纯灰色，且之后尺寸被记为放大后尺寸而永不修复。
    s->backBuffers.clear();
    s->rtvHandles.clear();
    HRESULT hr = S_OK;

    // -------------------------------------------------------------------
    // AMD FSR Frame Generation：首次配置时接管 swapchain。
    //
    // 顺序很重要：必须在 ResizeBuffers / GetBuffer 之前完成——FI swapchain
    // 的 back buffer 必须从它自己取，否则我们一直画在旧 swapchain 的 buffer 上。
    // 先按任务要求尝试 wrap（ffxCreateContextDescFrameGenerationSwapChainWrapDX12），
    // 本机 4.0.2 的 wrap provider 一律返回 runtime error（日志里有证据），
    // 于是回退到 FFX 自己创建 FI swapchain（ForHwnd 变体），实测完全可用。
    // -------------------------------------------------------------------
    bool fgTookOver = false;
    // HDR10：FG 现在支持 HDR（FI swapchain = R10G10B10A2 + PQ，context 带
    // FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE，dispatch 用 PQ 传输函数）。
    // 唯一的例外是 FI swapchain 拒绝了 PQ 色彩空间（amdFgHdrUnsupported）——
    // 那时退回普通 HDR swapchain，不再重试。
    if (amdFgConfiguredOn() && amdFgHdrUnsupported()) {
        static bool sLoggedHdrFgRejected = false;
        if (!sLoggedHdrFgRejected) {
            sLoggedHdrFgRejected = true;
            diagLogLine("[dx12-hdr] HDR10: FG disabled after FI swapchain rejected PQ "
                        "(plain HDR swapchain; see [dx12-fg] for the HRESULT)");
        }
    }
    // 尺寸变化：FI swapchain 按新尺寸重建（比在它上面 ResizeBuffers 可靠得多；
    // 重建代价 ~0.1-0.2s，只发生在窗口尺寸真正改变时）。
    if (amdFgConfiguredOn() && !amdFgHdrUnsupported() && s->fgWrapped
        && ((UINT)width != s->width || (UINT)height != s->height)) {
        diagLogLine("[dx12-fg] surface resize %ux%u -> %dx%d: rebuilding FI swapchain",
            s->width, s->height, width, height);
        amdFgShutdown();
        s->fgWrapped = false;
        s->swapChain.Reset();
        s->backBuffers.clear();
        s->rtvHandles.clear();
    }
    if (amdFgConfiguredOn() && !amdFgHdrUnsupported() && !s->fgWrapped) {
        std::string fgErr;
        if (s->hwnd == 0) {
            diagLogLine("[dx12-fg] surface has no HWND: FG unavailable (plain present)");
        } else {
            // 用 adapter 自己的 factory，保证与 device/queue 同源。
            ComPtr<IDXGIFactory> fgFactory;
            if (ctx.adapter) ctx.adapter->GetParent(IID_PPV_ARGS(&fgFactory));
            if (!fgFactory) {
                ComPtr<IDXGIFactory4> f4;
                if (SUCCEEDED(CreateDXGIFactory1(IID_PPV_ARGS(&f4)))) f4.As(&fgFactory);
            }
            if (!fgFactory) {
                diagLogLine("[dx12-fg] no DXGI factory: FG unavailable (plain present)");
            } else if (s->compositionMode) {
                // composition swapchain 由 DirectComposition 合成；FFX 只能创建
                // HWND 版 FI swapchain，两者不能混用 → 该窗口不支持 FG。
                diagLogLine("[dx12-fg] composition swapchain: FG needs the HWND creation "
                            "path; skipping (plain present)");
            } else {
                bool ok = amdFgWrapSwapchain(s, ctx.queue.Get(), fgErr);
                if (ok) {
                    diagLogLine("[dx12-fg] swapchain wrapped by FFX "
                                "(FrameInterpolationSwapchain)");
                } else {
                    // 关键：FFX 的 FI swapchain 必须在窗口上还没有其它 flip-model
                    // swapchain 时创建（离线探针实测：先建过自己的 swapchain 再创建
                    // 会返回 runtime error）。因此先释放我们的 swapchain、抽干窗口
                    // 消息，再重试创建；全部失败则重建我们自己的 swapchain 回落。
                    if (s->currentImageIndex >= 0) {
                        s->swapChain->Present(0, 0);
                        s->currentImageIndex = -1;
                    }
                    std::string wErr;
                    deviceWaitIdle(wErr);
                    s->swapChain.Reset();
                    s->backBuffers.clear();
                    s->rtvHandles.clear();
                    pumpWindowMessages(80);
                    for (int attempt = 0; attempt < 3 && !ok; ++attempt) {
                        if (attempt > 0) {
                            pumpWindowMessages(attempt * 150);
                            deviceWaitIdle(wErr);
                        }
                        std::string createErr;
                        if (amdFgCreateSwapchainForHwnd(s, fgFactory.Get(),
                                ctx.queue.Get(), (UINT)width, (UINT)height, createErr)) {
                            ok = true;
                            break;
                        }
                        diagLogLine("[dx12-fg] FI swapchain create attempt %d/3 failed: %s",
                            attempt + 1, createErr.c_str());
                        fgErr = createErr;
                    }
                    if (!ok) {
                        // 回落：重建我们自己的 swapchain（与 createSurface 相同策略）。
                        ComPtr<IDXGIFactory4> ownFactory;
                        if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&ownFactory)))) {
                            err = "swapchain recreate after FG failure: no factory";
                            return false;
                        }
                        SwapChainBundle bundle;
                        std::string rErr;
                        if (!createSwapChainForWindow(ownFactory.Get(), ctx.queue.Get(),
                                reinterpret_cast<HWND>(s->hwnd), (UINT)width, (UINT)height,
                                s->format, s->hdr, nullptr, bundle, rErr)) {
                            err = "swapchain recreate after FG failure: " + rErr;
                            return false;
                        }
                        if (FAILED(bundle.swapChain.As(&s->swapChain))) {
                            err = "recreated swapchain is not IDXGISwapChain3";
                            return false;
                        }
                        s->compositionMode = bundle.composition;
                        s->dcompDevice = bundle.dcompDevice;
                        s->dcompTarget = bundle.dcompTarget;
                        s->dcompVisual = bundle.dcompVisual;
                        s->allowTearing = bundle.allowTearing;
                        s->format = bundle.format;
                        s->hdr = bundle.hdr;
                        diagLogLine("[dx12-fg] FG unavailable, plain swapchain recreated: %s",
                            fgErr.c_str());
                    }
                }
                fgTookOver = ok;
                if (ok) {
                    diagLogLine("[dx12-fg] FG took over the swapchain %dx%d (own=%d)",
                        width, height, (int)amdFgOwnsSwapchain());
                }
            }
        }
    }

    if (!fgTookOver) {
    // deviceWaitIdle 完成后 DWM 合成器可能仍在异步持有 backbuffer 引用（flip model
    // + 窗口/全屏切换时常见竞态）。多次重试 + 递增等待，最多等 ~1s。
    // 格式变化时 ResizeBuffers 不可能改变格式，直接进入重建分支。
    if (formatChanged) {
        hr = DXGI_ERROR_INVALID_CALL;
        dbgLog("configureSurface: skipping ResizeBuffers (format change)");
    }
    for (int retry = 0; !formatChanged && retry < 10; ++retry) {
        if (retry > 0) {
            int waitMs = (1 << retry);  // 2,4,8,16,32,64,128,256,512 ms
            dbgLog("configureSurface: retry %d after %dms", retry, waitMs);
            std::this_thread::sleep_for(std::chrono::milliseconds(waitMs));
        }
        hr = s->swapChain->ResizeBuffers(kSurfaceBufferCount, (UINT)width, (UINT)height,
            scFmt, scFlags);
        if (SUCCEEDED(hr)) {
            dbgLog("configureSurface: ResizeBuffers ok (retry=%d)", retry);
            break;
        }
        dbgLog("configureSurface: ResizeBuffers failed %s (retry=%d)", hrText(hr).c_str(), retry);
        // INVALID_CALL 与 NOT_CURRENTLY_AVAILABLE 同源：DWM 异步持有 backbuffer 引用时
        // 均可能出现，统一重试（递增等待，最多 ~1s）。
        if (hr != DXGI_ERROR_NOT_CURRENTLY_AVAILABLE && hr != DXGI_ERROR_INVALID_CALL) break;
    }
    if (FAILED(hr)) {
        // ResizeBuffers 全部失败（flip model 限制）：参照 VulkanGpuSurface.configure()
        // 的做法——销毁旧 swapchain 后重建全新 swapchain（同样尺寸、同样 HWND）。
        // 必须先 Release 旧 swapchain，否则 CreateSwapChainForHwnd 返回 E_ACCESSDENIED。
        // FG：先把 FG 的 context/swapchain 释放掉，否则重建后旧 context 会悬空。
        if (s->fgWrapped) {
            amdFgShutdown();
            s->fgWrapped = false;
            diagLogLine("[dx12-fg] swapchain recreate: FG torn down (plain swapchain next)");
        }
        dbgLog("configureSurface: %s, falling back to recreate",
            formatChanged ? "swapchain format changed" : "ResizeBuffers FAILED after 10 retries");
        // 先 Present 释放任何残留的 acquired backbuffer
        if (s->currentImageIndex >= 0) {
            s->swapChain->Present(0, 0);
            s->currentImageIndex = -1;
        }
        deviceWaitIdle(err);
        s->swapChain.Reset();
        s->backBuffers.clear();
        s->rtvHandles.clear();
        s->currentImageIndex = -1;
        s->lastBlitIndex = -1;

        // 重建 swapchain（与 createSurface 相同的策略：HWND 多 tier + 重试，
        // 全部被拒则回退 composition）。
        ComPtr<IDXGIFactory4> factory;
        hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
        if (FAILED(hr)) {
            err = "CreateDXGIFactory1 failed " + hrText(hr);
            return false;
        }
        // 已是 composition 模式时复用现有 composition 对象（对同一 HWND 重复
        // CreateTargetForHwnd 会返回 WINDOW_ALREADY_COMPOSED），直接重建 swapchain。
        SwapChainBundle reuse;
        if (s->compositionMode) {
            reuse.composition = true;
            reuse.dcompDevice = s->dcompDevice;
            reuse.dcompTarget = s->dcompTarget;
            reuse.dcompVisual = s->dcompVisual;
        }
        SwapChainBundle bundle;
        std::string rErr;
        if (!createSwapChainForWindow(factory.Get(), ctx.queue.Get(),
                reinterpret_cast<HWND>(s->hwnd), (UINT)width, (UINT)height,
                wantFormat, wantHdr, s->compositionMode ? &reuse : nullptr,
                bundle, rErr)) {
            err = rErr + " (recreate)";
            return false;
        }
        if (FAILED(bundle.swapChain.As(&s->swapChain))) {
            err = "swapchain does not support IDXGISwapChain3";
            return false;
        }
        s->compositionMode = bundle.composition;
        s->dcompDevice = bundle.dcompDevice;
        s->dcompTarget = bundle.dcompTarget;
        s->dcompVisual = bundle.dcompVisual;
        s->allowTearing = bundle.allowTearing;
        s->format = bundle.format;
        s->hdr = bundle.hdr;
        dbgLog("configureSurface: recreated swapchain %dx%d (composition=%d fmt=%d hdr=%d)",
            width, height, (int)s->compositionMode, (int)s->format, (int)s->hdr);
    }
    }  // !fgTookOver

    // composition 模式：把 visual 内容重新绑回（ResizeBuffers 后的同一 swapchain，
    // 或重建后的新 swapchain）。
    if (s->compositionMode) {
        std::string bErr;
        if (!setCompositionContent(s->dcompVisual.Get(), s->dcompDevice.Get(),
                s->swapChain.Get(), bErr)) {
            err = "configureSurface: rebind composition content failed: " + bErr;
            return false;
        }
    }

    // 仅在成功路径上更新尺寸：失败时保持旧尺寸，避免后续调用因 s->width/s->height
    // 已被设为错误值而反复尝试无效 ResizeBuffers。
    s->width = (UINT)width;
    s->height = (UINT)height;

    // AMD FG：尺寸确定后创建 FG context。这是「首帧之前预热」的落点——
    // 首次 CreateContext 可能触发驱动着色器编译（实测 0.08-4.6s），
    // 发生在窗口初始化阶段而不是第一帧渲染里。
    if (s->fgWrapped) {
        std::string fgCtxErr;
        if (!amdFgEnsureContextForSurface(s, fgCtxErr)) {
            diagLogLine("[dx12-fg] context create failed: %s (plain present from here)",
                fgCtxErr.c_str());
        }
    }

    // 重新取 back buffers + RTV
    // FG 接管后 swapchain 由 FFX 创建，buffer 数不一定等于 kSurfaceBufferCount，
    // 以 swapchain 自己声明的 BufferCount 为准（flag=0 时仍是 4，行为不变）。
    UINT bbCount = kSurfaceBufferCount;
    {
        DXGI_SWAP_CHAIN_DESC1 bbDesc{};
        if (SUCCEEDED(s->swapChain->GetDesc1(&bbDesc)) && bbDesc.BufferCount > 0) {
            bbCount = bbDesc.BufferCount;
        }
        if (bbCount > 16) bbCount = 16;
    }
    s->backBuffers.resize(bbCount);
    s->rtvHandles.clear();
    s->surfaceFences.assign(bbCount, 0);  // P18：per-backbuffer fence 初值
    for (UINT i = 0; i < bbCount; ++i) {
        hr = s->swapChain->GetBuffer(i, IID_PPV_ARGS(&s->backBuffers[i]));
        if (FAILED(hr)) {
            err = "GetBuffer failed " + hrText(hr);
            return false;
        }
        D3D12_CPU_DESCRIPTOR_HANDLE rtv = allocRtvHandle(err);
        if (rtv.ptr == 0) {
            return false;
        }
        ctx.device->CreateRenderTargetView(s->backBuffers[i].Get(), nullptr, rtv);
        s->rtvHandles.push_back(rtv);
    }
    // P35：配置完成后才设为 active surface，确保渲染线程不会在 backBuffers 未就绪时 acquire。
    setActiveSurface(s);
    dbgLogInfo("configureSurface: registered active surface=%p bbCount=%u", (void*)s,
        (UINT)s->backBuffers.size());
    return true;
}

static bool acquireSurfaceImpl(Dx12Surface* s, bool waitPresents, std::string& err) {
    if (!s || !s->swapChain) {
        err = "surface not created";
        return false;
    }
    // P48（多帧飞行）：Present 尚未完成时 GetCurrentBackBufferIndex 不会轮转，会返回
    // 上一帧已 Present 的同一个 back buffer（两帧写同一处 → 闪帧/撕裂）。真实 acquire
    // 已推迟到 blit 之前（Java Dx12GpuSurface.ensureAcquired），此时本帧录制已完成，
    // 上一帧 Present 通常早已结束 → 通常 0ms。同步/SYNC 路径（渲染线程未运行）下
    // waitForPendingPresents 内部直接返回，无额外开销。
    if (waitPresents) waitForPendingPresents();
    // 以下两条为逐帧诊断（原为 dbgLog，每帧 2 次 stderr+文件 flush，实测 ~0.1-0.2ms/条，
    // 属帧关键路径纯开销）→ 降为 DEBUG，需 DX12_LOG_VERBOSE=1 才输出。
    dbgLogDebug("acquireSurface: enter surface=%p", (void*)s);
    // P34 诊断：记录 GetCurrentBackBufferIndex 的原始返回值和 HRESULT
    UINT rawIdx = s->swapChain->GetCurrentBackBufferIndex();
    s->currentImageIndex = (int)rawIdx;
    UINT bbCount = (UINT)s->backBuffers.size();
    dbgLogDebug("acquireSurface: rawIdx=%u bbCount=%u currentImageIndex=%d",
        rawIdx, bbCount, s->currentImageIndex);
    if (s->currentImageIndex < 0 ||
        s->currentImageIndex >= (int)bbCount) {
        // P34 容错：若 backBuffers 为空说明 surface 尚未完成配置，直接返回 false
        // 让渲染线程稍后重试；若 backBuffers 已就绪但 index 异常，尝试通过
        // GetBufferCount 交叉验证 swapchain 状态。
        if (bbCount == 0) {
            err = "acquireSurface: backBuffers empty (surface not configured yet)";
        } else {
            // 交叉验证：从 swapchain desc 获取实际 buffer 数
            DXGI_SWAP_CHAIN_DESC1 sd{};
            HRESULT hr = s->swapChain->GetDesc1(&sd);
            err = "GetCurrentBackBufferIndex returned invalid index=" + std::to_string(rawIdx)
                + " bbCount=" + std::to_string(bbCount)
                + " scGetDesc_hr=" + hrText(hr) + " BufferCount=" + std::to_string(sd.BufferCount);
        }
        return false;
    }
    // P18：如果重用的是上一帧的 back buffer（上次 blit 可能还没完成），
    // 等待该 buffer 对应的 fence 完成，再允许 CPU 写入。
    // 对于 3-buffer swapchain 正常情况，GPU 早已完成，等待为 0ms。
    // 仅在 CPU 跑太快追上 GPU 时才短暂等待（比 submitCommandList 阻塞好，
    // 因为只在真正需要重用时才等，且等的是已提交的 blit 命令而非当前帧）。
    {
        UINT64 needed = s->surfaceFences.empty() ? 0 : s->surfaceFences[(size_t)s->currentImageIndex];
        DeviceContext& ctx = deviceContextForJni();
        if (needed > 0 && ctx.queueFence) {
            UINT64 cv = ctx.queueFence->GetCompletedValue();
            if (cv < needed) {
                dbgLog("acquireSurface: wait fence idx=%d needed=%llu cv=%llu",
                    s->currentImageIndex, (unsigned long long)needed, (unsigned long long)cv);
                std::string w;
                if (!waitForQueueFenceValue(needed, 5000000000ULL, w)) {
                    err = "acquireSurface: " + w;
                    return false;
                }
            }
        }
    }
    // 同步 lastBlitIndex：当游戏直接通过 beginRenderPass 渲染到表面纹理
    //（而非走 blitSurface 路径）时，readbackSurfacePixels 需要用最新的
    // currentImageIndex 才能读到正确的 backBuffer，否则会读到上一帧 blit 的
    // 旧数据（表现为黑屏/错误内容）。
    s->lastBlitIndex = s->currentImageIndex;
    return true;
}

bool acquireSurface(Dx12Surface* s, std::string& err) {
    return acquireSurfaceImpl(s, true, err);
}

bool acquireSurfaceForFrameGen(Dx12Surface* s, std::string& err) {
    return acquireSurfaceImpl(s, false, err);
}

// 返回当前 acquire 的 back buffer 原始 ID3D12Resource 指针。
uintptr_t getBackBufferHandle(Dx12Surface* s) {
    if (!s || s->currentImageIndex < 0 ||
        s->currentImageIndex >= (int)s->backBuffers.size()) {
        return 0ULL;
    }
    return reinterpret_cast<uintptr_t>(s->backBuffers[(size_t)s->currentImageIndex].Get());
}

// 返回当前渲染 pass 中第一个活跃颜色附件的纹理句柄（在 pass 内调用有效）。
uintptr_t getActiveColorTextureHandle(CommandContext* ctx) {
    if (!ctx || !ctx->inRenderPass || ctx->activeColorTargets.empty()) {
        return 0ULL;
    }
    return reinterpret_cast<uintptr_t>(ctx->activeColorTargets[0]->resource.Get());
}

// ===========================================================================
// FSR 4 呈现路径（present-path upscaling）
//
// 背景：26.3 把世界直接渲染进 `GpuSurface.acquireNextTexture()` 交出的 swapchain
// 纹理，`blitSurface` 不再是每帧必经之路，因此挂在 blit 上的 FSR / DLSS / XeSS
// 全部拿不到执行机会。这里改挂 Java `GpuSurface.present()`：present 之前把主
// 渲染目标（渲染分辨率）超分到全分辨率，再画进 back buffer，然后照常 Present。
//
// 线程/顺序：本函数在 present() 内被调用，此时游戏本帧的绘制命令已经提交到
// 同一个命令队列。我们新增的命令列表随后提交，队列顺序保证 FSR 读到的是本帧
// 已完成写入的颜色/深度；DXGI 的 Present 也排在同一队列里，故 back buffer 的
// 写入一定在 flip 之前完成。
//
// 失败绝不抛错：任何一步失败都只写日志并返回 false，调用方继续走原来的 present。
// ===========================================================================

namespace {

// 进程内是否已经由 present 链路完成过一次 FSR dispatch。为 true 时 blitSurface
// 内的旧 FSR 分支主动让路，避免同一帧超分两次（时间历史会被喂重复数据）。
bool gFsrPresentPathUsed = false;

// ---------------------------------------------------------------------------
// Java 侧每帧推送的 FSR 输入句柄（主渲染目标的深度 + 渲染分辨率）。
//
// 为什么需要外推：`blitSurfaceReal` 在 endRenderPass 之后运行，此时
// ctx->activeDepthTarget 已被清空，原生侧拿不到深度；而 Java 的
// `GameRenderer.mainRenderTarget()` 正好持有它。`Dx12GpuSurface.blitFromTexture`
// 在调用 dx12BlitSurface 之前把句柄推过来（只在变化时推，避免每帧 JNI 开销）。
// ---------------------------------------------------------------------------
uintptr_t gFsrDepthHint = 0;
uintptr_t gFsrMvHint = 0;
UINT gFsrHintRenderW = 0;
UINT gFsrHintRenderH = 0;
bool gFsrHintLogged = false;
UINT64 gFsrBlitPathSuccesses = 0;
GpuTimer gBlitGpu;   // GPU ms of the whole blit chain (FSR4 upscale + present blit, round 3)

// ---------------------------------------------------------------------------
// HUD-after-upscale：Java 每帧推送的原生分辨率 GUI 颜色纹理。
//
// 渲染缩放 < 100% 时主渲染目标只含世界（FSR 负责把它放大到 swapchain）；
// GUI 改画到窗口原生尺寸的独立目标，由 blitSurfaceReal 在 FSR/世界 blit
// 之后用预乘 alpha 覆盖到 backbuffer。句柄为 0 时整条路径完全跳过，行为
// 与未实现该特性时一致。
// ---------------------------------------------------------------------------
uintptr_t gHudTex = 0;
UINT gHudW = 0;
UINT gHudH = 0;
UINT64 gHudCompositeOk = 0;
UINT64 gHudCompositeFail = 0;
std::string gHudLastError;

// present() 调用时游戏主列表通常已经提交并关闭，因此准备一个专用上下文。
CommandContext* gFsrPresentCtx = nullptr;
bool gFsrPresentCtxFailed = false;

UINT64 gFsrPresentAttempts = 0;
UINT64 gFsrPresentSuccesses = 0;
std::string gFsrPresentLastSkip;
bool gFsrPresentLoggedBegin = false;

// 把全分辨率超分结果画进当前 back buffer（复用 blit 全屏四边形管线）。
bool fsrPresentBlit(CommandContext* ctx, Dx12Surface* s, ID3D12Resource* srTex,
    std::string& err) {
    if (!ctx || !ctx->commandList || !s || !srTex) {
        err = "FSR4 present: invalid blit arguments";
        return false;
    }
    if (s->currentImageIndex < 0
        || s->currentImageIndex >= (int)s->rtvHandles.size()
        || s->currentImageIndex >= (int)s->backBuffers.size()) {
        err = "FSR4 present: no acquired back buffer for blit";
        return false;
    }
    std::string blitErr;
    initBlitPipeline(blitErr);
    const BlitPipeline* bp = getBlitPipeline();
    if (!bp || !bp->rootSig || !bp->pso) {
        err = "FSR4 present: blit pipeline unavailable";
        if (!blitErr.empty()) err += " (" + blitErr + ")";
        return false;
    }

    ID3D12GraphicsCommandList* cmd = ctx->commandList;
    ID3D12Resource* dst = s->backBuffers[(size_t)s->currentImageIndex].Get();
    const UINT w = s->width;
    const UINT h = s->height;

    // 与 blitSurfaceReal 相同的锚点（COMMON）；flip model 下实际为 PRESENT，
    // 两者到 RENDER_TARGET 的 barrier 等价。
    transitionTo(ctx, dst, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_RENDER_TARGET);
    D3D12_VIEWPORT vp{ 0.0f, 0.0f, (FLOAT)w, (FLOAT)h, 0.0f, 1.0f };
    D3D12_RECT rect{ 0, 0, (LONG)w, (LONG)h };
    cmd->RSSetViewports(1, &vp);
    cmd->RSSetScissorRects(1, &rect);
    D3D12_CPU_DESCRIPTOR_HANDLE rtv = s->rtvHandles[(size_t)s->currentImageIndex];
    cmd->OMSetRenderTargets(1, &rtv, FALSE, nullptr);
    cmd->SetGraphicsRootSignature(bp->rootSig.Get());
    // HDR10：s->hdr 时用 PQ 转换变体（RTV 为 R10G10B10A2），并写入 b1 纸白参数。
    cmd->SetPipelineState(s->hdr ? bp->psoHdr.Get() : bp->pso.Get());
    if (s->hdr) setBlitHdrParams(cmd);
    // 超分输出已是全分辨率，不能再叠加 CAS 锐化（会二次锐化并破坏时间稳定性）。
    if (!blitBindRawTextureSRV(ctx, srTex, cmd, err)) return false;
    cmd->IASetVertexBuffers(0, 1, &bp->vbView);
    cmd->IASetIndexBuffer(&bp->ibView);
    cmd->DrawIndexedInstanced(6, 1, 0, 0, 0);

    // 输出回到 COMMON（下一帧 ring 复用）、back buffer 回到 PRESENT。
    transitionTo(ctx, srTex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COMMON);
    transitionTo(ctx, dst, D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_PRESENT);
    s->lastBlitIndex = s->currentImageIndex;
    return true;
}

}  // namespace

// 公开入口：present() 之前调用。成功返回 true 表示 back buffer 已由 FSR 写入。
bool fsr4PresentToBackbuffer(CommandContext* gameCtx, Dx12Surface* s,
    Dx12Object* colorTex, Dx12Object* depthTex, UINT renderW, UINT renderH,
    std::string& err) {
    const UINT64 attempt = ++gFsrPresentAttempts;
    err.clear();

    // blit 链路已经在同一帧做过 FSR（26.3 的实际路径）→ 本入口只作为兜底存在，
    // 不重复超分（重复 dispatch 会把同一帧喂两次时间历史）。
    if (gFsrBlitPathSuccesses > 0) {
        err = "already upscaled by blit path this process";
        static bool sLoggedDefer = false;
        if (!sLoggedDefer) {
            sLoggedDefer = true;
            diagLogLine("[dx12-fsr] present-path skipped: %s", err.c_str());
        }
        return false;
    }

    if (!s || !colorTex || !colorTex->resource) {
        err = "no surface / main colour texture";
        return false;
    }
    // 26.3 的 Java 侧把真实 acquire 推迟到 blitFromTexture 之前（ensureAcquired）。
    // 如果本帧根本没有走 blit（世界直接画进 swapchain 的那条路径），
    // currentImageIndex 仍是 -1 → 这里补一次 acquire，否则没有可写的背缓冲。
    // acquireSurface 内部是幂等的：同一帧重复调用会返回同一个下标。
    if (s->currentImageIndex < 0) {        std::string aErr;
        if (!acquireSurface(s, aErr)) {
            err = "acquireSurface failed: " + aErr;
            return false;
        }
        static bool sLoggedLazyAcquire = false;
        if (!sLoggedLazyAcquire) {
            sLoggedLazyAcquire = true;
            diagLogLine("[dx12-fsr] present-path: lazy acquire idx=%d (no blit this frame)",
                s->currentImageIndex);
        }
    }
    if (renderW == 0 || renderH == 0) {
        err = "zero render size";
        return false;
    }
    if (s->width == 0 || s->height == 0) {
        err = "surface not configured";
        return false;
    }

    // 命令列表：优先沿用游戏仍然打开的列表（避免额外提交），否则用专用上下文。
    CommandContext* ctx = nullptr;
    bool ownList = false;
    if (gameCtx && gameCtx->listOpen && gameCtx->commandList) {
        ctx = gameCtx;
    } else {
        if (!gFsrPresentCtx && !gFsrPresentCtxFailed) {
            std::string cErr;
            gFsrPresentCtx = createCommandEncoder(cErr);
            if (!gFsrPresentCtx) {
                gFsrPresentCtxFailed = true;
                err = "createCommandEncoder failed: " + cErr;
                return false;
            }
            diagLogLine("[dx12-fsr] present-path: dedicated command encoder created ctx=%p",
                (void*)gFsrPresentCtx);
        }
        if (!gFsrPresentCtx) {
            err = "no command encoder";
            return false;
        }
        std::string bErr;
        if (!beginCommandList(gFsrPresentCtx, bErr)) {
            err = "beginCommandList failed: " + bErr;
            return false;
        }
        ctx = gFsrPresentCtx;
        ownList = true;
    }

    ID3D12Resource* srTex = nullptr;
    std::string srErr;
    bool ok = fsr4EvaluatePresent(ctx, s, colorTex, depthTex, renderW, renderH,
        &srTex, srErr);
    if (ok && srTex) {
        ok = fsrPresentBlit(ctx, s, srTex, srErr);
    }

    if (ownList) {
        // 无论成败都要结束/提交或丢弃这条列表：listOpen 卡住会让下一帧
        // beginCommandList 无法 Reset allocator。
        std::string eErr;
        if (ok) {
            if (submitCommandList(gFsrPresentCtx, eErr) == 0 && !eErr.empty()) {
                diagLogLine("[dx12-fsr] present-path: submit failed: %s", eErr.c_str());
            }
        } else if (!endCommandList(gFsrPresentCtx, eErr)) {
            diagLogLine("[dx12-fsr] present-path: endCommandList failed: %s", eErr.c_str());
        }
    }

    if (!ok) {
        if (!srErr.empty()) err = srErr;
        if (err.empty()) err = "unknown failure";
        gFsrPresentLastSkip = err;
        // 首次失败必打；之后只有原因变化才打，避免每帧刷屏。
        static std::string sLastLogged;
        if (err != sLastLogged || attempt < 3) {
            sLastLogged = err;
            diagLogLine("[dx12-fsr] present-path skipped: %s", err.c_str());
        }
        return false;
    }

    gFsrPresentPathUsed = true;
    ++gFsrPresentSuccesses;
    if (!gFsrPresentLoggedBegin || gFsrPresentSuccesses <= 3
        || (gFsrPresentSuccesses % 300) == 0) {
        gFsrPresentLoggedBegin = true;
        diagLogLine("[dx12-fsr] present-path dispatch ok #%llu: render=%ux%u out=%ux%u "
                    "inputs=%s outTex=0x%p backbuffer=%d",
            (unsigned long long)gFsrPresentSuccesses, renderW, renderH,
            (unsigned)s->width, (unsigned)s->height,
            fsr4LastInputsSummary().c_str(), (void*)srTex, s->currentImageIndex);
    }
    return true;
}

// 供 blitSurface 判断是否该让路给 present 链路。
bool fsr4PresentPathClaimed() {
    return gFsrPresentPathUsed;
}

// Java 侧每帧推送 FSR 输入（只在句柄/尺寸变化时调用）。
//   depthTex / mvTex 为主渲染目标的深度 / 运动矢量纹理句柄（0 = 无）
//   renderW/H        渲染分辨率（0 = 由颜色纹理描述推导）
void fsr4SetPresentInputs(uintptr_t depthTex, uintptr_t mvTex, UINT renderW,
    UINT renderH) {
    const bool changed = depthTex != gFsrDepthHint || mvTex != gFsrMvHint
        || renderW != gFsrHintRenderW || renderH != gFsrHintRenderH;
    if (!changed) return;
    gFsrDepthHint = depthTex;
    gFsrMvHint = mvTex;
    gFsrHintRenderW = renderW;
    gFsrHintRenderH = renderH;
    if (!gFsrHintLogged) {
        gFsrHintLogged = true;
    }
    diagLogLine("[dx12-fsr] present inputs: depthTex=0x%llx mvTex=0x%llx render=%ux%u",
        (unsigned long long)depthTex, (unsigned long long)mvTex, renderW, renderH);
}

// ---------------------------------------------------------------------------
// HUD-after-upscale 入口：Java 每次 blit 前推送 GUI 颜色纹理句柄。
//   tex=0          关闭覆盖（完全跳过，行为与旧版一致）
//   width/height   本次 GUI 目标尺寸（仅用于日志/健全性校验，实际采样整幅纹理）
// 只在句柄或尺寸变化时写文件日志，避免每帧刷盘。
// ---------------------------------------------------------------------------
void setHudOverlayTexture(uintptr_t tex, UINT width, UINT height) {
    // AMD FG：HUD 纹理同时作为 FG 的 uiResource（UI 合成，不参与插值）。
    // 注意 tex 是 Dx12Object* 句柄，FFX 要的是它包着的 ID3D12Resource*
    // （直接强转会在 GetDesc() 里访问非法内存 —— 曾经就是这么崩的）。
    if (amdFgConfiguredOn()) {
        Dx12Object* hudObj = reinterpret_cast<Dx12Object*>(tex);
        amdFgSetHudTexture((hudObj && hudObj->resource)
                ? (uintptr_t)hudObj->resource.Get() : 0,
            width, height);
    }
    if (tex == 0) {
        if (gHudTex != 0) {
            diagLogLine("[dx12-hud] overlay disabled (tex=0): post-upscale composite off");
        }
        gHudTex = 0;
        gHudW = 0;
        gHudH = 0;
        return;
    }
    const bool changed = tex != gHudTex || width != gHudW || height != gHudH;
    gHudTex = tex;
    gHudW = width;
    gHudH = height;
    if (changed) {
        diagLogLine("[dx12-hud] overlay set tex=0x%llx size=%ux%u (native GUI target)",
            (unsigned long long)tex, (unsigned)width, (unsigned)height);
    }
}

bool blitSurface(CommandContext* ctx, Dx12Surface* s, Dx12Object* srcTex,
    std::string& err);
static bool blitSurfaceReal(CommandContext* ctx, Dx12Surface* s, Dx12Object* srcTex,
    std::string& err);

bool blitSurface(CommandContext* ctx, Dx12Surface* s, Dx12Object* srcTex,
    std::string& err) {
    static int sEnter = 0;
    if (sEnter < 6) {
        std::fprintf(stderr, "[dx12-blit] enter srcTex=%p idx=%d open=%d\n",
            (void*)srcTex, s ? s->currentImageIndex : -99, ctx ? (int)ctx->listOpen : -1);
        std::fflush(stderr);
        sEnter++;
    }
    // 文件日志探针：原生 stderr 不被 Minecraft 日志收集，只有 diagLogLine 可观测。
    // 每 600 次调用写一行，用于确认 blitSurface 是否真的在每帧被进入。
    static UINT64 sDiagCount = 0;
    ++sDiagCount;
    if (sDiagCount <= 3 || (sDiagCount % 600) == 0) {
        gpuTimerPoll(gBlitGpu);
        diagLogLine("[dx12-blit] enter #%llu srcTex=%p idx=%d listOpen=%d | gpu blit last=%.2fms avg=%.2fms n=%lld",
            (unsigned long long)sDiagCount, (void*)srcTex,
            s ? s->currentImageIndex : -99, ctx ? (int)ctx->listOpen : -1,
            gBlitGpu.lastMs,
            gBlitGpu.n > 0 ? gBlitGpu.sumMs / (double)gBlitGpu.n : 0.0, gBlitGpu.n);
    }
    return blitSurfaceReal(ctx, s, srcTex, err);
}

static bool blitSurfaceReal(CommandContext* ctx, Dx12Surface* s, Dx12Object* srcTex,
    std::string& err) {
    if (!ctx || !ctx->commandList) {
        err = "no command list";
        return false;
    }
    if (!s || s->currentImageIndex < 0) {
        err = "no acquired back buffer";
        return false;
    }
    if (!ctx->listOpen) {
        err = "command list not open (call dx12BeginCommandList first)";
        return false;
    }
    struct BlitGpuScope {
        CommandContext* c;
        bool armed;
        explicit BlitGpuScope(CommandContext* cc) : c(cc), armed(gpuTimerBegin(cc, gBlitGpu, 2)) {}
        ~BlitGpuScope() { if (armed) gpuTimerEnd(c, gBlitGpu, 3); }
    } blitGpuScope(ctx);
    // srcTex 为 null 时仅做纯红色 clear（无 copy），用于渲染循环自检。
    if (!srcTex || !srcTex->resource) {
        srcTex = nullptr;  // 标记为无源纹理，走纯 clear 路径
    }

    ID3D12GraphicsCommandList* cmd = ctx->commandList;
    ID3D12Resource* dst = s->backBuffers[(size_t)s->currentImageIndex].Get();
    // DLSS 超分输出（全分辨率）。非空时用它替代 srcTex 作为 blit 源。
    ID3D12Resource* dlssSrTex = nullptr;
    // XeSS 超分输出（全分辨率）。DLSS 不可用时作为替代源。
    ID3D12Resource* xessSrTex = nullptr;
    // FSR 4 超分输出（全分辨率）。默认关闭（DX12_UPSCALER=fsr4 开启），
    // 启用时优先于 DLSS/XeSS，作为 blit 源。
    ID3D12Resource* fsr4SrTex = nullptr;
    UINT w = s->width;
    UINT h = s->height;
    dbgLogDebug("blitSurface: cmd=%p dst=%p idx=%d w=%u h=%u srcTex=%p",
        (void*)cmd, (void*)dst, s->currentImageIndex, w, h, (void*)srcTex);

    // 源纹理可能是本帧渲染 pass 的输出（RENDER_TARGET/DEPTH_WRITE），或刚
    // 上传完的 COMMON；按跟踪状态过渡到 COPY_SOURCE 再拷贝。
    if (srcTex) transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COPY_SOURCE);
#if DIAG_READBACK_COLOR_TEX
    // P20 诊断：在 CopyTextureRegion 之前读回源纹理像素，确认 shader 输出颜色。
    // 必须在拷贝前执行——CopyTextureRegion 是"读源写目标"原子操作，拷贝后源
    // 内容已不可读；且后续帧可能复用该纹理导致 COMMON→COPY_SOURCE barrier 错配。
    // 仅每 ~30 帧执行（deviceWaitIdle 同步开销）。
    // 注意：srcTex 可能在 self-test 路径中为 null（纯 clear），需先判断。
    if (srcTex) {
        static int rbCount = 0;
        if (++rbCount % 30 == 0) {
            dbgReadbackTexturePixels(srcTex, "colorTex-before-copy");
        }
    }
#endif

    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    barrier.Transition.pResource = dst;
    barrier.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    // Diagnostic: 用纯红色填充 Backbuffer，验证 backbuffer 通路是否工作。
    // 屏幕变红 => 通路正常，问题在 src 纹理内容；仍黑屏 => 跳到第三阶段检查 Present。
#if DIAG_CLEAR_BACKBUFFER_TO_GREEN
    D3D12_RESOURCE_BARRIER clearBarrier{};
    clearBarrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    clearBarrier.Transition.pResource = dst;
    clearBarrier.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    clearBarrier.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
    clearBarrier.Transition.StateAfter = D3D12_RESOURCE_STATE_RENDER_TARGET;
    cmd->ResourceBarrier(1, &clearBarrier);
    dbgLogDebug("blitSurface: after clear barrier transition");
    float greenColor[4] = {0.0f, 1.0f, 0.0f, 1.0f};
    D3D12_CPU_DESCRIPTOR_HANDLE rtv = s->rtvHandles[(size_t)s->currentImageIndex];
    dbgLogDebug("blitSurface: rtv ptr=%p idx=%d", (void*)rtv.ptr, s->currentImageIndex);
    cmd->ClearRenderTargetView(rtv, greenColor, 0, nullptr);
    dbgLogDebug("blitSurface: after ClearRenderTargetView");
    clearBarrier.Transition.StateBefore = D3D12_RESOURCE_STATE_RENDER_TARGET;
    clearBarrier.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_DEST;
    cmd->ResourceBarrier(1, &clearBarrier);
    dbgLogDebug("DIAG_CLEAR_BACKBUFFER_TO_GREEN: backbuffer filled green, w=%u h=%u", w, h);
    // P11：与 #else 路径保持一致——源纹理显式回切 COMMON，避免残留 COPY_SOURCE
    // 状态导致下一帧 beginRenderPass 的 COMMON→RENDER_TARGET barrier 错配（ERROR）。
    if (srcTex) transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COMMON);
    // backbuffer 需回退到 PRESENT，否则下一帧 beginRenderPass 按 COMMON/PRESENT
    // 写 StateBefore 会与实际的 COPY_DEST 错配（ERROR）。
    D3D12_RESOURCE_BARRIER backToPresent{};
    backToPresent.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    backToPresent.Transition.pResource = dst;
    backToPresent.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    backToPresent.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_DEST;
    backToPresent.Transition.StateAfter = D3D12_RESOURCE_STATE_PRESENT;
    cmd->ResourceBarrier(1, &backToPresent);
#else
    // srcTex 为 null 时（首次/自检路径）：backbuffer 内容未定义（驱动常显示
    // 红/杂色），用纯黑 clear 兜底避免启动红屏，再回切 PRESENT。
    if (!srcTex) {
        transitionTo(ctx, dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
        D3D12_CPU_DESCRIPTOR_HANDLE rtv = s->rtvHandles[(size_t)s->currentImageIndex];
        float black[4] = { 0.0f, 0.0f, 0.0f, 1.0f };
        cmd->ClearRenderTargetView(rtv, black, 0, nullptr);
        transitionTo(ctx, dst, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);
        dbgLogDebug("blitSurface: srcTex=null — clear backbuffer to black");
        return true;
    }

    // DLSS 超分：低分辨率世界颜色 + 深度/相机运动矢量 → 全分辨率输出。
    // 成功后 dlssSrTex 非空，blit 改用它作为源，并跳过 CAS 锐化。
    // DLSS 未启用/不可用时尝试 XeSS（两者共用同一份深度与运动矢量捕获）。
    // FSR 4 默认关闭（环境变量 DX12_UPSCALER=fsr4 开启）；启用且求值成功时
    // 直接接管，不再走 DLSS/XeSS；失败则原样回落到既有链路。
    {
        std::string srErr;
        bool fsr4Handled = false;
        {
            static int sReached = 0;
            if (sReached < 6) {
                std::fprintf(stderr, "[dx12-blit] reached FSR block (srcTex=%p)\n", (void*)srcTex);
                std::fflush(stderr);
                sReached++;
            }
            if (sReached <= 2 && srcTex && srcTex->resource) {
                const D3D12_RESOURCE_DESC sd = srcTex->resource->GetDesc();
                diagLogLine("[dx12-blit] FSR block reached: src=%llux%llu fmt=%d -> out=%ux%u "
                            "depthHint=0x%llx hintRender=%ux%u",
                    (unsigned long long)sd.Width, (unsigned long long)sd.Height,
                    (int)sd.Format, (unsigned)s->width, (unsigned)s->height,
                    (unsigned long long)gFsrDepthHint, gFsrHintRenderW, gFsrHintRenderH);
                ++sReached;
            }
        }
        // FSR 4 走 present/blit 链路：26.3 的世界最终仍经由 blitFromTexture →
        // blitSurface 上屏（已用 diagLog 实测），所以在这条链路上超分才有正确的
        // 提交顺序（同一命令列表 → submit → present）。
        //
        // 输入：主渲染目标颜色（render 分辨率）+ Java 推送的深度句柄；
        // 无 NGX 捕获时运动矢量由原生侧合成零矢量（日志标注 real / synthesised）。
        if (!fsr4PresentPathClaimed()) {
            std::string fsr4Err;
            Dx12Object* depthHint = reinterpret_cast<Dx12Object*>(gFsrDepthHint);
            if (fsr4EvaluatePresent(ctx, s, srcTex, depthHint, gFsrHintRenderW,
                    gFsrHintRenderH, &fsr4SrTex, fsr4Err)) {
                fsr4Handled = true;
                dbgLogDebug("blitSurface: FSR4 SR output bound as blit source");
                const UINT64 n = ++gFsrBlitPathSuccesses;
                if (n <= 3 || (n % 600) == 0) {
                    diagLogLine("[dx12-fsr] blit-path dispatch ok #%llu: src=%ux%u out=%ux%u "
                                "inputs=%s",
                        (unsigned long long)n,
                        (unsigned)gFsrHintRenderW, (unsigned)gFsrHintRenderH,
                        (unsigned)s->width, (unsigned)s->height,
                        fsr4LastInputsSummary().c_str());
                }
            } else if (!fsr4Err.empty()) {
                static std::string lastFsr4Err;
                if (fsr4Err != lastFsr4Err) {
                    lastFsr4Err = fsr4Err;
                    diagLogLine("[dx12-fsr] blit-path skipped: %s", fsr4Err.c_str());
                    dbgLog("blitSurface: FSR4 SR skipped: %s", fsr4Err.c_str());
                }
            }
        }
        if (!fsr4Handled
            && ngxDlssEvaluateSr(ctx, s, srcTex, &dlssSrTex, srErr)) {
            dbgLogDebug("blitSurface: DLSS SR output bound as blit source");
        } else if (!fsr4Handled) {
            if (!srErr.empty()) {
                static std::string lastSrErr;
                if (srErr != lastSrErr) {
                    lastSrErr = srErr;
                    dbgLog("blitSurface: DLSS SR skipped: %s", srErr.c_str());
                }
            }
            std::string xessErr;
            if (xessEvaluateSr(ctx, s, srcTex, &xessSrTex, xessErr)) {
                dbgLogDebug("blitSurface: XeSS SR output bound as blit source");
            } else if (!xessErr.empty()) {
                static std::string lastXessErr;
                if (xessErr != lastXessErr) {
                    lastXessErr = xessErr;
                    dbgLog("blitSurface: XeSS SR skipped: %s", xessErr.c_str());
                }
            }
        }
    }

    // P22: Draw-based blit（全屏四边形）— 绕过 CopyTextureRegion 格式不兼容问题。
    // srcTex 格式（如 R32G32B32A32_FLOAT）与 backbuffer（R8G8B8A8_UNORM）不同，
    // CopyTextureRegion 静默失败；改用 GPU 光栅器采样+格式转换。
    //
    // 步骤：
    //   1. PRESENT → RENDER_TARGET（backbuffer）
    //   2. OMSetRenderTargets + SetGraphicsRootSignature + SetPipelineState
    //   3. 源纹理 → PIXEL_SHADER_RESOURCE（采样前必须过渡）
    //   4. 在 srvHeap 分配 SRV 槽位，绑定到根描述符表
    //   5. 绑定顶点/索引缓冲，DrawIndexedInstanced(6,1,0,0,0)
    //   6. RENDER_TARGET → PRESENT（backbuffer）
    //   7. 源纹理 → COMMON（下一帧准备）
    {
        // P67：可见光追演示（默认关闭，DX12_RT_DEMO=1 开启）。
        // 演示已实机验证跑通；默认不占用渲染开销、不遮挡 UI。
        bool rtReady = false;
        static const bool rtDemoEnabled = []() {
            const char* v = std::getenv("DX12_RT_DEMO");
            return v && v[0] == '1';
        }();
        if (rtDemoEnabled) {
            std::string rtErr;
            if (ensureDxrDemo(rtErr) && dxrDemoDispatch(cmd, nowMs() * 0.001, rtErr)) {
                rtReady = true;
            } else if (!rtErr.empty()) {
                static bool rtErrLogged = false;
                if (!rtErrLogged) {
                    rtErrLogged = true;
                    dbgLog("DXR demo: %s", rtErr.c_str());
                }
            }
            // dxrDemoDispatch 切换到了自己的描述符堆，必须恢复本帧 drawHeap，
            // 否则随后的 blit 根表绑定会落到错误的堆上。
            ID3D12DescriptorHeap* heaps[] = { deviceContextForJni().drawHeap.Get() };
            cmd->SetDescriptorHeaps(1, heaps);
        }

        // 1. PRESENT → RENDER_TARGET
        // 使用 transitionTo 而非裸 barrier：将 dst 纳入 ctx->resourceState 跟踪，
        // 使 endCommandList 的 PRESENT 清理循环能正确回切到 COMMON。
        // 初始锚点用 COMMON（flip model 下实际为 PRESENT，但 PRESENT→RENDER_TARGET
        // 与 COMMON→RENDER_TARGET 等价，driver 会忽略冗余 PRESENT→PRESENT barrier）。
        transitionTo(ctx, dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);

        // 显式设置全屏 viewport/scissor：blit 依赖命令列表遗留状态不可靠，
        // 且后续 RT 小窗需要在此基础上缩放。
        D3D12_VIEWPORT fullVp{ 0.0f, 0.0f, (FLOAT)w, (FLOAT)h, 0.0f, 1.0f };
        D3D12_RECT fullRect{ 0, 0, (LONG)w, (LONG)h };
        cmd->RSSetViewports(1, &fullVp);
        cmd->RSSetScissorRects(1, &fullRect);

        // 2. 绑定 RTV 和根签名
        D3D12_CPU_DESCRIPTOR_HANDLE rtv = s->rtvHandles[(size_t)s->currentImageIndex];
        cmd->OMSetRenderTargets(1, &rtv, FALSE, nullptr);
        // 确保 blit 管线已初始化（首帧调用时 initBlitPipeline 尚未运行）
        std::string blitErr;
        initBlitPipeline(blitErr);
        if (!blitErr.empty()) {
            dbgLog("blitSurface: initBlitPipeline FAILED: %s", blitErr.c_str());
            err = "blitSurface: " + blitErr; return false;
        }
        const BlitPipeline* bp = getBlitPipeline();
        // 上采样：渲染缩放 < 100% 时按配置选择双线性 / CAS 锐化 PSO。
        int upscaleMode = 0;
        float upscaleSharpness = 0.0f;
        getBlitUpscaleParams(upscaleMode, upscaleSharpness);
        // DLSS / XeSS / FSR4 输出已是全分辨率，不能再叠加 CAS（会二次锐化并破坏时间稳定性）。
        bool sharpen = dlssSrTex == nullptr && xessSrTex == nullptr
            && fsr4SrTex == nullptr
            && upscaleMode == 1 && upscaleSharpness > 0.0f;
        cmd->SetGraphicsRootSignature(bp->rootSig.Get());
        // HDR10：s->hdr 时换用 PQ/R2020 变体（RTV = R10G10B10A2_UNORM），并写 b1。
        // 锐化 + HDR 组合用 psoHdrSharpen（b0 仍是锐化参数，b1 是纸白）。
        if (s->hdr) {
            cmd->SetPipelineState(sharpen ? bp->psoHdrSharpen.Get() : bp->psoHdr.Get());
            setBlitHdrParams(cmd);
        } else {
            cmd->SetPipelineState(sharpen ? bp->psoSharpen.Get() : bp->pso.Get());
        }
        if (sharpen) {
            const D3D12_RESOURCE_DESC srcDesc = srcTex->resource->GetDesc();
            float params[4] = {
                upscaleSharpness,
                srcDesc.Width > 0 ? 1.0f / (float)srcDesc.Width : 0.0f,
                srcDesc.Height > 0 ? 1.0f / (float)srcDesc.Height : 0.0f,
                0.0f
            };
            cmd->SetGraphicsRoot32BitConstants(1, 4, params, 0);
        }
        dbgLogDebug("blitSurface: set blit rootSig=%p pso=%p",
            (void*)bp->rootSig.Get(), (void*)bp->pso.Get());

        // 3+4. 源纹理过渡 + SRV 分配 + 根描述符表绑定（一步完成）
        // DLSS / XeSS / FSR4 SR 输出是裸 ID3D12Resource（不在 Dx12Object 包装中），
        // 走 raw 绑定。
        if (dlssSrTex) {
            if (!blitBindRawTextureSRV(ctx, dlssSrTex, cmd, err)) {
                dbgLog("blitSurface: DLSS SR blitBindRawTextureSRV FAILED: %s", err.c_str());
                return false;
            }
        } else if (xessSrTex) {
            if (!blitBindRawTextureSRV(ctx, xessSrTex, cmd, err)) {
                dbgLog("blitSurface: XeSS SR blitBindRawTextureSRV FAILED: %s", err.c_str());
                return false;
            }
        } else if (fsr4SrTex) {
            if (!blitBindRawTextureSRV(ctx, fsr4SrTex, cmd, err)) {
                dbgLog("blitSurface: FSR4 SR blitBindRawTextureSRV FAILED: %s", err.c_str());
                return false;
            }
        } else if (!blitBindSourceTexture(ctx, srcTex, cmd, err)) {
            dbgLog("blitSurface: blitBindSourceTexture FAILED: %s", err.c_str());
            return false;
        }

        // 5. 绑定顶点/索引缓冲并绘制
        cmd->IASetVertexBuffers(0, 1, &bp->vbView);
        cmd->IASetIndexBuffer(&bp->ibView);
        dbgLogDebug("blitSurface: drawIndexed inst=1 firstIdx=0 firstVert=0");
        cmd->DrawIndexedInstanced(6, 1, 0, 0, 0);
        dbgLogDebug("blitSurface: drawIndexed done");

        // P67：右下角小窗展示光追结果（RT 纹理 -> blit 管线 -> backbuffer）。
        if (rtReady) {
            ID3D12Resource* rtTex = dxrDemoOutputTexture();
            const UINT margin = 12;
            UINT ow = w / 4;
            UINT oh = ow * 9 / 16;   // 与 512x288 输出同比例
            if (rtTex && ow >= 32 && oh >= 18 && ow + margin <= w && oh + margin <= h) {
                D3D12_VIEWPORT rtVp{};
                rtVp.TopLeftX = (FLOAT)(w - ow - margin);
                rtVp.TopLeftY = (FLOAT)(h - oh - margin);
                rtVp.Width = (FLOAT)ow;
                rtVp.Height = (FLOAT)oh;
                rtVp.MinDepth = 0.0f;
                rtVp.MaxDepth = 1.0f;
                D3D12_RECT rtRect{ (LONG)rtVp.TopLeftX, (LONG)rtVp.TopLeftY,
                                   (LONG)(rtVp.TopLeftX + (FLOAT)ow),
                                   (LONG)(rtVp.TopLeftY + (FLOAT)oh) };
                cmd->RSSetViewports(1, &rtVp);
                cmd->RSSetScissorRects(1, &rtRect);
                // 输出纹理已由 dxrDemoDispatch 置为 PIXEL_SHADER_RESOURCE，直接绑定。
                if (blitBindRawTextureSRV(ctx, rtTex, cmd, err)) {
                    cmd->DrawIndexedInstanced(6, 1, 0, 0, 0);
                } else {
                    dbgLog("blitSurface: RT overlay bind FAILED: %s", err.c_str());
                }
                // 恢复全屏视口，避免影响同 list 后续绘制。
                cmd->RSSetViewports(1, &fullVp);
                cmd->RSSetScissorRects(1, &fullRect);
            }
        }

        // -------------------------------------------------------------------
        // HUD-after-upscale：此时 backbuffer 已经是 FSR/DLSS/XeSS 放大后的
        // 全分辨率世界（或直出源），最后把原生分辨率 GUI 以预乘 alpha 覆盖。
        // gHudTex == 0（默认 / 功能关闭）时完全跳过。
        //
        // AMD FG 开启时：HUD 不再写进 backbuffer（否则会被插值拖影）。默认
        // callback 路径在 FG 的 presentCallback 里把它画到每个上屏帧上；那需要
        // 一份私有影子（present 队列 vs 下一帧 GUI pass 的竞态），所以这里每帧
        // 先在游戏队列上把 HUD 拷进影子环。ui 路径则把 HUD 注册给 swapchain 的
        // UI 合成器。两条路径都只有在"已经证明自己在工作"之后才让 blit 停手。
        // -------------------------------------------------------------------
        if (gHudTex != 0) {
            // callback 路径专用；其它路径/关闭时立即返回，无副作用。
            Dx12Object* hudShadowSrc = reinterpret_cast<Dx12Object*>(gHudTex);
            std::string shadowErr;
            static bool sShadowErrLogged = false;
            if (!amdFgHudShadowCopy(ctx, hudShadowSrc, shadowErr) && !sShadowErrLogged) {
                sShadowErrLogged = true;
                diagLogLine("[dx12-hud] HUD shadow copy failed: %s (HUD stays in the "
                            "pre-interpolation blit)", shadowErr.c_str());
            }
        }
        if (gHudTex != 0 && amdFgCompositesHud()) {
            static bool sLoggedFgHud = false;
            if (!sLoggedFgHud) {
                sLoggedFgHud = true;
                diagLogLine("[dx12-hud] composite skipped in blit: HUD is composited after "
                            "FG interpolation (route=%s tex=0x%llx %ux%u)",
                    amdFgHudRouteName(), (unsigned long long)gHudTex,
                    (unsigned)gHudW, (unsigned)gHudH);
            }
        } else if (gHudTex != 0) {
            Dx12Object* hudTex = reinterpret_cast<Dx12Object*>(gHudTex);
            std::string hudErr;
            bool hudBound = false;
            if (!hudTex || !hudTex->resource) {
                hudErr = "HUD overlay: invalid texture handle";
            } else if (!bp->psoHud) {
                hudErr = "HUD overlay: psoHud unavailable";
            } else {
                hudBound = blitBindSourceTexture(ctx, hudTex, cmd, hudErr);
            }
            if (hudBound) {
                // HDR10：HUD 是 SDR 预乘 alpha 纹理，psoHdrHud 解预乘 -> PQ -> 再乘 alpha。
                cmd->SetPipelineState(s->hdr ? bp->psoHdrHud.Get() : bp->psoHud.Get());
                if (s->hdr) setBlitHdrParams(cmd);
                cmd->DrawIndexedInstanced(6, 1, 0, 0, 0);
                const UINT64 n = ++gHudCompositeOk;
                if (n <= 3 || (n % 600) == 0) {
                    diagLogLine("[dx12-hud] composite ok #%llu: hud=%ux%u backbuf=%ux%u "
                                "world=%s blend=premult-alpha",
                        (unsigned long long)n, (unsigned)gHudW, (unsigned)gHudH,
                        (unsigned)s->width, (unsigned)s->height,
                        fsr4SrTex ? "fsr4" : (dlssSrTex ? "dlss"
                            : (xessSrTex ? "xess" : "direct")));
                }
                // 回切 COMMON，下一帧 GUI render pass 以 COMMON 为起点。
                transitionTextureTo(ctx, hudTex, D3D12_RESOURCE_STATE_COMMON);
            } else {
                ++gHudCompositeFail;
                if (hudErr != gHudLastError) {
                    gHudLastError = hudErr;
                    diagLogLine("[dx12-hud] composite skipped: %s", hudErr.c_str());
                }
            }
        }

        // AMD FSR Frame Generation：把本帧的深度 / 运动矢量 / 相机 / frameID 喂给
        // FG（记录进本帧命令列表，随后的 Present 由 FI swapchain 负责插值）。
        // frameID 每帧严格 +1（见 amd_fg.cpp）。HDR 下走 PQ 路径（见 amd_fg.cpp）。
        if (amdFgConfiguredOn() && amdFgIsActive()) {
            std::string amdFgErr;
            amdFgPrepare(ctx, s, amdFgErr);
        }

        // DLSS-G：真实 backbuffer 已绘制完成（此时仍是 RENDER_TARGET）。
        // 复制到保留纹理后求值生成帧，并把待呈现条目交给渲染线程。
        // HDR10：DLSS-G 的资源固定 R8G8B8A8_UNORM，无法承载 10-bit PQ 背缓冲。
        if (!s->hdr) {
            std::string fgErr;
            ngxDlssAfterBlit(ctx, s, fgErr);
        }

        // 6. RENDER_TARGET → PRESENT
        transitionTo(ctx, dst, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT);

        // 7. 源纹理 → COMMON（为下一帧 beginRenderPass 准备）
        if (srcTex) transitionTextureTo(ctx, srcTex, D3D12_RESOURCE_STATE_COMMON);
        if (dlssSrTex) transitionTo(ctx, dlssSrTex,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
        if (xessSrTex) transitionTo(ctx, xessSrTex,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
        if (fsr4SrTex) transitionTo(ctx, fsr4SrTex,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
    }
#endif
    // P6 诊断：源纹理实际尺寸（拷贝是 min(源, backbuffer) 区域，若源比窗口小
    // 画面会留黑边；若源未渲染则纯色）。
    // srcTex 为 null 时（纯 clear 路径）跳过诊断日志，避免解引用空指针。
    if (srcTex && srcTex->resource) {
        D3D12_RESOURCE_DESC srcDesc = srcTex->resource->GetDesc();
        bool srcWasWritten = ctx->colorTargetsWritten;
        dbgLogDebug("blitSurface: ctx=%p ctxW=%d src=%p -> backbuf=%ux%u",
            (void*)ctx, (int)ctx->colorTargetsWritten, (void*)srcTex, w, h);
        dbgLogDebug("blitSurface: src=%p srcW=%llu srcH=%llu fmt=%d wasWritten=%d -> backbuf=%ux%u",
            (void*)srcTex, (unsigned long long)srcDesc.Width,
            (unsigned long long)srcDesc.Height, (int)srcTex->dxgiFormat,
            (int)srcWasWritten, w, h);
    } else {
        dbgLogDebug("blitSurface: srcTex=null (pure red clear), no src diagnostic");
    }
    // 记录本帧 blit 写入的 back buffer 下标（present 后 currentImageIndex=-1，
    // readback 必须用此值才能读到真实画面）。
    s->lastBlitIndex = s->currentImageIndex;
    return true;
}

// immediate=true：帧生成插入的合成帧使用——必须尽快上屏，不能等垂直同步，
// 否则每个真实帧要占两个 vblank，实际帧率反而减半。
static void presentSurfaceInternal(Dx12Surface* s, bool immediate) {
    if (!s || !s->swapChain) {
        return;
    }
    // IMMEDIATE=0 -> Present(0, ALLOW_TEARING)；FIFO_RELAXED=3 -> Present(1, 0)；
    // 其余（FIFO=2 等）-> Present(1, 0)。
    //
    // P65（全屏掉帧根因）：flip model 下，**全屏**（独立翻转/独占）时 syncInterval=0
    // 但不带 DXGI_PRESENT_ALLOW_TEARING 的 Present 仍被 DXGI 同步到垂直刷新——
    // 实测 1920x1081 每帧 Present 阻塞 ~5.6ms（~150FPS），而窗口模式走 DWM 合成
    // Present 立即返回（~0.15ms）故无此问题。传入 ALLOW_TEARING 后全屏不再同步到
    // vblank（等价官方 Vulkan 的 IMMEDIATE present，实测官方全屏 1022FPS）。
    // 前提：swapchain 创建时带 ALLOW_TEARING（s->allowTearing），且 syncInterval==0。
    UINT syncInterval = (immediate || s->presentMode == 0) ? 0 : 1;
    UINT flags = ((immediate || s->presentMode == 0) && s->allowTearing)
        ? DXGI_PRESENT_ALLOW_TEARING : 0;
    // P15 诊断：每 30 帧打印 present 摘要（含 back buffer index + 结果）
    // P3.2 诊断：每帧检查 Backbuffer 格式和尺寸是否与窗口匹配
    if (!s->backBuffers.empty()) {
        ID3D12Resource* bb = s->backBuffers[(size_t)(s->currentImageIndex >= 0 ? s->currentImageIndex : 0)].Get();
        if (bb) {
            D3D12_RESOURCE_DESC bbDesc = bb->GetDesc();
            if ((s->currentImageIndex + 1) % 30 == 0) {
                dbgLogInfo("presentSurface: idx=%d sync=%u suboptimal=%d bbFmt=%d bbW=%llu bbH=%llu winW=%u winH=%u",
                    (int)s->currentImageIndex, syncInterval, (int)s->suboptimal,
                    (int)bbDesc.Format, (unsigned long long)bbDesc.Width, (unsigned long long)bbDesc.Height,
                    (unsigned)s->width, (unsigned)s->height);
            }
        }
    }
    if ((s->currentImageIndex + 1) % 30 == 0) {
        dbgLogInfo("presentSurface: idx=%d sync=%u flags=%u tearing=%d suboptimal=%d",
            (int)s->currentImageIndex, syncInterval, flags, (int)s->allowTearing, (int)s->suboptimal);
    }
    HRESULT hr = s->swapChain->Present(syncInterval, flags);
    // present 后 backbuffer 所有权已释放（vanilla 每帧 acquire->blit->present，
    // 若此处不重置，configureSurface 的 ResizeBuffers 会误以为仍有 acquired
    // backbuffer 而返回 DXGI_ERROR_NOT_CURRENTLY_AVAILABLE -> 画面冻结）。
    s->currentImageIndex = -1;
    if (hr == DXGI_STATUS_OCCLUDED) {
        dbgLog("presentSurface: OCCLUDED (window fully occluded) -> suboptimal");
        s->suboptimal = true;
    } else if (hr == DXGI_STATUS_MODE_CHANGED) {
        dbgLog("presentSurface: MODE_CHANGED -> suboptimal");
        s->suboptimal = true;
    } else if (FAILED(hr)) {
        dbgLog("presentSurface: FAILED %s", hrText(hr).c_str());
        s->suboptimal = true;
    } else {
        // 每帧成功路径：默认级别下静默（stderr/文件写位于帧关键路径上）。
        dbgLogDebug("presentSurface: ok (syncInterval=%u)", syncInterval);
        s->suboptimal = false;  // 正常 present 清除 suboptimal 标记
    }
    // AMD FG：每 ~5s 写一行 rendered vs presented 的帧率统计（uplift 证据）。
    amdFgLogStatsIfDue();
}

void presentSurface(Dx12Surface* s) {
    presentSurfaceInternal(s, false);
}

void presentSurfaceInterpolated(Dx12Surface* s) {
    presentSurfaceInternal(s, true);
}

void destroySurface(Dx12Surface* s) {
    if (!s) return;
    dbgLog("destroySurface: enter surface=%p", (void*)s);
    // P33 修复：async render thread 可能在 destroySurface 期间仍在操作同一 swapchain。
    // 先等待渲染线程完成当前帧（仅同步，不销毁线程），再等 GPU 空闲，
    // 避免 deviceWaitIdle → queue->Signal 与渲染线程的 Present 并发访问 swapchain 导致崩溃。
    waitForRenderThreadSubmit();
    std::string err;
    deviceWaitIdle(err);
    // P33 fix：等待 per-surface present fence，确保 Display Controller 已完成
    // flip 并释放 backbuffer 引用。IMMEDIATE 模式 + FLIP_DISCARD 下，deviceWaitIdle
    // 不等待 display controller，backbuffer 仍可能被 DWM 异步读取。
    if (!s->surfacePresentFences.empty()) {
        UINT64 pv = 0;
        for (UINT64 v : s->surfacePresentFences) if (v > pv) pv = v;
        if (pv > 0) {
            DeviceContext& dc = deviceContextForJni();
            if (dc.queueFence) {
                HANDLE hEvt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
                if (hEvt) {
                    HRESULT hr = dc.queueFence->SetEventOnCompletion(pv, hEvt);
                    if (SUCCEEDED(hr)) {
                        WaitForSingleObject(hEvt, 5000);
                    }
                    CloseHandle(hEvt);
                }
            }
        }
    }
    // P33 fix：present fence 等 GPU 完成所有命令（含 present），此时再 flush
    // 延迟删除对象，确保不在 GPU 仍引用资源时释放它们（消除 PreSwapInfoQueue
    // CORRUPTION 警告的根本原因）。
    flushPendingDeletes();
    // AMD FG：销毁 FG context 与 FI swapchain（在释放 surface 的 swapchain 引用之前）。
    amdFgShutdown();
    if (getActiveSurface() == s) setActiveSurface(nullptr);
    delete s;
    dbgLog("destroySurface: done surface=%p", (void*)s);
}

// 仅清理表面，不调用 deviceWaitIdle（供 C++ 内部使用：render thread 已自行退出后调用）
void destroySurfaceNoWaitIdle(Dx12Surface* s) {
    if (!s) return;
    if (getActiveSurface() == s) setActiveSurface(nullptr);
    delete s;
}

// P6 诊断：读回 back buffer 采样像素。内部先等 GPU 完全空闲（同步一帧），
// 用一次性命令列表拷贝到 readback staging，Map 后打印 3x3 网格 RGBA。
// 每 ~60 帧调用一次，同步开销可忽略。结论判读：
//   纯红/纯黑/纯灰 = 画面只有 clear 色（绘制内容不可见/未生效）
//   多色且中心有内容 = 渲染正常，问题在别处（blit 区域/尺寸等）。
bool readbackSurfacePixels(Dx12Surface* s, std::string& err) {
    DeviceContext& ctx = deviceContextForJni();
    if (!ctx.device || !ctx.queue) { err = "device not initialized"; return false; }
    if (!s || s->backBuffers.empty()) { err = "surface has no back buffers"; return false; }
    if (!deviceWaitIdle(err)) { err = "deviceWaitIdle failed: " + err; return false; }

    // 选择要读回的 back buffer：
    // 1. 优先 currentImageIndex：表示当前已 acquire、本帧正在使用的 backBuffer。
    //    游戏可能直接通过 beginRenderPass 渲染到表面纹理而非走 blit 路径，
    //    此时 lastBlitIndex 是旧帧的残留值，用它会读到过时数据（黑屏/错误内容）。
    // 2. 其次 lastBlitIndex：当 currentImageIndex == -1（present 后尚未 acquire
    //    新帧）时，用最近一次 blit 的 backBuffer 作为兜底，保证测试自检能读到
    //    真实画面——GetCurrentBackBufferIndex 会跳到下一帧未写入的 buffer（全 0 假黑屏）。
    int idx = s->currentImageIndex;
    if (idx < 0 || idx >= (int)s->backBuffers.size()) {
        if (s->lastBlitIndex >= 0 && s->lastBlitIndex < (int)s->backBuffers.size()) {
            idx = s->lastBlitIndex;
        } else {
            idx = (int)s->swapChain->GetCurrentBackBufferIndex();
        }
    }
    if (idx < 0 || idx >= (int)s->backBuffers.size()) {
        err = "no valid back buffer for readback (idx=" + std::to_string(idx) + ")";
        return false;
    }
    ID3D12Resource* bb = s->backBuffers[(size_t)idx].Get();
    D3D12_RESOURCE_DESC bd = bb->GetDesc();
    UINT w = (UINT)bd.Width, h = bd.Height;
    // R8G8B8A8 与 R10G10B10A2 都是 4 字节/texel，行距计算一致；footprint 的
    // Format 必须等于资源格式，否则 CopyTextureRegion 直接失败。
    UINT64 rowBytes = (UINT64)w * 4;
    UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    UINT64 total = pitch * h;

    static ComPtr<ID3D12Resource> staging;
    if (!staging || staging->GetDesc().Width < total) {
        D3D12_RESOURCE_DESC desc{};
        desc.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        desc.Width = total;
        desc.Height = 1;
        desc.DepthOrArraySize = 1;
        desc.MipLevels = 1;
        desc.SampleDesc.Count = 1;
        desc.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        hp.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN;
        hp.MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN;
        hp.CreationNodeMask = 0;
        hp.VisibleNodeMask = 0;
        if (FAILED(ctx.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE,
            &desc, D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) {
            err = "CreateCommittedResource(readback staging) failed";
            return false;
        }
    }

    static ComPtr<ID3D12CommandAllocator> alloc;
    static ComPtr<ID3D12GraphicsCommandList> cl;
    if (!alloc) {
        if (FAILED(ctx.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&alloc)))) { err = "CreateCommandAllocator failed"; return false; }
    }
    if (!cl) {
        if (FAILED(ctx.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(&cl)))) { err = "CreateCommandList failed"; return false; }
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
    if (FAILED(ctx.queue->Signal(ctx.queueFence.Get(), fv))) {
        err = "Signal(readback) failed"; return false;
    }
    if (!waitForQueueFenceValue(fv, 5'000'000'000ULL, err)) {
        err = "readback wait timeout: " + err; return false;
    }

    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) { err = "staging Map failed"; return false; }
    const uint8_t* base = (const uint8_t*)ptr;
    const bool hdrTexels = (bd.Format == kHdrSwapChainFormat);
    int xs[3] = { 0, (int)w / 2, (int)w - 1 };
    int ys[3] = { 0, (int)h / 2, (int)h - 1 };
    for (int yi = 0; yi < 3; ++yi) {
        for (int xi = 0; xi < 3; ++xi) {
            const uint8_t* p = base + (UINT64)ys[yi] * pitch + (UINT64)xs[xi] * 4;
            uint8_t c[4] = {0, 0, 0, 0};
            hdrDecodeTexelToSdr8(p, bd.Format, c);
            dbgLog("readback[%ux%u]%s (%d,%d) = RGBA(%3d,%3d,%3d,%3d)",
                w, h, hdrTexels ? " [HDR10 PQ->SDR]" : "",
                xs[xi], ys[yi], c[0], c[1], c[2], c[3]);
        }
    }
    // P6 可视化：整帧 dump 成 BMP + ASCII 缩略图，直接看 backbuffer 实际画面。
    // HDR10 时先按 PQ->SDR 解码成 8-bit RGBA，dump 与 SDR 会话可直接比较。
    if (hdrTexels) {
        std::vector<uint8_t> ldr((size_t)w * (size_t)h * 4);
        for (UINT y = 0; y < h; ++y) {
            const uint8_t* srow = base + (UINT64)y * pitch;
            uint8_t* drow = ldr.data() + (size_t)y * (size_t)w * 4;
            for (UINT x = 0; x < w; ++x) {
                hdrDecodeTexelToSdr8(srow + (UINT64)x * 4, bd.Format, drow + (size_t)x * 4);
            }
        }
        dbgDumpPixelsToFile(ldr.data(), w, h, (UINT64)w * 4, "backbuf");
    } else {
        dbgDumpPixelsToFile(base, w, h, pitch, "backbuf");
    }
    staging->Unmap(0, nullptr);
    return true;
}

}  // namespace dx12mc
