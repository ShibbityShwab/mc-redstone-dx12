// AMD FidelityFX Radiance Caching（NRC）0.9.0 —— ffx-api 去风险探针（独立运行）。
//
// 这不是 GI 实现，也**不进入任何渲染路径**：本文件自己建 D3D12 设备、命令队列、
// 命令列表、缓冲区和 fence，跑完即销毁。它只回答一个问题：
//   "这台机器 + 这套 DLL 上，NRC 的 ffx-api 能不能真的建出 context 并跑一次推理？"
//
// 执行链路（每一步都写 native 诊断日志 sink + stderr）：
//   1. 动态加载 loader（amd_fidelityfx_loader_dx12.dll）与 provider
//      （amd_fidelityfx_radiancecache_dx12.dll）—— 与 fsr4_upscale.cpp /
//      fsr_ray_regeneration.cpp 用同一套「候选目录 → 模块同目录 → 系统路径」策略。
//   2. 解析 ffx-api 五个入口（CreateContext / DestroyContext / Query / Dispatch /
//      Configure）。**两条路径都解析**：官方 loader，以及 provider 自己的导出
//      （若 loader 2.3.0 的 provider 表里还没有 NRC，直连 provider 仍可用）。
//   3. 自建设备，并记录 HighestShaderModel / WaveMMATier（WMMA）/ Agility SDK 状态。
//   4. ffxQuery(GetVersions, createDescType = RADIANCECACHE) 列出可用版本。
//   5. CreateContext 四种组合：{loader, provider-direct} × {, TRY_FORCE_WMMA}。
//      后者在 WMMA 不可用时**预期**返回 ErrorParameter —— 这是要证明的行为之一。
//   6. 首个成功的 context 上跑一次 FFX_RADIANCE_CACHE_DISPATCH_INFERENCE。
//   7. 提交 + fence 等待 + 读回 predictionOutputs，用哨兵值比对证明 GPU 写了数据。
//   8. （次级）training dispatch 只验证调用被接受，不作为 PASS 依据。
//
// 缓冲区尺寸 / stride：按 SDK v2.4.0 文档化布局
// （Kits/FidelityFX/docs/techniques/radiance-cache.md §"Data Layout and Packing"）
//   predictionInputs / trainInputs   : 44 B/记录（11 × float32）
//   predictionOutputs / trainTargets : 12 B/记录（ 3 × float32）
//   sampleCounters                   :  4 B/元素（2 × uint32，共 8 B）
// **每个缓冲区的 FFX stride 必须显式设置**：ffxApiGetResourceDX12() 对 D3D12
// buffer 把 stride 填成 desc.Height（buffer 恒为 1），不覆盖就是 stride 1，
// 记录会互相覆盖（详见 nrcBindBufferContract 的注释）。

#include "fsr_radiance_cache.h"

#include <windows.h>

#include <cstdarg>
#include <cstddef>
#include <cstdint>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <memory>
#include <string>
#include <type_traits>
#include <vector>

#include <d3d12.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include "dx12_diag_log.h"
// NRC 记录布局 + nrcBindBufferContract（与 nrc_gi.cpp 共用同一份定义）。
#include "nrc_contract.h"

// FidelityFX SDK v2.4.0（vendored，见 third_party/fsr4）。
// ffx_radiancecache.h 用相对路径 ../../api/include/ 引用 ffx-api 头文件，
// 因此目录结构必须保持 SDK 原样。
#include "radiancecache/include/ffx_radiancecache.h"
#include "api/include/dx12/ffx_api_dx12.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// 探针参数
// ---------------------------------------------------------------------------

// 文档化 per-sample 记录大小 —— 定义已移到 nrc_contract.h（与 nrc_gi.cpp 共用）。
// 结构化缓冲区在 HLSL 里**紧排**：float3 不按 16 B 对齐（那是 cbuffer 的规则），
// 所以是 44 而不是 48，输出是 12 而不是 16。
constexpr uint32_t kInputRecordBytes = kNrcInputRecordBytes;
constexpr uint32_t kOutputRecordBytes = kNrcOutputRecordBytes;
constexpr uint32_t kCounterRecordBytes = kNrcCounterRecordBytes;
constexpr uint32_t kCounterElements = kNrcCounterElements;
static_assert(kInputRecordBytes == 11u * sizeof(float), "input record must be 11 float32");
static_assert(kOutputRecordBytes == 3u * sizeof(float), "output record must be 3 float32");

// 极小采样数：冒烟测只证明 API 通路，不追求画质/性能。
constexpr uint32_t kMaxSamples = 64;
// sampleCounters：恰好 2 个 uint32 = 8 B（文档值，不再给 256 B 余量）。
constexpr UINT64 kCounterBytes = (UINT64)kCounterRecordBytes * kCounterElements;
// predictionOutputs 预填哨兵，dispatch 后只要有字不等于它 → GPU 确实写过。
constexpr uint32_t kSentinel = 0xDEADBEEFu;

// 本工程当前实际渲染尺寸。maxInferenceSampleCount 按文档取"最大视口像素数"，
// maxTrainingSampleCount 与分辨率无关（AMD 样例固定 16384 × 2）。
constexpr uint32_t kRenderWidth = 1286;
constexpr uint32_t kRenderHeight = 723;
constexpr uint32_t kRealMaxInferenceSamples = kRenderWidth * kRenderHeight;  // 929,778
constexpr uint32_t kRealMaxTrainingSamples = 16384u * 2u;                    // 32,768

// 守卫区：正式尺寸之后再分配 64 KiB，并用独立图案填满。FFX 可见的
// description.size 不含它。作用是把"某条记录比文档更宽"的越界写变成可读回的
// 证据，而不是直接把设备打挂（TDR）。
constexpr uint64_t kGuardBytes = 64ull * 1024ull;
constexpr uint32_t kGuardPattern = 0xA5A5A5A5u;

// ---------------------------------------------------------------------------
// 日志：同时走 stderr 和 native 文件 sink（<workspace>\dll-diag.log）
// ---------------------------------------------------------------------------

void nrcLog(const char* fmt, ...) {
    char msg[1600];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    msg[sizeof(msg) - 1] = '\0';
    std::fprintf(stderr, "[dx12-nrc] %s\n", msg);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[dx12-nrc] %s", msg);
}

// ffx-api 的 provider 消息回调：真实失败原因（如 WMMA 不可用）通常是这条路径
// 给出的，比返回码信息量大得多，必须落盘。
void ffxMessageCallback(uint32_t type, const wchar_t* message) {
    if (!message) return;
    char buf[1024] = {};
    const int n = WideCharToMultiByte(
        CP_UTF8, 0, message, -1, buf, (int)sizeof(buf) - 1, nullptr, nullptr);
    if (n <= 0) return;
    buf[sizeof(buf) - 1] = '\0';
    nrcLog("provider %s: %s",
        type == FFX_API_MESSAGE_TYPE_ERROR ? "ERROR" : "warn", buf);
}

// ---------------------------------------------------------------------------
// 文档化记录布局的 C++ 镜像 —— 定义在 nrc_contract.h（与 nrc_gi.cpp 共用）。
// 紧排是关键：float3 **不**按 16 B 对齐，所以输入 44 B、输出 12 B。
// 下面保留别名，让本文件的探针代码不需要改。
// ---------------------------------------------------------------------------

using CacheInputRecord = NrcInputRecord;
using CacheOutputRecord = NrcOutputRecord;

static_assert(sizeof(CacheInputRecord) == kInputRecordBytes,
    "CacheInput must pack to 44 B (48 would mean a float3->16 B rounding was assumed)");
static_assert(sizeof(CacheOutputRecord) == kOutputRecordBytes,
    "CacheOutput must pack to 12 B (16 would mean a float3->16 B rounding was assumed)");
static_assert(offsetof(CacheInputRecord, normal) == 12, "CacheInput field offset drift");
static_assert(offsetof(CacheInputRecord, viewDir) == 20, "CacheInput field offset drift");
static_assert(offsetof(CacheInputRecord, albedo) == 28, "CacheInput field offset drift");
static_assert(offsetof(CacheInputRecord, roughness) == 40, "CacheInput field offset drift");

// ---------------------------------------------------------------------------
// 资源契约：FFX 可见的 size/stride 必须显式设置，并**硬断言**。
//
// 实现已移到 nrc_contract.cpp：GI 采样循环（nrc_gi.cpp）与这里的步长探针必须
// 用同一份代码，否则 stride-1 的坑会从另一条路径回来。为什么必须显式
// 设置、不设置的后果（写入足迹塑化 12 倍、10-20% 不确定）见
// NRC-RESEARCH.md §7 与 NRC-BINARY-ANALYSIS.md §4。
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

double nowMs() {
    LARGE_INTEGER f{}, c{};
    QueryPerformanceFrequency(&f);
    QueryPerformanceCounter(&c);
    return (double)c.QuadPart * 1000.0 / (double)f.QuadPart;
}

std::string wideToUtf8(const wchar_t* w) {
    if (!w) return std::string();
    char buf[1024] = {};
    const int n = WideCharToMultiByte(
        CP_UTF8, 0, w, -1, buf, (int)sizeof(buf) - 1, nullptr, nullptr);
    if (n <= 0) return std::string();
    return std::string(buf);
}

const char* returnCodeText(uint32_t code) {
    switch (code) {
        case FFX_API_RETURN_OK: return "OK";
        case FFX_API_RETURN_ERROR: return "ERROR (unspecified)";
        case FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE: return "unknown descType";
        case FFX_API_RETURN_ERROR_RUNTIME_ERROR: return "runtime error (D3D12)";
        case FFX_API_RETURN_NO_PROVIDER: return "no provider";
        case FFX_API_RETURN_ERROR_MEMORY: return "out of memory";
        case FFX_API_RETURN_ERROR_PARAMETER: return "invalid parameter (ErrorParameter)";
        case FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE:
            return "provider too old for descType";
        default: return "unknown error";
    }
}

// ffxReturnCode_t → HRESULT 语义（交给宿主判定）。
int hresultForFfx(uint32_t rc) {
    switch (rc) {
        case FFX_API_RETURN_OK: return 0;                            // S_OK
        case FFX_API_RETURN_ERROR_MEMORY: return (int)0x8007000Eu;   // E_OUTOFMEMORY
        case FFX_API_RETURN_ERROR_PARAMETER: return (int)0x80070057u; // E_INVALIDARG
        case FFX_API_RETURN_NO_PROVIDER:
        case FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE:
        case FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE:
            return (int)0x80040154u;                                 // REGDB_E_CLASSNOTREG
        default: return (int)0x80004005u;                            // E_FAIL
    }
}

std::string shaderModelText(D3D_SHADER_MODEL m) {
    char b[32];
    const unsigned v = (unsigned)m;
    if (m == D3D_SHADER_MODEL_NONE || v == 0) return "none";
    std::snprintf(b, sizeof(b), "%u.%u", (v >> 4) & 0xF, v & 0xF);
    return b;
}

// ---------------------------------------------------------------------------
// 模块加载（沿用 fsr4_upscale.cpp 的候选目录策略）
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

// DX12_NRC_DLL_DIR：诊断用目录覆盖（与 DX12_FSR4_DLL_DIR 同风格，不是用户配置项）。
std::wstring envDllDir() {
    wchar_t buf[MAX_PATH] = {};
    const DWORD n = GetEnvironmentVariableW(L"DX12_NRC_DLL_DIR", buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return std::wstring();
    std::wstring dir(buf, n);
    while (!dir.empty() && (dir.back() == L'\\' || dir.back() == L'/')) dir.pop_back();
    return dir;
}

HMODULE loadByCandidates(const wchar_t* fileName) {
    std::vector<std::wstring> dirs;
    const std::wstring envDir = envDllDir();
    if (!envDir.empty()) dirs.push_back(envDir);
    const std::wstring modDir = moduleDirectory();
    if (!modDir.empty() && (dirs.empty() || dirs.front() != modDir)) dirs.push_back(modDir);

    for (const auto& d : dirs) {
        const std::wstring full = d + L"\\" + fileName;
        HMODULE m = LoadLibraryW(full.c_str());
        if (m) {
            nrcLog("loaded %s", wideToUtf8(full.c_str()).c_str());
            return m;
        }
        nrcLog("LoadLibraryW(%s) failed err=%lu", wideToUtf8(full.c_str()).c_str(),
            GetLastError());
    }
    HMODULE m = LoadLibraryW(fileName);
    if (m) {
        nrcLog("loaded %s from system search path", wideToUtf8(fileName).c_str());
        return m;
    }
    nrcLog("LoadLibraryW(%s) failed from all candidates err=%lu",
        wideToUtf8(fileName).c_str(), GetLastError());
    return nullptr;
}

// ---------------------------------------------------------------------------
// ffx-api 入口集合
// ---------------------------------------------------------------------------

struct ApiSet {
    HMODULE module = nullptr;
    const char* source = "(none)";
    PfnFfxCreateContext createContext = nullptr;
    PfnFfxDestroyContext destroyContext = nullptr;
    PfnFfxQuery query = nullptr;
    PfnFfxDispatch dispatch = nullptr;
    PfnFfxConfigure configure = nullptr;

    bool complete() const {
        return createContext && destroyContext && query && dispatch;
    }
};

bool bindApi(ApiSet& api, HMODULE h, const char* source) {
    api.module = h;
    api.source = source;
    if (!h) {
        nrcLog("api[%s]: module absent", source);
        return false;
    }
    auto resolve = [&](auto& fn, const char* name) {
        fn = reinterpret_cast<std::remove_reference_t<decltype(fn)>>(
            GetProcAddress(h, name));
        return fn != nullptr;
    };
    bool ok = true;
    ok = resolve(api.createContext, "ffxCreateContext") && ok;
    ok = resolve(api.destroyContext, "ffxDestroyContext") && ok;
    ok = resolve(api.query, "ffxQuery") && ok;
    ok = resolve(api.dispatch, "ffxDispatch") && ok;
    resolve(api.configure, "ffxConfigure");   // 可选
    nrcLog("api[%s]: create/destroy/query/dispatch=%s configure=%s", source,
        ok ? "ok" : "MISSING", api.configure ? "ok" : "absent");
    return ok;
}

// 把 provider 的消息接进文件 sink（按 effect id 全局配置）。
void hookProviderMessages(ApiSet& api) {
    if (!api.configure) return;
    ffxConfigureDescGlobalDebug dbg{};
    dbg.header.type = FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG;
    dbg.header.pNext = nullptr;
    dbg.effectId = FFX_API_EFFECT_ID_RADIANCECACHE;
    dbg.fpMessage = &ffxMessageCallback;
    dbg.debugLevel = FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE;
    const uint32_t rc = api.configure(nullptr, &dbg.header);
    nrcLog("api[%s]: ffxConfigure(GlobalDebug) -> %s (%u)", api.source,
        returnCodeText(rc), rc);
}

// ffxQuery(GetVersions)：列出该设备上此 createDescType 的可用 provider 版本。
void logAvailableVersions(ApiSet& api, ID3D12Device* device) {
    if (!api.query || !device) return;

    ffxQueryDescGetVersions q{};
    q.header.type = FFX_API_QUERY_DESC_TYPE_GET_VERSIONS;
    q.header.pNext = nullptr;
    q.createDescType = FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE;
    q.device = device;
    uint64_t count = 0;
    q.outputCount = &count;

    uint32_t rc = api.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        nrcLog("api[%s]: ffxQuery(GetVersions count) failed: %s (%u)", api.source,
            returnCodeText(rc), rc);
        return;
    }
    if (count == 0) {
        nrcLog("api[%s]: GetVersions -> 0 radiance-cache versions for this device",
            api.source);
        return;
    }

    std::vector<uint64_t> ids((size_t)count, 0);
    std::vector<const char*> names((size_t)count, nullptr);
    q.versionIds = ids.data();
    q.versionNames = names.data();
    rc = api.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        nrcLog("api[%s]: ffxQuery(GetVersions ids/names) failed: %s (%u)", api.source,
            returnCodeText(rc), rc);
        return;
    }

    // 名字可能指向会被后续查询覆盖的内存 → 立刻拷贝成 std::string。
    std::string list;
    for (size_t i = 0; i < ids.size(); ++i) {
        const std::string name = names[i] ? names[i] : "(null)";
        char item[224];
        std::snprintf(item, sizeof(item), "%s%s[id=0x%016llx]", i ? ", " : "",
            name.c_str(), (unsigned long long)ids[i]);
        list += item;
    }
    nrcLog("api[%s]: radiance-cache versions (%llu): %s", api.source,
        (unsigned long long)ids.size(), list.c_str());
}

void logProviderVersion(ApiSet& api, ffxContext ctx) {
    if (!api.query || !ctx) return;
    ffxQueryGetProviderVersion v{};
    v.header.type = FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION;
    v.header.pNext = nullptr;
    const uint32_t rc = api.query(&ctx, &v.header);
    if (rc != FFX_API_RETURN_OK) {
        nrcLog("api[%s]: ffxQuery(GetProviderVersion) failed: %s (%u)", api.source,
            returnCodeText(rc), rc);
        return;
    }
    nrcLog("api[%s]: provider in use = '%s' (id=0x%016llx)", api.source,
        v.versionName ? v.versionName : "(null)", (unsigned long long)v.versionId);
}

// SEH 护栏：AMD 的 backend 在资源/状态非法时会直接在 D3D12 运行时里 AV
// （fsr4_upscale.cpp 已实测过这条风险）。必须是独立 POD 函数，MSVC 不允许在
// 需要 C++ 栈展开的函数里用 __try（C2712）。
uint32_t dispatchGuarded(PfnFfxDispatch fn, ffxContext* ctx,
    ffxDispatchDescRadianceCache* desc, volatile LONG* crashed) {
    __try {
        return fn(ctx, &desc->header);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *crashed = 1;
        return 0xFFFFFFFFu;
    }
}

// ---------------------------------------------------------------------------
// 设备 + 能力探测
// ---------------------------------------------------------------------------

// DX12_NRC_DEBUG_LAYER=1：打开 D3D12 调试层，用于定位"非法参数"类失败。
// 默认关闭（调试层给每条命令加校验，慢且会改变时序）。
bool enableDebugLayerIfRequested() {
    char buf[8] = {};
    if (GetEnvironmentVariableA("DX12_NRC_DEBUG_LAYER", buf, 8) == 0 || buf[0] != '1') {
        return false;
    }
    ComPtr<ID3D12Debug> dbg;
    if (FAILED(D3D12GetDebugInterface(IID_PPV_ARGS(dbg.GetAddressOf())))) {
        nrcLog("DX12_NRC_DEBUG_LAYER=1 but D3D12GetDebugInterface failed");
        return false;
    }
    dbg->EnableDebugLayer();
    return true;
}

// 把调试层已存的消息全部倒进日志（失败时调用，能直接指出哪条命令非法）。
void dumpInfoQueue(ID3D12Device* dev, const char* when) {
    ComPtr<ID3D12InfoQueue> iq;
    if (!dev || FAILED(dev->QueryInterface(IID_PPV_ARGS(iq.GetAddressOf())))) return;
    const UINT64 n = iq->GetNumStoredMessages();
    nrcLog("D3D12 debug messages (%s): %llu stored", when, (unsigned long long)n);
    for (UINT64 i = 0; i < n; ++i) {
        SIZE_T len = 0;
        if (FAILED(iq->GetMessage(i, nullptr, &len)) || len == 0) continue;
        std::vector<char> raw(len);
        D3D12_MESSAGE* m = reinterpret_cast<D3D12_MESSAGE*>(raw.data());
        if (FAILED(iq->GetMessage(i, m, &len))) continue;
        nrcLog("D3D12 debug[sev=%d id=%d]: %s", (int)m->Severity, (int)m->ID,
            m->pDescription ? m->pDescription : "(null)");
    }
    iq->ClearStoredMessages();
}

std::string adapterNameOf(ID3D12Device* dev) {
    ComPtr<IDXGIFactory4> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) return "(unknown)";
    ComPtr<IDXGIAdapter1> adapter;
    const LUID luid = dev->GetAdapterLuid();
    if (FAILED(factory->EnumAdapterByLuid(luid, IID_PPV_ARGS(&adapter)))) return "(unknown)";
    DXGI_ADAPTER_DESC1 desc{};
    if (FAILED(adapter->GetDesc1(&desc))) return "(unknown)";
    char buf[512];
    std::snprintf(buf, sizeof(buf), "%s (vendor=0x%04x device=0x%04x vram=%llu MB)",
        wideToUtf8(desc.Description).c_str(), (unsigned)desc.VendorId,
        (unsigned)desc.DeviceId,
        (unsigned long long)(desc.DedicatedVideoMemory / (1024ull * 1024ull)));
    return buf;
}

// Agility SDK 是否生效：D3D12Core.dll 的加载路径 + 宿主 exe 的 D3D12SDKVersion 导出。
void logAgilityState() {
    HMODULE core = GetModuleHandleW(L"D3D12Core.dll");
    std::wstring corePath;
    if (core) {
        wchar_t p[MAX_PATH] = {};
        const DWORD n = GetModuleFileNameW(core, p, MAX_PATH);
        if (n > 0 && n < MAX_PATH) corePath.assign(p, n);
    }

    wchar_t exePath[MAX_PATH] = {};
    GetModuleFileNameW(nullptr, exePath, MAX_PATH);
    const std::wstring exeDir = [&]() {
        std::wstring s(exePath);
        const size_t slash = s.find_last_of(L"\\/");
        return slash == std::wstring::npos ? std::wstring() : s.substr(0, slash);
    }();

    const bool coreFromAppDir = !corePath.empty() && !exeDir.empty()
        && _wcsnicmp(corePath.c_str(), exeDir.c_str(), exeDir.size()) == 0;
    const bool exeExportsSdkVersion =
        GetProcAddress(GetModuleHandleW(nullptr), "D3D12SDKVersion") != nullptr;
    const bool dxilBesideExe =
        GetFileAttributesW((exeDir + L"\\dxil.dll").c_str()) != INVALID_FILE_ATTRIBUTES;

    nrcLog("D3D12 runtime: D3D12Core.dll = %s",
        corePath.empty() ? "(not loaded)" : wideToUtf8(corePath.c_str()).c_str());
    nrcLog("Agility SDK: opted-in=%s (host exports D3D12SDKVersion=%s, "
           "D3D12Core next to exe=%s) -> using %s runtime",
        (coreFromAppDir && exeExportsSdkVersion) ? "yes" : "no",
        exeExportsSdkVersion ? "yes" : "no", coreFromAppDir ? "yes" : "no",
        coreFromAppDir ? "Agility redist" : "OS inbox");
    nrcLog("dxil.dll next to host exe: %s", dxilBesideExe ? "present" : "absent");
}

// ---------------------------------------------------------------------------
// GPU 小工具
// ---------------------------------------------------------------------------

bool createBuffer(ID3D12Device* dev, UINT64 bytes, D3D12_HEAP_TYPE heap,
    D3D12_RESOURCE_STATES initialState, D3D12_RESOURCE_FLAGS flags,
    ComPtr<ID3D12Resource>& out, std::string& err, const char* what) {
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = heap;
    hp.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_UNKNOWN;
    hp.MemoryPoolPreference = D3D12_MEMORY_POOL_UNKNOWN;
    hp.CreationNodeMask = 1;
    hp.VisibleNodeMask = 1;

    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Alignment = 0;
    rd.Width = bytes;
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.Format = DXGI_FORMAT_UNKNOWN;
    rd.SampleDesc.Count = 1;
    rd.SampleDesc.Quality = 0;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    rd.Flags = flags;

    const HRESULT hr = dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
        initialState, nullptr, IID_PPV_ARGS(out.GetAddressOf()));
    if (FAILED(hr)) {
        char b[256];
        std::snprintf(b, sizeof(b),
            "CreateCommittedResource(%s, %llu B) hr=0x%08x", what,
            (unsigned long long)bytes, (unsigned)hr);
        err = b;
        return false;
    }
    return true;
}

void fillMapped(ID3D12Resource* res, const void* data, size_t bytes) {
    void* mapped = nullptr;
    if (FAILED(res->Map(0, nullptr, &mapped)) || !mapped) return;
    std::memcpy(mapped, data, bytes);
    res->Unmap(0, nullptr);
}

void transition(ID3D12GraphicsCommandList* list, ID3D12Resource* res,
    D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after) {
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Flags = D3D12_RESOURCE_BARRIER_FLAG_NONE;
    b.Transition.pResource = res;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = before;
    b.Transition.StateAfter = after;
    list->ResourceBarrier(1, &b);
}

struct GpuCtx {
    ID3D12Device* dev = nullptr;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    HANDLE evt = nullptr;
    UINT64 fenceValue = 0;

    bool init(ID3D12Device* device, std::string& err) {
        dev = device;
        D3D12_COMMAND_QUEUE_DESC qd{};
        qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
        qd.Flags = D3D12_COMMAND_QUEUE_FLAG_NONE;
        HRESULT hr = device->CreateCommandQueue(&qd, IID_PPV_ARGS(queue.GetAddressOf()));
        if (FAILED(hr)) { err = "CreateCommandQueue"; return false; }
        hr = device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(alloc.GetAddressOf()));
        if (FAILED(hr)) { err = "CreateCommandAllocator"; return false; }
        hr = device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(),
            nullptr, IID_PPV_ARGS(list.GetAddressOf()));
        if (FAILED(hr)) { err = "CreateCommandList"; return false; }
        hr = device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(fence.GetAddressOf()));
        if (FAILED(hr)) { err = "CreateFence"; return false; }
        evt = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!evt) { err = "CreateEvent"; return false; }
        nrcLog("gpu ctx: queue=%p alloc=%p list=%p fence=%p",
            (void*)queue.Get(), (void*)alloc.Get(), (void*)list.Get(),
            (void*)fence.Get());
        return true;
    }

    std::string removalReasonText() const {
        if (!dev) return "(no device)";
        const HRESULT r = dev->GetDeviceRemovedReason();
        char b[128];
        std::snprintf(b, sizeof(b), "GetDeviceRemovedReason=0x%08x", (unsigned)r);
        return b;
    }

    bool submitAndWait(std::string& err) {
        const HRESULT hrClose = list->Close();
        if (FAILED(hrClose)) {
            char b[256];
            std::snprintf(b, sizeof(b), "command list Close hr=0x%08x, %s",
                (unsigned)hrClose, removalReasonText().c_str());
            err = b;
            return false;
        }
        ID3D12CommandList* lists[] = { list.Get() };
        queue->ExecuteCommandLists(1, lists);
        ++fenceValue;
        HRESULT hr = queue->Signal(fence.Get(), fenceValue);
        if (FAILED(hr)) { err = "queue Signal"; return false; }
        hr = fence->SetEventOnCompletion(fenceValue, evt);
        if (FAILED(hr)) { err = "SetEventOnCompletion"; return false; }
        if (WaitForSingleObject(evt, 30000) != WAIT_OBJECT_0) {
            char b[256];
            std::snprintf(b, sizeof(b), "GPU wait timed out (30 s), %s",
                removalReasonText().c_str());
            err = b;
            return false;
        }
        return true;
    }

    // 同一 allocator/list 复用：等 GPU 空闲后 Reset。
    bool resetList(std::string& err) {
        HRESULT hr = alloc->Reset();
        if (FAILED(hr)) { err = "allocator Reset"; return false; }
        hr = list->Reset(alloc.Get(), nullptr);
        if (FAILED(hr)) { err = "list Reset"; return false; }
        return true;
    }
};

// ---------------------------------------------------------------------------
// 探针主体
// ---------------------------------------------------------------------------

struct CreateOutcome {
    const char* api = "(none)";
    uint32_t flags = 0;
    uint32_t rc = 0xFFFFFFFFu;
    bool kept = false;   // true → context 被保留用于后续 dispatch
};

const char* createFlagText(uint32_t flags) {
    return (flags & FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA)
        ? "TRY_FORCE_WMMA" : "default(no WMMA force)";
}

// ffx_api.h 明确要求："Pointers passed in desc must remain live until
// ffxDestroyContext is called on the context." 所以创建描述符必须**堆分配**并
// 活到 context 销毁之后；用栈变量会在 tryCreate 返回时释放（provider 之后仍会
// 读这块内存，是真实的 UB 来源）。
struct CreateDescs {
    ffxCreateBackendDX12Desc backend{};
    ffxCreateContextDescRadianceCache desc{};
};

ffxContext tryCreate(ApiSet& api, ID3D12Device* device, uint32_t flags,
    CreateOutcome& out, std::unique_ptr<CreateDescs>& keep,
    uint32_t maxInference = kMaxSamples, uint32_t maxTraining = kMaxSamples) {
    out.api = api.source;
    out.flags = flags;

    keep.reset(new CreateDescs());
    CreateDescs& k = *keep;

    k.backend.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
    k.backend.header.pNext = nullptr;
    k.backend.device = device;

    k.desc.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE;
    k.desc.header.pNext = &k.backend.header;   // radiancecache -> backend
    k.desc.flags = flags;
    k.desc.version = FFX_RADIANCECACHE_VERSION;
    k.desc.maxInferenceSampleCount = maxInference;
    k.desc.maxTrainingSampleCount = maxTraining;

    nrcLog("CreateContext[%s] flags=%s version=0x%08x (0.9.0) "
           "maxInferenceSamples=%u maxTrainingSamples=%u ...",
        api.source, createFlagText(flags), (unsigned)k.desc.version,
        k.desc.maxInferenceSampleCount, k.desc.maxTrainingSampleCount);

    ffxContext ctx = nullptr;
    const double t0 = nowMs();
    const uint32_t rc = api.createContext(&ctx, &k.desc.header, nullptr);
    const double dt = nowMs() - t0;
    const HRESULT removed = device->GetDeviceRemovedReason();

    out.rc = rc;
    if (rc != FFX_API_RETURN_OK || !ctx) {
        nrcLog("CreateContext[%s] flags=%s -> FAIL %s (rc=%u) after %.1f ms "
               "(deviceRemovedReason=0x%08x)",
            api.source, createFlagText(flags), returnCodeText(rc), rc, dt,
            (unsigned)removed);
        return nullptr;
    }
    nrcLog("CreateContext[%s] flags=%s -> OK ctx=%p after %.1f ms "
           "(deviceRemovedReason=0x%08x)",
        api.source, createFlagText(flags), (void*)ctx, dt, (unsigned)removed);
    return ctx;
}

struct ProbeResult {
    int hr = (int)0x80004005u;   // E_FAIL
    std::string summary = "FAIL: probe did not run";
};

}  // namespace

int runNrcSmokeTest(std::string& summaryOut) {
    ProbeResult pr;

    // 缓冲区尺寸：**只按文档化布局算**，不再用"1024 B/sample"这类猜测值。
    // 冒烟测用小规模（64 samples）：2816 / 768 / 2816 / 768 / 8 字节。
    const UINT64 predInBytes = (UINT64)kInputRecordBytes * kMaxSamples;
    const UINT64 predOutBytes = (UINT64)kOutputRecordBytes * kMaxSamples;
    const UINT64 trainInBytes = predInBytes;
    const UINT64 trainTargetBytes = predOutBytes;
    const UINT64 counterBytes = kCounterBytes;

    nrcLog("=== FidelityFX Radiance Caching 0.9.0 de-risk probe (standalone) ===");
    nrcLog("diag sink: %s", ::dx12mc::diagLogPath());
    nrcLog("layout (SDK v2.4.0 radiance-cache.md §Data Layout and Packing): "
           "input=%u B (11 x f32), output=%u B (3 x f32), counters=%u B (2 x u32); "
           "probe scale = %u samples",
        kInputRecordBytes, kOutputRecordBytes, (unsigned)kCounterBytes, kMaxSamples);
    nrcLog("nrc: expected buffer bytes predIn=%llu predOut=%llu trainIn=%llu "
           "trainTarget=%llu counters=%llu",
        (unsigned long long)predInBytes, (unsigned long long)predOutBytes,
        (unsigned long long)trainInBytes, (unsigned long long)trainTargetBytes,
        (unsigned long long)counterBytes);

    // ---- 1. 模块加载 ------------------------------------------------------
    HMODULE hProvider = loadByCandidates(L"amd_fidelityfx_radiancecache_dx12.dll");
    HMODULE hLoader = loadByCandidates(L"amd_fidelityfx_loader_dx12.dll");
    if (!hLoader) hLoader = loadByCandidates(L"amd_fidelityfx_dx12.dll");  // 1.x 旧名
    nrcLog("modules: provider=%s loader=%s", hProvider ? "loaded" : "MISSING",
        hLoader ? "loaded" : "MISSING");
    if (!hProvider) {
        pr.hr = (int)0x8007007Eu;   // HRESULT_FROM_WIN32(ERROR_MOD_NOT_FOUND)
        pr.summary = "FAIL: amd_fidelityfx_radiancecache_dx12.dll could not be loaded";
        nrcLog("%s", pr.summary.c_str());
        summaryOut = pr.summary;
        return pr.hr;
    }

    // ---- 2. ffx-api 入口（两条路径）--------------------------------------
    ApiSet viaLoader;
    ApiSet viaProvider;
    const bool loaderOk = bindApi(viaLoader, hLoader, "loader");
    const bool providerOk = bindApi(viaProvider, hProvider, "provider-direct");
    if (!loaderOk && !providerOk) {
        pr.hr = (int)0x80004005u;
        pr.summary = "FAIL: no ffx-api entry points resolved from loader or provider";
        nrcLog("%s", pr.summary.c_str());
        summaryOut = pr.summary;
        return pr.hr;
    }
    if (loaderOk) hookProviderMessages(viaLoader);
    if (providerOk) hookProviderMessages(viaProvider);

    // ---- 3. 设备 ----------------------------------------------------------
    ComPtr<ID3D12Device> device;
    {
        const bool dbgLayer = enableDebugLayerIfRequested();
        if (dbgLayer) nrcLog("D3D12 debug layer: enabled (DX12_NRC_DEBUG_LAYER=1)");
        const D3D_FEATURE_LEVEL levels[] = {
            D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1,
            D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_11_0,
        };
        D3D_FEATURE_LEVEL got = (D3D_FEATURE_LEVEL)0;
        for (auto lvl : levels) {
            if (SUCCEEDED(D3D12CreateDevice(nullptr, lvl, IID_PPV_ARGS(device.GetAddressOf())))) {
                got = lvl;
                break;
            }
            device.Reset();
        }
        if (!device && dbgLayer) {
            // 调试层缺失时 D3D12CreateDevice 会失败 → 关掉调试层重试一次。
            nrcLog("D3D12CreateDevice failed with debug layer enabled; retrying without");
            for (auto lvl : levels) {
                if (SUCCEEDED(D3D12CreateDevice(nullptr, lvl, IID_PPV_ARGS(device.GetAddressOf())))) {
                    got = lvl;
                    break;
                }
                device.Reset();
            }
        }
        if (!device) {
            pr.hr = (int)0x80004005u;
            pr.summary = "FAIL: D3D12CreateDevice failed at all feature levels";
            nrcLog("%s", pr.summary.c_str());
            summaryOut = pr.summary;
            return pr.hr;
        }
        nrcLog("device: FL %u_%u adapter=%s",
            ((unsigned)got >> 12) & 0xF, ((unsigned)got >> 8) & 0xF,
            adapterNameOf(device.Get()).c_str());
    }

    // ---- 4. 着色器模型 / WMMA / Agility ----------------------------------
    // 着色器模型上限：注意 D3D12_FEATURE_DATA_D3D12_OPTIONS **没有**
    // HighestShaderModel 字段（Windows SDK 10.0.26100.0，d3d12.h:2527）；
    // 该字段属于 D3D12_FEATURE_DATA_SHADER_MODEL（d3d12.h:2620），
    // 用 D3D12_FEATURE_SHADER_MODEL 查询。两个都探一遍，日志里写清楚。
    {
        D3D12_FEATURE_DATA_D3D12_OPTIONS opts{};
        if (SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, &opts,
                sizeof(opts)))) {
            // ResourceHeapTier 直接相关：provider 里有一条
            // "D3D12_RESOURCE_HEAP_TIER_2 not supported" 的告警字符串。
            nrcLog("D3D12_OPTIONS: ResourceBindingTier=%d ResourceHeapTier=%d "
                   "TiledResourcesTier=%d TypedUAVLoadAdditionalFormats=%d "
                   "(struct has no HighestShaderModel field)",
                (int)opts.ResourceBindingTier, (int)opts.ResourceHeapTier,
                (int)opts.TiledResourcesTier, (int)opts.TypedUAVLoadAdditionalFormats);
        }
    }

    D3D_SHADER_MODEL highestSm = D3D_SHADER_MODEL_NONE;
    {
        D3D12_FEATURE_DATA_SHADER_MODEL smQuery{};
        smQuery.HighestShaderModel = D3D_HIGHEST_SHADER_MODEL;
        if (SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL,
                &smQuery, sizeof(smQuery)))) {
            highestSm = smQuery.HighestShaderModel;
        }
    }
    nrcLog("D3D12_FEATURE_SHADER_MODEL.HighestShaderModel = 0x%x (SM %s)",
        (unsigned)highestSm, shaderModelText(highestSm).c_str());

    D3D12_FEATURE_DATA_D3D12_OPTIONS9 opts9{};
    bool waveMmaOk = false;
    if (SUCCEEDED(device->CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS9, &opts9,
            sizeof(opts9)))) {
        waveMmaOk = opts9.WaveMMATier >= D3D12_WAVE_MMA_TIER_1_0;
        nrcLog("WaveMMATier = %d -> WMMA %s", (int)opts9.WaveMMATier,
            waveMmaOk ? "available (TRY_FORCE_WMMA should be creatable)"
                      : "unavailable (TRY_FORCE_WMMA expected to fail with ErrorParameter)");
    } else {
        nrcLog("WaveMMATier: D3D12_OPTIONS9 query unsupported");
    }
    logAgilityState();

    // ---- 4b. D3D12 控制组 --------------------------------------------------
    // 在做任何 ffx 调用**之前**先跑一次纯 D3D12 的 copy+submit+fence。
    // 作用：把"这台机器上 D3D12 本身能不能用"与"AMD provider 做了什么"分开。
    // 若控制组失败 → 探针自身的 D3D12 用法有问题；若控制组成功而 NRC 之后失败
    // → 说明 provider 的副作用破坏了后续 D3D12 状态。
    {
        GpuCtx ctrl;
        std::string cerr;
        ComPtr<ID3D12Resource> a, b, aUp, bRead;
        const D3D12_RESOURCE_FLAGS nf = D3D12_RESOURCE_FLAG_NONE;
        bool ok = ctrl.init(device.Get(), cerr);
        if (ok) ok = createBuffer(device.Get(), 256, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, nf, a, cerr, "ctrl A");
        if (ok) ok = createBuffer(device.Get(), 256, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, nf, b, cerr, "ctrl B");
        if (ok) ok = createBuffer(device.Get(), 256, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, nf, aUp, cerr, "ctrl A up");
        if (ok) ok = createBuffer(device.Get(), 256, D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST, nf, bRead, cerr, "ctrl B read");
        uint32_t pattern[64];
        for (int i = 0; i < 64; ++i) pattern[i] = 0xC0FFEE00u + (uint32_t)i;
        if (ok) {
            fillMapped(aUp.Get(), pattern, sizeof(pattern));
            ID3D12GraphicsCommandList* l = ctrl.list.Get();
            transition(l, a.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
            transition(l, b.Get(), D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
            l->CopyBufferRegion(a.Get(), 0, aUp.Get(), 0, 256);
            transition(l, a.Get(), D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
            l->CopyBufferRegion(b.Get(), 0, a.Get(), 0, 256);
            transition(l, b.Get(), D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
            l->CopyBufferRegion(bRead.Get(), 0, b.Get(), 0, 256);
            ok = ctrl.submitAndWait(cerr);
        }
        bool match = false;
        if (ok) {
            void* mapped = nullptr;
            D3D12_RANGE range{0, 256};
            if (SUCCEEDED(bRead->Map(0, &range, &mapped)) && mapped) {
                match = std::memcmp(mapped, pattern, sizeof(pattern)) == 0;
                D3D12_RANGE none{0, 0};
                bRead->Unmap(0, &none);
            }
        }
        if (ctrl.evt) CloseHandle(ctrl.evt);
        nrcLog("control: plain D3D12 copy+submit+fence -> %s%s%s",
            ok ? "submit OK" : "FAILED", ok ? ", readback " : "",
            ok ? (match ? "matches" : "MISMATCH") : "");
        if (!ok) nrcLog("control: error = %s", cerr.c_str());
    }

    // NRC 0.9.0 是 compute/neural 效果：SM 6.6 是 Agility/驱动侧的常见门槛。
    if (highestSm < D3D_SHADER_MODEL_6_6) {
        nrcLog("WARNING: HighestShaderModel < 6.6 - the NRC WMMA backend and "
               "possibly SM 6.6 reference shaders cannot be created here");
    }

    // -----------------------------------------------------------------------
    // 5. GPU 资源 + 上传（**必须在 CreateContext 之前**）
    //
    // 实测到的顺序敏感性：如果先 ffxCreateContext(RadianeCache) 再新建 D3D12
    // 命令列表并提交，ID3D12GraphicsCommandList::Close() 会返回 E_INVALIDARG
    // (0x80070057)，而此时 GetDeviceRemovedReason() 仍然是 S_OK。同一段提交
    // 代码在 context 创建之前跑完全正常。所以：所有 D3D12 对象、所有上传都放
    // 在 context 之前完成，dispatch 复用同一条长期存活的命令列表。
    // -----------------------------------------------------------------------
    std::string err;
    ComPtr<ID3D12Resource> predIn, predOut, trainIn, trainTarget, counters;
    ComPtr<ID3D12Resource> predOutRead, counterRead;
    ComPtr<ID3D12Resource> predInUp, trainInUp, trainTargetUp, predOutUp, counterUp;
    GpuCtx gpu;

    auto fail = [&](const std::string& why, int hr) {
        nrcLog("FAIL: %s", why.c_str());
        pr.hr = hr;
        pr.summary = "FAIL: " + why;
        summaryOut = pr.summary;
    };

    // 五个数据缓冲区都带 ALLOW_UNORDERED_ACCESS。
    // 原因（踩过的坑）：D3D12 不允许把一个**未声明** D3D12_RESOURCE_FLAG_ALLOW_
    // UNORDERED_ACCESS 的资源转换到 UNORDERED_ACCESS 状态；这种非法 barrier 在
    // 无调试层时不会立刻报错，而是在 ID3D12GraphicsCommandList::Close() 处返回
    // E_INVALIDARG(0x80070057)，非常难定位。NRC 对这批缓冲区可能 SRV 读也可能
    // UAV 写，所以统一按 UAV 资源创建。
    const D3D12_RESOURCE_FLAGS uavFlags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    const D3D12_RESOURCE_FLAGS noFlags = D3D12_RESOURCE_FLAG_NONE;
    if (!createBuffer(device.Get(), predInBytes, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, uavFlags, predIn, err, "predictionInputs") ||
        !createBuffer(device.Get(), predOutBytes, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, uavFlags,
            predOut, err, "predictionOutputs") ||
        !createBuffer(device.Get(), trainInBytes, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, uavFlags, trainIn, err, "trainInputs") ||
        !createBuffer(device.Get(), trainTargetBytes, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, uavFlags, trainTarget, err, "trainTargets") ||
        !createBuffer(device.Get(), counterBytes, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, uavFlags,
            counters, err, "sampleCounters")) {
        fail("buffer creation: " + err, (int)0x8007000Eu);
        return pr.hr;
    }
    if (!createBuffer(device.Get(), predInBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, noFlags, predInUp, err, "predIn staging") ||
        !createBuffer(device.Get(), trainInBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, noFlags, trainInUp, err, "trainIn staging") ||
        !createBuffer(device.Get(), trainTargetBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, noFlags, trainTargetUp, err, "trainTarget staging") ||
        !createBuffer(device.Get(), predOutBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, noFlags, predOutUp, err, "predOut staging") ||
        !createBuffer(device.Get(), counterBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, noFlags, counterUp, err, "counter staging") ||
        !createBuffer(device.Get(), predOutBytes, D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST, noFlags, predOutRead, err, "predOut readback") ||
        !createBuffer(device.Get(), counterBytes, D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST, noFlags, counterRead, err, "counter readback")) {
        fail("staging/readback creation: " + err, (int)0x8007000Eu);
        return pr.hr;
    }

    // 输入：常量、且是文档化编码域内的合法记录（[0,1] 归一化域）。常量输入让
    // "未训练模型输出 0" 与 "GPU 什么都没写" 仍然可以区分（后者保持哨兵）。
    CacheInputRecord sample{};
    sample.position[0] = 0.5f; sample.position[1] = 0.5f; sample.position[2] = 0.5f;
    sample.normal[0] = 0.0f;   sample.normal[1] = 0.5f;    // 归一化极坐标（+Z 极）
    sample.viewDir[0] = 0.0f;  sample.viewDir[1] = 0.5f;
    sample.albedo[0] = 0.18f;  sample.albedo[1] = 0.18f;   sample.albedo[2] = 0.18f;
    sample.roughness = 0.5f;

    CacheOutputRecord target{};
    target.radiance[0] = 0.25f; target.radiance[1] = 0.5f; target.radiance[2] = 0.75f;

    std::vector<uint8_t> inputPattern((size_t)predInBytes);
    for (size_t off = 0; off + sizeof(sample) <= inputPattern.size(); off += sizeof(sample)) {
        std::memcpy(inputPattern.data() + off, &sample, sizeof(sample));
    }
    std::vector<uint8_t> trainTargetPattern((size_t)trainTargetBytes);
    for (size_t off = 0; off + sizeof(target) <= trainTargetPattern.size();
         off += sizeof(target)) {
        std::memcpy(trainTargetPattern.data() + off, &target, sizeof(target));
    }
    std::vector<uint32_t> sentinelPattern((size_t)(predOutBytes / 4), kSentinel);
    std::vector<uint32_t> counterInit((size_t)(counterBytes / 4), 0u);
    counterInit[0] = kMaxSamples;   // inferenceSampleCount
    counterInit[1] = kMaxSamples;   // trainingSampleCount

    fillMapped(predInUp.Get(), inputPattern.data(), (size_t)predInBytes);
    fillMapped(trainInUp.Get(), inputPattern.data(), (size_t)trainInBytes);
    fillMapped(trainTargetUp.Get(), trainTargetPattern.data(), (size_t)trainTargetBytes);
    fillMapped(predOutUp.Get(), sentinelPattern.data(), (size_t)predOutBytes);
    fillMapped(counterUp.Get(), counterInit.data(), (size_t)counterBytes);

    if (!gpu.init(device.Get(), err)) {
        fail("gpu context: " + err, (int)0x80004005u);
        return pr.hr;
    }

    // 上传 + 状态切到 UNORDERED_ACCESS。
    // 选 UAV 态的理由：NRC 的 compute pass 对同一批缓冲区既可能走 SRV 读，
    // 也可能走 UAV 读写；UAV → shader-read 是 D3D12 允许的隐式提升，反过来
    // 则需要显式 barrier。统一 UAV 态让两种绑定都合法。
    {
        ID3D12Resource* dsts[] = { predIn.Get(), predOut.Get(), trainIn.Get(),
            trainTarget.Get(), counters.Get() };
        ID3D12Resource* srcs[] = { predInUp.Get(), predOutUp.Get(), trainInUp.Get(),
            trainTargetUp.Get(), counterUp.Get() };
        UINT64 sizes[] = { predInBytes, predOutBytes, trainInBytes,
            trainTargetBytes, counterBytes };
        const char* names[] = { "predictionInputs", "predictionOutputs", "trainInputs",
            "trainTargets", "sampleCounters" };
        // 逐个 buffer 单独提交：一旦某个副本/状态转换非法，日志能指到具体是哪个。
        for (int i = 0; i < 5; ++i) {
            ID3D12GraphicsCommandList* list = gpu.list.Get();
            transition(list, dsts[i], D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST);
            list->CopyBufferRegion(dsts[i], 0, srcs[i], 0, sizes[i]);
            transition(list, dsts[i], D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            if (!gpu.submitAndWait(err)) {
                dumpInfoQueue(device.Get(), "upload submit failed");
                nrcLog("upload: buffer #%d (%s, %llu B) FAILED: %s", i, names[i],
                    (unsigned long long)sizes[i], err.c_str());
                fail("upload submit buffer " + std::string(names[i]) + ": " + err,
                    (int)0x80004005u);
                return pr.hr;
            }
            nrcLog("upload: buffer #%d (%s, %llu B) -> UAV ok", i, names[i],
                (unsigned long long)sizes[i]);
            if (!gpu.resetList(err)) {
                fail("list reset: " + err, (int)0x80004005u);
                return pr.hr;
            }
        }
    }
    nrcLog("gpu: 5 buffers uploaded and left in UNORDERED_ACCESS (before CreateContext)");

    // ---- 6. 版本枚举 -------------------------------------------------------
    if (loaderOk) logAvailableVersions(viaLoader, device.Get());
    if (providerOk) logAvailableVersions(viaProvider, device.Get());

    // ---- 7. CreateContext 四种组合 ----------------------------------------
    // 顺序：官方 loader 优先（默认 → 强制 WMMA），然后 provider 直连（同上）。
    // 首个成功的组合保留给 dispatch 使用，其余立即销毁。
    struct Source {
        ApiSet* api;
        bool usable;
    };
    const Source sources[] = {
        { &viaLoader, loaderOk },
        { &viaProvider, providerOk },
    };
    const uint32_t flagCombos[] = {
        0u,
        (uint32_t)FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA,
    };

    ffxContext ctx = nullptr;
    ApiSet* ctxApi = nullptr;
    std::vector<CreateOutcome> outcomes;
    // 每个创建描述符都要活到对应 context 销毁（见 CreateDescs 注释）。
    std::vector<std::unique_ptr<CreateDescs>> descKeep;
    std::string createSummary;

    for (const auto& src : sources) {
        if (!src.usable) continue;
        for (uint32_t flags : flagCombos) {
            CreateOutcome oc{};
            std::unique_ptr<CreateDescs> keep;
            ffxContext c = tryCreate(*src.api, device.Get(), flags, oc, keep);
            descKeep.push_back(std::move(keep));
            if (createSummary.empty()) {
                char b[192];
                std::snprintf(b, sizeof(b), "%s/%s=%s", oc.api, createFlagText(flags),
                    returnCodeText(oc.rc));
                createSummary = b;
            } else {
                char b[192];
                std::snprintf(b, sizeof(b), "; %s/%s=%s", oc.api, createFlagText(flags),
                    returnCodeText(oc.rc));
                createSummary += b;
            }
            if (c && !ctx) {
                ctx = c;
                ctxApi = src.api;
                oc.kept = true;
                outcomes.push_back(oc);
                logProviderVersion(*ctxApi, ctx);
                continue;
            }
            if (c) {
                // 已有候选 context → 这份只作为"该组合可创建"的证据，随即释放。
                const uint32_t drc = src.api->destroyContext(&c, nullptr);
                nrcLog("CreateContext[%s] flags=%s extra context destroyed (rc=%u)",
                    src.api->source, createFlagText(flags), drc);
            }
            outcomes.push_back(oc);
        }
    }

    if (!ctx) {
        // 本探针最重要的负面结果：写清楚确切失败码，不伪造成功。
        pr.hr = (int)0x80004005u;
        for (const auto& oc : outcomes) {
            if (oc.rc != FFX_API_RETURN_OK) { pr.hr = hresultForFfx(oc.rc); break; }
        }
        pr.summary = "FAIL: ffxCreateContext(RadianceCache 0.9.0) failed on every path: "
            + createSummary;
        nrcLog("%s", pr.summary.c_str());
        nrcLog("NOTE: failure reason strings (if any) appear above as "
               "'provider ERROR: ...' lines from the ffx debug callback");
        summaryOut = pr.summary;
        return pr.hr;
    }
    nrcLog("context: using api[%s] for dispatch", ctxApi->source);

    // ---- 8. 推理 dispatch + 读回（同一次提交）------------------------------
    ffxDispatchDescRadianceCache d{};
    d.header.type = FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE;
    d.header.pNext = nullptr;
    d.commandList = (void*)gpu.list.Get();
    // FFX 可见的 size/stride 逐个显式设定 + 断言（stride 默认会是 1，见
    // nrcBindBufferContract 里对 ffx_api_dx12.h:221 的说明）。
    d.predictionInputs = ffxApiGetResourceDX12(predIn.Get(), FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    d.predictionOutputs = ffxApiGetResourceDX12(predOut.Get(), FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    d.trainInputs = ffxApiGetResourceDX12(trainIn.Get(), FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    d.trainTargets = ffxApiGetResourceDX12(trainTarget.Get(), FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    d.sampleCounters = ffxApiGetResourceDX12(counters.Get(), FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);

    bool contractOk = true;
    contractOk &= nrcBindBufferContract("predictionInputs", d.predictionInputs,
        kInputRecordBytes, kMaxSamples, predInBytes);
    contractOk &= nrcBindBufferContract("predictionOutputs", d.predictionOutputs,
        kOutputRecordBytes, kMaxSamples, predOutBytes);
    contractOk &= nrcBindBufferContract("trainInputs", d.trainInputs,
        kInputRecordBytes, kMaxSamples, trainInBytes);
    contractOk &= nrcBindBufferContract("trainTargets", d.trainTargets,
        kOutputRecordBytes, kMaxSamples, trainTargetBytes);
    contractOk &= nrcBindBufferContract("sampleCounters", d.sampleCounters,
        kCounterRecordBytes, kCounterElements, counterBytes);
    if (!contractOk) {
        fail("resource contract violation: a buffer's FFX stride/size is not the "
             "documented record layout (see STRIDE ASSERT FAILED lines above)",
            (int)0x80070057u);
        return pr.hr;
    }

    d.flags = FFX_RADIANCE_CACHE_DISPATCH_INFERENCE;
    d.overrides.learningRate = 0.0f;
    d.overrides.weightSmoothing = 0.0f;

    nrcLog("dispatch: flags=INFERENCE list=%p predIn=%llu B predOut=%llu B "
           "trainIn=%llu B trainTarget=%llu B counters=%llu B",
        (void*)gpu.list.Get(), (unsigned long long)predInBytes,
        (unsigned long long)predOutBytes, (unsigned long long)trainInBytes,
        (unsigned long long)trainTargetBytes, (unsigned long long)counterBytes);

    volatile LONG crashed = 0;
    const double dt0 = nowMs();
    const uint32_t drc = dispatchGuarded(ctxApi->dispatch, &ctx, &d, &crashed);
    const double dtDispatch = nowMs() - dt0;

    if (crashed) {
        fail("ffxDispatch(INFERENCE) raised a native exception inside the AMD backend "
             "(SEH); no GPU work submitted", (int)0x80004005u);
        return pr.hr;
    }
    nrcLog("dispatch: ffxDispatch(INFERENCE) -> %s (rc=%u) in %.2f ms "
           "(cpu-side recording only; GPU work runs on submit)",
        returnCodeText(drc), drc, dtDispatch);
    if (drc != FFX_API_RETURN_OK) {
        fail(std::string("ffxDispatch(INFERENCE) failed: ") + returnCodeText(drc)
            + " (rc=" + std::to_string(drc) + ")", hresultForFfx(drc));
        return pr.hr;
    }

    // 同一个命令列表里追加读回拷贝，然后一次提交。
    {
        ID3D12GraphicsCommandList* list = gpu.list.Get();
        // UAV 屏障不能省：UAV 写之后紧跟 CopyBufferRegion，缺少屏障时读回会和
        // shader 竞争（实测表现为部分 word 返回旧值，看起来像"nondeterminism"）。
        D3D12_RESOURCE_BARRIER uavBarrier{};
        uavBarrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        uavBarrier.UAV.pResource = predOut.Get();
        list->ResourceBarrier(1, &uavBarrier);
        transition(list, predOut.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        list->CopyBufferRegion(predOutRead.Get(), 0, predOut.Get(), 0, predOutBytes);
        transition(list, counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        list->CopyBufferRegion(counterRead.Get(), 0, counters.Get(), 0, counterBytes);
    }
    if (!gpu.submitAndWait(err)) {
        dumpInfoQueue(device.Get(), "dispatch submit failed");
        fail("dispatch submit/readback: " + err, (int)0x80004005u);
        return pr.hr;
    }
    nrcLog("submit: GPU finished (fence value %llu)", (unsigned long long)gpu.fenceValue);

    size_t changedWords = 0, nonzeroWords = 0, firstChanged = SIZE_MAX, lastChanged = 0;
    uint32_t head[8] = {};
    {
        void* mapped = nullptr;
        D3D12_RANGE range{0, (SIZE_T)predOutBytes};
        if (FAILED(predOutRead->Map(0, &range, &mapped)) || !mapped) {
            fail("predictionOutputs readback map failed", (int)0x80004005u);
            return pr.hr;
        }
        const uint32_t* w = static_cast<const uint32_t*>(mapped);
        const size_t n = (size_t)(predOutBytes / 4);
        for (size_t i = 0; i < n; ++i) {
            if (w[i] != kSentinel) {
                ++changedWords;
                if (firstChanged == SIZE_MAX) firstChanged = i;
                lastChanged = i;
            }
            if (w[i] != 0u) ++nonzeroWords;
        }
        for (int i = 0; i < 8; ++i) head[i] = w[i];
        D3D12_RANGE none{0, 0};
        predOutRead->Unmap(0, &none);
    }

    uint32_t countersAfter[4] = {};
    {
        void* mapped = nullptr;
        D3D12_RANGE range{0, (SIZE_T)counterBytes};
        if (SUCCEEDED(counterRead->Map(0, &range, &mapped)) && mapped) {
            std::memcpy(countersAfter, mapped, sizeof(countersAfter));
            D3D12_RANGE none{0, 0};
            counterRead->Unmap(0, &none);
        }
    }

    // 期望写入 word 数：文档化布局下每个采样 12 B = 3 个 word。
    // 旧 stride-1 行为是 2 + max(32, N/4) 个 word（差 12 倍）。
    const double expectedOutWords = 3.0 * (double)kMaxSamples;
    const double oldStrideWords = 2.0 + (double)((kMaxSamples / 4 > 32) ? kMaxSamples / 4 : 32);

    nrcLog("readback: predictionOutputs words changed vs sentinel(0x%08x): %llu / %llu "
           "(first=%llu last=%llu)",
        kSentinel, (unsigned long long)changedWords,
        (unsigned long long)(predOutBytes / 4),
        firstChanged == SIZE_MAX ? 0ull : (unsigned long long)firstChanged,
        (unsigned long long)lastChanged);
    nrcLog("readback: word-count law -> measured=%llu, documented 3 x N=%.0f, "
           "old stride-1 law=%.0f",
        (unsigned long long)changedWords, expectedOutWords, oldStrideWords);
    nrcLog("readback: predictionOutputs non-zero words: %llu / %llu",
        (unsigned long long)nonzeroWords, (unsigned long long)(predOutBytes / 4));
    nrcLog("readback: predictionOutputs[0..7] = %08x %08x %08x %08x %08x %08x %08x %08x",
        head[0], head[1], head[2], head[3], head[4], head[5], head[6], head[7]);
    nrcLog("readback: sampleCounters[0..3] = %u %u %u %u (pre-dispatch %u %u 0 0)",
        countersAfter[0], countersAfter[1], countersAfter[2], countersAfter[3],
        counterInit[0], counterInit[1]);

    if (changedWords == 0) {
        fail("predictionOutputs still equals the sentinel after dispatch - the GPU "
             "did not write to it (inference produced no observable output)",
            (int)0x80004005u);
        return pr.hr;
    }

    // ---- 8b. 额外证据：TRY_FORCE_WMMA 的 context 也能真正 dispatch ----------
    // 动机：D3D12 报 WaveMMATier=0，但 provider 接受 TRY_FORCE_WMMA 并成功建出
    // context。两者矛盾，所以这里在强制 WMMA 的 context 上再跑一次完整推理 +
    // 读回，直接证明"强制 WMMA 路径"是真的能出结果，而不只是能创建。
    // 失败只记 WARN，不影响前面的 PASS。
    std::string wmmaText = "not attempted (loader path unavailable)";
    if (loaderOk) {
        CreateOutcome woc{};
        std::unique_ptr<CreateDescs> wkeep;
        ffxContext wctx = tryCreate(viaLoader, device.Get(),
            (uint32_t)FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA, woc, wkeep);
        descKeep.push_back(std::move(wkeep));
        if (!wctx) {
            wmmaText = std::string("CreateContext failed: ") + returnCodeText(woc.rc);
            nrcLog("wmma-path: not dispatchable - %s", wmmaText.c_str());
        } else {
            // 重新灌哨兵（上一次读回把 predOut 留在了 COPY_SOURCE）。
            bool ok = gpu.resetList(err);
            if (ok) {
                ID3D12GraphicsCommandList* l = gpu.list.Get();
                transition(l, predOut.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST);
                l->CopyBufferRegion(predOut.Get(), 0, predOutUp.Get(), 0, predOutBytes);
                transition(l, predOut.Get(), D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                ok = gpu.submitAndWait(err) && gpu.resetList(err);
            }
            if (ok) {
                volatile LONG crashedW = 0;
                const uint32_t wrc =
                    dispatchGuarded(viaLoader.dispatch, &wctx, &d, &crashedW);
                if (crashedW) {
                    wmmaText = "native exception (SEH) inside AMD backend";
                } else if (wrc != FFX_API_RETURN_OK) {
                    wmmaText = std::string("dispatch ") + returnCodeText(wrc);
                } else {
                    // 读回同一批资源。
                    ID3D12GraphicsCommandList* l = gpu.list.Get();
                    {
                        D3D12_RESOURCE_BARRIER ub{};
                        ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
                        ub.UAV.pResource = predOut.Get();
                        l->ResourceBarrier(1, &ub);
                    }
                    transition(l, predOut.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE);
                    l->CopyBufferRegion(predOutRead.Get(), 0, predOut.Get(), 0,
                        predOutBytes);
                    if (gpu.submitAndWait(err)) {
                        void* mapped = nullptr;
                        D3D12_RANGE range{0, (SIZE_T)predOutBytes};
                        size_t wChanged = 0;
                        if (SUCCEEDED(predOutRead->Map(0, &range, &mapped)) && mapped) {
                            const uint32_t* w = static_cast<const uint32_t*>(mapped);
                            for (size_t i = 0; i < (size_t)(predOutBytes / 4); ++i) {
                                if (w[i] != kSentinel) ++wChanged;
                            }
                            D3D12_RANGE none{0, 0};
                            predOutRead->Unmap(0, &none);
                        }
                        char b[192];
                        std::snprintf(b, sizeof(b),
                            "dispatch OK, predictionOutputs %llu/%llu words changed",
                            (unsigned long long)wChanged,
                            (unsigned long long)(predOutBytes / 4));
                        wmmaText = b;
                        // 还原 predOut 状态，后面的 training 段假设它是 COPY_SOURCE。
                        if (gpu.resetList(err)) {
                            transition(gpu.list.Get(), predOut.Get(),
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                            gpu.submitAndWait(err);
                        }
                    } else {
                        wmmaText = "readback submit failed: " + err;
                    }
                }
            } else {
                wmmaText = "sentinel restore failed: " + err;
            }
            nrcLog("wmma-path: %s", wmmaText.c_str());
            const uint32_t wdrc = viaLoader.destroyContext(&wctx, nullptr);
            nrcLog("wmma-path: DestroyContext -> %s (rc=%u)",
                returnCodeText(wdrc), wdrc);
        }
    }

    // ---- 9. 次级证据：training dispatch 是否被接受 --------------------------
    // 不作为 PASS 依据：training 的可观测输出在无文档的权重缓冲区里，本探针
    // 只能证明调用被 backend 接受且不崩。
    std::string trainText = "not attempted";
    {
        if (!gpu.resetList(err)) {
            trainText = "skipped (list reset failed: " + err + ")";
        } else {
            transition(gpu.list.Get(), predOut.Get(),
                D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            transition(gpu.list.Get(), counters.Get(),
                D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            ffxDispatchDescRadianceCache t = d;
            t.commandList = (void*)gpu.list.Get();
            t.flags = FFX_RADIANCE_CACHE_DISPATCH_TRAINING;
            volatile LONG crashed2 = 0;
            const uint32_t trc = dispatchGuarded(ctxApi->dispatch, &ctx, &t, &crashed2);
            if (crashed2) {
                trainText = "native exception (SEH) inside AMD backend";
                nrcLog("dispatch: ffxDispatch(TRAINING) raised a native exception (SEH)");
            } else {
                char b[160];
                std::snprintf(b, sizeof(b), "%s (rc=%u)", returnCodeText(trc), trc);
                trainText = b;
                nrcLog("dispatch: ffxDispatch(TRAINING) -> %s", trainText.c_str());
            }
            // 即使 training 失败，命令列表里也可能有残留记录 → 关掉并等 GPU。
            if (!gpu.submitAndWait(err)) {
                nrcLog("dispatch: TRAINING submit note: %s", err.c_str());
                trainText += " [submit note: " + err + "]";
            }
        }
    }

    // ---- 10. 清理 ----------------------------------------------------------
    {
        const uint32_t drc2 = ctxApi->destroyContext(&ctx, nullptr);
        nrcLog("DestroyContext[%s] -> %s (rc=%u)", ctxApi->source,
            returnCodeText(drc2), drc2);
    }
    if (gpu.evt) CloseHandle(gpu.evt);

    // ---- 11. 结论 ----------------------------------------------------------
    {
        char b[512];
        std::snprintf(b, sizeof(b),
            "PASS: NRC 0.9.0 ffx-api proven (create[%s] + INFERENCE dispatch + "
            "predictionOutputs written: %llu/%llu words changed, %llu non-zero); "
            "training=%s; wmma-forced=%s",
            ctxApi->source, (unsigned long long)changedWords,
            (unsigned long long)(predOutBytes / 4),
            (unsigned long long)nonzeroWords, trainText.c_str(), wmmaText.c_str());
        pr.summary = b;
    }
    nrcLog("%s", pr.summary.c_str());
    nrcLog("=== probe done ===");
    pr.hr = 0;   // S_OK
    summaryOut = pr.summary;
    return pr.hr;
}

// ===========================================================================
// 资源步长（stride）证明 —— 文档化 44 / 12 / 4 布局的端到端验证
//
// 只做"管线修复"的证明，**不**建 GI 采样管线（下一阶段）。逐条验证：
//   S1  五个缓冲区的 FFX stride 被显式设成 44 / 12 / 4，并硬断言（见
//       nrcBindBufferContract）——默认值会是 1（ffx_api_dx12.h:221）。
//   S2  写入规模 = 3 个 word/采样（12 B），而不是旧的 2 + max(32, N/4)。
//       用 1,024 / 65,536 / 929,778 三个 maxInferenceSampleCount 证明线性。
//   S3  相同输入连续两次 dispatch 逐 word 比对：stride 修好后应当 0 差异
//       （旧 stride 下实测 10–20% 的 word 不一致）。
//   S4  predictionOutputs[0..11] 当作 3 个 float3 辐射值读出，判断是否
//       有限 / 非负 / 不像 denormal 噪声。
//
// 缓冲区在 FFX 眼里是文档尺寸（44N / 12N / 8 B）；D3D12 分配尾部多 64 KiB
// 守卫区并灌独立图案 —— 越界写会落在守卫区里被读回抓到，而不是打挂设备。
// ===========================================================================
namespace {

struct StrideSlotSpec {
    const char* name;
    uint32_t stride;     // 文档化记录字节数
    uint32_t elements;   // 文档化元素数
    bool guard;          // 数据缓冲区：尾部多分配 kGuardBytes 并灌守卫图案
};

struct StrideSlot {
    StrideSlotSpec spec{};
    ComPtr<ID3D12Resource> res;    // DEFAULT（GPU 侧）
    ComPtr<ID3D12Resource> up;     // UPLOAD（CPU 侧初值，持久映射）
    ComPtr<ID3D12Resource> rb;     // READBACK（仅输出/计数器）
    void* upPtr = nullptr;
    void* rbPtr = nullptr;
    D3D12_RESOURCE_STATES state = D3D12_RESOURCE_STATE_COMMON;
    FfxApiResource ffx{};          // 交给 ffxDispatch 的句柄（stride/size 已覆盖）

    uint64_t documentedBytes() const {
        return (uint64_t)spec.stride * (uint64_t)spec.elements;
    }
    uint64_t allocBytes() const {
        return documentedBytes() + (spec.guard ? kGuardBytes : 0ull);
    }
};

bool initStrideSlot(ID3D12Device* dev, const StrideSlotSpec& spec, bool withReadback,
    StrideSlot& slot, std::string& err) {
    slot.spec = spec;
    const D3D12_RESOURCE_FLAGS uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    const D3D12_RESOURCE_FLAGS none = D3D12_RESOURCE_FLAG_NONE;
    if (!createBuffer(dev, slot.allocBytes(), D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON, uav, slot.res, err, spec.name)) {
        return false;
    }
    if (!createBuffer(dev, slot.allocBytes(), D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, none, slot.up, err, spec.name)) {
        return false;
    }
    if (withReadback && !createBuffer(dev, slot.allocBytes(), D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST, none, slot.rb, err, spec.name)) {
        return false;
    }
    D3D12_RANGE all{0, (SIZE_T)slot.allocBytes()};
    if (FAILED(slot.up->Map(0, &all, &slot.upPtr)) || !slot.upPtr) {
        err = std::string("Map(") + spec.name + " staging)";
        return false;
    }
    if (withReadback && (FAILED(slot.rb->Map(0, &all, &slot.rbPtr)) || !slot.rbPtr)) {
        err = std::string("Map(") + spec.name + " readback)";
        return false;
    }
    // ffxApiGetResourceDX12() 会在这里把 stride 填成 desc.Height（= 1）；真正的
    // 覆盖 + 断言在 bindContracts() → nrcBindBufferContract() 里做。
    slot.ffx = ffxApiGetResourceDX12(slot.res.Get(),
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    return true;
}

// 一个规模下的全部缓冲区（尺寸严格按文档公式算）。
struct StrideCaseBuffers {
    uint32_t maxInference = 0;
    uint32_t maxTraining = 0;
    StrideSlot predIn, predOut, trainIn, trainTarget, counters;

    bool init(ID3D12Device* dev, uint32_t maxInf, uint32_t maxTrain, std::string& err) {
        maxInference = maxInf;
        maxTraining = maxTrain;
        const StrideSlotSpec specs[5] = {
            { "predictionInputs", kInputRecordBytes, maxInf, true },
            { "predictionOutputs", kOutputRecordBytes, maxInf, true },
            { "trainInputs", kInputRecordBytes, maxTrain, true },
            { "trainTargets", kOutputRecordBytes, maxTrain, true },
            { "sampleCounters", kCounterRecordBytes, kCounterElements, false },
        };
        StrideSlot* slots[5] = { &predIn, &predOut, &trainIn, &trainTarget, &counters };
        for (int i = 0; i < 5; ++i) {
            const bool readback = (i == 1 || i == 4);
            if (!initStrideSlot(dev, specs[i], readback, *slots[i], err)) return false;
        }
        return true;
    }

    // 把 GPU 句柄交给 FFX 时逐个绑定 + 断言 stride/size。
    bool bindContracts() {
        bool ok = true;
        ok &= nrcBindBufferContract("predictionInputs", predIn.ffx, kInputRecordBytes,
            maxInference, predIn.allocBytes());
        ok &= nrcBindBufferContract("predictionOutputs", predOut.ffx, kOutputRecordBytes,
            maxInference, predOut.allocBytes());
        ok &= nrcBindBufferContract("trainInputs", trainIn.ffx, kInputRecordBytes,
            maxTraining, trainIn.allocBytes());
        ok &= nrcBindBufferContract("trainTargets", trainTarget.ffx, kOutputRecordBytes,
            maxTraining, trainTarget.allocBytes());
        ok &= nrcBindBufferContract("sampleCounters", counters.ffx, kCounterRecordBytes,
            kCounterElements, counters.allocBytes());
        return ok;
    }
};

// predOut 的确定性起点：文档区域哨兵 0xDEADBEEF，守卫区 0xA5A5A5A5。
void poisonOutputStaging(StrideSlot& s) {
    uint32_t* w = static_cast<uint32_t*>(s.upPtr);
    const size_t docWords = (size_t)(s.documentedBytes() / 4);
    const size_t allWords = (size_t)(s.allocBytes() / 4);
    for (size_t i = 0; i < allWords; ++i) {
        w[i] = (i < docWords) ? kSentinel : kGuardPattern;
    }
}

// 常量、且落在文档化编码域（[0,1] 归一化）内的输入记录。
void fillConstantInputs(StrideSlot& s, const CacheInputRecord& rec) {
    uint8_t* p = static_cast<uint8_t*>(s.upPtr);
    const size_t n = (size_t)(s.documentedBytes() / sizeof(rec));
    for (size_t i = 0; i < n; ++i) std::memcpy(p + i * sizeof(rec), &rec, sizeof(rec));
}

void fillCounters(StrideSlot& s, uint32_t inference, uint32_t training) {
    const size_t n = (size_t)(s.allocBytes() / 4);
    uint32_t* w = static_cast<uint32_t*>(s.upPtr);
    for (size_t i = 0; i < n; ++i) w[i] = 0u;
    w[0] = inference;
    w[1] = training;
}

bool uploadSlotToUav(GpuCtx& gpu, StrideSlot& s, std::string& err) {
    ID3D12GraphicsCommandList* l = gpu.list.Get();
    transition(l, s.res.Get(), s.state, D3D12_RESOURCE_STATE_COPY_DEST);
    l->CopyBufferRegion(s.res.Get(), 0, s.up.Get(), 0, (UINT64)s.allocBytes());
    transition(l, s.res.Get(), D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    s.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    if (!gpu.submitAndWait(err)) return false;
    return gpu.resetList(err);
}

struct StrideAnalysis {
    uint64_t docWords = 0;
    uint64_t writtenWords = 0;
    uint64_t firstWord = 0;
    uint64_t lastWord = 0;
    uint64_t guardDirtyWords = 0;
    bool contiguous = false;
    float radiance[3][3] = {};
};

void analyseOutput(const std::vector<uint32_t>& words, uint64_t documentedBytes,
    StrideAnalysis& a) {
    const size_t docWords = (size_t)(documentedBytes / 4);
    a.docWords = (uint64_t)docWords;
    bool seen = false;
    for (size_t i = 0; i < words.size() && i < docWords; ++i) {
        if (words[i] != kSentinel) {
            ++a.writtenWords;
            if (!seen) { a.firstWord = (uint64_t)i; seen = true; }
            a.lastWord = (uint64_t)i;
        }
    }
    a.contiguous = (a.writtenWords > 0)
        && (a.lastWord + 1 - a.firstWord == a.writtenWords);
    for (size_t i = docWords; i < words.size(); ++i) {
        if (words[i] != kGuardPattern) ++a.guardDirtyWords;
    }
    for (int r = 0; r < 3 && (size_t)(r * 3 + 2) < words.size(); ++r) {
        for (int c = 0; c < 3; ++c) {
            std::memcpy(&a.radiance[r][c], &words[(size_t)(r * 3 + c)], sizeof(float));
        }
    }
}

uint64_t diffWords(const std::vector<uint32_t>& a, const std::vector<uint32_t>& b,
    uint64_t* firstIdx) {
    const size_t n = (a.size() < b.size()) ? a.size() : b.size();
    uint64_t diffs = 0;
    for (size_t i = 0; i < n; ++i) {
        if (a[i] != b[i]) {
            ++diffs;
            if (firstIdx && diffs == 1) *firstIdx = (uint64_t)i;
        }
    }
    return diffs;
}

// 一次推理 dispatch：重灌哨兵 → ffxDispatch(INFERENCE) → UAV 屏障 → 读回。
bool dispatchInferenceOnce(GpuCtx& gpu, PfnFfxDispatch fn, ffxContext* ctx,
    StrideCaseBuffers& b, std::vector<uint32_t>& outWords, uint32_t countersOut[4],
    std::string& err) {
    ID3D12GraphicsCommandList* l = gpu.list.Get();

    // 输出用确定性起点：每次 dispatch 前把 predOut 重灌成哨兵/守卫。
    transition(l, b.predOut.res.Get(), b.predOut.state, D3D12_RESOURCE_STATE_COPY_DEST);
    l->CopyBufferRegion(b.predOut.res.Get(), 0, b.predOut.up.Get(), 0,
        (UINT64)b.predOut.allocBytes());
    transition(l, b.predOut.res.Get(), D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    b.predOut.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

    transition(l, b.counters.res.Get(), b.counters.state, D3D12_RESOURCE_STATE_COPY_DEST);
    l->CopyBufferRegion(b.counters.res.Get(), 0, b.counters.up.Get(), 0,
        (UINT64)b.counters.allocBytes());
    transition(l, b.counters.res.Get(), D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    b.counters.state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

    ffxDispatchDescRadianceCache d{};
    d.header.type = FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE;
    d.header.pNext = nullptr;
    d.commandList = (void*)l;
    d.predictionInputs = b.predIn.ffx;
    d.predictionOutputs = b.predOut.ffx;
    d.trainInputs = b.trainIn.ffx;
    d.trainTargets = b.trainTarget.ffx;
    d.sampleCounters = b.counters.ffx;
    d.flags = FFX_RADIANCE_CACHE_DISPATCH_INFERENCE;
    d.overrides.learningRate = 0.0f;
    d.overrides.weightSmoothing = 0.0f;

    volatile LONG crashed = 0;
    const uint32_t rc = dispatchGuarded(fn, ctx, &d, &crashed);
    if (crashed) {
        err = "ffxDispatch(INFERENCE) raised a native exception (SEH) inside the "
              "AMD backend";
        return false;
    }
    if (rc != FFX_API_RETURN_OK) {
        err = std::string("ffxDispatch(INFERENCE) -> ") + returnCodeText(rc)
            + " (rc=" + std::to_string(rc) + ")";
        return false;
    }

    // UAV 写 → CopyBufferRegion 之间必须有 UAV 屏障，否则读回会和 shader 竞争。
    D3D12_RESOURCE_BARRIER ub{};
    ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    ub.UAV.pResource = b.predOut.res.Get();
    l->ResourceBarrier(1, &ub);

    transition(l, b.predOut.res.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE);
    l->CopyBufferRegion(b.predOut.rb.Get(), 0, b.predOut.res.Get(), 0,
        (UINT64)b.predOut.allocBytes());
    b.predOut.state = D3D12_RESOURCE_STATE_COPY_SOURCE;

    transition(l, b.counters.res.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_SOURCE);
    l->CopyBufferRegion(b.counters.rb.Get(), 0, b.counters.res.Get(), 0,
        (UINT64)b.counters.allocBytes());
    b.counters.state = D3D12_RESOURCE_STATE_COPY_SOURCE;

    if (!gpu.submitAndWait(err)) return false;

    const size_t allWords = (size_t)(b.predOut.allocBytes() / 4);
    const uint32_t* src = static_cast<const uint32_t*>(b.predOut.rbPtr);
    outWords.assign(src, src + allWords);
    // 计数器只有 8 B（2 x uint32）——按实际大小拷，别越界读暂存映射。
    std::memset(countersOut, 0, sizeof(uint32_t) * 4);
    const size_t ctrCopy = (size_t)b.counters.allocBytes() < sizeof(uint32_t) * 4
        ? (size_t)b.counters.allocBytes() : sizeof(uint32_t) * 4;
    std::memcpy(countersOut, b.counters.rbPtr, ctrCopy);
    return gpu.resetList(err);
}

}  // namespace

int runNrcStrideTest(std::string& summaryOut) {
    nrcLog("=== FidelityFX Radiance Caching 0.9.0 — resource-stride proof (standalone) ===");
    nrcLog("diag sink: %s", ::dx12mc::diagLogPath());
    nrcLog("nrc: documented layout: predictionInputs/trainInputs stride=%u B (11 x f32), "
           "predictionOutputs/trainTargets stride=%u B (3 x f32), sampleCounters "
           "stride=%u B (2 x u32)",
        kInputRecordBytes, kOutputRecordBytes, kCounterRecordBytes);
    nrcLog("nrc: render size %ux%u = %u samples; maxTrainingSampleCount=%u",
        kRenderWidth, kRenderHeight, kRealMaxInferenceSamples, kRealMaxTrainingSamples);

    // ---- 内存账（先算，再和实际分配对照）----------------------------------
    const uint64_t infInBytes =
        (uint64_t)kInputRecordBytes * kRealMaxInferenceSamples;
    const uint64_t infOutBytes =
        (uint64_t)kOutputRecordBytes * kRealMaxInferenceSamples;
    const uint64_t trInBytes = (uint64_t)kInputRecordBytes * kRealMaxTrainingSamples;
    const uint64_t trOutBytes = (uint64_t)kOutputRecordBytes * kRealMaxTrainingSamples;
    const uint64_t ctrBytes = (uint64_t)kCounterRecordBytes * kCounterElements;
    const uint64_t totalBytes =
        infInBytes + infOutBytes + trInBytes + trOutBytes + ctrBytes;
    nrcLog("nrc: memory @ %ux%u: predictionInputs=%llu B (%.2f MiB) "
           "predictionOutputs=%llu B (%.2f MiB) trainInputs=%llu B (%.2f MiB) "
           "trainTargets=%llu B (%.2f MiB) sampleCounters=%llu B | total=%llu B "
           "(%.2f MiB)",
        kRenderWidth, kRenderHeight,
        (unsigned long long)infInBytes, (double)infInBytes / 1048576.0,
        (unsigned long long)infOutBytes, (double)infOutBytes / 1048576.0,
        (unsigned long long)trInBytes, (double)trInBytes / 1048576.0,
        (unsigned long long)trOutBytes, (double)trOutBytes / 1048576.0,
        (unsigned long long)ctrBytes, (unsigned long long)totalBytes,
        (double)totalBytes / 1048576.0);
    {
        // 旧 stride-1 的写入足迹，用来量化"修好之后涨了多少"。
        const uint64_t oldWords = 2ull + (uint64_t)(kRealMaxInferenceSamples / 4 > 32
            ? kRealMaxInferenceSamples / 4 : 32);
        nrcLog("nrc: old (stride=1) predictionOutputs footprint would be %llu words = "
               "%llu B (%.2f MiB) vs documented %llu B (%.2f MiB) -> %.1fx larger",
            (unsigned long long)oldWords, (unsigned long long)(oldWords * 4),
            (double)(oldWords * 4) / 1048576.0,
            (unsigned long long)infOutBytes, (double)infOutBytes / 1048576.0,
            (double)infOutBytes / (double)(oldWords * 4));
    }

    // ---- 1. 模块 + ffx-api ------------------------------------------------
    HMODULE hProvider = loadByCandidates(L"amd_fidelityfx_radiancecache_dx12.dll");
    HMODULE hLoader = loadByCandidates(L"amd_fidelityfx_loader_dx12.dll");
    if (!hLoader) hLoader = loadByCandidates(L"amd_fidelityfx_dx12.dll");
    if (!hProvider) {
        const std::string why =
            "FAIL: amd_fidelityfx_radiancecache_dx12.dll could not be loaded";
        nrcLog("%s", why.c_str());
        summaryOut = why;
        return (int)0x8007007Eu;
    }
    ApiSet viaLoader;
    ApiSet viaProvider;
    const bool loaderOk = bindApi(viaLoader, hLoader, "loader");
    const bool providerOk = bindApi(viaProvider, hProvider, "provider-direct");
    ApiSet* api = loaderOk ? &viaLoader : (providerOk ? &viaProvider : nullptr);
    if (!api) {
        const std::string why = "FAIL: no ffx-api entry points resolved";
        nrcLog("%s", why.c_str());
        summaryOut = why;
        return (int)0x80004005u;
    }
    hookProviderMessages(*api);
    nrcLog("api: using [%s]", api->source);

    // ---- 2. 设备 ----------------------------------------------------------
    ComPtr<ID3D12Device> device;
    {
        const bool dbgLayer = enableDebugLayerIfRequested();
        if (dbgLayer) nrcLog("D3D12 debug layer: enabled (DX12_NRC_DEBUG_LAYER=1)");
        const D3D_FEATURE_LEVEL levels[] = {
            D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1,
            D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_11_0,
        };
        D3D_FEATURE_LEVEL got = (D3D_FEATURE_LEVEL)0;
        for (auto lvl : levels) {
            if (SUCCEEDED(D3D12CreateDevice(nullptr, lvl, IID_PPV_ARGS(device.GetAddressOf())))) {
                got = lvl;
                break;
            }
            device.Reset();
        }
        if (!device) {
            const std::string why = "FAIL: D3D12CreateDevice failed at all feature levels";
            nrcLog("%s", why.c_str());
            summaryOut = why;
            return (int)0x80004005u;
        }
        nrcLog("device: FL %u_%u adapter=%s",
            ((unsigned)got >> 12) & 0xF, ((unsigned)got >> 8) & 0xF,
            adapterNameOf(device.Get()).c_str());
    }

    // ---- 3. 命令队列/列表/fence（必须在任何 CreateContext 之前建好）------
    // 踩过的坑：先 ffxCreateContext 再**新建**命令列表并提交，Close() 会返回
    // E_INVALIDARG。所以 D3D12 对象一次性建好，之后只复用。
    std::string err;
    GpuCtx gpu;
    if (!gpu.init(device.Get(), err)) {
        const std::string why = "FAIL: gpu context: " + err;
        nrcLog("%s", why.c_str());
        summaryOut = why;
        return (int)0x80004005u;
    }

    // ---- 4. 三个规模分别建缓冲区并灌初值（全部在第一个 context 之前）-----
    struct CaseSpec {
        const char* name;
        uint32_t maxInference;
        uint32_t maxTraining;
    };
    // A/B 两个小规模只为证明"写入 word 数 = 3 x N"是线性的；C 是真实渲染尺寸。
    const CaseSpec cases[] = {
        { "A", 1024u, kRealMaxTrainingSamples },
        { "B", 65536u, kRealMaxTrainingSamples },
        { "C", kRealMaxInferenceSamples, kRealMaxTrainingSamples },
    };
    const int kCaseCount = (int)(sizeof(cases) / sizeof(cases[0]));

    CacheInputRecord rec{};
    rec.position[0] = 0.5f; rec.position[1] = 0.5f; rec.position[2] = 0.5f;
    rec.normal[0] = 0.0f;   rec.normal[1] = 0.5f;   // 归一化极坐标：+Z 极点在 θ_enc=0
    rec.viewDir[0] = 0.0f;  rec.viewDir[1] = 0.5f;
    rec.albedo[0] = 0.18f;  rec.albedo[1] = 0.18f;  rec.albedo[2] = 0.18f;
    rec.roughness = 0.5f;

    std::vector<StrideCaseBuffers> bufs((size_t)kCaseCount);
    for (int i = 0; i < kCaseCount; ++i) {
        if (!bufs[(size_t)i].init(device.Get(), cases[i].maxInference,
                cases[i].maxTraining, err)) {
            const std::string why = std::string("FAIL: buffer creation (case ")
                + cases[i].name + "): " + err;
            nrcLog("%s", why.c_str());
            summaryOut = why;
            if (gpu.evt) CloseHandle(gpu.evt);
            return (int)0x8007000Eu;
        }
    }

    // 上传：predIn 常量记录、trainIn 同款、trainTargets 一个合理的常量辐射值，
    // predOut 哨兵+守卫、counters {inference, 0}。
    {
        CacheOutputRecord target{};
        target.radiance[0] = 0.25f; target.radiance[1] = 0.5f; target.radiance[2] = 0.75f;
        bool ok = true;
        for (int i = 0; i < kCaseCount && ok; ++i) {
            StrideCaseBuffers& b = bufs[(size_t)i];
            fillConstantInputs(b.predIn, rec);
            fillConstantInputs(b.trainIn, rec);
            // trainTargets 按 12 B 记录填常量（仅训练用；本测不开训练）。
            {
                uint8_t* p = static_cast<uint8_t*>(b.trainTarget.upPtr);
                const size_t n = (size_t)(b.trainTarget.documentedBytes() / sizeof(target));
                for (size_t k = 0; k < n; ++k) {
                    std::memcpy(p + k * sizeof(target), &target, sizeof(target));
                }
            }
            poisonOutputStaging(b.predOut);
            fillCounters(b.counters, b.maxInference, 0u);
            ok = uploadSlotToUav(gpu, b.predIn, err)
                && uploadSlotToUav(gpu, b.trainIn, err)
                && uploadSlotToUav(gpu, b.trainTarget, err)
                && uploadSlotToUav(gpu, b.predOut, err)
                && uploadSlotToUav(gpu, b.counters, err);
            if (!ok) {
                const std::string why = std::string("FAIL: upload (case ")
                    + cases[i].name + "): " + err;
                nrcLog("%s", why.c_str());
                summaryOut = why;
                if (gpu.evt) CloseHandle(gpu.evt);
                return (int)0x80004005u;
            }
        }
        nrcLog("nrc: buffers allocated + uploaded for %d scales (before any context)", kCaseCount);
    }

    // ---- 5. 逐规模：建 context → 两次相同 dispatch → 比对 → 销毁 ----------
    struct CaseResult {
        const char* name = "";
        uint32_t maxInference = 0;
        uint64_t documentedBytes = 0;
        uint64_t writtenWords = 0;
        uint64_t firstWord = 0;
        uint64_t lastWord = 0;
        uint64_t guardDirty = 0;
        uint64_t diffWords = 0;
        uint64_t diffFirst = 0;
        bool contiguous = false;
        bool ok = false;
        StrideAnalysis analysis{};
        uint32_t counters[4] = {};
    };
    std::vector<CaseResult> results((size_t)kCaseCount);
    bool allOk = true;
    bool radianceDumped = false;
    uint32_t radianceWords[12] = {};
    float radianceVals[3][3] = {};

    for (int i = 0; i < kCaseCount; ++i) {
        CaseResult& r = results[(size_t)i];
        r.name = cases[i].name;
        r.maxInference = cases[i].maxInference;
        StrideCaseBuffers& b = bufs[(size_t)i];
        r.documentedBytes = b.predOut.documentedBytes();

        nrcLog("nrc: --- case %s: maxInferenceSampleCount=%u maxTrainingSampleCount=%u ---",
            r.name, b.maxInference, b.maxTraining);

        // 创建 context（采样数按本规模的文档规则）。
        CreateOutcome oc{};
        std::unique_ptr<CreateDescs> keep;
        ffxContext ctx = tryCreate(*api, device.Get(), 0u, oc, keep,
            b.maxInference, b.maxTraining);
        if (!ctx) {
            nrcLog("nrc: case %s CreateContext -> %s (rc=%u)", r.name,
                returnCodeText(oc.rc), oc.rc);
            allOk = false;
            continue;
        }

        // 绑定 + 断言五个缓冲区的 stride/size（每个规模都会打一组 nrc: buffer 行）。
        if (!b.bindContracts()) {
            nrcLog("nrc: case %s resource contract FAILED", r.name);
            allOk = false;
            api->destroyContext(&ctx, nullptr);
            continue;
        }

        std::vector<uint32_t> run0, run1;
        uint32_t ctr0[4] = {}, ctr1[4] = {};
        bool ok = dispatchInferenceOnce(gpu, api->dispatch, &ctx, b, run0, ctr0, err);
        if (!ok) {
            nrcLog("nrc: case %s dispatch #1 FAILED: %s", r.name, err.c_str());
            allOk = false;
            api->destroyContext(&ctx, nullptr);
            continue;
        }
        ok = dispatchInferenceOnce(gpu, api->dispatch, &ctx, b, run1, ctr1, err);
        if (!ok) {
            nrcLog("nrc: case %s dispatch #2 FAILED: %s", r.name, err.c_str());
            allOk = false;
            api->destroyContext(&ctx, nullptr);
            continue;
        }

        analyseOutput(run0, r.documentedBytes, r.analysis);
        r.writtenWords = r.analysis.writtenWords;
        r.firstWord = r.analysis.firstWord;
        r.lastWord = r.analysis.lastWord;
        r.guardDirty = r.analysis.guardDirtyWords;
        r.contiguous = r.analysis.contiguous;
        r.diffFirst = 0;
        r.diffWords = diffWords(run0, run1, &r.diffFirst);
        std::memcpy(r.counters, ctr0, sizeof(r.counters));

        const double expectedWords = 3.0 * (double)b.maxInference;
        const double oldLawWords = 2.0 + (double)((b.maxInference / 4 > 32)
            ? b.maxInference / 4 : 32);
        const double diffPct = r.writtenWords
            ? 100.0 * (double)r.diffWords / (double)r.writtenWords : 0.0;

        nrcLog("nrc: case %s write extent: written=%llu words (first=%llu last=%llu "
               "contiguous=%s) | documented 3 x N=%.0f | old stride-1 law=%.0f",
            r.name, (unsigned long long)r.writtenWords,
            (unsigned long long)r.firstWord, (unsigned long long)r.lastWord,
            r.contiguous ? "yes" : "no", expectedWords, oldLawWords);
        nrcLog("nrc: case %s determinism: two identical dispatches differ in %llu of "
               "%llu written words (%.3f%% of written, first diff word=%llu)",
            r.name, (unsigned long long)r.diffWords,
            (unsigned long long)r.writtenWords, diffPct,
            (unsigned long long)r.diffFirst);
        nrcLog("nrc: case %s guard region (beyond documented %llu B): dirty words=%llu "
               "(%s)",
            r.name, (unsigned long long)r.documentedBytes,
            (unsigned long long)r.guardDirty,
            r.guardDirty == 0 ? "no out-of-bounds write" : "OUT-OF-BOUNDS WRITE");
        nrcLog("nrc: case %s sampleCounters after inference = %u %u %u %u",
            r.name, r.counters[0], r.counters[1], r.counters[2], r.counters[3]);

        r.ok = (r.writtenWords == (uint64_t)expectedWords)
            && (r.contiguous || r.writtenWords == 0)
            && (r.diffWords == 0)
            && (r.guardDirty == 0);
        if (!r.ok) allOk = false;

        // 辐射值只在真实规模上 dump（前 12 个 word = 3 条记录）。
        if (!radianceDumped && r.maxInference == kRealMaxInferenceSamples) {
            radianceDumped = true;
            for (int k = 0; k < 12 && (size_t)k < run0.size(); ++k) radianceWords[k] = run0[(size_t)k];
            for (int rr = 0; rr < 3; ++rr) {
                for (int cc = 0; cc < 3; ++cc) {
                    radianceVals[rr][cc] = r.analysis.radiance[rr][cc];
                }
            }
        }

        api->destroyContext(&ctx, nullptr);
    }

    // ---- 6. 辐射值判定 ----------------------------------------------------
    if (radianceDumped) {
        nrcLog("nrc: predictionOutputs[0..11] raw = %08x %08x %08x %08x %08x %08x "
               "%08x %08x %08x %08x %08x %08x",
            radianceWords[0], radianceWords[1], radianceWords[2], radianceWords[3],
            radianceWords[4], radianceWords[5], radianceWords[6], radianceWords[7],
            radianceWords[8], radianceWords[9], radianceWords[10], radianceWords[11]);
        for (int rr = 0; rr < 3; ++rr) {
            nrcLog("nrc: radiance sample [%d] = float3(%.9g, %.9g, %.9g)",
                rr, (double)radianceVals[rr][0], (double)radianceVals[rr][1],
                (double)radianceVals[rr][2]);
        }
        int finite = 0, nonNeg = 0, denorm = 0, zeros = 0;
        double lo = 1e30, hi = -1e30;
        for (int rr = 0; rr < 3; ++rr) {
            for (int cc = 0; cc < 3; ++cc) {
                const float v = radianceVals[rr][cc];
                if (std::isfinite(v)) {
                    ++finite;
                    lo = (v < lo) ? v : lo;
                    hi = (v > hi) ? v : hi;
                }
                if (std::isfinite(v) && v >= 0.0f) ++nonNeg;
                if (std::fpclassify(v) == FP_SUBNORMAL) ++denorm;
                if (v == 0.0f) ++zeros;
            }
        }
        const bool plausible = (finite == 9) && (nonNeg == 9) && (denorm == 0)
            && (hi > 0.0f);
        nrcLog("nrc: radiance verdict: finite=%d/9 non-negative=%d/9 denormal=%d "
               "exact-zero=%d min=%.6g max=%.6g -> %s",
            finite, nonNeg, denorm, zeros, lo > hi ? 0.0 : lo, hi > -1e30 ? hi : 0.0,
            plausible ? "PLAUSIBLE (finite, non-negative, not denormal soup)"
                      : "IMPLAUSIBLE");
    } else {
        nrcLog("nrc: radiance verdict: SKIPPED (real-size case did not produce output)");
    }

    if (gpu.evt) CloseHandle(gpu.evt);

    // ---- 7. 结论 ----------------------------------------------------------
    int passCases = 0;
    for (const auto& r : results) if (r.ok) ++passCases;
    char b[320];
    std::snprintf(b, sizeof(b),
        "%s: stride proof %d/%d scales (3N law + determinism + clean guard); "
        "sizes 44/12/4 B; @%ux%u = %llu samples: predOut=%llu B (%.2f MiB), "
        "predIn=%llu B (%.2f MiB), total=%.2f MiB",
        allOk ? "PASS" : "FAIL", passCases, kCaseCount,
        kRenderWidth, kRenderHeight, (unsigned long long)kRealMaxInferenceSamples,
        (unsigned long long)infOutBytes, (double)infOutBytes / 1048576.0,
        (unsigned long long)infInBytes, (double)infInBytes / 1048576.0,
        (double)totalBytes / 1048576.0);
    nrcLog("%s", b);
    nrcLog("=== stride proof done ===");
    summaryOut = b;
    return allOk ? 0 : (int)0x80004005u;
}

}  // namespace dx12mc

// 诊断入口：供独立宿主程序（无 JVM）LoadLibrary 本 DLL 后直接验证 NRC 链路。
// 返回值是 HRESULT 语义：0 = PASS。
extern "C" __declspec(dllexport) int nrcSmokeTestStandalone() {
    std::string summary;
    const int hr = dx12mc::runNrcSmokeTest(summary);
    std::fprintf(stderr, "[nrc-standalone] %s (hr=0x%08x)\n", summary.c_str(),
        (unsigned)hr);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[nrc-standalone] %s (hr=0x%08x)", summary.c_str(),
        (unsigned)hr);
    return hr;
}

// 诊断入口：资源步长（stride）证明。只验证文档化 44/12/4 布局 + 确定性 +
// 写入规模，不建 GI 采样管线。返回值 HRESULT 语义：0 = PASS。
extern "C" __declspec(dllexport) int nrcStrideTestStandalone() {
    std::string summary;
    const int hr = dx12mc::runNrcStrideTest(summary);
    std::fprintf(stderr, "[nrc-stride] %s (hr=0x%08x)\n", summary.c_str(),
        (unsigned)hr);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[nrc-stride] %s (hr=0x%08x)", summary.c_str(),
        (unsigned)hr);
    return hr;
}
