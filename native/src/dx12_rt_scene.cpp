// ===========================================================================
// P68：世界几何光追场景（DXR）
//
// 数据流：
//   Java（区块网格 worker 线程）
//     -> rtUpdateSection(key, section 坐标, 顶点/索引字节)
//     -> 每个 section 一份 UPLOAD 堆顶点/索引 + 一个 BLAS
//   native（渲染线程，每帧）
//     -> rtBuildAccelerationStructures：分帧构建 BLAS，脏时重建 TLAS
//     -> rtDispatch：深度重建世界位置 -> 向太阳发 shadow ray -> UAV 可见性
//
// 只在 RT 可用（ID3D12Device5 非空）时工作；否则各入口直接返回 false，
// 光影包会退化为不带光追阴影的画面。
// ===========================================================================

#include "dx12_rt_scene.h"
#include "dx12_diag_log.h"
#include "rt_shadow_bytes.h"
#include "rt_sun_cone_hlsl.h"
#include "rt_lighting_hlsl.h"
#include "rt_reflections_hlsl.h"
#include "rtx_material_probe.h"
#include "rtx_lights.h"

#include <windows.h>

#include <algorithm>
#include <cctype>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cwchar>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

// DXC（dxcompiler.dll）的 COM 接口声明。SDK 头文件随工程提供（third_party/dxc），
// 运行时按需 LoadLibrary，不产生链接依赖——与 xess/fsr4 的处理方式一致。
#include "third_party/dxc/dxcapi.h"

namespace dx12mc {
namespace {

// 原版地形 BLOCK 顶点：stride 40，position 为 RGB32_FLOAT @ offset 0。
constexpr int kRtVertexStride = 40;
// Raw dump of the first captured section (offline decoder replay, see
// decodePackedTerrain). Lives in the diag workspace root (see dx12_diag_log.h).
// 每帧最多新建多少个 BLAS：初次进入世界时 section 数量很大，分帧构建避免
// 长时间占用 scene 锁阻塞区块 worker 线程。
constexpr int kBlasBuildsPerFrame = 24;
// 延迟释放帧数：必须覆盖「TLAS 槽位复用的最短间隔 + 引擎最大在飞帧数」。
// BLAS/vb/ib 在 TLAS 重建后仍可能被在飞帧的 DispatchRays 遍历到。
constexpr int kGeomFreeDelayFrames = 8;
// TLAS 槽位轮换：槽位数必须大于引擎最大在飞帧数（交换链 3 缓冲，约 2-3 帧），
// 否则重建会覆盖 GPU 仍在读取的 TLAS。原为 2 槽，重建频繁时必踩在飞帧。
constexpr int kTlasSlotCount = 4;

// DXR requires every shader-table StartAddress to be 64-byte aligned and every
// record stride to be a multiple of 32.  D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES is
// exactly 32, so packing the three records back-to-back put the miss table at
// sbtAddr + 32 -- only 32-byte aligned.  The D3D12 validation layer flags that on
// every DispatchRays (id=1161, "MissShaderTable.StartAddress must be 64-byte
// aligned") and the specification calls it undefined behaviour, i.e. any driver may
// stop delivering the miss path ("ray reached the sun").  Pad each record to 64 B
// so raygen / miss / hit-group all start 64-byte aligned.
constexpr UINT kSbtRecordStride = 64;

bool rtAvailable(DeviceContext*& dev)
{
    DeviceContext& d = deviceContextForJni();
    dev = &d;
    return d.device && d.device5;
}

std::string hrText(HRESULT hr)
{
    char buf[16];
    snprintf(buf, sizeof(buf), "%08X", (unsigned)hr);
    return buf;
}

bool createRtBuffer(ID3D12Device* device, UINT64 size, D3D12_HEAP_TYPE heap,
    D3D12_RESOURCE_STATES state, D3D12_RESOURCE_FLAGS flags,
    ID3D12Resource** out, std::string& err, const char* what)
{
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = heap;
    hp.CreationNodeMask = 1;
    hp.VisibleNodeMask = 1;

    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = (size + 255) & ~255ull;
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    rd.Flags = flags;

    HRESULT hr = device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
        state, nullptr, IID_PPV_ARGS(out));
    if (FAILED(hr)) {
        err = std::string(what) + " hr=0x" + hrText(hr);
        return false;
    }
    // CASE-0003: DRED page-fault allocation nodes read debug names; name every RT
    // scene resource so a future removed-device capture identifies its owner.
    setObjectDebugName(*out, what);
    // WARNING 1328 mechanism：scratch/AS 缓冲的 InitialState 现在传 COMMON（buffer 的
    // InitialState 本来就被运行时忽略）。每条名字只记一次，证明修复后的创建路径真的
    // 走了，且不是靠停用某条路径把警告"藏"起来。
    if (std::strstr(what, "scratch")) {
        static std::unordered_set<std::string> sLogged;
        if (sLogged.insert(what).second) {
            diagLogLine("dx12-rt-scene: createRtBuffer[%s] %lluB initial_state=0x%x "
                        "(1328 fix: buffer InitialState must be COMMON)",
                what, (unsigned long long)rd.Width, (unsigned)state);
        }
    }
    return true;
}

struct RtSection {
    long long key = 0;
    int layer = 0;
    int cx = 0, cy = 0, cz = 0;
    int vertexCount = 0;
    int vertexStride = kRtVertexStride;
    int indexCount = 0;
    bool index32 = false;

    ComPtr<ID3D12Resource> vb;  // UPLOAD
    ComPtr<ID3D12Resource> ib;  // UPLOAD
    ComPtr<ID3D12Resource> blas;
    bool blasBuilt = false;
};

// section 的每一渲染层是独立网格，所以场景键 = (SectionPos, layer)。
struct RtKey {
    long long node = 0;
    int layer = 0;
    bool operator==(const RtKey& o) const { return node == o.node && layer == o.layer; }
};

struct RtKeyHash {
    size_t operator()(const RtKey& k) const
    {
        return std::hash<long long>()(k.node) * 31u + (size_t)(unsigned)k.layer;
    }
};

// 等待释放的几何缓冲 / BLAS（TLAS 与非 PixelShader 阶段的 GPU 可能仍在引用）。
// frame count alone is not a proof: under a GPU backlog (FG present queue, heavy
// rows) the queue can still be executing work that references the resource after
// kGeomFreeDelayFrames render-thread frames. CASE-0003 captured a DRED page fault
// into six recently freed RESOURCE allocations, so every entry also records the
// queue-fence value of the next submit and is only released once the GPU has
// completed it.
struct PendingFree {
    ComPtr<ID3D12Resource> vb;
    ComPtr<ID3D12Resource> ib;
    ComPtr<ID3D12Resource> blas;
    ComPtr<ID3D12Resource> scratch;
    ComPtr<ID3D12Resource> instance;   // 实例缓冲扩容时替换下来的旧缓冲
    int framesLeft = 0;
    UINT64 tlasSerial = 0;             // TLAS generation at queue time
};

std::mutex gSceneMutex;
std::unordered_map<RtKey, std::unique_ptr<RtSection>, RtKeyHash> gSections;
// Baked-quad palette per section node, captured from the SOLID/CUTOUT upload. The
// TRANSLUCENT layer carries faces only; its palette is the same section palette.
std::unordered_map<long long, std::vector<uint8_t>> gSectionPalette;

// LabPBR glass tagging: per translucent section, WORLD-space glass triangle
// positions (9 floats per triangle) for a future glass mask raster.
std::unordered_map<long long, std::vector<float>> gGlassTriangles;
std::mutex gGlassMutex;
std::atomic<size_t> gGlassTriangleTotal{ 0 };
std::atomic<int> gGlassSections{ 0 };
std::vector<PendingFree> gPendingFree;
bool gTlasDirty = true;
// Incremented every time a new TLAS generation becomes active (or no TLAS is
// active). A BLAS/scratch buffer queued for free at serial S may only be released
// after the active TLAS no longer references it, i.e. after a newer generation
// was built. The 2026-12-12 CASE-0003 capture showed a DISPATCH traversing a TLAS
// whose BLAS had been freed, so a gate on a stale queue fence alone is not enough.
std::atomic<UINT64> gTlasBuildSerial{ 0 };

// CASE-0003: queue a free that may only run after the GPU has completed every
// submit that can still reference it. The old code captured queueFenceValue+1 at
// enqueue time, but under a GPU backlog the resource is referenced by dispatches
// submitted in the following frames too; 8 frames later that stale target was
// already complete. Release therefore checks the CURRENT submitted value, and
// additionally waits for a newer TLAS generation that cannot reference the
// resource (which also covers a failed TLAS rebuild keeping the old TLAS active).
static void queuePendingFree(PendingFree pending)
{
    pending.framesLeft = kGeomFreeDelayFrames;
    pending.tlasSerial = gTlasBuildSerial.load();
    gPendingFree.push_back(std::move(pending));
}

// ---------------------------------------------------------------------------
// 诊断（只写 <workspace>\dll-diag.log，见 dx12_diag_log.h）
//
// native 的 dbgLog / fprintf(stderr) 不会被 Minecraft 的日志系统捕获，
// 所以"内置光追阴影是否真的在跑"必须靠这份文件日志证明。行格式固定：
//   rt-shadow enabled ...          内置模式开启（Java 侧推过来）
//   rt-shadow RTPSO ready ...      光追管线创建成功
//   rt-shadow geometry #1 ...      第一份区块几何到达 rtUpdateSection
//   rt-shadow BLAS/TLAS built ...  加速结构数量（非零才算真的建起来）
//   rt-shadow first dispatch ...   第一次 DispatchRays
//   rt-shadow ok #N ...            每 600 次 dispatch 一行（含输出尺寸）
// 失败路径同样留痕（rt-shadow dispatch skipped / RTPSO failed），便于确认
// "回落到普通渲染"是被什么触发的。
// ---------------------------------------------------------------------------
bool gBuiltinMode = false;      // Java 侧的内置阴影开关（只用于日志措辞）
long long gUpdateCount = 0;     // rtUpdateSection 成功次数
long long gDispatchCount = 0;   // DispatchRays 成功次数
long long gBuildFrames = 0;     // rtBuildAccelerationStructures 调用次数
long long gTlasBuildFailures = 0;  // rebuildTlas 失败次数（S6：失败不再被丢弃，见下方 return）
long long gDecodeFailures = 0;     // 26.4 packed terrain decode 失败的 section 数
bool gLoggedFirstUpdate = false;
bool gLoggedTlasReady = false;
bool gLoggedFirstDispatch = false;

// dispatch 失败同样要留痕，但主菜单里每帧失败 → 限流（首条 + 每 600 条）。
void logDispatchSkip(const std::string& err)
{
    static long long skips = 0;
    const long long n = ++skips;
    if (n == 1 || (n % 600) == 0) {
        diagLogLine("rt-shadow dispatch skipped #%lld: %s", n, err.c_str());
    }
}

// ---- TLAS ----
struct TlasSlot {
    ComPtr<ID3D12Resource> tlas;
    ComPtr<ID3D12Resource> scratch;
    UINT64 tlasSize = 0;
};
TlasSlot gTlas[kTlasSlotCount];
int gTlasIndex = 0;
int gTlasActive = -1;   // 已构建且可采样的槽位；-1 = 尚未构建

// 实例描述缓冲按 TLAS 槽位轮换，避免重写 GPU 在飞帧仍在读取的实例数据。
ComPtr<ID3D12Resource> gInstanceBuffer[kTlasSlotCount];  // UPLOAD
UINT gInstanceCapacity[kTlasSlotCount] = {};

// ---- water scene (rtx_reflections) -----------------------------------------
// Water (layer 2) geometry gets its own TLAS; the main TLAS excludes it so water can never
// occlude sun/radiance. The reflection pass traces a primary ray against this TLAS to find the
// water surface (vanilla 26.4 only feeds its water mask from the boat/feature phase).
struct WaterTlasSlot {
    ComPtr<ID3D12Resource> tlas;
    ComPtr<ID3D12Resource> scratch;
    UINT64 size = 0;
};
WaterTlasSlot gWaterTlas[kTlasSlotCount];
ComPtr<ID3D12Resource> gWaterInstanceBuffer[kTlasSlotCount];
UINT gWaterInstanceCapacity[kTlasSlotCount] = {};
int gWaterTlasIndex = 0;
int gWaterTlasActive = -1;
long long gWaterTlasFailures = 0;

// ---------------------------------------------------------------------------
// 太阳圆锥阴影的着色器参数（rt_sun_angle / rt_samples）
//
// 两个值都作为**编译期宏**交给 DXC（RT_SUN_ANGLE_DEG / RT_SUN_CONE_SAMPLES）：
// 采样数是循环上界，写死在 DXIL 里可以让编译器完全展开；半影角是常量，也不必
// 每帧从常量缓冲里读。代价是改配置要重建 RTPSO——只在"尚未 dispatch 过"时
// 才重建（见 rtEnsurePipeline），否则只在日志里说明需要重启，绝不在帧中途
// 释放 GPU 正在执行的 state object。
// ---------------------------------------------------------------------------
struct SunConeSettings {
    float angleDeg = 1.5f;   // 太阳角半径（度）：0 = 退化为旧的硬阴影
    int samples = 2;         // 每像素光线数 1..8
};

SunConeSettings gSunConeWanted;      // Java 侧 rt_sun_angle / rt_samples
bool gSunConeRestartNoteLogged = false;

SunConeSettings clampSunCone(float angleDeg, int samples)
{
    SunConeSettings s;
    if (!(angleDeg >= 0.0f)) {   // NaN 也走这里
        angleDeg = 0.0f;
    }
    s.angleDeg = std::min(angleDeg, 45.0f);
    s.samples = std::max(1, std::min(8, samples));
    return s;
}

// ---- 光追管线 ----
struct RtPipeline {
    bool ready = false;
    bool failed = false;
    std::string failReason;

    ComPtr<ID3D12RootSignature> rootSig;
    ComPtr<ID3D12StateObject> stateObject;
    ComPtr<ID3D12StateObjectProperties> props;
    ComPtr<ID3D12DescriptorHeap> heap;   // 3 槽：t0 深度 / t1 TLAS / u0 输出
    ComPtr<ID3D12Resource> sbt;          // 3 条记录，UPLOAD
    D3D12_GPU_VIRTUAL_ADDRESS sbtAddr = 0;

    // 实际编译进 RTPSO 的着色器来源（诊断用：dll-diag.log 每条 dispatch 行都会带）
    bool shaderAuthored = false;   // true = 运行时 DXC 编译的 HLSL，false = 内嵌 DXIL
    std::string shaderNote;        // "dxc 1.9.2609" 或回退原因
    SunConeSettings sunCone;       // 编译进当前 RTPSO 的取值
    std::vector<unsigned char> dxil;  // 本进程真正用的 DXIL 字节（authored 时非空）
};

RtPipeline gPipeline;
// 实时改 sun cone 时，旧 RTPSO 在这里多活 8 帧（GPU 可能还在执行），之后才释放。
std::vector<RtPipeline> gRetiredPipelines;

// ---------------------------------------------------------------------------
// 运行时 HLSL 编译（DXC）
//
// 光影包那条 HLSL 路径用的是 d3dcompiler 的 D3DCompile（dx12_device.cpp
// compileShaderBytecode），它只能产出 vs_5_1/ps_5_1 的 DXBC，出不了 lib_6_3，
// 所以 raygen 库改走 DXC。形态与既有路径一致：源码在内存里、结果在内存里、
// 任何失败都只是"回退到内嵌 DXIL"，不写文件、不抛异常、不影响帧。
//
// dxcompiler.dll 运行时按需加载（不产生链接依赖，和 xess/fsr4 一样）。搜索顺序：
//   1) dx12_mc.dll 同目录          —— 随包部署时优先
//   2) 系统搜索路径               —— 已装 Windows SDK 的机器
//   3) %ProgramFiles(x86)%\Windows Kits\10\bin\<最高版本>\x64
//   4) <workspace>\tools\dxc\bin\x64 —— 本工作区自带的 DXC 发行包
// ---------------------------------------------------------------------------
DxcCreateInstanceProc gDxcCreateInstance = nullptr;
std::wstring gDxcPath;
std::string gDxcVersion;
bool gDxcResolved = false;
std::string gDxcSearchLog;

std::string narrow(const std::wstring& wide)
{
    if (wide.empty()) {
        return std::string();
    }
    const int len = WideCharToMultiByte(CP_UTF8, 0, wide.c_str(), (int)wide.size(),
        nullptr, 0, nullptr, nullptr);
    if (len <= 0) {
        return std::string();
    }
    std::string out((size_t)len, '\0');
    WideCharToMultiByte(CP_UTF8, 0, wide.c_str(), (int)wide.size(), &out[0], len,
        nullptr, nullptr);
    return out;
}

bool fileExistsW(const std::wstring& path)
{
    const DWORD attr = GetFileAttributesW(path.c_str());
    return attr != INVALID_FILE_ATTRIBUTES && !(attr & FILE_ATTRIBUTE_DIRECTORY);
}

std::wstring dllDirectoryW()
{
    // 用本模块内一个静态对象的地址反查模块（标准做法，避免函数指针转换）。
    static const int kModuleAnchor = 0;
    HMODULE self = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
            | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(&kModuleAnchor), &self)) {
        return std::wstring();
    }
    wchar_t buf[MAX_PATH] = {};
    const DWORD n = GetModuleFileNameW(self, buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) {
        return std::wstring();
    }
    std::wstring p(buf, n);
    const size_t cut = p.find_last_of(L"\\/");
    return cut == std::wstring::npos ? std::wstring() : p.substr(0, cut);
}

std::wstring highestKitsDxCompiler()
{
    wchar_t pf86[MAX_PATH] = {};
    if (!GetEnvironmentVariableW(L"ProgramFiles(x86)", pf86, MAX_PATH)) {
        if (!GetEnvironmentVariableW(L"ProgramW6432", pf86, MAX_PATH)) {
            return std::wstring();
        }
    }
    const std::wstring bin = std::wstring(pf86) + L"\\Windows Kits\\10\\bin\\";
    WIN32_FIND_DATAW fd{};
    HANDLE h = FindFirstFileW((bin + L"*").c_str(), &fd);
    if (h == INVALID_HANDLE_VALUE) {
        return std::wstring();
    }
    std::wstring best;
    std::wstring bestVersion;
    do {
        if (!(fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) || fd.cFileName[0] == L'.') {
            continue;
        }
        const std::wstring version(fd.cFileName);
        const std::wstring candidate = bin + version + L"\\x64\\dxcompiler.dll";
        if (!fileExistsW(candidate)) {
            continue;
        }
        // 版本目录名是 10.0.<build>.0，字典序与数值序一致。
        if (best.empty() || version > bestVersion) {
            best = candidate;
            bestVersion = version;
        }
    } while (FindNextFileW(h, &fd));
    FindClose(h);
    return best;
}

bool tryLoadDxc(const std::wstring& path)
{
    if (path.empty() || !fileExistsW(path)) {
        gDxcSearchLog += " [" + narrow(path) + "=missing]";
        return false;
    }
    HMODULE module = LoadLibraryExW(path.c_str(), nullptr, LOAD_WITH_ALTERED_SEARCH_PATH);
    if (!module) {
        gDxcSearchLog += " [load failed: " + narrow(path) + "]";
        return false;
    }
    auto create = reinterpret_cast<DxcCreateInstanceProc>(
        GetProcAddress(module, "DxcCreateInstance"));
    if (!create) {
        gDxcSearchLog += " [no DxcCreateInstance in " + narrow(path) + "]";
        FreeLibrary(module);
        return false;
    }
    // 版本号写进日志，保证"是哪个编译器编的"可追溯。
    ComPtr<IDxcVersionInfo> info;
    unsigned major = 0, minor = 0;
    if (SUCCEEDED(create(CLSID_DxcCompiler, IID_PPV_ARGS(&info))) && info) {
        if (SUCCEEDED(info->GetVersion(&major, &minor))) {
            char vbuf[64] = {};
            snprintf(vbuf, sizeof(vbuf), "%u.%u", major, minor);
            gDxcVersion = vbuf;
        }
    }
    gDxcCreateInstance = create;
    gDxcPath = path;
    return true;
}

bool ensureDxc()
{
    if (gDxcResolved) {
        return gDxcCreateInstance != nullptr;
    }
    gDxcResolved = true;
    const std::wstring dllDir = dllDirectoryW();
    if (!dllDir.empty() && tryLoadDxc(dllDir + L"\\dxcompiler.dll")) {
        return true;
    }
    // 系统搜索路径（等价于 LoadLibraryW("dxcompiler.dll")）。
    if (HMODULE probe = LoadLibraryW(L"dxcompiler.dll")) {
        auto create = reinterpret_cast<DxcCreateInstanceProc>(
            GetProcAddress(probe, "DxcCreateInstance"));
        bool loaded = false;
        if (create) {
            wchar_t buf[MAX_PATH] = {};
            const DWORD n = GetModuleFileNameW(probe, buf, MAX_PATH);
            if (n > 0 && n < MAX_PATH) {
                FreeLibrary(probe);
                loaded = tryLoadDxc(std::wstring(buf, n));
            } else {
                FreeLibrary(probe);
            }
        } else {
            FreeLibrary(probe);
        }
        if (loaded) {
            return true;
        }
    }
    if (tryLoadDxc(highestKitsDxCompiler())) {
        return true;
    }
    // 本工作区自带的 DXC 发行包（与 dx12_diag_log.cpp 一样，诊断/开发机专用路径）。
    // 工作区自带的 DXC 发行包：$DX12_DXC_DIR，否则 <workspace>\tools\dxc\bin\x64\dxcompiler.dll
    // （workspace 解析见 dx12_diag_log.h；以前这里写死作者机器的绝对路径）。
    {
        const char* envDir = std::getenv("DX12_DXC_DIR");
        const std::string path = (envDir && envDir[0])
            ? std::string(envDir)
            : diagArtifactPath("tools\\dxc\\bin\\x64\\dxcompiler.dll");
        wchar_t wpath[1024] = {};
        const int n = ::MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, wpath,
            static_cast<int>(sizeof(wpath) / sizeof(wpath[0])));
        if (n > 0 && tryLoadDxc(std::wstring(wpath))) {
            return true;
        }
    }
    return false;
}

std::string blobToUtf8(IDxcBlob* blob)
{
    if (!blob || blob->GetBufferSize() == 0) {
        return std::string();
    }
    return std::string(static_cast<const char*>(blob->GetBufferPointer()),
        (size_t)blob->GetBufferSize());
}

// 把 authored HLSL 编译成 lib_6_3 的 DXIL 容器。
// 返回 false 时 err 里带 DXC 的完整报错文本；调用方回退到内嵌 DXIL。
bool compileSunConeLibrary(const SunConeSettings& cfg, std::vector<unsigned char>& outDxil,
    std::string& err, std::string& note)
{
    if (!ensureDxc()) {
        err = "dxcompiler.dll 未找到（搜索:" + gDxcSearchLog + " ）";
        return false;
    }

    ComPtr<IDxcUtils> utils;
    ComPtr<IDxcCompiler3> compiler;
    HRESULT hr = gDxcCreateInstance(CLSID_DxcUtils, IID_PPV_ARGS(&utils));
    if (FAILED(hr) || !utils) {
        err = "DxcCreateInstance(Utils) hr=0x" + hrText(hr);
        return false;
    }
    hr = gDxcCreateInstance(CLSID_DxcCompiler, IID_PPV_ARGS(&compiler));
    if (FAILED(hr) || !compiler) {
        err = "DxcCreateInstance(Compiler) hr=0x" + hrText(hr);
        return false;
    }

    wchar_t defineSamples[64] = {};
    swprintf_s(defineSamples, L"-DRT_SUN_CONE_SAMPLES=%d", cfg.samples);
    wchar_t defineAngle[64] = {};
    swprintf_s(defineAngle, L"-DRT_SUN_ANGLE_DEG=%.4f", cfg.angleDeg);
    // DX12_RT_SUN_STATIC=1: freeze the cone pattern in time (per-pixel dither
    // only). The per-frame advance is what makes the mask flip between hard and
    // soft states frame-to-frame, i.e. the camera-locked streak substrate.
    bool staticPattern = false;
    {
        wchar_t b[16] = {};
        if (GetEnvironmentVariableW(L"DX12_RT_SUN_STATIC", b, 16) > 0 && b[0] == L'1') {
            staticPattern = true;
        }
    }
    LPCWSTR defineStatic = staticPattern ? L"-DRT_SUN_STATIC_PATTERN=1" : L"-DRT_SUN_DYNAMIC_PATTERN=1";
    dbgLog("rt-shadow dxc: samples=%d angle=%.4f staticPattern=%d",
        cfg.samples, (double)cfg.angleDeg, (int)staticPattern);

    LPCWSTR args[] = {
        L"-T", L"lib_6_3",
        L"-O3",
        L"-HV", L"2018",
        defineSamples,
        defineAngle,
        defineStatic,
    };

    DxcBuffer source{};
    source.Ptr = kRtSunConeHlsl;
    source.Size = std::strlen(kRtSunConeHlsl);
    source.Encoding = DXC_CP_UTF8;

    ComPtr<IDxcResult> result;
    hr = compiler->Compile(&source, args, (UINT32)(sizeof(args) / sizeof(args[0])),
        nullptr, IID_PPV_ARGS(&result));
    HRESULT status = E_FAIL;
    if (result) {
        result->GetStatus(&status);
    }
    ComPtr<IDxcBlob> errors;
    if (result) {
        result->GetOutput(DXC_OUT_ERRORS, IID_PPV_ARGS(&errors), nullptr);
    }
    const std::string text = blobToUtf8(errors.Get());
    if (FAILED(hr) || !result || FAILED(status)) {
        err = "DXC hr=0x" + hrText(FAILED(hr) ? hr : status);
        if (!text.empty()) {
            err += ": " + text.substr(0, 900);
        }
        return false;
    }

    ComPtr<IDxcBlob> dxil;
    hr = result->GetOutput(DXC_OUT_OBJECT, IID_PPV_ARGS(&dxil), nullptr);
    if (FAILED(hr) || !dxil || dxil->GetBufferSize() < 4) {
        err = "DXC output missing (hr=0x" + hrText(hr) + ")";
        return false;
    }
    const auto* bytes = static_cast<const unsigned char*>(dxil->GetBufferPointer());
    if (!(bytes[0] == 'D' && bytes[1] == 'X' && bytes[2] == 'B' && bytes[3] == 'C')) {
        err = "DXC output is not a DXIL container";
        return false;
    }
    outDxil.assign(bytes, bytes + dxil->GetBufferSize());
    note = gDxcVersion.empty() ? std::string("dxc") : ("dxc " + gDxcVersion);
    return true;
}

// ---------------------------------------------------------------------------
// 管线
// ---------------------------------------------------------------------------

bool initPipeline(std::string& err)
{
    DeviceContext* dev = nullptr;
    if (!rtAvailable(dev)) {
        err = "DXR 不可用（无 ID3D12Device5）";
        return false;
    }

    // ---- 根签名：b0 CBV + t0/t1 SRV 表 + u0 UAV 表 ----
    D3D12_DESCRIPTOR_RANGE rangeDepth{};
    rangeDepth.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeDepth.NumDescriptors = 1;
    rangeDepth.BaseShaderRegister = 0;
    rangeDepth.RegisterSpace = 0;
    rangeDepth.OffsetInDescriptorsFromTableStart = 0;

    D3D12_DESCRIPTOR_RANGE rangeTlas{};
    rangeTlas.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeTlas.NumDescriptors = 1;
    rangeTlas.BaseShaderRegister = 1;
    rangeTlas.RegisterSpace = 0;
    rangeTlas.OffsetInDescriptorsFromTableStart = 0;

    D3D12_DESCRIPTOR_RANGE rangeUav{};
    rangeUav.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
    rangeUav.NumDescriptors = 1;
    rangeUav.BaseShaderRegister = 0;
    rangeUav.RegisterSpace = 0;
    rangeUav.OffsetInDescriptorsFromTableStart = 0;

    D3D12_ROOT_PARAMETER params[4]{};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[0].Descriptor.ShaderRegister = 0;
    params[0].Descriptor.RegisterSpace = 0;
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[1].DescriptorTable.NumDescriptorRanges = 1;
    params[1].DescriptorTable.pDescriptorRanges = &rangeDepth;
    params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[2].DescriptorTable.NumDescriptorRanges = 1;
    params[2].DescriptorTable.pDescriptorRanges = &rangeTlas;
    params[2].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    params[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[3].DescriptorTable.NumDescriptorRanges = 1;
    params[3].DescriptorTable.pDescriptorRanges = &rangeUav;
    params[3].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    D3D12_ROOT_SIGNATURE_DESC rsDesc{};
    rsDesc.NumParameters = 4;
    rsDesc.pParameters = params;
    rsDesc.NumStaticSamplers = 0;
    rsDesc.pStaticSamplers = nullptr;
    rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

    ComPtr<ID3DBlob> blob;
    ComPtr<ID3DBlob> errBlob;
    HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &blob, &errBlob);
    if (FAILED(hr)) {
        err = "RT D3D12SerializeRootSignature hr=0x" + hrText(hr);
        if (errBlob) {
            err += " ";
            err.append(static_cast<const char*>(errBlob->GetBufferPointer()),
                errBlob->GetBufferSize());
        }
        return false;
    }
    hr = dev->device->CreateRootSignature(0, blob->GetBufferPointer(),
        blob->GetBufferSize(), IID_PPV_ARGS(&gPipeline.rootSig));
    if (FAILED(hr)) {
        err = "RT CreateRootSignature hr=0x" + hrText(hr);
        return false;
    }

    // ---- RTPSO ----
    // 着色器来源：优先运行时 DXC 编译我们自己的 HLSL（太阳圆锥软阴影），
    // 编译/建管线失败则回退到原来的内嵌 DXIL（硬阴影）。回退只记一次日志。
    gPipeline.sunCone = gSunConeWanted;
    std::vector<unsigned char> authoredDxil;
    std::string compileErr;
    std::string compileNote;
    if (compileSunConeLibrary(gPipeline.sunCone, authoredDxil, compileErr, compileNote)) {
        gPipeline.shaderAuthored = true;
        gPipeline.shaderNote = compileNote;
        gPipeline.dxil = authoredDxil;
        diagLogLine("rt-shadow shader: authored HLSL compiled by DXC (%s) "
            "spp=%d sunAngle=%.2fdeg hlsl=%uB sha256=%.16s dxil=%uB",
            compileNote.c_str(), gPipeline.sunCone.samples, gPipeline.sunCone.angleDeg,
            (unsigned)std::strlen(kRtSunConeHlsl), kRtSunConeHlslSha256,
            (unsigned)authoredDxil.size());
    } else {
        gPipeline.shaderAuthored = false;
        gPipeline.shaderNote = "DXC fallback: " + compileErr;
        diagLogLine("rt-shadow shader: DXC compile FAILED, using embedded DXIL fallback "
            "(hard point-sun shadows) once: %s", compileErr.c_str());
    }

    D3D12_DXIL_LIBRARY_DESC libDesc{};
    if (gPipeline.shaderAuthored) {
        libDesc.DXILLibrary.pShaderBytecode = gPipeline.dxil.data();
        libDesc.DXILLibrary.BytecodeLength = (SIZE_T)gPipeline.dxil.size();
    } else {
        libDesc.DXILLibrary.pShaderBytecode = g_rtShadowLib;
        libDesc.DXILLibrary.BytecodeLength = (SIZE_T)sizeof(g_rtShadowLib);
    }

    D3D12_EXPORT_DESC exports[3]{};
    exports[0].Name = L"RayGen";
    exports[1].Name = L"ClosestHit";
    exports[2].Name = L"Miss";
    libDesc.NumExports = 3;
    libDesc.pExports = exports;

    D3D12_HIT_GROUP_DESC hitGroup{};
    hitGroup.HitGroupExport = L"HitGroup";
    hitGroup.Type = D3D12_HIT_GROUP_TYPE_TRIANGLES;
    hitGroup.ClosestHitShaderImport = L"ClosestHit";
    hitGroup.AnyHitShaderImport = nullptr;
    hitGroup.IntersectionShaderImport = nullptr;

    D3D12_RAYTRACING_SHADER_CONFIG shaderCfg{};
    shaderCfg.MaxPayloadSizeInBytes = sizeof(float);
    shaderCfg.MaxAttributeSizeInBytes = sizeof(float) * 2;

    D3D12_RAYTRACING_PIPELINE_CONFIG pipelineCfg{};
    pipelineCfg.MaxTraceRecursionDepth = 1;  // 只有主 shadow ray，无递归

    D3D12_GLOBAL_ROOT_SIGNATURE globalRoot{};
    globalRoot.pGlobalRootSignature = gPipeline.rootSig.Get();

    LPCWSTR assocExports[] = { L"RayGen", L"ClosestHit", L"Miss", L"HitGroup" };
    D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION assoc{};
    assoc.NumExports = 4;
    assoc.pExports = assocExports;

    D3D12_STATE_SUBOBJECT subobjects[6]{};
    subobjects[0].Type = D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY;
    subobjects[0].pDesc = &libDesc;
    subobjects[1].Type = D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP;
    subobjects[1].pDesc = &hitGroup;
    subobjects[2].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG;
    subobjects[2].pDesc = &shaderCfg;
    subobjects[3].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG;
    subobjects[3].pDesc = &pipelineCfg;
    subobjects[4].Type = D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE;
    subobjects[4].pDesc = &globalRoot;
    subobjects[5].Type = D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION;
    subobjects[5].pDesc = &assoc;
    assoc.pSubobjectToAssociate = &subobjects[2];

    D3D12_STATE_OBJECT_DESC soDesc{};
    soDesc.Type = D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE;
    soDesc.NumSubobjects = 6;
    soDesc.pSubobjects = subobjects;

    hr = dev->device5->CreateStateObject(&soDesc, IID_PPV_ARGS(&gPipeline.stateObject));
    if (FAILED(hr) && gPipeline.shaderAuthored) {
        // authored DXIL 建不出 RTPSO（例如以后换了根签名）→ 立刻回退内嵌 DXIL，
        // 保证这一帧仍然有光追阴影，而不是整个特性消失。
        diagLogLine("rt-shadow shader: CreateStateObject(authored) FAILED hr=0x%s, "
            "retrying with embedded DXIL fallback", hrText(hr).c_str());
        gPipeline.stateObject.Reset();
        gPipeline.shaderAuthored = false;
        gPipeline.dxil.clear();
        gPipeline.shaderNote = "DXC state-object fallback";
        libDesc.DXILLibrary.pShaderBytecode = g_rtShadowLib;
        libDesc.DXILLibrary.BytecodeLength = (SIZE_T)sizeof(g_rtShadowLib);
        hr = dev->device5->CreateStateObject(&soDesc, IID_PPV_ARGS(&gPipeline.stateObject));
    }
    if (FAILED(hr)) {
        err = "RT CreateStateObject hr=0x" + hrText(hr);
        return false;
    }
    hr = gPipeline.stateObject.As(&gPipeline.props);
    if (FAILED(hr)) {
        err = "RT QueryInterface(ID3D12StateObjectProperties) hr=0x" + hrText(hr);
        return false;
    }

    // ---- 描述符堆 ----
    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // 每个 TLAS 槽位一组（t0 深度 / t1 TLAS / u0 输出），轮换使用，
    // 避免覆盖在飞帧 DispatchRays 仍在读取的描述符。
    hd.NumDescriptors = 3 * kTlasSlotCount;
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    hr = dev->device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gPipeline.heap));
    if (FAILED(hr)) {
        err = "RT CreateDescriptorHeap hr=0x" + hrText(hr);
        return false;
    }

    // ---- SBT：raygen / miss / hitgroup ----
    // 64-byte record stride: each table's StartAddress is then 64-byte aligned, as
    // DXR requires (see kSbtRecordStride).  The 32-byte shader identifier occupies
    // the head of each padded record; the padding is zero-initialised and ignored.
    const UINT record = kSbtRecordStride;
    const UINT64 sbtSize = (UINT64)record * 3;
    if (!createRtBuffer(dev->device.Get(), sbtSize, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            &gPipeline.sbt, err, "RT sbt")) {
        return false;
    }
    void* mapped = nullptr;
    if (FAILED(gPipeline.sbt->Map(0, nullptr, &mapped))) {
        err = "RT sbt Map 失败";
        return false;
    }
    const void* rg = gPipeline.props->GetShaderIdentifier(L"RayGen");
    const void* ms = gPipeline.props->GetShaderIdentifier(L"Miss");
    const void* hg = gPipeline.props->GetShaderIdentifier(L"HitGroup");
    if (!rg || !ms || !hg) {
        gPipeline.sbt->Unmap(0, nullptr);
        err = "RT GetShaderIdentifier 返回空";
        return false;
    }
    unsigned char* p = static_cast<unsigned char*>(mapped);
    std::memset(p, 0, (size_t)sbtSize);
    memcpy(p, rg, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    memcpy(p + record, ms, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    memcpy(p + record * 2, hg, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    gPipeline.sbt->Unmap(0, nullptr);
    gPipeline.sbtAddr = gPipeline.sbt->GetGPUVirtualAddress();

    gPipeline.ready = true;
    const UINT dxilBytes = gPipeline.shaderAuthored
        ? (UINT)gPipeline.dxil.size() : (UINT)sizeof(g_rtShadowLib);
    dbgLog("RT scene: pipeline ready (payload=%u B, DXIL=%u B)",
        (unsigned)sizeof(float), dxilBytes);
    diagLogLine("rt-shadow RTPSO ready: shader=%s spp=%d sunAngle=%.2fdeg DXIL=%u B "
        "payload=%u B rootSig=b0/t0/t1/u0 note=%s",
        gPipeline.shaderAuthored ? "authored-hlsl" : "embedded-dxil",
        gPipeline.sunCone.samples, gPipeline.sunCone.angleDeg, dxilBytes,
        (unsigned)sizeof(float), gPipeline.shaderNote.c_str());
    return true;
}

}  // namespace

// ---------------------------------------------------------------------------
// 场景登记（可在 worker 线程调用）
// ---------------------------------------------------------------------------

namespace {

// ===========================================================================
// 26.4 packed terrain-vertex decode
//
// WHY THIS EXISTS
// ---------------
// Up to 26.3 a SOLID/CUTOUT chunk section arrived as a plain
// DefaultVertexFormat.BLOCK stream (float3 position at offset 0, stride 40), so
// the BLAS could consume those bytes directly.  26.4 replaced the terrain vertex
// buffer with a *packed* format that the terrain shader reads through a
// usamplerBuffer (client jar: assets/minecraft/shaders/core/terrain.vsh):
//
//   face record   32 B == 8 x u32 == 2 x RGBA32UI texels
//       w0  = posPacked = x | y<<8 | z<<16, each byte decoded as (byte-7)/15
//             (section-local block coordinate, 1/15 block quantum)
//       w1  = packed colour, w2 = packed brightness, w3/w4 = light coords
//       w5  = bakedQuadIndex  (u32 at byte offset 20)
//   baked region  128 B per face == 4 corners x 32 B
//       corner = float3 sub-quantum position offset (+ u, v)
//
//   position(corner) = unpackPosition(posPacked) + baked.xyz
//
// Feeding those bytes to a D3D12_RAYTRACING_GEOMETRY_DESC as
// DXGI_FORMAT_R32G32B32_FLOAT at stride 32 reinterprets the *words* as floats:
//   x = reinterpret(posPacked)  ~ 1e-38             (exponent comes from the z byte)
//   y = reinterpret(colour)     ~ +/-1e8 .. +/-1e38 (RGBA8 alpha sets the sign)
//   z = reinterpret(brightness) ~ +/-1e19, often NaN/Inf
// The BLAS therefore held astronomically large sliver triangles pinned to each
// section's x-plane.  A 55 deg sun cone crossed one of those planes within a few
// blocks for *every* pixel, so the raw mask became "sky lit, every interior
// geometry pixel shadowed" -- binary, 0 % penumbra, and almost independent of sun
// angle (vertical rays never cross a plane, tilted ones always do).  That is the
// whole defect; the raygen was fine.
//
// The face count is recovered from the data because the Java caller passes a
// byte-derived vertex count, not a face count (Dx12RtScene.java:
// vertexCount = remaining() / stride, where stride is bytes per FACE).
// ===========================================================================

constexpr float kDecodeLo = -1.0f;   // one 16-block section, plus slack
constexpr float kDecodeHi = 17.0f;

inline uint32_t loadU32(const uint8_t* p)
{
    uint32_t v = 0;
    std::memcpy(&v, p, sizeof(v));
    return v;
}

inline float loadF32(const uint8_t* p)
{
    float v = 0.0f;
    std::memcpy(&v, p, sizeof(v));
    return v;
}

// Turn the packed terrain stream into a float3 vertex buffer + quad indices.
// Returns false when the buffer cannot be recognised as packed terrain at all.
bool decodePackedTerrain(const void* raw, size_t size,
    std::vector<float>& positions, std::vector<uint32_t>& indices,
    int& outFaces, int& outMode, float outLo[3], float outHi[3], float& outInRange)
{
    positions.clear();
    indices.clear();
    outFaces = 0;
    outMode = 2;
    outInRange = 0.0f;
    for (int k = 0; k < 3; ++k) {
        outLo[k] = 0.0f;
        outHi[k] = 0.0f;
    }

    const uint8_t* bytes = static_cast<const uint8_t*>(raw);
    if (!bytes || size < 32u) {
        return false;
    }

    // A packed position word never uses bits 24..31 (x/y/z are 8 bits each),
    // while a baked-region float (e.g. 0.031f == 0x3CF5C28F) always sets one of
    // them.  That is what separates the face region from the baked region, and it
    // also bounds the scan when the caller's byte count runs past the real data.
    const size_t faceCap = size / 32u;
    size_t faces = 0;
    while (faces < faceCap) {
        const uint8_t* rec = bytes + faces * 32u;
        if ((loadU32(rec) >> 24u) != 0u) {
            break;
        }
        if (loadU32(rec + 20u) >= faceCap) {
            break;
        }
        ++faces;
    }
    if (faces == 0) {
        return false;
    }
    outFaces = (int)faces;

    // The baked region is a PALETTE of unit quads, 128 B each (4 corners x 32 B),
    // shared by every face with the same orientation -- NOT one record per face.
    // The first captured section proves it: 29 face records carry bakedQuadIndex
    // 0..5 and are followed by exactly 6 x 128 B of corner floats, i.e. the six
    // faces of one cube.  So the palette size must be derived from the byte count
    // that follows the face region, never from `faces`.
    //
    //   position(corner) = unpack(posPacked) + palette[bakedQuadIndex][corner]
    //
    // The base position alone collapses all four corners of a quad onto one point
    // (degenerate triangles, zero occlusion), so a section without a usable
    // palette is REJECTED rather than approximated -- "brighter because the BLAS
    // is empty" must never be reported as a fix.
    const size_t faceBytes = faces * 32u;
    const size_t bakedQuads = (size - faceBytes) / 128u;
    if (bakedQuads < 1u) {
        return false;
    }
    const size_t bakedBase = faceBytes;

    float lo[3] = { 1e30f, 1e30f, 1e30f };
    float hi[3] = { -1e30f, -1e30f, -1e30f };
    size_t inRange = 0;
    positions.reserve(faces * 12u);
    indices.reserve(faces * 6u);

    for (size_t f = 0; f < faces; ++f) {
        const uint8_t* rec = bytes + f * 32u;
        const uint32_t packed = loadU32(rec);
        const float base[3] = {
            (float)((int)(packed & 0xFFu) - 7) / 15.0f,
            (float)((int)((packed >> 8) & 0xFFu) - 7) / 15.0f,
            (float)((int)((packed >> 16) & 0xFFu) - 7) / 15.0f,
        };
        const size_t bakedIndex = (size_t)loadU32(rec + 20u);
        if (bakedIndex >= bakedQuads) {
            return false;   // face references a palette entry that is not there
        }
        for (int c = 0; c < 4; ++c) {
            const uint8_t* corner = bytes + bakedBase
                + bakedIndex * 128u + (size_t)c * 32u;
            const float px = base[0] + loadF32(corner + 0u);
            const float py = base[1] + loadF32(corner + 4u);
            const float pz = base[2] + loadF32(corner + 8u);
            positions.push_back(px);
            positions.push_back(py);
            positions.push_back(pz);
            if (px < lo[0]) lo[0] = px;
            if (py < lo[1]) lo[1] = py;
            if (pz < lo[2]) lo[2] = pz;
            if (px > hi[0]) hi[0] = px;
            if (py > hi[1]) hi[1] = py;
            if (pz > hi[2]) hi[2] = pz;
            if (px >= kDecodeLo && px <= kDecodeHi
                && py >= kDecodeLo && py <= kDecodeHi
                && pz >= kDecodeLo && pz <= kDecodeHi) {
                ++inRange;
            }
        }

        const uint32_t b = (uint32_t)f * 4u;
        indices.push_back(b + 0u);
        indices.push_back(b + 1u);
        indices.push_back(b + 2u);
        indices.push_back(b + 2u);
        indices.push_back(b + 3u);
        indices.push_back(b + 0u);
    }

    for (int k = 0; k < 3; ++k) {
        outLo[k] = lo[k];
        outHi[k] = hi[k];
    }
    outMode = 0;
    const size_t total = faces * 4u;
    outInRange = total ? (float)((double)inRange / (double)total) : 0.0f;
    return outInRange >= 0.99f;
}

}  // namespace

bool rtUpdateSection(long long key, int layer, int cx, int cy, int cz,
    const void* vertices, int vertexBytes, int vertexStride, int vertexCount,
    const void* indices, int indexBytes, int indexCount, bool index32,
    std::string& err)
{
    DeviceContext* dev = nullptr;
    if (!rtAvailable(dev)) {
        err = "DXR 不可用";
        return false;
    }
    if (!vertices || vertexBytes <= 0 || vertexCount < 3 || !indices || indexCount < 3) {
        err = "RT section 几何为空";
        return false;
    }
    if (vertexStride < 12) {
        err = "RT section 顶点 stride 过小: " + std::to_string(vertexStride);
        return false;
    }

    // ---- 26.4 packed terrain buffer -> real float3 vertices ------------------
    // The bytes arriving here are the packed terrain stream (see the note above
    // `decodePackedTerrain`), NOT a float3 stream.  Handing them to the BLAS as
    // R32G32B32_FLOAT is what made every shadow ray hit garbage geometry.
    std::vector<float> positions;
    std::vector<uint32_t> decodedIndices;
    int packedFaces = 0;
    int packedMode = 2;
    float packedLo[3] = { 0.0f, 0.0f, 0.0f };
    float packedHi[3] = { 0.0f, 0.0f, 0.0f };
    float packedInRange = 0.0f;
    const bool water = (layer == 2);
    {
        static int layerLogs = 0;
        if (layerLogs < 8) {
            ++layerLogs;
            diagLogLine("[rt-scene] update layer=%d water=%d verts=%d bytes=%d pos=(%d,%d,%d)",
                (int)layer, water ? 1 : 0, (int)vertexCount, (int)vertexBytes, cx, cy, cz);
        }
    }
    std::vector<uint8_t> combined;
    const void* decodeBytes = vertices;
    size_t decodeSize = (size_t)vertexBytes;
    if (water) {
        std::vector<uint8_t> palette;
        {
            std::lock_guard<std::mutex> lock(gSceneMutex);
            auto it = gSectionPalette.find(key);
            if (it != gSectionPalette.end()) {
                palette = it->second;
            }
        }
        if (palette.empty()) {
            ++gDecodeFailures;
            err = "RT water section has no section palette yet";
            return false;
        }
        combined.assign(static_cast<const uint8_t*>(vertices),
            static_cast<const uint8_t*>(vertices) + (size_t)vertexBytes);
        combined.insert(combined.end(), palette.begin(), palette.end());
        decodeBytes = combined.data();
        decodeSize = combined.size();
    }
    if (!decodePackedTerrain(decodeBytes, decodeSize, positions, decodedIndices,
            packedFaces, packedMode, packedLo, packedHi, packedInRange)) {
        ++gDecodeFailures;
        err = "RT section is not the packed 26.4 terrain format";
        return false;
    }
    if (!water) {
        // Capture this section's baked-quad palette for its water (TRANSLUCENT) layer.
        const size_t faceBytes = (size_t)packedFaces * 32u;
        if ((size_t)vertexBytes > faceBytes) {
            std::lock_guard<std::mutex> lock(gSceneMutex);
            gSectionPalette[key] = std::vector<uint8_t>(
                static_cast<const uint8_t*>(vertices) + faceBytes,
                static_cast<const uint8_t*>(vertices) + (size_t)vertexBytes);
        }
    } else {
        {
            const int glassTris = dx12mc::rtxGlassTriangleCount(cx, cy, cz, positions.data(),
                positions.size() / 3u, decodedIndices.data(), decodedIndices.size());
            std::vector<float> glassTrisWorld;
            const int collected = dx12mc::rtxCollectGlassTriangles(cx, cy, cz, positions.data(),
                positions.size() / 3u, decodedIndices.data(), decodedIndices.size(), glassTrisWorld);
            if (collected >= 0) {
                std::lock_guard<std::mutex> g(gGlassMutex);
                gGlassTriangles[key].swap(glassTrisWorld);
                size_t total = 0;
                for (const auto& kv : gGlassTriangles) {
                    total += kv.second.size() / 9u;
                }
                gGlassTriangleTotal.store(total);
                gGlassSections.store((int)gGlassTriangles.size());
            }
            static int glassLogs = 0;
            if (glassLogs < 4) {
                ++glassLogs;
                diagLogLine("[rt-water] glass tris=%d of %d section=(%d,%d,%d)",
                    glassTris, (int)(decodedIndices.size() / 3u), cx, cy, cz);
            }
            static size_t loggedGlassTotal = 0;
            const size_t totalNow = gGlassTriangleTotal.load();
            if (totalNow >= loggedGlassTotal + 50) {
                loggedGlassTotal = totalNow;
                diagLogLine("[rt-glass] collected triangles=%u sections=%d",
                    (unsigned)totalNow, (int)gGlassSections.load());
            }
        }
        static int waterDecodeLogs = 0;
        if (waterDecodeLogs < 2) {
            ++waterDecodeLogs;
            const uint32_t i0 = decodedIndices.empty() ? 0 : decodedIndices[0];
            const uint32_t i1 = decodedIndices.size() > 1 ? decodedIndices[1] : 0;
            const uint32_t i2 = decodedIndices.size() > 2 ? decodedIndices[2] : 0;
            diagLogLine("[rt-water] decode pos=(%d,%d,%d) faces=%d tris=%d tri0=(%.2f,%.2f,%.2f)(%.2f,%.2f,%.2f)(%.2f,%.2f,%.2f)",
                cx, cy, cz, packedFaces, (int)(decodedIndices.size() / 3u),
                (double)positions[i0 * 3 + 0], (double)positions[i0 * 3 + 1], (double)positions[i0 * 3 + 2],
                (double)positions[i1 * 3 + 0], (double)positions[i1 * 3 + 1], (double)positions[i1 * 3 + 2],
                (double)positions[i2 * 3 + 0], (double)positions[i2 * 3 + 1], (double)positions[i2 * 3 + 2]);
        }
    }
    const int decodedVerts = (int)(positions.size() / 3u);
    const int decodedIdx = (int)decodedIndices.size();

    // Bounds of the interpretation the BLAS used before this fix: the same bytes
    // read as float3 at 32-byte stride.  This is the mechanism proof - expect
    // astronomical values instead of section-local block coordinates.
    float oldLo[3] = { 1e30f, 1e30f, 1e30f };
    float oldHi[3] = { -1e30f, -1e30f, -1e30f };
    size_t oldNaN = 0;
    size_t oldVerts = std::min<size_t>((size_t)vertexCount, (size_t)vertexBytes / 32u);
    for (size_t i = 0; i < oldVerts; ++i) {
        for (int k = 0; k < 3; ++k) {
            const uint8_t* at = static_cast<const uint8_t*>(vertices)
                + i * 32u + (size_t)k * 4u;
            const float v = loadF32(at);
            if (!(v == v) || v > 3.0e38f || v < -3.0e38f) {
                ++oldNaN;
                continue;
            }
            if (v < oldLo[k]) oldLo[k] = v;
            if (v > oldHi[k]) oldHi[k] = v;
        }
    }

    // Evidence first, before any D3D call: if the decode ever regresses, the last
    // lines in dll-diag.log still say whether the vertices were sane.  The raw
    // buffer of the very first section is also dumped so the decoder can be
    // replayed off-box instead of costing another client launch.
    bool firstDecode = false;
    {
        std::lock_guard<std::mutex> lock(gSceneMutex);
        firstDecode = !gLoggedFirstUpdate;
        gLoggedFirstUpdate = true;
    }
    if (firstDecode) {
        diagLogLine("rt-shadow geometry #1: section=(%d,%d,%d) javaVerts=%d "
            "javaStride=%d faces=%d mode=%d verts=%d idx=%d inRange=%.2f",
            cx, cy, cz, vertexCount, vertexStride, packedFaces, packedMode,
            decodedVerts, decodedIdx, packedInRange);
        diagLogLine("rt-shadow geometry #1 bounds lo=(%.2f,%.2f,%.2f) "
            "hi=(%.2f,%.2f,%.2f) | OLD-float3-read verts=%zu "
            "lo=(%.3g,%.3g,%.3g) hi=(%.3g,%.3g,%.3g) nonFinite=%zu",
            packedLo[0], packedLo[1], packedLo[2], packedHi[0], packedHi[1], packedHi[2],
            oldVerts, oldLo[0], oldLo[1], oldLo[2], oldHi[0], oldHi[1], oldHi[2], oldNaN);
        const std::string sectionDumpPath = diagArtifactPath("rt-section-raw.bin");
        if (FILE* f = std::fopen(sectionDumpPath.c_str(), "wb")) {
            std::fwrite(vertices, 1, (size_t)vertexBytes, f);
            std::fclose(f);
            diagLogLine("rt-shadow geometry #1: dumped %d raw bytes to %s "
                "(offline decoder replay)", vertexBytes, sectionDumpPath.c_str());
        }
    }

    const UINT64 vbBytes = (UINT64)positions.size() * sizeof(float);
    const UINT64 ibBytes = (UINT64)decodedIndices.size() * sizeof(uint32_t);

    ComPtr<ID3D12Resource> vb;
    ComPtr<ID3D12Resource> ib;
    if (!createRtBuffer(dev->device.Get(), vbBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            &vb, err, "RT section vb")) {
        return false;
    }
    if (!createRtBuffer(dev->device.Get(), ibBytes, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            &ib, err, "RT section ib")) {
        return false;
    }

    void* dst = nullptr;
    if (FAILED(vb->Map(0, nullptr, &dst))) {
        err = "RT section vb Map 失败";
        return false;
    }
    memcpy(dst, positions.data(), (size_t)vbBytes);
    vb->Unmap(0, nullptr);

    dst = nullptr;
    if (FAILED(ib->Map(0, nullptr, &dst))) {
        err = "RT section ib Map 失败";
        return false;
    }
    memcpy(dst, decodedIndices.data(), (size_t)ibBytes);
    ib->Unmap(0, nullptr);

    auto section = std::make_unique<RtSection>();
    section->key = key;
    section->layer = layer;
    section->cx = cx;
    section->cy = cy;
    section->cz = cz;
    section->vertexCount = decodedVerts;
    section->vertexStride = 12;   // float3, tightly packed
    section->indexCount = decodedIdx;
    section->index32 = true;
    section->vb = vb;
    section->ib = ib;

    const RtKey mapKey{key, layer};
    long long updateNo = 0;
    {
        std::lock_guard<std::mutex> lock(gSceneMutex);
        auto it = gSections.find(mapKey);
        if (it != gSections.end() && it->second->blasBuilt) {
            // 旧几何/BLAS 已被 TLAS 读过，延迟释放（立即释放会在飞帧引用悬垂）。
            PendingFree pending;
            pending.vb = it->second->vb;
            pending.ib = it->second->ib;
            pending.blas = it->second->blas;
            queuePendingFree(std::move(pending));
        }
        gSections[mapKey] = std::move(section);
        gTlasDirty = true;
        updateNo = ++gUpdateCount;
    }
    // NOTE: `section` is moved-from above - never touch it here.  An earlier
    // revision logged section->vertexCount/indexCount after the move; those are
    // offsets 0x18/0x20 of RtSection, so the log dereferenced a null unique_ptr
    // (hs_err ACCESS_VIOLATION at 0x20).  Log the locals instead.
    if ((updateNo % 600) == 0) {
        diagLogLine("rt-shadow geometry updates=%lld faces=%d verts=%d idx=%d "
            "decodeFail=%lld", updateNo, packedFaces, decodedVerts, decodedIdx,
            gDecodeFailures);
    }
    return true;
}

bool rtRemoveSection(long long key)
{
    std::lock_guard<std::mutex> lock(gSceneMutex);
    bool removed = false;
    for (auto it = gSections.begin(); it != gSections.end();) {
        if (it->first.node != key) {
            ++it;
            continue;
        }
        if (it->second->blasBuilt) {
            PendingFree pending;
            pending.vb = it->second->vb;
            pending.ib = it->second->ib;
            pending.blas = it->second->blas;
            queuePendingFree(std::move(pending));
        }
        it = gSections.erase(it);
        removed = true;
    }
    if (removed) {
        gTlasDirty = true;
    }
    return removed;
}

void rtResetScene()
{
    std::lock_guard<std::mutex> lock(gSceneMutex);
    // 不能立即销毁：在飞帧的 TLAS 构建 / DispatchRays 可能仍引用这些资源，
    // 全部转入延迟释放队列，由后续帧的构建调用逐步回收。
    for (auto& entry : gSections) {
        PendingFree pending;
        pending.vb = entry.second->vb;
        pending.ib = entry.second->ib;
        pending.blas = entry.second->blas;
        if (pending.vb || pending.blas) {
            queuePendingFree(std::move(pending));
        }
    }
    gSections.clear();
    gTlasDirty = true;
    gTlasActive = -1;
    gTlasBuildSerial.fetch_add(1);
}

// ---- NRC GI 集成用的只读访问器 --------------------------------------------
// GI 采样循环（nrc_gi.cpp）要两样东西：当前可遍历的 TLAS，以及一个用来把
// 采样点位置归一化到 [0,1] 的场景包围盒。两者都从这里取，避免再建一份场景。
ID3D12Resource* rtActiveTlas() {
    std::lock_guard<std::mutex> lock(gSceneMutex);
    if (gTlasActive < 0 || !gTlas[gTlasActive].tlas) return nullptr;
    return gTlas[gTlasActive].tlas.Get();
}

bool rtSceneBounds(float lower[3], float upper[3]) {
    std::lock_guard<std::mutex> lock(gSceneMutex);
    bool any = false;
    float lo[3] = { 1e30f, 1e30f, 1e30f };
    float hi[3] = { -1e30f, -1e30f, -1e30f };
    for (const auto& kv : gSections) {
        const RtSection& sec = *kv.second;
        if (!sec.blasBuilt) continue;
        const float bmin[3] = { (float)sec.cx * 16.0f, (float)sec.cy * 16.0f,
            (float)sec.cz * 16.0f };
        const float bmax[3] = { bmin[0] + 16.0f, bmin[1] + 16.0f, bmin[2] + 16.0f };
        for (int i = 0; i < 3; ++i) {
            lo[i] = std::min(lo[i], bmin[i]);
            hi[i] = std::max(hi[i], bmax[i]);
        }
        any = true;
    }
    if (!any) return false;
    for (int i = 0; i < 3; ++i) {
        lower[i] = lo[i];
        upper[i] = hi[i];
    }
    return true;
}

RtStats rtGetStats()
{
    std::lock_guard<std::mutex> lock(gSceneMutex);
    RtStats stats;
    std::unordered_set<long long> nodes;
    for (const auto& entry : gSections) {
        nodes.insert(entry.first.node);
        if (!entry.second->blasBuilt) {
            continue;
        }
        ++stats.builtSections;
        stats.triangles += entry.second->indexCount / 3;
    }
    stats.sections = (int)nodes.size();
    stats.tlasReady = gTlasActive >= 0;
    return stats;
}

// ---------------------------------------------------------------------------
// 加速结构构建（渲染线程）
// ---------------------------------------------------------------------------

namespace {

bool buildOneBlas(ID3D12GraphicsCommandList4* list, RtSection& section, std::string& err)
{
    DeviceContext& dev = deviceContextForJni();

    D3D12_RAYTRACING_GEOMETRY_DESC geom{};
    geom.Type = D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES;
    geom.Flags = D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE;
    geom.Triangles.VertexBuffer.StartAddress = section.vb->GetGPUVirtualAddress();
    geom.Triangles.VertexBuffer.StrideInBytes = (UINT)section.vertexStride;
    geom.Triangles.VertexCount = (UINT)section.vertexCount;
    geom.Triangles.VertexFormat = DXGI_FORMAT_R32G32B32_FLOAT;
    geom.Triangles.IndexBuffer = section.ib->GetGPUVirtualAddress();
    geom.Triangles.IndexCount = (UINT)section.indexCount;
    geom.Triangles.IndexFormat = section.index32 ? DXGI_FORMAT_R32_UINT : DXGI_FORMAT_R16_UINT;
    geom.Triangles.Transform3x4 = 0;

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS inputs{};
    inputs.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL;
    inputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
    inputs.NumDescs = 1;
    inputs.pGeometryDescs = &geom;
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;

    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO info{};
    dev.device5->GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &info);
    if (info.ResultDataMaxSizeInBytes == 0 || info.ScratchDataSizeInBytes == 0) {
        err = "BLAS prebuild info 为空";
        return false;
    }

    ComPtr<ID3D12Resource> blas;
    if (!createRtBuffer(dev.device.Get(), info.ResultDataMaxSizeInBytes,
            D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &blas, err, "BLAS")) {
        return false;
    }
    // 暂存缓冲：构建命令只是被录制，资源必须存活到 GPU 执行完成——局部 ComPtr
    // 会在录制后立刻销毁，留下悬垂的 ScratchAccelerationStructureData。
    // 录制完成后转入延迟释放队列（8 帧后回收，避免长期占用显存）。
    ComPtr<ID3D12Resource> scratch;
    // WARNING 1328 fix：D3D12 对 BUFFER 资源忽略 InitialState（除 AS 外一律按 COMMON
    // 创建）。此前传 UNORDERED_ACCESS 只会让调试层每秒报一条 "Ignoring InitialState"，
    // 状态语义完全不变——构建后的 UAV barrier 已经显式同步。传 COMMON 即消除。
    if (!createRtBuffer(dev.device.Get(), info.ScratchDataSizeInBytes,
            D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &scratch, err, "BLAS scratch")) {
        return false;
    }

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC desc{};
    desc.Inputs = inputs;
    desc.DestAccelerationStructureData = blas->GetGPUVirtualAddress();
    desc.ScratchAccelerationStructureData = scratch->GetGPUVirtualAddress();
    desc.SourceAccelerationStructureData = 0;
    list->BuildRaytracingAccelerationStructure(&desc, 0, nullptr);

    {
        PendingFree pending;
        pending.scratch = scratch;
        queuePendingFree(std::move(pending));
    }

    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    barrier.UAV.pResource = blas.Get();
    list->ResourceBarrier(1, &barrier);

    section.blas = blas;
    section.blasBuilt = true;
    return true;
}

struct InstanceEntry {
    long long key;
    int layer;
    float tx, ty, tz;
};

// Water TLAS: same instance/TLAS machinery as the main scene, but only layer-2 sections and a
// separate slot set.
bool buildWaterTlas(ID3D12GraphicsCommandList4* list4, std::string& err)
{
    DeviceContext& dev = deviceContextForJni();
    std::vector<InstanceEntry> entries;
    for (const auto& entry : gSections) {
        const RtSection& s = *entry.second;
        if (!s.blasBuilt || s.layer != 2) {
            continue;
        }
        InstanceEntry e;
        e.key = s.key;
        e.layer = s.layer;
        e.tx = (float)(s.cx * 16);
        e.ty = (float)(s.cy * 16);
        e.tz = (float)(s.cz * 16);
        entries.push_back(e);
    }
    if (entries.empty()) {
        gWaterTlasActive = -1;
        return true;
    }

    const UINT count = (UINT)entries.size();
    const UINT64 instanceBytes = (UINT64)count * sizeof(D3D12_RAYTRACING_INSTANCE_DESC);
    const int slot = (gWaterTlasActive >= 0) ? (gWaterTlasActive + 1) % kTlasSlotCount : 0;

    if (!gWaterInstanceBuffer[slot] || gWaterInstanceCapacity[slot] < count) {
        UINT capacity = gWaterInstanceCapacity[slot];
        while (capacity < count) {
            capacity = capacity == 0 ? 64 : capacity * 2;
        }
        ComPtr<ID3D12Resource> buffer;
        if (!createRtBuffer(dev.device.Get(),
                (UINT64)capacity * sizeof(D3D12_RAYTRACING_INSTANCE_DESC),
                D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_FLAG_NONE, &buffer, err, "water TLAS instances")) {
            return false;
        }
        if (gWaterInstanceBuffer[slot]) {
            PendingFree pending;
            pending.instance = gWaterInstanceBuffer[slot];
            queuePendingFree(std::move(pending));
        }
        gWaterInstanceBuffer[slot] = buffer;
        gWaterInstanceCapacity[slot] = capacity;
    }

    void* mapped = nullptr;
    if (FAILED(gWaterInstanceBuffer[slot]->Map(0, nullptr, &mapped))) {
        err = "water TLAS instances Map failed";
        return false;
    }
    auto* descs = static_cast<D3D12_RAYTRACING_INSTANCE_DESC*>(mapped);
    memset(descs, 0, (size_t)instanceBytes);
    UINT written = 0;
    for (UINT i = 0; i < count; ++i) {
        auto it = gSections.find(RtKey{entries[i].key, entries[i].layer});
        if (it == gSections.end() || !it->second->blasBuilt) {
            continue;
        }
        D3D12_RAYTRACING_INSTANCE_DESC& d = descs[written];
        d.Transform[0][0] = 1.0f;
        d.Transform[1][1] = 1.0f;
        d.Transform[2][2] = 1.0f;
        d.Transform[0][3] = entries[i].tx;
        d.Transform[1][3] = entries[i].ty;
        d.Transform[2][3] = entries[i].tz;
        d.InstanceID = written;
        d.InstanceContributionToHitGroupIndex = 0;
        d.InstanceMask = 0xFF;
        d.Flags = D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE;
        d.AccelerationStructure = it->second->blas->GetGPUVirtualAddress();
        ++written;
    }
    gWaterInstanceBuffer[slot]->Unmap(0, nullptr);
    if (written == 0) {
        gWaterTlasActive = -1;
        return true;
    }

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS inputs{};
    inputs.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
    inputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
    inputs.NumDescs = written;
    inputs.InstanceDescs = gWaterInstanceBuffer[slot]->GetGPUVirtualAddress();
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;

    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO info{};
    dev.device5->GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &info);
    if (info.ResultDataMaxSizeInBytes == 0) {
        err = "water TLAS prebuild info empty";
        return false;
    }

    WaterTlasSlot& target = gWaterTlas[slot];
    if (!target.tlas || target.size < info.ResultDataMaxSizeInBytes) {
        ComPtr<ID3D12Resource> tlas;
        if (!createRtBuffer(dev.device.Get(), info.ResultDataMaxSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &tlas, err, "water TLAS")) {
            return false;
        }
        target.tlas = tlas;
        target.size = info.ResultDataMaxSizeInBytes;
    }
    if (!target.scratch || target.scratch->GetDesc().Width < info.ScratchDataSizeInBytes) {
        ComPtr<ID3D12Resource> scratch;
        if (!createRtBuffer(dev.device.Get(), info.ScratchDataSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &scratch, err, "water TLAS scratch")) {
            return false;
        }
        target.scratch = scratch;
    }

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC desc{};
    desc.Inputs = inputs;
    desc.DestAccelerationStructureData = target.tlas->GetGPUVirtualAddress();
    desc.ScratchAccelerationStructureData = target.scratch->GetGPUVirtualAddress();
    list4->BuildRaytracingAccelerationStructure(&desc, 0, nullptr);

    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    barrier.UAV.pResource = target.tlas.Get();
    list4->ResourceBarrier(1, &barrier);

    gWaterTlasIndex = slot;
    const bool firstWater = (gWaterTlasActive < 0);
    gWaterTlasActive = slot;
    static unsigned sLastWaterInstances = 0;
    if (firstWater || written != sLastWaterInstances) {
        sLastWaterInstances = written;
        int ws = 0;
        long long wt = 0;
        for (const auto& e : gSections) {
            if (e.second->blasBuilt && e.second->layer == 2) {
                ++ws;
                wt += e.second->indexCount / 3;
            }
        }
        float zMin = 1e30f;
        float zMax = -1e30f;
        for (const auto& e : entries) {
            if (e.tz < zMin) zMin = e.tz;
            if (e.tz > zMax) zMax = e.tz;
        }
        diagLogLine("[rt-water] TLAS rebuild: sections=%d tris=%lld instances=%u slot=%d z=[%.0f..%.0f]", ws, wt, (unsigned)written, slot, (double)zMin, (double)zMax);
    }
    return true;
}

bool rebuildTlas(ID3D12GraphicsCommandList4* list4, std::string& err)
{
    DeviceContext& dev = deviceContextForJni();

    std::vector<InstanceEntry> entries;
    for (const auto& entry : gSections) {
        const RtSection& s = *entry.second;
        if (!s.blasBuilt) {
            continue;
        }
        // Water (TRANSLUCENT, layer 2) must never occlude sun/radiance; it gets its own TLAS.
        if (s.layer == 2) {
            continue;
        }
        InstanceEntry e;
        e.key = s.key;
        e.layer = s.layer;
        // section 局部坐标 0..16 -> 世界坐标：section 原点 = 坐标 * 16
        e.tx = (float)(s.cx * 16);
        e.ty = (float)(s.cy * 16);
        e.tz = (float)(s.cz * 16);
        entries.push_back(e);
    }
    if (entries.empty()) {
        gTlasActive = -1;
        gTlasDirty = false;
        gTlasBuildSerial.fetch_add(1);
        std::string waterErr;
        if (!buildWaterTlas(list4, waterErr)) {
            ++gWaterTlasFailures;
        }
        return true;
    }

    const UINT count = (UINT)entries.size();
    const UINT64 instanceBytes = (UINT64)count * sizeof(D3D12_RAYTRACING_INSTANCE_DESC);

    // 轮换槽位：槽位数 > 在飞帧数，保证被重写的槽位已经执行完毕。
    const int slot = (gTlasActive >= 0) ? (gTlasActive + 1) % kTlasSlotCount : 0;

    // 实例描述缓冲同样按槽位轮换：在飞帧可能仍在读旧内容。
    if (!gInstanceBuffer[slot] || gInstanceCapacity[slot] < count) {
        UINT capacity = gInstanceCapacity[slot];
        while (capacity < count) {
            capacity = capacity == 0 ? 256 : capacity * 2;
        }
        ComPtr<ID3D12Resource> buffer;
        if (!createRtBuffer(dev.device.Get(), (UINT64)capacity * sizeof(D3D12_RAYTRACING_INSTANCE_DESC),
                D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_FLAG_NONE, &buffer, err, "TLAS instances")) {
            return false;
        }
        if (gInstanceBuffer[slot]) {
            // 旧缓冲可能仍被在飞帧的 TLAS 构建命令读取，延迟释放。
            PendingFree pending;
            pending.instance = gInstanceBuffer[slot];
            queuePendingFree(std::move(pending));
        }
        gInstanceBuffer[slot] = buffer;
        gInstanceCapacity[slot] = capacity;
    }

    void* mapped = nullptr;
    if (FAILED(gInstanceBuffer[slot]->Map(0, nullptr, &mapped))) {
        err = "TLAS instances Map 失败";
        return false;
    }
    auto* descs = static_cast<D3D12_RAYTRACING_INSTANCE_DESC*>(mapped);
    memset(descs, 0, (size_t)instanceBytes);
    for (UINT i = 0; i < count; ++i) {
        auto it = gSections.find(RtKey{entries[i].key, entries[i].layer});
        if (it == gSections.end() || !it->second->blasBuilt) {
            continue;
        }
        D3D12_RAYTRACING_INSTANCE_DESC& d = descs[i];
        // 仅平移：3x4 row-major 仿射矩阵
        d.Transform[0][0] = 1.0f;
        d.Transform[1][1] = 1.0f;
        d.Transform[2][2] = 1.0f;
        d.Transform[0][3] = entries[i].tx;
        d.Transform[1][3] = entries[i].ty;
        d.Transform[2][3] = entries[i].tz;
        d.InstanceID = i;
        d.InstanceContributionToHitGroupIndex = 0;
        d.InstanceMask = 0xFF;
        // MC 的三角形绕序与 DXR 默认的顺时针前向不一定一致，关闭裁剪保证不漏遮挡。
        d.Flags = D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE;
        d.AccelerationStructure = it->second->blas->GetGPUVirtualAddress();
    }
    gInstanceBuffer[slot]->Unmap(0, nullptr);

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS inputs{};
    inputs.Type = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL;
    inputs.DescsLayout = D3D12_ELEMENTS_LAYOUT_ARRAY;
    inputs.NumDescs = count;
    inputs.InstanceDescs = gInstanceBuffer[slot]->GetGPUVirtualAddress();
    inputs.Flags = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE;

    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO info{};
    dev.device5->GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &info);
    if (info.ResultDataMaxSizeInBytes == 0) {
        err = "TLAS prebuild info 为空";
        return false;
    }

    // 槽位已在上面选好；写目标槽位，避免与在飞帧 DispatchRays 抢同一资源。
    TlasSlot& target = gTlas[slot];
    if (!target.tlas || target.tlasSize < info.ResultDataMaxSizeInBytes) {
        ComPtr<ID3D12Resource> tlas;
        if (!createRtBuffer(dev.device.Get(), info.ResultDataMaxSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &tlas, err, "TLAS")) {
            return false;
        }
        target.tlas = tlas;
        target.tlasSize = info.ResultDataMaxSizeInBytes;
    }
    if (!target.scratch || target.scratch->GetDesc().Width < info.ScratchDataSizeInBytes) {
        ComPtr<ID3D12Resource> scratch;
        // WARNING 1328 fix：同上（BLAS scratch）——BUFFER 的 InitialState 被运行时忽略，
        // 传 COMMON 不改变任何行为，只消除每帧调试层噪音。
        if (!createRtBuffer(dev.device.Get(), info.ScratchDataSizeInBytes,
                D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, &scratch, err, "TLAS scratch")) {
            return false;
        }
        target.scratch = scratch;
    }

    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC desc{};
    desc.Inputs = inputs;
    desc.DestAccelerationStructureData = target.tlas->GetGPUVirtualAddress();
    desc.ScratchAccelerationStructureData = target.scratch->GetGPUVirtualAddress();
    desc.SourceAccelerationStructureData = 0;
    list4->BuildRaytracingAccelerationStructure(&desc, 0, nullptr);

    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    barrier.UAV.pResource = target.tlas.Get();
    list4->ResourceBarrier(1, &barrier);

    gTlasIndex = slot;
    gTlasActive = slot;
    gTlasDirty = false;
    gTlasBuildSerial.fetch_add(1);
    std::string waterErr;
    if (!buildWaterTlas(list4, waterErr)) {
        ++gWaterTlasFailures;
        if (gWaterTlasFailures == 1) {
            diagLogLine("rt-water TLAS build FAILED: %s", waterErr.c_str());
        }
    }
    return true;
}

}  // namespace

bool rtBuildAccelerationStructures(CommandContext* ctx, std::string& err)
{
    DeviceContext* dev = nullptr;
    if (!rtAvailable(dev)) {
        err = "DXR 不可用";
        return false;
    }
    if (!ctx || !ctx->commandList) {
        err = "RT: 命令列表未打开";
        return false;
    }

    std::lock_guard<std::mutex> lock(gSceneMutex);

    ComPtr<ID3D12GraphicsCommandList4> list4;
    if (FAILED(ctx->commandList->QueryInterface(IID_PPV_ARGS(&list4)))) {
        err = "RT: 命令列表没有 GraphicsCommandList4";
        return false;
    }

    // 1) 分帧构建 BLAS
    int built = 0;
    for (auto& entry : gSections) {
        RtSection& s = *entry.second;
        if (s.blasBuilt) {
            continue;
        }
        if (built >= kBlasBuildsPerFrame) {
            break;
        }
        if (buildOneBlas(list4.Get(), s, err)) {
            gTlasDirty = true;
            ++built;
        }
        // 单个 section 失败不致命（可能是退化三角形），继续下一个。
    }

    // 2) 延迟释放 BLAS 已消费的几何缓冲。frame count is only a lower bound.
    // The 2026-12-12 capture faulted a DISPATCH traversing a TLAS whose BLAS had
    // been freed, because the old gate compared against a fence value captured 8
    // frames earlier. Now require BOTH: (a) the GPU has completed every submit
    // issued so far, and (b) a newer TLAS generation is active (so the active
    // TLAS cannot reference the queued BLAS; a failed rebuild keeps the old TLAS
    // active and therefore keeps the release blocked).
    DeviceContext& pfDev = deviceContextForJni();
    const UINT64 pfGpuDone = pfDev.queueFence
        ? pfDev.queueFence->GetCompletedValue() : UINT64_MAX;
    const UINT64 pfSubmitFence = pfDev.queueFence ? pfDev.queueFenceValue : 0;
    const UINT64 pfTlasSerial = gTlasBuildSerial.load();
    size_t heldByFence = 0;
    size_t heldByTlas = 0;
    for (size_t i = 0; i < gPendingFree.size();) {
        PendingFree& p = gPendingFree[i];
        if (--p.framesLeft > 0) {
            ++i;
            continue;
        }
        if (pfSubmitFence != 0 && pfGpuDone < pfSubmitFence) {
            ++heldByFence;
            ++i;
            continue;
        }
        if (pfTlasSerial <= p.tlasSerial) {
            ++heldByTlas;
            ++i;
            continue;
        }
        gPendingFree.erase(gPendingFree.begin() + (long long)i);
    }
    if (heldByFence > 0 || heldByTlas > 0) {
        static long long sHeldFenceTotal = 0;
        static long long sHeldTlasTotal = 0;
        static long long sHeldLogs = 0;
        sHeldFenceTotal += (long long)heldByFence;
        sHeldTlasTotal += (long long)heldByTlas;
        if (sHeldLogs++ % 600 == 0) {
            diagLogLine("rt-shadow pending-free held: fence=%zu tlas=%zu totalFence=%lld "
                "totalTlas=%lld gpuDone=%llu submit=%llu tlasSerial=%llu pending=%zu",
                heldByFence, heldByTlas, sHeldFenceTotal, sHeldTlasTotal,
                (unsigned long long)pfGpuDone, (unsigned long long)pfSubmitFence,
                (unsigned long long)pfTlasSerial, gPendingFree.size());
        }
    }

    // 3) TLAS
    if (gTlasDirty) {
        // S6 fix：此前 `rebuildTlas(list4.Get(), err);` 把返回值和错误串一起丢掉，
        // 函数仍然 return true —— 于是 TLAS 建失败时 gTlasActive 继续指向**上一份**
        // TLAS，新加载的区块静默地从阴影/GI 里消失，没有计数、没有日志。
        // 现在：失败时计数 + 首条/每 600 条留痕，并把 false 传回调用方（Java 侧
        // dx12RtBuildScene 的失败分支只是计一次 dispatchFail 并跳过本帧 dispatch，
        // 不会中断渲染）。
        // 回退语义保持不变：gTlasActive 不动（继续用上一份 TLAS），gTlasDirty 也
        // 保持 true（下一帧重尝试）——那正是 rebuildTlas 失败路径的既有行为。
        if (!rebuildTlas(list4.Get(), err)) {
            ++gTlasBuildFailures;
            if (gTlasBuildFailures == 1 || (gTlasBuildFailures % 600) == 0) {
                diagLogLine("rt-shadow TLAS rebuild FAILED #%lld: %s "
                    "(keeping stale tlasSlot=%d, gTlasDirty stays true)",
                    gTlasBuildFailures, err.c_str(), gTlasActive);
            }
            return false;
        }
    }

    // 诊断：TLAS 首次可采样时打一条带真实计数的行（sections/built/tris 全非零
    // 才说明区块几何真的进了加速结构），之后每 600 帧一条场景规模。
    if (gTlasActive >= 0) {
        int builtSections = 0;
        long long tris = 0;
        for (const auto& entry : gSections) {
            if (!entry.second->blasBuilt) {
                continue;
            }
            ++builtSections;
            tris += entry.second->indexCount / 3;
        }
        if (!gLoggedTlasReady) {
            gLoggedTlasReady = true;
            diagLogLine("rt-shadow BLAS/TLAS built: sections=%d built=%d tris=%lld tlasSlot=%d "
                "instances=%d", (int)gSections.size(), builtSections, tris, gTlasActive,
                builtSections);
        } else if ((++gBuildFrames % 600) == 0) {
            diagLogLine("rt-shadow scene: sections=%d built=%d tris=%lld tlasSlot=%d "
                "tlasFail=%lld", (int)gSections.size(), builtSections, tris, gTlasActive,
                gTlasBuildFailures);
        }
    } else if ((++gBuildFrames % 600) == 0) {
        diagLogLine("rt-shadow scene: no TLAS yet (sections=%d, tlasFail=%lld, "
            "waiting for chunk geometry)", (int)gSections.size(), gTlasBuildFailures);
    }
    return true;
}

bool rtEnsurePipeline(std::string& err)
{
    if (gPipeline.failed) {
        err = gPipeline.failReason;
        return false;
    }
    if (gPipeline.ready) {
        // rt_sun_angle / rt_samples 是编译期宏，改值意味着重建 RTPSO。
        //
        // 2026-12-09 (P0 A/B): 以前只在 dispatch 前重建，之后只提示"重启生效"。为了让太阳
        // 圆锥的 A/B 能**在同一姿势、同一太阳角**下完成（重启无法保证世界状态一致），现在
        // 允许在 dispatch 之后重建：旧的 state object 不立刻释放，而是移进 gRetiredPipelines
        // 保留 8 帧——帧环只有 3 槽，8 帧足以保证 GPU 不再引用它，避免 use-after-free。
        if (gPipeline.sunCone.angleDeg != gSunConeWanted.angleDeg
            || gPipeline.sunCone.samples != gSunConeWanted.samples) {
            const float oldAngle = gPipeline.sunCone.angleDeg;
            const int oldSpp = gPipeline.sunCone.samples;
            const bool beforeFirstDispatch = (gDispatchCount == 0);
            constexpr size_t kRetireDepth = 8;
            if (gRetiredPipelines.size() >= kRetireDepth) {
                gRetiredPipelines.erase(gRetiredPipelines.begin());
            }
            gRetiredPipelines.push_back(std::move(gPipeline));
            gPipeline = RtPipeline{};
            diagLogLine("rt-shadow shader: sun-cone params changed (spp %d->%d, sunAngle "
                "%.2f->%.2fdeg) %s — rebuilding RTPSO (old state object retired, %zu in ring)",
                oldSpp, gSunConeWanted.samples, oldAngle, gSunConeWanted.angleDeg,
                beforeFirstDispatch ? "before first dispatch" : "live after dispatch",
                gRetiredPipelines.size());
        }
        if (gPipeline.ready) {
            return true;
        }
    }
    std::string e;
    if (!initPipeline(e)) {
        gPipeline.failed = true;
        gPipeline.failReason = e;
        dbgLog("RT scene: 管线初始化失败（%s），光追 pass 将被跳过", e.c_str());
        err = e;
        return false;
    }
    return true;
}

// Java 侧 rt_sun_angle / rt_samples：只记录期望值，真正生效在建 RTPSO 时。
void rtSetSunCone(float angleDeg, int samples)
{
    const SunConeSettings next = clampSunCone(angleDeg, samples);
    if (next.angleDeg == gSunConeWanted.angleDeg && next.samples == gSunConeWanted.samples) {
        return;
    }
    gSunConeWanted = next;
    diagLogLine("rt-shadow sun cone: rt_sun_angle=%.2fdeg rt_samples=%d "
        "(penumbra half-width = distance * tan(angle))", next.angleDeg, next.samples);
}

// ---------------------------------------------------------------------------
// DispatchRays
// ---------------------------------------------------------------------------

bool rtDispatch(CommandContext* ctx, Dx12Object* depthView,
    Dx12Object* outTex, Dx12Object* uniformBuffer, long long uniformOffset,
    int width, int height, std::string& err)
{
    std::string e;
    if (!rtEnsurePipeline(e)) {
        err = e;
        logDispatchSkip("RTPSO not ready");
        return false;
    }
    if (!ctx || !ctx->commandList || !depthView || !outTex || !uniformBuffer) {
        err = "RT dispatch 参数不完整";
        logDispatchSkip("incomplete dispatch arguments");
        return false;
    }
    if (gTlasActive < 0) {
        err = "RT: TLAS 尚未构建";
        logDispatchSkip("no TLAS yet (no chunk geometry or BLAS still building)");
        return false;
    }
    if (!depthView->sourceTexture) {
        err = "RT: 深度视图没有底层纹理";
        logDispatchSkip("depth view has no backing texture");
        return false;
    }

    DeviceContext& dev = deviceContextForJni();
    ComPtr<ID3D12GraphicsCommandList4> list4;
    if (FAILED(ctx->commandList->QueryInterface(IID_PPV_ARGS(&list4)))) {
        err = "RT: 命令列表没有 GraphicsCommandList4";
        logDispatchSkip("command list lacks GraphicsCommandList4");
        return false;
    }

    // ---- 写描述符：t0 深度 / t1 TLAS / u0 输出 ----
    // 描述符按 TLAS 槽位分段：同一段要隔 kTlasSlotCount 帧才会被重写，
    // 避免覆盖在飞帧 DispatchRays 仍在读取的描述符。
    const UINT inc = dev.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    D3D12_CPU_DESCRIPTOR_HANDLE cpu = gPipeline.heap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)inc * 3 * gTlasActive;

    D3D12_CPU_DESCRIPTOR_HANDLE hDepth = cpu;
    D3D12_CPU_DESCRIPTOR_HANDLE hTlas{ cpu.ptr + inc };
    D3D12_CPU_DESCRIPTOR_HANDLE hUav{ cpu.ptr + (SIZE_T)inc * 2 };

    dev.device->CopyDescriptorsSimple(1, hDepth, depthView->cpuHandle,
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    D3D12_SHADER_RESOURCE_VIEW_DESC tlasSrv{};
    tlasSrv.ViewDimension = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE;
    tlasSrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    tlasSrv.RaytracingAccelerationStructure.Location =
        gTlas[gTlasActive].tlas->GetGPUVirtualAddress();
    dev.device->CreateShaderResourceView(nullptr, &tlasSrv, hTlas);

    D3D12_UNORDERED_ACCESS_VIEW_DESC uav{};
    uav.Format = outTex->dxgiFormat;
    uav.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    uav.Texture2D.MipSlice = 0;
    uav.Texture2D.PlaneSlice = 0;
    dev.device->CreateUnorderedAccessView(outTex->resource.Get(), nullptr, &uav, hUav);

    // ---- 资源状态 ----
    transitionTextureTo(ctx, depthView->sourceTexture,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTextureTo(ctx, outTex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    // ---- 绑定 & dispatch ----
    ID3D12DescriptorHeap* heaps[] = { gPipeline.heap.Get() };
    list4->SetDescriptorHeaps(1, heaps);
    list4->SetComputeRootSignature(gPipeline.rootSig.Get());
    list4->SetComputeRootConstantBufferView(0,
        uniformBuffer->resource->GetGPUVirtualAddress() + (UINT64)uniformOffset);

    D3D12_GPU_DESCRIPTOR_HANDLE gpu = gPipeline.heap->GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (UINT64)inc * 3 * gTlasActive;
    D3D12_GPU_DESCRIPTOR_HANDLE gpuDepth{ gpu.ptr };
    D3D12_GPU_DESCRIPTOR_HANDLE gpuTlas{ gpu.ptr + inc };
    D3D12_GPU_DESCRIPTOR_HANDLE gpuUav{ gpu.ptr + (SIZE_T)inc * 2 };
    list4->SetComputeRootDescriptorTable(1, gpuDepth);
    list4->SetComputeRootDescriptorTable(2, gpuTlas);
    list4->SetComputeRootDescriptorTable(3, gpuUav);

    list4->SetPipelineState1(gPipeline.stateObject.Get());

    // Every StartAddress below must be 64-byte aligned (kSbtRecordStride = 64).
    const UINT record = kSbtRecordStride;
    D3D12_DISPATCH_RAYS_DESC dispatch{};
    dispatch.RayGenerationShaderRecord.StartAddress = gPipeline.sbtAddr;
    dispatch.RayGenerationShaderRecord.SizeInBytes = record;
    dispatch.MissShaderTable.StartAddress = gPipeline.sbtAddr + record;
    dispatch.MissShaderTable.SizeInBytes = record;
    dispatch.MissShaderTable.StrideInBytes = record;
    dispatch.HitGroupTable.StartAddress = gPipeline.sbtAddr + record * 2;
    dispatch.HitGroupTable.SizeInBytes = record;
    dispatch.HitGroupTable.StrideInBytes = record;
    dispatch.Width = (UINT)std::max(width, 1);
    dispatch.Height = (UINT)std::max(height, 1);
    dispatch.Depth = 1;
    list4->DispatchRays(&dispatch);

    // 输出纹理随后会被普通 pass 采样。
    transitionTextureTo(ctx, outTex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);

    // 诊断：首次 dispatch + 每 600 次一行（含输出尺寸 / 采样数 / 太阳角 /
    // 着色器来源），用来证明"每帧都在跑"，以及跑的是 authored HLSL 还是回退。
    const long long n = ++gDispatchCount;
    const char* shaderTag = gPipeline.shaderAuthored ? "authored" : "embedded";
    if (!gLoggedFirstDispatch) {
        gLoggedFirstDispatch = true;
        RtStats s = rtGetStats();
        diagLogLine("rt-shadow first dispatch: %dx%d depthView=%p uav=%p tlasSlot=%d "
            "built=%d tris=%d shader=%s spp=%d sunAngle=%.2fdeg", width, height,
            (void*)depthView, (void*)outTex, gTlasActive, s.builtSections, s.triangles,
            shaderTag, gPipeline.sunCone.samples, gPipeline.sunCone.angleDeg);
    } else if ((n % 600) == 0) {
        RtStats s = rtGetStats();
        diagLogLine("rt-shadow ok #%lld: %dx%d tlasSlot=%d built=%d tris=%d shader=%s "
            "spp=%d sunAngle=%.2fdeg", n, width, height, gTlasActive, s.builtSections,
            s.triangles, shaderTag, gPipeline.sunCone.samples,
            gPipeline.sunCone.angleDeg);
    }
    return true;
}

// ---------------------------------------------------------------------------
// 诊断：RT 太阳可见性掩码的一次性读回统计（Java: Dx12Native.dx12RtMaskStats）
//
// 回答的问题很具体：掩码是不是真的有内容，并且真的到达合成阶段——
//   受光地面 ≈ 1，遮挡物下面 = 0，两者之间是半影带（0<v<1）。
// 同时把解码后的掩码写成 rt-shadow-mask.pgm，方便两次运行做像素级 A/B。
// 读回会用 deviceWaitIdle 阻塞 GPU，因此**每会话只调用一次**。
// ---------------------------------------------------------------------------
namespace {

float halfToFloat(uint16_t h)
{
    const uint32_t sign = (uint32_t)(h >> 15) & 0x1u;
    const uint32_t exp = (uint32_t)(h >> 10) & 0x1Fu;
    const uint32_t mant = (uint32_t)h & 0x3FFu;
    float v;
    if (exp == 0) {
        // 次正规数：mant * 2^-24
        v = (float)mant * (1.0f / 16777216.0f);
    } else if (exp == 31) {
        v = mant ? 0.0f : 1.0f;   // NaN/Inf 当成 0/1，统计里不放大
    } else {
        // 正规数：(1 + mant/1024) * 2^(exp-15)。必须用 ldexp：exp<15 时指数为负，
        // 用 1u<<(exp-15) 是未定义行为（会得到巨大值→被 clamp 成 1.0，把半影全算成"受光"，
        // 曾经让 4spp 的掩码看起来是二值的）。
        v = (1.0f + (float)mant / 1024.0f) * std::ldexp(1.0f, (int)exp - 15);
    }
    return sign ? -v : v;
}

// RT-mask dumps live in the diag workspace root (see dx12_diag_log.h).

}  // namespace

bool rtMaskStats(Dx12Object* tex, const char* tag, const char* label, std::string& summary)
{
    DeviceContext& d = deviceContextForJni();
    if (!d.device || !d.queue || !tex || tex->kind != Dx12Object::Kind::Texture
        || !tex->resource) {
        summary = "invalid texture handle";
        return false;
    }
    std::string err;
    if (!deviceWaitIdle(err)) {
        summary = "deviceWaitIdle failed: " + err;
        return false;
    }
    ID3D12Resource* r = tex->resource.Get();
    const D3D12_RESOURCE_DESC td = r->GetDesc();
    const UINT w = (UINT)td.Width, h = td.Height;
    if (w == 0 || h == 0 || w > 8192 || h > 8192) {
        summary = "bad dimensions";
        return false;
    }
    if (td.Format != DXGI_FORMAT_R16G16B16A16_FLOAT && td.Format != DXGI_FORMAT_R16_FLOAT) {
        summary = "unexpected mask format (want RGBA16_FLOAT or R16_FLOAT)";
        return false;
    }
    const UINT components = (td.Format == DXGI_FORMAT_R16G16B16A16_FLOAT) ? 4u : 1u;
    const UINT bpp = components * 2u;
    const UINT64 rowBytes = (UINT64)w * bpp;
    const UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    const UINT64 total = pitch * h;

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = total;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ComPtr<ID3D12Resource> staging;
    if (FAILED(d.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
            D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) {
        summary = "staging create failed";
        return false;
    }
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> cl;
    if (FAILED(d.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&alloc)))
        || FAILED(d.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(),
            nullptr, IID_PPV_ARGS(&cl)))) {
        summary = "command list create failed";
        return false;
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
    dst.PlacedFootprint.Footprint.Format = td.Format;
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
    d.queue->ExecuteCommandLists(1, lists);
    const UINT64 fv = ++d.queueFenceValue;
    if (FAILED(d.queue->Signal(d.queueFence.Get(), fv))
        || !waitForQueueFenceValue(fv, 10'000'000'000ULL, err)) {
        summary = "readback fence failed: " + err;
        return false;
    }
    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) {
        summary = "Map failed";
        return false;
    }
    const uint8_t* base = (const uint8_t*)ptr;

    // 统计 + 8-bit PGM（w*h 字节，取 r 通道 = 可见性）。
    std::vector<uint8_t> pgm((size_t)w * h);
    double sum = 0.0;
    float vmin = 1e30f, vmax = -1e30f;
    size_t zero = 0, one = 0, mid = 0;
    // Diagnostic channels written by the raygen (see rt_sun_cone_shadow.hlsl):
    //   .g = guaranteed-miss probe (must be 1.0 when the miss path is delivered)
    //   .b = N.L used for the ray bias (-1 for sky / no surface)
    // They separate "the ray tracer is fine and the sun really is occluded" from
    // "every traced ray is reported as a hit" and from "the normals face away".
    double probeSum = 0.0;
    size_t probeSeen = 0;
    double ndlLitSum = 0.0, ndlDarkSum = 0.0;
    size_t ndlLitN = 0, ndlDarkN = 0;
    for (UINT y = 0; y < h; ++y) {
        const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch);
        for (UINT x = 0; x < w; ++x) {
            float v = halfToFloat(row[x * components]);
            if (!(v >= 0.0f)) v = 0.0f;
            if (v > 1.0f) v = 1.0f;
            sum += v;
            vmin = std::min(vmin, v);
            vmax = std::max(vmax, v);
            if (v <= 0.001f) ++zero;
            else if (v >= 0.999f) ++one;
            else ++mid;
            pgm[(size_t)y * w + x] = (uint8_t)std::lround(v * 255.0f);
            if (components >= 4) {
                const float probe = halfToFloat(row[x * components + 1]);
                const float ndl = halfToFloat(row[x * components + 2]);
                ++probeSeen;
                if (probe > 0.5f) {
                    probeSum += 1.0;
                }
                if (ndl >= 0.0f) {   // -1 marks "no surface"
                    if (v >= 0.999f) {
                        ndlLitSum += (double)ndl;
                        ++ndlLitN;
                    } else if (v <= 0.001f) {
                        ndlDarkSum += (double)ndl;
                        ++ndlDarkN;
                    }
                }
            }
        }
    }
    staging->Unmap(0, nullptr);

    // Shadow-edge sharpness metric (P1/P2 A/B).
    //
    // Penumbra fraction alone cannot distinguish "a wide, correctly-shaped ramp"
    // from "a mush": both are intermediate values. The mean gradient magnitude
    // over the intermediate band does: a correctly resolved penumbra is a *ramp*
    // (small, consistent gradient), while a denoiser that has spread the mask
    // too far smears it (smaller gradient over a wider band) and a hard/aliased
    // edge has a large gradient concentrated in one pixel. Reported together
    // with the band width so the pair is unambiguous.
    double gradSum = 0.0;
    long long gradCount = 0;
    long long edgeish = 0;
    for (UINT y = 0; y + 1 < h; ++y) {
        for (UINT x = 0; x + 1 < w; ++x) {
            const int c = pgm[(size_t)y * w + x];
            const int gx = std::abs((int)pgm[(size_t)y * w + (x + 1)] - c);
            const int gy = std::abs((int)pgm[(size_t)(y + 1) * w + x] - c);
            const double g = 0.5 * (double)(gx + gy) / 255.0;
            if (g > (1.0 / 255.0)) {
                gradSum += g;
                ++gradCount;
            }
            if (g > 0.25) ++edgeish;
        }
    }
    const double gradMean = gradCount > 0 ? gradSum / (double)gradCount : 0.0;

    const double n = (double)w * (double)h;
    char buf[768];
    std::snprintf(buf, sizeof(buf),
        "%s %ux%u min=%.3f mean=%.3f max=%.3f | shadowed(0)=%.1f%% lit(1)=%.1f%% "
        "penumbra=%.1f%% gradMean=%.4f edge(>0.25)=%.3f%% | missProbe=%.1f%% "
        "ndlLit=%.3f ndlDark=%.3f -> %s",
        tag ? tag : "mask", w, h, vmin, sum / n, vmax, 100.0 * (double)zero / n,
        100.0 * (double)one / n, 100.0 * (double)mid / n, gradMean,
        100.0 * (double)edgeish / n,
        probeSeen ? 100.0 * probeSum / (double)probeSeen : -1.0,
        ndlLitN ? ndlLitSum / (double)ndlLitN : -1.0,
        ndlDarkN ? ndlDarkSum / (double)ndlDarkN : -1.0,
        mid == 0 ? "HARD EDGES ONLY (no penumbra resolved)" : "penumbra present");
    summary = buf;

    // Band-resolved r/a statistics for 4-channel textures (2026-12-09 late: used to
    // read the NRC D2b composite terms - rgb = radiance to add, a = attenuation -
    // by screen band, so the no-material sky can be compared with geometry without
    // depending on the debug-view path). Bands are rows 1/8..h/8 (top), 3/8..5/8
    // (middle), 7/8..h-1 (bottom); a "band" line is printed only for RGBA16F.
    if (components >= 4) {
        struct Band { UINT y0, y1; const char* name; };
        const Band bands[3] = {
            { 1, (UINT)std::max<UINT>(2, h / 8), "top" },
            { (UINT)((UINT64)h * 3 / 8), (UINT)std::max<UINT>(3, (UINT64)h * 5 / 8), "mid" },
            { (UINT)std::max<UINT>(1, (UINT64)h * 7 / 8), h, "bot" },
        };
        char bandBuf[512];
        std::string bandsTxt;
        for (const Band& b : bands) {
            double rSum = 0.0, gSum = 0.0, bSum = 0.0, aSum = 0.0;
            size_t cnt = 0, aLow = 0;
            for (UINT y = b.y0; y < b.y1; ++y) {
                const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch);
                for (UINT x = 0; x < w; ++x) {
                    rSum += halfToFloat(row[x * components + 0]);
                    gSum += halfToFloat(row[x * components + 1]);
                    bSum += halfToFloat(row[x * components + 2]);
                    const float aa = halfToFloat(row[x * components + 3]);
                    aSum += aa;
                    if (aa < 0.99f) ++aLow;
                    ++cnt;
                }
            }
            std::snprintf(bandBuf, sizeof(bandBuf),
                "%s%s=%.3f/%.3f/%.3f/%.6f(<1:%.1f%%)", bandsTxt.empty() ? "" : " ",
                b.name,
                cnt ? rSum / (double)cnt : 0.0, cnt ? gSum / (double)cnt : 0.0,
                cnt ? bSum / (double)cnt : 0.0, cnt ? aSum / (double)cnt : 0.0,
                cnt ? 100.0 * (double)aLow / (double)cnt : 0.0);
            bandsTxt += bandBuf;
        }
        summary += " | bands r/g/b/a: " + bandsTxt;
    }

    // Two files per call: the canonical name existing tooling reads, and a
    // label-specific one. The label carries the stage AND the sample frame
    // (e.g. "rt-mask-denoised-f0120"), so a steady-state sampling series or a
    // live A/B never overwrites the evidence it just produced - which is how
    // the previous single-file dump lost one leg of every comparison.
    const std::string maskPgmPath = diagArtifactPath("rt-shadow-mask.pgm");
    FILE* f = std::fopen(maskPgmPath.c_str(), "wb");
    if (f) {
        std::fprintf(f, "P5\n%u %u\n255\n", w, h);
        std::fwrite(pgm.data(), 1, pgm.size(), f);
        std::fclose(f);
        summary += " | wrote rt-shadow-mask.pgm";
    }
    {
        std::string safe;
        const char* t = (label && *label) ? label : (tag ? tag : "mask");
        for (const char* c = t; *c; ++c) {
            const char ch = *c;
            safe += (std::isalnum((unsigned char)ch) || ch == '-' || ch == '_' || ch == '.')
                ? ch : '-';
        }
        if (safe.empty()) safe = "mask";
        const std::string leaf = "rt-shadow-mask-" + safe + ".pgm";
        const std::string path = diagArtifactPath(leaf.c_str());
        FILE* lf = std::fopen(path.c_str(), "wb");
        if (lf) {
            std::fprintf(lf, "P5\n%u %u\n255\n", w, h);
            std::fwrite(pgm.data(), 1, pgm.size(), lf);
            std::fclose(lf);
            summary += " + " + path.substr(path.find_last_of("\\/") + 1);
        }
    }
    return true;
}

// ---------------------------------------------------------------------------
// RTGI radiance pass (rt_lighting=1)
//
// See dx12_rt_scene.h for the contract.  Deliberately a SEPARATE pipeline,
// root signature, descriptor heap and SBT from the shipped sun-cone mask:
// rt_lighting=0 must keep the exact legacy command stream, and a radiance
// compile/bind failure must only disable the radiance mode, never the mask.
// ---------------------------------------------------------------------------
namespace {

struct RadiancePipeline {
    bool ready = false;
    bool failed = false;
    std::string failReason;
    ComPtr<ID3D12RootSignature> rootSig;
    ComPtr<ID3D12StateObject> stateObject;
    ComPtr<ID3D12StateObjectProperties> props;
    // Per TLAS slot: t0 depth / t1 TLAS / u0 radiance / u1 reference /
    // t2 light data / t3 light grid.  Rotated with the TLAS slot so an
    // in-flight frame's descriptors are not overwritten.
    ComPtr<ID3D12DescriptorHeap> heap;
    ComPtr<ID3D12Resource> sbt;   // 3 records, UPLOAD
    D3D12_GPU_VIRTUAL_ADDRESS sbtAddr = 0;
    bool shaderAuthored = false;
    std::string shaderNote;
    std::vector<unsigned char> dxil;
};
RadiancePipeline gRadiance;

struct RadianceLightBuffers {
    ComPtr<ID3D12Resource> lights;      // UPLOAD: 2 float4 per light
    void* lightsMapped = nullptr;
    ComPtr<ID3D12Resource> grid;        // UPLOAD: per-cell counts + candidate indices
    void* gridMapped = nullptr;
};
RadianceLightBuffers gLightBuf[kTlasSlotCount];

constexpr int kRadianceDescriptorsPerSlot = 6;   // t0,t1,u0,u1,t2,t3
constexpr int kLightDataFloats = kRtxMaxLights * 2 * 4;      // 2048 floats = 8 KiB
constexpr int kLightDataBytes = kLightDataFloats * 4;
constexpr int kRadGridCells = kRtxGridCells * kRtxGridCells * kRtxGridCells;
constexpr UINT kRadGridIndexBase = (UINT)kRadGridCells;
constexpr UINT kRadGridUints = (UINT)kRadGridCells
    + (UINT)kRadGridCells * (UINT)kRtxCellCap;
constexpr int kRadGridBytes = (int)(kRadGridUints * 4u);

int gLightingMode = 0;
long long gRadianceDispatchCount = 0;
long long gRadianceSkips = 0;
bool gRadianceLoggedFirst = false;

void logRadianceSkip(const std::string& err)
{
    const long long n = ++gRadianceSkips;
    if (n == 1 || (n % 600) == 0) {
        diagLogLine("[rt-lighting] dispatch skipped #%lld: %s", n, err.c_str());
    }
}

// Compile native/shaders/rt_lighting.hlsl (embedded in rt_lighting_hlsl.h) with
// DXC into lib_6_3.  No embedded-DXIL fallback exists for this shader: if the
// compile fails the radiance mode simply stays off and the legacy mask keeps
// rendering (logged once, with the full DXC error).
bool compileRadianceLibrary(const SunConeSettings& cfg, std::vector<unsigned char>& outDxil,
    std::string& err, std::string& note)
{
    if (!ensureDxc()) {
        err = "dxcompiler.dll 未找到（搜索:" + gDxcSearchLog + " ）";
        return false;
    }
    diagLogLine("[rt-lighting] compile: dxc resolved (%s)", gDxcVersion.c_str());
    ComPtr<IDxcUtils> utils;
    ComPtr<IDxcCompiler3> compiler;
    HRESULT hr = gDxcCreateInstance(CLSID_DxcUtils, IID_PPV_ARGS(&utils));
    if (FAILED(hr) || !utils) {
        err = "DxcCreateInstance(Utils) hr=0x" + hrText(hr);
        return false;
    }
    diagLogLine("[rt-lighting] compile: utils instance ok");
    hr = gDxcCreateInstance(CLSID_DxcCompiler, IID_PPV_ARGS(&compiler));
    if (FAILED(hr) || !compiler) {
        err = "DxcCreateInstance(Compiler) hr=0x" + hrText(hr);
        return false;
    }
    diagLogLine("[rt-lighting] compile: compiler instance ok");

    wchar_t defineSamples[64] = {};
    swprintf_s(defineSamples, L"-DRT_SUN_CONE_SAMPLES=%d", cfg.samples);
    wchar_t defineAngle[64] = {};
    swprintf_s(defineAngle, L"-DRT_SUN_ANGLE_DEG=%.4f", cfg.angleDeg);
    wchar_t defineLights[64] = {};
    swprintf_s(defineLights, L"-DRT_LIGHT_MAX=%d", 8);
    wchar_t defineSkyEps[64] = {};
    swprintf_s(defineSkyEps, L"-DRT_SKY_DEPTH_EPS=%.6f", 3e-4);
    diagLogLine("[rt-lighting] compile: defines ready (samples=%d angle=%.4f)",
        cfg.samples, (double)cfg.angleDeg);

    LPCWSTR args[] = {
        L"-T", L"lib_6_3",
        L"-O3",
        L"-HV", L"2018",
        defineSamples,
        defineAngle,
        defineLights,
        defineSkyEps,
    };

    DxcBuffer source{};
    source.Ptr = kRtLightingHlsl;
    source.Size = std::strlen(kRtLightingHlsl);
    source.Encoding = DXC_CP_UTF8;
    diagLogLine("[rt-lighting] compile: calling Compile (%u B)", (unsigned)source.Size);

    ComPtr<IDxcResult> result;
    hr = compiler->Compile(&source, args, (UINT32)(sizeof(args) / sizeof(args[0])),
        nullptr, IID_PPV_ARGS(&result));
    HRESULT status = E_FAIL;
    if (result) {
        result->GetStatus(&status);
    }
    ComPtr<IDxcBlob> errors;
    if (result) {
        result->GetOutput(DXC_OUT_ERRORS, IID_PPV_ARGS(&errors), nullptr);
    }
    const std::string text = blobToUtf8(errors.Get());
    if (FAILED(hr) || !result || FAILED(status)) {
        err = "DXC hr=0x" + hrText(FAILED(hr) ? hr : status);
        if (!text.empty()) {
            err += ": " + text.substr(0, 900);
        }
        return false;
    }
    ComPtr<IDxcBlob> dxil;
    hr = result->GetOutput(DXC_OUT_OBJECT, IID_PPV_ARGS(&dxil), nullptr);
    if (FAILED(hr) || !dxil || dxil->GetBufferSize() < 4) {
        err = "DXC output missing (hr=0x" + hrText(hr) + ")";
        return false;
    }
    const auto* bytes = static_cast<const unsigned char*>(dxil->GetBufferPointer());
    if (!(bytes[0] == 'D' && bytes[1] == 'X' && bytes[2] == 'B' && bytes[3] == 'C')) {
        err = "DXC output is not a DXIL container";
        return false;
    }
    outDxil.assign(bytes, bytes + dxil->GetBufferSize());
    note = gDxcVersion.empty() ? std::string("dxc") : ("dxc " + gDxcVersion);
    return true;
}

bool initRadiancePipeline(std::string& err)
{
    DeviceContext* dev = nullptr;
    if (!rtAvailable(dev)) {
        err = "DXR 不可用（无 ID3D12Device5）";
        return false;
    }
    // Step logs: the very first live dispatch of this pass hung once without a
    // single log line, so each init phase is now visible in dll-diag.log.
    diagLogLine("[rt-lighting] init: start (device5=%p)", (void*)dev->device5.Get());

    // Root signature: b0 CBV + t0 depth + t1 TLAS + u0..u1 UAVs + t2..t3 SRVs.
    D3D12_DESCRIPTOR_RANGE rangeDepth{};
    rangeDepth.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeDepth.NumDescriptors = 1;
    rangeDepth.BaseShaderRegister = 0;
    rangeDepth.OffsetInDescriptorsFromTableStart = 0;

    D3D12_DESCRIPTOR_RANGE rangeTlas{};
    rangeTlas.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeTlas.NumDescriptors = 1;
    rangeTlas.BaseShaderRegister = 1;
    rangeTlas.OffsetInDescriptorsFromTableStart = 0;

    D3D12_DESCRIPTOR_RANGE rangeUav{};
    rangeUav.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
    rangeUav.NumDescriptors = 2;   // u0 radiance, u1 reference
    rangeUav.BaseShaderRegister = 0;
    rangeUav.OffsetInDescriptorsFromTableStart = 0;

    D3D12_DESCRIPTOR_RANGE rangeLights{};
    rangeLights.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeLights.NumDescriptors = 2;   // t2 light data, t3 light grid
    rangeLights.BaseShaderRegister = 2;
    rangeLights.OffsetInDescriptorsFromTableStart = 0;

    D3D12_ROOT_PARAMETER params[5]{};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[0].Descriptor.ShaderRegister = 0;
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[1].DescriptorTable.NumDescriptorRanges = 1;
    params[1].DescriptorTable.pDescriptorRanges = &rangeDepth;
    params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[2].DescriptorTable.NumDescriptorRanges = 1;
    params[2].DescriptorTable.pDescriptorRanges = &rangeTlas;
    params[2].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    params[3].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[3].DescriptorTable.NumDescriptorRanges = 1;
    params[3].DescriptorTable.pDescriptorRanges = &rangeUav;
    params[3].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    params[4].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[4].DescriptorTable.NumDescriptorRanges = 1;
    params[4].DescriptorTable.pDescriptorRanges = &rangeLights;
    params[4].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    D3D12_ROOT_SIGNATURE_DESC rsDesc{};
    rsDesc.NumParameters = 5;
    rsDesc.pParameters = params;
    rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

    ComPtr<ID3DBlob> blob;
    ComPtr<ID3DBlob> errBlob;
    HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &blob, &errBlob);
    if (FAILED(hr)) {
        err = "RTGI D3D12SerializeRootSignature hr=0x" + hrText(hr);
        if (errBlob) {
            err += " ";
            err.append(static_cast<const char*>(errBlob->GetBufferPointer()),
                errBlob->GetBufferSize());
        }
        return false;
    }
    hr = dev->device->CreateRootSignature(0, blob->GetBufferPointer(),
        blob->GetBufferSize(), IID_PPV_ARGS(&gRadiance.rootSig));
    if (FAILED(hr)) {
        err = "RTGI CreateRootSignature hr=0x" + hrText(hr);
        return false;
    }
    diagLogLine("[rt-lighting] init: root signature ok");

    std::vector<unsigned char> authored;
    std::string compileErr;
    std::string compileNote;
    diagLogLine("[rt-lighting] init: compiling HLSL (%u B, spp=%d angle=%.2fdeg)",
        (unsigned)std::strlen(kRtLightingHlsl), gSunConeWanted.samples,
        gSunConeWanted.angleDeg);
    if (!compileRadianceLibrary(gSunConeWanted, authored, compileErr, compileNote)) {
        err = "RTGI DXC compile failed: " + compileErr;
        return false;
    }
    gRadiance.shaderAuthored = true;
    gRadiance.shaderNote = compileNote;
    gRadiance.dxil = authored;
    diagLogLine("[rt-lighting] radiance shader: authored HLSL compiled by DXC (%s) "
        "spp=%d sunAngle=%.2fdeg lightMax=%d hlsl=%uB sha256=%.16s dxil=%uB",
        compileNote.c_str(), gSunConeWanted.samples, gSunConeWanted.angleDeg, 8,
        (unsigned)std::strlen(kRtLightingHlsl), kRtLightingHlslSha256,
        (unsigned)authored.size());

    D3D12_DXIL_LIBRARY_DESC libDesc{};
    libDesc.DXILLibrary.pShaderBytecode = gRadiance.dxil.data();
    libDesc.DXILLibrary.BytecodeLength = (SIZE_T)gRadiance.dxil.size();

    D3D12_EXPORT_DESC exports[3]{};
    exports[0].Name = L"RadianceRayGen";
    exports[1].Name = L"ClosestHit";
    exports[2].Name = L"Miss";
    libDesc.NumExports = 3;
    libDesc.pExports = exports;

    D3D12_HIT_GROUP_DESC hitGroup{};
    hitGroup.HitGroupExport = L"HitGroup";
    hitGroup.Type = D3D12_HIT_GROUP_TYPE_TRIANGLES;
    hitGroup.ClosestHitShaderImport = L"ClosestHit";

    D3D12_RAYTRACING_SHADER_CONFIG shaderCfg{};
    shaderCfg.MaxPayloadSizeInBytes = sizeof(float);
    shaderCfg.MaxAttributeSizeInBytes = sizeof(float) * 2;

    D3D12_RAYTRACING_PIPELINE_CONFIG pipelineCfg{};
    pipelineCfg.MaxTraceRecursionDepth = 1;

    D3D12_GLOBAL_ROOT_SIGNATURE globalRoot{};
    globalRoot.pGlobalRootSignature = gRadiance.rootSig.Get();

    LPCWSTR assocExports[] = { L"RadianceRayGen", L"ClosestHit", L"Miss", L"HitGroup" };
    D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION assoc{};
    assoc.NumExports = 4;
    assoc.pExports = assocExports;

    D3D12_STATE_SUBOBJECT subobjects[6]{};
    subobjects[0].Type = D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY;
    subobjects[0].pDesc = &libDesc;
    subobjects[1].Type = D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP;
    subobjects[1].pDesc = &hitGroup;
    subobjects[2].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG;
    subobjects[2].pDesc = &shaderCfg;
    subobjects[3].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG;
    subobjects[3].pDesc = &pipelineCfg;
    subobjects[4].Type = D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE;
    subobjects[4].pDesc = &globalRoot;
    subobjects[5].Type = D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION;
    subobjects[5].pDesc = &assoc;
    assoc.pSubobjectToAssociate = &subobjects[2];

    D3D12_STATE_OBJECT_DESC soDesc{};
    soDesc.Type = D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE;
    soDesc.NumSubobjects = 6;
    soDesc.pSubobjects = subobjects;

    hr = dev->device5->CreateStateObject(&soDesc, IID_PPV_ARGS(&gRadiance.stateObject));
    if (FAILED(hr)) {
        err = "RTGI CreateStateObject hr=0x" + hrText(hr);
        return false;
    }
    hr = gRadiance.stateObject.As(&gRadiance.props);
    if (FAILED(hr)) {
        err = "RTGI QueryInterface(ID3D12StateObjectProperties) hr=0x" + hrText(hr);
        return false;
    }

    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    hd.NumDescriptors = (UINT)(kRadianceDescriptorsPerSlot * kTlasSlotCount);
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    hr = dev->device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gRadiance.heap));
    if (FAILED(hr)) {
        err = "RTGI CreateDescriptorHeap hr=0x" + hrText(hr);
        return false;
    }

    const UINT record = kSbtRecordStride;
    const UINT64 sbtSize = (UINT64)record * 3;
    if (!createRtBuffer(dev->device.Get(), sbtSize, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            &gRadiance.sbt, err, "RTGI sbt")) {
        return false;
    }
    void* mapped = nullptr;
    if (FAILED(gRadiance.sbt->Map(0, nullptr, &mapped))) {
        err = "RTGI sbt Map 失败";
        return false;
    }
    const void* rg = gRadiance.props->GetShaderIdentifier(L"RadianceRayGen");
    const void* ms = gRadiance.props->GetShaderIdentifier(L"Miss");
    const void* hg = gRadiance.props->GetShaderIdentifier(L"HitGroup");
    if (!rg || !ms || !hg) {
        gRadiance.sbt->Unmap(0, nullptr);
        err = "RTGI GetShaderIdentifier 返回空";
        return false;
    }
    unsigned char* p = static_cast<unsigned char*>(mapped);
    std::memset(p, 0, (size_t)sbtSize);
    memcpy(p, rg, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    memcpy(p + record, ms, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    memcpy(p + record * 2, hg, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    gRadiance.sbt->Unmap(0, nullptr);
    gRadiance.sbtAddr = gRadiance.sbt->GetGPUVirtualAddress();

    gRadiance.ready = true;
    diagLogLine("[rt-lighting] radiance RTPSO ready: shader=authored-hlsl "
        "spp=%d sunAngle=%.2fdeg DXIL=%uB payload=%uB rootSig=b0/t0/t1/u0,u1/t2,t3 "
        "note=%s", gSunConeWanted.samples, gSunConeWanted.angleDeg,
        (unsigned)gRadiance.dxil.size(), (unsigned)sizeof(float),
        gRadiance.shaderNote.c_str());
    return true;
}

// Lazy: only the first radiance dispatch pays the DXC compile + allocation.
bool ensureRadiancePipeline(std::string& err)
{
    if (gRadiance.failed) {
        err = gRadiance.failReason;
        return false;
    }
    if (gRadiance.ready) {
        return true;
    }
    std::string e;
    if (!initRadiancePipeline(e)) {
        gRadiance.failed = true;
        gRadiance.failReason = e;
        diagLogLine("[rt-lighting] radiance pipeline FAILED (rt_lighting falls back to "
            "the legacy sun-cone mask): %s", e.c_str());
        err = e;
        return false;
    }
    return true;
}

bool ensureRadianceLightBuffers(int slot, std::string& err)
{
    DeviceContext& dev = deviceContextForJni();
    RadianceLightBuffers& b = gLightBuf[slot];
    if (!b.lights) {
        if (!createRtBuffer(dev.device.Get(), (UINT64)kLightDataBytes,
                D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_FLAG_NONE, &b.lights, err, "rt-lighting lights")) {
            return false;
        }
        if (FAILED(b.lights->Map(0, nullptr, &b.lightsMapped))) {
            err = "rt-lighting lights Map failed";
            return false;
        }
        std::memset(b.lightsMapped, 0, (size_t)kLightDataBytes);
    }
    if (!b.grid) {
        if (!createRtBuffer(dev.device.Get(), (UINT64)kRadGridBytes,
                D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ,
                D3D12_RESOURCE_FLAG_NONE, &b.grid, err, "rt-lighting grid")) {
            return false;
        }
        if (FAILED(b.grid->Map(0, nullptr, &b.gridMapped))) {
            err = "rt-lighting grid Map failed";
            return false;
        }
        std::memset(b.gridMapped, 0, (size_t)kRadGridBytes);
    }
    return true;
}

void uploadRadianceLights(int slot, int count)
{
    RadianceLightBuffers& b = gLightBuf[slot];
    if (!b.lightsMapped || !b.gridMapped) {
        return;
    }
    // Packed -> 2 float4 per light: (pos.xyz, range), (rgb, intensity).
    float* lw = static_cast<float*>(b.lightsMapped);
    for (int li = 0; li < count; ++li) {
        const float* d = gRtxLightData + li * kRtxFloatsPerLight;
        float* o = lw + li * 8;
        o[0] = d[0]; o[1] = d[1]; o[2] = d[2]; o[3] = d[7] > 0.0f ? d[7] : 8.0f;
        o[4] = d[3]; o[5] = d[4]; o[6] = d[5]; o[7] = d[6];
    }
    // [0,4096) per-cell count; then 24 candidate light indices per cell.
    UINT* gw = static_cast<UINT*>(b.gridMapped);
    for (int ci = 0; ci < (int)kRadGridCells; ++ci) {
        const int n = std::min(gRtxCellCount[ci], kRtxCellCap);
        gw[ci] = (UINT)std::max(0, n);
        for (int i = 0; i < n; ++i) {
            gw[kRadGridIndexBase + (UINT)ci * (UINT)kRtxCellCap + (UINT)i] =
                (UINT)std::max(0, gRtxCellLights[ci * kRtxCellCap + i]);
        }
    }
}

void createBufferSrv(ID3D12Device* device, ID3D12Resource* res, UINT numElements,
    UINT stride, D3D12_CPU_DESCRIPTOR_HANDLE dst)
{
    D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
    srv.Format = DXGI_FORMAT_UNKNOWN;
    srv.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    srv.Buffer.FirstElement = 0;
    srv.Buffer.NumElements = numElements;
    srv.Buffer.StructureByteStride = stride;
    srv.Buffer.Flags = D3D12_BUFFER_SRV_FLAG_NONE;
    device->CreateShaderResourceView(res, &srv, dst);
}

}  // namespace

void rtSetLightingMode(int mode)
{
    const int m = (mode == 1) ? 1 : 0;
    if (m == gLightingMode) {
        return;
    }
    gLightingMode = m;
    diagLogLine("[dx12-lighting] mode=%d (%s)", m,
        m == 0 ? "legacy sun-cone visibility mask (shipped default)"
               : "RTGI radiance pass active - sun cone + sky dome + grid block lights");
}

int rtGetLightingMode()
{
    return gLightingMode;
}

bool rtDispatchRadiance(CommandContext* ctx, Dx12Object* depthView, Dx12Object* radianceTex,
    Dx12Object* referenceTex, Dx12Object* uniformBuffer, long long uniformOffset,
    int width, int height, float cameraX, float cameraY, float cameraZ, std::string& err)
{
    if (gLightingMode != 1) {
        err = "rt_lighting=0 (legacy mask mode)";
        logRadianceSkip(err);
        return false;
    }
    std::string e;
    if (!ensureRadiancePipeline(e)) {
        err = e;
        logRadianceSkip("radiance RTPSO not ready");
        return false;
    }
    if (!gRadianceLoggedFirst) {
        diagLogLine("[rt-lighting] dispatch: pipeline ready, preparing light buffers");
    }
    if (!ctx || !ctx->commandList || !depthView || !radianceTex || !referenceTex
        || !uniformBuffer) {
        err = "radiance dispatch 参数不完整";
        logRadianceSkip(err);
        return false;
    }
    if (gTlasActive < 0) {
        err = "RT: TLAS 尚未构建";
        logRadianceSkip("no TLAS yet (no chunk geometry or BLAS still building)");
        return false;
    }
    if (!depthView->sourceTexture || !radianceTex->resource || !referenceTex->resource) {
        err = "radiance dispatch: view without a backing texture";
        logRadianceSkip(err);
        return false;
    }
    if (radianceTex->kind != Dx12Object::Kind::Texture
        || referenceTex->kind != Dx12Object::Kind::Texture) {
        err = "radiance dispatch: outputs are not textures";
        logRadianceSkip(err);
        return false;
    }

    DeviceContext& dev = deviceContextForJni();
    ComPtr<ID3D12GraphicsCommandList4> list4;
    if (FAILED(ctx->commandList->QueryInterface(IID_PPV_ARGS(&list4)))) {
        err = "radiance: command list lacks GraphicsCommandList4";
        logRadianceSkip(err);
        return false;
    }

    const int slot = gTlasActive;
    if (!ensureRadianceLightBuffers(slot, e)) {
        err = e;
        logRadianceSkip(err);
        return false;
    }
    // The grid is camera-centred: rebuild it from the live light list with the
    // same origin the shader will use to look up cells.
    const int gridStored = rtxLightsBuildGrid(cameraX, cameraY, cameraZ);
    const int lightCount = gRtxLightsNativeEnabled
        ? std::min(gRtxLightCount, kRtxMaxLights) : 0;
    uploadRadianceLights(slot, lightCount);

    const UINT inc = dev.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = gRadiance.heap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)inc * kRadianceDescriptorsPerSlot * (SIZE_T)slot;
    D3D12_CPU_DESCRIPTOR_HANDLE hDepth{ cpu.ptr };
    D3D12_CPU_DESCRIPTOR_HANDLE hTlas{ cpu.ptr + inc };
    D3D12_CPU_DESCRIPTOR_HANDLE hRadUav{ cpu.ptr + (SIZE_T)inc * 2 };
    D3D12_CPU_DESCRIPTOR_HANDLE hRefUav{ cpu.ptr + (SIZE_T)inc * 3 };
    D3D12_CPU_DESCRIPTOR_HANDLE hLights{ cpu.ptr + (SIZE_T)inc * 4 };
    D3D12_CPU_DESCRIPTOR_HANDLE hGrid{ cpu.ptr + (SIZE_T)inc * 5 };

    dev.device->CopyDescriptorsSimple(1, hDepth, depthView->cpuHandle,
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);

    D3D12_SHADER_RESOURCE_VIEW_DESC tlasSrv{};
    tlasSrv.ViewDimension = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE;
    tlasSrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    tlasSrv.RaytracingAccelerationStructure.Location =
        gTlas[slot].tlas->GetGPUVirtualAddress();
    dev.device->CreateShaderResourceView(nullptr, &tlasSrv, hTlas);

    D3D12_UNORDERED_ACCESS_VIEW_DESC uav{};
    uav.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    uav.Texture2D.MipSlice = 0;
    uav.Texture2D.PlaneSlice = 0;
    uav.Format = radianceTex->dxgiFormat;
    dev.device->CreateUnorderedAccessView(radianceTex->resource.Get(), nullptr, &uav, hRadUav);
    uav.Format = referenceTex->dxgiFormat;
    dev.device->CreateUnorderedAccessView(referenceTex->resource.Get(), nullptr, &uav, hRefUav);

    createBufferSrv(dev.device.Get(), gLightBuf[slot].lights.Get(),
        (UINT)(kRtxMaxLights * 2), 16, hLights);
    createBufferSrv(dev.device.Get(), gLightBuf[slot].grid.Get(), kRadGridUints, 4, hGrid);

    transitionTextureTo(ctx, depthView->sourceTexture,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTextureTo(ctx, radianceTex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    transitionTextureTo(ctx, referenceTex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    ID3D12DescriptorHeap* heaps[] = { gRadiance.heap.Get() };
    list4->SetDescriptorHeaps(1, heaps);
    list4->SetComputeRootSignature(gRadiance.rootSig.Get());
    list4->SetComputeRootConstantBufferView(0,
        uniformBuffer->resource->GetGPUVirtualAddress() + (UINT64)uniformOffset);

    D3D12_GPU_DESCRIPTOR_HANDLE gpu = gRadiance.heap->GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (UINT64)inc * kRadianceDescriptorsPerSlot * (UINT64)slot;
    D3D12_GPU_DESCRIPTOR_HANDLE gpuDepth{ gpu.ptr };
    D3D12_GPU_DESCRIPTOR_HANDLE gpuTlas{ gpu.ptr + inc };
    D3D12_GPU_DESCRIPTOR_HANDLE gpuUav{ gpu.ptr + (SIZE_T)inc * 2 };
    D3D12_GPU_DESCRIPTOR_HANDLE gpuLights{ gpu.ptr + (SIZE_T)inc * 4 };
    list4->SetComputeRootDescriptorTable(1, gpuDepth);
    list4->SetComputeRootDescriptorTable(2, gpuTlas);
    list4->SetComputeRootDescriptorTable(3, gpuUav);
    list4->SetComputeRootDescriptorTable(4, gpuLights);

    list4->SetPipelineState1(gRadiance.stateObject.Get());

    const UINT record = kSbtRecordStride;
    D3D12_DISPATCH_RAYS_DESC dispatch{};
    dispatch.RayGenerationShaderRecord.StartAddress = gRadiance.sbtAddr;
    dispatch.RayGenerationShaderRecord.SizeInBytes = record;
    dispatch.MissShaderTable.StartAddress = gRadiance.sbtAddr + record;
    dispatch.MissShaderTable.SizeInBytes = record;
    dispatch.MissShaderTable.StrideInBytes = record;
    dispatch.HitGroupTable.StartAddress = gRadiance.sbtAddr + record * 2;
    dispatch.HitGroupTable.SizeInBytes = record;
    dispatch.HitGroupTable.StrideInBytes = record;
    dispatch.Width = (UINT)std::max(width, 1);
    dispatch.Height = (UINT)std::max(height, 1);
    dispatch.Depth = 1;
    if (!gRadianceLoggedFirst) {
        diagLogLine("[rt-lighting] dispatch: recording DispatchRays %dx%d (sbt=%llx)",
            width, height, (unsigned long long)gRadiance.sbtAddr);
    }
    list4->DispatchRays(&dispatch);
    if (!gRadianceLoggedFirst) {
        diagLogLine("[rt-lighting] dispatch: DispatchRays returned");
    }

    transitionTextureTo(ctx, radianceTex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    transitionTextureTo(ctx, referenceTex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);

    const long long n = ++gRadianceDispatchCount;
    if (!gRadianceLoggedFirst) {
        gRadianceLoggedFirst = true;
        diagLogLine("[rt-lighting] radiance pass first dispatch: %dx%d tlasSlot=%d "
            "lights=%d gridStored=%d cellCap=%d shader=authored spp=%d sunAngle=%.2fdeg",
            width, height, slot, lightCount, gridStored,
            kRtxCellCap, gSunConeWanted.samples, gSunConeWanted.angleDeg);
    } else if ((n % 600) == 0) {
        diagLogLine("[rt-lighting] radiance ok #%lld: %dx%d tlasSlot=%d lights=%d "
            "sunAngle=%.2fdeg", n, width, height, slot, lightCount,
            gSunConeWanted.angleDeg);
    }
    return true;
}

// One-shot 5-band readback (rows at 10/30/50/70/90% of the frame).  Cheap
// compared with the mask's full-frame readback, still spatially informative.
bool rtRadianceStats(Dx12Object* tex, const char* tag, const char* label,
    std::string& summary)
{
    (void)label;
    DeviceContext& d = deviceContextForJni();
    if (!d.device || !d.queue || !tex || tex->kind != Dx12Object::Kind::Texture
        || !tex->resource) {
        summary = "invalid texture handle";
        return false;
    }
    ID3D12Resource* r = tex->resource.Get();
    const D3D12_RESOURCE_DESC td = r->GetDesc();
    const UINT w = (UINT)td.Width, h = td.Height;
    if (w == 0 || h == 0 || w > 8192 || h > 8192) {
        summary = "bad dimensions";
        return false;
    }
    if (td.Format != DXGI_FORMAT_R16G16B16A16_FLOAT) {
        summary = "unexpected radiance format (want RGBA16_FLOAT)";
        return false;
    }
    std::string err;
    if (!deviceWaitIdle(err)) {
        summary = "deviceWaitIdle failed: " + err;
        return false;
    }
    const UINT bands = 5;
    const UINT bpp = 8;   // RGBA16F
    const UINT64 rowBytes = (UINT64)w * bpp;
    const UINT64 pitch = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
        & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
    const UINT64 total = pitch * bands;

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = total;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ComPtr<ID3D12Resource> staging;
    if (FAILED(d.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
            D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&staging)))) {
        summary = "radiance staging create failed";
        return false;
    }
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> cl;
    if (FAILED(d.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&alloc)))
        || FAILED(d.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(),
            nullptr, IID_PPV_ARGS(&cl)))) {
        summary = "radiance command list create failed";
        return false;
    }
    D3D12_RESOURCE_BARRIER barrier{};
    barrier.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    barrier.Transition.pResource = r;
    barrier.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    barrier.Transition.StateBefore = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    barrier.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    cl->ResourceBarrier(1, &barrier);

    UINT rows[bands] = {};
    for (UINT i = 0; i < bands; ++i) {
        rows[i] = (UINT)std::min<UINT>(h - 1, (UINT)((UINT64)h * (2 * i + 1) / 10));
        D3D12_TEXTURE_COPY_LOCATION src{};
        src.pResource = r;
        src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        src.SubresourceIndex = 0;
        D3D12_TEXTURE_COPY_LOCATION dst{};
        dst.pResource = staging.Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Offset = (UINT64)i * pitch;
        dst.PlacedFootprint.Footprint.Format = td.Format;
        dst.PlacedFootprint.Footprint.Width = w;
        dst.PlacedFootprint.Footprint.Height = 1;
        dst.PlacedFootprint.Footprint.Depth = 1;
        dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch;
        D3D12_BOX box{};
        box.left = 0;
        box.top = rows[i];
        box.front = 0;
        box.right = w;
        box.bottom = rows[i] + 1;
        box.back = 1;
        cl->CopyTextureRegion(&dst, 0, 0, 0, &src, &box);
    }
    barrier.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
    barrier.Transition.StateAfter = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    cl->ResourceBarrier(1, &barrier);
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    d.queue->ExecuteCommandLists(1, lists);
    const UINT64 fv = ++d.queueFenceValue;
    if (FAILED(d.queue->Signal(d.queueFence.Get(), fv))
        || !waitForQueueFenceValue(fv, 10'000'000'000ULL, err)) {
        summary = "radiance readback fence failed: " + err;
        return false;
    }
    void* ptr = nullptr;
    if (FAILED(staging->Map(0, nullptr, &ptr))) {
        summary = "radiance Map failed";
        return false;
    }
    const uint8_t* base = (const uint8_t*)ptr;

    double lum[bands] = {};
    double rSum[bands] = {}, gSum[bands] = {}, bSum[bands] = {};
    double maxLum = 0.0;
    double litFrac[bands] = {};
    for (UINT i = 0; i < bands; ++i) {
        const uint16_t* row = (const uint16_t*)(base + (UINT64)i * pitch);
        double sL = 0.0, sR = 0.0, sG = 0.0, sB = 0.0;
        size_t lit = 0;
        for (UINT x = 0; x < w; ++x) {
            const float rr = halfToFloat(row[x * 4 + 0]);
            const float gg = halfToFloat(row[x * 4 + 1]);
            const float bb = halfToFloat(row[x * 4 + 2]);
            const double l = std::max(0.0, 0.2126 * (double)rr + 0.7152 * (double)gg
                + 0.0722 * (double)bb);
            sL += l;
            sR += (double)rr;
            sG += (double)gg;
            sB += (double)bb;
            maxLum = std::max(maxLum, l);
            if (l > 0.01) ++lit;
        }
        lum[i] = sL / (double)w;
        rSum[i] = sR / (double)w;
        gSum[i] = sG / (double)w;
        bSum[i] = sB / (double)w;
        litFrac[i] = 100.0 * (double)lit / (double)w;
    }
    staging->Unmap(0, nullptr);

    char buf[1024];
    char bandsTxt[640] = {};
    size_t at = 0;
    for (UINT i = 0; i < bands; ++i) {
        const int wrote = std::snprintf(bandsTxt + at, sizeof(bandsTxt) - at,
            "%sy%u:%.3f/%.3f/%.3f/%.3f lit%.0f%%", i ? " " : "",
            rows[i], lum[i], rSum[i], gSum[i], bSum[i], litFrac[i]);
        if (wrote <= 0) break;
        at += (size_t)wrote;
        if (at >= sizeof(bandsTxt)) { at = sizeof(bandsTxt) - 1; break; }
    }
    std::snprintf(buf, sizeof(buf),
        "%s %ux%u 5-band luminance/rgb/lit (rows sampled down the frame) | %s | "
        "maxLum=%.3f -> %s",
        tag ? tag : "rt-lighting", w, h, bandsTxt, maxLum,
        maxLum > 0.01 ? "radiance present" : "ALL ZERO (pass did not run or targets unbound)");
    summary = buf;
    return true;
}

// ---------------------------------------------------------------------------
// RT water reflections (rtx_reflections=1)
//
// A third, independent RTPSO: one reflection ray per WATER pixel, against the
// same chunk TLAS. The water surface comes from the frontend's R32_FLOAT water
// mask (water does not write depth); the hit is shaded by sampling the already
// rendered world-colour copy at the hit's projected screen position. Output is
// RGBA16F (rgb = reflected display colour, a = Fresnel weight) for the composite
// phase that will blend it; this phase only dispatches + measures.
//
// Same isolation rules as the radiance pass: separate root signature, state
// object, heap and SBT, lazily created on the first dispatch, so the shipped
// path (rtx_reflections=0) is byte-identical and a failure only disables this
// pass.
// ---------------------------------------------------------------------------
namespace {

struct ReflectionPipeline {
    bool ready = false;
    bool failed = false;
    std::string failReason;
    ComPtr<ID3D12RootSignature> rootSig;
    ComPtr<ID3D12StateObject> stateObject;
    ComPtr<ID3D12StateObjectProperties> props;
    // Per TLAS slot: t0 depth / t1 TLAS / t2 water mask / t3 scene colour / u0 out.
    ComPtr<ID3D12DescriptorHeap> heap;
    ComPtr<ID3D12Resource> sbt;
    D3D12_GPU_VIRTUAL_ADDRESS sbtAddr = 0;
    std::string shaderNote;
    std::vector<unsigned char> dxil;
};
ReflectionPipeline gReflPipeline;
constexpr int kReflDescriptorsPerSlot = 5;
long long gReflectionDispatchCount = 0;
long long gReflectionSkips = 0;
bool gReflectionLoggedFirst = false;

void logReflectionSkip(const std::string& err)
{
    const long long n = ++gReflectionSkips;
    if (n == 1 || (n % 600) == 0) {
        diagLogLine("[rt-reflection] dispatch skipped #%lld: %s", n, err.c_str());
    }
}

bool compileReflectionLibrary(std::vector<unsigned char>& outDxil, std::string& err,
    std::string& note)
{
    if (!ensureDxc()) {
        err = "dxcompiler.dll 未找到（搜索:" + gDxcSearchLog + " ）";
        return false;
    }
    ComPtr<IDxcUtils> utils;
    ComPtr<IDxcCompiler3> compiler;
    HRESULT hr = gDxcCreateInstance(CLSID_DxcUtils, IID_PPV_ARGS(&utils));
    if (FAILED(hr) || !utils) {
        err = "DxcCreateInstance(Utils) hr=0x" + hrText(hr);
        return false;
    }
    hr = gDxcCreateInstance(CLSID_DxcCompiler, IID_PPV_ARGS(&compiler));
    if (FAILED(hr) || !compiler) {
        err = "DxcCreateInstance(Compiler) hr=0x" + hrText(hr);
        return false;
    }
    LPCWSTR args[] = { L"-T", L"lib_6_3", L"-O3", L"-HV", L"2018" };
    DxcBuffer source{};
    source.Ptr = kRtReflectionsHlsl;
    source.Size = std::strlen(kRtReflectionsHlsl);
    source.Encoding = DXC_CP_UTF8;
    ComPtr<IDxcResult> result;
    hr = compiler->Compile(&source, args, (UINT32)(sizeof(args) / sizeof(args[0])),
        nullptr, IID_PPV_ARGS(&result));
    HRESULT status = E_FAIL;
    if (result) {
        result->GetStatus(&status);
    }
    ComPtr<IDxcBlob> errors;
    if (result) {
        result->GetOutput(DXC_OUT_ERRORS, IID_PPV_ARGS(&errors), nullptr);
    }
    const std::string text = blobToUtf8(errors.Get());
    if (FAILED(hr) || !result || FAILED(status)) {
        err = "DXC hr=0x" + hrText(FAILED(hr) ? hr : status);
        if (!text.empty()) {
            err += ": " + text.substr(0, 900);
        }
        return false;
    }
    ComPtr<IDxcBlob> dxil;
    hr = result->GetOutput(DXC_OUT_OBJECT, IID_PPV_ARGS(&dxil), nullptr);
    if (FAILED(hr) || !dxil || dxil->GetBufferSize() < 4) {
        err = "DXC output missing (hr=0x" + hrText(hr) + ")";
        return false;
    }
    const auto* bytes = static_cast<const unsigned char*>(dxil->GetBufferPointer());
    if (!(bytes[0] == 'D' && bytes[1] == 'X' && bytes[2] == 'B' && bytes[3] == 'C')) {
        err = "DXC output is not a DXIL container";
        return false;
    }
    outDxil.assign(bytes, bytes + dxil->GetBufferSize());
    note = gDxcVersion.empty() ? std::string("dxc") : ("dxc " + gDxcVersion);
    return true;
}

bool initReflectionPipeline(std::string& err)
{
    DeviceContext* dev = nullptr;
    if (!rtAvailable(dev)) {
        err = "DXR 不可用（无 ID3D12Device5）";
        return false;
    }

    D3D12_DESCRIPTOR_RANGE rangeDepth{};
    rangeDepth.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeDepth.NumDescriptors = 1;
    rangeDepth.BaseShaderRegister = 0;
    D3D12_DESCRIPTOR_RANGE rangeTlas{};
    rangeTlas.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeTlas.NumDescriptors = 1;
    rangeTlas.BaseShaderRegister = 1;
    D3D12_DESCRIPTOR_RANGE rangeInputs{};
    rangeInputs.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    rangeInputs.NumDescriptors = 2;   // t2 water mask, t3 scene colour
    rangeInputs.BaseShaderRegister = 2;
    D3D12_DESCRIPTOR_RANGE rangeUav{};
    rangeUav.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
    rangeUav.NumDescriptors = 1;
    rangeUav.BaseShaderRegister = 0;

    D3D12_ROOT_PARAMETER params[5]{};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[0].Descriptor.ShaderRegister = 0;
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    const D3D12_DESCRIPTOR_RANGE* tables[4] = { &rangeDepth, &rangeTlas, &rangeInputs,
        &rangeUav };
    for (int i = 0; i < 4; ++i) {
        params[1 + i].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[1 + i].DescriptorTable.NumDescriptorRanges = 1;
        params[1 + i].DescriptorTable.pDescriptorRanges = tables[i];
        params[1 + i].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
    }
    D3D12_ROOT_SIGNATURE_DESC rsDesc{};
    rsDesc.NumParameters = 5;
    rsDesc.pParameters = params;
    rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;
    ComPtr<ID3DBlob> blob;
    ComPtr<ID3DBlob> errBlob;
    HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &blob, &errBlob);
    if (FAILED(hr)) {
        err = "reflection D3D12SerializeRootSignature hr=0x" + hrText(hr);
        return false;
    }
    hr = dev->device->CreateRootSignature(0, blob->GetBufferPointer(),
        blob->GetBufferSize(), IID_PPV_ARGS(&gReflPipeline.rootSig));
    if (FAILED(hr)) {
        err = "reflection CreateRootSignature hr=0x" + hrText(hr);
        return false;
    }

    std::string compileErr;
    if (!compileReflectionLibrary(gReflPipeline.dxil, compileErr, gReflPipeline.shaderNote)) {
        err = "reflection DXC compile failed: " + compileErr;
        return false;
    }
    diagLogLine("[rt-reflection] shader: authored HLSL compiled by DXC (%s) hlsl=%uB "
        "sha256=%.16s dxil=%uB", gReflPipeline.shaderNote.c_str(),
        (unsigned)std::strlen(kRtReflectionsHlsl), kRtReflectionsHlslSha256,
        (unsigned)gReflPipeline.dxil.size());

    D3D12_DXIL_LIBRARY_DESC libDesc{};
    libDesc.DXILLibrary.pShaderBytecode = gReflPipeline.dxil.data();
    libDesc.DXILLibrary.BytecodeLength = (SIZE_T)gReflPipeline.dxil.size();
    D3D12_EXPORT_DESC exports[3]{};
    exports[0].Name = L"ReflectionRayGen";
    exports[1].Name = L"ClosestHit";
    exports[2].Name = L"Miss";
    libDesc.NumExports = 3;
    libDesc.pExports = exports;

    D3D12_HIT_GROUP_DESC hitGroup{};
    hitGroup.HitGroupExport = L"HitGroup";
    hitGroup.Type = D3D12_HIT_GROUP_TYPE_TRIANGLES;
    hitGroup.ClosestHitShaderImport = L"ClosestHit";

    D3D12_RAYTRACING_SHADER_CONFIG shaderCfg{};
    shaderCfg.MaxPayloadSizeInBytes = 8;   // {hit, t}
    shaderCfg.MaxAttributeSizeInBytes = 8;

    D3D12_RAYTRACING_PIPELINE_CONFIG pipelineCfg{};
    pipelineCfg.MaxTraceRecursionDepth = 1;

    D3D12_GLOBAL_ROOT_SIGNATURE globalRoot{};
    globalRoot.pGlobalRootSignature = gReflPipeline.rootSig.Get();

    LPCWSTR assocExports[] = { L"ReflectionRayGen", L"ClosestHit", L"Miss", L"HitGroup" };
    D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION assoc{};
    assoc.NumExports = 4;
    assoc.pExports = assocExports;

    D3D12_STATE_SUBOBJECT subobjects[6]{};
    subobjects[0].Type = D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY;
    subobjects[0].pDesc = &libDesc;
    subobjects[1].Type = D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP;
    subobjects[1].pDesc = &hitGroup;
    subobjects[2].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG;
    subobjects[2].pDesc = &shaderCfg;
    subobjects[3].Type = D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG;
    subobjects[3].pDesc = &pipelineCfg;
    subobjects[4].Type = D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE;
    subobjects[4].pDesc = &globalRoot;
    subobjects[5].Type = D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION;
    subobjects[5].pDesc = &assoc;
    assoc.pSubobjectToAssociate = &subobjects[2];

    D3D12_STATE_OBJECT_DESC soDesc{};
    soDesc.Type = D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE;
    soDesc.NumSubobjects = 6;
    soDesc.pSubobjects = subobjects;
    hr = dev->device5->CreateStateObject(&soDesc, IID_PPV_ARGS(&gReflPipeline.stateObject));
    if (FAILED(hr)) {
        err = "reflection CreateStateObject hr=0x" + hrText(hr);
        return false;
    }
    hr = gReflPipeline.stateObject.As(&gReflPipeline.props);
    if (FAILED(hr)) {
        err = "reflection QueryInterface(ID3D12StateObjectProperties) hr=0x" + hrText(hr);
        return false;
    }

    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    hd.NumDescriptors = (UINT)(kReflDescriptorsPerSlot * kTlasSlotCount);
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    hr = dev->device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&gReflPipeline.heap));
    if (FAILED(hr)) {
        err = "reflection CreateDescriptorHeap hr=0x" + hrText(hr);
        return false;
    }

    const UINT record = kSbtRecordStride;
    const UINT64 sbtSize = (UINT64)record * 3;
    if (!createRtBuffer(dev->device.Get(), sbtSize, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            &gReflPipeline.sbt, err, "reflection sbt")) {
        return false;
    }
    void* mapped = nullptr;
    if (FAILED(gReflPipeline.sbt->Map(0, nullptr, &mapped))) {
        err = "reflection sbt Map 失败";
        return false;
    }
    const void* rg = gReflPipeline.props->GetShaderIdentifier(L"ReflectionRayGen");
    const void* ms = gReflPipeline.props->GetShaderIdentifier(L"Miss");
    const void* hg = gReflPipeline.props->GetShaderIdentifier(L"HitGroup");
    if (!rg || !ms || !hg) {
        gReflPipeline.sbt->Unmap(0, nullptr);
        err = "reflection GetShaderIdentifier 返回空";
        return false;
    }
    unsigned char* p = static_cast<unsigned char*>(mapped);
    std::memset(p, 0, (size_t)sbtSize);
    memcpy(p, rg, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    memcpy(p + record, ms, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    memcpy(p + record * 2, hg, D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES);
    gReflPipeline.sbt->Unmap(0, nullptr);
    gReflPipeline.sbtAddr = gReflPipeline.sbt->GetGPUVirtualAddress();
    gReflPipeline.ready = true;
    diagLogLine("[rt-reflection] RTPSO ready: shader=authored-hlsl DXIL=%uB payload=8B "
        "rootSig=b0/t0/t1/t2,t3/u0 note=%s", (unsigned)gReflPipeline.dxil.size(),
        gReflPipeline.shaderNote.c_str());
    return true;
}

bool ensureReflectionPipeline(std::string& err)
{
    if (gReflPipeline.failed) {
        err = gReflPipeline.failReason;
        return false;
    }
    if (gReflPipeline.ready) {
        return true;
    }
    std::string e;
    if (!initReflectionPipeline(e)) {
        gReflPipeline.failed = true;
        gReflPipeline.failReason = e;
        diagLogLine("[rt-reflection] pipeline FAILED (rtx_reflections disabled): %s",
            e.c_str());
        err = e;
        return false;
    }
    return true;
}

}  // namespace

bool rtDispatchReflections(CommandContext* ctx, Dx12Object* depthView, Dx12Object* outTex,
    Dx12Object* sceneColorView, Dx12Object* uniformBuffer, long long uniformOffset, int width, int height, float cameraX, float cameraY,
    float cameraZ, std::string& err)
{
    (void)cameraX;
    (void)cameraY;
    (void)cameraZ;
    std::string e;
    if (!ensureReflectionPipeline(e)) {
        err = e;
        logReflectionSkip("reflection RTPSO not ready");
        return false;
    }
    if (!ctx || !ctx->commandList || !depthView || !outTex || !sceneColorView || !uniformBuffer) {
        err = "reflection dispatch 参数不完整";
        logReflectionSkip(err);
        return false;
    }
    if (gTlasActive < 0) {
        err = "RT: TLAS 尚未构建";
        logReflectionSkip("no TLAS yet");
        return false;
    }
    if (gWaterTlasActive < 0 || !gWaterTlas[gWaterTlasActive].tlas) {
        err = "reflection dispatch: no water geometry yet";
        logReflectionSkip(err);
        return false;
    }
    if (!depthView->sourceTexture || !outTex->resource || !sceneColorView->sourceTexture) {
        err = "reflection dispatch: view without a backing texture";
        logReflectionSkip(err);
        return false;
    }
    if (outTex->kind != Dx12Object::Kind::Texture) {
        err = "reflection dispatch: output is not a texture";
        logReflectionSkip(err);
        return false;
    }

    // Diagnostic: reconcile the water TLAS content with the sampled frame.
    static long long waterStateLogs = 0;
    if (gReflectionDispatchCount == 0 || (gReflectionDispatchCount % 600) == 0) {
        std::lock_guard<std::mutex> lock(gSceneMutex);
        int ws = 0;
        long long wt = 0;
        float zMin = 1e30f;
        float zMax = -1e30f;
        for (const auto& e : gSections) {
            if (e.second->blasBuilt && e.second->layer == 2) {
                ++ws;
                wt += e.second->indexCount / 3;
                const float z = (float)(e.second->cz * 16);
                if (z < zMin) zMin = z;
                if (z > zMax) zMax = z;
            }
        }
        diagLogLine("[rt-reflection] water state at dispatch: slot=%d sections=%d tris=%lld "
            "z=[%.0f..%.0f] cam=(%.1f,%.1f,%.1f)", gWaterTlasActive, ws, wt,
            (double)zMin, (double)zMax, (double)cameraX, (double)cameraY, (double)cameraZ);
    }
    DeviceContext& dev = deviceContextForJni();
    ComPtr<ID3D12GraphicsCommandList4> list4;
    if (FAILED(ctx->commandList->QueryInterface(IID_PPV_ARGS(&list4)))) {
        err = "reflection: command list lacks GraphicsCommandList4";
        logReflectionSkip(err);
        return false;
    }

    const UINT inc = dev.device->GetDescriptorHandleIncrementSize(
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    const int slot = gTlasActive;
    D3D12_CPU_DESCRIPTOR_HANDLE cpu = gReflPipeline.heap->GetCPUDescriptorHandleForHeapStart();
    cpu.ptr += (SIZE_T)inc * kReflDescriptorsPerSlot * (SIZE_T)slot;
    D3D12_CPU_DESCRIPTOR_HANDLE hDepth{ cpu.ptr };
    D3D12_CPU_DESCRIPTOR_HANDLE hTlas{ cpu.ptr + inc };
    D3D12_CPU_DESCRIPTOR_HANDLE hMask{ cpu.ptr + (SIZE_T)inc * 2 };
    D3D12_CPU_DESCRIPTOR_HANDLE hColour{ cpu.ptr + (SIZE_T)inc * 3 };
    D3D12_CPU_DESCRIPTOR_HANDLE hUav{ cpu.ptr + (SIZE_T)inc * 4 };

    dev.device->CopyDescriptorsSimple(1, hDepth, depthView->cpuHandle,
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    D3D12_SHADER_RESOURCE_VIEW_DESC waterTlasSrv{};
    waterTlasSrv.ViewDimension = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE;
    waterTlasSrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    waterTlasSrv.RaytracingAccelerationStructure.Location =
        gWaterTlas[gWaterTlasActive].tlas->GetGPUVirtualAddress();
    dev.device->CreateShaderResourceView(nullptr, &waterTlasSrv, hMask);
    dev.device->CopyDescriptorsSimple(1, hColour, sceneColorView->cpuHandle,
        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    D3D12_SHADER_RESOURCE_VIEW_DESC tlasSrv{};
    tlasSrv.ViewDimension = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE;
    tlasSrv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    tlasSrv.RaytracingAccelerationStructure.Location =
        gTlas[slot].tlas->GetGPUVirtualAddress();
    dev.device->CreateShaderResourceView(nullptr, &tlasSrv, hTlas);
    D3D12_UNORDERED_ACCESS_VIEW_DESC uav{};
    uav.Format = outTex->dxgiFormat;
    uav.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    uav.Texture2D.MipSlice = 0;
    dev.device->CreateUnorderedAccessView(outTex->resource.Get(), nullptr, &uav, hUav);

    transitionTextureTo(ctx, depthView->sourceTexture,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTextureTo(ctx, sceneColorView->sourceTexture,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTextureTo(ctx, outTex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    ID3D12DescriptorHeap* heaps[] = { gReflPipeline.heap.Get() };
    list4->SetDescriptorHeaps(1, heaps);
    list4->SetComputeRootSignature(gReflPipeline.rootSig.Get());
    list4->SetComputeRootConstantBufferView(0,
        uniformBuffer->resource->GetGPUVirtualAddress() + (UINT64)uniformOffset);
    D3D12_GPU_DESCRIPTOR_HANDLE gpu = gReflPipeline.heap->GetGPUDescriptorHandleForHeapStart();
    gpu.ptr += (UINT64)inc * kReflDescriptorsPerSlot * (UINT64)slot;
    list4->SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE{ gpu.ptr });
    list4->SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE{ gpu.ptr + inc });
    list4->SetComputeRootDescriptorTable(3,
        D3D12_GPU_DESCRIPTOR_HANDLE{ gpu.ptr + (SIZE_T)inc * 2 });
    list4->SetComputeRootDescriptorTable(4,
        D3D12_GPU_DESCRIPTOR_HANDLE{ gpu.ptr + (SIZE_T)inc * 4 });
    list4->SetPipelineState1(gReflPipeline.stateObject.Get());

    const UINT record = kSbtRecordStride;
    D3D12_DISPATCH_RAYS_DESC dispatch{};
    dispatch.RayGenerationShaderRecord.StartAddress = gReflPipeline.sbtAddr;
    dispatch.RayGenerationShaderRecord.SizeInBytes = record;
    dispatch.MissShaderTable.StartAddress = gReflPipeline.sbtAddr + record;
    dispatch.MissShaderTable.SizeInBytes = record;
    dispatch.MissShaderTable.StrideInBytes = record;
    dispatch.HitGroupTable.StartAddress = gReflPipeline.sbtAddr + record * 2;
    dispatch.HitGroupTable.SizeInBytes = record;
    dispatch.HitGroupTable.StrideInBytes = record;
    dispatch.Width = (UINT)std::max(width, 1);
    dispatch.Height = (UINT)std::max(height, 1);
    dispatch.Depth = 1;
    list4->DispatchRays(&dispatch);

    transitionTextureTo(ctx, outTex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    const long long n = ++gReflectionDispatchCount;
    if (!gReflectionLoggedFirst) {
        gReflectionLoggedFirst = true;
        diagLogLine("[rt-reflection] first dispatch ok: %dx%d tlasSlot=%d waterSlot=%d "
            "payload=8B (water TLAS primary ray + scene-colour probe)", width, height, slot, gWaterTlasActive);
    } else if ((n % 600) == 0) {
        diagLogLine("[rt-reflection] ok #%lld: %dx%d tlasSlot=%d", n, width, height, slot);
    }
    return true;
}

// Java 侧内置阴影开关（只影响日志措辞；真正的分配/构建仍由逐帧调用触发）。
void rtSetBuiltinMode(bool on)
{
    if (gBuiltinMode == on) {
        return;
    }
    gBuiltinMode = on;
    diagLogLine("rt-shadow %s (built-in mode, no shader pack)", on ? "enabled" : "disabled");
}

void rtResetAll()
{
    diagLogLine("rt-shadow reset: device recreated, all BLAS/TLAS/RTPSO released");
    std::lock_guard<std::mutex> lock(gSceneMutex);
    gSections.clear();
    gPendingFree.clear();
    for (int i = 0; i < kTlasSlotCount; ++i) {
        gInstanceBuffer[i].Reset();
        gInstanceCapacity[i] = 0;
    }
    for (int i = 0; i < kTlasSlotCount; ++i) {
        gTlas[i].tlas.Reset();
        gTlas[i].scratch.Reset();
        gTlas[i].tlasSize = 0;
    }
    gTlasIndex = 0;
    gTlasActive = -1;
    gTlasDirty = true;

    gPipeline = RtPipeline{};
    gDispatchCount = 0;
    gLoggedFirstDispatch = false;
    gSunConeRestartNoteLogged = false;
    // RTGI radiance pass: the state object, heap, SBT and per-slot light buffers
    // all belong to the old device.
    gRadiance = RadiancePipeline{};
    for (int i = 0; i < kTlasSlotCount; ++i) {
        gLightBuf[i] = RadianceLightBuffers{};
    }
    gRadianceDispatchCount = 0;
    gRadianceSkips = 0;
    gRadianceLoggedFirst = false;
}

// CPU raster of the collected glass triangles. viewProj is row-major (row vectors:
// x' = x*M[0] + y*M[4] + z*M[8] + M[12]). Trivial clip only (triangles with a
// vertex behind the camera are skipped); the mask is coverage, no depth test.
int rtGlassMaskRaster(const float* viewProj, int width, int height) {
    if (!viewProj || width <= 0 || height <= 0) {
        return -1;
    }
    std::lock_guard<std::mutex> g(gGlassMutex);
    std::size_t triCount = 0;
    for (const auto& kv : gGlassTriangles) {
        triCount += kv.second.size() / 9u;
    }
    if (triCount == 0) {
        return 0;
    }
    static std::vector<std::uint8_t> mask;
    mask.assign((std::size_t)width * (std::size_t)height, 0u);

    auto project = [&](float x, float y, float z, float& sx, float& sy) -> bool {
        // Column-vector convention (clip = M * v), matching the shaders.
        const float cx = viewProj[0] * x + viewProj[1] * y + viewProj[2] * z + viewProj[3];
        const float cy = viewProj[4] * x + viewProj[5] * y + viewProj[6] * z + viewProj[7];
        const float cw = viewProj[12] * x + viewProj[13] * y + viewProj[14] * z + viewProj[15];
        if (!(cw > 1e-5f)) {
            return false;
        }
        sx = (cx / cw * 0.5f + 0.5f) * (float)width;
        sy = (0.5f - cy / cw * 0.5f) * (float)height;
        return true;
    };

    int covered = 0;
    {
        static int rasterDbg = 0;
        if (rasterDbg < 2 && triCount > 0) {
            ++rasterDbg;
            float fx = 0, fy = 0, fz = 0;
            for (const auto& kv : gGlassTriangles) {
                if (kv.second.size() >= 3) {
                    fx = kv.second[0];
                    fy = kv.second[1];
                    fz = kv.second[2];
                    break;
                }
            }
            diagLogLine("[rt-glass] raster tris=%u first=(%.1f,%.1f,%.1f) vp=(%.2f %.2f %.2f %.2f / %.2f %.2f %.2f %.2f)",
                (unsigned)triCount, (double)fx, (double)fy, (double)fz,
                (double)viewProj[0], (double)viewProj[1], (double)viewProj[2], (double)viewProj[3],
                (double)viewProj[12], (double)viewProj[13], (double)viewProj[14], (double)viewProj[15]);
        }
    }
    for (const auto& kv : gGlassTriangles) {
        const std::vector<float>& v = kv.second;
        for (std::size_t i = 0; i + 8 < v.size(); i += 9) {
            float x0 = 0.0f, y0 = 0.0f, x1 = 0.0f, y1 = 0.0f, x2 = 0.0f, y2 = 0.0f;
            if (!project(v[i + 0], v[i + 1], v[i + 2], x0, y0)
                || !project(v[i + 3], v[i + 4], v[i + 5], x1, y1)
                || !project(v[i + 6], v[i + 7], v[i + 8], x2, y2)) {
                continue;
            }
            const float fminX = std::min(std::min(x0, x1), x2);
            const float fmaxX = std::max(std::max(x0, x1), x2);
            const float fminY = std::min(std::min(y0, y1), y2);
            const float fmaxY = std::max(std::max(y0, y1), y2);
            const int minX = std::max(0, (int)std::floor(fminX));
            const int maxX = std::min(width - 1, (int)std::ceil(fmaxX));
            const int minY = std::max(0, (int)std::floor(fminY));
            const int maxY = std::min(height - 1, (int)std::ceil(fmaxY));
            if (minX > maxX || minY > maxY) {
                continue;
            }
            const float area = (x1 - x0) * (y2 - y0) - (y1 - y0) * (x2 - x0);
            if (std::fabs(area) < 1e-6f) {
                continue;
            }
            for (int py = minY; py <= maxY; ++py) {
                for (int px = minX; px <= maxX; ++px) {
                    const float qx = (float)px + 0.5f;
                    const float qy = (float)py + 0.5f;
                    const float w0 = ((x1 - qx) * (y2 - qy) - (y1 - qy) * (x2 - qx)) / area;
                    const float w1 = ((x2 - qx) * (y0 - qy) - (y2 - qy) * (x0 - qx)) / area;
                    const float w2 = 1.0f - w0 - w1;
                    if (w0 >= 0.0f && w1 >= 0.0f && w2 >= 0.0f) {
                        std::uint8_t& cell = mask[(std::size_t)py * (std::size_t)width
                            + (std::size_t)px];
                        if (cell == 0u) {
                            cell = 1u;
                            ++covered;
                        }
                    }
                }
            }
        }
    }
    return covered;
}


}  // namespace dx12mc
