// ===========================================================================
// NRC GI sampling loop - AMD FidelityFX Radiance Caching (NRC) 0.9.0, in the
// D3D12 client.
//
// See nrc_gi.h for the stage list and the hard rules.  This file owns:
//   * the ffx-api context (loaded from amd_fidelityfx_radiancecache_dx12.dll,
//     created on a worker thread because the first create in a process compiles
//     the provider's unrolled kernels and takes ~20 s);
//   * the five documented buffers at the 44 / 12 / 4 contract, bound through
//     nrcBindBufferContract() so the stride-1 trap cannot come back;
//   * the five compute kernels (DXC, cs_6_5 - inline RayQuery needs it);
//   * the per-frame record order and the non-blocking readback that proves it.
//
// WHY THE COUNTERS ARE CLEARED BY OUR OWN KERNEL, NOT BY THE CLEAR_* FLAGS:
// the CLEAR_* flags zero the counters *after* the dispatch, so a readback would
// always show zeros and nothing could be proven.  The documented app-side flow
// ("the app must re-accumulate from zero every frame") is reproduced explicitly
// instead: NrcClearCounters at the top of the frame, atomics during emission,
// then a readback of exactly the values the provider saw.
// ===========================================================================

// windows.h (pulled in by d3d12.h) must not define the min/max macros, and it
// has to be asserted before the very first include because d3d12.h reaches it.
#define NOMINMAX
#define WIN32_LEAN_AND_MEAN

#include "nrc_gi.h"
#include "rtx_lights.h"

#include <windows.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include <d3d12.h>
#include <wrl/client.h>

#include "api/include/dx12/ffx_api_dx12.h"
#include "radiancecache/include/ffx_radiancecache.h"

#include "dx12_diag_log.h"
#include "ngx_dlss_render.h"   // shared camera-motion metric + reset stages
#include "nrc_contract.h"
#include "nrc_gi_hlsl.h"
#include "third_party/dxc/dxcapi.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// logging
// ---------------------------------------------------------------------------
void giLog(const char* fmt, ...) {
    char msg[1400];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    msg[sizeof(msg) - 1] = '\0';
    std::fprintf(stderr, "[dx12-nrc-gi] %s\n", msg);
    std::fflush(stderr);
    ::dx12mc::diagLogLine("[dx12-nrc-gi] %s", msg);
}

std::atomic<bool> gFailLogged{ false };
void giFailOnce(const char* what) {
    bool expected = false;
    if (!gFailLogged.compare_exchange_strong(expected, true)) return;
    giLog("DISABLED for this session: %s", what);
}

void ffxMessage(uint32_t type, const wchar_t* message) {
    if (!message) return;
    char buf[1024] = {};
    if (WideCharToMultiByte(CP_UTF8, 0, message, -1, buf, (int)sizeof(buf) - 1,
            nullptr, nullptr) <= 0) {
        return;
    }
    buf[sizeof(buf) - 1] = '\0';
    giLog("provider %s: %s",
        type == FFX_API_MESSAGE_TYPE_ERROR ? "ERROR" : "warn", buf);
}

const char* returnCodeText(uint32_t code) {
    switch (code) {
        case FFX_API_RETURN_OK: return "OK";
        case FFX_API_RETURN_ERROR: return "ERROR";
        case FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE: return "ERROR_UNKNOWN_DESCTYPE";
        case FFX_API_RETURN_ERROR_RUNTIME_ERROR: return "ERROR_RUNTIME_ERROR";
        case FFX_API_RETURN_NO_PROVIDER: return "NO_PROVIDER";
        case FFX_API_RETURN_ERROR_MEMORY: return "ERROR_MEMORY";
        case FFX_API_RETURN_ERROR_PARAMETER: return "ERROR_PARAMETER";
        default: return "UNKNOWN_CODE";
    }
}

// ---------------------------------------------------------------------------
// module loading
// ---------------------------------------------------------------------------
std::wstring moduleDir() {
    static const int anchor = 0;
    HMODULE self = nullptr;
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
            | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            reinterpret_cast<LPCWSTR>(&anchor), &self)) {
        return std::wstring();
    }
    wchar_t buf[MAX_PATH] = {};
    const DWORD n = GetModuleFileNameW(self, buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return std::wstring();
    std::wstring p(buf, n);
    const size_t slash = p.find_last_of(L"\\/");
    return slash == std::wstring::npos ? std::wstring() : p.substr(0, slash);
}

HMODULE loadBesideUs(const wchar_t* fileName) {
    std::vector<std::wstring> dirs;
    wchar_t env[MAX_PATH] = {};
    if (GetEnvironmentVariableW(L"DX12_NRC_DLL_DIR", env, MAX_PATH) > 0) {
        std::wstring d(env);
        while (!d.empty() && (d.back() == L'\\' || d.back() == L'/')) d.pop_back();
        dirs.push_back(d);
    }
    const std::wstring md = moduleDir();
    if (!md.empty()) dirs.push_back(md);
    for (const auto& d : dirs) {
        const std::wstring full = d + L"\\" + fileName;
        if (HMODULE m = LoadLibraryW(full.c_str())) {
            giLog("loaded %ls", full.c_str());
            return m;
        }
    }
    if (HMODULE m = LoadLibraryW(fileName)) {
        giLog("loaded %ls from the system search path", fileName);
        return m;
    }
    return nullptr;
}

// ---------------------------------------------------------------------------
// ffx-api entry points
// ---------------------------------------------------------------------------
struct FfxApi {
    PfnFfxCreateContext createContext = nullptr;
    PfnFfxDestroyContext destroyContext = nullptr;
    PfnFfxQuery query = nullptr;
    PfnFfxDispatch dispatch = nullptr;
    PfnFfxConfigure configure = nullptr;
    bool Complete() const { return createContext && destroyContext && dispatch; }
};

bool bindApi(FfxApi& api, HMODULE module, const char* label) {
    if (!module) {
        giLog("api[%s]: module missing", label);
        return false;
    }
    api.createContext = reinterpret_cast<PfnFfxCreateContext>(
        GetProcAddress(module, "ffxCreateContext"));
    api.destroyContext = reinterpret_cast<PfnFfxDestroyContext>(
        GetProcAddress(module, "ffxDestroyContext"));
    api.query = reinterpret_cast<PfnFfxQuery>(GetProcAddress(module, "ffxQuery"));
    api.dispatch = reinterpret_cast<PfnFfxDispatch>(
        GetProcAddress(module, "ffxDispatch"));
    api.configure = reinterpret_cast<PfnFfxConfigure>(
        GetProcAddress(module, "ffxConfigure"));
    if (!api.Complete()) {
        giLog("api[%s]: create/destroy/dispatch missing", label);
        return false;
    }
    giLog("api[%s]: all entry points resolved", label);
    return true;
}

// SEH fence: the AMD backend AVs on an invalid resource description instead of
// returning an error.  Must be a POD wrapper - MSVC forbids __try in a function
// that needs C++ unwind.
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
// DXC (runtime load, no link dependency - same approach as dx12_rt_scene.cpp)
// ---------------------------------------------------------------------------
DxcCreateInstanceProc gDxcCreate = nullptr;
std::string gDxcNote;

bool tryLoadDxc(const std::wstring& path) {
    if (path.empty()) return false;
    HMODULE m = LoadLibraryW(path.c_str());
    if (!m) return false;
    auto create = reinterpret_cast<DxcCreateInstanceProc>(
        GetProcAddress(m, "DxcCreateInstance"));
    if (!create) return false;
    gDxcCreate = create;
    char narrow[MAX_PATH * 2] = {};
    if (WideCharToMultiByte(CP_UTF8, 0, path.c_str(), -1, narrow,
            (int)sizeof(narrow) - 1, nullptr, nullptr) > 0) {
        gDxcNote = narrow;
    }
    return true;
}

bool ensureDxc() {
    static bool resolved = false;
    static bool ok = false;
    if (resolved) return ok;
    resolved = true;
    const std::wstring md = moduleDir();
    if (!md.empty() && tryLoadDxc(md + L"\\dxcompiler.dll")) return ok = true;
    // 工作区自带的 DXC 发行包：$DX12_DXC_DIR，否则 <workspace>\tools\dxc\bin\x64\dxcompiler.dll
    {
        const char* envDir = std::getenv("DX12_DXC_DIR");
        const std::string path = (envDir && envDir[0])
            ? std::string(envDir)
            : diagArtifactPath("tools\\dxc\\bin\\x64\\dxcompiler.dll");
        wchar_t wpath[1024] = {};
        const int wn = ::MultiByteToWideChar(CP_UTF8, 0, path.c_str(), -1, wpath,
            static_cast<int>(sizeof(wpath) / sizeof(wpath[0])));
        if (wn > 0 && tryLoadDxc(std::wstring(wpath))) {
            return ok = true;
        }
    }
    wchar_t pf86[MAX_PATH] = {};
    if (GetEnvironmentVariableW(L"ProgramFiles(x86)", pf86, MAX_PATH)) {
        const std::wstring bin = std::wstring(pf86) + L"\\Windows Kits\\10\\bin\\";
        WIN32_FIND_DATAW fd{};
        HANDLE h = FindFirstFileW((bin + L"*").c_str(), &fd);
        std::wstring best;
        if (h != INVALID_HANDLE_VALUE) {
            do {
                if (!(fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY)) continue;
                const std::wstring v(fd.cFileName);
                const std::wstring cand = bin + v + L"\\x64\\dxcompiler.dll";
                if (GetFileAttributesW(cand.c_str()) == INVALID_FILE_ATTRIBUTES) continue;
                if (best.empty() || v > best) best = cand;
            } while (FindNextFileW(h, &fd));
            FindClose(h);
        }
        if (!best.empty() && tryLoadDxc(best)) return ok = true;
    }
    giFailOnce("dxcompiler.dll not found - the NRC kernels cannot be compiled");
    return false;
}

std::string blobText(IDxcBlob* blob) {
    if (!blob || blob->GetBufferSize() == 0) return std::string();
    return std::string(static_cast<const char*>(blob->GetBufferPointer()),
        (size_t)blob->GetBufferSize());
}

bool compileEntry(const char* entry, std::vector<unsigned char>& out, std::string& err) {
    if (!ensureDxc()) {
        err = "dxcompiler.dll unavailable";
        return false;
    }
    ComPtr<IDxcUtils> utils;
    ComPtr<IDxcCompiler3> compiler;
    if (FAILED(gDxcCreate(CLSID_DxcUtils, IID_PPV_ARGS(utils.GetAddressOf())))
        || FAILED(gDxcCreate(CLSID_DxcCompiler, IID_PPV_ARGS(compiler.GetAddressOf())))) {
        err = "DxcCreateInstance failed";
        return false;
    }
    wchar_t entryW[128] = {};
    ::MultiByteToWideChar(CP_UTF8, 0, entry, -1, entryW, 128);
    LPCWSTR args[] = { L"-T", L"cs_6_5", L"-E", entryW, L"-O3", L"-HV", L"2018" };
    DxcBuffer src{};
    src.Ptr = kNrcGiHlsl;
    src.Size = std::strlen(kNrcGiHlsl);
    src.Encoding = DXC_CP_UTF8;

    ComPtr<IDxcResult> res;
    const HRESULT hr = compiler->Compile(&src, args,
        (UINT32)(sizeof(args) / sizeof(args[0])), nullptr,
        IID_PPV_ARGS(res.GetAddressOf()));
    HRESULT status = E_FAIL;
    if (res) res->GetStatus(&status);
    ComPtr<IDxcBlobUtf8> errors;
    if (res) res->GetOutput(DXC_OUT_ERRORS, IID_PPV_ARGS(errors.GetAddressOf()), nullptr);
    const std::string text = blobText(errors.Get());
    if (FAILED(hr) || !res || FAILED(status)) {
        err = std::string("DXC failed for ") + entry;
        if (!text.empty()) err += ": " + text.substr(0, 800);
        return false;
    }
    ComPtr<IDxcBlob> obj;
    if (FAILED(res->GetOutput(DXC_OUT_OBJECT, IID_PPV_ARGS(obj.GetAddressOf()), nullptr))
        || !obj || obj->GetBufferSize() < 4) {
        err = std::string("DXC produced no object for ") + entry;
        return false;
    }
    const auto* bytes = static_cast<const unsigned char*>(obj->GetBufferPointer());
    out.assign(bytes, bytes + obj->GetBufferSize());
    return true;
}

// ---------------------------------------------------------------------------
// GPU helpers
// ---------------------------------------------------------------------------
bool createBuffer(ID3D12Device* dev, UINT64 bytes, D3D12_HEAP_TYPE heap,
    D3D12_RESOURCE_STATES state, D3D12_RESOURCE_FLAGS flags,
    ID3D12Resource** out, const char* what, std::string& err) {
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = heap;
    hp.CreationNodeMask = 1;
    hp.VisibleNodeMask = 1;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = (bytes + 255ull) & ~255ull;
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    rd.Flags = flags;
    const HRESULT hr = dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
        state, nullptr, IID_PPV_ARGS(out));
    if (FAILED(hr)) {
        char b[256];
        std::snprintf(b, sizeof(b), "%s: CreateCommittedResource(%llu B) hr=0x%08x",
            what, (unsigned long long)bytes, (unsigned)hr);
        err = b;
        return false;
    }
    return true;
}

void barrierUav(ID3D12GraphicsCommandList* list, ID3D12Resource* res) {
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
    b.UAV.pResource = res;
    list->ResourceBarrier(1, &b);
}

void barrierTransition(ID3D12GraphicsCommandList* list, ID3D12Resource* res,
    D3D12_RESOURCE_STATES before, D3D12_RESOURCE_STATES after) {
    if (!res || before == after) return;
    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = res;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = before;
    b.Transition.StateAfter = after;
    list->ResourceBarrier(1, &b);
}

// ===========================================================================
// Descriptor slot map.  t0 depth, t1 TLAS; u0.. drain the write set.  All
// provider buffers stay in UNORDERED_ACCESS permanently (the state the provider
// is handed, and the only state in which a UAV read *and* write is legal), so
// our own reads go through RWStructuredBuffer and no buffer state transition is
// needed anywhere in the frame.
// ===========================================================================
enum : int { kSrvDepth = 0, kSrvTlas = 1, kSrvScene = 2 };
enum : int {
    kUavCounters = 0,
    kUavPredIn = 1,
    kUavTrainIn = 2,
    kUavPredOut = 3,
    kUavTrainTarget = 4,
    kUavHeldTarget = 5,
    kUavMetric = 6,
    kUavPredTex = 7,
    kUavGridSlot = 8,
    kUavHeldSlot = 9,
    kUavTrainSlot = 10,
    // Previous frame's held-out target, same slot: measures the target's own
    // frame-to-frame Monte-Carlo noise (see the drift accumulator in the
    // metric kernel).  The heap has 16 UAV slots, so this needs no resize.
    kUavHeldPrev = 11,
    // ---- Stage D2 (GI composite) ----------------------------------------
    kUavGridGeom = 12,   // float4 per grid cell: (viewDist, unit normal)
    kUavGridVis = 13,    // float  per grid cell: 1 = sun visible
    kUavGiCalib = 14,    // calibration partial sums (see NrcGiCalib)
    kUavGiTex = 15,      // full-res composite terms (caller-owned texture)
};
constexpr int kSrvCount = 3;
constexpr int kUavCount = 16;
constexpr int kHeapCount = kSrvCount + kUavCount;

// NrcGiCalib accumulator count.  MUST match NRC_CAL_ACC in nrc_gi.hlsl.
constexpr int kCalAcc = 20;
constexpr int kCalGroups = 16;
constexpr int kCalOut = 24;          // first element of the partial-sum region
constexpr int kCalElements = kCalOut + kCalGroups * kCalAcc;

enum class ShaderId : int {
    ClearCounters = 0,
    EmitGrid,
    TraceSamples,
    Metric,
    CopyPredictions,
    GiCalib,
    GiModulate,
    Count
};
const char* const kShaderEntries[] = {
    "NrcClearCounters", "NrcEmitGrid", "NrcTraceSamples", "NrcMetric",
    "NrcCopyPredictions", "NrcGiCalib", "NrcGiModulate",
};

// Must match nrc_gi.hlsl's cbuffer exactly (17 x float4 = 272 B) plus the
// RTX-Remix-style local block lights block (8 nearest lights, 17 more float4 =
// 272 B -> 544 B total).
struct alignas(16) NrcGpuParams {
    float invViewProj[16];
    float cameraPos[4];
    float sunDir[4];
    float sunColor[4];
    float skyColor[4];
    float boundsLower[4];
    float boundsUpper[4];
    float dims[4];     // renderW, renderH, gridW, gridH
    float misc0[4];    // roughness, albedo, frameSeed, maxRayDist
    float misc1[4];    // gridCount, holdout, train, trainBase
    float misc2[4];    // normalOffset, maxRadiance, holdoutEpochSeed, doTrain
    float misc3[4];    // giFraction, maskDepthTol, maskNormalThresh, displayGamma
    float misc4[4];    // giGain, (spare), debugView, kAmb
    float misc5[4];    // kSun, giRatio, (spare), (spare)
    // Local block lights (rtx_lights, Remix port phase 1). Each light is two
    // float4: position.xyz + range, colour.rgb + intensity. lightMisc.x = count.
    float lightPosRange[8][4];
    float lightColorInt[8][4];
    float lightMisc[4];
};
static_assert(sizeof(NrcGpuParams) == 34 * 16, "NrcGpuParams must be 544 B");
static_assert(offsetof(NrcGpuParams, dims) == 10 * 16, "NrcGpuParams layout drift");
static_assert(offsetof(NrcGpuParams, misc1) == 12 * 16, "NrcGpuParams layout drift");
static_assert(offsetof(NrcGpuParams, misc4) == 15 * 16, "NrcGpuParams layout drift");
static_assert(offsetof(NrcGpuParams, lightPosRange) == 17 * 16, "NrcGpuParams layout drift");
static_assert(offsetof(NrcGpuParams, lightMisc) == 33 * 16, "NrcGpuParams layout drift");

// ---------------------------------------------------------------------------
// session state
// ---------------------------------------------------------------------------
struct GiState {
    std::mutex mtx;
    NrcGiConfig cfg;
    ID3D12Device* device = nullptr;

    HMODULE hProvider = nullptr;
    HMODULE hLoader = nullptr;
    FfxApi api;
    ffxContext ctx = nullptr;
    std::unique_ptr<ffxCreateContextDescRadianceCache> createDesc;
    std::unique_ptr<ffxCreateBackendDX12Desc> backendDesc;
    bool ctxAttempted = false;
    bool ctxOk = false;
    std::string ctxError;

    std::atomic<bool> prewarmStarted{ false };
    std::atomic<bool> prewarmFinished{ false };

    // Capacity is fixed when the context is created (the provider bakes its
    // dispatch budgets in at ffxCreateContext time), so the plan is computed
    // once from a render size with headroom and every later nrcGiEnsure must
    // fit inside it.
    uint32_t planCapInf = 0, planCapTrain = 0;
    int planRenderW = 0, planRenderH = 0;

    bool ready = false;
    int renderW = 0, renderH = 0;
    int gridW = 0, gridH = 0, gridCount = 0;
    int trainSamples = 0, holdoutSamples = 0;
    uint32_t capInf = 0, capTrain = 0;

    ComPtr<ID3D12Resource> predIn, predOut, trainIn, trainTarget, counters;
    ComPtr<ID3D12Resource> heldTarget, heldPrev, gridSlot, heldSlot, trainSlot,
        metricBuf;    // The prediction texture is owned by the caller (the Java side creates it as
    // a Dx12GpuTexture so the composite pass can bind it without a second
    // resource-creation path in native).  We only own the UAV view.
    ID3D12Resource* predTex = nullptr;
    D3D12_GPU_VIRTUAL_ADDRESS predTexBound = 0;
    // ---- Stage D2 (GI composite) ----------------------------------------
    // gridGeom / gridVis are per-cell tables filled by NrcEmitGrid; giCalib
    // receives the calibration partials.  The full-res composite-term texture is
    // caller-owned exactly like predTex; we only own its UAV view.
    ComPtr<ID3D12Resource> gridGeom, gridVis, giCalib;
    ID3D12Resource* giTex = nullptr;
    ID3D12Resource* sceneColorBound = nullptr;
    float calRatio = 0.0f;     // measured pred*albedo -> scene units
    float calKAmb = 0.20f;     // measured ambient illuminant (scene linear)
    float calKSun = 0.55f;     // measured sun illuminant (scene linear)
    float calValues[16] = {};  // last computed calibration / region means
    bool calValid = false;
    ComPtr<ID3D12Resource> paramBuf;
    void* paramMapped = nullptr;
    ComPtr<ID3D12Resource> readback;
    ComPtr<ID3D12Fence> readFence;
    UINT64 readValue = 0;
    bool readPending = false;

    D3D12_RESOURCE_STATES predTexState = D3D12_RESOURCE_STATE_COMMON;
    D3D12_RESOURCE_STATES giTexState = D3D12_RESOURCE_STATE_COMMON;

    FfxApiResource ffxPredIn{}, ffxPredOut{}, ffxTrainIn{}, ffxTrainTarget{},
        ffxCounters{};
    bool contractOk = false;
    bool providerBuffersPromoted = false;

    ComPtr<ID3D12RootSignature> rootSig;
    ComPtr<ID3D12DescriptorHeap> heap;
    UINT inc = 0;
    ComPtr<ID3D12PipelineState> pso[(int)ShaderId::Count];
    D3D12_GPU_VIRTUAL_ADDRESS tlasBound = 0;

    // Positions are bbox-normalized, so the box must not jitter frame to frame.
    float bboxLower[3] = { -64.0f, -64.0f, -64.0f };
    float bboxUpper[3] = { 64.0f, 64.0f, 64.0f };
    bool bboxInit = false;

    long long frame = 0;
    uint64_t dispatchOk = 0, dispatchFail = 0;
    bool resetNext = true;
    NrcGiDiag lastDiag;

    // ---- reset / learning-rate accounting (2026-12-09) --------------------
    // resets counts FFX_RADIANCE_CACHE_RESET dispatches; lastResetFrame is used
    // for the cooldown; trainSteps is the number of TRAINING frames since the
    // last reset and is what the learning-rate half-life is measured in.
    long long resets = 0;
    long long lastResetFrame = -1000000;
    long long trainSteps = 0;
    long long resetSuppressed = 0;
    float lrNow = 0.0f;          // rate pushed on the last recorded frame
    // Previous-frame camera / sun, for the jump tests.
    float prevCam[3] = { 0, 0, 0 };
    bool prevCamValid = false;
    float prevSun[3] = { 0, 1, 0 };
    bool prevSunValid = false;
    // Last scene-change measurements (diagnostics).
    float lastBboxShift = 0.0f;
    float lastCamDelta = 0.0f;
    float lastSunDeg = 0.0f;
    bool lastMotionReset = false;
    // Frame the pending readback belongs to (see readFrame).
    long long readFrame = 0;
    // Rolling mean of held-out relL1, so the convergence trend is readable
    // through the per-epoch set change: the hold-out set is re-randomised every
    // `holdoutEpoch` (96) frames, and a fresh set of 256 samples moves relL1 by
    // ~0.05 on its own.  Two epochs of window halves that noise.  (The report's
    // per-epoch means are computed offline from the 10-frame metric lines.)
    static constexpr int kHeldRing = 192;
    float heldRing[kHeldRing] = {};
    int heldRingPos = 0;
    int heldRingCount = 0;

    void pushHeldout(float relL1) {
        heldRing[heldRingPos] = relL1;
        heldRingPos = (heldRingPos + 1) % kHeldRing;
        if (heldRingCount < kHeldRing) ++heldRingCount;
    }
    float heldoutRolling() const {
        if (heldRingCount == 0) return 0.0f;
        float s = 0.0f;
        for (int i = 0; i < heldRingCount; ++i) s += heldRing[i];
        return s / (float)heldRingCount;
    }

    void resetResources() {
        predIn.Reset(); predOut.Reset(); trainIn.Reset(); trainTarget.Reset();
        counters.Reset(); heldTarget.Reset(); heldPrev.Reset(); gridSlot.Reset();
        heldSlot.Reset();
        trainSlot.Reset(); metricBuf.Reset();
        gridGeom.Reset(); gridVis.Reset(); giCalib.Reset();
        giTex = nullptr;
        sceneColorBound = nullptr;
        calRatio = 0.0f;
        calKAmb = 0.20f;
        calKSun = 0.55f;
        calValues[0] = 0.0f;
        calValid = false;
        predTex = nullptr;
        predTexBound = 0;
        if (paramMapped && paramBuf) paramBuf->Unmap(0, nullptr);
        paramBuf.Reset();
        readback.Reset();
        readFence.Reset();
        paramMapped = nullptr;
        readValue = 0;
        readPending = false;
        predTexState = D3D12_RESOURCE_STATE_COMMON;
        giTexState = D3D12_RESOURCE_STATE_COMMON;
        rootSig.Reset(); heap.Reset();
        for (auto& p : pso) p.Reset();
        tlasBound = 0;
        ready = false;
        contractOk = false;
        providerBuffersPromoted = false;
        bboxInit = false;
        frame = 0;
        resetNext = true;
        resets = 0;
        lastResetFrame = -1000000;
        trainSteps = 0;
        resetSuppressed = 0;
        lrNow = 0.0f;
        prevCamValid = false;
        prevSunValid = false;
        lastBboxShift = 0.0f;
        lastCamDelta = 0.0f;
        lastSunDeg = 0.0f;
        lastMotionReset = false;
        readFrame = 0;
        heldRingPos = 0;
        heldRingCount = 0;
        lastDiag = NrcGiDiag{};
    }
};

GiState g;

int ceilDiv(int a, int b) { return (a + b - 1) / b; }
uint64_t roundUp256(uint64_t v) { return (v + 255ull) & ~255ull; }

// Grid geometry for a render size.  resDiv render pixels per sample, so
// resDiv=2 is the "quarter-res" grid (one sample per 2x2 pixel block).
void planGrid(int renderW, int renderH, const NrcGiConfig& cfg, int& gridW,
    int& gridH, int& gridCount) {
    const int div = (cfg.resDiv > 0) ? cfg.resDiv : 1;
    gridW = (renderW + div - 1) / div;
    gridH = (renderH + div - 1) / div;
    if (gridW < 1) gridW = 1;
    if (gridH < 1) gridH = 1;
    gridCount = gridW * gridH;
}

// Record capacity for the ffx context.  The grid term gets 5/2 headroom so a
// later window/`render_scale` growth still fits without a new context (the
// provider's budgets are fixed at create time); the hold-out and training
// counts are exact.
constexpr uint32_t kGridCapacityNumerator = 5;
constexpr uint32_t kGridCapacityDenominator = 2;

void planCapacity(int renderW, int renderH, const NrcGiConfig& cfg,
    uint32_t& capInf, uint32_t& capTrain) {
    int gw = 0, gh = 0, gc = 0;
    planGrid(renderW, renderH, cfg, gw, gh, gc);
    const uint64_t headroom = (uint64_t)gc * kGridCapacityNumerator
        / kGridCapacityDenominator;
    capInf = nrcRoundUp128((uint32_t)std::min<uint64_t>(
        headroom + (uint64_t)cfg.holdoutSamples + (uint64_t)cfg.trainSamples,
        200000000ull));
    capTrain = nrcRoundUp128(std::max((uint32_t)cfg.trainSamples, 1u));
}

// ---------------------------------------------------------------------------
// Scene-change measurement (the reset heuristic's inputs)
//
// The provider's network learned in a space where the position input is
// normalised to a scene bounding box (RadianceCache.hlsl NormalizeCachePosition
// - transcribed in nrc_gi_hlsl.h).  The box is therefore part of the INPUT
// ENCODING: moving it translates every sample in the network's input space, and
// the network has no way to know that happened.  That is why the box change is
// measured in normalised units and not in blocks, and why an encoding move is a
// cache-invalidating event; it is the same reasoning as a TAA history reset when
// the projection changes.
// ---------------------------------------------------------------------------
constexpr float kNrcBoundPadding = 0.05f;   // AMD's RadianceCache.hlsl constant

// Exactly NormalizeCachePosition() from nrc_gi_hlsl.h, in host code.
float nrcNormCoord(float p, float lo, float hi) {
    const float e = (hi - lo);
    const float n = (e > 1e-6f) ? (p - lo) / e : 0.5f;
    return ((n - 0.5f) / (1.0f + kNrcBoundPadding)) + 0.5f;
}

// Max |N_new(p) - N_old(p)| over the eight corners of the OLD box: the furthest
// any scene position's input encoding can move under a box change.  Axis-wise
// max (not vector length), because the network sees the three components
// independently.
float bboxEncodingShift(const float oldLo[3], const float oldHi[3],
    const float newLo[3], const float newHi[3]) {
    float worst = 0.0f;
    for (int corner = 0; corner < 8; ++corner) {
        for (int a = 0; a < 3; ++a) {
            const float p = ((corner >> a) & 1) ? oldHi[a] : oldLo[a];
            const float before = nrcNormCoord(p, oldLo[a], oldHi[a]);
            const float after = nrcNormCoord(p, newLo[a], newHi[a]);
            worst = std::max(worst, std::fabs(after - before));
        }
    }
    return worst;
}

// Round the box OUTWARD to a world-aligned grid of `step` blocks.  Outward is
// mandatory (the scene must stay inside the box), and the grid is what makes the
// encoding stationary: without it the box follows every 16-block chunk edge, so
// a player who walks continuously re-encodes the whole world every few frames.
float snapLo(float v, float step) {
    if (!(step > 0.0f)) return v;
    return std::floor(v / step) * step;
}
float snapHi(float v, float step) {
    if (!(step > 0.0f)) return v;
    return std::ceil(v / step) * step;
}

// ---------------------------------------------------------------------------
// context creation (worker thread; ~20 s on the first call in a process)
// ---------------------------------------------------------------------------
bool createContextBody(ID3D12Device* device, std::string& err) {
    HMODULE hProvider = loadBesideUs(L"amd_fidelityfx_radiancecache_dx12.dll");
    HMODULE hLoader = loadBesideUs(L"amd_fidelityfx_loader_dx12.dll");
    if (!hLoader) hLoader = loadBesideUs(L"amd_fidelityfx_dx12.dll");
    if (!hProvider) {
        err = "amd_fidelityfx_radiancecache_dx12.dll could not be loaded";
        return false;
    }
    FfxApi viaLoader, viaProvider;
    const bool loaderOk = bindApi(viaLoader, hLoader, "loader");
    const bool providerOk = bindApi(viaProvider, hProvider, "provider-direct");
    FfxApi use = loaderOk ? viaLoader : (providerOk ? viaProvider : FfxApi{});
    if (!use.Complete()) {
        err = "no ffx-api entry points resolved";
        return false;
    }
    if (use.configure) {
        ffxConfigureDescGlobalDebug dbg{};
        dbg.header.type = FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG;
        dbg.effectId = FFX_API_EFFECT_ID_RADIANCECACHE;
        dbg.fpMessage = &ffxMessage;
        dbg.debugLevel = FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE;
        use.configure(nullptr, &dbg.header);
    }

    // ffx_api.h requires the create descriptors to stay alive until
    // ffxDestroyContext, so they are heap-allocated and owned by g.
    auto backend = std::make_unique<ffxCreateBackendDX12Desc>();
    backend->header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
    backend->device = device;

    auto desc = std::make_unique<ffxCreateContextDescRadianceCache>();
    desc->header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE;
    desc->header.pNext = &backend->header;
    desc->flags = 0;   // no WMMA force: both backends were proven on this GPU
    desc->version = FFX_RADIANCECACHE_VERSION;

    {
        std::lock_guard<std::mutex> lk(g.mtx);
        desc->maxInferenceSampleCount =
            g.createDesc ? g.createDesc->maxInferenceSampleCount : 1u;
        desc->maxTrainingSampleCount =
            g.createDesc ? g.createDesc->maxTrainingSampleCount : 1u;
        g.createDesc = std::move(desc);
        g.backendDesc = std::move(backend);
        g.api = use;
        g.hProvider = hProvider;
        g.hLoader = hLoader;
    }

    const double t0 = (double)GetTickCount64();
    ffxContext ctx = nullptr;
    const uint32_t rc = g.api.createContext(&ctx, &g.createDesc->header, nullptr);
    const double dt = (double)GetTickCount64() - t0;

    std::lock_guard<std::mutex> lk(g.mtx);
    giLog("ffxCreateContext -> %s (rc=%u) in %.0f ms "
          "maxInferenceSamples=%u maxTrainingSamples=%u version=0x%08x",
        returnCodeText(rc), rc, dt, g.createDesc->maxInferenceSampleCount,
        g.createDesc->maxTrainingSampleCount, (unsigned)g.createDesc->version);
    if (rc != FFX_API_RETURN_OK || !ctx) {
        err = std::string("ffxCreateContext failed: ") + returnCodeText(rc);
        return false;
    }
    g.ctx = ctx;
    g.ctxOk = true;
    giLog("context ready ctx=%p (NRC 0.9.0)", (void*)ctx);
    return true;
}

void contextWorker(ID3D12Device* device) {
    std::string err;
    {
        std::lock_guard<std::mutex> lk(g.mtx);
        if (g.ctxAttempted) {
            g.prewarmFinished.store(true);
            return;
        }
        g.ctxAttempted = true;
    }
    if (!createContextBody(device, err)) {
        std::lock_guard<std::mutex> lk(g.mtx);
        g.ctxError = err;
        g.ctxOk = false;
        giFailOnce(err.c_str());
    }
    g.prewarmFinished.store(true);
}

// ---------------------------------------------------------------------------
// resource view helpers
// ---------------------------------------------------------------------------
void writeUavBuffer(ID3D12Device* dev, ID3D12Resource* res, uint32_t stride,
    uint32_t elements, D3D12_CPU_DESCRIPTOR_HANDLE dst) {
    D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
    d.Format = DXGI_FORMAT_UNKNOWN;
    d.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
    d.Buffer.NumElements = std::max(elements, 1u);
    d.Buffer.StructureByteStride = stride;
    dev->CreateUnorderedAccessView(res, nullptr, &d, dst);
}

D3D12_CPU_DESCRIPTOR_HANDLE heapCpu(int slot) {
    D3D12_CPU_DESCRIPTOR_HANDLE h = g.heap->GetCPUDescriptorHandleForHeapStart();
    h.ptr += (SIZE_T)g.inc * slot;
    return h;
}

bool createRootSignature(ID3D12Device* dev, std::string& err) {
    D3D12_DESCRIPTOR_RANGE srv{};
    srv.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    srv.NumDescriptors = kSrvCount;
    D3D12_DESCRIPTOR_RANGE uav{};
    uav.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
    uav.NumDescriptors = kUavCount;

    D3D12_ROOT_PARAMETER params[3]{};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_CBV;
    params[0].Descriptor.ShaderRegister = 0;
    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[1].DescriptorTable.NumDescriptorRanges = 1;
    params[1].DescriptorTable.pDescriptorRanges = &srv;
    params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[2].DescriptorTable.NumDescriptorRanges = 1;
    params[2].DescriptorTable.pDescriptorRanges = &uav;
    for (auto& p : params) p.ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

    D3D12_ROOT_SIGNATURE_DESC rs{};
    rs.NumParameters = 3;
    rs.pParameters = params;
    rs.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

    ComPtr<ID3DBlob> blob, errors;
    if (FAILED(D3D12SerializeRootSignature(&rs, D3D_ROOT_SIGNATURE_VERSION_1,
            blob.GetAddressOf(), errors.GetAddressOf()))) {
        err = "D3D12SerializeRootSignature failed";
        if (errors) err += std::string(": ") + (const char*)errors->GetBufferPointer();
        return false;
    }
    if (FAILED(dev->CreateRootSignature(0, blob->GetBufferPointer(),
            blob->GetBufferSize(), IID_PPV_ARGS(g.rootSig.GetAddressOf())))) {
        err = "CreateRootSignature failed";
        return false;
    }
    return true;
}

bool createPipelines(ID3D12Device* dev, std::string& err) {
    std::vector<unsigned char> code;
    for (int i = 0; i < (int)ShaderId::Count; ++i) {
        code.clear();
        if (!compileEntry(kShaderEntries[i], code, err)) return false;
        D3D12_COMPUTE_PIPELINE_STATE_DESC pso{};
        pso.pRootSignature = g.rootSig.Get();
        pso.CS.pShaderBytecode = code.data();
        pso.CS.BytecodeLength = code.size();
        if (FAILED(dev->CreateComputePipelineState(&pso,
                IID_PPV_ARGS(g.pso[i].GetAddressOf())))) {
            err = std::string("CreateComputePipelineState failed for ")
                + kShaderEntries[i];
            return false;
        }
        giLog("pipeline '%s' compiled (%llu B DXIL)", kShaderEntries[i],
            (unsigned long long)code.size());
    }
    return true;
}

}  // namespace

// ===========================================================================
// public API
// ===========================================================================

void nrcGiConfigure(const NrcGiConfig& cfg) {
    std::lock_guard<std::mutex> lk(g.mtx);
    const bool wasEnabled = g.cfg.enabled != 0;
    // A learning-rate change starts a new learning phase: keep the weights, but
    // restart the schedule clock AND reset the cache, so "rate A for N frames,
    // then rate B" is two clean, comparable runs rather than one state that was
    // shaped by A.  (This is what the live A/B in the report relies on.)
    const bool lrChanged = cfg.learningRate != g.cfg.learningRate
        || cfg.lrHalfLife != g.cfg.lrHalfLife
        || cfg.lrFloor != g.cfg.lrFloor;
    g.cfg = cfg;
    g.cfg.resDiv = std::max(cfg.resDiv, 1);
    g.cfg.trainSamples = std::max(cfg.trainSamples, 0);
    g.cfg.holdoutSamples = std::max(cfg.holdoutSamples, 0);
    g.cfg.trainEvery = std::max(cfg.trainEvery, 1);
    g.cfg.holdoutEpoch = std::max(cfg.holdoutEpoch, 1);
    g.cfg.learningRate = (cfg.learningRate > 0.0f) ? cfg.learningRate : 0.0f;
    g.cfg.lrHalfLife = std::max(cfg.lrHalfLife, 0);
    g.cfg.lrFloor = std::min(std::max(cfg.lrFloor, 0.0f), 1.0f);
    g.cfg.bboxSnapBlocks = std::max(cfg.bboxSnapBlocks, 0.0f);
    g.cfg.resetBboxNorm = std::min(std::max(cfg.resetBboxNorm, 0.0f), 1.0f);
    g.cfg.resetCameraBlocks = std::max(cfg.resetCameraBlocks, 0.0f);
    g.cfg.resetSunDeg = std::min(std::max(cfg.resetSunDeg, 0.0f), 180.0f);
    g.cfg.resetCooldown = std::max(cfg.resetCooldown, 0);
    // Stage D2 (GI composite) knobs.
    g.cfg.debugView = std::min(std::max(cfg.debugView, 0), 9);   // 8 = sky probe, 9 = local lights
    g.cfg.gain = std::max(cfg.gain, 0.0f);
    g.cfg.giFraction = std::min(std::max(cfg.giFraction, 0.0f), 1.0f);
    g.cfg.giMaskDepth = std::max(cfg.giMaskDepth, 1e-5f);
    g.cfg.giMaskNormal = std::min(std::max(cfg.giMaskNormal, 0.0f), 0.999f);
    g.cfg.displayGamma = std::max(cfg.displayGamma, 1.0f);
    g.cfg.albedoPrior = std::min(std::max(cfg.albedoPrior, 0.02f), 1.0f);
    if (wasEnabled && lrChanged) {
        g.resetNext = true;
        g.trainSteps = 0;
        giLog("learning-rate knobs changed (rate=%.6f halfLife=%d floor=%.3f) "
              "-> cache reset, schedule restarted",
            g.cfg.learningRate, g.cfg.lrHalfLife, g.cfg.lrFloor);
    }
    if (wasEnabled && cfg.enabled == 0) {
        giLog("configured off (rt_nrc=0) - the NRC stage will release on the next "
              "nrcGiShutdown()");
    }
}

NrcGiConfig nrcGiGetConfig() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.cfg;
}

void nrcGiPrewarm(ID3D12Device* device, int renderW, int renderH) {
    if (!device) return;
    if (!nrcGiGetConfig().enabled) return;
    if (renderW <= 0 || renderH <= 0) return;
    bool expected = false;
    if (!g.prewarmStarted.compare_exchange_strong(expected, true)) return;
    {
        std::lock_guard<std::mutex> lk(g.mtx);
        g.device = device;
        g.ctxAttempted = false;
        // The provider takes its dispatch budgets here and never again, so the
        // capacity must be planned BEFORE the worker starts.
        planCapacity(renderW, renderH, g.cfg, g.planCapInf, g.planCapTrain);
        g.planRenderW = renderW;
        g.planRenderH = renderH;
        if (!g.createDesc) {
            g.createDesc.reset(new ffxCreateContextDescRadianceCache());
        }
        g.createDesc->maxInferenceSampleCount = g.planCapInf;
        g.createDesc->maxTrainingSampleCount = g.planCapTrain;
        giLog("prewarm: planned capacity prediction=%u training=%u for %dx%d "
              "(resDiv=%d, %ux grid headroom)",
            g.planCapInf, g.planCapTrain, renderW, renderH, g.cfg.resDiv,
            kGridCapacityNumerator / kGridCapacityDenominator);
    }
    char syncCtx[8] = {};
    if (GetEnvironmentVariableA("NX_NRC_SYNC_CTX", syncCtx, 8) > 0 && syncCtx[0] == '1') {
        giLog("prewarm: NX_NRC_SYNC_CTX=1 - creating the context inline on the "
              "calling thread");
        contextWorker(device);
        return;
    }
    giLog("prewarm: creating the ffx context on a worker thread (the first one in "
          "a process takes ~20 s of driver shader compile)");
    std::thread(contextWorker, device).detach();
}

bool nrcGiPrewarmDone() { return g.prewarmFinished.load(); }

const char* nrcGiPrewarmError() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.ctxError.c_str();
}

bool nrcGiReady() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.ready;
}

std::string nrcGiStatus() {
    std::lock_guard<std::mutex> lk(g.mtx);
    char b[512];
    const NrcGiDiag& d = g.lastDiag;
    if (!g.ready) {
        std::snprintf(b, sizeof(b), "nrc-gi: %s",
            g.ctxOk ? "context ready, buffers pending" : "not ready");
        return b;
    }
    std::snprintf(b, sizeof(b),
        "nrc-gi: grid=%dx%d(%d) counters=%u/%u diag[holdout relL1=%.3f roll=%.3f "
        "n=%d train relL1=%.3f n=%d] lr=%.6f resets=%lld frames=%lld ok=%llu "
        "fail=%llu",
        g.gridW, g.gridH, g.gridCount, d.counterInference, d.counterTraining,
        d.relL1Heldout, d.relL1HeldoutRolling, d.nHeldout, d.relL1Train, d.nTrain,
        g.lrNow, g.resets, g.frame, (unsigned long long)g.dispatchOk,
        (unsigned long long)g.dispatchFail);
    return b;
}

bool nrcGiEnsure(ID3D12Device* device, int renderW, int renderH, std::string& err) {
    if (!device || renderW <= 0 || renderH <= 0) {
        err = "nrcGiEnsure: bad arguments";
        return false;
    }
    NrcGiConfig cfg;
    {
        std::lock_guard<std::mutex> lk(g.mtx);
        g.device = device;
        if (g.ready && g.renderW == renderW && g.renderH == renderH) return true;
        cfg = g.cfg;
        if (g.ready) g.resetResources();
    }
    if (!cfg.enabled) {
        err = "nrcGiEnsure called with rt_nrc=0";
        return false;
    }

    // ---- context (worker or synchronous) ----------------------------------
    if (!g.prewarmStarted.load()) {
        giLog("prewarm was never requested - creating the context now (this can "
              "take ~20 s and will stall the frame)");
        nrcGiPrewarm(device, renderW, renderH);
    }
    if (!nrcGiPrewarmDone()) {
        err = "nrc-gi: waiting for the ffx context to finish compiling";
        return false;
    }
    {
        std::lock_guard<std::mutex> lk(g.mtx);
        if (!g.ctxOk) {
            err = "nrc-gi: "
                + (g.ctxError.empty() ? std::string("context not created") : g.ctxError);
            return false;
        }
    }

    // ---- sample grid, checked against the planned capacity ----------------
    const int div = std::max(cfg.resDiv, 1);
    int gridW = 0, gridH = 0, gridCount = 0;
    planGrid(renderW, renderH, cfg, gridW, gridH, gridCount);
    const uint32_t capInf = g.planCapInf;
    const uint32_t capTrain = g.planCapTrain;
    if ((uint32_t)gridCount + (uint32_t)cfg.holdoutSamples
            + (uint32_t)cfg.trainSamples > capInf) {
        char b[256];
        std::snprintf(b, sizeof(b),
            "nrc-gi: render size %dx%d needs %d prediction records but the "
            "context was planned for %u", renderW, renderH,
            gridCount + cfg.holdoutSamples + cfg.trainSamples, capInf);
        err = b;
        return false;
    }

    // ---- buffers ----------------------------------------------------------
    const uint64_t kGuard = 64ull * 1024ull;
    const D3D12_RESOURCE_FLAGS uavFlag = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    // AMD's own sample creates the five buffers in COMMON and lets the first
    // transition bring them up (RenderManager.cpp:  resourceDesc.Flags =
    // ALLOW_UNORDERED_ACCESS, initial state implied COMMON).  We do the same and
    // emit an explicit COMMON -> UNORDERED_ACCESS barrier on the first frame.
    const D3D12_RESOURCE_STATES ua = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    const uint64_t predInBytes = (uint64_t)capInf * kNrcInputRecordBytes;
    const uint64_t predOutBytes = (uint64_t)capInf * kNrcOutputRecordBytes;
    const uint64_t trainInBytes = (uint64_t)capTrain * kNrcInputRecordBytes;
    const uint64_t trainTargetBytes = (uint64_t)capTrain * kNrcOutputRecordBytes;
    const uint64_t counterBytes = (uint64_t)kNrcCounterRecordBytes * kNrcCounterElements;
    const uint32_t holdoutCap = (uint32_t)std::max(cfg.holdoutSamples, 1);
    const uint32_t trainCap = (uint32_t)std::max(cfg.trainSamples, 1);

    const D3D12_RESOURCE_STATES init = D3D12_RESOURCE_STATE_COMMON;
    if (!(createBuffer(device, predInBytes + kGuard, D3D12_HEAP_TYPE_DEFAULT, init,
              uavFlag, g.predIn.GetAddressOf(), "predictionInputs", err)
          && createBuffer(device, predOutBytes + kGuard, D3D12_HEAP_TYPE_DEFAULT, init,
              uavFlag, g.predOut.GetAddressOf(), "predictionOutputs", err)
          && createBuffer(device, trainInBytes + kGuard, D3D12_HEAP_TYPE_DEFAULT, init,
              uavFlag, g.trainIn.GetAddressOf(), "trainInputs", err)
          && createBuffer(device, trainTargetBytes + kGuard, D3D12_HEAP_TYPE_DEFAULT,
              init, uavFlag, g.trainTarget.GetAddressOf(), "trainTargets", err)
          && createBuffer(device, counterBytes + 8, D3D12_HEAP_TYPE_DEFAULT, init,
              uavFlag, g.counters.GetAddressOf(), "sampleCounters", err)
          && createBuffer(device, (uint64_t)holdoutCap * kNrcOutputRecordBytes,
              D3D12_HEAP_TYPE_DEFAULT, ua, uavFlag, g.heldTarget.GetAddressOf(),
              "heldTarget", err)
          && createBuffer(device, (uint64_t)holdoutCap * kNrcOutputRecordBytes,
              D3D12_HEAP_TYPE_DEFAULT, ua, uavFlag, g.heldPrev.GetAddressOf(),
              "heldPrev", err)
          && createBuffer(device, (uint64_t)gridCount * 4ull, D3D12_HEAP_TYPE_DEFAULT,
              ua, uavFlag, g.gridSlot.GetAddressOf(), "gridSlot", err)
          && createBuffer(device, (uint64_t)holdoutCap * 4ull, D3D12_HEAP_TYPE_DEFAULT,
              ua, uavFlag, g.heldSlot.GetAddressOf(), "heldSlot", err)
          && createBuffer(device, (uint64_t)trainCap * 4ull, D3D12_HEAP_TYPE_DEFAULT,
              ua, uavFlag, g.trainSlot.GetAddressOf(), "trainSlot", err)
          && createBuffer(device, 16ull * 4ull, D3D12_HEAP_TYPE_DEFAULT, ua,
              uavFlag, g.metricBuf.GetAddressOf(), "metric", err)
          // ---- Stage D2 (GI composite) ----------------------------------
          // TWO float4 records per grid cell (world position, unit normal):
          // the bilateral upsample needs the plane-distance test, not a depth
          // difference, or grazing ground would be rejected near the horizon.
          && createBuffer(device, (uint64_t)gridCount * 32ull,
              D3D12_HEAP_TYPE_DEFAULT, ua, uavFlag,
              g.gridGeom.GetAddressOf(), "gridGeom", err)
          && createBuffer(device, (uint64_t)gridCount * 4ull,
              D3D12_HEAP_TYPE_DEFAULT, ua, uavFlag,
              g.gridVis.GetAddressOf(), "gridVis", err)
          && createBuffer(device, (uint64_t)kCalElements * 4ull,
              D3D12_HEAP_TYPE_DEFAULT, ua, uavFlag,
              g.giCalib.GetAddressOf(), "giCalib", err))) {
        return false;
    }

    if (!createBuffer(device, 512, D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_FLAG_NONE,
            g.paramBuf.GetAddressOf(), "params", err)) {
        return false;
    }
    {
        D3D12_RANGE all{ 0, 512 };
        if (FAILED(g.paramBuf->Map(0, &all, &g.paramMapped)) || !g.paramMapped) {
            err = "params Map failed";
            return false;
        }
        std::memset(g.paramMapped, 0, 512);
    }
    // 144 B of counters+metric+probe records, then the calibration partials.
    const UINT kReadbackBytes = 144u + (UINT)kCalElements * 4u;
    if (!createBuffer(device, kReadbackBytes, D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_FLAG_NONE,
            g.readback.GetAddressOf(), "readback", err)) {
        return false;
    }
    if (FAILED(device->CreateFence(0, D3D12_FENCE_FLAG_NONE,
            IID_PPV_ARGS(g.readFence.GetAddressOf())))) {
        err = "readback fence creation failed";
        return false;
    }

    // ---- descriptor heap --------------------------------------------------
    {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = (UINT)kHeapCount;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        if (FAILED(device->CreateDescriptorHeap(&hd,
                IID_PPV_ARGS(g.heap.GetAddressOf())))) {
            err = "descriptor heap creation failed";
            return false;
        }
        g.inc = device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        const auto uavAt = [&](int slot) { return heapCpu(kSrvCount + slot); };

        // t0 / t1 are written per frame from the caller's depth + TLAS.
        {
            D3D12_SHADER_RESOURCE_VIEW_DESC d{};
            d.Format = DXGI_FORMAT_R32_FLOAT;
            d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            d.Texture2D.MipLevels = 1;
            device->CreateShaderResourceView(nullptr, &d, heapCpu(kSrvDepth));
        }
        writeUavBuffer(device, g.predIn.Get(), kNrcInputRecordBytes, capInf,
            uavAt(kUavPredIn));
        writeUavBuffer(device, g.trainIn.Get(), kNrcInputRecordBytes, capTrain,
            uavAt(kUavTrainIn));
        writeUavBuffer(device, g.predOut.Get(), kNrcOutputRecordBytes, capInf,
            uavAt(kUavPredOut));
        writeUavBuffer(device, g.trainTarget.Get(), kNrcOutputRecordBytes, capTrain,
            uavAt(kUavTrainTarget));
        writeUavBuffer(device, g.heldTarget.Get(), kNrcOutputRecordBytes, holdoutCap,
            uavAt(kUavHeldTarget));
        writeUavBuffer(device, g.heldPrev.Get(), kNrcOutputRecordBytes, holdoutCap,
            uavAt(kUavHeldPrev));
        writeUavBuffer(device, g.counters.Get(), kNrcCounterRecordBytes, 4,
            uavAt(kUavCounters));
        writeUavBuffer(device, g.metricBuf.Get(), 4, 16, uavAt(kUavMetric));
        writeUavBuffer(device, g.gridSlot.Get(), 4, (uint32_t)gridCount,
            uavAt(kUavGridSlot));
        writeUavBuffer(device, g.heldSlot.Get(), 4, holdoutCap, uavAt(kUavHeldSlot));
        writeUavBuffer(device, g.trainSlot.Get(), 4, trainCap, uavAt(kUavTrainSlot));
        // u7 (the prediction texture) and u15 (the composite-term texture) are
        // written on the first frame, when the caller's textures are known.
        // TWO float4 records per cell: (world position, 1) and (normal, 0).
        writeUavBuffer(device, g.gridGeom.Get(), 16, (uint32_t)gridCount * 2u,
            uavAt(kUavGridGeom));
        writeUavBuffer(device, g.gridVis.Get(), 4, (uint32_t)gridCount,
            uavAt(kUavGridVis));
        writeUavBuffer(device, g.giCalib.Get(), 4, (uint32_t)kCalElements,
            uavAt(kUavGiCalib));
        // t2 (the scene colour) is written per frame from the caller's copy.
    }

    if (!createRootSignature(device, err)) return false;
    if (!createPipelines(device, err)) return false;

    // ---- the documented 44 / 12 / 4 contract ------------------------------
    g.ffxPredIn = ffxApiGetResourceDX12(g.predIn.Get(),
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    g.ffxPredOut = ffxApiGetResourceDX12(g.predOut.Get(),
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    g.ffxTrainIn = ffxApiGetResourceDX12(g.trainIn.Get(),
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    g.ffxTrainTarget = ffxApiGetResourceDX12(g.trainTarget.Get(),
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
    g.ffxCounters = ffxApiGetResourceDX12(g.counters.Get(),
        FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);

    // createBuffer rounds the D3D12 width up to 256 B, and nrcBindBufferContract
    // compares against the raw desc.Width, so pass the rounded size here.
    bool contract = true;
    contract &= nrcBindBufferContract("predictionInputs", g.ffxPredIn,
        kNrcInputRecordBytes, capInf, roundUp256(predInBytes + kGuard));
    contract &= nrcBindBufferContract("predictionOutputs", g.ffxPredOut,
        kNrcOutputRecordBytes, capInf, roundUp256(predOutBytes + kGuard));
    contract &= nrcBindBufferContract("trainInputs", g.ffxTrainIn,
        kNrcInputRecordBytes, capTrain, roundUp256(trainInBytes + kGuard));
    contract &= nrcBindBufferContract("trainTargets", g.ffxTrainTarget,
        kNrcOutputRecordBytes, capTrain, roundUp256(trainTargetBytes + kGuard));
    contract &= nrcBindBufferContract("sampleCounters", g.ffxCounters,
        kNrcCounterRecordBytes, kNrcCounterElements, roundUp256(counterBytes + 8));
    if (!contract) {
        err = "the documented 44/12/4 buffer contract did not bind";
        return false;
    }

    // ---- publish ----------------------------------------------------------
    {
        std::lock_guard<std::mutex> lk(g.mtx);
        g.ready = true;
        g.contractOk = true;
        g.renderW = renderW;
        g.renderH = renderH;
        g.gridW = gridW;
        g.gridH = gridH;
        g.gridCount = gridCount;
        g.trainSamples = cfg.trainSamples;
        g.holdoutSamples = cfg.holdoutSamples;
        g.capInf = capInf;
        g.capTrain = capTrain;
        g.resetNext = true;
        g.frame = 0;
        g.bboxInit = false;
    }

    const double mib = 1.0 / 1048576.0;
    const double total = (double)(predInBytes + predOutBytes + trainInBytes
        + trainTargetBytes + counterBytes)
        + (double)((uint64_t)gridCount * 4ull)
        + (double)((uint64_t)holdoutCap * (2ull * kNrcOutputRecordBytes + 4ull))
        + (double)((uint64_t)trainCap * 4ull)
        + (double)((uint64_t)gridW * gridH * 8ull)
        // Stage D2: per-cell geometry (16 B) + visibility (4 B) + calibration
        + (double)((uint64_t)gridCount * 20ull)
        + (double)((uint64_t)kCalElements * 4ull);
    giLog("ready: render %dx%d -> grid %dx%d = %d samples (1 per %dx%d px); "
          "prediction=%u records, training=%u records, holdout=%d",
        renderW, renderH, gridW, gridH, gridCount, div, div, capInf, capTrain,
        cfg.holdoutSamples);
    giLog("ready: stage D2 (GI composite) grid=%dx%d cells, giFraction=%.2f "
          "mask(depth=%.3f normal=%.3f) gamma=%.2f prior=%.2f debugView=%d",
        gridW, gridH, (double)cfg.giFraction, (double)cfg.giMaskDepth,
        (double)cfg.giMaskNormal, (double)cfg.displayGamma,
        (double)cfg.albedoPrior, cfg.debugView);
    giLog("ready: predictionInputs=%.2f MiB predictionOutputs=%.2f MiB "
          "trainInputs=%.2f MiB trainTargets=%.2f MiB counters=%llu B | "
          "total NRC memory=%.2f MiB",
        (double)predInBytes * mib, (double)predOutBytes * mib,
        (double)trainInBytes * mib, (double)trainTargetBytes * mib,
        (unsigned long long)counterBytes, total * mib);
    giLog("ready: hlsl sha256=%s", kNrcGiHlslSha256);
    return true;
}

// Consume the pending counters/metrics readback if its fence has completed.
// Never waits, never blocks the frame.  Called at the top of each recorded frame
// (one measurement per frame, which is what the convergence table needs) and by
// nrcGiPollDiag (the Java log line).  Requires g.mtx to be held.
bool consumeReadbackLocked() {
    if (!g.readPending || !g.readFence || !g.readback) return false;
    if (g.readFence->GetCompletedValue() < g.readValue) return false;
    void* mapped = nullptr;
    D3D12_RANGE all{ 0, 144 + (UINT)kCalElements * 4u };
    if (FAILED(g.readback->Map(0, &all, &mapped)) || !mapped) return false;
    uint32_t words[4] = {};
    float metric[16] = {};
    std::memcpy(words, mapped, 16);
    std::memcpy(metric, (const uint8_t*)mapped + 16, 64);
    float predOut0[4] = {};
    float predIn0[12] = {};
    std::memcpy(predOut0, (const uint8_t*)mapped + 80, 16);
    std::memcpy(predIn0, (const uint8_t*)mapped + 96, 48);
    // Stage D2 calibration partials: kCalGroups x kCalAcc floats.
    float calPart[kCalGroups * kCalAcc] = {};
    std::memcpy(calPart, (const uint8_t*)mapped + 144,
        sizeof(float) * (size_t)(kCalGroups * kCalAcc));
    D3D12_RANGE none{ 0, 0 };
    g.readback->Unmap(0, &none);

    NrcGiDiag d;
    d.valid = true;
    d.frame = g.readFrame;
    d.counterInference = words[0];
    d.counterTraining = words[1];
    d.canaryClear = words[2];
    d.canaryGridCount = words[3];
    d.shaderGridCount = (int)metric[8];
    d.shaderGridW = (int)metric[9];
    d.shaderRenderW = (int)metric[10];
    for (int i = 0; i < 4; ++i) d.predOut0[i] = predOut0[i];
    for (int i = 0; i < 12; ++i) d.predIn0[i] = predIn0[i];
    d.gridSamples = g.gridCount;
    d.trainSamples = g.trainSamples;
    d.holdoutSamples = g.holdoutSamples;
    d.nHeldout = (int)metric[3];
    d.nTrain = (int)metric[7];
    if (d.nHeldout > 0) {
        d.relL1Heldout = metric[0] / (float)d.nHeldout;
        d.absL1Heldout = metric[1] / (float)d.nHeldout;
        d.meanTargetHeldout = metric[2] / (float)d.nHeldout;
    }
    if (d.nTrain > 0) {
        d.relL1Train = metric[4] / (float)d.nTrain;
        d.absL1Train = metric[5] / (float)d.nTrain;
        d.meanTargetTrain = metric[6] / (float)d.nTrain;
    }
    if (d.nHeldout > 0) g.pushHeldout(d.relL1Heldout);
    d.nDrift = (int)metric[12];
    if (d.nDrift > 0) d.relDriftHeldout = metric[11] / (float)d.nDrift;
    d.resets = (int)g.resets;
    d.learningRate = g.lrNow;
    d.relL1HeldoutRolling = g.heldoutRolling();
    d.nRolling = g.heldRingCount;

    // ---- Stage D2 calibration reduction --------------------------------
    // The GPU only produced per-group partial sums; the reduction and the two
    // derived constants are done here, on the host, so the numbers are visible
    // in the log and the shader stays a pure accumulator.
    {
        float sum[kCalAcc] = {};
        for (int gi = 0; gi < kCalGroups; ++gi) {
            for (int k = 0; k < kCalAcc; ++k) {
                sum[k] += calPart[gi * kCalAcc + k];
            }
        }
        const float prior = std::min(std::max(g.cfg.albedoPrior, 0.02f), 1.0f);
        const float nLit = sum[4];      // CAL_NLIT
        const float nSh = sum[7];       // CAL_NSH
        const float meanLit = (nLit > 0.5f) ? sum[3] / nLit : 0.0f;
        const float meanSh = (nSh > 0.5f) ? sum[6] / nSh : 0.0f;
        // kAmb: a fully shadowed up-facing surface is lit by ambient only.
        float kAmbNew = g.calKAmb;
        float kSunNew = g.calKSun;
        if (meanSh > 1e-4f) {
            kAmbNew = meanSh / prior;
            if (nLit > 0.5f) {
                const float meanNdl = sum[5] / nLit;
                const float sun = (meanLit / prior) - kAmbNew;
                if (meanNdl > 0.05f && sun > 0.0f) kSunNew = sun / meanNdl;
            }
        }
        // Clamp so a pathological frame (all sky / all shadow) cannot poison the
        // next one.
        g.calKAmb = std::min(std::max(kAmbNew, 1e-3f), 8.0f);
        g.calKSun = std::min(std::max(kSunNew, 0.0f), 32.0f);

        const float sumA = sum[0];
        const float nA = sum[1];
        const float sumS = sum[2];
        if (sumA > 1e-5f && nA > 16.0f) {
            const float frac = std::min(std::max(g.cfg.giFraction, 0.0f), 1.0f);
            const float raw = frac * sumS / sumA;
            // Smooth: a per-frame jump would pulse the image.
            g.calRatio = g.calValid ? (g.calRatio * 0.9f + raw * 0.1f) : raw;
            g.calValid = true;
        }
        const auto mean = [](float s, float n) { return n > 0.5f ? s / n : 0.0f; };
        float* v = g.calValues;
        v[0] = g.calRatio;
        v[1] = g.calKAmb;
        v[2] = g.calKSun;
        v[3] = mean(sum[0], sum[1]);     // term, all
        v[4] = mean(sum[2], sum[1]);     // scene, all
        v[5] = mean(sum[8], sum[9]);     // term, flat lit
        v[6] = mean(sum[10], sum[9]);    // scene, flat lit
        v[7] = mean(sum[11], sum[12]);   // term, shadowed
        v[8] = mean(sum[13], sum[12]);   // scene, shadowed
        v[9] = mean(sum[14], sum[15]);   // term, side
        v[10] = mean(sum[16], sum[15]);  // scene, side
        v[11] = mean(sum[17], sum[18]);  // term, corner
        v[12] = mean(sum[19], sum[18]);  // scene, corner
        v[13] = meanLit;
        v[14] = meanSh;
        v[15] = nA;
        d.giRatio = v[0];
        d.giKAmb = v[1];
        d.giKSun = v[2];
        d.giMeanSceneLit = v[13];
        d.giMeanSceneShadow = v[14];
        d.giTermFlat = v[5];
        d.giSceneFlat = v[6];
        d.giTermShadow = v[7];
        d.giSceneShadow = v[8];
        d.giTermSide = v[9];
        d.giSceneSide = v[10];
        d.giTermCorner = v[11];
        d.giSceneCorner = v[12];
        d.giCalSamples = (int)(nA + 0.5f);
        d.giCalGroups = kCalGroups;   // the copy covers every group
    }

    g.lastDiag = d;
    g.readPending = false;
    return true;
}

bool nrcGiRecordFrame(ID3D12GraphicsCommandList* list, const NrcGiFrameParams& p,
    std::string& err) {
    if (!list || !p.depth) {
        err = "nrcGiRecordFrame: missing command list or depth buffer";
        return false;
    }
    NrcGiConfig cfg;
    int gridW = 0, gridH = 0, gridCount = 0, trainSamples = 0, holdout = 0;
    long long frame = 0;
    ID3D12Device* dev = nullptr;
    {
        std::lock_guard<std::mutex> lk(g.mtx);
        if (!g.ready) {
            err = "nrcGiRecordFrame: stage not ready";
            return false;
        }
        if (p.renderW != g.renderW || p.renderH != g.renderH) {
            err = "nrcGiRecordFrame: render size changed under the stage";
            return false;
        }
        consumeReadbackLocked();   // keep lastDiag one frame behind at most
        cfg = g.cfg;
        gridW = g.gridW;
        gridH = g.gridH;
        gridCount = g.gridCount;
        trainSamples = g.trainSamples;
        holdout = g.holdoutSamples;
        frame = ++g.frame;
        dev = g.device;
    }
    if (!dev) {
        err = "nrcGiRecordFrame: no device";
        return false;
    }

    // ---- u7 prediction texture (caller-owned) -----------------------------
    if (p.predTex != g.predTex) {
        if (!p.predTex) {
            err = "nrcGiRecordFrame: no prediction texture supplied";
            return false;
        }
        D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
        d.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
        dev->CreateUnorderedAccessView(p.predTex, nullptr, &d,
            heapCpu(kSrvCount + kUavPredTex));
        g.predTex = p.predTex;
        g.predTexState = D3D12_RESOURCE_STATE_COMMON;
    }

    // ---- u15 composite-term texture (caller-owned, full render size) ------
    // Stage D2 is optional at this level: the offline contract self-test calls
    // nrcGiRecordFrame with no composite targets, and it is testing the 44/12/4
    // buffer contract, not the image.  When either target is missing the frame
    // runs stages A-D exactly as before and simply produces no composite term.
    if (p.giTex != g.giTex) {
        if (p.giTex) {
            D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
            d.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
            d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
            dev->CreateUnorderedAccessView(p.giTex, nullptr, &d,
                heapCpu(kSrvCount + kUavGiTex));
            g.giTexState = D3D12_RESOURCE_STATE_COMMON;
        }
        g.giTex = p.giTex;
    }

    // ---- t2 scene colour (caller-owned copy, RGBA8_UNORM) ----------------
    // The Java side has already copied the world colour into this texture with
    // dx12CopyTextureToTexture, which leaves it in COMMON.  We bracket the read
    // with COMMON -> NON_PIXEL_SHADER_RESOURCE -> COMMON so the caller's own
    // tracked state (COMMON) is still correct afterwards.
    if (p.sceneColor != g.sceneColorBound) {
        if (p.sceneColor) {
            const DXGI_FORMAT fmt = p.sceneColor->GetDesc().Format;
            if (fmt != DXGI_FORMAT_R8G8B8A8_UNORM) {
                err = "nrcGiRecordFrame: scene colour is not RGBA8_UNORM";
                return false;
            }
            D3D12_SHADER_RESOURCE_VIEW_DESC d{};
            d.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
            d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            d.Texture2D.MipLevels = 1;
            dev->CreateShaderResourceView(p.sceneColor, &d, heapCpu(kSrvScene));
        }
        g.sceneColorBound = p.sceneColor;
    }
    const bool d2 = (g.giTex != nullptr && g.sceneColorBound != nullptr);

    // ---- t0 depth ---------------------------------------------------------
    {
        const DXGI_FORMAT fmt = p.depth->GetDesc().Format;
        if (fmt != DXGI_FORMAT_D32_FLOAT && fmt != DXGI_FORMAT_R32_FLOAT
            && fmt != DXGI_FORMAT_R32_TYPELESS) {
            err = "nrcGiRecordFrame: depth buffer is not 32-bit float";
            return false;
        }
        D3D12_SHADER_RESOURCE_VIEW_DESC d{};
        d.Format = DXGI_FORMAT_R32_FLOAT;
        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        d.Texture2D.MipLevels = 1;
        dev->CreateShaderResourceView(p.depth, &d, heapCpu(kSrvDepth));
    }

    // ---- t1 TLAS (only when it moved) -------------------------------------
    if (p.sceneTlas != g.tlasBound) {
        if (!p.sceneTlas) {
            err = "nrcGiRecordFrame: no TLAS available";
            return false;
        }
        D3D12_SHADER_RESOURCE_VIEW_DESC d{};
        d.ViewDimension = D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE;
        d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        d.RaytracingAccelerationStructure.Location = p.sceneTlas;
        dev->CreateShaderResourceView(nullptr, &d, heapCpu(kSrvTlas));
        g.tlasBound = p.sceneTlas;
    }

    // ---- scene bounds -----------------------------------------------------
    //
    // The box is part of the network's input encoding (see bboxEncodingShift
    // above), so two rules apply:
    //   * quantise it outward to cfg.bboxSnapBlocks: a box that slides with the
    //     loaded set re-encodes the whole world every time a chunk arrives,
    //     which no amount of learning can track.  Quantised, a standing player
    //     has a bit-identical input space from frame to frame.
    //   * measure how far the encoding moved; the reset decision below uses it.
    float oldLo[3] = { 0, 0, 0 }, oldHi[3] = { 0, 0, 0 };
    for (int i = 0; i < 3; ++i) {
        oldLo[i] = g.bboxLower[i];
        oldHi[i] = g.bboxUpper[i];
    }
    const bool hadBox = g.bboxInit;
    const float snapStep = cfg.bboxSnapBlocks;
    if (p.haveSceneBounds) {
        if (!g.bboxInit) {
            for (int i = 0; i < 3; ++i) {
                g.bboxLower[i] = snapLo(p.sceneLower[i] - 1.0f, snapStep);
                g.bboxUpper[i] = snapHi(p.sceneUpper[i] + 1.0f, snapStep);
            }
            g.bboxInit = true;
        } else {
            // expand immediately (the scene must always be inside the box),
            // shrink on a timer and only when it is clearly oversized
            bool grew = false;
            for (int i = 0; i < 3; ++i) {
                const float wantLo = snapLo(p.sceneLower[i] - 1.0f, snapStep);
                const float wantHi = snapHi(p.sceneUpper[i] + 1.0f, snapStep);
                if (wantLo < g.bboxLower[i]) {
                    g.bboxLower[i] = wantLo;
                    grew = true;
                }
                if (wantHi > g.bboxUpper[i]) {
                    g.bboxUpper[i] = wantHi;
                    grew = true;
                }
            }
            const bool shrinkTick = (frame % 240) == 0;
            if (!grew && shrinkTick) {
                // Conservative on purpose: a shrink moves the encoding (and is
                // therefore a reset), so it only happens when the box is grossly
                // larger than the content - i.e. after real exploration, not
                // because the loader unloaded a few sections behind the player.
                bool oversized = false;
                for (int i = 0; i < 3; ++i) {
                    const float want = p.sceneUpper[i] - p.sceneLower[i] + 2.0f;
                    if (g.bboxUpper[i] - g.bboxLower[i] > want * 2.5f + 32.0f) {
                        oversized = true;
                    }
                }
                if (oversized) {
                    for (int i = 0; i < 3; ++i) {
                        g.bboxLower[i] = snapLo(p.sceneLower[i] - 1.0f, snapStep);
                        g.bboxUpper[i] = snapHi(p.sceneUpper[i] + 1.0f, snapStep);
                    }
                }
            }
        }
    } else if (!g.bboxInit) {
        for (int i = 0; i < 3; ++i) {
            g.bboxLower[i] = snapLo(p.cameraPos[i] - 48.0f, snapStep);
            g.bboxUpper[i] = snapHi(p.cameraPos[i] + 48.0f, snapStep);
        }
        g.bboxInit = true;
    }
    g.lastBboxShift = hadBox
        ? bboxEncodingShift(oldLo, oldHi, g.bboxLower, g.bboxUpper) : 0.0f;

    // ---- scene-change measurement (camera + sun + shared motion metric) ----
    float camDelta = 0.0f;
    if (g.prevCamValid) {
        const float dx = p.cameraPos[0] - g.prevCam[0];
        const float dy = p.cameraPos[1] - g.prevCam[1];
        const float dz = p.cameraPos[2] - g.prevCam[2];
        camDelta = std::sqrt(dx * dx + dy * dy + dz * dz);
    }
    for (int i = 0; i < 3; ++i) g.prevCam[i] = p.cameraPos[i];
    g.prevCamValid = true;
    g.lastCamDelta = camDelta;

    float sunLen = std::sqrt(p.sunDir[0] * p.sunDir[0] + p.sunDir[1] * p.sunDir[1]
        + p.sunDir[2] * p.sunDir[2]);
    if (!(sunLen > 1e-6f)) sunLen = 1.0f;
    const float sunUnit[3] = { p.sunDir[0] / sunLen, p.sunDir[1] / sunLen,
        p.sunDir[2] / sunLen };
    float sunDeg = 0.0f;
    if (g.prevSunValid) {
        float dot = g.prevSun[0] * sunUnit[0] + g.prevSun[1] * sunUnit[1]
            + g.prevSun[2] * sunUnit[2];
        dot = std::min(std::max(dot, -1.0f), 1.0f);
        sunDeg = std::acos(dot) * 57.29577951308232f;
    }
    for (int i = 0; i < 3; ++i) g.prevSun[i] = sunUnit[i];
    g.prevSunValid = true;
    g.lastSunDeg = sunDeg;

    // Same shared policy state machine every other temporal stage uses
    // (FSR 4 / frame generation / the hand denoiser), with its own history and
    // cooldown (NGX_MOTION_STAGE_NRC).  It is consulted every frame so its
    // cooldown advances in step with the rest of the frame.
    const bool motionReset = ngxDlssMotionTakeReset(NGX_MOTION_STAGE_NRC);
    g.lastMotionReset = motionReset;

    // ---- reset decision ----------------------------------------------------
    // Cache invalidation is for a genuine change of the function the cache is
    // learning, and nothing weaker: a reset throws all weights away, so firing
    // it per frame would be as destructive as resetting a TAA history per frame.
    const char* resetReason = nullptr;
    float resetDetail = 0.0f;
    // An explicitly requested reset (first frame, or a learning-rate change
    // pushed by the app) is a phase boundary and is never throttled.
    const bool explicitReset = g.resetNext;
    if (explicitReset) {
        resetReason = "init";
    } else if (g.lastBboxShift > cfg.resetBboxNorm) {
        // chunk streaming across a quantisation boundary, new dimension, or a
        // far teleport: every input moved by more than the threshold
        resetReason = "scene-box";
        resetDetail = g.lastBboxShift;
    } else if (camDelta > cfg.resetCameraBlocks) {
        resetReason = "camera-jump";
        resetDetail = camDelta;
    } else if (sunDeg > cfg.resetSunDeg) {
        // the day cycle moves ~0.005 deg/frame; only a jump this large is a
        // dimension change / time set, and it moves every target at once
        resetReason = "sun-jump";
        resetDetail = sunDeg;
    } else if (motionReset && camDelta > 4.0f) {
        // the shared motion policy fired AND the camera really translated: a
        // teleport that landed inside an unchanged box.  A fast look-around
        // produces the motion pulse but no translation, and must NOT reset.
        resetReason = "teleport(motion)";
        resetDetail = camDelta;
    }
    if (resetReason && !explicitReset && g.resets > 0
        && (frame - g.lastResetFrame) < (long long)cfg.resetCooldown) {
        // Throttle: a burst of scene changes must not turn into a per-frame
        // reset storm.  Counted and logged once every 60 suppressed events.
        g.resetSuppressed++;
        if ((g.resetSuppressed % 60) == 1) {
            giLog("reset suppressed (%s, %.4f) - only %lld frames since reset #%lld "
                  "(cooldown %d); %lld suppressed so far",
                resetReason, (double)resetDetail, frame - g.lastResetFrame,
                g.resets, cfg.resetCooldown, g.resetSuppressed);
        }
        resetReason = nullptr;
    }
    if (resetReason) {
        g.resetNext = false;
        g.trainSteps = 0;
        g.lastResetFrame = frame;
        ++g.resets;
        giLog("RESET #%lld at frame %lld: reason=%s detail=%.4f "
              "(thresholds box=%.4f cam=%.1fblk sun=%.2fdeg) | bbox=[%.0f,%.0f,%.0f]"
              "..[%.0f,%.0f,%.0f] cam=(%.1f,%.1f,%.1f) sunJump=%.3fdeg motion=%d",
            g.resets, frame, resetReason, (double)resetDetail,
            (double)cfg.resetBboxNorm, (double)cfg.resetCameraBlocks,
            (double)cfg.resetSunDeg, (double)g.bboxLower[0],
            (double)g.bboxLower[1], (double)g.bboxLower[2],
            (double)g.bboxUpper[0], (double)g.bboxUpper[1],
            (double)g.bboxUpper[2], (double)p.cameraPos[0],
            (double)p.cameraPos[1], (double)p.cameraPos[2],
            (double)sunDeg, motionReset ? 1 : 0);
    }

    // ---- learning-rate schedule -------------------------------------------
    // lr = base * 0.5^(trainedFrames / halfLife), floored at base*floor.  The
    // clock restarts at every reset, so a fresh cache explores at the base rate
    // and then settles; that is the whole point of pairing the two changes.
    float lrNow = 0.0f;
    if (cfg.learningRate > 0.0f) {
        float scale = 1.0f;
        if (cfg.lrHalfLife > 0) {
            scale = std::pow(0.5f, (float)g.trainSteps / (float)cfg.lrHalfLife);
            if (scale < cfg.lrFloor) scale = cfg.lrFloor;
        }
        lrNow = cfg.learningRate * scale;
    }

    // ---- parameters -------------------------------------------------------
    const bool doTrain = trainSamples > 0
        && ((frame % (long long)std::max(cfg.trainEvery, 1)) == 0);
    const int effectiveTrain = doTrain ? trainSamples : 0;
    if (doTrain) ++g.trainSteps;      // counts TRAINING frames since last reset
    g.lrNow = lrNow;

    {
        NrcGpuParams* w = static_cast<NrcGpuParams*>(g.paramMapped);
        std::memset(w, 0, sizeof(NrcGpuParams));
        std::memcpy(w->invViewProj, p.invViewProj, sizeof(w->invViewProj));
        w->cameraPos[0] = p.cameraPos[0];
        w->cameraPos[1] = p.cameraPos[1];
        w->cameraPos[2] = p.cameraPos[2];
        w->cameraPos[3] = 1.0f;
        float len = std::sqrt(p.sunDir[0] * p.sunDir[0] + p.sunDir[1] * p.sunDir[1]
            + p.sunDir[2] * p.sunDir[2]);
        if (!(len > 1e-6f)) len = 1.0f;
        w->sunDir[0] = p.sunDir[0] / len;
        w->sunDir[1] = p.sunDir[1] / len;
        w->sunDir[2] = p.sunDir[2] / len;
        w->sunColor[0] = 1.00f * cfg.sunStrength;
        w->sunColor[1] = 0.96f * cfg.sunStrength;
        w->sunColor[2] = 0.88f * cfg.sunStrength;
        w->skyColor[0] = 0.62f * cfg.skyStrength;
        w->skyColor[1] = 0.74f * cfg.skyStrength;
        w->skyColor[2] = 0.98f * cfg.skyStrength;
        for (int i = 0; i < 3; ++i) {
            w->boundsLower[i] = g.bboxLower[i];
            w->boundsUpper[i] = g.bboxUpper[i];
        }
        w->dims[0] = (float)p.renderW;
        w->dims[1] = (float)p.renderH;
        w->dims[2] = (float)gridW;
        w->dims[3] = (float)gridH;
        w->misc0[0] = cfg.roughness;
        w->misc0[1] = cfg.albedo;
        w->misc0[2] = (float)(frame & 0xFFFFFFll);   // exact in float32
        w->misc0[3] = cfg.maxRayDist;
        w->misc1[0] = (float)gridCount;
        w->misc1[1] = (float)holdout;
        w->misc1[2] = (float)effectiveTrain;
        w->misc1[3] = (float)(((frame * (long long)std::max(trainSamples, 1))
            % (long long)std::max(gridCount, 1)) & 0xFFFFFFll);
        w->misc2[0] = cfg.normalOffset;
        w->misc2[1] = cfg.maxRadiance;
        w->misc2[2] = (float)(((frame / std::max(cfg.holdoutEpoch, 1)) * 2654435761ull)
            & 0xFFFFFFull);
        w->misc2[3] = doTrain ? 1.0f : 0.0f;
        // ---- Stage D2 (GI composite) ------------------------------------
        w->misc3[0] = std::min(std::max(cfg.giFraction, 0.0f), 1.0f);
        w->misc3[1] = std::max(cfg.giMaskDepth, 1e-5f);
        w->misc3[2] = std::min(std::max(cfg.giMaskNormal, 0.0f), 0.999f);
        w->misc3[3] = std::max(cfg.displayGamma, 1.0f);
        w->misc4[0] = std::max(cfg.gain, 0.0f);
        w->misc4[1] = std::min(std::max(cfg.albedoPrior, 0.02f), 1.0f);
        w->misc4[2] = (float)std::min(std::max(cfg.debugView, 0), 9);
        // The illuminant the calibration measured on the PREVIOUS frame.  Using
        // it here and in NrcGiCalib keeps the two passes consistent, which is
        // what makes "mean added == mean removed" exact rather than approximate.
        w->misc4[3] = g.calKAmb;
        w->misc5[0] = g.calKSun;
        w->misc5[1] = g.calRatio;
        w->misc5[2] = g.calValid ? 1.0f : 0.0f;
        w->misc5[3] = 0.0f;

        // ---- local block lights (rtx_lights, Remix port phase 1) ----------
        // Send the 8 strongest nearby lights to the NRC target radiance estimator.
        // Also rebuild the Horizon-style candidate grid so the radiance pass (and
        // future per-cell gathers) can read cells instead of the flat list.
        int activeLights = 0;
        int gridEntries = 0;
        if (dx12mc::gRtxLightsNativeEnabled && dx12mc::gRtxLightCount > 0) {
            gridEntries = dx12mc::rtxLightsBuildGrid(
                p.cameraPos[0], p.cameraPos[1], p.cameraPos[2]);
            constexpr int kTake = 8;
            int chosen[kTake] = {};
            float chosenDist[kTake] = {};
            float chosenInt[kTake] = {};
            int n = 0;
            const float* src = dx12mc::gRtxLightData;
            for (int li = 0; li < dx12mc::gRtxLightCount; ++li) {
                const float* d = src + li * dx12mc::kRtxFloatsPerLight;
                const float dx = d[0] - p.cameraPos[0];
                const float dy = d[1] - p.cameraPos[1];
                const float dz = d[2] - p.cameraPos[2];
                const float dist2 = dx * dx + dy * dy + dz * dz;
                const float inten = d[6];
                // Rank by emitted intensity first (a torch beats a candle), then
                // by distance: the 8-light budget should carry the strongest
                // visible sources, not merely the nearest ones.
                int at = n;
                while (at > 0 && (chosenInt[at - 1] < inten
                    || (chosenInt[at - 1] == inten && chosenDist[at - 1] > dist2))) --at;
                if (at >= kTake) continue;
                const int move = std::min(n, kTake - 1) - at;
                for (int k = move; k > 0; --k) {
                    chosen[at + k] = chosen[at + k - 1];
                    chosenDist[at + k] = chosenDist[at + k - 1];
                    chosenInt[at + k] = chosenInt[at + k - 1];
                }
                chosen[at] = li;
                chosenDist[at] = dist2;
                chosenInt[at] = inten;
                if (n < kTake) ++n;
            }
            for (int i = 0; i < n; ++i) {
                const float* d = src + chosen[i] * dx12mc::kRtxFloatsPerLight;
                w->lightPosRange[i][0] = d[0];
                w->lightPosRange[i][1] = d[1];
                w->lightPosRange[i][2] = d[2];
                w->lightPosRange[i][3] = d[7];   // range (blocks)
                w->lightColorInt[i][0] = d[3];
                w->lightColorInt[i][1] = d[4];
                w->lightColorInt[i][2] = d[5];
                w->lightColorInt[i][3] = d[6];   // intensity 0..1
            }
            activeLights = n;
        }
        w->lightMisc[0] = (float)activeLights;
        {
            static int sLastLocalLights = -1;
            if (activeLights != sLastLocalLights) {
                sLastLocalLights = activeLights;
                diagLogLine("[dx12-nrc-gi] local lights: n=%d of %d (rtx_lights)",
                    activeLights, dx12mc::gRtxLightCount);
            }
        }
    }

    // ---- GPU work ---------------------------------------------------------
    //
    // bindOurs() MUST be re-issued after the provider's dispatch: ffxDispatch
    // leaves ITS root signature and ITS descriptor heap bound, so a later
    // Dispatch of one of our PSOs would run against a foreign root signature,
    // read garbage as our cbuffer and write UAVs at wild indices -> GPU fault
    // (that is exactly the DEVICE_HUNG this stage produced before the fix).
    ID3D12GraphicsCommandList* l = list;
    const auto bindOurs = [&]() {
        ID3D12DescriptorHeap* heaps[] = { g.heap.Get() };
        l->SetDescriptorHeaps(1, heaps);
        l->SetComputeRootSignature(g.rootSig.Get());
        l->SetComputeRootConstantBufferView(0, g.paramBuf->GetGPUVirtualAddress());
        const D3D12_GPU_DESCRIPTOR_HANDLE base =
            g.heap->GetGPUDescriptorHandleForHeapStart();
        D3D12_GPU_DESCRIPTOR_HANDLE uav = base;
        uav.ptr += (UINT64)g.inc * kSrvCount;
        D3D12_GPU_DESCRIPTOR_HANDLE srv = base;
        l->SetComputeRootDescriptorTable(1, srv);
        l->SetComputeRootDescriptorTable(2, uav);
    };
    bindOurs();
    const auto dispatch = [&](ShaderId id, int groups) {
        l->SetPipelineState(g.pso[(int)id].Get());
        l->Dispatch((UINT)std::max(groups, 1), 1, 1);
        barrierUav(l, nullptr);
    };
    // 2D variant for the per-pixel pass (8x8 groups).
    const auto dispatch2 = [&](ShaderId id, int groupsX, int groupsY) {
        l->SetPipelineState(g.pso[(int)id].Get());
        l->Dispatch((UINT)std::max(groupsX, 1), (UINT)std::max(groupsY, 1), 1);
        barrierUav(l, nullptr);
    };

    // Bisection knob: NX_NRC_SKIP_OURS=1 records only the provider dispatch, so
    // "the provider hangs on its own" can be told apart from "our dispatches
    // disturb the provider".
    static const bool skipOurs = []() {
        char b[8] = {};
        return GetEnvironmentVariableA("NX_NRC_SKIP_OURS", b, 8) > 0 && b[0] == '1';
    }();
    const int traceCount = holdout + effectiveTrain;
    if (!g.providerBuffersPromoted) {
        g.providerBuffersPromoted = true;
        ID3D12Resource* promote[] = { g.predIn.Get(), g.predOut.Get(),
            g.trainIn.Get(), g.trainTarget.Get(), g.counters.Get() };
        for (ID3D12Resource* r : promote) {
            barrierTransition(l, r, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        }
        giLog("frame %lld: promoted the five provider buffers COMMON -> "
              "UNORDERED_ACCESS", frame);
    }
    if (!skipOurs) {
        // 1) counters + metric -> zero (explicit, so the readback shows THIS frame)
        dispatch(ShaderId::ClearCounters, 1);
        // 2) Stage A: one NrcInput per reduced-grid surface sample (+ GridGeom /
        //    GridVis for the bilateral upsampler and the albedo illuminant)
        dispatch(ShaderId::EmitGrid, ceilDiv(gridCount, 64));
        // 3) Stage A+B: hold-out (every frame) + training (training frames)
        if (traceCount > 0) {
            dispatch(ShaderId::TraceSamples, ceilDiv(traceCount, 64));
        }
    }
    // 4) Stage C: the provider: INFERENCE, plus TRAINING on training frames
    static const bool skipFfx = []() {
        char b[8] = {};
        return GetEnvironmentVariableA("NX_NRC_SKIP_FFX", b, 8) > 0 && b[0] == '1';
    }();
    if (!skipFfx) {
        ffxDispatchDescRadianceCache d{};
        d.header.type = FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE;
        d.header.pNext = nullptr;
        d.commandList = (void*)l;
        d.predictionInputs = g.ffxPredIn;
        d.predictionOutputs = g.ffxPredOut;
        d.trainInputs = g.ffxTrainIn;
        d.trainTargets = g.ffxTrainTarget;
        d.sampleCounters = g.ffxCounters;
        d.flags = FFX_RADIANCE_CACHE_DISPATCH_INFERENCE;
        if (doTrain) d.flags |= FFX_RADIANCE_CACHE_DISPATCH_TRAINING;
        static const bool noReset = []() {
            char b[8] = {};
            return GetEnvironmentVariableA("NX_NRC_NORESET", b, 8) > 0 && b[0] == '1';
        }();
        if (resetReason && !noReset) {
            d.flags |= FFX_RADIANCE_CACHE_RESET;
        }
        if (lrNow > 0.0f) {
            d.flags |= FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE;
            d.overrides.learningRate = lrNow;
        }
        volatile LONG crashed = 0;
        const uint32_t rc = dispatchGuarded(g.api.dispatch, &g.ctx, &d, &crashed);
        if (crashed) {
            err = "ffxDispatch raised a native exception (SEH)";
            return false;
        }
        if (rc != FFX_API_RETURN_OK) {
            err = std::string("ffxDispatch -> ") + returnCodeText(rc)
                + " (rc=" + std::to_string(rc) + ")";
            return false;
        }
        barrierUav(l, nullptr);
    }
    // device-removal probe: if the provider killed the device, every later
    // command in this list is silently dropped, which looks exactly like "the
    // kernels produced nothing".
    {
        const HRESULT removed = dev->GetDeviceRemovedReason();
        if (FAILED(removed)) {
            static bool loggedOnce = false;
            if (!loggedOnce) {
                loggedOnce = true;
                char b[128];
                std::snprintf(b, sizeof(b), "device removed after ffxDispatch: "
                    "hr=0x%08x", (unsigned)removed);
                err = b;
                giFailOnce(b);
                return false;
            }
        }
    }
    // The provider owns the root signature / descriptor heap until we take them
    // back.  Everything below is ours again.
    bindOurs();
    // 5) measured error (prediction vs traced target) for this frame
    if (traceCount > 0) dispatch(ShaderId::Metric, 1);
    // 6) Stage D: predictions -> reduced-res texture for the composite
    barrierTransition(l, g.predTex, g.predTexState,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    g.predTexState = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    dispatch(ShaderId::CopyPredictions, ceilDiv(gridCount, 64));
    // leave it sampleable: the composite pass binds it as an SRV
    barrierTransition(l, g.predTex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
    g.predTexState = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

    // 7) Stage D2: measured calibration, then the full-res composite terms.
    //
    //    NrcGiCalib runs BEFORE the host could use its own numbers, so it uses
    //    the illuminant measured last frame (misc4.w / misc5.x).  It writes only
    //    partial sums; the host reduces them (16 groups) and pushes kAmb / kSun /
    //    ratio into next frame's cbuffer.  One frame of lag, no shader-side
    //    reduce kernel, and the numbers land in dll-diag.log for free.
    if (d2)
    {
        barrierTransition(l, g.sceneColorBound, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        barrierTransition(l, g.giTex, g.giTexState,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        g.giTexState = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        dispatch(ShaderId::GiCalib, kCalGroups);
        dispatch2(ShaderId::GiModulate, (p.renderW + 7) / 8, (p.renderH + 7) / 8);
        barrierTransition(l, g.giTex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
        g.giTexState = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
        barrierTransition(l, g.sceneColorBound,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COMMON);
    }

    // 7) readback of counters + metric (polled, never waited on).
    // A CopyBufferRegion source must be in COPY_SOURCE, not UNORDERED_ACCESS:
    // both buffers normally sit in UNORDERED_ACCESS for the shaders, so the
    // transition has to bracket the copy or the readback silently reads stale
    // memory (that is exactly what the first run of this test did).
    if (p.queue && g.readFence) {
        barrierTransition(l, g.counters.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        barrierTransition(l, g.metricBuf.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        l->CopyBufferRegion(g.readback.Get(), 0, g.counters.Get(), 0, 16);
        l->CopyBufferRegion(g.readback.Get(), 16, g.metricBuf.Get(), 0, 64);
        // decisive evidence that the provider's dispatch really wrote: its
        // first prediction record, and our own first emitted input record.
        barrierTransition(l, g.predOut.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        l->CopyBufferRegion(g.readback.Get(), 80, g.predOut.Get(), 0, 16);
        barrierTransition(l, g.predOut.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        barrierTransition(l, g.predIn.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        l->CopyBufferRegion(g.readback.Get(), 96, g.predIn.Get(), 0, 48);
        barrierTransition(l, g.predIn.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        // Stage D2 calibration partials (the host reduces them).
        barrierTransition(l, g.giCalib.Get(), D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE);
        l->CopyBufferRegion(g.readback.Get(), 144, g.giCalib.Get(),
            (UINT)((UINT64)kCalOut * 4ull), (UINT)((UINT64)kCalGroups * kCalAcc * 4ull));
        barrierTransition(l, g.giCalib.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        barrierTransition(l, g.counters.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        barrierTransition(l, g.metricBuf.Get(), D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        ++g.readValue;
        if (SUCCEEDED(p.queue->Signal(g.readFence.Get(), g.readValue))) {
            g.readPending = true;
            g.readFrame = frame;
        }
    }
    // ---- convergence table sink -------------------------------------------
    // One line every 10 frames into dll-diag.log.  g.lastDiag is the previous
    // frame's measurement (consumed at the top of this frame), which is the
    // freshest data that exists at this point in the frame.
    if ((frame % 10) == 0 && g.lastDiag.valid) {
        const NrcGiDiag& d = g.lastDiag;
        giLog("metric f=%lld held=%.4f roll=%.4f roll_n=%d train=%.4f "
              "meanT=%.4f meanTtr=%.4f drift=%.4f drift_n=%d | lr=%.6f "
              "steps=%lld resets=%lld "
              "| epoch=%lld pos=(%.1f,%.1f,%.1f) sunY=%.3f sunJump=%.2f "
              "shift=%.4f dcam=%.2f motion=%d "
              "box=[%.0f,%.0f,%.0f..%.0f,%.0f,%.0f]",
            d.frame, (double)d.relL1Heldout, (double)d.relL1HeldoutRolling,
            d.nRolling, (double)d.relL1Train, (double)d.meanTargetHeldout,
            (double)d.meanTargetTrain, (double)d.relDriftHeldout, d.nDrift,
            (double)d.learningRate,
            g.trainSteps, g.resets, frame / (long long)std::max(cfg.holdoutEpoch, 1),
            (double)p.cameraPos[0], (double)p.cameraPos[1], (double)p.cameraPos[2],
            (double)sunUnit[1], (double)g.lastSunDeg, (double)g.lastBboxShift,
            (double)g.lastCamDelta, g.lastMotionReset ? 1 : 0,
            (double)g.bboxLower[0], (double)g.bboxLower[1], (double)g.bboxLower[2],
            (double)g.bboxUpper[0], (double)g.bboxUpper[1], (double)g.bboxUpper[2]);
    }
    // ---- GI composite sink -------------------------------------------------
    // Separate line so the `metric f=` parser above is untouched.  `term` is
    // luma(prediction * albedo) in the network's units; `scene` is the
    // linearised luma of the rendered pixel.  If the prediction behaves like GI
    // then term/scene must be LOW on flat lit ground and HIGH in shadow, on side
    // walls and in creases.  If every region reports the same ratio, the term is
    // not correlated with geometry and is not GI.
    if ((frame % 10) == 0 && g.lastDiag.valid) {
        const NrcGiDiag& d = g.lastDiag;
        giLog("gi f=%lld gain=%.2f frac=%.2f mode=%d | ratio=%.4f kAmb=%.4f "
              "kSun=%.4f n=%d | term/scene flat=%.3f/%.3f sh=%.3f/%.3f "
              "side=%.3f/%.3f corner=%.3f/%.3f | sceneLit=%.3f sceneSh=%.3f",
            d.frame, (double)cfg.gain, (double)cfg.giFraction, cfg.debugView,
            (double)d.giRatio, (double)d.giKAmb, (double)d.giKSun,
            d.giCalSamples,
            (double)d.giTermFlat, (double)d.giSceneFlat,
            (double)d.giTermShadow, (double)d.giSceneShadow,
            (double)d.giTermSide, (double)d.giSceneSide,
            (double)d.giTermCorner, (double)d.giSceneCorner,
            (double)d.giMeanSceneLit, (double)d.giMeanSceneShadow);
    }
    ++g.dispatchOk;
    return true;
}

bool nrcGiPollDiag(NrcGiDiag& out) {
    std::lock_guard<std::mutex> lk(g.mtx);
    if (!g.ready) return false;
    // The frame path already consumes one sample per frame, so this is normally
    // a no-op; it still drains a readback if frames stopped being recorded.
    consumeReadbackLocked();
    if (!g.lastDiag.valid) return false;
    out = g.lastDiag;
    return true;
}

ID3D12Resource* nrcGiPredictionTexture() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.ready ? g.predTex : nullptr;
}

int nrcGiGridWidth() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.gridW;
}

int nrcGiGridHeight() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.gridH;
}

float nrcGiIndirectGain() {
    std::lock_guard<std::mutex> lk(g.mtx);
    return g.cfg.gain;
}

void nrcGiShutdown() {
    std::lock_guard<std::mutex> lk(g.mtx);
    if (g.ctx && g.api.destroyContext) {
        g.api.destroyContext(&g.ctx, nullptr);
        g.ctx = nullptr;
    }
    g.ctxOk = false;
    g.ctxAttempted = false;
    g.prewarmStarted.store(false);
    g.prewarmFinished.store(false);
    g.resetResources();
    g.device = nullptr;
}

}  // namespace dx12mc
