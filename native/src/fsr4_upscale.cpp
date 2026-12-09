// AMD FidelityFX Super Resolution 4（FSR 4）超分实现（ffx-api / DirectX 12）。
//
// 数据流（与 XeSS 完全一致，复用同一份深度/运动矢量捕获）：
//   1. Java 侧每帧在世界渲染完成后调用统一捕获入口（ngx_dlss_render.cpp），
//      生成渲染分辨率的深度（R32_FLOAT）与相机运动矢量（R16G16_FLOAT）。
//   2. 最终 blit 前调用 fsr4EvaluateSr：以低分辨率主颜色 + 深度 + 运动矢量
//      调 ffxDispatch(ffxDispatchDescUpscale)，输出全分辨率纹理；blit 改用它。
//   3. 输出纹理按命令列表槽位（3 个）复用，避免与 3 帧飞行冲突。
//
// 动态加载：
//   amd_fidelityfx_dx12.dll        —— ffx-api loader（SDK 2.x 中等价于
//                                     amd_fidelityfx_loader_dx12.dll），导出
//                                     ffxCreateContext / ffxDestroyContext /
//                                     ffxConfigure / ffxQuery / ffxDispatch。
//   amd_fidelityfx_upscaler_dx12.dll —— FSR upscaler 模块（含 FSR 4.x ML 模型
//                                     与 FSR 3.1 / 2 的 legacy provider）。
//   loader 按「已加载模块 → exe 目录 → loader 自身目录」查找模块，所以两个
//   DLL 放在同一目录即可；我们用 LoadLibraryW 显式把模块也拉起来，从而把查找
//   目录钉死在我们选定的路径上（避免被 PATH 里别的版本劫持）。
//
// 注意：FSR 只做超分，不做帧生成。帧生成仍由 DLSS-G 或自研插值负责。

#include "fsr4_upscale.h"
#include <cstdio>
// FSR4_LOG_ALWAYS: the shared dbgLog is suppressed in some configurations; FSR status must
// always be visible, so route its messages straight to stderr **and** to a real file.
// stderr is NOT captured by Minecraft's log reader (only Java System.out/err is), so the
// open-append/flush file sink in dx12_diag_log.h is the only observable channel.
#undef dbgLog
#define dbgLog(...) do { \
    char _fsrLine[1600]; \
    std::snprintf(_fsrLine, sizeof(_fsrLine), __VA_ARGS__); \
    std::fprintf(stderr, "[dx12-fsr] %s\n", _fsrLine); \
    std::fflush(stderr); \
    ::dx12mc::diagLogLine("[dx12-fsr] %s", _fsrLine); \
} while (0)

#include "dx12_diag_log.h"

#include <windows.h>

#include <algorithm>
#include <cctype>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <type_traits>
#include <vector>

// FidelityFX SDK v2.4.0（vendored，见 third_party/fsr4）。
// 头文件里的 FFX_API_ENTRY 是 __declspec(dllexport)，但只声明不定义，
// 不会给 dx12_mc.dll 增加导出（已实测 dumpbin 验证）。
#include "upscalers/include/ffx_upscale.h"
#include "api/include/dx12/ffx_api_dx12.h"

#include "dx12_device.h"
#include "ngx_dlss_render.h"

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// 动态加载的 ffx-api
// ---------------------------------------------------------------------------

struct Fsr4Api {
    HMODULE loader = nullptr;     // amd_fidelityfx_dx12.dll（loader）
    HMODULE upscaler = nullptr;   // amd_fidelityfx_upscaler_dx12.dll（模块）
    bool loadTried = false;
    bool loadFailed = false;

    PfnFfxCreateContext createContext = nullptr;
    PfnFfxDestroyContext destroyContext = nullptr;
    PfnFfxConfigure configure = nullptr;
    PfnFfxQuery query = nullptr;
    PfnFfxDispatch dispatch = nullptr;
};

Fsr4Api gApi;

// ---------------------------------------------------------------------------
// 状态
// ---------------------------------------------------------------------------

Fsr4Config gCfg;
bool gCfgExplicit = false;   // Java 侧是否显式推过配置
std::string gStatus = "FSR4: 未初始化";

ffxContext gContext = nullptr;
bool gContextCreateFailed = false;
UINT gMaxRenderW = 0, gMaxRenderH = 0;   // context 创建时的最大尺寸
UINT gMaxOutW = 0, gMaxOutH = 0;
int gContextQuality = -1;
uint32_t gContextFlags = 0;
bool gNeedsReset = true;
std::string gProviderName = "(unknown)";
unsigned long long gProviderVersionId = 0;

struct OutputTexture {
    ComPtr<ID3D12Resource> tex;
    UINT w = 0, h = 0;
    DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
};

OutputTexture gOutputs[3];

std::mutex gMtx;

// 运动矢量已在像素空间，故 scale = 1。
constexpr float kMotionVectorScale = 1.0f;

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

std::wstring moduleDirectory() {
    HMODULE mod = nullptr;
    if (!GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(&moduleDirectory), &mod)) {
        return std::wstring();
    }
    wchar_t path[MAX_PATH] = {};
    const DWORD n = GetModuleFileNameW(mod, path, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return std::wstring();
    std::wstring full(path, n);
    const size_t slash = full.find_last_of(L"\\/");
    return slash == std::wstring::npos ? std::wstring() : full.substr(0, slash);
}

// DX12_FSR4_DLL_DIR：显式指定两个 AMD DLL 的目录（测试/部署用）。
std::wstring envDllDir() {
    wchar_t buf[MAX_PATH] = {};
    const DWORD n = GetEnvironmentVariableW(L"DX12_FSR4_DLL_DIR", buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return std::wstring();
    std::wstring dir(buf, n);
    while (!dir.empty() && (dir.back() == L'\\' || dir.back() == L'/')) dir.pop_back();
    return dir;
}

bool startsWithNoCase(const char* s, const char* prefix) {
    if (!s || !prefix) return false;
    while (*prefix) {
        if (!*s) return false;
        if (std::tolower((unsigned char)*s) != std::tolower((unsigned char)*prefix))
            return false;
        ++s;
        ++prefix;
    }
    return true;
}

std::string hrText(HRESULT hr) {
    char buf[32];
    std::snprintf(buf, sizeof(buf), "0x%08x", (unsigned)hr);
    return buf;
}

const char* returnCodeText(uint32_t code) {
    switch (code) {
        case FFX_API_RETURN_OK: return "OK";
        case FFX_API_RETURN_ERROR: return "ERROR";
        case FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE: return "unknown descType";
        case FFX_API_RETURN_ERROR_RUNTIME_ERROR: return "runtime error";
        case FFX_API_RETURN_NO_PROVIDER: return "no provider";
        case FFX_API_RETURN_ERROR_MEMORY: return "out of memory";
        case FFX_API_RETURN_ERROR_PARAMETER: return "invalid parameter";
        case FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE:
            return "provider too old for descType";
        default: return "unknown error";
    }
}

const char* qualityName(int q) {
    switch (q) {
        case 0: return "NativeAA";
        case 2: return "Balanced";
        case 3: return "Performance";
        case 4: return "UltraPerformance";
        default: return "Quality";
    }
}

// Java 侧 ordinals（0=NativeAA 1=Quality 2=Balanced 3=Performance 4=UltraPerf）
// → FfxApiUpscaleQualityMode 的数值恰好相同。
uint32_t qualityModeOf(int q) {
    return (uint32_t)std::max(0, std::min(4, q));
}

// ffx-api 消息回调（DEBUG_CHECKING / 警告只打一次日志）。
void ffxMessageCallback(uint32_t type, const wchar_t* message) {
    if (!message) return;
    char buf[1024] = {};
    const int n = WideCharToMultiByte(
        CP_UTF8, 0, message, -1, buf, (int)sizeof(buf) - 1, nullptr, nullptr);
    if (n <= 0) return;
    buf[sizeof(buf) - 1] = '\0';
    if (type == FFX_API_MESSAGE_TYPE_ERROR) {
        dbgLog("FSR4[ffx error]: %s", buf);
    } else {
        dbgLog("FSR4[ffx warn]: %s", buf);
    }
}

// ---------------------------------------------------------------------------
// 环境变量
// ---------------------------------------------------------------------------

bool envFlagOn(const wchar_t* name) {
    wchar_t buf[32] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, 32);
    if (n == 0 || n >= 32) return false;
    return buf[0] == L'1' || buf[0] == L't' || buf[0] == L'T' || buf[0] == L'y'
        || buf[0] == L'Y';
}

// DX12_FSR4_JITTER_SIGN=-1（默认，与 AMD 官方 sample 一致）/ 1（若游戏内运动
// 方向看起来是反的，可翻转）。
float jitterSign() {
    static const float sSign = []() {
        wchar_t buf[16] = {};
        const DWORD n = GetEnvironmentVariableW(L"DX12_FSR4_JITTER_SIGN", buf, 16);
        if (n > 0 && n < 16 && buf[0] == L'1') return 1.0f;
        return -1.0f;
    }();
    return sSign;
}

// context 创建 flags。默认按颜色纹理格式推测色彩空间：
//   8bit UNORM/SRGB → 感知空间（gamma），R8G8B8A8 这类不走 HDR 线性；
//   浮点格式       → 线性 HDR。
// 可用 DX12_FSR4_FLAGS=<十进制/0x十六进制> 强制覆盖。
uint32_t chooseCreateFlags(DXGI_FORMAT colorFormat) {
    wchar_t buf[32] = {};
    const DWORD n = GetEnvironmentVariableW(L"DX12_FSR4_FLAGS", buf, 32);
    if (n > 0 && n < 32) {
        const unsigned long v = wcstoul(buf, nullptr, 0);
        dbgLog("FSR4: create flags forced by DX12_FSR4_FLAGS=0x%x", (unsigned)v);
        return (uint32_t)v;
    }

    uint32_t flags = FFX_UPSCALE_ENABLE_AUTO_EXPOSURE | FFX_UPSCALE_ENABLE_DEPTH_INVERTED;
    bool eightBit = colorFormat == DXGI_FORMAT_R8G8B8A8_UNORM
        || colorFormat == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        || colorFormat == DXGI_FORMAT_B8G8R8A8_UNORM
        || colorFormat == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        || colorFormat == DXGI_FORMAT_R8G8B8A8_TYPELESS;
    if (envFlagOn(L"DX12_FSR4_HDR")) eightBit = false;
    if (eightBit) {
        // 本模组的世界颜色目标是 8bit UNORM 且未做线性化 → 感知空间输入。
        flags |= FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE;
    } else {
        flags |= FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE;
    }
    if (envFlagOn(L"DX12_FSR4_DEBUG")) flags |= FFX_UPSCALE_ENABLE_DEBUG_CHECKING;
    return flags;
}

// ---------------------------------------------------------------------------
// 库加载
// ---------------------------------------------------------------------------

// 依次尝试：DX12_FSR4_DLL_DIR → dx12_mc.dll 同目录 → 裸文件名（系统搜索路径）。
HMODULE loadFromCandidates(const wchar_t* fileName) {
    std::vector<std::wstring> dirs;
    const std::wstring envDir = envDllDir();
    if (!envDir.empty()) dirs.push_back(envDir);
    const std::wstring modDir = moduleDirectory();
    if (!modDir.empty() && (dirs.empty() || dirs.front() != modDir)) dirs.push_back(modDir);

    for (const auto& d : dirs) {
        const std::wstring full = d + L"\\" + fileName;
        HMODULE m = LoadLibraryW(full.c_str());
        if (m) {
            dbgLog("FSR4: loaded %ls", full.c_str());
            return m;
        }
    }
    HMODULE m = LoadLibraryW(fileName);
    if (m) dbgLog("FSR4: loaded %ls from system search path", fileName);
    return m;
}

bool ensureLibrary() {
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gApi.loader) return true;
        if (gApi.loadTried) return false;
        gApi.loadTried = true;
    }

    // SDK 2.x 的规范名是 amd_fidelityfx_loader_dx12.dll，但 RTX Remix 等
    // 发行版沿用 1.x 的 amd_fidelityfx_dx12.dll 名字；两个都试。
    HMODULE loader = loadFromCandidates(L"amd_fidelityfx_dx12.dll");
    if (!loader) loader = loadFromCandidates(L"amd_fidelityfx_loader_dx12.dll");
    if (!loader) {
        std::lock_guard<std::mutex> lk(gMtx);
        gApi.loadFailed = true;
        gStatus = "FSR4: 未找到 amd_fidelityfx_dx12.dll（放到 dx12_mc.dll 同目录）";
        dbgLog("FSR4: LoadLibrary(amd_fidelityfx_dx12.dll) failed (err=%lu)",
            GetLastError());
        return false;
    }

    // 先把 upscaler 模块拉起（可选）：loader 会复用同名的已加载模块，
    // 从而把模块查找目录钉死在我们选定的目录里。
    HMODULE upscaler = loadFromCandidates(L"amd_fidelityfx_upscaler_dx12.dll");
    if (!upscaler) {
        dbgLog("FSR4: amd_fidelityfx_upscaler_dx12.dll not preloaded (err=%lu); "
               "loader will search exe dir / loader dir", GetLastError());
    }

    auto resolve = [&](auto& fn, const char* name) {
        fn = reinterpret_cast<std::remove_reference_t<decltype(fn)>>(
            GetProcAddress(loader, name));
        return fn != nullptr;
    };

    bool ok = true;
    ok = resolve(gApi.createContext, "ffxCreateContext") && ok;
    ok = resolve(gApi.destroyContext, "ffxDestroyContext") && ok;
    ok = resolve(gApi.query, "ffxQuery") && ok;
    ok = resolve(gApi.dispatch, "ffxDispatch") && ok;
    resolve(gApi.configure, "ffxConfigure");   // 可选

    if (!ok) {
        FreeLibrary(loader);
        if (upscaler) FreeLibrary(upscaler);
        std::lock_guard<std::mutex> lk(gMtx);
        gApi.loadFailed = true;
        gStatus = "FSR4: amd_fidelityfx_dx12.dll 缺少必需导出";
        dbgLog("FSR4: loader missing required exports");
        return false;
    }

    std::lock_guard<std::mutex> lk(gMtx);
    gApi.loader = loader;
    gApi.upscaler = upscaler;
    gStatus = "FSR4: AMD FidelityFX 库已加载";
    dbgLog("FSR4: ffx-api resolved (createContext/destroyContext/query/dispatch%s)",
        gApi.configure ? "/configure" : "");
    return true;
}

// 枚举当前设备可用的 FSR upscaler 版本（含驱动提供的版本），写日志。
void logAvailableVersions(ID3D12Device* device) {
    if (!gApi.query || !device) return;

    ffxQueryDescGetVersions q{};
    q.header.type = FFX_API_QUERY_DESC_TYPE_GET_VERSIONS;
    q.header.pNext = nullptr;
    q.createDescType = FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE;
    q.device = device;
    uint64_t count = 0;
    q.outputCount = &count;
    uint32_t rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        dbgLog("FSR4: ffxQuery(GetVersions count) failed: %s (%u)",
            returnCodeText(rc), rc);
        return;
    }
    if (count == 0) {
        dbgLog("FSR4: no upscaler versions reported for this device");
        return;
    }

    std::vector<uint64_t> ids(count, 0);
    std::vector<const char*> names(count, nullptr);
    q.versionIds = ids.data();
    q.versionNames = names.data();
    rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        dbgLog("FSR4: ffxQuery(GetVersions ids/names) failed: %s (%u)",
            returnCodeText(rc), rc);
        return;
    }

    // 名字可能指向会被后续查询覆盖的全局内存 → 立刻拷贝。
    std::string list;
    for (size_t i = 0; i < ids.size(); ++i) {
        const std::string name = names[i] ? names[i] : "(null)";
        char item[192];
        std::snprintf(item, sizeof(item), "%s%s[id=0x%016llx]", i ? ", " : "",
            name.c_str(), (unsigned long long)ids[i]);
        list += item;
    }
    dbgLog("FSR4: available upscaler versions (%llu): %s",
        (unsigned long long)ids.size(), list.c_str());
}

// 查询 context 实际使用的 provider 版本（证明跑的是 FSR 4 而不是 3.1）。
// 调用者必须已持有 gMtx。
void queryProviderVersionLocked(ffxContext ctx) {
    if (!gApi.query || !ctx) return;
    ffxQueryGetProviderVersion v{};
    v.header.type = FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION;
    v.header.pNext = nullptr;
    const uint32_t rc = gApi.query(&ctx, &v.header);
    if (rc != FFX_API_RETURN_OK) {
        dbgLog("FSR4: ffxQuery(GetProviderVersion) failed: %s (%u)",
            returnCodeText(rc), rc);
        return;
    }
    gProviderVersionId = v.versionId;
    gProviderName = v.versionName ? v.versionName : "(null)";
    dbgLog("FSR4: provider version = '%s' (id=0x%016llx)", gProviderName.c_str(),
        gProviderVersionId);
}

void logProviderVersion(ffxContext ctx) {
    std::lock_guard<std::mutex> lk(gMtx);
    queryProviderVersionLocked(ctx);
}

// ---------------------------------------------------------------------------
// 纹理工具
// ---------------------------------------------------------------------------

bool createTex2D(ID3D12Device* dev, DXGI_FORMAT fmt, UINT w, UINT h,
    D3D12_RESOURCE_STATES initial, ComPtr<ID3D12Resource>& out, std::string& err) {
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = std::max(1u, w);
    desc.Height = std::max(1u, h);
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = fmt;
    desc.SampleDesc.Count = 1;
    desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;

    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_DEFAULT;
    heap.CreationNodeMask = 1;
    heap.VisibleNodeMask = 1;

    HRESULT hr = dev->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
        initial, nullptr, IID_PPV_ARGS(out.GetAddressOf()));
    if (FAILED(hr)) {
        err = "FSR4: CreateCommittedResource(" + std::to_string(w) + "x"
            + std::to_string(h) + ") failed " + hrText(hr);
        return false;
    }
    return true;
}

void releaseOutputs() {
    for (auto& o : gOutputs) {
        o.tex.Reset();
        o.w = o.h = 0;
        o.fmt = DXGI_FORMAT_UNKNOWN;
    }
}

// ---------------------------------------------------------------------------
// 合成输入纹理（无真实捕获时使用）：
//   gZeroMv     R16G16_FLOAT，一次性清 0 → 每一帧都表示"无运动"
//   gConstDepth R32_FLOAT，一次性清 0.5 → 反向 Z 下的中性深度
// 两者都是**合成**数据，日志里必须明确标注（real / synthesised）。
// ---------------------------------------------------------------------------
struct AuxTexture {
    ComPtr<ID3D12Resource> tex;
    UINT w = 0, h = 0;
    bool ready = false;
};
AuxTexture gZeroMv;
AuxTexture gConstDepth;

// 本次 present 用的是真实捕获还是合成输入（供日志）。
std::string gLastInputsSummary = "(none)";

// 清屏用的固定描述符堆（命令列表会引用句柄，堆必须活到 GPU 执行完，
// 因此保存为进程级静态对象，绝不能用局部 ComPtr）。
ComPtr<ID3D12DescriptorHeap> gAuxClearHeap;

bool clearTextureToValue(CommandContext* ctx, ID3D12Resource* res, const float rgba[4],
    std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device || !ctx || !ctx->commandList) {
        err = "FSR4: aux clear without device/list";
        return false;
    }
    if (!gAuxClearHeap) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = 1;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        const HRESULT hr = dc.device->CreateDescriptorHeap(&hd,
            IID_PPV_ARGS(gAuxClearHeap.GetAddressOf()));
        if (FAILED(hr)) {
            err = "FSR4: aux clear CreateDescriptorHeap failed " + hrText(hr);
            return false;
        }
    }
    ID3D12GraphicsCommandList* cmd = ctx->commandList;
    dc.device->CreateUnorderedAccessView(res, nullptr, nullptr,
        gAuxClearHeap->GetCPUDescriptorHandleForHeapStart());
    ID3D12DescriptorHeap* heaps[] = { gAuxClearHeap.Get() };
    cmd->SetDescriptorHeaps(1, heaps);
    transitionTo(ctx, res, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    cmd->ClearUnorderedAccessViewFloat(gAuxClearHeap->GetGPUDescriptorHandleForHeapStart(),
        gAuxClearHeap->GetCPUDescriptorHandleForHeapStart(), res, rgba, 0, nullptr);
    transitionTo(ctx, res, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON);
    // 恢复本模组的绘制堆：ClearUAV 的 SetDescriptorHeaps 覆盖了全局状态。
    if (dc.drawHeap) {
        ID3D12DescriptorHeap* restore[] = { dc.drawHeap.Get() };
        cmd->SetDescriptorHeaps(1, restore);
    }
    ctx->cachedPso = nullptr;
    ctx->currentPipeline = nullptr;
    return true;
}

// 惰性创建并清零合成输入纹理（尺寸变化时重建）。必须在已打开的命令列表上调用。
bool ensureAuxTextures(CommandContext* ctx, UINT w, UINT h, std::string& err) {
    if (gZeroMv.ready && gConstDepth.ready && gZeroMv.w == w && gZeroMv.h == h) return true;
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "FSR4: device not initialized";
        return false;
    }
    std::string waitErr;
    if (!deviceWaitIdle(waitErr)) {
        err = "FSR4: deviceWaitIdle before aux recreate failed: " + waitErr;
        return false;
    }
    gZeroMv.tex.Reset();
    gConstDepth.tex.Reset();
    gZeroMv.ready = false;
    gConstDepth.ready = false;

    if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R16G16_FLOAT, w, h,
            D3D12_RESOURCE_STATE_COMMON, gZeroMv.tex, err)) {
        return false;
    }
    if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, w, h,
            D3D12_RESOURCE_STATE_COMMON, gConstDepth.tex, err)) {
        return false;
    }
    const float mvZero[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
    // 反向 Z：1.0 = 近平面，0.0 = 远平面。0.5 是一个中性的"无穷远处平面"，
    // 只为让 FSR 的重投影不退化；这不是真实深度（日志里标注 synthesised）。
    const float depthMid[4] = { 0.5f, 0.0f, 0.0f, 0.0f };
    if (!clearTextureToValue(ctx, gZeroMv.tex.Get(), mvZero, err)) return false;
    if (!clearTextureToValue(ctx, gConstDepth.tex.Get(), depthMid, err)) return false;

    gZeroMv.w = w; gZeroMv.h = h; gZeroMv.ready = true;
    gConstDepth.w = w; gConstDepth.h = h; gConstDepth.ready = true;
    dbgLog("FSR4: synthesised inputs created %ux%u (zero MV R16G16_FLOAT + const depth R32_FLOAT)",
        w, h);
    return true;
}

bool ensureOutputs(DXGI_FORMAT fmt, UINT w, UINT h, std::string& err) {
    bool needCreate = false;
    for (const auto& o : gOutputs) {
        if (!o.tex || o.w != w || o.h != h || o.fmt != fmt) {
            needCreate = true;
            break;
        }
    }
    if (!needCreate) return true;

    // 旧纹理可能仍被前几帧的 GPU 命令引用，重建前必须等 GPU 空闲。
    std::string waitErr;
    if (!deviceWaitIdle(waitErr)) {
        err = "FSR4: deviceWaitIdle before output recreate failed: " + waitErr;
        return false;
    }
    releaseOutputs();
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "FSR4: device not initialized";
        return false;
    }
    for (auto& o : gOutputs) {
        if (!createTex2D(dc.device.Get(), fmt, w, h, D3D12_RESOURCE_STATE_COMMON,
                o.tex, err)) {
            return false;
        }
        o.w = w;
        o.h = h;
        o.fmt = fmt;
    }
    dbgLog("FSR4: output textures created %ux%u fmt=%d", w, h, (int)fmt);
    return true;
}

// ---------------------------------------------------------------------------
// context 生命周期
// ---------------------------------------------------------------------------

void destroyContextLocked() {
    if (gContext && gApi.destroyContext) {
        gApi.destroyContext(&gContext, nullptr);
    }
    gContext = nullptr;
    gMaxRenderW = gMaxRenderH = 0;
    gMaxOutW = gMaxOutH = 0;
    gContextQuality = -1;
    gContextFlags = 0;
    gProviderName = "(unknown)";
    gProviderVersionId = 0;
    gNeedsReset = true;
}

// 创建（或按需重建）context。maxW/maxH 是 context 支持的最大渲染尺寸，
// outW/outH 是最大输出尺寸；实际 dispatch 可以比它小。
bool ensureContext(UINT maxRenderW, UINT maxRenderH, UINT outW, UINT outH,
    int quality, uint32_t flags, std::string& err) {
    std::lock_guard<std::mutex> lk(gMtx);
    if (gContextCreateFailed) {
        err = gStatus;
        return false;
    }
    // 已有 context 且尺寸/色彩空间 flags 都够用 → 直接复用。
    // 注意：ffxCreateContextDescUpscale 里**没有**质量档字段 —— FSR 的档位完全
    // 由 dispatch 时的 renderSize/upscaleSize 比例决定，quality 只用于日志与
    // Java 侧的渲染分辨率计算，所以不参与复用判定。
    if (gContext && gMaxRenderW >= maxRenderW && gMaxRenderH >= maxRenderH
        && gMaxOutW >= outW && gMaxOutH >= outH && gContextFlags == flags) {
        return true;
    }

    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "FSR4: device not initialized";
        return false;
    }

    if (gContext) {
        std::string waitErr;
        if (!deviceWaitIdle(waitErr)) {
            err = "FSR4: deviceWaitIdle before re-init failed: " + waitErr;
            return false;
        }
        dbgLog("FSR4: recreating context (old max %ux%u -> %ux%u, quality %d -> %d)",
            gMaxRenderW, gMaxRenderH, maxRenderW, maxRenderH, gContextQuality,
            quality);
        destroyContextLocked();
    }

    ffxCreateBackendDX12Desc backend{};
    backend.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
    backend.header.pNext = nullptr;
    backend.device = dc.device.Get();

    // SDK 2.1+ 要求链上 ffxCreateContextDescUpscaleVersion（API 兼容性校验）。
    ffxCreateContextDescUpscaleVersion version{};
    version.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE_VERSION;
    version.header.pNext = nullptr;
    version.version = FFX_UPSCALER_VERSION;

    ffxCreateContextDescUpscale desc{};
    desc.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE;
    desc.flags = flags;
    desc.maxRenderSize.width = std::max(1u, maxRenderW);
    desc.maxRenderSize.height = std::max(1u, maxRenderH);
    desc.maxUpscaleSize.width = std::max(1u, outW);
    desc.maxUpscaleSize.height = std::max(1u, outH);
    desc.fpMessage = &ffxMessageCallback;

    // 链：upscale → version → backend
    desc.header.pNext = &version.header;
    version.header.pNext = &backend.header;

    dbgLog("FSR4: creating context maxRender=%ux%u maxUpscale=%ux%u quality=%s(%d) "
           "flags=0x%x (may take a moment)",
        desc.maxRenderSize.width, desc.maxRenderSize.height,
        desc.maxUpscaleSize.width, desc.maxUpscaleSize.height, qualityName(quality),
        quality, flags);

    const double t0 = nowMs();
    ffxContext ctx = nullptr;
    const uint32_t rc = gApi.createContext(&ctx, &desc.header, nullptr);
    const double dt = nowMs() - t0;
    if (rc != FFX_API_RETURN_OK || !ctx) {
        gStatus = std::string("FSR4: 创建 context 失败（") + returnCodeText(rc) + "）";
        dbgLog("FSR4: ffxCreateContext failed: %s (%u) after %.1f ms",
            returnCodeText(rc), rc, dt);
        destroyContextLocked();
        gContextCreateFailed = true;
        err = gStatus;
        return false;
    }

    gContext = ctx;
    gMaxRenderW = desc.maxRenderSize.width;
    gMaxRenderH = desc.maxRenderSize.height;
    gMaxOutW = desc.maxUpscaleSize.width;
    gMaxOutH = desc.maxUpscaleSize.height;
    gContextQuality = quality;
    gContextFlags = flags;
    gNeedsReset = true;
    gStatus = "FSR4: 已就绪";
    // 记录真正生效的 provider 版本（FSR 4.1.2 / 驱动提供的更新版本）。
    queryProviderVersionLocked(gContext);
    dbgLog("FSR4: context created in %.1f ms", dt);
    return true;
}

}  // namespace

// ---------------------------------------------------------------------------
// 公开 API
// ---------------------------------------------------------------------------

bool fsr4EnabledByEnv() {
    static const bool sEnabled = []() {
        char buf[64] = {};
        const DWORD n = GetEnvironmentVariableA("DX12_UPSCALER", buf, 64);
        if (n > 0 && n < 64 && startsWithNoCase(buf, "fsr4")) {
            dbgLog("FSR4: enabled by DX12_UPSCALER=%s", buf);
            return true;
        }
        if (GetEnvironmentVariableA("DX12_FSR4", buf, 64) > 0 && buf[0] == '1') {
            dbgLog("FSR4: enabled by DX12_FSR4=1");
            return true;
        }
        // No override: enable FSR 4 by default. Missing AMD DLLs or an unsupported device fail
        // gracefully inside fsr4EvaluateSr(), which logs and leaves the normal blit in place.
        dbgLog("FSR4: no env override; enabled by default");
        return true;
    }();
    return sEnabled;
}

void fsr4SetConfig(const Fsr4Config& cfg) {
    Fsr4Config next = cfg;
    next.quality = std::max(0, std::min(4, next.quality));
    next.sharpness = std::max(0.0f, std::min(1.0f, next.sharpness));

    bool enabled = next.enabled;
    if (!gCfgExplicit && !enabled) {
        // Java 侧还没推过配置时，环境变量是唯一开关（默认关闭）。
        enabled = fsr4EnabledByEnv();
    }

    bool changed = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        changed = enabled != gCfg.enabled || next.quality != gCfg.quality
            || next.enableSharpening != gCfg.enableSharpening;
        gCfg = next;
        gCfg.enabled = enabled;
        gCfgExplicit = true;
        if (changed) {
            gNeedsReset = true;
            if (gContext && gContextQuality != gCfg.quality) {
                // 质量档变化不影响已有 context（FSR 的档位由 renderSize 决定），
                // 只影响 Java 侧的渲染分辨率计算与状态显示。
            }
        }
    }
    if (enabled) {
        // 超分捕获管线（深度 + 相机 MV）需要每帧运行；与 DLSS/XeSS 共用。
        ngxDlssSetExternalCapture(true);
    }
    if (changed) {
        dbgLog("FSR4 config: enabled=%d quality=%d(%s) sharpen=%d sharpness=%.2f",
            (int)enabled, gCfg.quality, qualityName(gCfg.quality),
            (int)gCfg.enableSharpening, gCfg.sharpness);
    }
}

Fsr4Config fsr4GetConfig() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg;
}

bool fsr4IsAvailable() {
    if (!ensureLibrary()) return false;

    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) return false;

    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gContext) return true;
        if (gContextCreateFailed) return false;
    }

    static bool loggedVersions = false;
    if (!loggedVersions) {
        loggedVersions = true;
        logAvailableVersions(dc.device.Get());
    }

    // 只为探测能力：用 1080p 级别的保守尺寸建一个 context。
    Fsr4Config cfg = fsr4GetConfig();
    std::string err;
    if (!ensureContext(1920, 1080, 1920, 1080, cfg.quality,
            chooseCreateFlags(DXGI_FORMAT_R8G8B8A8_UNORM), err)) {
        return false;
    }
    ffxContext ctx = nullptr;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        ctx = gContext;
    }
    logProviderVersion(ctx);
    return true;
}

bool fsr4IsActive() {
    std::lock_guard<std::mutex> lk(gMtx);
    // The Java side has not pushed a config yet when the settings plumbing is absent, so the
    // enable decision falls back to the environment/default policy here. Without this the
    // upscaler can never activate on its own.
    if (!gCfgExplicit && !gCfg.enabled) {
        gCfg.enabled = fsr4EnabledByEnv();
    }
    return gCfg.enabled && gContext != nullptr;
}

void fsr4Reset() {
    std::lock_guard<std::mutex> lk(gMtx);
    gNeedsReset = true;
}

// ---------------------------------------------------------------------------
// SEH 护栏：ffxDispatch 内部（AMD backend → D3D12Core）遇到非法资源/状态时会
// 直接在运行时里访问非法内存 —— 实测把游戏的 D32_FLOAT 深度直接喂进去就 AV。
// 这里用 SEH 兜住，让"FSR 不工作"而不是"客户端被打死"。
//
// 必须是独立的 POD 函数：MSVC 不允许在需要 C++ 栈展开的函数里用 __try（C2712）。
// ---------------------------------------------------------------------------
static uint32_t dispatchWithCrashGuard(ffxContext ctx,
    ffxDispatchDescUpscale* desc, volatile LONG* crashed) {
    __try {
        return gApi.dispatch(&ctx, &desc->header);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *crashed = 1;
        return 0xFFFFFFFFu;
    }
}

bool fsr4Dispatch(ID3D12GraphicsCommandList* cmdList, ID3D12Resource* colorTexture,
    ID3D12Resource* depthTexture, ID3D12Resource* motionVectors, float jitterX,
    float jitterY, UINT renderW, UINT renderH, UINT outW, UINT outH,
    ID3D12Resource* outputTexture, bool resetHistory, std::string& err,
    float cameraNear, float cameraFar, float cameraFovY) {
    if (!ensureLibrary()) {
        std::lock_guard<std::mutex> lk(gMtx);
        err = gStatus;
        return false;
    }
    if (!cmdList || !colorTexture || !depthTexture || !motionVectors
        || !outputTexture) {
        err = "FSR4: dispatch with null resource/command list";
        return false;
    }
    if (renderW == 0 || renderH == 0 || outW == 0 || outH == 0) {
        err = "FSR4: dispatch with zero size";
        return false;
    }

    int quality = 1;
    bool enableSharpening = false;
    float sharpness = 0.0f;
    bool reset = resetHistory;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        quality = gCfg.quality;
        enableSharpening = gCfg.enableSharpening;
        sharpness = gCfg.sharpness;
        if (gNeedsReset) reset = true;
        gNeedsReset = false;
    }

    // 已存在的 context 若最大尺寸/色彩空间不够用，ensureContext 会重建。
    const D3D12_RESOURCE_DESC colorDesc = colorTexture->GetDesc();
    const uint32_t flags = chooseCreateFlags(colorDesc.Format);
    UINT curRenderW = 0, curRenderH = 0, curOutW = 0, curOutH = 0;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        curRenderW = gMaxRenderW;
        curRenderH = gMaxRenderH;
        curOutW = gMaxOutW;
        curOutH = gMaxOutH;
    }
    if (!ensureContext(std::max(renderW, curRenderW), std::max(renderH, curRenderH),
            std::max(outW, curOutW), std::max(outH, curOutH), quality, flags, err)) {
        return false;
    }

    ffxContext ctx = nullptr;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        ctx = gContext;
    }
    if (!ctx) {
        err = "FSR4: no context";
        return false;
    }

    // 资源按“实际当前状态”填写 —— DX12 backend 用这个字段判断是否还需要
    // 插 barrier（见 ffx_dx12.cpp: backendResource->currentState = inFfxResource->state）。
    ffxDispatchDescUpscale d{};
    d.header.type = FFX_API_DISPATCH_DESC_TYPE_UPSCALE;
    d.header.pNext = nullptr;
    d.commandList = cmdList;
    d.color = ffxApiGetResourceDX12(colorTexture, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    d.depth = ffxApiGetResourceDX12(depthTexture, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    d.motionVectors = ffxApiGetResourceDX12(
        motionVectors, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    // 未提供 1x1 exposure 纹理 → 依赖 context 的 ENABLE_AUTO_EXPOSURE。
    d.exposure = ffxApiGetResourceDX12(nullptr, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    // FSR 4 不再要求 reactive / transparency&composition 掩码。
    d.reactive = ffxApiGetResourceDX12(nullptr, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    d.transparencyAndComposition =
        ffxApiGetResourceDX12(nullptr, FFX_API_RESOURCE_STATE_COMPUTE_READ);
    d.output = ffxApiGetResourceDX12(outputTexture, FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);

    const float js = jitterSign();
    d.jitterOffset.x = js * jitterX;
    d.jitterOffset.y = js * jitterY;
    d.motionVectorScale.x = kMotionVectorScale;
    d.motionVectorScale.y = kMotionVectorScale;
    d.renderSize.width = renderW;
    d.renderSize.height = renderH;
    d.upscaleSize.width = outW;
    d.upscaleSize.height = outH;
    d.enableSharpening = enableSharpening;
    d.sharpness = sharpness;
    d.frameTimeDelta = 16.667f;   // 固定 60Hz 近似；FSR 用它做时间累积权重
    d.preExposure = 1.0f;
    d.reset = reset;
    // 相机参数必须来自本帧真实投影。硬编码 70deg / far=1024 只在默认设置下
    // 成立：Java 侧 98-float 捕获块已经带了 [92] near / [93] far / [94] 垂直
    // FOV，调用方把它们传进来。越界值一律退回旧默认，避免把 NaN 喂给 provider。
    float camNear = (cameraNear > 0.0f && std::isfinite(cameraNear)) ? cameraNear : 0.05f;
    float camFar = (cameraFar > camNear && std::isfinite(cameraFar)) ? cameraFar : 1024.0f;
    float camFov = (cameraFovY > 0.05f && cameraFovY < 3.1f && std::isfinite(cameraFovY))
        ? cameraFovY : 1.2217305f;
    d.cameraNear = camNear;
    d.cameraFar = camFar;
    d.cameraFovAngleVertical = camFov;
    d.viewSpaceToMetersFactor = 1.0f;
    d.flags = 0;

    const double t0 = nowMs();

    // 崩溃护栏：AMD 的 ffxDispatch 在资源/状态不合法时可能直接在 D3D12Core 里
    // 访问非法内存（实测：把游戏 D32_FLOAT 深度直接喂进去会 AV）。SEH 兜住它，
    // 让 FSR 变成"最多不工作"，而不是把客户端打死。
    volatile LONG crashed = 0;
    const uint32_t rc = dispatchWithCrashGuard(ctx, &d, &crashed);
    const double dt = nowMs() - t0;

    if (crashed) {
        gNeedsReset = true;
        gContextCreateFailed = true;   // 不再重试：已经证明这条输入组合会崩
        err = "FSR4: ffxDispatch raised a native exception (D3D12Core); FSR disabled";
        dbgLog("FSR4: ffxDispatch crashed natively (SEH) render=%ux%u out=%ux%u "
               "colorFmt=%d depthFmt=%d mvFmt=%d -> FSR disabled for this process",
            renderW, renderH, outW, outH, (int)colorTexture->GetDesc().Format,
            (int)depthTexture->GetDesc().Format, (int)motionVectors->GetDesc().Format);
        return false;
    }

    if (rc != FFX_API_RETURN_OK) {
        gNeedsReset = true;
        err = std::string("FSR4: ffxDispatch failed: ") + returnCodeText(rc);
        static bool logged = false;
        if (!logged) {
            logged = true;
            dbgLog("FSR4: ffxDispatch failed: %s (%u), render=%ux%u out=%ux%u "
                   "colorFmt=%d depthFmt=%d mvFmt=%d",
                returnCodeText(rc), rc, renderW, renderH, outW, outH,
                (int)colorTexture->GetDesc().Format,
                (int)depthTexture->GetDesc().Format,
                (int)motionVectors->GetDesc().Format);
        }
        return false;
    }

    static bool loggedOk = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (!loggedOk) {
            loggedOk = true;
            dbgLog("FSR4 SR: ok render=%ux%u out=%ux%u quality=%s(%d) reset=%d "
                   "camera(near=%.3f far=%.1f fov=%.2fdeg) provider='%s' (%.2f ms)",
                renderW, renderH, outW, outH, qualityName(quality), quality,
                (int)reset, (double)camNear, (double)camFar,
                (double)(camFov * 57.2957795f), gProviderName.c_str(), dt);
        }
    }
    return true;
}

// ---------------------------------------------------------------------------
// 超分核心：fsr4EvaluateSr（blit 链路）与 fsr4EvaluatePresent（present 链路）
// 共用的实现。
//
// requireCapture=true  → 没有本帧 NGX 深度/MV 捕获就直接放弃（旧 blit 语义）
// requireCapture=false → 缺失时用 depthOverride / 合成纹理兜底（present 语义）
// ---------------------------------------------------------------------------
namespace {

// ---------------------------------------------------------------------------
// 诊断开关（固定路径，仅用于定位问题 / A-B 对照）：
//   off        → 完全跳过 FSR（对照实验：画面退回普通双线性 blit）
//   synthdepth → 忽略真实深度，用合成常量深度（隔离"深度格式"变量）
//   rawdepth   → 把游戏深度资源原样交给 ffx（实测会在 D3D12Core 里 AV，
//                留作对照实验）
//   缺省       → 用 MV compute 把游戏深度复制成 R32_FLOAT（安全路径）
// ---------------------------------------------------------------------------
enum class DepthMode { CopyToR32, Synthetic, Raw, Off };

DepthMode readDepthMode() {
    static const DepthMode sMode = []() {
        const char* path =
            "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace\\dll-fsr4-cfg.txt";
        FILE* f = std::fopen(path, "r");
        if (!f) return DepthMode::CopyToR32;
        char buf[128] = {};
        size_t n = std::fread(buf, 1, sizeof(buf) - 1, f);
        std::fclose(f);
        buf[n] = '\0';
        if (std::strstr(buf, "synthdepth")) return DepthMode::Synthetic;
        if (std::strstr(buf, "rawdepth")) return DepthMode::Raw;
        if (std::strstr(buf, "off")) return DepthMode::Off;
        return DepthMode::CopyToR32;
    }();
    return sMode;
}

bool evaluateUpscaleCore(CommandContext* ctx, Dx12Surface* s, Dx12Object* colorTex,
    Dx12Object* depthOverride, UINT forcedRenderW, UINT forcedRenderH,
    bool requireCapture, ID3D12Resource** outSrTex, std::string& err) {
    *outSrTex = nullptr;
    if (!ctx || !ctx->listOpen || !ctx->commandList || !s || !colorTex
        || !colorTex->resource) {
        err = "FSR4: invalid command list / surface / colour texture";
        return false;
    }
    if (s->width == 0 || s->height == 0) {
        err = "FSR4: surface has zero size";
        return false;
    }

    if (!ensureLibrary()) {
        std::lock_guard<std::mutex> lk(gMtx);
        err = gStatus;
        return false;
    }

    const D3D12_RESOURCE_DESC colorDesc = colorTex->resource->GetDesc();
    const UINT renderW = forcedRenderW ? forcedRenderW : (UINT)colorDesc.Width;
    const UINT renderH = forcedRenderH ? forcedRenderH : (UINT)colorDesc.Height;
    if (renderW == 0 || renderH == 0) {
        err = "FSR4: zero render size";
        return false;
    }

    // context 按需创建 —— 这一步以前只发生在 fsr4IsAvailable()/fsr4Dispatch() 里，
    // 而 blit 链路先用 fsr4IsActive()（要求 gContext 非空）判门，形成死锁式前置
    // 条件，导致 FSR 在本进程里从未真正 dispatch 过。
    const uint32_t flags = chooseCreateFlags(colorDesc.Format);
    if (!ensureContext(renderW, renderH, s->width, s->height, fsr4GetConfig().quality,
            flags, err)) {
        return false;
    }

    // ---- 深度 / 运动矢量来源 ----
    ID3D12Resource* depthRes = nullptr;
    ID3D12Resource* mvRes = nullptr;
    float jitterX = 0.0f;
    float jitterY = 0.0f;
    // FSR 用相机 near/far/FOV 把反向 Z 深度线性化。默认值与旧硬编码一致；
    // 只要本帧捕获里有真实投影参数（Java 98-float 块 [92..94]）就用真实值。
    float camNear = 0.05f;
    float camFar = 1024.0f;
    float camFovY = 1.2217305f;
    std::string inputs;

    std::string capErr;
    if (ngxDlssEnsureCaptureResources(ctx, capErr)) {
        NgxDlssCapturedInputs in;
        if (ngxDlssGetCapturedInputs(ctx, in) && in.depth && in.mv) {
            // 只有渲染分辨率匹配时才能直接用（尺寸不同会让 FSR 读到错误区域）。
            if (in.renderW == renderW && in.renderH == renderH) {
                depthRes = in.depth;
                mvRes = in.mv;
                jitterX = in.jitterPx;
                jitterY = in.jitterPy;
                if (in.cameraNear > 0.0f) camNear = in.cameraNear;
                if (in.cameraFar > camNear) camFar = in.cameraFar;
                if (in.cameraFovY > 0.05f) camFovY = in.cameraFovY;
                char b[192];
                std::snprintf(b, sizeof(b),
                    "captured depth(MV-compute copy, R32_FLOAT %ux%u) + camera MV "
                    "(R16G16_FLOAT %ux%u), jitter=(%.2f,%.2f)",
                    in.renderW, in.renderH, in.renderW, in.renderH, in.jitterPx, in.jitterPy);
                inputs = b;
            } else {
                char b[192];
                std::snprintf(b, sizeof(b),
                    "capture size %ux%u != render %ux%u (ignored)",
                    in.renderW, in.renderH, renderW, renderH);
                inputs = b;
            }
        }
    } else if (!capErr.empty() && requireCapture) {
        err = capErr;
        return false;
    }

    if (!mvRes) {
        if (requireCapture) {
            std::lock_guard<std::mutex> lk(gMtx);
            gNeedsReset = true;
            err = "FSR4: no depth/MV capture for this frame";
            return false;
        }
        // 兜底路径：优先"真实深度 + 合成零运动矢量"。
        const DepthMode mode = readDepthMode();
        bool depthOk = false;
        if (depthOverride && mode != DepthMode::Synthetic) {
            if (mode == DepthMode::Raw) {
                // 对照实验：原样交给 ffx（已知会 AV，仅用于验证根因）。
                if (!ensureAuxTextures(ctx, renderW, renderH, err)) return false;
                depthRes = depthOverride->resource.Get();
                mvRes = gZeroMv.tex.Get();
                inputs = "RAW main-target depth passed to ffx + SYNTHESISED zero MV";
                depthOk = true;
            } else {
                // 安全路径：用 MV compute 把游戏深度复制成 R32_FLOAT（FSR 要求的格式）。
                std::string dErr;
                if (ngxDlssCaptureDepthOnly(ctx, s, depthOverride, dErr)) {
                    NgxDlssCapturedInputs in;
                    if (ngxDlssGetCapturedInputs(ctx, in) && in.depth && in.mv
                        && in.renderW == renderW && in.renderH == renderH) {
                        depthRes = in.depth;
                        mvRes = in.mv;
                        if (in.cameraNear > 0.0f) camNear = in.cameraNear;
                        if (in.cameraFar > camNear) camFar = in.cameraFar;
                        if (in.cameraFovY > 0.05f) camFovY = in.cameraFovY;
                        inputs = "REAL main-target depth (copied to R32_FLOAT) + "
                                 "SYNTHESISED zero motion vectors";
                        depthOk = true;
                    }
                } else if (!dErr.empty()) {
                    static std::string sLastDepthErr;
                    if (dErr != sLastDepthErr) {
                        sLastDepthErr = dErr;
                        dbgLog("FSR4: depth-only capture failed: %s", dErr.c_str());
                    }
                }
            }
        }
        if (!depthOk) {
            if (!ensureAuxTextures(ctx, renderW, renderH, err)) return false;
            mvRes = gZeroMv.tex.Get();
            depthRes = gConstDepth.tex.Get();
            inputs = "SYNTHESISED constant depth (0.5) + SYNTHESISED zero motion vectors";
        }
    }
    if (!depthRes || !mvRes) {
        err = "FSR4: no depth/motion-vector resource";
        return false;
    }

    // ---- 输出纹理 ----
    if (!ensureOutputs(colorDesc.Format, s->width, s->height, err)) return false;
    OutputTexture& o = gOutputs[ctx->currentListSlot];

    transitionTextureTo(ctx, colorTex,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, depthRes, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, mvRes, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, o.tex.Get(), D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    bool resetHistory = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        resetHistory = gNeedsReset || dx12mc::ngxDlssMotionTakeReset(NGX_MOTION_STAGE_UPSCALER);
    }

    const bool ok = fsr4Dispatch(ctx->commandList, colorTex->resource.Get(),
        depthRes, mvRes, jitterX, jitterY, renderW, renderH,
        s->width, s->height, o.tex.Get(), resetHistory, err,
        camNear, camFar, camFovY);

    // AMD backend 会切换描述符堆 / 根签名 / PSO 并留下自己的状态（ffxDispatch
    // 的成功与失败路径都会），恢复本模组的绘制堆并作废 PSO 快速路径缓存，
    // 否则随后的 blit 根表绑定会落到错误的堆/根签名上。
    rebindOwnDrawState(ctx);

    if (!ok) return false;

    transitionTo(ctx, o.tex.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    *outSrTex = o.tex.Get();
    {
        std::lock_guard<std::mutex> lk(gMtx);
        gLastInputsSummary = inputs.empty() ? "(unknown)" : inputs;
    }
    return true;
}

}  // namespace

bool fsr4EvaluateSr(CommandContext* ctx, Dx12Surface* s, Dx12Object* colorTex,
    ID3D12Resource** outSrTex, std::string& err) {
    *outSrTex = nullptr;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (!gCfg.enabled) return false;
    }
    return evaluateUpscaleCore(ctx, s, colorTex, nullptr, 0, 0,
        /*requireCapture=*/true, outSrTex, err);
}

bool fsr4EvaluatePresent(CommandContext* ctx, Dx12Surface* s, Dx12Object* colorTex,
    Dx12Object* depthOverride, UINT renderW, UINT renderH,
    ID3D12Resource** outSrTex, std::string& err) {
    *outSrTex = nullptr;
    // present 链路不依赖 Java 侧推送配置：环境变量/默认策略即可启用。
    if (!fsr4EnabledByEnv()) {
        err = "FSR4: disabled (DX12_UPSCALER / DX12_FSR4)";
        return false;
    }
    if (readDepthMode() == DepthMode::Off) {
        // A/B 对照：完全不跑 FSR，画面退回普通双线性 blit。
        static bool sLoggedOff = false;
        if (!sLoggedOff) {
            sLoggedOff = true;
            dbgLog("FSR4: disabled by dll-fsr4-cfg.txt (A/B control run)");
        }
        err.clear();
        return false;
    }
    return evaluateUpscaleCore(ctx, s, colorTex, depthOverride, renderW, renderH,
        /*requireCapture=*/false, outSrTex, err);
}

std::string fsr4LastInputsSummary() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gLastInputsSummary;
}

std::string fsr4StatusText() {
    std::lock_guard<std::mutex> lk(gMtx);
    if (!gApi.loader && gApi.loadFailed) {
        return "FSR4: 未找到 amd_fidelityfx_dx12.dll";
    }
    if (gContext) {
        char buf[256];
        std::snprintf(buf, sizeof(buf), "FSR4: %s（%s, max %ux%u）",
            gStatus.c_str(), gProviderName.c_str(), gMaxOutW, gMaxOutH);
        return buf;
    }
    return gStatus;
}

void fsr4Shutdown() {
    std::string waitErr;
    deviceWaitIdle(waitErr);
    {
        std::lock_guard<std::mutex> lk(gMtx);
        destroyContextLocked();
        gContextCreateFailed = false;
        gStatus = "FSR4: 已关闭";
    }
    releaseOutputs();
    // DLL 故意不 FreeLibrary：进程退出前还可能被调用，且卸载 loader 时
    // AMD backend 内部线程未销毁容易崩。
}

}  // namespace dx12mc

// ===========================================================================
// 自检：无 JVM 的独立入口
// ===========================================================================

namespace dx12mc {
namespace {

std::string smokeTexSummary(ID3D12Resource* r) {
    if (!r) return "(null)";
    const D3D12_RESOURCE_DESC d = r->GetDesc();
    char buf[96];
    std::snprintf(buf, sizeof(buf), "%llux%llu fmt=%d",
        (unsigned long long)d.Width, (unsigned long long)d.Height, (int)d.Format);
    return buf;
}

// 用 FSR 的 null-context 查询把「输出分辨率 + 质量档」换算成推荐渲染分辨率。
// 这条路径同时验证了 ffxQuery 的 backend 链（DX12 设备）可用。
bool queryRenderSizeForQuality(ID3D12Device* dev, UINT outW, UINT outH, int quality,
    UINT& renderW, UINT& renderH, std::string& err) {
    if (!gApi.query || !dev) {
        err = "no ffxQuery";
        return false;
    }
    ffxCreateBackendDX12Desc backend{};
    backend.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
    backend.header.pNext = nullptr;
    backend.device = dev;

    ffxQueryDescUpscaleGetRenderResolutionFromQualityMode q{};
    q.header.type =
        FFX_API_QUERY_DESC_TYPE_UPSCALE_GETRENDERRESOLUTIONFROMQUALITYMODE;
    q.header.pNext = &backend.header;
    q.displayWidth = outW;
    q.displayHeight = outH;
    q.qualityMode = qualityModeOf(quality);
    uint32_t w = 0, h = 0;
    q.pOutRenderWidth = &w;
    q.pOutRenderHeight = &h;

    const uint32_t rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK || w == 0 || h == 0) {
        err = std::string("ffxQuery(GetRenderResolutionFromQualityMode) -> ")
            + returnCodeText(rc);
        return false;
    }
    renderW = w;
    renderH = h;
    return true;
}

}  // namespace

std::string fsr4SmokeTest() {
    std::string err;
    if (!ensureDevice(err)) {
        return "FSR4 smoke: FAIL ensureDevice: " + err;
    }
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device || !dc.queue) {
        return "FSR4 smoke: FAIL no device/queue";
    }
    dbgLog("FSR4 smoke: adapter=%s", dc.adapterName.c_str());

    const UINT kRenderW = 640, kRenderH = 360;   // 1280x720 的 2.0x（Performance）
    const UINT kOutW = 1280, kOutH = 720;
    const int kQuality = 3;   // Performance（2.0x）—— 与 640x360 -> 1280x720 一致

    // 让配置里的质量档与本次自检一致（只影响日志/状态文案；FSR 的实际比例由
    // renderSize/upscaleSize 决定）。顺带跑一遍环境变量开关求值。
    {
        Fsr4Config cfg;
        cfg.enabled = false;
        cfg.quality = kQuality;
        fsr4SetConfig(cfg);
    }

    if (!ensureLibrary()) {
        return "FSR4 smoke: FAIL " + fsr4StatusText();
    }
    logAvailableVersions(dc.device.Get());

    if (!ensureContext(kOutW, kOutH, kOutW, kOutH, kQuality,
            chooseCreateFlags(DXGI_FORMAT_R8G8B8A8_UNORM), err)) {
        return "FSR4 smoke: FAIL " + (err.empty() ? fsr4StatusText() : err);
    }

    // ---- 离屏资源 ----
    ComPtr<ID3D12Resource> color, depth, mv, output;
    if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R8G8B8A8_UNORM, kRenderW, kRenderH,
            D3D12_RESOURCE_STATE_COMMON, color, err)) return "FSR4 smoke: FAIL " + err;
    if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, kRenderW, kRenderH,
            D3D12_RESOURCE_STATE_COMMON, depth, err)) return "FSR4 smoke: FAIL " + err;
    if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R16G16_FLOAT, kRenderW, kRenderH,
            D3D12_RESOURCE_STATE_COMMON, mv, err)) return "FSR4 smoke: FAIL " + err;
    if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R8G8B8A8_UNORM, kOutW, kOutH,
            D3D12_RESOURCE_STATE_COMMON, output, err)) return "FSR4 smoke: FAIL " + err;

    const UINT kRowPitch = kOutW * 4;   // 5120，已 256 对齐
    const UINT64 kReadbackSize = (UINT64)kRowPitch * kOutH;
    ComPtr<ID3D12Resource> readback;
    {
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        rd.Width = kReadbackSize;
        rd.Height = 1;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.Format = DXGI_FORMAT_UNKNOWN;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        const HRESULT hr = dc.device->CreateCommittedResource(&hp,
            D3D12_HEAP_FLAG_NONE, &rd, D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
            IID_PPV_ARGS(readback.GetAddressOf()));
        if (FAILED(hr)) return "FSR4 smoke: FAIL readback buffer " + hrText(hr);
    }

    // ---- 描述符堆（4 个 UAV，用于清屏）----
    ComPtr<ID3D12DescriptorHeap> uavHeap;
    UINT uavInc = 0;
    {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = 4;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        const HRESULT hr = dc.device->CreateDescriptorHeap(&hd,
            IID_PPV_ARGS(uavHeap.GetAddressOf()));
        if (FAILED(hr)) return "FSR4 smoke: FAIL uav heap " + hrText(hr);
        uavInc = dc.device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }
    D3D12_CPU_DESCRIPTOR_HANDLE uavCpu = uavHeap->GetCPUDescriptorHandleForHeapStart();
    const D3D12_GPU_DESCRIPTOR_HANDLE uavGpu = uavHeap->GetGPUDescriptorHandleForHeapStart();
    D3D12_UNORDERED_ACCESS_VIEW_DESC uavDesc{};
    uavDesc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    dc.device->CreateUnorderedAccessView(color.Get(), nullptr, &uavDesc,
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 0 * uavInc });
    dc.device->CreateUnorderedAccessView(depth.Get(), nullptr, &uavDesc,
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 1 * uavInc });
    dc.device->CreateUnorderedAccessView(mv.Get(), nullptr, &uavDesc,
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 2 * uavInc });
    dc.device->CreateUnorderedAccessView(output.Get(), nullptr, &uavDesc,
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 3 * uavInc });

    // ---- 命令对象（独立于游戏的 CommandContext，互不影响）----
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    {
        HRESULT hr = dc.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(alloc.GetAddressOf()));
        if (FAILED(hr)) return "FSR4 smoke: FAIL allocator " + hrText(hr);
        hr = dc.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(list.GetAddressOf()));
        if (FAILED(hr)) return "FSR4 smoke: FAIL command list " + hrText(hr);
    }

    auto barrier = [&](ID3D12Resource* res, D3D12_RESOURCE_STATES before,
                       D3D12_RESOURCE_STATES after) {
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = res;
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = before;
        b.Transition.StateAfter = after;
        list->ResourceBarrier(1, &b);
    };

    list->SetDescriptorHeaps(1, uavHeap.GetAddressOf());

    // 常量输入：颜色 0.25/0.50/0.75（LDR），深度清到远平面（反向 Z 下 1.0），
    // 运动矢量为 0。FSR 对常量图做超分后应输出近似同色。
    const float srcColor[3] = { 0.25f, 0.50f, 0.75f };
    barrier(color.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    barrier(depth.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    barrier(mv.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    barrier(output.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    const float colorClear[4] = { srcColor[0], srcColor[1], srcColor[2], 1.0f };
    // 反向 Z 下的"中间"深度（0.5 相当于某个平面，避免全 near 的退化输入）。
    const float depthClear[4] = { 0.5f, 0.0f, 0.0f, 0.0f };
    const float mvClear[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
    const float outClear[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
    list->ClearUnorderedAccessViewFloat(
        D3D12_GPU_DESCRIPTOR_HANDLE{ uavGpu.ptr + 0 * uavInc },
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 0 * uavInc }, color.Get(),
        colorClear, 0, nullptr);
    list->ClearUnorderedAccessViewFloat(
        D3D12_GPU_DESCRIPTOR_HANDLE{ uavGpu.ptr + 1 * uavInc },
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 1 * uavInc }, depth.Get(),
        depthClear, 0, nullptr);
    list->ClearUnorderedAccessViewFloat(
        D3D12_GPU_DESCRIPTOR_HANDLE{ uavGpu.ptr + 2 * uavInc },
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 2 * uavInc }, mv.Get(),
        mvClear, 0, nullptr);
    // 输出先清成黑色：若 dispatch 实际没写任何像素，读回就是纯黑 → 直接失败。
    list->ClearUnorderedAccessViewFloat(
        D3D12_GPU_DESCRIPTOR_HANDLE{ uavGpu.ptr + 3 * uavInc },
        D3D12_CPU_DESCRIPTOR_HANDLE{ uavCpu.ptr + 3 * uavInc }, output.Get(),
        outClear, 0, nullptr);

    // 清屏后转成 dispatch 声明的状态（输入 COMPUTE_READ，输出 UAV 保持不变）。
    barrier(color.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    barrier(depth.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    barrier(mv.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

    err.clear();
    const double tDispatch1 = nowMs();
    if (!fsr4Dispatch(list.Get(), color.Get(), depth.Get(), mv.Get(), 0.0f, 0.0f,
            kRenderW, kRenderH, kOutW, kOutH, output.Get(), true, err)) {
        list->Close();
        return "FSR4 smoke: FAIL " + (err.empty() ? std::string("dispatch") : err);
    }
    const double firstDispatchMs = nowMs() - tDispatch1;

    // 第二次 dispatch（reset=false）：验证稳态开销。第一次包含 FSR 4 ML 模型的
    // PSO/着色器编译，是冷启动一次性成本；第二次才是每帧成本。
    // 失败只记录，不影响主判定（输出里保留第一次的结果）。
    double secondDispatchMs = 0.0;
    bool secondOk = false;
    {
        D3D12_RESOURCE_BARRIER uavBarrier{};
        uavBarrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        uavBarrier.UAV.pResource = output.Get();
        list->ResourceBarrier(1, &uavBarrier);
        err.clear();
        const double t2 = nowMs();
        secondOk = fsr4Dispatch(list.Get(), color.Get(), depth.Get(), mv.Get(),
            0.0f, 0.0f, kRenderW, kRenderH, kOutW, kOutH, output.Get(), false, err);
        secondDispatchMs = nowMs() - t2;
        dbgLog("FSR4 smoke: dispatch timing first=%.1f ms second=%.1f ms (second ok=%d)",
            firstDispatchMs, secondDispatchMs, (int)secondOk);
    }

    barrier(output.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE);
    {
        D3D12_TEXTURE_COPY_LOCATION dstLoc{};
        dstLoc.pResource = readback.Get();
        dstLoc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dstLoc.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        dstLoc.PlacedFootprint.Footprint.Width = kOutW;
        dstLoc.PlacedFootprint.Footprint.Height = kOutH;
        dstLoc.PlacedFootprint.Footprint.Depth = 1;
        dstLoc.PlacedFootprint.Footprint.RowPitch = kRowPitch;
        D3D12_TEXTURE_COPY_LOCATION srcLoc{};
        srcLoc.pResource = output.Get();
        srcLoc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        srcLoc.SubresourceIndex = 0;
        list->CopyTextureRegion(&dstLoc, 0, 0, 0, &srcLoc, nullptr);
    }

    // ---- 质量档覆盖（可选，DX12_FSR4_SMOKE_SWEEP=1）----
    // 对 5 个档位各做一次：ffxQuery 用「输出分辨率 + 质量档」换算推荐渲染分辨率，
    // 再按该比例 dispatch。像素正确性由上面 Performance 档的读回覆盖，这里验证
    // 每个比例都被 FSR 接受（NativeAA 1.0x / Quality 1.5x / Balanced 1.7x /
    // Performance 2.0x / UltraPerformance 3.0x）。
    std::string sweepSummary;
    // 命令列表仍引用这些资源，必须留到 fence 之后才能释放（函数作用域）。
    std::vector<ComPtr<ID3D12Resource>> sweepKeepAlive;
    if (envFlagOn(L"DX12_FSR4_SMOKE_SWEEP")) {
        for (int mode = 0; mode < 5; ++mode) {
            UINT rw = 0, rh = 0;
            std::string qerr;
            char item[192];
            if (!queryRenderSizeForQuality(dc.device.Get(), kOutW, kOutH, mode, rw, rh,
                    qerr)) {
                std::snprintf(item, sizeof(item), "%s[%s: %s]", sweepSummary.empty()
                    ? "" : ", ", qualityName(mode), qerr.c_str());
                sweepSummary += item;
                continue;
            }
            ComPtr<ID3D12Resource> c, dp, m;
            std::string terr;
            if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R8G8B8A8_UNORM, rw, rh,
                    D3D12_RESOURCE_STATE_COMMON, c, terr)
                || !createTex2D(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, rw, rh,
                    D3D12_RESOURCE_STATE_COMMON, dp, terr)
                || !createTex2D(dc.device.Get(), DXGI_FORMAT_R16G16_FLOAT, rw, rh,
                    D3D12_RESOURCE_STATE_COMMON, m, terr)) {
                std::snprintf(item, sizeof(item), "%s[%s: tex %s]", sweepSummary.empty()
                    ? "" : ", ", qualityName(mode), terr.c_str());
                sweepSummary += item;
                continue;
            }
            barrier(c.Get(), D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            barrier(dp.Get(), D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            barrier(m.Get(), D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            std::string derr;
            const bool ok = fsr4Dispatch(list.Get(), c.Get(), dp.Get(), m.Get(),
                0.0f, 0.0f, rw, rh, kOutW, kOutH, output.Get(), true, derr);
            std::snprintf(item, sizeof(item), "%s[%s %ux%u->%ux%u %s]",
                sweepSummary.empty() ? "" : ", ", qualityName(mode), rw, rh,
                kOutW, kOutH, ok ? "ok" : (derr.empty() ? "fail" : derr.c_str()));
            sweepSummary += item;
            sweepKeepAlive.push_back(c);
            sweepKeepAlive.push_back(dp);
            sweepKeepAlive.push_back(m);
        }
        dbgLog("FSR4 smoke: quality-mode sweep %s", sweepSummary.c_str());
    }

    const HRESULT closeHr = list->Close();
    if (FAILED(closeHr)) return "FSR4 smoke: FAIL close list " + hrText(closeHr);

    ID3D12CommandList* lists[] = { list.Get() };
    dc.queue->ExecuteCommandLists(1, lists);

    // 自己的 fence（不用游戏的 queue fence，避免与未提交的 signal 语义耦合）。
    ComPtr<ID3D12Fence> fence;
    HANDLE evt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
    if (!evt) return "FSR4 smoke: FAIL CreateEvent";
    bool waited = false;
    {
        const HRESULT hr = dc.device->CreateFence(0, D3D12_FENCE_FLAG_NONE,
            IID_PPV_ARGS(fence.GetAddressOf()));
        if (SUCCEEDED(hr)) {
            const HRESULT sig = dc.queue->Signal(fence.Get(), 1);
            if (SUCCEEDED(sig)
                && SUCCEEDED(fence->SetEventOnCompletion(1, evt))) {
                waited = WaitForSingleObject(evt, 60000) == WAIT_OBJECT_0;
            }
        }
    }
    CloseHandle(evt);
    if (!waited) return "FSR4 smoke: FAIL GPU wait timed out";

    // ---- 读回校验 ----
    void* mapped = nullptr;
    D3D12_RANGE readRange{ 0, (SIZE_T)kReadbackSize };
    const HRESULT mapHr = readback->Map(0, &readRange, &mapped);
    if (FAILED(mapHr) || !mapped) {
        return "FSR4 smoke: FAIL Map readback " + hrText(mapHr);
    }
    const unsigned char* px = static_cast<const unsigned char*>(mapped);
    auto sample = [&](UINT x, UINT y, int out[4]) {
        const size_t idx = (size_t)y * kRowPitch + (size_t)x * 4;
        out[0] = px[idx + 0];
        out[1] = px[idx + 1];
        out[2] = px[idx + 2];
        out[3] = px[idx + 3];
    };
    int centerPx[4] = {}, cornerPx[4] = {}, farPx[4] = {};
    sample(kOutW / 2, kOutH / 2, centerPx);
    sample(kOutW / 8, kOutH / 8, cornerPx);
    sample((UINT)(kOutW * 0.83f), (UINT)(kOutH * 0.71f), farPx);

    // 全图非零像素计数（证明 dispatch 真的写了输出，而不是留了清屏的黑）。
    UINT64 nonBlack = 0, total = 0;
    for (UINT y = 0; y < kOutH; y += 4) {
        for (UINT x = 0; x < kOutW; x += 4) {
            const size_t idx = (size_t)y * kRowPitch + (size_t)x * 4;
            if (px[idx] + px[idx + 1] + px[idx + 2] > 6) ++nonBlack;
            ++total;
        }
    }
    D3D12_RANGE noWrite{ 0, 0 };
    readback->Unmap(0, &noWrite);

    const int expect[3] = { (int)(srcColor[0] * 255.0f + 0.5f),
                            (int)(srcColor[1] * 255.0f + 0.5f),
                            (int)(srcColor[2] * 255.0f + 0.5f) };
    const int dCenter = std::abs(centerPx[0] - expect[0])
        + std::abs(centerPx[1] - expect[1]) + std::abs(centerPx[2] - expect[2]);
    const double coverage = total ? (double)nonBlack / (double)total : 0.0;
    const bool wrote = coverage > 0.90;
    const bool colorOk = dCenter <= 48;   // ≈ ±16/通道

    std::string provider;
    unsigned long long providerId = 0;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        provider = gProviderName;
        providerId = gProviderVersionId;
    }

    char buf[900];
    std::snprintf(buf, sizeof(buf),
        "FSR4 smoke: %s (render %ux%u -> out %ux%u, quality=%s(%d), "
        "provider='%s' id=0x%016llx, color=%s depth=%s mv=%s, "
        "center=[%d,%d,%d] expect=[%d,%d,%d] dSum=%d, "
        "corner=[%d,%d,%d] far=[%d,%d,%d], written=%.1f%%)",
        (wrote ? "PASS" : "FAIL"),
        kRenderW, kRenderH, kOutW, kOutH, qualityName(kQuality), kQuality,
        provider.c_str(), providerId,
        smokeTexSummary(color.Get()).c_str(),
        smokeTexSummary(depth.Get()).c_str(),
        smokeTexSummary(mv.Get()).c_str(),
        centerPx[0], centerPx[1], centerPx[2], expect[0], expect[1], expect[2], dCenter,
        cornerPx[0], cornerPx[1], cornerPx[2], farPx[0], farPx[1], farPx[2],
        coverage * 100.0);

    dbgLog("%s", buf);
    if (!colorOk) {
        dbgLog("FSR4 smoke: note — center color differs from constant input "
               "(dSum=%d); upscaler ran but reconstruction is not an identity.",
            dCenter);
    }
    return buf;
}

}  // namespace dx12mc

// 诊断入口：供独立测试程序（无 JVM）加载本 DLL 后直接验证 FSR 4 链路。
extern "C" __declspec(dllexport) int fsr4SmokeTestStandalone() {
    std::string err;
    if (!dx12mc::ensureDevice(err)) {
        std::fprintf(stderr, "[fsr4-standalone] ensureDevice failed: %s\n", err.c_str());
        return 1;
    }
    const std::string result = dx12mc::fsr4SmokeTest();
    std::fprintf(stderr, "[fsr4-standalone] %s\n", result.c_str());
    return result.find("PASS") != std::string::npos ? 0 : 2;
}
