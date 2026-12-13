// AMD FSR Frame Generation 4.0.2 (ffx-api / DirectX 12) integration.
//
// NOTE: parts of this file's Chinese comments were mangled by a PowerShell
// encoding round-trip during integration iterations. The code is unaffected;
// this header is the authoritative English description of the design.
//
// ---------------------------------------------------------------------------
// Motion vectors (task item 4)
// ---------------------------------------------------------------------------
// Our MVs come from ngx_dlss_render.cpp's MV compute pass (shared with FSR 4
// upscaling and the RT denoiser):
//   * resolution: RENDER resolution (e.g. 1286x723 or 1715x964), not display;
//   * space: pixel space, current->previous, y down (the shader multiplies by
//     renderSize/2 directly);
//   * jitter: the shader unprojects with the jittered inverse VP and reprojects
//     with the UNJITTERED current/previous VP, so the output carries no jitter.
// Therefore the FG context is created WITHOUT
//   FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION (our MVs are
//   already jitter-free; enabling it would subtract the jitter twice) and
//   WITHOUT FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS (the
//   MV texture is render-resolution). renderSize is the render resolution and
//   motionVectorScale = (1,1): FFX converts render-pixel MVs to presentation
//   space internally (that is exactly what the header comment "set to (1,1) if
//   motion vectors are already in pixel space" means). Override with
//   DX12_FG_MV_SCALE=<float> for A/B experiments.
//
// ---------------------------------------------------------------------------
// HUD (task item 3)
// ---------------------------------------------------------------------------
// The HUD is a native display-size RGBA target (Dx12HudTarget) cleared to
// transparent and blended with premultiplied alpha. Composition routes
// (env DX12_FG_HUD):
//
//   * "callback" (DEFAULT, fixed): the HUD is composited AFTER interpolation in
//     FG's presentCallback. The callback runs once per PRESENTED frame (rendered
//     and generated) and must do two things, because the FI swapchain does not
//     copy the frame for us (see the reference implementation:
//     "Use pDxCmdList to copy pBbResource and render UI into the
//     outputSwapChainBuffer"):
//       1. CopyResource(currentBackBuffer -> outputSwapChainBuffer);
//       2. draw the premultiplied HUD over it.
//     Resource states follow the descriptors: transition from the declared
//     state, and restore the declared state at the end.
//     The HUD source is a private shadow ring copied on the game queue in
//     amdFgHudShadowCopy(): the callback runs on FFX's present queue while Java
//     rewrites the real HUD target next frame, so sampling it directly would
//     race (and would flip its tracked D3D12 state across queues).
//     The route only arms after the first successful compose; until then the
//     blit keeps drawing the HUD, and any failure (missing resources, format
//     mismatch, pipeline unavailable) permanently falls back to the blit
//     composite and unregisters the callback. A frame is therefore never left
//     without a HUD, and the world can never be lost by this path.
//
//   * "ui": registers the HUD as the swapchain's uiResource
//     (ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 with
//     USE_PREMUL_ALPHA | ENABLE_INTERNAL_UI_DOUBLE_BUFFERING). This descriptor
//     belongs to the FRAMEGENERATIONSWAPCHAIN effect and MUST be configured on
//     the swapchain context; chaining it into ffxConfigureDescFrameGeneration
//     (the previous implementation) is silently ignored, which is why the HUD
//     never appeared on this route before.
//
//   * "off": the old behaviour, HUD composited by blitSurfaceReal BEFORE FG
//     interpolation (part of the interpolated image; kept as an A/B control and
//     as the fallback target of the two routes above).
//
// ---------------------------------------------------------------------------
// Swapchain (task item 1)
// ---------------------------------------------------------------------------
// ffxCreateContextDescFrameGenerationSwapChainWrapDX12 is implemented and
// attempted first, but on FG 4.0.2.4555 + Adrenalin 26.11.2 + RX 9070 XT the
// wrap provider returns FFX_API_RETURN_ERROR_RUNTIME_ERROR for both HWND and
// composition swapchains, and crashes the process when it fails (a standalone
// probe reproduces it: dx12AmdFgProbeStandalone strategy 0/1/2/3/4 all fail and
// the process dies at teardown; see dll-diag.log "wrap FAILED"). The working
// path is ffxCreateContextDescFrameGenerationSwapChainForHwndDX12: FFX creates
// the FrameInterpolationSwapchain itself (verified by the probe, strategy 5,
// 180 frames and by the game). The wrap path therefore defaults OFF and can be
// re-enabled with DX12_FG_TRY_WRAP=1 for diagnostics.
//
// frameID is incremented by exactly 1 per rendered frame and passed to
// ffxConfigureDescFrameGeneration and ffxDispatchDescFrameGenerationPrepareV2.
// Create-descs are heap allocated (FgDescs) and freed only after the contexts
// are destroyed. The FG context is created during surface configuration
// (before the first rendered frame), never inside the first frame.
//#include "amd_fg.h"

#include "amd_fg.h"
#include "dx12_diag_log.h"
#include "dx12_hdr.h"
#include "ngx_dlss_render.h"
#include "fsr_ray_regeneration.h"   // RtDenoiseMotionInfo / rtDenoiseLastMotion（仅诊断）

#include <windows.h>
#include <d3d12.h>
#include <dxgi1_5.h>
#include <dxgidebug.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <vector>

// 与 fsr4_upscale.cpp 相同的日志通道：stderr 不会被 Minecraft 的日志读取器捕获，
// 只有 dx12_diag_log 的文件 sink 可观测。
#undef dbgLog
#define dbgLog(...) do { \
    char _fgLine[1600]; \
    std::snprintf(_fgLine, sizeof(_fgLine), __VA_ARGS__); \
    std::fprintf(stderr, "[dx12-fg] %s\n", _fgLine); \
    std::fflush(stderr); \
    ::dx12mc::diagLogLine("[dx12-fg] %s", _fgLine); \
} while (0)

// FidelityFX SDK v2.4.0 头文件（vendored，见 third_party/fsr4）。
// 与 fsr4_upscale.cpp 相同：FFX_API_ENTRY 只是声明，不会给 dx12_mc.dll 增加导出。
#include "framegeneration/include/ffx_framegeneration.h"
#include "framegeneration/include/dx12/ffx_api_framegeneration_dx12.h"

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// å°å·¥å…·
// ---------------------------------------------------------------------------

bool envFlagOn(const wchar_t* name) {
    wchar_t buf[32] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, 32);
    if (n == 0 || n >= 32) return false;
    return buf[0] == L'1' || buf[0] == L't' || buf[0] == L'T'
        || buf[0] == L'y' || buf[0] == L'Y';
}

// Explicit "off" for a flag whose default is on. Unset/empty keeps the default.
bool envFlagOff(const wchar_t* name) {
    wchar_t buf[32] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, 32);
    if (n == 0 || n >= 32) return false;
    return buf[0] == L'0' || buf[0] == L'f' || buf[0] == L'F'
        || buf[0] == L'n' || buf[0] == L'N';
}

float envFloat(const wchar_t* name, float def) {
    wchar_t buf[64] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, 64);
    if (n == 0 || n >= 64) return def;
    wchar_t* end = nullptr;
    const double v = wcstod(buf, &end);
    if (end == buf || !std::isfinite(v)) return def;
    return (float)v;
}

std::string narrow(const wchar_t* w) {
    if (!w) return std::string();
    char buf[2048] = {};
    const int n = WideCharToMultiByte(CP_UTF8, 0, w, -1, buf, sizeof(buf) - 1,
        nullptr, nullptr);
    return n > 0 ? std::string(buf, (size_t)n - 1) : std::string();
}

// ---------------------------------------------------------------------------
// 诊断开关（全部 env 门控；未设置 = 与既有行为**逐字节相同**）
//
//   DX12_FG_JITTER_MODE     0（默认）= 相机亚像素 jitter（现状）
//                           1 = 强制 jitterOffset=(0,0)
//                           2 = 相机 jitter，但按 渲染→输出 的比例缩放
//                               （即 jitterPx * displayW/renderW；用来验证单位）
//   DX12_FG_DEBUG_FLAGS     <bits> OR 进 PrepareV2.flags（AMD 调试可视化：
//                           1=TEAR_LINES 2=RESET_INDICATORS 4=DEBUG_VIEW
//                           16=PACING_LINES）；非 0 时每次 prepare 都记一行日志
//   DX12_FG_DEPTH_INFINITE  1 = 创建上下文时追加 DEPTH_INFINITE
//   DX12_FG_TRACE           <stride> 每 stride 个渲染帧输出一行逐帧诊断
//   DX12_FG_RESET_COUPLING  0 = 关闭跨阶段重置耦合（默认 1 = 严格同帧耦合）
// ---------------------------------------------------------------------------

// ffx-api debug checker 的消息回调（只写文件 sink）。
void fgDebugMessage(uint32_t type, const wchar_t* message) {
    dbgLog("FG[ffx %s]: %s",
        type == FFX_API_MESSAGE_TYPE_ERROR ? "error" : "warn",
        message ? narrow(message).c_str() : "(null)");
}

int fgJitterMode() {
    static const int sMode = (int)envFloat(L"DX12_FG_JITTER_MODE", 0.0f);
    return sMode;
}

uint32_t fgDebugFlags() {
    static const uint32_t sFlags =
        (uint32_t)(int64_t)envFloat(L"DX12_FG_DEBUG_FLAGS", 0.0f);
    return sFlags;
}

int fgTraceStride() {
    static const int sStride = (int)envFloat(L"DX12_FG_TRACE", 0.0f);
    return sStride;
}

// 运动闸门阈值：Java 配置（fg_interp_gate_px）为准，环境变量可覆盖。
// 默认 0 = 关闭（= 现状，不做任何闸门）。
std::atomic<float> gInterpGatePxConfig{0.0f};

float fgInterpGatePx() {
    static const float sEnv = envFloat(L"DX12_FG_INTERP_GATE_PX", -1.0f);
    if (sEnv >= 0.0f) return sEnv;            // env 覆盖（离线 A/B）
    const float v = gInterpGatePxConfig.load();
    return (v > 0.0f) ? v : 0.0f;
}

bool fgResetCouplingOn() {
    // 默认 OFF（= 现状）。设为 1 时：渲染侧（FSR4 超分）本帧丢弃历史，
    // 帧生成也必须在同一帧丢弃（见 amdFgPrepare 里的说明）。
    static const bool sOn = envFloat(L"DX12_FG_RESET_COUPLING", 0.0f) != 0.0f;
    return sOn;
}

// 从投影/逆投影推导真实深度范围（row-major / row-vector，与 MV shader 同约定）。
// 用途：验证 Java 透传的 cameraNear/Far 是否就是投影实际使用的平面，
// 以及投影是否是**无限远平面**（仅此情况下才需要 DEPTH_INFINITE）。
struct FgDepthRange {
    bool valid = false;
    bool infinite = false;
    float nearD = 0.0f;
    float farD = 0.0f;
};

inline void fgTransformPoint(const float* m, float x, float y, float z, float w,
    float out[4]) {
    out[0] = x * m[0] + y * m[4] + z * m[8] + w * m[12];
    out[1] = x * m[1] + y * m[5] + z * m[9] + w * m[13];
    out[2] = x * m[2] + y * m[6] + z * m[10] + w * m[14];
    out[3] = x * m[3] + y * m[7] + z * m[11] + w * m[15];
}

FgDepthRange fgDeriveDepthRange(const float* invProj) {
    FgDepthRange r{};
    bool any = false;
    for (int i = 0; i < 16; ++i) {
        if (invProj[i] != 0.0f && std::isfinite(invProj[i])) any = true;
    }
    if (!any) return r;
    const float ndcZ[2] = { 1.0f, 0.0f };   // 反向 Z：near=1, far=0
    float d[2] = { 0.0f, 0.0f };
    for (int k = 0; k < 2; ++k) {
        float v[4];
        fgTransformPoint(invProj, 0.0f, 0.0f, ndcZ[k], 1.0f, v);
        if (!std::isfinite(v[3]) || std::fabs(v[3]) < 1e-9f) return r;
        const float x = v[0] / v[3], y = v[1] / v[3], z = v[2] / v[3];
        if (!std::isfinite(x) || !std::isfinite(y) || !std::isfinite(z)) return r;
        d[k] = std::sqrt(x * x + y * y + z * z);
    }
    r.valid = true;
    r.nearD = d[0];
    r.farD = d[1];
    // 反向 Z（[1..0]，本项目已确认）：NDC z=1 是近平面，NDC z=0 是远平面。
    // 无限远平面时 NDC z=0 反投影出的距离是 inf/极大值。
    r.infinite = !std::isfinite(r.farD) || r.farD > 1.0e5f;
    return r;
}

std::wstring moduleDirectory() {    HMODULE mod = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
            | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(&moduleDirectory), &mod)) {
        return std::wstring();
    }
    wchar_t path[MAX_PATH] = {};
    const DWORD n = GetModuleFileNameW(mod, path, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return std::wstring();
    std::wstring full(path, n);
    const size_t pos = full.find_last_of(L"\\/");
    return pos == std::wstring::npos ? std::wstring() : full.substr(0, pos);
}

std::string dllVersionString(const std::wstring& path) {
    DWORD handle = 0;
    const DWORD size = GetFileVersionInfoSizeW(path.c_str(), &handle);
    if (size == 0) return "(no version resource)";
    std::vector<unsigned char> buf(size);
    if (!GetFileVersionInfoW(path.c_str(), 0, size, buf.data())) return "(version read failed)";
    VS_FIXEDFILEINFO* ffi = nullptr;
    UINT len = 0;
    if (!VerQueryValueW(buf.data(), L"\\", (LPVOID*)&ffi, &len) || !ffi) {
        return "(no fixed info)";
    }
    char out[96];
    std::snprintf(out, sizeof(out), "%u.%u.%u.%u",
        (unsigned)HIWORD(ffi->dwFileVersionMS), (unsigned)LOWORD(ffi->dwFileVersionMS),
        (unsigned)HIWORD(ffi->dwFileVersionLS), (unsigned)LOWORD(ffi->dwFileVersionLS));
    return std::string(out);
}

// ---------------------------------------------------------------------------
// ffx-api åŠ¨æ€åŠ è½½
// ---------------------------------------------------------------------------

struct FgApi {
    HMODULE module = nullptr;
    bool loadTried = false;
    bool loadFailed = false;
    std::string path;
    std::string version;
    std::string error;

    PfnFfxCreateContext createContext = nullptr;
    PfnFfxDestroyContext destroyContext = nullptr;
    PfnFfxConfigure configure = nullptr;
    PfnFfxQuery query = nullptr;
    PfnFfxDispatch dispatch = nullptr;
};

FgApi gApi;

// 一次性加载 amd_fidelityfx_framegeneration_dx12.dll。
// 查找顺序：DX12_FG_DLL_DIR → dx12_mc.dll 同目录（部署时 dx12mod/）→ 裸文件名。
bool ensureApi(std::string& err) {
    if (gApi.createContext) return true;
    if (gApi.loadFailed) { err = gApi.error; return false; }
    if (gApi.loadTried) { err = gApi.error.empty() ? "load in progress" : gApi.error; return false; }
    gApi.loadTried = true;

    std::vector<std::wstring> dirs;
    wchar_t envDir[1024] = {};
    const DWORD n = GetEnvironmentVariableW(L"DX12_FG_DLL_DIR", envDir, 1024);
    if (n > 0 && n < 1024) dirs.push_back(std::wstring(envDir, n));
    const std::wstring mod = moduleDirectory();
    if (!mod.empty()) dirs.push_back(mod);

    const wchar_t* kName = L"amd_fidelityfx_framegeneration_dx12.dll";
    HMODULE m = nullptr;
    std::wstring used;
    for (const auto& d : dirs) {
        const std::wstring full = d + L"\\" + kName;
        m = LoadLibraryW(full.c_str());
        if (m) { used = full; break; }
    }
    if (!m) {
        m = LoadLibraryW(kName);
        if (m) used = kName;
    }
    if (!m) {
        const DWORD gle = GetLastError();
        gApi.loadFailed = true;
        gApi.error = "LoadLibrary failed err=" + std::to_string(gle);
        err = gApi.error;
        dbgLog("dll load FAILED: %s (%s)", gApi.error.c_str(), narrow(kName).c_str());
        return false;
    }

    gApi.module = m;
    gApi.path = narrow(used.c_str());
    gApi.version = dllVersionString(used);
    gApi.createContext = (PfnFfxCreateContext)GetProcAddress(m, "ffxCreateContext");
    gApi.destroyContext = (PfnFfxDestroyContext)GetProcAddress(m, "ffxDestroyContext");
    gApi.configure = (PfnFfxConfigure)GetProcAddress(m, "ffxConfigure");
    gApi.query = (PfnFfxQuery)GetProcAddress(m, "ffxQuery");
    gApi.dispatch = (PfnFfxDispatch)GetProcAddress(m, "ffxDispatch");
    if (!gApi.createContext || !gApi.destroyContext || !gApi.configure
        || !gApi.query || !gApi.dispatch) {
        gApi.loadFailed = true;
        gApi.error = "ffx-api exports missing (create/destroy/configure/query/dispatch)";
        err = gApi.error;
        dbgLog("dll loaded but %s at %s", gApi.error.c_str(), gApi.path.c_str());
        return false;
    }

    dbgLog("dll loaded: %s version=%s (ffx-api create/destroy/configure/query/dispatch ok)",
        gApi.path.c_str(), gApi.version.c_str());
    return true;
}

const char* returnCodeText(uint32_t rc) {
    switch (rc) {
        case FFX_API_RETURN_OK: return "OK";
        case FFX_API_RETURN_ERROR: return "ERROR";
        case FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE: return "unknown descType";
        case FFX_API_RETURN_ERROR_RUNTIME_ERROR: return "runtime error";
        case FFX_API_RETURN_NO_PROVIDER: return "no provider";
        case FFX_API_RETURN_ERROR_MEMORY: return "out of memory";
        case FFX_API_RETURN_ERROR_PARAMETER: return "invalid parameter";
        case FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE: return "provider does not support desc";
        default: return "unknown";
    }
}

// 把 D3D12 调试层 / DXGI 调试层里堆积的消息打出来。provider 返回 "runtime error"
// 时真正的原因几乎总在这里（否则只能看到一句 runtime error）。
void dumpDebugMessages(const char* tag) {
    DeviceContext& dc = deviceContextForJni();
    if (dc.infoQueue) {
        const UINT64 n = dc.infoQueue->GetNumStoredMessages();
        for (UINT64 i = 0; i < n && i < 20; ++i) {
            SIZE_T len = 0;
            if (FAILED(dc.infoQueue->GetMessage((UINT)i, nullptr, &len))) continue;
            std::vector<char> buf(len > 0 ? (size_t)len : 1);
            D3D12_MESSAGE* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
            if (SUCCEEDED(dc.infoQueue->GetMessage((UINT)i, msg, &len))) {
                const char* sev = "?";
                switch (msg->Severity) {
                    case D3D12_MESSAGE_SEVERITY_CORRUPTION: sev = "CORRUPTION"; break;
                    case D3D12_MESSAGE_SEVERITY_ERROR: sev = "ERROR"; break;
                    case D3D12_MESSAGE_SEVERITY_WARNING: sev = "WARNING"; break;
                    case D3D12_MESSAGE_SEVERITY_INFO: sev = "INFO"; break;
                    default: break;
                }
                dbgLog("D3D12[%s][%s] %s", tag, sev,
                    msg->pDescription ? msg->pDescription : "");
            }
        }
        dc.infoQueue->ClearStoredMessages();
        if (n == 0) dbgLog("D3D12[%s] no stored messages", tag);
    }

    // DXGI 调试层（DXGIGetDebugInterface1 动态解析，避免链接期依赖 dxgidebug.lib）
    typedef HRESULT(WINAPI* PfnDXGIGetDebugInterface1)(UINT, REFIID, void**);
    static PfnDXGIGetDebugInterface1 sGetDebug = []() -> PfnDXGIGetDebugInterface1 {
        HMODULE m = LoadLibraryW(L"dxgidebug.dll");
        return m ? (PfnDXGIGetDebugInterface1)GetProcAddress(m, "DXGIGetDebugInterface1") : nullptr;
    }();
    if (!sGetDebug) { dbgLog("DXGI[%s] dxgidebug unavailable", tag); return; }
    IDXGIInfoQueue* giq = nullptr;
    if (FAILED(sGetDebug(0, __uuidof(IDXGIInfoQueue), (void**)&giq)) || !giq) {
        dbgLog("DXGI[%s] no info queue", tag);
        return;
    }
    const UINT64 n = giq->GetNumStoredMessages(DXGI_DEBUG_ALL);
    for (UINT64 i = 0; i < n && i < 20; ++i) {
        SIZE_T len = 0;
        if (FAILED(giq->GetMessage(DXGI_DEBUG_ALL, (UINT)i, nullptr, &len))) continue;
        std::vector<char> buf(len > 0 ? (size_t)len : 1);
        DXGI_INFO_QUEUE_MESSAGE* msg = reinterpret_cast<DXGI_INFO_QUEUE_MESSAGE*>(buf.data());
        if (SUCCEEDED(giq->GetMessage(DXGI_DEBUG_ALL, (UINT)i, msg, &len))) {
            dbgLog("DXGI[%s] %s", tag, msg->pDescription ? msg->pDescription : "");
        }
    }
    giq->ClearStoredMessages(DXGI_DEBUG_ALL);
    giq->Release();
    if (n == 0) dbgLog("DXGI[%s] no stored messages", tag);
}

// provider 自己的诊断消息（ffxConfigureDescGlobalDebug 注册）——失败原因只有这里能看到。
void ffxMessageCallback(uint32_t type, const wchar_t* message) {
    const char* sev = (type == FFX_API_MESSAGE_TYPE_ERROR) ? "error" : "warn";
    dbgLog("provider %s: %s", sev, narrow(message).c_str());
}

// 把 provider 的消息接进日志（按 effect id 全局配置）。
void hookProviderMessages(uint64_t effectId, const char* label) {
    if (!gApi.configure) return;
    ffxConfigureDescGlobalDebug dbg{};
    dbg.header.type = FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG;
    dbg.header.pNext = nullptr;
    dbg.effectId = effectId;
    dbg.fpMessage = &ffxMessageCallback;
    dbg.debugLevel = FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE;
    const uint32_t rc = gApi.configure(nullptr, &dbg.header);
    dbgLog("GlobalDebug hook[%s] -> %s (%u)", label, returnCodeText(rc), rc);
}

// 列出某 create desc 类型在本设备上可用的 provider 版本。
void logAvailableVersions(uint64_t createDescType, const char* label) {
    if (!gApi.query) return;
    ID3D12Device* device = deviceContextForJni().device.Get();
    ffxQueryDescGetVersions q{};
    q.header.type = FFX_API_QUERY_DESC_TYPE_GET_VERSIONS;
    q.header.pNext = nullptr;
    q.createDescType = createDescType;
    q.device = device;
    uint64_t count = 0;
    q.outputCount = &count;
    uint32_t rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        dbgLog("versions[%s]: query failed: %s (%u)", label, returnCodeText(rc), rc);
        return;
    }
    if (count == 0) {
        dbgLog("versions[%s]: 0 provider(s) available for descType=0x%llx",
            label, (unsigned long long)createDescType);
        return;
    }
    if (count > 8) count = 8;
    uint64_t ids[8] = {};
    const char* names[8] = {};
    uint64_t cap = count;
    q.outputCount = &cap;
    q.versionIds = ids;
    q.versionNames = names;
    rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        dbgLog("versions[%s]: count=%llu but list query failed: %s (%u)", label,
            (unsigned long long)count, returnCodeText(rc), rc);
        return;
    }
    std::string line;
    for (uint64_t i = 0; i < cap; ++i) {
        char b[96];
        std::snprintf(b, sizeof(b), "%s[id=0x%llx]", names[i] ? names[i] : "(null)",
            (unsigned long long)ids[i]);
        if (!line.empty()) line += ", ";
        line += b;
    }
    dbgLog("versions[%s]: %llu provider(s): %s", label, (unsigned long long)cap, line.c_str());
}

// ---------------------------------------------------------------------------
// çŠ¶æ€
// ---------------------------------------------------------------------------

// 配置开关（Java Dx12Config.amd_fg 或环境变量）。
std::atomic<bool> gConfiguredOn{false};

// 完整就绪：swapchain 已包装 + context 已建。
std::atomic<bool> gActive{false};

bool gInitFailed = false;          // 初始化失败后不再重试（只记一次日志）
std::string gInitError;
// 包装 swapchain 时是否链上版本 desc（FSR 4.x 要求；探针可覆盖以做 A/B）。
bool gWrapUseVersionDesc = true;

ffxContext gScContext = nullptr;   // FrameInterpolationSwapChain context
ffxContext gFgContext = nullptr;   // FrameGeneration context
IDXGISwapChain4* gWrappedSc = nullptr;
// true 表示当前 swapchain 是 FFX 自己创建的（ForHwnd 路径），不是包装来的。
bool gOwnsSwapchain = false;

// create desc 必须长于 context（Hazard 3）：堆分配，destroy 时 delete。
struct FgDescs {
    ffxCreateContextDescFrameGenerationSwapChainWrapDX12 wrap{};
    ffxCreateContextDescFrameGenerationSwapChainForHwndDX12 forHwnd{};
    ffxCreateContextDescFrameGenerationSwapChainVersionDX12 scVersion{};
    ffxCreateBackendDX12Desc backendWrap{};
    ffxCreateContextDescFrameGeneration create{};
    ffxCreateBackendDX12Desc backend{};
    ffxCreateContextDescFrameGenerationVersion version{};
    IDXGISwapChain4* original = nullptr;
    IDXGISwapChain4* inout = nullptr;
};
FgDescs* gDescs = nullptr;
// 探针/实验用：包装时是否额外链一个 backend desc（部分 ffx-api 版本要求）。
bool gWrapWithBackendDesc = false;

FgDescs* ensureDescs() {
    if (!gDescs) gDescs = new (std::nothrow) FgDescs();
    return gDescs;
}

UINT gDisplayW = 0, gDisplayH = 0;
UINT gMaxRenderW = 0, gMaxRenderH = 0;
uint32_t gCreateFlags = 0;

// HDR10/PQ FG 状态。
//   gHdrActive     FI swapchain 是 R10G10B10A2 + PQ/P2020（context/dispatch/callback 读取）
//   gHdrMaxNits    FFX dispatch 的 minMaxLuminance[1]（PQ -> 线性光时的峰值）
//   gHdrSwapchainRejected  FI swapchain 拒绝了 PQ 色彩空间 → 本进程不再尝试 HDR FG
// 由 amdFgCreateSwapchainForHwnd / amdFgEnsureContext 从 Dx12Surface::hdr 设置。
std::atomic<bool> gHdrActive{false};
float gHdrMaxNits = 1000.0f;
std::atomic<bool> gHdrSwapchainRejected{false};
// 当前 FG context 的 backbuffer 格式（SDR/HDR context 不能复用）。
uint32_t gFgBackBufferFormat = 0;

// æ¯å¸§
UINT64 gFrameId = 0;             // ä¸¥æ ¼ +1
UINT64 gLastConfiguredId = 0;
UINT64 gRendered = 0;            // 本进程渲染帧（= Present 调用）
UINT64 gGenerated = 0;           // FG æ’å€¼å¸§ dispatch æˆåŠŸæ¬¡æ•°
UINT64 gPrepareOk = 0;
UINT64 gPrepareFail = 0;
// CPU timing instrumentation for the RR+FG interaction investigation (2026-12-09
// late): time spent in amdFgPrepare (render thread) and in presentCallback (present
// thread), plus the present-callback wall interval. The RR+FG pair costs ~31% while
// each stage alone is free; these counters say whether the render thread is being
// serialised by the FG present path instead of guessing.
UINT64 gPrepCpuUs = 0, gPrepTimed = 0;
GpuTimer gFgPrepGpu;   // GPU ms of the FFX PrepareV2 dispatch (round 3 instrumentation)
UINT64 gCbCpuUs = 0, gCbTimed = 0;
double gCbIntervalMsSum = 0.0;
UINT64 gCbIntervalN = 0;
LARGE_INTEGER gLastCbQpc{};
UINT64 gConfigureOk = 0;
bool gResetPending = true;
// 本帧是否真的在插值（FG 已喂过深度/MV 且 configure 成功）。
std::atomic<bool> gInterpolating{false};
bool gInterpolationDisabledLogged = false;
std::string gLastSkipReason;
double gFrameTimeMs = 16.6f;
LARGE_INTEGER gLastPrepareQpc{};
double gQpcFreq = 0.0;

// RAII CPU timer used by the two FG entry points (see the counters above).
namespace {
struct ScopedCpuTimer {
    LARGE_INTEGER t0{};
    UINT64* acc;
    UINT64* count;
    ScopedCpuTimer(UINT64* a, UINT64* c) : acc(a), count(c) {
        QueryPerformanceCounter(&t0);
    }
    ~ScopedCpuTimer() {
        if (!acc || !count || gQpcFreq <= 0.0) return;
        LARGE_INTEGER t1{};
        QueryPerformanceCounter(&t1);
        *acc += (UINT64)((double)(t1.QuadPart - t0.QuadPart) * 1e6 / gQpcFreq);
        ++*count;
    }
};
}  // namespace

// ç»Ÿè®¡çª—å£
LARGE_INTEGER gStatsStartQpc{};
UINT64 gStatsRendered = 0;
UINT64 gStatsGenerated = 0;

// ---- 诊断计数（H1/H2/H4 证据）---------------------------------------------
UINT64 gJitterZeroed = 0;        // jitterOffset 被强制为 0 的帧数（mode=1）
UINT64 gDepthMetaLogged = 0;     // depth-meta 行已输出次数
// 跨阶段重置不一致：FG 的运动重置决策 != 同一帧 FSR4 超分的决策。
UINT64 gResetDesyncFsr4 = 0;
UINT64 gResetDesyncLastFrame = 0;
// 帧生成自身上下文里的 reset 来源（trace 每帧记录）。
bool gLastPrepResetMotion = false;
bool gLastPrepResetPending = false;
bool gLastFsr4MotionReset = false;
// 渲染侧（RT 降噪器 / 超分）最近一次丢弃历史是第几帧 —— 用来量化"重置后重收敛
// 期"里插值帧的噪声（H3 的 reconvergence-ramp 假设）。
UINT64 gLastRenderResetFrame = 0;
long long gLastDenoiseResetCount = 0;
// reset hold：渲染侧丢弃历史后，FG 继续 reset K-1 帧（DX12_FG_RESET_HOLD，默认 0）
UINT64 gResetHoldRemaining = 0;
UINT64 gResetHoldTriggers = 0;
// 运动闸门计数（DX12_FG_INTERP_GATE_PX）
UINT64 gInterpGatedFrames = 0;
bool gInterpGatedLast = false;
int fgResetHoldFrames();
// 每帧唯一一份 reset 决策（prepare 与插值 dispatch 必须一致）。环形表项按
// frameID 匹配，因此 present 队列线程读到的永远是"该帧算出来的那个值"。
// 表项打包成 atomic<UINT64>（frame<<1 | reset），避免跨线程读写竞争。
constexpr int kResetRingCount = 8;
std::atomic<UINT64> gResetRing[kResetRingCount]{};

void fgStoreResetDecision(UINT64 frame, bool reset) {
    gResetRing[frame % kResetRingCount].store((frame << 1) | (reset ? 1ull : 0ull),
        std::memory_order_release);
}

bool fgLookupResetDecision(UINT64 frame, bool& out) {
    const UINT64 v = gResetRing[frame % kResetRingCount].load(std::memory_order_acquire);
    if ((v >> 1) != frame) return false;
    out = (v & 1ull) != 0;
    return true;
}

// DX12_FG_RESET_HOLD=K：渲染侧（降噪器/超分）丢弃历史的那个 frame 之后，再让 FG
// 继续 reset K-1 帧。默认 0 = 关闭（与既有行为一致）。
// 动机：降噪器 reset 会重启累积，随后 2..8 帧是重收敛期，阴影信号最噪；FG 在
// reset 帧之后立刻恢复插值，正好把这段噪声插进生成帧。把 reset 窗口撑过重收敛期
// 可以消除"重置后阴影闪烁"。代价是极端运动时多重复几帧（可见卡顿变小）。
int fgResetHoldFrames() {
    static const int sK = (int)envFloat(L"DX12_FG_RESET_HOLD", 0.0f);
    if (sK <= 0) return 0;
    return sK > 8 ? 8 : sK;
}

// 每帧唯一的 reset 决策。prepare 与 frameGenCallback 都走这里，因此两处永远
// 一致（以前是各自调一次 ngxDlssMotionTakeReset，靠"同帧缓存"偶然一致）。
// 默认路径（no env）与既有行为相同：reset = gResetPending || 运动重置。
bool fgResetDecisionForFrame(UINT64 frame) {
    bool cached = false;
    if (fgLookupResetDecision(frame, cached)) return cached;

    const bool motionReset = dx12mc::ngxDlssMotionTakeReset(NGX_MOTION_STAGE_FRAMEGEN);
    // 只读查询：FSR4 已在同一帧更早的时候问过（缓存值），因此这里拿到的是它
    // 当帧真实的决策，不会重复推进状态机。
    const bool fsr4Reset =
        dx12mc::ngxDlssMotionStageResetThisFrame(NGX_MOTION_STAGE_UPSCALER);

    bool hold = false;
    if (gResetHoldRemaining > 0) {
        hold = true;
        --gResetHoldRemaining;
    }

    bool reset = gResetPending || motionReset || hold;
    if (fgResetCouplingOn() && fsr4Reset) reset = true;   // 默认关闭

    if ((motionReset || fsr4Reset) && fgResetHoldFrames() > 0) {
        ++gResetHoldTriggers;
        gResetHoldRemaining = (UINT64)fgResetHoldFrames() - 1;
    }

    if (motionReset || fsr4Reset) gLastRenderResetFrame = frame;

    gLastPrepResetMotion = motionReset;
    gLastPrepResetPending = gResetPending;
    gLastFsr4MotionReset = fsr4Reset;

    if (fsr4Reset != motionReset) {
        ++gResetDesyncFsr4;
        gResetDesyncLastFrame = frame;
        if (gResetDesyncFsr4 <= 5 || (gResetDesyncFsr4 % 50) == 0) {
            dbgLog("RESET-DESYNC #%llu frameID=%llu: fsr4MotionReset=%d fgMotionReset=%d "
                   "(coupled=%d hold=%d) -> FG %s interpolate across the renderer's "
                   "history drop",
                (unsigned long long)gResetDesyncFsr4, (unsigned long long)frame,
                (int)fsr4Reset, (int)motionReset, (int)fgResetCouplingOn(), fgResetHoldFrames(),
                reset ? "will not" : "will");
        }
    }

    fgStoreResetDecision(frame, reset);
    return reset;
}

// HUD uiResource
uintptr_t gHudTex = 0;   // ID3D12Resource*（HUD 颜色纹理本体，不是 Dx12Object 句柄）
UINT gHudW = 0, gHudH = 0;
uintptr_t gRegisteredHudTex = 0;
bool gUiModeWarned = false;

// 探针模式下的固定输入（不依赖 ngx 捕获）
struct ProbeInputs {
    ID3D12Resource* depth = nullptr;
    ID3D12Resource* mv = nullptr;
    UINT renderW = 0;
    UINT renderH = 0;
    float jitterX = 0.0f;
    float jitterY = 0.0f;
};
ProbeInputs gProbeInputs;

std::mutex gMtx;

// ---------------------------------------------------------------------------
// HUD / UI 合成
//
// 契约（vendored ffx_framegeneration.h + AMD frame-interpolation 文档）：
//
//  1. ffxCallbackDescFrameGenerationPresent 对**每个上屏帧**调用一次（真实帧和
//     插值帧都算），不是每个渲染帧。字段含义：
//        currentBackBuffer     本帧图像（真实帧=游戏 backbuffer，插值帧=FI 输出）
//        outputSwapChainBuffer **即将上屏**的缓冲
//     参考实现（fsrapirendermodule.cpp UiCompositionCallback）明确写着
//     "Use pDxCmdList to copy pBbResource and render UI into the
//      outputSwapChainBuffer" —— swapchain 不会替我们拷贝。之前 callback 路径
//     "世界消失只剩 HUD" 就是漏了这一步：outputSwapChainBuffer 里是空/陈旧内容。
//     状态处理也与参考实现一致：两个资源都从 desc 里声明的 state 出发，
//     结束时**恢复成声明的 state**（不要自己猜 PRESENT）。
//
//  2. ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 属于
//     FRAMEGENERATIONSWAPCHAIN effect，必须 configure 在 **swapchain context**
//     上；链进 ffxConfigureDescFrameGeneration 的 pNext 会被 FG context 静默忽略
//     —— 这就是 ui 路径"HUD 从来没出现"的原因。
// ---------------------------------------------------------------------------

enum HudRoute {
    kHudRouteBlit = 0,      // 旧行为：插值之前由 blit 合成
    kHudRouteCallback = 1,  // FG presentCallback 里合成（默认）
    kHudRouteUi = 2,        // 注册成 swapchain 的 uiResource，由 FFX 合成
};

const char* hudRouteNameOf(int r) {
    if (r == kHudRouteCallback) return "callback";
    if (r == kHudRouteUi) return "ui";
    return "blit";
}

// DX12_FG_HUD 只解析一次；默认 callback（修好之后的正解），off 保留旧行为做对照。
// HDR10：ui 路径把 SDR HUD 资源交给 FFX 直接合成，FFX 的 UI pass 没有 SDR->PQ
// 转换（ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 只接受
// 资源的 premul/双缓冲标志），会把 HUD 写成"PQ 空间里的 SDR 值"→ 明显偏暗。
// 因此 HDR 下强制走 callback 路径（callback 用 psoHdrHud 做 PQ 转换）。
int hudRoute() {
    static const int sRoute = []() {
        wchar_t b[32] = {};
        const DWORD n = GetEnvironmentVariableW(L"DX12_FG_HUD", b, 32);
        const std::string v = (n > 0 && n < 32) ? narrow(b) : std::string();
        int r = kHudRouteCallback;
        if (v == "ui") r = kHudRouteUi;
        else if (v == "off" || v == "0" || v == "blit") r = kHudRouteBlit;
        else if (v == "callback") r = kHudRouteCallback;
        return r;
    }();
    if (sRoute == kHudRouteUi && gHdrActive.load()) {
        static bool sLoggedHdrUi = false;
        if (!sLoggedHdrUi) {
            sLoggedHdrUi = true;
            dbgLog("HDR10: HUD route 'ui' -> 'callback' (FFX UI composition has no "
                   "SDR->PQ conversion; callback path composites PQ correctly)");
        }
        return kHudRouteCallback;
    }
    return sRoute;
}

// UI 合成 flags：预乘 alpha（我们的 GUI 混合就是预乘的）+ 内部双缓冲
// （HUD 纹理每帧被重写，FG 可能在下一帧才读它）。
uint32_t uiCompositionFlags() {
    uint32_t f = FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_USE_PREMUL_ALPHA
        | FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_ENABLE_INTERNAL_UI_DOUBLE_BUFFERING;
    if (envFlagOn(L"DX12_FG_UI_NO_DOUBLE_BUFFER")) {
        f &= ~FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_ENABLE_INTERNAL_UI_DOUBLE_BUFFERING;
    }
    if (envFlagOn(L"DX12_FG_UI_STRAIGHT_ALPHA")) {
        f &= ~FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_USE_PREMUL_ALPHA;
    }
    return f;
}

// ---------------------------------------------------------------------------
// ui 路径：在 **swapchain context** 上注册 HUD（每帧调用，与 AMD 参考实现一致）
// ---------------------------------------------------------------------------
bool gUiArmed = false;
bool gUiRegisterFailed = false;
UINT64 gUiRegisterOk = 0;

bool registerUiResource(std::string& err) {
    if (!gScContext || !gApi.configure) { err = "swapchain context not ready"; return false; }
    if (gHudTex == 0) { err = "no HUD texture"; return false; }
    ID3D12Resource* hud = reinterpret_cast<ID3D12Resource*>(gHudTex);
    if (!hud) { err = "HUD handle null"; return false; }
    const D3D12_RESOURCE_DESC hd = hud->GetDesc();

    // uiResource 必须与呈现分辨率/swapchain 格式一致，否则合成采样错位。
    if (hd.Width != gDisplayW || hd.Height != gDisplayH) {
        char b[160];
        std::snprintf(b, sizeof(b), "uiResource size %ux%u != display %ux%u",
            (unsigned)hd.Width, (unsigned)hd.Height, gDisplayW, gDisplayH);
        err = b;
        return false;
    }

    ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 ui{};
    ui.header.type = FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_REGISTERUIRESOURCE_DX12;
    ui.header.pNext = nullptr;
    // HUD 在游戏队列里以 COMMON 状态交给 FFX（GUI pass 结束后引擎回切 COMMON）。
    ui.uiResource = ffxApiGetResourceDX12(hud, FFX_API_RESOURCE_STATE_COMMON, 0);
    ui.flags = uiCompositionFlags();
    const uint32_t rc = gApi.configure(&gScContext, &ui.header);
    if (rc != FFX_API_RETURN_OK) {
        err = std::string("configure(swapchain, RegisterUiResource) -> ") + returnCodeText(rc);
        return false;
    }
    const UINT64 n = ++gUiRegisterOk;
    if (n <= 2 || (n % 600) == 0) {
        dbgLog("uiResource registered on SWAPCHAIN ctx #%llu: tex=%p %ux%u fmt=%d "
               "display=%ux%u flags=0x%x",
            (unsigned long long)n, (void*)hud, (unsigned)hd.Width, (unsigned)hd.Height,
            (int)hd.Format, gDisplayW, gDisplayH, (unsigned)ui.flags);
    }
    return true;
}


// ---------------------------------------------------------------------------
// HUD 合成（present callback）
// ---------------------------------------------------------------------------
// FFX 对**每个上屏帧**（真实帧 + 插值帧）调用一次本回调，给出一条在 Present 之前
// 执行的命令列表、本帧图像（currentBackBuffer）和即将上屏的缓冲
// （outputSwapChainBuffer）。swapchain 不负责拷贝，所以这里必须：
//   1) CopyResource(currentBackBuffer -> outputSwapChainBuffer)；
//   2) 以预乘 alpha 把 HUD 画到这个输出缓冲上；
//   3) 把两个资源恢复成 desc 里声明的 state。
// 复用 blit 的全屏四边形管线（rootSig + psoHud = ONE/INV_SRC_ALPHA），描述符用本
// 模块自己的 SHADER_VISIBLE 堆（不碰引擎每帧 ring，避免竞态）。
// HUD 源是每帧在游戏队列上写好的私有影子环（见 amdFgHudShadowCopy）。
// ---------------------------------------------------------------------------

constexpr UINT kHudShadowCount = 4;   // 影子环槽数（与 in-flight 帧数匹配）
constexpr UINT kFgRtvCount = 8;       // RTV 环：避免覆写仍被在飞命令列表引用的描述符

ComPtr<ID3D12DescriptorHeap> gHudSrvHeap;       // SHADER_VISIBLE，kHudShadowCount 个 SRV
ComPtr<ID3D12Resource> gHudShadow[kHudShadowCount];
UINT gHudShadowW = 0, gHudShadowH = 0;
DXGI_FORMAT gHudShadowFmt = DXGI_FORMAT_UNKNOWN;
UINT gHudShadowNext = 0;       // 下一个写入槽
UINT gHudShadowLast = 0;       // 最近写入槽（callback 采样它）
UINT64 gHudShadowCopies = 0;   // 已完成影子拷贝次数（>0 表示有可用影子）
bool gHudShadowFailed = false;
std::string gHudShadowError;
bool gHudShadowLogged = false;

ComPtr<ID3D12DescriptorHeap> gFgRtvHeap;
UINT gFgRtvInc = 0;
UINT gFgRtvNext = 0;

// 统计（dll-diag.log / 5s stats 行）
UINT64 gHudPresentComposites = 0;   // 成功合成（拷贝+画 HUD）的上屏帧数
UINT64 gHudPresentFails = 0;
UINT64 gCbCalls = 0, gCbRendered = 0, gCbGenerated = 0;
UINT64 gCbCopies = 0, gCbDraws = 0, gCbSameBuffer = 0;
bool gCbArmed = false;   // 已经至少成功合成过一次 -> blit 停止画 HUD
bool gCbFailed = false;  // 永久回落到 blit
bool gPresentResFailed = false;

D3D12_RESOURCE_STATES toD3D12State(uint32_t s) {
    switch (s) {
        case FFX_API_RESOURCE_STATE_COMMON: return D3D12_RESOURCE_STATE_COMMON;
        case FFX_API_RESOURCE_STATE_UNORDERED_ACCESS: return D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        case FFX_API_RESOURCE_STATE_COMPUTE_READ: return D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        case FFX_API_RESOURCE_STATE_PIXEL_READ: return D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        case FFX_API_RESOURCE_STATE_PIXEL_COMPUTE_READ:
            return D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        case FFX_API_RESOURCE_STATE_COPY_SRC: return D3D12_RESOURCE_STATE_COPY_SOURCE;
        case FFX_API_RESOURCE_STATE_COPY_DEST: return D3D12_RESOURCE_STATE_COPY_DEST;
        case FFX_API_RESOURCE_STATE_GENERIC_READ: return D3D12_RESOURCE_STATE_GENERIC_READ;
        case FFX_API_RESOURCE_STATE_INDIRECT_ARGUMENT: return D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
        case FFX_API_RESOURCE_STATE_PRESENT: return D3D12_RESOURCE_STATE_PRESENT;
        case FFX_API_RESOURCE_STATE_RENDER_TARGET: return D3D12_RESOURCE_STATE_RENDER_TARGET;
        case FFX_API_RESOURCE_STATE_DEPTH_ATTACHMENT: return D3D12_RESOURCE_STATE_DEPTH_WRITE;
        default: return D3D12_RESOURCE_STATE_COMMON;
    }
}

bool ensurePresentResources(std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) { err = "no device"; return false; }
    if (!gFgRtvHeap) {
        D3D12_DESCRIPTOR_HEAP_DESC d{};
        d.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
        d.NumDescriptors = kFgRtvCount;
        if (FAILED(dc.device->CreateDescriptorHeap(&d, IID_PPV_ARGS(&gFgRtvHeap)))) {
            err = "rtv heap create failed"; return false;
        }
        gFgRtvInc = dc.device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    }
    if (!gHudSrvHeap) {
        D3D12_DESCRIPTOR_HEAP_DESC d{};
        d.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        d.NumDescriptors = kHudShadowCount;
        d.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        if (FAILED(dc.device->CreateDescriptorHeap(&d, IID_PPV_ARGS(&gHudSrvHeap)))) {
            err = "srv heap create failed"; return false;
        }
    }
    return true;
}

// (Re)create the private HUD shadow ring at the current HUD size/format.
bool ensureHudShadow(std::string& err) {
    if (gHudShadowFailed) { err = gHudShadowError; return false; }
    ID3D12Resource* hud = reinterpret_cast<ID3D12Resource*>(gHudTex);
    if (!hud) { err = "no HUD texture"; return false; }
    const D3D12_RESOURCE_DESC hd = hud->GetDesc();
    if (hd.Width == 0 || hd.Height == 0) { err = "HUD desc has zero size"; return false; }
    const DXGI_FORMAT wantFmt = (hd.Format == DXGI_FORMAT_UNKNOWN)
        ? DXGI_FORMAT_R8G8B8A8_UNORM : hd.Format;
    if (gHudShadow[0] && gHudShadowW == (UINT)hd.Width && gHudShadowH == (UINT)hd.Height
        && gHudShadowFmt == wantFmt) {
        return true;
    }
    std::string resErr;
    if (!ensurePresentResources(resErr)) { err = resErr; return false; }
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) { err = "no device"; return false; }

    // 尺寸变化：旧环可能仍被在飞的 present 引用 -> 等 GPU 空闲后再释放。
    bool any = false;
    for (UINT i = 0; i < kHudShadowCount; ++i) if (gHudShadow[i]) any = true;
    if (any) {
        std::string werr;
        deviceWaitIdle(werr);
        for (UINT i = 0; i < kHudShadowCount; ++i) gHudShadow[i].Reset();
        gHudShadowCopies = 0;
    }

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    rd.Width = hd.Width;
    rd.Height = hd.Height;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.Format = wantFmt;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
    rd.Flags = D3D12_RESOURCE_FLAG_NONE;

    const UINT srvInc = dc.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    D3D12_CPU_DESCRIPTOR_HANDLE cpu0 = gHudSrvHeap->GetCPUDescriptorHandleForHeapStart();
    for (UINT i = 0; i < kHudShadowCount; ++i) {
        const HRESULT hr = dc.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
            D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&gHudShadow[i]));
        if (FAILED(hr)) {
            char b[96];
            std::snprintf(b, sizeof(b), "HUD shadow create failed hr=0x%08x", (unsigned)hr);
            err = b;
            gHudShadowFailed = true;
            gHudShadowError = err;
            return false;
        }
        D3D12_CPU_DESCRIPTOR_HANDLE cpu = cpu0;
        cpu.ptr += (SIZE_T)i * srvInc;
        D3D12_SHADER_RESOURCE_VIEW_DESC s{};
        s.Format = wantFmt;
        s.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        s.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        s.Texture2D.MipLevels = 1;
        s.Texture2D.MostDetailedMip = 0;
        dc.device->CreateShaderResourceView(gHudShadow[i].Get(), &s, cpu);
    }
    gHudShadowW = (UINT)hd.Width;
    gHudShadowH = (UINT)hd.Height;
    gHudShadowFmt = wantFmt;
    gHudShadowNext = 0;
    gHudShadowLast = 0;
    if (!gHudShadowLogged) {
        gHudShadowLogged = true;
        dbgLog("HUD shadow ring ready: %ux%u fmt=%d slots=%u (present-callback source)",
            gHudShadowW, gHudShadowH, (int)wantFmt, (unsigned)kHudShadowCount);
    }
    return true;
}

// 记录「outputSwapChainBuffer 是 swapchain 的第几个 backbuffer」——仅在看到新指针时
// 做一次 GetBuffer 比对（回答"哪个 buffer index 是活的"）。
//
// 纯诊断代码。S4 26.4 调查：它是在 presentCallback **内部**调 swapchain 的
// GetBuffer。26.4 上生成帧的 present 回调里这个调用会让 present 线程 100% CPU
// 空转（见 docs/FRAMEGEN-26.4-COLDSTART-FIX.md）；DIAG 宏把每一步的前后都写进
// dll-diag.log，冻结时最后一行就是卡住的那一步。
#define FG_DIAG(callNum, genFlag, ...) do { \
    if ((callNum) <= 8) { \
        char _fgD[1024]; \
        std::snprintf(_fgD, sizeof(_fgD), __VA_ARGS__); \
        dbgLog("DIAG cb#%llu gen=%d tid=%lu: %s", \
            (unsigned long long)(callNum), (int)(genFlag), \
            (unsigned long)GetCurrentThreadId(), _fgD); \
    } \
} while (0)



// FG 对每个上屏帧调用：拷贝本帧图像，再把 HUD 画到输出缓冲上。
ffxReturnCode_t presentCallback(ffxCallbackDescFrameGenerationPresent* p, void*) {
    if (!p) return FFX_API_RETURN_OK;

    const UINT64 call = ++gCbCalls;
    ScopedCpuTimer cbTimer(&gCbCpuUs, &gCbTimed);
    {
        // Present-callback wall interval (one presented frame, generated or rendered).
        LARGE_INTEGER now{};
        QueryPerformanceCounter(&now);
        if (gQpcFreq > 0.0 && gLastCbQpc.QuadPart > 0) {
            gCbIntervalMsSum +=
                (double)(now.QuadPart - gLastCbQpc.QuadPart) * 1000.0 / gQpcFreq;
            ++gCbIntervalN;
        }
        gLastCbQpc = now;
    }
    if (p->isGeneratedFrame) ++gCbGenerated; else ++gCbRendered;

    ID3D12GraphicsCommandList* cmd =
        reinterpret_cast<ID3D12GraphicsCommandList*>(p->commandList);
    ID3D12Resource* dst = reinterpret_cast<ID3D12Resource*>(p->outputSwapChainBuffer.resource);
    ID3D12Resource* src = reinterpret_cast<ID3D12Resource*>(p->currentBackBuffer.resource);

    if (call <= 8 || (call % 300) == 0) {
        char srcTxt[96] = "none", dstTxt[96] = "none";
        if (src) {
            const D3D12_RESOURCE_DESC d = src->GetDesc();
            std::snprintf(srcTxt, sizeof(srcTxt), "%p %llux%llu fmt=%d",
                (void*)src, (unsigned long long)d.Width, (unsigned long long)d.Height,
                (int)d.Format);
        }
        if (dst) {
            const D3D12_RESOURCE_DESC d = dst->GetDesc();
            std::snprintf(dstTxt, sizeof(dstTxt), "%p %llux%llu fmt=%d",
                (void*)dst, (unsigned long long)d.Width, (unsigned long long)d.Height,
                (int)d.Format);
        }
        dbgLog("presentCallback #%llu frameID=%llu gen=%d cmd=%p dst=[%s] state=0x%x "
               "src=[%s] state=0x%x same=%d",
            (unsigned long long)call, (unsigned long long)p->frameID,
            (int)p->isGeneratedFrame, (void*)cmd, dstTxt,
            (unsigned)p->outputSwapChainBuffer.state, srcTxt,
            (unsigned)p->currentBackBuffer.state, (int)(src == dst));
    }

    if (!cmd || !dst) {
        if (!gCbFailed) {
            gCbFailed = true;
            ++gHudPresentFails;
            dbgLog("presentCallback FAILED (cmd=%p dst=%p): HUD returns to the "
                   "pre-interpolation blit composite", (void*)cmd, (void*)dst);
        }
        return FFX_API_RETURN_OK;
    }
    // 26.4 cold-start hang (S4, 2026-12-09): the old diagnostic below called
    // gWrappedSc->GetBuffer() from inside FFX's own present callback. On a
    // GENERATED frame that call never returns (the FI swapchain's GetBuffer spins
    // on state the present path itself holds) -> the present thread burns 100% CPU
    // and the process freezes with no TDR/crash. Proven with the standalone probe
    // (strategy 5): the last log line is "GetBuffer(0) BEGIN". Removed: the buffer
    // identity it reported is diagnostic only and the FI swapchain does not allow
    // re-entering it from its callback. Never call back into the swapchain/FG
    // context between callback entry and return.
    FG_DIAG(call, (int)p->isGeneratedFrame, "FFX present callback body (no swapchain "
        "re-entry) -> barriers/copy next");

    const D3D12_RESOURCE_STATES dstState = toD3D12State(p->outputSwapChainBuffer.state);
    const D3D12_RESOURCE_STATES srcState = toD3D12State(p->currentBackBuffer.state);
    auto barrier = [&](ID3D12Resource* res, D3D12_RESOURCE_STATES from,
                       D3D12_RESOURCE_STATES to) {
        if (!res || from == to) return;
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = res;
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = from;
        b.Transition.StateAfter = to;
        cmd->ResourceBarrier(1, &b);
    };

    // ---- 1. 把本帧图像拷进 outputSwapChainBuffer（swapchain 不会替我们做）----
    bool copied = false;
    if (src && src != dst) {
        const D3D12_RESOURCE_DESC sd = src->GetDesc();
        const D3D12_RESOURCE_DESC dd = dst->GetDesc();
        if (sd.Format != dd.Format || sd.Width != dd.Width || sd.Height != dd.Height) {
            if (!gCbFailed) {
                gCbFailed = true;
                ++gCbCopies;
                dbgLog("presentCallback: frame copy impossible (src %llux%llu fmt=%d vs "
                       "dst %llux%llu fmt=%d): HUD returns to the pre-interpolation blit",
                    (unsigned long long)sd.Width, (unsigned long long)sd.Height, (int)sd.Format,
                    (unsigned long long)dd.Width, (unsigned long long)dd.Height, (int)dd.Format);
            }
            return FFX_API_RETURN_OK;
        }
        barrier(dst, dstState, D3D12_RESOURCE_STATE_COPY_DEST);
        barrier(src, srcState, D3D12_RESOURCE_STATE_COPY_SOURCE);
        cmd->CopyResource(dst, src);
        barrier(dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_RENDER_TARGET);
        barrier(src, D3D12_RESOURCE_STATE_COPY_SOURCE, srcState);
        copied = true;
        ++gCbCopies;
    } else if (src == dst) {
        ++gCbSameBuffer;
        barrier(dst, dstState, D3D12_RESOURCE_STATE_RENDER_TARGET);
    } else {
        barrier(dst, dstState, D3D12_RESOURCE_STATE_RENDER_TARGET);
    }
    FG_DIAG(call, (int)p->isGeneratedFrame, "barriers+copy recorded (copied=%d same=%d)",
        (int)copied, (int)(src == dst));

    // ---- 2. 预乘 alpha HUD 覆盖（源 = 游戏队列写好的影子纹理）+ 测试图案 ----
    // 资源在这里**不创建**（创建发生在渲染线程的 amdFgHudShadowCopy 里），
    // 避免 present 线程和渲染线程同时建堆/建纹理。
    bool drew = false;
    D3D12_CPU_DESCRIPTOR_HANDLE rtv{};
    {
        std::string err;
        if (!gFgRtvHeap || !gHudSrvHeap) {
            if (!gPresentResFailed) {
                gPresentResFailed = true;
                dbgLog("presentCallback: present resources missing — drawing only the "
                       "frame copy, HUD falls back to the blit composite");
            }
        } else if (gHudShadowCopies > 0 && gHudShadow[gHudShadowLast]) {
            initBlitPipeline(err);
            const BlitPipeline* bp = getBlitPipeline();
            // HDR10：回调里的 HUD 覆盖必须用 PQ 变体（源是 SDR 预乘 alpha 影子，
            // 目标是 10-bit PQ 背缓冲）；SDR 保持原来的 psoHud。
            const bool hdrCb = gHdrActive.load();
            ID3D12PipelineState* hudPso = hdrCb
                ? (bp ? bp->psoHdrHud.Get() : nullptr)
                : (bp ? bp->psoHud.Get() : nullptr);
            if (bp && bp->rootSig && hudPso && bp->vbView.BufferLocation
                && bp->ibView.BufferLocation) {
                const D3D12_RESOURCE_DESC dd = dst->GetDesc();
                const UINT rtvSlot = gFgRtvNext % kFgRtvCount;
                gFgRtvNext = (rtvSlot + 1) % kFgRtvCount;
                rtv = gFgRtvHeap->GetCPUDescriptorHandleForHeapStart();
                rtv.ptr += (SIZE_T)rtvSlot * gFgRtvInc;
                deviceContextForJni().device->CreateRenderTargetView(dst, nullptr, rtv);
                FG_DIAG(call, (int)p->isGeneratedFrame, "RTV created for dst (slot=%u, hdr=%d)",
                    rtvSlot, (int)hdrCb);

                D3D12_VIEWPORT vp{0.0f, 0.0f, (FLOAT)dd.Width, (FLOAT)dd.Height, 0.0f, 1.0f};
                D3D12_RECT rc{0, 0, (LONG)dd.Width, (LONG)dd.Height};
                cmd->RSSetViewports(1, &vp);
                cmd->RSSetScissorRects(1, &rc);
                cmd->OMSetRenderTargets(1, &rtv, FALSE, nullptr);
                ID3D12DescriptorHeap* heaps[] = { gHudSrvHeap.Get() };
                cmd->SetDescriptorHeaps(1, heaps);
                cmd->SetGraphicsRootSignature(bp->rootSig.Get());
                cmd->SetPipelineState(hudPso);
                float consts[4] = {0.0f, 0.0f, 0.0f, 0.0f};
                cmd->SetGraphicsRoot32BitConstants(1, 4, consts, 0);
                if (hdrCb) setBlitHdrParams(cmd);
                const UINT srvInc = deviceContextForJni().device->GetDescriptorHandleIncrementSize(
                    D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                D3D12_GPU_DESCRIPTOR_HANDLE srvGpu =
                    gHudSrvHeap->GetGPUDescriptorHandleForHeapStart();
                srvGpu.ptr += (SIZE_T)(gHudShadowLast % kHudShadowCount) * srvInc;
                cmd->SetGraphicsRootDescriptorTable(0, srvGpu);
                cmd->IASetVertexBuffers(0, 1, &bp->vbView);
                cmd->IASetIndexBuffer(&bp->ibView);
                cmd->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                cmd->DrawIndexedInstanced(6, 1, 0, 0, 0);
                drew = true;
                ++gCbDraws;
                ++gHudPresentComposites;
                FG_DIAG(call, (int)p->isGeneratedFrame, "HUD draw recorded (slot=%u)", gHudShadowLast);
            } else if (!gPresentResFailed) {
                gPresentResFailed = true;
                dbgLog("presentCallback: blit pipeline unavailable (%s) — drawing only the "
                       "frame copy, HUD falls back to the blit composite", err.c_str());
            }
        }
    }

    // ---- 3. 恢复声明的 state（与 AMD 参考实现一致，不要自己猜 PRESENT）----
    barrier(dst, D3D12_RESOURCE_STATE_RENDER_TARGET, dstState);
    FG_DIAG(call, (int)p->isGeneratedFrame, "dst state restored -> callback complete");

    // ---- 4. 首次成功合成后启用 callback 路径（blit 从此不再画 HUD）----
    // 只有"帧拷贝 + HUD 真的画出来"都成功才 arm；否则 blit 继续画 HUD。
    if (!gCbArmed && (copied || src == dst) && (drew || gHudTex == 0)) {
        gCbArmed = true;
        dbgLog("HUD present-callback route ARMED at call #%llu (frameID=%llu gen=%d, "
               "copied=%d drew=%d): every presented frame is now composed here; the blit "
               "stops drawing the HUD", (unsigned long long)call,
            (unsigned long long)p->frameID, (int)p->isGeneratedFrame,
            (int)copied, (int)drew);
    }
    if ((call % 300) == 0) {
        dbgLog("presentCallback stats: calls=%llu rendered=%llu generated=%llu copies=%llu "
               "hudDraws=%llu sameBuffer=%llu fails=%llu armed=%d shadowCopies=%llu",
            (unsigned long long)gCbCalls, (unsigned long long)gCbRendered,
            (unsigned long long)gCbGenerated, (unsigned long long)gCbCopies,
            (unsigned long long)gCbDraws, (unsigned long long)gCbSameBuffer,
            (unsigned long long)gHudPresentFails, (int)gCbArmed,
            (unsigned long long)gHudShadowCopies);
    }
    FG_DIAG(call, (int)p->isGeneratedFrame, "RETURN FFX_API_RETURN_OK");
    return FFX_API_RETURN_OK;
}
ffxReturnCode_t frameGenCallback(ffxDispatchDescFrameGeneration* params, void* /*user*/) {
    if (!params || !gFgContext) return FFX_API_RETURN_ERROR_RUNTIME_ERROR;
    if (gGenerated < 8) {
        dbgLog("DIAG frameGenCallback BEGIN tid=%lu frameID=%llu",
            (unsigned long)GetCurrentThreadId(), (unsigned long long)params->frameID);
    }

    params->numGeneratedFrames = 1;
    // HDR10：PQ 传输函数 + 峰值亮度，FFX 用它把 PQ 码转换回线性光做插值。
    // 不设这两个字段时 FFX 按 SRGB 处理 10-bit PQ 数据 → 颜色/亮度错误。
    if (gHdrActive.load()) {
        params->backbufferTransferFunction = FFX_API_BACKBUFFER_TRANSFER_FUNCTION_PQ;
        params->minMaxLuminance[0] = 0.0f;
        params->minMaxLuminance[1] = gHdrMaxNits > 0.0f ? gHdrMaxNits : 1000.0f;
    } else {
        params->backbufferTransferFunction = FFX_API_BACKBUFFER_TRANSFER_FUNCTION_SRGB;
        params->minMaxLuminance[0] = 0.0f;
        params->minMaxLuminance[1] = 1.0f;
    }
    {
        static int sLoggedTf = -1;
        const int tf = (int)params->backbufferTransferFunction;
        if (tf != sLoggedTf) {
            sLoggedTf = tf;
            dbgLog("framegenCallback: transferFunction=%s minMaxLuminance=[%.0f,%.0f] nits",
                gHdrActive.load() ? "PQ (HDR10)" : "SRGB",
                (double)params->minMaxLuminance[0], (double)params->minMaxLuminance[1]);
        }
    }
    if (params->generationRect.width == 0 || params->generationRect.height == 0) {
        params->generationRect.left = 0;
        params->generationRect.top = 0;
        params->generationRect.width = (int32_t)gDisplayW;
        params->generationRect.height = (int32_t)gDisplayH;
    }
    // 与 prepare 使用同一份每帧决策（环形表按 frameID 匹配）。表项缺失时回退到
    // 与旧实现相同的表达式，保证任何情况下都不会漏掉 gResetPending。
    bool frameReset = false;
    if (!fgLookupResetDecision(params->frameID, frameReset)) {
        frameReset = gResetPending
            || dx12mc::ngxDlssMotionTakeReset(NGX_MOTION_STAGE_FRAMEGEN);
    }
    params->reset = frameReset;

    // 插值输出纹理：由 swapchain context 提供（若库已经填好就不覆盖）。
    if (!params->outputs[0].resource && gApi.query) {
        ffxQueryDescFrameGenerationSwapChainInterpolationTextureDX12 q{};
        q.header.type = FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONTEXTURE_DX12;
        q.header.pNext = nullptr;
        q.pOutTexture = &params->outputs[0];
        const uint32_t qrc = gApi.query(&gScContext, &q.header);
        if (qrc != FFX_API_RETURN_OK || !params->outputs[0].resource) {
            static bool sLogged = false;
            if (!sLogged) {
                sLogged = true;
                dbgLog("framegenCallback: interpolation texture query failed (%s) — "
                       "dispatch without output", returnCodeText(qrc));
            }
        }
    }

    const uint32_t rc = gApi.dispatch(&gFgContext, &params->header);
    if (rc == FFX_API_RETURN_OK) {
        const UINT64 n = ++gGenerated;
        ++gStatsGenerated;
        if (n <= 3 || (n % 600) == 0) {
            dbgLog("interpolation dispatch #%llu frameID=%llu reset=%d -> OK",
                (unsigned long long)n, (unsigned long long)params->frameID,
                (int)params->reset);
        }
    } else {
        static std::string sLastErr;
        const std::string e = std::string("ffxDispatch(FRAMEGENERATION) -> ") + returnCodeText(rc);
        if (e != sLastErr) {
            sLastErr = e;
            dbgLog("interpolation dispatch FAILED: %s (frameID=%llu)", e.c_str(),
                (unsigned long long)params->frameID);
        }
    }
    gResetPending = false;
    if (gGenerated <= 8) {
        dbgLog("DIAG frameGenCallback END frameID=%llu rc=%s",
            (unsigned long long)params->frameID, returnCodeText(rc));
    }
    return rc;
}

}  // namespace

// ---------------------------------------------------------------------------
// 对外：开关
// ---------------------------------------------------------------------------

bool amdFgEnvOn() {
    static const bool sOn = envFlagOn(L"DX12_AMD_FG");
    return sOn;
}

void amdFgSetConfig(bool enabled) {
    const bool on = enabled || amdFgEnvOn();
    const bool prev = gConfiguredOn.exchange(on);
    if (prev != on) {
        dbgLog("config: amd_fg=%d (env=%d)", on ? 1 : 0, amdFgEnvOn() ? 1 : 0);
    }
    if (!on) {
        // 关闭：立刻销毁 context（若已建），回到与 flag=0 完全一致的呈现路径。
        if (gScContext || gFgContext) amdFgShutdown();
    }
}

bool amdFgConfiguredOn() { return gConfiguredOn.load(); }

// 运动闸门阈值：Java 配置 fg_interp_gate_px 推进来（设备创建时 pushAmdFgConfig），
// 环境变量 DX12_FG_INTERP_GATE_PX 若设置则覆盖。可在运行中修改。
void amdFgSetInterpGatePx(float px) {
    if (!(px >= 0.0f) || !std::isfinite(px)) return;
    if (px > 512.0f) px = 512.0f;
    const float prev = gInterpGatePxConfig.exchange(px);
    if (prev != px) {
        dbgLog("config: fg_interp_gate_px=%.1f (%s; env override %s) — above this "
               "per-frame displacement no generated frames are presented",
            (double)px, px > 0.0f ? "enabled" : "disabled",
            envFloat(L"DX12_FG_INTERP_GATE_PX", -1.0f) >= 0.0f ? "ACTIVE" : "off");
    }
}

float amdFgInterpGatePx() { return fgInterpGatePx(); }


bool amdFgIsActive() { return gActive.load(); }

bool amdFgHdrUnsupported() { return gHdrSwapchainRejected.load(); }

bool amdFgInterpolating() { return gInterpolating.load(); }

// 日志：路径只打印一次（在第一次 configure 时），便于确认当前生效的是哪条路径。
const char* amdFgHudRouteName() { return hudRouteNameOf(hudRoute()); }

bool amdFgCompositesHud() {
    if (!amdFgConfiguredOn() || !gActive.load()) return false;
    const int route = hudRoute();
    if (route == kHudRouteCallback) {
        // 只有在第一次成功合成（帧拷贝 + HUD 真的画出来）之后才让 blit 停下来：
        // 此前 blit 仍然画 HUD，任何失败都会让这里变回 false —— 保证永远不存在
        // "没人画 HUD"的帧。
        return gCbArmed && !gCbFailed && !gPresentResFailed;
    }
    if (route == kHudRouteUi) return gUiArmed && !gUiRegisterFailed;
    return false;   // blit 路径：HUD 由 blitSurfaceReal 合成（插值之前）
}

std::string amdFgStatusText() {
    if (!amdFgConfiguredOn()) return "AMD FG: 关闭（amd_fg=0）";
    if (gInitFailed) return "AMD FG: åˆå§‹åŒ–å¤±è´¥: " + gInitError;
    if (!gActive.load()) return "AMD FG: 已请求，未就绪";
    char buf[320];
    std::snprintf(buf, sizeof(buf),
        "AMD FG: %.4s å·²å°±ç»ª Â· display %ux%u Â· frameID=%llu Â· rendered=%llu generated=%llu",
        gApi.version.c_str(), gDisplayW, gDisplayH,
        (unsigned long long)gFrameId, (unsigned long long)gRendered,
        (unsigned long long)gGenerated);
    return buf;
}

// ---------------------------------------------------------------------------
// swapchain åŒ…è£…
// ---------------------------------------------------------------------------

bool amdFgWrapSwapchainImpl(Dx12Surface* s, ID3D12CommandQueue* gameQueue,
    bool useVersionDesc, std::string& err) {
    if (!s || !s->swapChain) { err = "no swapchain"; return false; }
    if (s->fgWrapped && gScContext) return true;
    if (gInitFailed) { err = gInitError; return false; }
    if (!ensureApi(err)) { gInitFailed = true; gInitError = err; return false; }
    if (!gApi.configure || !gApi.query) { err = "ffx-api incomplete"; return false; }

    FgDescs* d = ensureDescs();
    if (!d) { err = "out of memory (FgDescs)"; gInitFailed = true; gInitError = err; return false; }

    if (!d->original) {
        if (FAILED(s->swapChain->QueryInterface(IID_PPV_ARGS(&d->original)))) {
            err = "swapchain is not IDXGISwapChain4";
            gInitFailed = true;
            gInitError = err;
            dbgLog("wrap FAILED: %s", err.c_str());
            return false;
        }
    }
    d->inout = d->original;

    d->wrap.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_WRAP_DX12;
    d->wrap.header.pNext = nullptr;
    d->wrap.swapchain = &d->inout;
    d->wrap.gameQueue = gameQueue;
    if (useVersionDesc) {
        // FSR 4.x 的 swapchain provider 要求链上版本 desc（与 FG context 相同）。
        d->scVersion.header.type =
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12;
        d->scVersion.header.pNext = nullptr;
        d->scVersion.version = FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION;
        d->wrap.header.pNext = &d->scVersion.header;
    }
    if (gWrapWithBackendDesc) {
        d->backendWrap.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
        d->backendWrap.header.pNext = d->wrap.header.pNext;
        d->backendWrap.device = deviceContextForJni().device.Get();
        d->wrap.header.pNext = &d->backendWrap.header;
        dbgLog("wrap: chaining backend desc device=%p", (void*)d->backendWrap.device);
    }

    ffxContext sc = nullptr;
    const auto t0 = std::chrono::steady_clock::now();
    const uint32_t rc = gApi.createContext(&sc, &d->wrap.header, nullptr);
    const double ms = std::chrono::duration<double, std::milli>(
        std::chrono::steady_clock::now() - t0).count();
    if (rc != FFX_API_RETURN_OK || sc == nullptr) {
        err = std::string("CreateSwapChainWrap -> ") + returnCodeText(rc);
        gInitFailed = true;
        gInitError = err;
        dbgLog("wrap FAILED (versionDesc=%d): %s (%.1f ms)", (int)useVersionDesc,
            err.c_str(), ms);
        return false;
    }
    if (d->inout == d->original || d->inout == nullptr) {
        // 库没有替换 swapchain 指针 —— 说明它拒绝包装（通常会返回错误码）。
        err = "library did not return a wrapped swapchain";
        if (sc) gApi.destroyContext(&sc, nullptr);
        gInitFailed = true;
        gInitError = err;
        dbgLog("wrap FAILED: %s", err.c_str());
        return false;
    }

    // 用包装后的 swapchain 替换 surface 上的指针（surface 持有的旧引用释放）。
    ComPtr<IDXGISwapChain3> sc3;
    if (FAILED(d->inout->QueryInterface(IID_PPV_ARGS(&sc3)))) {
        err = "wrapped swapchain is not IDXGISwapChain3";
        gApi.destroyContext(&sc, nullptr);
        gInitFailed = true;
        gInitError = err;
        dbgLog("wrap FAILED: %s", err.c_str());
        return false;
    }
    s->swapChain.Reset();
    s->swapChain = sc3;
    s->fgWrapped = true;

    gScContext = sc;
    gWrappedSc = d->inout;

    // 记录包装后 swapchain 的真实属性（buffer 数可能与我们创建时的 4 不同）。
    DXGI_SWAP_CHAIN_DESC1 sd{};
    if (SUCCEEDED(d->inout->GetDesc1(&sd))) {
        dbgLog("swapchain wrapped in %.1f ms (versionDesc=%d): orig=%p wrapped=%p "
               "bbCount=%u fmt=%d effect=%d alpha=%d composition=%d",
            ms, (int)useVersionDesc, (void*)d->original, (void*)d->inout, sd.BufferCount,
            (int)sd.Format, (int)sd.SwapEffect, (int)sd.AlphaMode, (int)s->compositionMode);
    } else {
        dbgLog("swapchain wrapped in %.1f ms: orig=%p wrapped=%p (GetDesc1 failed)",
            ms, (void*)d->original, (void*)d->inout);
    }
    return true;
}

bool amdFgWrapSwapchain(Dx12Surface* s, ID3D12CommandQueue* gameQueue, std::string& err) {
    if (!amdFgConfiguredOn()) return false;
    // HDR10：wrap 变体会在我们已有的 swapchain 之上再建一个 FFX 自己的
    // swapchain（色彩空间不会继承），且本机 wrap provider 本来就不可用。
    // 直接走 ForHwnd 路径（它按 s->hdr 建 10-bit + PQ）。
    if (s && s->hdr) {
        err = "wrap path not used under HDR (ForHwnd path carries the PQ colour space)";
        static bool sLoggedHdrWrap = false;
        if (!sLoggedHdrWrap) {
            sLoggedHdrWrap = true;
            dbgLog("HDR10: wrap path skipped (%s)", err.c_str());
        }
        return false;
    }
    // -------------------------------------------------------------------
    // 默认**不尝试** wrap：本机（FG 4.0.2.4555 + Adrenalin 26.11.2 + RX 9070 XT）实测
    // ffxCreateContextDescFrameGenerationSwapChainWrapDX12 å¯¹ HWND / composition
    // 两种 swapchain 都返回 FFX_API_RETURN_ERROR_RUNTIME_ERROR，且**失败后会连带把
    // 进程带走**（探针里是退出时 0xC0000005，游戏里是静默崩溃，见 dll-diag.log）。
    // 因此游戏路径直接走 FFX 自己创建 FI swapchain（下面 amdFgCreateSwapchainForHwnd），
    // 这条路径经探针 180 帧 + 游戏实测完全正常。
    // 需要复现 wrap 的失败时设 DX12_FG_TRY_WRAP=1（仅供诊断，可能崩）。
    static const bool sTryWrap = []() {
        wchar_t b[16] = {};
        const DWORD n = GetEnvironmentVariableW(L"DX12_FG_TRY_WRAP", b, 16);
        return n > 0 && b[0] == L'1';
    }();
    if (!sTryWrap) {
        static bool sLogged = false;
        if (!sLogged) {
            sLogged = true;
            dbgLog("swapchain wrap provider NOT attempted: 4.0.2 wrap returns "
                   "runtime error and crashes on failure (probe evidence); using "
                   "FFX-created FI swapchain instead. Set DX12_FG_TRY_WRAP=1 to force.");
        }
        err = "wrap path disabled (DX12_FG_TRY_WRAP=1 to force)";
        return false;
    }
    // 首次加载时把两类 provider 的消息接到日志，并列出可用 provider 版本。
    static bool sHooked = false;
    if (!sHooked) {
        sHooked = true;
        if (ensureApi(err)) {
            hookProviderMessages(FFX_API_EFFECT_ID_FRAMEGENERATION, "framegeneration");
            hookProviderMessages(FFX_API_EFFECT_ID_FRAMEGENERATIONSWAPCHAIN, "framegen-swapchain");
            logAvailableVersions(FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION, "framegeneration");
            logAvailableVersions(
                FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_WRAP_DX12,
                "framegen-swapchain-wrap");
        }
    }
    const bool useVersionDesc = gWrapUseVersionDesc && !envFlagOn(L"DX12_FG_NO_SC_VERSION_DESC");
    if (amdFgWrapSwapchainImpl(s, gameQueue, useVersionDesc, err)) return true;
    if (useVersionDesc) {
        // 回退：老式（3.1 风格）不链版本 desc 再试一次。
        dbgLog("wrap retry without version desc ...");
        gInitFailed = false;
        gInitError.clear();
        if (amdFgWrapSwapchainImpl(s, gameQueue, false, err)) {
            gInitFailed = false;
            gInitError.clear();
            return true;
        }
    }
    // 包装不可用（本机 4.0.2 + 26.11.2 实测：wrap provider 一律返回 runtime error，
    // 见日志）。保留失败信息，由调用方改用 FFX 自己创建 FI swapchain。
    gInitFailed = false;   // å…è®¸åŽç»­ create è·¯å¾„ç»§ç»­å°è¯•
    gInitError.clear();
    return false;
}

// 用 FFX 自己创建 FrameInterpolationSwapchain（ForHwnd 变体）。
// 本机实测：wrap 路径不可用，而 ForHwnd 创建 + 插值完全正常，因此这条是实际
// 生效的接入方式（任务书要求的 wrap 依然先尝试，日志里能看到它的失败原因）。
bool amdFgCreateSwapchainForHwnd(Dx12Surface* s, IDXGIFactory* factory,
    ID3D12CommandQueue* gameQueue, UINT width, UINT height, std::string& err) {
    if (!amdFgConfiguredOn()) return false;
    if (!s) { err = "no surface"; return false; }
    if (s->fgWrapped && gScContext) return true;
    if (!ensureApi(err)) { err = gInitError.empty() ? err : gInitError; return false; }
    if (!s->hwnd) { err = "surface has no HWND"; return false; }
    if (!factory || !gameQueue) { err = "missing factory/queue"; return false; }
    if (width == 0 || height == 0) { err = "zero size"; return false; }

    FgDescs* d = ensureDescs();
    if (!d) { err = "out of memory (FgDescs)"; return false; }

    DXGI_SWAP_CHAIN_DESC1 sd{};
    sd.Width = width;
    sd.Height = height;
    // HDR10：FI swapchain 必须是 R10G10B10A2，并把 PQ/P2020 色彩空间设上；
    // FFX 的 FG context / dispatch 也必须声明 PQ（见 buildCreateFlags 与
    // frameGenCallback）。SDR 时保持原来的 RGBA8。
    sd.Format = s->hdr ? kHdrSwapChainFormat : DXGI_FORMAT_R8G8B8A8_UNORM;
    sd.Stereo = FALSE;
    sd.SampleDesc.Count = 1;
    sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    sd.BufferCount = kSurfaceBufferCount;
    sd.Scaling = DXGI_SCALING_STRETCH;
    sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    sd.AlphaMode = DXGI_ALPHA_MODE_UNSPECIFIED;
    sd.Flags = 0;

    // Windowed-presentation diagnostics (2026-12-10): the owner-reported FG
    // windowed rectangle is not in the presented buffer (proven with the PPM
    // dump), so it can only come from window composition of the FFX-created FI
    // swapchain. These env knobs let us A/B the creation desc without a rebuild:
    //   DX12_FG_SCALING=1      use DXGI_SCALING_NONE instead of STRETCH
    //   DX12_FG_SC_FLAGS=<hex> OR these DXGI_SWAP_CHAIN_FLAG_* into sd.Flags
    //   DX12_FG_BB=<2..6>      buffer count override
    // Defaults reproduce the shipped behaviour exactly.
    if (envFlagOn(L"DX12_FG_SCALING")) {
        sd.Scaling = DXGI_SCALING_NONE;
    }
    {
        wchar_t fb[32] = {};
        if (GetEnvironmentVariableW(L"DX12_FG_SC_FLAGS", fb, 32) > 0) {
            const unsigned long v = wcstoul(fb, nullptr, 0);
            sd.Flags |= (UINT)v;
        }
        wchar_t bb[16] = {};
        if (GetEnvironmentVariableW(L"DX12_FG_BB", bb, 16) > 0) {
            const unsigned long v = wcstoul(bb, nullptr, 0);
            if (v >= 2 && v <= 6) sd.BufferCount = (UINT)v;
        }
    }
    dbgLog("ForHwnd swapchain desc: %ux%u fmt=%d buffers=%u scaling=%d flags=0x%x "
           "(DX12_FG_SCALING/SC_FLAGS/BB overrides)",
        width, height, (int)sd.Format, (unsigned)sd.BufferCount, (int)sd.Scaling,
        (unsigned)sd.Flags);

    d->scVersion.header.type =
        FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12;
    d->scVersion.header.pNext = nullptr;
    d->scVersion.version = FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION;

    d->inout = nullptr;
    d->forHwnd.header.type =
        FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12;
    d->forHwnd.header.pNext = &d->scVersion.header;
    d->forHwnd.swapchain = &d->inout;
    d->forHwnd.hwnd = (HWND)s->hwnd;
    d->forHwnd.desc = &sd;
    d->forHwnd.fullscreenDesc = nullptr;
    d->forHwnd.dxgiFactory = factory;
    d->forHwnd.gameQueue = gameQueue;

    dbgLog("creating FrameInterpolationSwapchain via ForHwnd: hwnd=0x%llx %ux%u "
           "bufferCount=%u ...", (unsigned long long)s->hwnd, width, height,
        (unsigned)kSurfaceBufferCount);
    const auto t0 = std::chrono::steady_clock::now();
    ffxContext sc = nullptr;
    const uint32_t rc = gApi.createContext(&sc, &d->forHwnd.header, nullptr);
    const double ms = std::chrono::duration<double, std::milli>(
        std::chrono::steady_clock::now() - t0).count();
    if (rc != FFX_API_RETURN_OK || !d->inout || !sc) {
        err = std::string("CreateSwapChainForHwnd -> ") + returnCodeText(rc) +
              " swapchain=" + std::to_string((unsigned long long)(uintptr_t)d->inout);
        gInitError = err;   // 不 latch：调用方会重试 / 回退，允许尺寸变化后再试
        dbgLog("ForHwnd create FAILED after %.1f ms: %s", ms, err.c_str());
        dumpDebugMessages("forhwnd-fail");
        return false;
    }

    ComPtr<IDXGISwapChain3> sc3;
    if (FAILED(d->inout->QueryInterface(IID_PPV_ARGS(&sc3)))) {
        err = "created swapchain is not IDXGISwapChain3";
        gApi.destroyContext(&sc, nullptr);
        gInitError = err;
        return false;
    }
    s->swapChain.Reset();
    s->swapChain = sc3;
    s->fgWrapped = true;
    s->allowTearing = false;   // FI swapchain 由 FFX 创建，不接受我们传 tearing flag

    gScContext = sc;
    gWrappedSc = d->inout;
    gOwnsSwapchain = true;
    DXGI_SWAP_CHAIN_DESC1 gsd{};
    if (SUCCEEDED(d->inout->GetDesc1(&gsd))) {
        dbgLog("FI swapchain created in %.1f ms: sc=%p ctx=%p bbCount=%u fmt=%d effect=%d",
            ms, (void*)d->inout, (void*)sc, gsd.BufferCount, (int)gsd.Format,
            (int)gsd.SwapEffect);
        s->format = gsd.Format;
    } else {
        s->format = sd.Format;
        dbgLog("FI swapchain created in %.1f ms: sc=%p ctx=%p", ms, (void*)d->inout,
            (void*)sc);
    }
    s->hdr = (s->format == kHdrSwapChainFormat);
    gHdrActive.store(s->hdr);
    // PQ -> 线性光转换的峰值：面板峰值与纸白取大者，保证内容本身不会被截断
    // （内容最亮 = 纸白；面板可能比纸白暗）。
    gHdrMaxNits = std::max(hdrDisplayPeakNits(), (float)hdrPaperWhiteNits());
    if (!(gHdrMaxNits > 0.0f)) gHdrMaxNits = 1000.0f;
    if (s->hdr) {
        // FFX 创建的 swapchain 不会替我们设色彩空间：不设 PQ 的话 10-bit 背缓冲
        // 会被当作 SDR 传递函数合成（画面明显偏暗）。
        std::string csErr;
        if (!hdrApplyColorSpace(sc3.Get(), true, csErr)) {
            dbgLog("FI swapchain PQ colour space FAILED: %s -> HDR FG unavailable "
                   "(plain HDR swapchain will be used)", csErr.c_str());
            gApi.destroyContext(&sc, nullptr);
            gScContext = nullptr;
            gWrappedSc = nullptr;
            gOwnsSwapchain = false;
            s->swapChain.Reset();
            s->fgWrapped = false;
            gHdrActive.store(false);
            gHdrSwapchainRejected.store(true);
            err = "FI swapchain PQ colour space rejected: " + csErr;
            return false;
        }
        diagLogLine("[dx12-hdr] FI swapchain: R10G10B10A2 + PQ/P2020 "
                    "(frame generation HDR ready, peak=%.0f nits)", gHdrMaxNits);
    }
    return true;
}

bool amdFgOwnsSwapchain() { return gOwnsSwapchain; }

bool amdFgEnsureContextForSurface(Dx12Surface* s, std::string& err) {
    if (!s) { err = "no surface"; return false; }
    if (s->width == 0 || s->height == 0) { err = "zero surface size"; return false; }
    // HDR10：display/backbuffer 格式跟随 surface（R10G10B10A2 + PQ 或 RGBA8）。
    const uint32_t fmt = ffxApiGetSurfaceFormatDX12(
        s->hdr ? kHdrSwapChainFormat : DXGI_FORMAT_R8G8B8A8_UNORM);
    return amdFgEnsureContext(s->width, s->height, s->width, s->height, fmt, err);
}

// ---------------------------------------------------------------------------
// FG context
// ---------------------------------------------------------------------------

namespace {

void destroyContextsLocked() {
    if (gFgContext && gApi.destroyContext) {
        uint32_t rc = gApi.destroyContext(&gFgContext, nullptr);
        dbgLog("DestroyContext(FG) -> %s", returnCodeText(rc));
        gFgContext = nullptr;
    }
    if (gScContext && gApi.destroyContext) {
        uint32_t rc = gApi.destroyContext(&gScContext, nullptr);
        dbgLog("DestroyContext(swapchain) -> %s", returnCodeText(rc));
        gScContext = nullptr;
    }
    if (gDescs) {
        if (gDescs->inout && gDescs->inout != gDescs->original) gDescs->inout->Release();
        if (gDescs->original) gDescs->original->Release();
        delete gDescs;
        gDescs = nullptr;
    }
    gWrappedSc = nullptr;
    gOwnsSwapchain = false;
    gActive = false;
    // HDR FG 状态随 context 一起失效；gHdrSwapchainRejected 是会话级 latch，保留。
    gHdrActive.store(false);
    gFgBackBufferFormat = 0;
}

uint32_t buildCreateFlags(uint32_t backBufferFormat) {
    const bool hdr = (backBufferFormat == FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM);
    uint32_t flags = FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED;   // 反向 Z（[1..0]）
    if (hdr) flags |= FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE;
    wchar_t buf[32] = {};
    const DWORD n = GetEnvironmentVariableW(L"DX12_FG_FLAGS", buf, 32);
    if (n > 0 && n < 32) {
        const unsigned long v = wcstoul(buf, nullptr, 0);
        flags = (uint32_t)v;
        // HDR 位是正确性要求，不接受环境变量覆盖掉它。
        if (hdr) flags |= FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE;
        dbgLog("create flags forced by DX12_FG_FLAGS=0x%x", (unsigned)flags);
        return flags;
    }
    // FFX async workloads are ON by default (2026-12-13): interleaved 1080p
    // Native AA A/B measured +16..48% rendered fps with FG on, ~0.1-0.4% image
    // mean difference and no device loss. DX12_FG_ASYNC=0 restores the old
    // serialized behavior for A/B or troubleshooting.
    if (!envFlagOff(L"DX12_FG_ASYNC")) flags |= FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT;
    if (envFlagOn(L"DX12_FG_MV_JITTER_CANCEL")) {
        flags |= FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION;
    }
    if (envFlagOn(L"DX12_FG_MV_DISPLAY_RES")) {
        flags |= FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS;
    }
    if (envFlagOn(L"DX12_FG_DEBUG")) flags |= FFX_FRAMEGENERATION_ENABLE_DEBUG_CHECKING;
    // H2 实验开关：只有当投影确实是无限远平面时才应该打开（证据见 dll-diag
    // 的 "depth-meta:" 行）。默认关闭 = 现状。
    if (envFlagOn(L"DX12_FG_DEPTH_INFINITE")) {
        flags |= FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE;
        dbgLog("create flags: +FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE "
               "(DX12_FG_DEPTH_INFINITE=1) -> flags=0x%x", (unsigned)flags);
    }
    return flags;
}

}  // namespace

bool amdFgEnsureContext(UINT displayW, UINT displayH, UINT maxRenderW, UINT maxRenderH,
    uint32_t backBufferFormat, std::string& err) {
    if (!amdFgConfiguredOn()) return false;
    if (gInitFailed) { err = gInitError; return false; }
    FgDescs* d = ensureDescs();
    if (!d) { err = "out of memory (FgDescs)"; return false; }
    if (gFgContext && displayW == gDisplayW && displayH == gDisplayH
        && maxRenderW <= gMaxRenderW && maxRenderH <= gMaxRenderH
        && backBufferFormat == gFgBackBufferFormat) {
        gActive = true;
        return true;
    }
    // 尺寸变化：先销毁旧 context（新建是耗时操作）。
    if (gFgContext) {
        uint32_t rc = gApi.destroyContext(&gFgContext, nullptr);
        dbgLog("context recreate: DestroyContext(FG) -> %s (new display %ux%u)",
            returnCodeText(rc), displayW, displayH);
    }
    if (displayW == 0 || displayH == 0) { err = "zero display size"; return false; }

    ID3D12Device* device = deviceContextForJni().device.Get();
    if (!device) { err = "no device"; gInitFailed = true; gInitError = err; return false; }

    gCreateFlags = buildCreateFlags(backBufferFormat);
    // 即使 context 先于 swapchain 创建（wrap/探针策略 2），格式也决定了 HDR 状态。
    gHdrActive.store(backBufferFormat == FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM);
    if (gHdrActive.load()) {
        const float peak = std::max(hdrDisplayPeakNits(), (float)hdrPaperWhiteNits());
        gHdrMaxNits = peak > 0.0f ? peak : 1000.0f;
    }

    d->version.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION_VERSION;
    d->version.header.pNext = nullptr;
    d->version.version = FFX_FRAMEGENERATION_VERSION;

    d->backend.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
    d->backend.header.pNext = nullptr;
    d->backend.device = device;

    d->create.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION;
    d->create.header.pNext = &d->version.header;
    d->version.header.pNext = &d->backend.header;
    d->create.flags = gCreateFlags;
    d->create.displaySize.width = displayW;
    d->create.displaySize.height = displayH;
    d->create.maxRenderSize.width = maxRenderW > 0 ? maxRenderW : displayW;
    d->create.maxRenderSize.height = maxRenderH > 0 ? maxRenderH : displayH;
    d->create.backBufferFormat = backBufferFormat;

    uint32_t versionId = 0;
    const char* versionName = nullptr;
    ffxQueryGetProviderVersion qv{};
    qv.header.type = FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION;
    qv.header.pNext = nullptr;

    dbgLog("context create begin: display=%ux%u maxRender=%ux%u fmt=%u flags=0x%x "
           "version=0x%08x (first create may compile driver shaders; this is off the "
           "first rendered frame)",
        displayW, displayH, d->create.maxRenderSize.width, d->create.maxRenderSize.height,
        backBufferFormat, gCreateFlags, (unsigned)FFX_FRAMEGENERATION_VERSION);

    ffxContext fg = nullptr;
    const auto t0 = std::chrono::steady_clock::now();
    const uint32_t rc = gApi.createContext(&fg, &d->create.header, nullptr);
    const double ms = std::chrono::duration<double, std::milli>(
        std::chrono::steady_clock::now() - t0).count();
    if (rc != FFX_API_RETURN_OK || !fg) {
        err = std::string("CreateContext(FrameGeneration) -> ") + returnCodeText(rc);
        gInitFailed = true;
        gInitError = err;
        dbgLog("context create FAILED after %.1f ms: %s", ms, err.c_str());
        return false;
    }
    gFgContext = fg;
    gFgBackBufferFormat = backBufferFormat;
    gDisplayW = displayW;
    gDisplayH = displayH;
    gMaxRenderW = d->create.maxRenderSize.width;
    gMaxRenderH = d->create.maxRenderSize.height;
    gActive = true;
    gResetPending = true;
    gFrameId = 0;
    gLastConfiguredId = 0;

    dbgLog("context created in %.1f ms: ctx=%p display=%ux%u maxRender=%ux%u flags=0x%x",
        ms, (void*)fg, displayW, displayH, gMaxRenderW, gMaxRenderH, gCreateFlags);

    if (gApi.query) {
        ffxQueryGetProviderVersion q{};
        q.header.type = FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION;
        q.header.pNext = nullptr;
        if (gApi.query(&gFgContext, &q.header) == FFX_API_RETURN_OK) {
            versionId = q.versionId;
            versionName = q.versionName;
        }
    }
    dbgLog("provider version: %s (id=0x%llx)",
        versionName ? versionName : "(unknown)", (unsigned long long)versionId);

    // 诊断：FFX 自带的 debug checker 把警告/错误回送到文件 sink（否则只写调试器
    // TTY，Minecraft 的日志里看不到）。仅 DX12_FG_DEBUG=1 时注册。
    if (envFlagOn(L"DX12_FG_DEBUG") && gApi.configure) {
        ffxConfigureDescGlobalDebug gd{};
        gd.header.type = FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG;
        gd.header.pNext = nullptr;
        gd.effectId = 0;
        gd.fpMessage = &fgDebugMessage;
        gd.debugLevel = FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE;
        const uint32_t gdRc = gApi.configure(nullptr, &gd.header);
        dbgLog("FG global debug checker: %s (level=verbose)",
            gdRc == FFX_API_RETURN_OK ? "registered" : returnCodeText(gdRc));
    }

    // ç»Ÿè®¡çª—å£ / å¸§è®¡æ—¶èµ·ç‚¹
    QueryPerformanceFrequency(&gStatsStartQpc);
    gQpcFreq = (double)gStatsStartQpc.QuadPart;
    QueryPerformanceCounter(&gLastPrepareQpc);
    gStatsStartQpc = gLastPrepareQpc;
    gStatsRendered = 0;
    gStatsGenerated = 0;
    (void)qv;
    return true;
}

void amdFgReset() {
    gResetPending = true;
}

void amdFgShutdown() {
    if (!gScContext && !gFgContext) { gActive = false; return; }
    std::string waitErr;
    deviceWaitIdle(waitErr);
    std::lock_guard<std::mutex> lk(gMtx);
    if (gFgContext || gScContext || gDescs) {
        dbgLog("shutdown: rendered=%llu generated=%llu frameID=%llu hud=%s "
               "cbCalls=%llu cbCopies=%llu cbHudDraws=%llu",
            (unsigned long long)gRendered, (unsigned long long)gGenerated,
            (unsigned long long)gFrameId, amdFgHudRouteName(),
            (unsigned long long)gCbCalls, (unsigned long long)gCbCopies,
            (unsigned long long)gCbDraws);
    }
    // ui 路径：先注销 HUD（AMD 参考实现的 shutdown 顺序），否则 swapchain 销毁时
    // 可能还在读我们的纹理。
    if (gUiArmed && gScContext && gApi.configure) {
        ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 ui{};
        ui.header.type =
            FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_REGISTERUIRESOURCE_DX12;
        ui.header.pNext = nullptr;
        ui.uiResource = FfxApiResource{};
        ui.flags = 0;
        const uint32_t rc = gApi.configure(&gScContext, &ui.header);
        dbgLog("shutdown: uiResource unregistered -> %s", returnCodeText(rc));
    }
    destroyContextsLocked();
    gRegisteredHudTex = 0;
    // 影子环/回调状态复位：设备重建后重新走 arming 流程。
    for (UINT i = 0; i < kHudShadowCount; ++i) gHudShadow[i].Reset();
    gHudShadowCopies = 0;
    gHudShadowNext = 0;
    gHudShadowLast = 0;
    gHudShadowFailed = false;
    gHudShadowError.clear();
    gFgRtvHeap.Reset();
    gHudSrvHeap.Reset();
    gFgRtvNext = 0;
    gCbArmed = false;
    gCbFailed = false;
    gUiArmed = false;
    gUiRegisterFailed = false;
    gPresentResFailed = false;
    gInitFailed = false;
    gInitError.clear();
    gFrameId = 0;
}

// ---------------------------------------------------------------------------
// HUD çº¹ç†
// ---------------------------------------------------------------------------

void amdFgSetHudTexture(uintptr_t tex, UINT w, UINT h) {
    if (!amdFgConfiguredOn()) return;
    gHudTex = tex;
    gHudW = w;
    gHudH = h;
    if (tex == 0 && gRegisteredHudTex != 0) {
        gRegisteredHudTex = 0;
    }
}

// callback 路径每帧调用（游戏队列，blit 的命令列表里）：把 HUD 纹理拷进影子环。
// 为什么需要影子：present callback 由 FFX 在它自己的 present 队列上执行，而 HUD
// 纹理由 Java 在**下一帧**的 GUI pass 里重写；直接采样会和下一帧的写入竞态
// （HUD 内容撕裂/滞后），而且跨队列改它的 state 会破坏引擎自己的 state 跟踪。
bool amdFgHudShadowCopy(CommandContext* ctx, Dx12Object* hudTex, std::string& err) {
    if (!amdFgConfiguredOn()) return true;              // 关闭：完全不动
    if (!gActive.load()) return true;                  // context 还没建好
    if (hudRoute() != kHudRouteCallback) return true;  // ui / blit 路径不需要影子
    if (gCbFailed) return true;                        // 已回落，不再做无用拷贝
    if (!hudTex || !hudTex->resource) return true;     // 无 HUD：什么都不做
    if (!ctx || !ctx->listOpen || !ctx->commandList) {
        err = "no open command list";
        return false;
    }
    if (!ensureHudShadow(err)) {
        dbgLog("HUD shadow unavailable: %s — present callback will draw no HUD "
               "(frame copy is unaffected)", err.c_str());
        gCbFailed = true;   // 永久回落：blit 继续画 HUD，绝不出现"没人画 HUD"
        return false;
    }
    ID3D12Resource* shadow = gHudShadow[gHudShadowNext % kHudShadowCount].Get();
    if (!shadow) { err = "shadow slot null"; gCbFailed = true; return false; }

    // 状态跟踪在 ctx->resourceState 里；fromInitial 只在该资源首次使用时生效
    // （影子纹理创建时是 COMMON）。
    transitionTextureTo(ctx, hudTex, D3D12_RESOURCE_STATE_COPY_SOURCE);
    transitionTo(ctx, shadow, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
    ctx->commandList->CopyResource(shadow, hudTex->resource.Get());
    transitionTo(ctx, shadow, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    transitionTextureTo(ctx, hudTex, D3D12_RESOURCE_STATE_COMMON);

    gHudShadowLast = gHudShadowNext % kHudShadowCount;
    gHudShadowNext = (gHudShadowNext + 1) % kHudShadowCount;
    ++gHudShadowCopies;
    if (gHudShadowCopies <= 2 || (gHudShadowCopies % 600) == 0) {
        dbgLog("HUD shadow copy #%llu: hud=%p -> slot %u (%ux%u fmt=%d), present callback "
               "samples it", (unsigned long long)gHudShadowCopies, (void*)hudTex->resource.Get(),
            gHudShadowLast, gHudShadowW, gHudShadowH, (int)gHudShadowFmt);
    }
    return true;
}

// ---------------------------------------------------------------------------
// æ¯å¸§ prepare
// ---------------------------------------------------------------------------

bool amdFgPrepare(CommandContext* ctx, Dx12Surface* s, std::string& err) {
    if (!amdFgConfiguredOn()) return false;
    if (!gActive.load() || !gFgContext || !gScContext) { err = "not active"; return false; }
    if (!ctx || !ctx->listOpen || !ctx->commandList) { err = "no open command list"; return false; }
    if (!s) { err = "no surface"; return false; }
    ScopedCpuTimer prepTimer(&gPrepCpuUs, &gPrepTimed);

    // ---- 1. frameID ä¸¥æ ¼ +1 -------------------------------------------
    const UINT64 frameId = ++gFrameId;
    if (gLastConfiguredId != 0 && frameId != gLastConfiguredId + 1) {
        // 正常永远不会走到这里；一旦发生，FG 会重置插值，必须记录下来。
        dbgLog("WARNING frameID gap: last=%llu now=%llu (delta=%lld) — FG will reset",
            (unsigned long long)gLastConfiguredId, (unsigned long long)frameId,
            (long long)(frameId - gLastConfiguredId));
    }

    // ---- 2. 帧时间（ms）-----------------------------------------------
    LARGE_INTEGER now{};
    QueryPerformanceCounter(&now);
    if (gQpcFreq > 0.0 && gLastPrepareQpc.QuadPart > 0) {
        const double dt = (double)(now.QuadPart - gLastPrepareQpc.QuadPart) * 1000.0 / gQpcFreq;
        gFrameTimeMs = std::clamp(dt, 0.5, 250.0);
    }
    gLastPrepareQpc = now;

    // ---- 3. 本帧输入（深度 / 运动矢量 / jitter / 相机）----------------
    ID3D12Resource* depthRes = nullptr;
    ID3D12Resource* mvRes = nullptr;
    UINT renderW = 0, renderH = 0;
    float jitterX = 0.0f, jitterY = 0.0f;
    float camPos[3] = {}, camUp[3] = {}, camRight[3] = {}, camFwd[3] = {};
    float camNear = 0.05f, camFar = 1024.0f, camFov = 1.2f;
    float projCopy[16] = {}, invProjCopy[16] = {};
    bool haveMeta = false;
    std::string inputsText = "(none)";

    if (gProbeInputs.depth && gProbeInputs.mv) {
        depthRes = gProbeInputs.depth;
        mvRes = gProbeInputs.mv;
        renderW = gProbeInputs.renderW;
        renderH = gProbeInputs.renderH;
        jitterX = gProbeInputs.jitterX;
        jitterY = gProbeInputs.jitterY;
        camNear = 0.05f;
        camFar = 1024.0f;
        camFov = 1.2f;
        camPos[2] = -10.0f;
        camFwd[2] = 1.0f;
        camUp[1] = 1.0f;
        camRight[0] = 1.0f;
        inputsText = "probe synthetic depth+zero MV";
    } else {
        NgxDlssCapturedInputs in;
        if (ngxDlssGetCapturedInputs(ctx, in) && in.depth && in.mv) {
            depthRes = in.depth;
            mvRes = in.mv;
            renderW = in.renderW;
            renderH = in.renderH;
            jitterX = in.jitterPx;
            jitterY = in.jitterPy;
            std::memcpy(camPos, in.cameraPos, sizeof(camPos));
            std::memcpy(camUp, in.cameraUp, sizeof(camUp));
            std::memcpy(camRight, in.cameraRight, sizeof(camRight));
            std::memcpy(camFwd, in.cameraFwd, sizeof(camFwd));
            if (in.cameraNear > 0.0f) camNear = in.cameraNear;
            if (in.cameraFar > camNear) camFar = in.cameraFar;
            if (in.cameraFovY > 0.05f) camFov = in.cameraFovY;
            std::memcpy(projCopy, in.proj, sizeof(projCopy));
            std::memcpy(invProjCopy, in.invProj, sizeof(invProjCopy));
            haveMeta = true;
            inputsText = "captured depth(R32_FLOAT) + camera MV(R16G16_FLOAT) render-res pixel-space";
        }
    }

    const bool haveInputs = depthRes && mvRes && renderW > 0 && renderH > 0;
    if (!haveInputs && !gInterpolationDisabledLogged) {
        gInterpolationDisabledLogged = true;
        dbgLog("no depth/MV capture this frame -> frameGenerationEnabled=false "
               "(plain present, no interpolation) until inputs return");
    }
    // 运动闸门（fg_interp_gate_px / DX12_FG_INTERP_GATE_PX，默认 0 = 关闭 = 现状）：
    // 逐帧像素位移超过阈值时**不生成插值帧**，只呈现真实帧。理由：残影/边缘鬼影只在
    // 极大位移的生成帧上出现（用户描述"移动很快的时候"），此时 ML 插值必须凭空发明
    // t+0.5 的阴影遮罩；放弃这些帧就把 artifact 换成一次帧率下降，是可见的取舍。
    const float interpGatePx = fgInterpGatePx();
    bool gatedByMotion = false;
    if (interpGatePx > 0.0f && haveInputs) {
        NgxDlssMotionSnapshot gateMs{};
        if (dx12mc::ngxDlssMotionSnapshot(gateMs) && gateMs.valid
            && gateMs.maxPx >= interpGatePx) {
            gatedByMotion = true;
            ++gInterpGatedFrames;
        }
    }
    const bool enableInterp = haveInputs && !gatedByMotion;
    if (gatedByMotion != gInterpGatedLast) {
        gInterpGatedLast = gatedByMotion;
        dbgLog("interp gate: %s (threshold %.1f px) -> frameGenerationEnabled=%d",
            gatedByMotion ? "ENGAGED (fast motion: presenting real frames only)"
                          : "released (interpolation resumes)",
            (double)interpGatePx, (int)enableInterp);
    }

    // HUD 合成路径（DX12_FG_HUD，见文件顶部的路径说明）：
    //   callback（默认）= 在 presentCallback 里「拷贝本帧图像 + 画 HUD」；
    //   ui            = HUD 注册为 swapchain 的 uiResource，由 FFX 合成；
    //   off           = 旧行为，blit 在插值之前把 HUD 画进 backbuffer（仅供对照）。
    const int route = hudRoute();
    // callback 必须**每帧**都注册（无 HUD 纹理也要），因为 swapchain 只有在存在
    // presentCallback 时才把「拷帧」的责任交给应用；漏注册 -> 该帧没有图像。
    const bool wantCb = (route == kHudRouteCallback) && !gCbFailed;
    const bool wantUi = (route == kHudRouteUi) && enableInterp && gHudTex != 0
        && !gUiRegisterFailed;

    // ---- 4. configure（frameID / callbacks / interpolationRect）-------
    // 注意：ffxConfigureDescFrameGeneration 的 frameID 必须每帧 +1。
    ffxConfigureDescFrameGeneration cfg{};
    cfg.header.type = FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION;
    cfg.header.pNext = nullptr;
    cfg.swapChain = (void*)gWrappedSc;
    cfg.presentCallback = wantCb ? &presentCallback : nullptr;
    cfg.presentCallbackUserContext = nullptr;
    cfg.frameGenerationCallback = &frameGenCallback;
    cfg.frameGenerationCallbackUserContext = nullptr;
    cfg.frameGenerationEnabled = enableInterp;
    cfg.allowAsyncWorkloads = (gCreateFlags & FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT) != 0;
    cfg.HUDLessColor = FfxApiResource{};
    cfg.flags = 0;
    // 诊断：只呈现插值帧（AMD 的 onlyPresentGenerated）。这样任何一帧抓屏都必然
    // 是 generated 帧，可以用来判定"插值帧是否比渲染帧软/糊"，而不必赌 50/50 的
    // 呈现奇偶性。
    cfg.onlyPresentGenerated = envFlagOn(L"DX12_FG_ONLY_GENERATED");
    cfg.generationRect.left = 0;
    cfg.generationRect.top = 0;
    cfg.generationRect.width = (int32_t)gDisplayW;
    cfg.generationRect.height = (int32_t)gDisplayH;
    cfg.frameID = frameId;

    const uint32_t cfgRc = gApi.configure(&gFgContext, &cfg.header);
    if (cfgRc != FFX_API_RETURN_OK) {
        err = std::string("configure -> ") + returnCodeText(cfgRc);
        if (err != gLastSkipReason) {
            gLastSkipReason = err;
            dbgLog("prepare skipped: %s (frameID=%llu)", err.c_str(),
                (unsigned long long)frameId);
        }
        ++gPrepareFail;
        return false;
    }
    ++gConfigureOk;
    gLastConfiguredId = frameId;
    if (gConfigureOk == 1) {
        dbgLog("FG configure: hudRoute=%s presentCallback=%s hudTex=%d interp=%d "
               "display=%ux%u jitterMode=%d debugFlags=0x%x resetCoupling=%d trace=%d "
               "onlyGenerated=%d resetHoldK=%d",
            hudRouteNameOf(route), wantCb ? "on" : "off", (int)(gHudTex != 0),
            (int)enableInterp, gDisplayW, gDisplayH, fgJitterMode(),
            (unsigned)fgDebugFlags(), (int)fgResetCouplingOn(), fgTraceStride(),
            (int)cfg.onlyPresentGenerated, fgResetHoldFrames());
    }
    if (gConfigureOk <= 3 || (gConfigureOk % 600) == 0) {
        dbgLog("configure #%llu frameID=%llu interp=%d rect=%dx%d -> OK",
            (unsigned long long)gConfigureOk, (unsigned long long)frameId,
            (int)enableInterp, (int)cfg.generationRect.width, (int)cfg.generationRect.height);
    }

    // ---- 5. ui 路径：在 **swapchain context** 上注册 HUD（每帧，与参考实现一致）--
    // 注意：ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12 属于
    // FRAMEGENERATIONSWAPCHAIN effect —— 链进 FG context 的 configure 会被忽略
    // （旧实现就是这样，HUD 从来没出现过）。这里直接 configure swapchain context。
    if (wantUi) {
        std::string uiErr;
        if (registerUiResource(uiErr)) {
            gUiArmed = true;
        } else if (!gUiRegisterFailed) {
            gUiRegisterFailed = true;
            dbgLog("uiResource registration FAILED: %s — HUD falls back to the "
                   "pre-interpolation blit composite", uiErr.c_str());
        }
    }
    if (gHudTex == 0 && !gUiModeWarned) {
        gUiModeWarned = true;
        dbgLog("no HUD texture (hud_native=0?): no UI composition possible — "
               "GUI pixels are part of the backbuffer and WILL be interpolated");
    }

    gInterpolating = enableInterp;
    if (!haveInputs) {
        ++gRendered;
        ++gStatsRendered;
        return false;   // 只 configure（关闭插值），不喂深度/MV
    }

    // ---- 6. depth/MV è¿‡æ¸¡ + dispatch(PrepareV2) ----------------------
    transitionTo(ctx, depthRes, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, mvRes, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    // ---- 6a. H2 证据：投影真实 near/far + 是否无限远平面 -------------------
    // 只读诊断：把 Java 透传的 cameraNear/Far 与**投影本身**反推出来的平面比较。
    // 如果两者一致且有限，DEPTH_INFINITE 就是不必要且有害的（默认保持关闭）。
    FgDepthRange depthRange{};
    if (haveMeta) {
        depthRange = fgDeriveDepthRange(invProjCopy);
        if (gDepthMetaLogged == 0 || (gDepthMetaLogged % 20) == 0) {
            const float derivedFar = depthRange.farD;
            const float relErr = (depthRange.valid && derivedFar > 0.0f)
                ? std::fabs(camFar - derivedFar) / derivedFar : 0.0f;
            dbgLog("depth-meta: reported near=%.4f far=%.2f fov=%.5frad(%.2fdeg) "
                   "| proj m22=%.6f m23=%.6f | invProj derived near=%.4f far=%.2f "
                   "infinite=%d | farErr=%.2f%% -> %s",
                (double)camNear, (double)camFar, (double)camFov,
                (double)(camFov * 57.2957795f), (double)projCopy[10], (double)projCopy[11],
                (double)depthRange.nearD, (double)derivedFar, (int)depthRange.infinite,
                (double)(relErr * 100.0f),
                !depthRange.valid ? "no projection data"
                    : (depthRange.infinite ? "INFINITE far plane -> DEPTH_INFINITE required"
                                           : "finite far plane -> DEPTH_INFINITE must stay OFF"));
        }
        ++gDepthMetaLogged;
        // 一致性守护：如果 create flags 的 DEPTH_INFINITE 与实际投影不符，或
        // 报告给 FFX 的 cameraFar 与投影差 >2%，记一次警告（只记一次）。
        static bool sDepthWarned = false;
        if (!sDepthWarned && depthRange.valid) {
            const bool createInfinite =
                (gCreateFlags & FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE) != 0;
            const float relErr2 = (depthRange.farD > 0.0f)
                ? std::fabs(camFar - depthRange.farD) / depthRange.farD : 0.0f;
            if (createInfinite != depthRange.infinite || relErr2 > 0.02f) {
                sDepthWarned = true;
                dbgLog("depth-meta WARNING: depth metadata disagrees with the projection — "
                       "createFlags.DEPTH_INFINITE=%d but projection infinite=%d, "
                       "cameraFar=%.2f vs derived %.2f (%.1f%% off). Frame generation will "
                       "mis-linearise depth; fix the flag/value here.",
                    (int)createInfinite, (int)depthRange.infinite, (double)camFar,
                    (double)depthRange.farD, (double)(relErr2 * 100.0f));
            }
        }
    }

    const float jitterSign = envFloat(L"DX12_FG_JITTER_SIGN", -1.0f);
    const float mvScale = envFloat(L"DX12_FG_MV_SCALE", 1.0f);
    const int jitterMode = fgJitterMode();

    // H1：输入颜色是 FSR 已解算（jitter-free）的图像，MV 也是 jitter-free。
    // mode=0（默认）保留现状：仍然把相机 jitter 传给 FG。
    // mode=1 把它强制为 0，用来验证 FFX 是否在已解算图像上重复施加 jitter 修正。
    // mode=2 把 jitter 换算到**输出**像素（× displayW/renderW），验证单位假设。
    float outJitterX = jitterSign * jitterX;
    float outJitterY = jitterSign * jitterY;
    if (jitterMode == 1) {
        outJitterX = 0.0f;
        outJitterY = 0.0f;
        ++gJitterZeroed;
    } else if (jitterMode == 2 && renderW > 0 && renderH > 0) {
        outJitterX *= (float)gDisplayW / (float)renderW;
        outJitterY *= (float)gDisplayH / (float)renderH;
    }

    ffxDispatchDescFrameGenerationPrepareV2 prep{};
    prep.header.type = FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION_PREPARE_V2;
    prep.header.pNext = nullptr;
    prep.frameID = frameId;
    prep.flags = fgDebugFlags();
    prep.commandList = ctx->commandList;
    prep.renderSize.width = renderW;
    prep.renderSize.height = renderH;
    prep.jitterOffset.x = outJitterX;
    prep.jitterOffset.y = outJitterY;
    prep.motionVectorScale.x = mvScale;
    prep.motionVectorScale.y = mvScale;
    prep.frameTimeDelta = (float)gFrameTimeMs;
    // 唯一的每帧 reset 决策（prepare 与插值 dispatch 共用，见 fgResetDecisionForFrame）。
    prep.reset = fgResetDecisionForFrame(frameId);
    prep.cameraNear = camNear;
    prep.cameraFar = camFar;
    prep.cameraFovAngleVertical = camFov;
    prep.viewSpaceToMetersFactor = 1.0f;
    prep.depth = ffxApiGetResourceDX12(depthRes, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    prep.motionVectors = ffxApiGetResourceDX12(mvRes, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    std::memcpy(prep.cameraPosition, camPos, sizeof(camPos));
    std::memcpy(prep.cameraUp, camUp, sizeof(camUp));
    std::memcpy(prep.cameraRight, camRight, sizeof(camRight));
    std::memcpy(prep.cameraForward, camFwd, sizeof(camFwd));

    gpuTimerBegin(ctx, gFgPrepGpu, 0);
    const uint32_t prepRc = gApi.dispatch(&gFgContext, &prep.header);

    // ffxDispatch(PrepareV2) leaves the provider's descriptor heap / root
    // signature / PSO bound on our command list, on both the success and the
    // failure path. This call site was the one missing the restore that the
    // FSR 4 / Ray Regeneration / hand-denoiser paths already had: anything
    // recorded afterwards (transitions are safe, but a draw or a bundle) would
    // run against a foreign root signature. Centralised in dx12_device.cpp.
    rebindOwnDrawState(ctx);
    gpuTimerEnd(ctx, gFgPrepGpu, 1);

    transitionTo(ctx, depthRes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COMMON);
    transitionTo(ctx, mvRes, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COMMON);

    ++gRendered;
    ++gStatsRendered;
    if (prepRc != FFX_API_RETURN_OK) {
        err = std::string("dispatch(PrepareV2) -> ") + returnCodeText(prepRc);
        ++gPrepareFail;
        if (err != gLastSkipReason) {
            gLastSkipReason = err;
            dbgLog("prepare FAILED: %s (frameID=%llu render=%ux%u)", err.c_str(),
                (unsigned long long)frameId, renderW, renderH);
        }
        return false;
    }
    ++gPrepareOk;
    if (gPrepareOk <= 3 || (gPrepareOk % 600) == 0) {
        dbgLog("prepare #%llu frameID=%llu render=%ux%u depth=0x%llx mv=0x%llx "
               "jitter=(%.2f,%.2f) mvScale=%.3f reset=%d inputs=%s -> OK",
            (unsigned long long)gPrepareOk, (unsigned long long)frameId, renderW, renderH,
            (unsigned long long)(uintptr_t)depthRes, (unsigned long long)(uintptr_t)mvRes,
            (double)prep.jitterOffset.x, (double)prep.jitterOffset.y, (double)mvScale,
            (int)prep.reset, inputsText.c_str());
    }
    if (gInterpolationDisabledLogged) {
        gInterpolationDisabledLogged = false;
        dbgLog("depth/MV capture returned -> frameGenerationEnabled=true again");
    }

    // ---- 7. 逐帧诊断（DX12_FG_TRACE=<stride>）-----------------------------
    // 每 stride 个渲染帧一行，包含：相机 jitter、发给 FG 的 jitter、MV 有效性、
    // 同一帧里各阶段的重置决策、运动度量数值、以及**距渲染侧最近一次丢弃历史
    // 有多少帧**（H3 reconvergence-ramp：重置后的重收敛期是阴影噪声最高的一段，
    // 与每个抓帧一一对应即可画图）。H1/H2/H4 的判定也都直接读这一行。
    const int traceStride = fgTraceStride();
    if (traceStride > 0
        && (gPrepareOk == 1 || (gPrepareOk % (UINT64)traceStride) == 0
            || prep.reset)) {
        NgxDlssMotionSnapshot ms{};
        const bool haveMs = dx12mc::ngxDlssMotionSnapshot(ms);
        dx12mc::RtDenoiseMotionInfo dn{};
        const bool haveDn = dx12mc::rtDenoiseLastMotion(dn);
        if (haveDn && dn.motionResets > gLastDenoiseResetCount) {
            gLastDenoiseResetCount = dn.motionResets;
            gLastRenderResetFrame = frameId;
        }
        const unsigned long long sinceRenderReset =
            (gLastRenderResetFrame != 0 && frameId >= gLastRenderResetFrame)
                ? (unsigned long long)(frameId - gLastRenderResetFrame) : 9999999ull;
        dbgLog("fg-trace #%llu frameID=%llu render=%ux%u camJit=(%.2f,%.2f) "
               "sentJit=(%.2f,%.2f) jmode=%d dbgFlags=0x%x mvScale=%.2f dt=%.1fms "
               "reset[prep=%d pending=%d motion=%d fsr4=%d hold=%llu] "
               "motion=[valid=%d maxPx=%.1f p99Px=%.1f] synthMv=%d far=%.1f/"
               "derivedFar=%.1f infinite=%d desync=%llu sinceRenderReset=%llu "
               "dnReset=%d dnResets=%lld dnRelax=%.2f",
            (unsigned long long)gPrepareOk, (unsigned long long)frameId, renderW, renderH,
            (double)jitterX, (double)jitterY,
            (double)prep.jitterOffset.x, (double)prep.jitterOffset.y,
            jitterMode, (unsigned)prep.flags, (double)mvScale, (double)prep.frameTimeDelta,
            (int)prep.reset, (int)gLastPrepResetPending, (int)gLastPrepResetMotion,
            (int)gLastFsr4MotionReset, (unsigned long long)gResetHoldRemaining,
            haveMs ? (int)ms.valid : -1, (double)ms.maxPx, (double)ms.p99Px,
            haveMs ? (int)ms.lastCaptureSynthetic : -1,
            (double)camFar, (double)depthRange.farD, (int)depthRange.infinite,
            (unsigned long long)gResetDesyncFsr4, sinceRenderReset,
            haveDn ? (int)dn.reset : -1, haveDn ? dn.motionResets : -1,
            haveDn ? (double)dn.relax : 0.0);
    }
    return true;
}

// ---------------------------------------------------------------------------
// ç»Ÿè®¡
// ---------------------------------------------------------------------------

std::string amdFgStatsLine() {
    if (!amdFgConfiguredOn()) return std::string();
    char buf[900];
    std::snprintf(buf, sizeof(buf),
        "stats: rendered=%llu generated=%llu presented=%llu frameID=%llu "
        "prepareOk=%llu prepareFail=%llu hudRoute=%s uiRegistered=%llu "
        "cbCalls=%llu cbCopies=%llu cbHudDraws=%llu hudComposite=%llu "
        "jitMode=%d jitZeroed=%llu resetDesync=%llu resetHoldK=%d resetHoldHits=%llu "
        "dbgFlags=0x%x gatePx=%.1f gatedFrames=%llu",
        (unsigned long long)gRendered, (unsigned long long)gGenerated,
        (unsigned long long)(gRendered + gGenerated), (unsigned long long)gFrameId,
        (unsigned long long)gPrepareOk, (unsigned long long)gPrepareFail,
        amdFgHudRouteName(), (unsigned long long)gUiRegisterOk,
        (unsigned long long)gCbCalls, (unsigned long long)gCbCopies,
        (unsigned long long)gCbDraws, (unsigned long long)gHudPresentComposites,
        fgJitterMode(), (unsigned long long)gJitterZeroed,
        (unsigned long long)gResetDesyncFsr4, fgResetHoldFrames(),
        (unsigned long long)gResetHoldTriggers, (unsigned)fgDebugFlags(),
        (double)fgInterpGatePx(), (unsigned long long)gInterpGatedFrames);
    return std::string(buf);
}

// 每 ~5 秒写一行「渲染帧率 vs 呈现帧率」的统计（uplift 证据）。
void amdFgLogStatsIfDue() {
    if (!amdFgConfiguredOn() || !gActive.load()) return;
    LARGE_INTEGER now{};
    QueryPerformanceCounter(&now);
    if (gQpcFreq <= 0.0) return;
    const double secs = (double)(now.QuadPart - gStatsStartQpc.QuadPart) / gQpcFreq;
    if (secs < 5.0) return;
    const UINT64 dr = gStatsRendered;
    const UINT64 dg = gStatsGenerated;
    const double renderedFps = dr / secs;
    const double presentedFps = (dr + dg) / secs;
    // hudCb：presentCallback 的调用/拷贝/HUD 绘制计数 —— presented 与 hp 的比值
    // 就是"每个上屏帧都跑过合成"的证据。
    dbgLog("stats: rendered=%llu presented=%llu in %.1fs (%.1f/s rendered vs %.1f/s "
           "presented, uplift=%.2fx) frameID=%llu prepareFail=%llu hudRoute=%s "
           "hudCbPresents=%llu hudCbCopies=%llu hudCbHudDraws=%llu hudUi=%llu gatePx=%.1f gatedFrames=%llu",
        (unsigned long long)dr, (unsigned long long)(dr + dg), secs, renderedFps,
        presentedFps, renderedFps > 0.0 ? presentedFps / renderedFps : 0.0,
        (unsigned long long)gFrameId, (unsigned long long)gPrepareFail,
        amdFgHudRouteName(), (unsigned long long)gCbCalls, (unsigned long long)gCbCopies,
        (unsigned long long)gCbDraws, (unsigned long long)gUiRegisterOk,
        (double)fgInterpGatePx(), (unsigned long long)gInterpGatedFrames);
    gStatsStartQpc = now;
    gStatsRendered = 0;
    gStatsGenerated = 0;

    // Per-stage CPU time for this window (RR+FG interaction investigation).
    {
        static UINT64 prevPrepU = 0, prevPrepN = 0, prevCbU = 0, prevCbN = 0;
        const UINT64 dPrepN = gPrepTimed - prevPrepN;
        const UINT64 dCbN = gCbTimed - prevCbN;
        const double prepMs = dPrepN > 0
            ? (double)(gPrepCpuUs - prevPrepU) / 1000.0 / (double)dPrepN : 0.0;
        const double cbMs = dCbN > 0
            ? (double)(gCbCpuUs - prevCbU) / 1000.0 / (double)dCbN : 0.0;
        const double cbIntMs = gCbIntervalN > 0
            ? gCbIntervalMsSum / (double)gCbIntervalN : 0.0;
        const double winMs = secs * 1000.0;
        prevPrepU = gPrepCpuUs;
        prevPrepN = gPrepTimed;
        prevCbU = gCbCpuUs;
        prevCbN = gCbTimed;
        gCbIntervalMsSum = 0.0;
        gCbIntervalN = 0;
        dbgLog("cpu: prepare=%.2fms/call(n=%llu -> %.1f%% of window) "
               "presentCb=%.2fms/call(n=%llu -> %.1f%% of window) cbInterval=%.2fms",
            prepMs, (unsigned long long)dPrepN,
            winMs > 0.0 ? 100.0 * prepMs * (double)dPrepN / winMs : 0.0,
            cbMs, (unsigned long long)dCbN,
            winMs > 0.0 ? 100.0 * (double)cbMs * (double)dCbN / winMs : 0.0, cbIntMs);
        gpuTimerPoll(gFgPrepGpu);
        dbgLog("gpu: prepare last=%.2fms avg=%.2fms n=%lld (FFX PrepareV2 on the game queue)",
            gFgPrepGpu.lastMs,
            gFgPrepGpu.n > 0 ? gFgPrepGpu.sumMs / (double)gFgPrepGpu.n : 0.0, gFgPrepGpu.n);
    }
}

// ---------------------------------------------------------------------------
// 探针：不依赖 Minecraft / JVM 的端到端验证
// ---------------------------------------------------------------------------

namespace {

struct ProbeTexture {
    ComPtr<ID3D12Resource> resource;
    UINT w = 0, h = 0;
};

bool probeCreateTex(ID3D12Device* dev, DXGI_FORMAT fmt, UINT w, UINT h,
    D3D12_RESOURCE_FLAGS flags, ProbeTexture& out, std::string& err) {
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = w;
    desc.Height = h;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = fmt;
    desc.SampleDesc.Count = 1;
    desc.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
    desc.Flags = flags;
    const HRESULT hr = dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc,
        D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&out.resource));
    if (FAILED(hr)) {
        err = "CreateCommittedResource(texture) failed hr=0x" + std::to_string((unsigned)hr);
        return false;
    }
    out.w = w;
    out.h = h;
    return true;
}

// 探针主流程。strategy:
//   0 = 先包装（链版本 desc）再建 context
//   1 = 先包装（不链版本 desc）再建 context
//   2 = 先建 context 再包装（链版本 desc）
// compositionMode=true 时用 CreateSwapChainForComposition 建 swapchain。
int probeRun(bool compositionMode, int frameCount, int strategy) {
    const char* modeName = compositionMode ? "composition" : "hwnd";
    dbgLog("=== probe start mode=%s strategy=%d frames=%d ===", modeName, strategy,
        frameCount);
    gWrapUseVersionDesc = (strategy != 1);
    gWrapWithBackendDesc = (strategy == 4);

    std::string err;
    if (!ensureDevice(err)) {
        dbgLog("probe FAIL ensureDevice: %s", err.c_str());
        return 10;
    }
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device || !dc.queue) {
        dbgLog("probe FAIL no device/queue");
        return 11;
    }
    dbgLog("probe device ok: adapter=%s", dc.adapterName.c_str());

    if (!ensureApi(err)) {
        dbgLog("probe FAIL ensureApi: %s", err.c_str());
        return 12;
    }

    // ---- çª—å£ ----
    const UINT kDisplayW = 2560, kDisplayH = 1440;
    const UINT kRenderW = 1715, kRenderH = 964;
    HWND hwnd = (HWND)createHiddenWindow((int)kDisplayW, (int)kDisplayH);
    if (!hwnd) {
        dbgLog("probe FAIL createHiddenWindow");
        return 13;
    }

    // ---- swapchain ----
    ComPtr<IDXGIFactory4> factory;
    HRESULT hr = CreateDXGIFactory1(IID_PPV_ARGS(&factory));
    if (FAILED(hr)) { dbgLog("probe FAIL CreateDXGIFactory1 hr=0x%08x", (unsigned)hr); return 14; }
    ComPtr<IDXGIFactory2> factory2;
    if (FAILED(factory.As(&factory2))) { dbgLog("probe FAIL factory2"); return 14; }

    ComPtr<IDXGISwapChain4> swapchain;
    const bool probeHdr = (strategy == 6);
    DXGI_SWAP_CHAIN_DESC1 sd{};
    sd.Width = kDisplayW;
    sd.Height = kDisplayH;
    sd.Format = probeHdr ? kHdrSwapChainFormat : DXGI_FORMAT_R8G8B8A8_UNORM;
    sd.Stereo = FALSE;
    sd.SampleDesc.Count = 1;
    sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    // 探针可调：buffer 数 / tearing flag（真实游戏的 swapchain 是 4 buffer、无 tearing）
    {
        wchar_t b[32] = {};
        const DWORD n = GetEnvironmentVariableW(L"DX12_FG_PROBE_BUFFERS", b, 32);
        sd.BufferCount = (n > 0 && n < 32) ? (UINT)wcstoul(b, nullptr, 0) : 4u;
        if (sd.BufferCount < 2 || sd.BufferCount > 8) sd.BufferCount = 4;
    }
    sd.Scaling = DXGI_SCALING_STRETCH;
    sd.SwapEffect = compositionMode ? DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL
                                    : DXGI_SWAP_EFFECT_FLIP_DISCARD;
    sd.AlphaMode = compositionMode ? DXGI_ALPHA_MODE_PREMULTIPLIED : DXGI_ALPHA_MODE_UNSPECIFIED;
    sd.Flags = 0;
    // 探针可调：swapchain flags / scaling / format / swap effect（用于定位 provider 的
    // 运行时错误到底卡在哪一项上）。
    {
        wchar_t b[64] = {};
        if (GetEnvironmentVariableW(L"DX12_FG_PROBE_FLAGS", b, 64) > 0) {
            sd.Flags = (UINT)wcstoul(b, nullptr, 0);
            dbgLog("probe swapchain flags forced to 0x%x", sd.Flags);
        }
        if (GetEnvironmentVariableW(L"DX12_FG_PROBE_SCALING", b, 64) > 0) {
            sd.Scaling = (DXGI_SCALING)wcstoul(b, nullptr, 0);
            dbgLog("probe swapchain scaling forced to %d", (int)sd.Scaling);
        }
        if (GetEnvironmentVariableW(L"DX12_FG_PROBE_FMT", b, 64) > 0) {
            sd.Format = (DXGI_FORMAT)wcstoul(b, nullptr, 0);
            dbgLog("probe swapchain format forced to %d", (int)sd.Format);
        }
        if (GetEnvironmentVariableW(L"DX12_FG_PROBE_EFFECT", b, 64) > 0) {
            sd.SwapEffect = (DXGI_SWAP_EFFECT)wcstoul(b, nullptr, 0);
            dbgLog("probe swapchain effect forced to %d", (int)sd.SwapEffect);
        }
    }
    ComPtr<IDCompositionDevice> dcompDev;
    ComPtr<IDCompositionTarget> dcompTarget;
    ComPtr<IDCompositionVisual> dcompVisual;
    if (compositionMode) {
        HMODULE dcomp = LoadLibraryW(L"dcomp.dll");
        auto createDevice = dcomp
            ? (HRESULT(WINAPI*)(IUnknown*, REFIID, void**))GetProcAddress(dcomp, "DCompositionCreateDevice")
            : nullptr;
        if (!createDevice) { dbgLog("probe FAIL dcomp unavailable"); return 15; }
        if (FAILED(createDevice(nullptr, __uuidof(IDCompositionDevice), (void**)&dcompDev))) {
            dbgLog("probe FAIL DCompositionCreateDevice"); return 15;
        }
        if (FAILED(dcompDev->CreateTargetForHwnd(hwnd, TRUE, &dcompTarget))) {
            dbgLog("probe FAIL CreateTargetForHwnd"); return 15;
        }
        if (FAILED(dcompDev->CreateVisual(&dcompVisual))) { dbgLog("probe FAIL CreateVisual"); return 15; }
        if (FAILED(dcompTarget->SetRoot(dcompVisual.Get()))) { dbgLog("probe FAIL SetRoot"); return 15; }
        ComPtr<IDXGISwapChain1> sc1;
        hr = factory2->CreateSwapChainForComposition(dc.queue.Get(), &sd, nullptr, &sc1);
        if (FAILED(hr)) { dbgLog("probe FAIL CreateSwapChainForComposition hr=0x%08x", (unsigned)hr); return 16; }
        if (FAILED(sc1.As(&swapchain))) { dbgLog("probe FAIL swapchain4(comp)"); return 16; }
        dcompVisual->SetContent(swapchain.Get());
        dcompDev->Commit();
    } else if (strategy != 5 && strategy != 6) {
        ComPtr<IDXGISwapChain1> sc1;
        hr = factory2->CreateSwapChainForHwnd(dc.queue.Get(), hwnd, &sd, nullptr, nullptr, &sc1);
        if (FAILED(hr)) { dbgLog("probe FAIL CreateSwapChainForHwnd hr=0x%08x", (unsigned)hr); return 16; }
        if (FAILED(sc1.As(&swapchain))) { dbgLog("probe FAIL swapchain4(hwnd)"); return 16; }
    }
    dbgLog("probe swapchain created mode=%s %ux%u (strategy=%d, ours=%d, hdr=%d)", modeName,
        kDisplayW, kDisplayH, strategy, swapchain ? 1 : 0, (int)probeHdr);

    // ---- 用真实路径包装（同一个函数，与实际游戏完全一致）----
    const uint32_t probeCtxFmt = probeHdr
        ? FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM
        : FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM;
    Dx12Surface probeSurface;
    probeSurface.width = kDisplayW;
    probeSurface.height = kDisplayH;
    probeSurface.format = sd.Format;
    probeSurface.hdr = probeHdr;
    probeSurface.presentMode = 2;
    ComPtr<IDXGISwapChain3> sc3;
    if (strategy == 6) {
        // HDR10 FG：走生产路径（amdFgCreateSwapchainForHwnd）—— 它按 s->hdr 用
        // R10G10B10A2 创建 FI swapchain 并设置 PQ/P2020 色彩空间。
        probeSurface.hwnd = (uintptr_t)hwnd;
        amdFgSetConfig(true);
        std::string hdrErr;
        if (!amdFgCreateSwapchainForHwnd(&probeSurface, factory.Get(), dc.queue.Get(),
                kDisplayW, kDisplayH, hdrErr)) {
            dbgLog("probe: HDR FI swapchain FAILED (%s)", hdrErr.c_str());
            return 20;
        }
        dbgLog("probe: HDR FI swapchain via production path: fmt=%d hdr=%d fgWrapped=%d",
            (int)probeSurface.format, (int)probeSurface.hdr, (int)probeSurface.fgWrapped);
        if (!amdFgEnsureContext(kDisplayW, kDisplayH, kRenderW, kRenderH,
                probeCtxFmt, err)) {
            dbgLog("probe: HDR CONTEXT FAILED (%s)", err.c_str());
            return 23;
        }
    } else if (strategy == 5) {
        // 由 FFX 自己创建 FrameInterpolationSwapChain（ForHwnd 变体）。
        FgDescs* d = ensureDescs();
        if (!d) { dbgLog("probe FAIL ensureDescs"); return 17; }
        d->inout = nullptr;
        d->scVersion.header.type =
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12;
        d->scVersion.header.pNext = nullptr;
        d->scVersion.version = FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION;
        d->forHwnd.header.type =
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12;
        d->forHwnd.header.pNext = &d->scVersion.header;
        d->forHwnd.swapchain = &d->inout;
        d->forHwnd.hwnd = hwnd;
        d->forHwnd.desc = &sd;
        d->forHwnd.fullscreenDesc = nullptr;
        d->forHwnd.dxgiFactory = factory.Get();
        d->forHwnd.gameQueue = dc.queue.Get();
        ffxContext sc = nullptr;
        const uint32_t rc = gApi.createContext(&sc, &d->forHwnd.header, nullptr);
        if (rc != FFX_API_RETURN_OK || !d->inout) {
            dbgLog("probe: FOR-HWND CREATE FAILED (%s) inout=%p", returnCodeText(rc),
                (void*)d->inout);
            dumpDebugMessages("forhwnd-fail");
            return 20;
        }
        gScContext = sc;
        gWrappedSc = d->inout;
        dbgLog("probe: FFX created FI swapchain via ForHwnd: %p (ctx=%p)",
            (void*)d->inout, (void*)sc);
        if (FAILED(d->inout->QueryInterface(IID_PPV_ARGS(&sc3)))) {
            dbgLog("probe FAIL forhwnd swapchain3");
            return 17;
        }
        probeSurface.swapChain = sc3;
        probeSurface.fgWrapped = true;
        probeSurface.hwnd = (uintptr_t)hwnd;
        amdFgSetConfig(true);
        if (!amdFgEnsureContext(kDisplayW, kDisplayH, kRenderW, kRenderH,
                probeCtxFmt, err)) {
            dbgLog("probe: CONTEXT FAILED after ForHwnd (%s)", err.c_str());
            return 23;
        }
    } else {
    if (FAILED(swapchain.As(&sc3))) { dbgLog("probe FAIL swapchain3"); return 17; }
    probeSurface.swapChain = sc3;
    probeSurface.compositionMode = compositionMode;
    probeSurface.dcompDevice = dcompDev;
    probeSurface.dcompTarget = dcompTarget;
    probeSurface.dcompVisual = dcompVisual;
    probeSurface.hwnd = (uintptr_t)hwnd;

    amdFgSetConfig(true);
    std::string wrapErr;
    if (strategy == 2) {
        if (!amdFgEnsureContext(kDisplayW, kDisplayH, kRenderW, kRenderH,
                probeCtxFmt, err)) {
            dbgLog("probe: CONTEXT-BEFORE-WRAP FAILED (%s)", err.c_str());
            return 23;
        }
        dbgLog("probe: context created before wrap (strategy 2)");
    }
    if (!amdFgWrapSwapchain(&probeSurface, dc.queue.Get(), wrapErr)) {
        dbgLog("probe: WRAP FAILED (%s) — mode=%s strategy=%d unsupported",
            wrapErr.c_str(), modeName, strategy);
        dumpDebugMessages("wrap-fail");
        return 20;
    }
    if (compositionMode) {
        // 包装后 visual 内容必须指向新的 swapchain。
        dcompVisual->SetContent(probeSurface.swapChain.Get());
        dcompDev->Commit();
    }
    dbgLog("probe: wrap ok mode=%s", modeName);
    }

    // ---- back buffers ----
    UINT bbCount = 0;
    {
        DXGI_SWAP_CHAIN_DESC1 wsd{};
        if (SUCCEEDED(probeSurface.swapChain->GetDesc1(&wsd))) bbCount = wsd.BufferCount;
    }
    if (bbCount == 0 || bbCount > 16) bbCount = 4;
    std::vector<ComPtr<ID3D12Resource>> backBuffers(bbCount);
    // RTV heap
    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
    hd.NumDescriptors = bbCount;
    ComPtr<ID3D12DescriptorHeap> rtvHeap;
    if (FAILED(dc.device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&rtvHeap)))) {
        dbgLog("probe FAIL rtv heap");
        return 21;
    }
    const UINT rtvInc = dc.device->GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
    std::vector<D3D12_CPU_DESCRIPTOR_HANDLE> rtvs(bbCount);
    for (UINT i = 0; i < bbCount; ++i) {
        hr = probeSurface.swapChain->GetBuffer(i, IID_PPV_ARGS(&backBuffers[i]));
        if (FAILED(hr)) { dbgLog("probe FAIL GetBuffer(%u) hr=0x%08x", i, (unsigned)hr); return 22; }
        D3D12_CPU_DESCRIPTOR_HANDLE rtv = rtvHeap->GetCPUDescriptorHandleForHeapStart();
        rtv.ptr += (SIZE_T)i * rtvInc;
        rtvs[i] = rtv;
        dc.device->CreateRenderTargetView(backBuffers[i].Get(), nullptr, rtv);
    }
    dbgLog("probe: %u back buffers acquired from wrapped swapchain", bbCount);

    // ---- FG context ----
    if (!amdFgEnsureContext(kDisplayW, kDisplayH, kRenderW, kRenderH,
            probeCtxFmt, err)) {
        dbgLog("probe: CONTEXT FAILED (%s)", err.c_str());
        return 23;
    }
    dbgLog("probe: context ok");

    // ---- 输入纹理（UAV 必须带 ALLOW_UNORDERED_ACCESS，Hazard 2）----
    ProbeTexture depth, mv, hud;
    if (!probeCreateTex(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, kRenderW, kRenderH,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, depth, err)) {
        dbgLog("probe FAIL depth tex: %s", err.c_str()); return 24;
    }
    if (!probeCreateTex(dc.device.Get(), DXGI_FORMAT_R16G16_FLOAT, kRenderW, kRenderH,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, mv, err)) {
        dbgLog("probe FAIL mv tex: %s", err.c_str()); return 24;
    }
    if (!probeCreateTex(dc.device.Get(), DXGI_FORMAT_R8G8B8A8_UNORM, kDisplayW, kDisplayH,
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            hud, err)) {
        dbgLog("probe FAIL hud tex: %s", err.c_str()); return 24;
    }
    gProbeInputs.depth = depth.resource.Get();
    gProbeInputs.mv = mv.resource.Get();
    gProbeInputs.renderW = kRenderW;
    gProbeInputs.renderH = kRenderH;

    // 探针也要走一次 HUD shadow copy：否则 presentCallback 里的 HUD 合成
    // （HDR 下是 psoHdrHud + PQ）永远不会被触发，hudDraws 恒为 0。
    // Dx12Object 只是资源句柄的包装；这里用栈对象指向探针的 HUD 纹理。
    Dx12Object probeHudObj;
    probeHudObj.kind = Dx12Object::Kind::Texture;
    probeHudObj.resource = hud.resource;
    probeHudObj.dxgiFormat = DXGI_FORMAT_R8G8B8A8_UNORM;

    // HUD 纹理内容：左上角一块不透明绿色，其余全透明（验证 UI 合成是否上屏）。
    {
        CommandContext* c = createCommandEncoder(err);
        if (!c) { dbgLog("probe FAIL encoder: %s", err.c_str()); return 25; }
        if (!beginCommandList(c, err)) { dbgLog("probe FAIL begin: %s", err.c_str()); return 25; }
        transitionTo(c, hud.resource.Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_RENDER_TARGET);
        D3D12_CPU_DESCRIPTOR_HANDLE hudRtv = rtvHeap->GetCPUDescriptorHandleForHeapStart();
        // 单独为 HUD 建一个 RTV（复用堆尾不安全的做法：直接建一个临时堆）
        D3D12_DESCRIPTOR_HEAP_DESC hhd{};
        hhd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
        hhd.NumDescriptors = 1;
        ComPtr<ID3D12DescriptorHeap> hudHeap;
        if (FAILED(dc.device->CreateDescriptorHeap(&hhd, IID_PPV_ARGS(&hudHeap)))) {
            dbgLog("probe FAIL hud rtv heap"); return 25;
        }
        hudRtv = hudHeap->GetCPUDescriptorHandleForHeapStart();
        dc.device->CreateRenderTargetView(hud.resource.Get(), nullptr, hudRtv);
        float clear[4] = {0.0f, 0.0f, 0.0f, 0.0f};
        c->commandList->ClearRenderTargetView(hudRtv, clear, 0, nullptr);
        transitionTo(c, hud.resource.Get(), D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COMMON);
        if (!endCommandList(c, err)) { dbgLog("probe FAIL end: %s", err.c_str()); return 25; }
        submitCommandList(c, err);
    }
    amdFgSetHudTexture((uintptr_t)hud.resource.Get(), kDisplayW, kDisplayH);

    // ---- å¸§å¾ªçŽ¯ ----
    CommandContext* enc = createCommandEncoder(err);
    if (!enc) { dbgLog("probe FAIL encoder2: %s", err.c_str()); return 25; }
    LARGE_INTEGER freq{}, start{};
    QueryPerformanceFrequency(&freq);
    QueryPerformanceCounter(&start);
    int presents = 0;
    int presentFail = 0;
    for (int i = 0; i < frameCount; ++i) {
        if (!beginCommandList(enc, err)) { dbgLog("probe FAIL begin(f%d): %s", i, err.c_str()); return 26; }
        const UINT idx = probeSurface.swapChain->GetCurrentBackBufferIndex();
        if (idx >= bbCount) { dbgLog("probe FAIL bbidx=%u/%u", idx, bbCount); return 26; }
        transitionTo(enc, backBuffers[idx].Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_RENDER_TARGET);
        const float t = (float)i / 60.0f;
        float color[4] = {0.5f + 0.5f * std::sin(t), 0.3f, 0.6f, 1.0f};
        enc->commandList->ClearRenderTargetView(rtvs[idx], color, 0, nullptr);
        transitionTo(enc, backBuffers[idx].Get(), D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_PRESENT);
        amdFgPrepare(enc, &probeSurface, err);
        {
            std::string hudErr;
            amdFgHudShadowCopy(enc, &probeHudObj, hudErr);
        }
        if (!endCommandList(enc, err)) { dbgLog("probe FAIL end(f%d): %s", i, err.c_str()); return 26; }
        submitCommandList(enc, err);
        const HRESULT phr = probeSurface.swapChain->Present(1, 0);
        if (SUCCEEDED(phr)) ++presents;
        else {
            ++presentFail;
            if (presentFail <= 3) dbgLog("probe present FAILED hr=0x%08x (frame %d)", (unsigned)phr, i);
        }
        if (i == 2) {
            dbgLog("probe: first frames ok (present #%d)", presents);
        }
    }
    LARGE_INTEGER end{};
    QueryPerformanceCounter(&end);
    const double secs = (double)(end.QuadPart - start.QuadPart) / (double)freq.QuadPart;
    dbgLog("probe summary mode=%s: rendered=%d presented_calls=%d presentFail=%d in %.2fs "
           "(%.1f present-calls/s) — %s", modeName, frameCount, presents, presentFail, secs,
        secs > 0 ? presents / secs : 0.0, amdFgStatsLine().c_str());

    gProbeInputs = ProbeInputs{};
    amdFgShutdown();
    dbgLog("=== probe done mode=%s ===", modeName);
    return 0;
}

}  // namespace

int amdFgProbeStandalone(int strategy) {
    if (strategy >= 0) {
        const bool composition = (strategy == 3);
        const int rc = probeRun(composition, composition ? 60 : 180, strategy);
        dbgLog("probe final: strategy=%d -> %d", strategy, rc);
        return rc;
    }
    // 未指定策略：依次跑 0（hwnd）与 3（composition），任一失败即返回。
    const int rcHwnd = probeRun(false, 180, 0);
    if (rcHwnd != 0) return rcHwnd;
    const int rcComp = probeRun(true, 60, 3);
    dbgLog("probe final: hwnd=%d composition=%d", rcHwnd, rcComp);
    return rcHwnd;
}

}  // namespace dx12mc

// 供独立宿主程序（不加载 JVM）调用的探针入口。strategy < 0 表示自动跑两条路径。
extern "C" __declspec(dllexport) int dx12AmdFgProbeStandalone(int strategy) {
    return dx12mc::amdFgProbeStandalone(strategy);
}
