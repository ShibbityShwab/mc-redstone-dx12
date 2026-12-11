// AMD FSR Ray Regeneration 1.2.1 (FSR SDK 2.4) - see fsr_ray_regeneration.h.
//
// Drives the ML denoiser in its *standalone visibility* mode over the binary
// sun-shadow mask produced by dx12_rt_scene.cpp.

#include "fsr_ray_regeneration.h"

#include <windows.h>

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <type_traits>
#include <vector>

#include <d3dcompiler.h>
#include <wrl/client.h>

// FidelityFX SDK v2.4.0 (vendored, same layout as the SDK so the header's
// relative ../../api/include/... include resolves).
#include "denoisers/include/ffx_denoiser.h"
#include "api/include/dx12/ffx_api_dx12.h"

#include "dx12_diag_log.h"
#include "dx12_device.h"
#include "ngx_dlss_render.h"
#include "rt_gbuffer.h"
#include "rt_motion_policy.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// Constant / state
// ---------------------------------------------------------------------------

// Ring size for the per-frame guide textures: one slot per command list slot so
// a frame still in flight is never rewritten.
constexpr int kSlots = 3;

// Constant roughness + material type: we have no G-buffer, so every pixel gets
// the "default material" (0/3 = 0) and a fixed mid-high roughness.
constexpr float kSynthRoughness = 0.7f;

constexpr UINT kCbBytes = 256;

std::mutex gMtx;
RtDenoiseConfig gCfg;
// Snapshot used by the prepare pass (updated by rtDenoiseSetConfig).
float gCfgDiffuseAlbedo = 0.25f;
float gCfgSpecularAlbedo = 0.04f;
float gCfgPenumbra = 2.5f;

// Env overrides, read once so a build can be A/B tested without touching the
// instance config. Documented in the header.
void applyEnvOverridesOnce() {
    static bool sDone = false;
    if (sDone) return;
    sDone = true;
    char buf[64] = {};
    if (GetEnvironmentVariableA("DX12_RT_DENOISE_SIGNAL", buf, 64) > 0) {
        const std::string s(buf);
        if (s == "ao") {
            gCfg.signal = (int)RtDenoiseSignal::AmbientOcclusion;
        } else if (s == "dominant") {
            gCfg.signal = (int)RtDenoiseSignal::DominantLight;
        } else if (s == "specular") {
            gCfg.signal = (int)RtDenoiseSignal::SpecularOcclusion;
        }
    }
    if (GetEnvironmentVariableA("DX12_RT_DENOISE_ANGULAR_RADIUS", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v > 0.0f) gCfg.angularRadius = v;
    }
    if (GetEnvironmentVariableA("DX12_RT_DENOISE_PENUMBRA", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v >= 0.0f) gCfg.penumbraPixels = v;
    }
    // Diagnostics-only: measure a residual scale bias of the radiance denoiser
    // by multiplying the resolved visibility. 1.0 is the shipped value and the
    // mathematically correct one; anything else must be justified by a
    // measured steady-state ratio and never shipped as a default.
    if (GetEnvironmentVariableA("DX12_RT_GBUF_RESOLVE_GAIN", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v > 0.0f) gCfg.gbufResolveGain = v;
    }
}

// ---------------------------------------------------------------------------
// ffx-api function table (dynamically loaded, mirrors fsr4_upscale.cpp)
// ---------------------------------------------------------------------------

struct FfxApi {
    HMODULE loader = nullptr;    // amd_fidelityfx_dx12.dll / amd_fidelityfx_loader_dx12.dll
    HMODULE denoiser = nullptr;  // amd_fidelityfx_denoiser_dx12.dll (provider module)

    PfnFfxCreateContext createContext = nullptr;
    PfnFfxDestroyContext destroyContext = nullptr;
    PfnFfxConfigure configure = nullptr;
    PfnFfxQuery query = nullptr;
    PfnFfxDispatch dispatch = nullptr;
};

FfxApi gApi;
bool gLoadTried = false;
bool gLoadFailed = false;

ffxContext gContext = nullptr;
bool gContextCreateFailed = false;
UINT gMaxRenderW = 0, gMaxRenderH = 0;
uint32_t gContextSignalFlags = 0;

bool gNeedsReset = true;
std::string gStatus = "RayRegen: not initialized";
std::string gLastDispatch;
std::string gProviderName = "(unknown)";
unsigned long long gProviderVersionId = 0;

int gFrameCounter = 0;   // denoiser frame index, owned here (must be prev + 1)
float gPrevCamPos[3] = { 0.0f, 0.0f, 0.0f };
bool gHavePrevCam = false;

// ---------------------------------------------------------------------------
// Motion-adaptive history rejection (rt_motion_policy.h)
// ---------------------------------------------------------------------------
std::mutex gMotionStMtx;               // protects the block below
RtMotionPolicyState gMotionState;      // this stage's own cooldown/latch
RtMotionEstimate gMotionEst;           // this frame's metric
RtMotionDecision gMotionDec;           // this frame's decision
RtDenoiseMotionInfo gMotionInfo;       // last frame, for status / diagnostics
long long gMotionFrames = 0;
long long gMotionResets = 0;
int gMotionNoMetricLogged = 0;
long long gSyntheticFrames = 0;   // frames whose MV capture was synthesised zero
int gSyntheticSinceReset = 0;     // cooldown counter for those forced resets
// Graduated rejection (ffxConfigure DISOCCLUSION_THRESHOLD).
float gDisoDefault = 0.0f;
bool gDisoDefaultKnown = false;
bool gDisoUsable = true;      // false once ffxConfigure/ffxQuery proves unusable
bool gDisoDisableLogged = false;
bool gTuneEnvApplied = false;
bool gGraduatedEnabled = true;
float gAppliedRelax = 1.0f;
ffxContext gRelaxCtx = nullptr;   // context gAppliedRelax was pushed to
int gRelaxLogCount = 0;

long long gFailCount = 0;
long long gDispatchCount = 0;
// Slot the most recent direct-diffuse dispatch wrote. Used only by the radiance
// readback diagnostic (rtDenoiseRadianceStats); -1 until such a dispatch ran.
int gLastGbufSlot = -1;
// CPU time of the ffxDispatch call (RR+FG interaction investigation, 2026-12-09 late).
double gRrDispatchUsSum = 0.0;
long long gRrDispatchN = 0;

// GPU timing of the whole RR chain (prepare -> ffxDispatch -> resolve), sampled once
// per ~120 dispatches into a query pool and read back on the next periodic log.
// RR+FG interaction investigation, 2026-12-09 late.
QueryPool* gRrGpuPool = nullptr;
bool gRrGpuT0Written = false;
bool gRrGpuPending = false;
double gRrGpuSumMs = 0.0;
double gRrGpuLastMs = 0.0;
long long gRrGpuN = 0;

// The GPU timing readback blocks the device for a timestamp resolve, which perturbs the
// FG present pacing it is trying to measure (a gate run caught a row at 119.7 fps when
// FG was effectively not pacing). Opt in only: set DX12_RR_GPU_TIMING=1 before launch.
static bool rrGpuTimingEnabled() {
    static int sEnabled = -1;
    if (sEnabled < 0) {
        char buf[32] = {0};
        const DWORD n = GetEnvironmentVariableA("DX12_RR_GPU_TIMING", buf, sizeof(buf));
        sEnabled = (n > 0 && buf[0] != '0') ? 1 : 0;
    }
    return sEnabled == 1;
}

static void pollRrGpuTiming() {
    if (!gRrGpuPending || !gRrGpuPool) return;
    long long v[2] = {0, 0};
    std::string e;
    if (readQueryValues(gRrGpuPool, 0, 2, v, e)) {
        const unsigned long long f = getTimestampFrequency();
        if (f > 0 && v[1] >= v[0]) {
            const double ms = (double)(v[1] - v[0]) * 1000.0 / (double)f;
            if (ms >= 0.0 && ms < 1000.0) {
                gRrGpuLastMs = ms;
                gRrGpuSumMs += ms;
                ++gRrGpuN;
            }
        }
    }
    gRrGpuPending = false;
}
bool gLoggedActive = false;

// ---------------------------------------------------------------------------
// Diagnostics: snapshot of the LAST dispatch (no GPU work)
//
// What the denoiser is given cannot be inferred from a black image: the guide
// resources, the signal and the dispatch descriptor all have to be observed.
// dispatchCore stores exactly what it bound here; rtDenoiseProbeStats() then
// reads those resources back (blocking) and reports numbers. Kept POD-ish and
// guarded by gProbeMtx because the probe is called from the tick thread while
// the dispatch happens on the render thread.
// ---------------------------------------------------------------------------
struct DispatchProbeInfo {
    bool valid = false;
    bool useGbuf = false;
    int slot = -1;
    UINT w = 0, h = 0;
    ID3D12Resource* signal = nullptr;
    ID3D12Resource* output = nullptr;
    ID3D12Resource* linearDepth = nullptr;
    ID3D12Resource* normals = nullptr;
    ID3D12Resource* motion = nullptr;
    ID3D12Resource* rawDepth = nullptr;
    uint32_t frameIndex = 0;
    uint32_t dispatchFlags = 0;
    uint32_t signalFlags = 0;
    float jitterX = 0.0f, jitterY = 0.0f;
    float dir[3] = {};
    float emission[3] = {};
    float angularRadius = 0.0f;
    float depthMin = 0.0f, depthMax = 0.0f;
    float camPos[3] = {};
    float viewRow0[4] = {};
    float projRow0[4] = {};
    float motionScale[3] = {};
    long long dispatchCount = 0;
};
DispatchProbeInfo gProbe;
std::mutex gProbeMtx;

double nowMs() {
    using clock = std::chrono::steady_clock;
    static const clock::time_point sStart = clock::now();
    return std::chrono::duration<double, std::milli>(clock::now() - sStart).count();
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
            return "provider does not support desctype";
        default: return "unknown";
    }
}

// Fail once, then every 600th failure - never spam the log, never crash.
void noteFailure(const char* what, const std::string& detail) {
    const long long n = ++gFailCount;
    if (n == 1 || (n % 600) == 0) {
        diagLogLine("rt-denoise FAILED #%lld: %s: %s", n, what, detail.c_str());
    }
}

const char* signalName(uint32_t flags) {
    switch (flags) {
        case (uint32_t)FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION:
            return "ambient-occlusion";
        case (uint32_t)FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY:
            return "dominant-light-visibility";
        case (uint32_t)FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION:
            return "specular-occlusion";
        case (uint32_t)FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE:
            return "direct-diffuse";
        default:
            return "(none)";
    }
}

// ---------------------------------------------------------------------------
// Library loading (same candidate order as FSR 4)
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
    return std::wstring(path, n).substr(0, std::wstring(path, n).find_last_of(L"\\/"));
}

std::wstring envString(const wchar_t* name) {
    wchar_t buf[MAX_PATH] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, MAX_PATH);
    if (n == 0 || n >= MAX_PATH) return std::wstring();
    return std::wstring(buf, n);
}

HMODULE loadBesideModule(const wchar_t* fileName) {
    std::vector<std::wstring> dirs;
    const std::wstring envDir = envString(L"DX12_FSR4_DLL_DIR");
    if (!envDir.empty()) dirs.push_back(envDir);
    const std::wstring modDir = moduleDirectory();
    if (!modDir.empty() && (dirs.empty() || dirs.front() != modDir)) dirs.push_back(modDir);
    for (const auto& d : dirs) {
        const std::wstring full = d + L"\\" + fileName;
        HMODULE m = LoadLibraryW(full.c_str());
        if (m) return m;
    }
    return LoadLibraryW(fileName);
}

void ffxMessageCallback(uint32_t type, const wchar_t* message) {
    char buf[1024] = {};
    if (message) {
        WideCharToMultiByte(CP_UTF8, 0, message, -1, buf, (int)sizeof(buf) - 1, nullptr,
            nullptr);
    }
    diagLogLine("rt-denoise [ffx %s]: %s",
        type == FFX_API_MESSAGE_TYPE_ERROR ? "error" : "warn", buf);
}

std::string fileVersionText(const wchar_t* path) {
    DWORD handle = 0;
    const DWORD size = GetFileVersionInfoSizeW(path, &handle);
    if (size == 0) return "(no version resource)";
    std::vector<unsigned char> block(size);
    if (!GetFileVersionInfoW(path, 0, size, block.data())) return "(unreadable)";
    VS_FIXEDFILEINFO* info = nullptr;
    UINT len = 0;
    if (!VerQueryValueW(block.data(), L"\\", (void**)&info, &len) || !info ||
        len < sizeof(VS_FIXEDFILEINFO)) {
        return "(no fixed file info)";
    }
    char buf[64];
    std::snprintf(buf, sizeof(buf), "%u.%u.%u.%u",
        (unsigned)(info->dwFileVersionMS >> 16), (unsigned)(info->dwFileVersionMS & 0xffff),
        (unsigned)(info->dwFileVersionLS >> 16), (unsigned)(info->dwFileVersionLS & 0xffff));
    return buf;
}

// Resolves the loader + provider module. Safe to call repeatedly.
bool ensureLibrary(std::string& err) {
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gApi.loader) return true;
        if (gLoadFailed || gLoadTried) {
            err = gStatus;
            return false;
        }
        gLoadTried = true;
    }

    // The SDK names the ffx-api loader amd_fidelityfx_loader_dx12.dll; the
    // already-deployed FSR 4 install uses the 1.x name amd_fidelityfx_dx12.dll
    // for the exact same binary (verified: identical SHA-256). Try both.
    HMODULE loader = loadBesideModule(L"amd_fidelityfx_dx12.dll");
    if (!loader) loader = loadBesideModule(L"amd_fidelityfx_loader_dx12.dll");
    if (!loader) {
        std::lock_guard<std::mutex> lk(gMtx);
        gLoadFailed = true;
        gStatus = "RayRegen: amd_fidelityfx_loader_dx12.dll not found next to dx12_mc.dll";
        err = gStatus;
        diagLogLine("rt-denoise: LoadLibrary(amd_fidelityfx_loader_dx12.dll) failed "
                    "(GetLastError=%lu) - denoiser disabled, raw composite stays in use",
            GetLastError());
        return false;
    }

    // Preload the provider module so the loader resolves it from OUR directory
    // instead of relying on the process search path (same trick as FSR 4).
    HMODULE denoiser = loadBesideModule(L"amd_fidelityfx_denoiser_dx12.dll");
    if (!denoiser) {
        std::lock_guard<std::mutex> lk(gMtx);
        gLoadFailed = true;
        gStatus = "RayRegen: amd_fidelityfx_denoiser_dx12.dll not found next to dx12_mc.dll";
        err = gStatus;
        diagLogLine("rt-denoise: LoadLibrary(amd_fidelityfx_denoiser_dx12.dll) failed "
                    "(GetLastError=%lu) - denoiser disabled, raw composite stays in use",
            GetLastError());
        FreeLibrary(loader);
        return false;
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
    resolve(gApi.configure, "ffxConfigure");   // optional (logging only)

    if (!ok) {
        FreeLibrary(denoiser);
        FreeLibrary(loader);
        std::lock_guard<std::mutex> lk(gMtx);
        gLoadFailed = true;
        gStatus = "RayRegen: loader is missing required ffx-api exports";
        err = gStatus;
        diagLogLine("rt-denoise: loader is missing required ffx-api exports");
        return false;
    }

    {
        std::lock_guard<std::mutex> lk(gMtx);
        gApi.loader = loader;
        gApi.denoiser = denoiser;
        gStatus = "RayRegen: AMD FidelityFX library loaded";
    }

    // Prove *which* binary is loaded: the provider DLL is version-stamped.
    wchar_t dllPath[MAX_PATH] = {};
    GetModuleFileNameW(denoiser, dllPath, MAX_PATH);
    char narrow[MAX_PATH * 2] = {};
    WideCharToMultiByte(CP_UTF8, 0, dllPath, -1, narrow, (int)sizeof(narrow) - 1, nullptr,
        nullptr);
    const std::string version = fileVersionText(dllPath);
    diagLogLine("rt-denoise: denoiser DLL loaded: %s (FileVersion=%s, expected 1.2.1)", narrow,
        version.c_str());
    diagLogLine("rt-denoise: ffx-api resolved (createContext/destroyContext/query/dispatch%s)",
        gApi.configure ? "/configure" : "");
    return true;
}

// ---------------------------------------------------------------------------
// Context lifecycle
// ---------------------------------------------------------------------------

uint32_t signalFlagsFor(int signal) {
    switch (signal) {
        case (int)RtDenoiseSignal::AmbientOcclusion:
            return (uint32_t)FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION;
        case (int)RtDenoiseSignal::DominantLight:
            return (uint32_t)FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY;
        case (int)RtDenoiseSignal::SpecularOcclusion:
        default:
            return (uint32_t)FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION;
    }
}

void destroyContextLocked() {
    if (gContext && gApi.destroyContext) {
        ffxContext ctx = gContext;
        gApi.destroyContext(&ctx, nullptr);
        gContext = nullptr;
    }
}

void logAvailableVersions(ID3D12Device* device) {
    if (!gApi.query || !device) return;
    ffxQueryDescGetVersions q{};
    q.header.type = FFX_API_QUERY_DESC_TYPE_GET_VERSIONS;
    q.createDescType = FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER;
    q.device = device;
    uint64_t count = 0;
    q.outputCount = &count;
    uint32_t rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        diagLogLine("rt-denoise: ffxQuery(GetVersions count) failed: %s (%u)",
            returnCodeText(rc), rc);
        return;
    }
    if (count == 0) {
        diagLogLine("rt-denoise: no denoiser versions reported for this device");
        return;
    }
    std::vector<uint64_t> ids(count, 0);
    std::vector<const char*> names(count, nullptr);
    q.versionIds = ids.data();
    q.versionNames = names.data();
    rc = gApi.query(nullptr, &q.header);
    if (rc != FFX_API_RETURN_OK) {
        diagLogLine("rt-denoise: ffxQuery(GetVersions ids/names) failed: %s (%u)",
            returnCodeText(rc), rc);
        return;
    }
    std::string list;
    for (size_t i = 0; i < ids.size(); ++i) {
        char item[192];
        std::snprintf(item, sizeof(item), "%s%s[id=0x%016llx]", i ? ", " : "",
            names[i] ? names[i] : "(null)", (unsigned long long)ids[i]);
        list += item;
    }
    diagLogLine("rt-denoise: available denoiser versions (%llu): %s",
        (unsigned long long)ids.size(), list.c_str());
}

void queryProviderVersionLocked(ffxContext ctx) {
    if (!gApi.query || !ctx) return;
    ffxQueryGetProviderVersion v{};
    v.header.type = FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION;
    const uint32_t rc = gApi.query(&ctx, &v.header);
    if (rc != FFX_API_RETURN_OK) {
        diagLogLine("rt-denoise: ffxQuery(GetProviderVersion) failed: %s (%u)",
            returnCodeText(rc), rc);
        return;
    }
    gProviderVersionId = v.versionId;
    gProviderName = v.versionName ? v.versionName : "(null)";
    diagLogLine("rt-denoise: provider version = '%s' (id=0x%016llx)", gProviderName.c_str(),
        gProviderVersionId);
}

// Creates (or reuses) the denoiser context for the given render size + signal.
bool ensureContext(UINT renderW, UINT renderH, uint32_t flags, std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "RayRegen: device not initialized";
        return false;
    }

    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gContext && gMaxRenderW >= renderW && gMaxRenderH >= renderH &&
            gContextSignalFlags == flags) {
            return true;
        }
        if (gContextCreateFailed) {
            err = gStatus;
            return false;
        }
    }

    // Recreating a context needs the GPU idle for the old one to be released.
    {
        bool needWait = false;
        {
            std::lock_guard<std::mutex> lk(gMtx);
            needWait = gContext != nullptr;
        }
        if (needWait) {
            std::string waitErr;
            if (!deviceWaitIdle(waitErr)) {
                err = "RayRegen: deviceWaitIdle before re-init failed: " + waitErr;
                return false;
            }
        }
    }

    std::lock_guard<std::mutex> lk(gMtx);
    if (gContext) {
        diagLogLine("rt-denoise: recreating context (max %ux%u signal=0x%x -> %ux%u signal=0x%x)",
            gMaxRenderW, gMaxRenderH, gContextSignalFlags, renderW, renderH, flags);
        destroyContextLocked();
    }

    // Route denoiser messages into the file sink (global per-effect in ffx-api).
    if (gApi.configure) {
        ffxConfigureDescGlobalDebug dbg{};
        dbg.header.type = FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG;
        dbg.header.pNext = nullptr;
        dbg.effectId = FFX_API_EFFECT_ID_DENOISER;
        dbg.fpMessage = &ffxMessageCallback;
        dbg.debugLevel = FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE;
        gApi.configure(nullptr, &dbg.header);
    }

    ffxCreateBackendDX12Desc backend{};
    backend.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12;
    backend.header.pNext = nullptr;
    backend.device = dc.device.Get();

    ffxCreateContextDescDenoiser desc{};
    desc.header.type = FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER;
    desc.version = FFX_DENOISER_VERSION;
    desc.maxRenderSize.width = std::max<UINT>(renderW, 1);
    desc.maxRenderSize.height = std::max<UINT>(renderH, 1);
    desc.signalFlags = flags;
    desc.checkerboardSignalFlags = FFX_DENOISER_SIGNAL_NONE;
    desc.flags = 0;
    {
        char vbuf[8] = {};
        if (GetEnvironmentVariableA("DX12_RT_DENOISE_VALIDATE", vbuf, 8) > 0 &&
            vbuf[0] == '1') {
            desc.flags = FFX_DENOISER_ENABLE_DEBUGGING | FFX_DENOISER_ENABLE_VALIDATION;
        }
    }
    desc.header.pNext = &backend.header;   // denoiser -> backend

    diagLogLine("rt-denoise: creating context version=%u.%u.%u maxRender=%ux%u signal=%s(0x%x)",
        FFX_DENOISER_VERSION_MAJOR, FFX_DENOISER_VERSION_MINOR, FFX_DENOISER_VERSION_PATCH,
        desc.maxRenderSize.width, desc.maxRenderSize.height, signalName(flags), flags);

    const double t0 = nowMs();
    ffxContext ctx = nullptr;
    const uint32_t rc = gApi.createContext(&ctx, &desc.header, nullptr);
    const double dt = nowMs() - t0;
    if (rc != FFX_API_RETURN_OK || !ctx) {
        gStatus = std::string("RayRegen: ffxCreateContext failed (")
            + returnCodeText(rc) + ")";
        gContextCreateFailed = true;
        err = gStatus;
        diagLogLine("rt-denoise: ffxCreateContext failed: %s (%u) after %.1f ms - denoiser "
                    "disabled, raw composite stays in use", returnCodeText(rc), rc, dt);
        return false;
    }

    gContext = ctx;
    gMaxRenderW = desc.maxRenderSize.width;
    gMaxRenderH = desc.maxRenderSize.height;
    gContextSignalFlags = flags;
    gNeedsReset = true;
    queryProviderVersionLocked(gContext);
    gStatus = "RayRegen: ready";
    diagLogLine("rt-denoise: context created in %.1f ms (signal=%s maxRender=%ux%u)",
        dt, signalName(flags), gMaxRenderW, gMaxRenderH);
    return true;
}

// ---------------------------------------------------------------------------
// GPU resources for the guide-input prepare pass
// ---------------------------------------------------------------------------

struct GuideTexture {
    ComPtr<ID3D12Resource> tex;
    UINT w = 0, h = 0;
    DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
};

struct GuideSlot {
    GuideTexture linearDepth;  // R32_FLOAT   - signed linear view depth
    GuideTexture normals;      // RGBA16F     - octa normal / roughness / material
    GuideTexture motion;       // RGBA16F     - UV motion + linear depth delta
    GuideTexture signal;       // R16_FLOAT   - noisy visibility [0,1] (legacy)
    GuideTexture denoised;     // R16_FLOAT   - denoiser output (visibility)
    GuideTexture diffuseAlbedo;  // RGBA16F   - SYNTHESISED constant (legacy)
    GuideTexture specularAlbedo; // RGBA16F   - SYNTHESISED constant (legacy)
    // Direct-diffuse route only: the radiance ring. The denoiser is dispatched with
    // FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE, so its input and output are RGBA16F
    // radiance rather than an R16F visibility mask.
    GuideTexture signalRad;    // RGBA16F     - direct-diffuse radiance (noisy)
    GuideTexture denoisedRad;  // RGBA16F     - denoised direct-diffuse radiance
};

GuideSlot gSlots[kSlots];
UINT gSlotW = 0, gSlotH = 0;
// Which guide layout the current gSlots were created for. Switching between the
// direct-diffuse route and the legacy fallback rebuilds them so the two never
// share textures by accident.
bool gSlotsGbufMode = false;

ComPtr<ID3D12RootSignature> gRootSig;
ComPtr<ID3D12PipelineState> gPipeline;
ComPtr<ID3D12DescriptorHeap> gHeap;  // 8 descriptors: 3 SRV + 4 UAV
UINT gHeapInc = 0;
constexpr UINT kSrvBase = 0;
constexpr UINT kUavBase = 3;

bool createTexture2D(ID3D12Device* dev, DXGI_FORMAT fmt, UINT w, UINT h,
    D3D12_RESOURCE_FLAGS flags, D3D12_RESOURCE_STATES initial, GuideTexture& out,
    std::string& err) {
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = std::max<UINT>(w, 1);
    desc.Height = std::max<UINT>(h, 1);
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = fmt;
    desc.SampleDesc.Count = 1;
    desc.Flags = flags;

    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_DEFAULT;
    heap.CreationNodeMask = 1;
    heap.VisibleNodeMask = 1;

    const HRESULT hr = dev->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
        initial, nullptr, IID_PPV_ARGS(out.tex.GetAddressOf()));
    if (FAILED(hr)) {
        err = "RayRegen: CreateCommittedResource(" + std::to_string(w) + "x"
            + std::to_string(h) + " fmt=" + std::to_string((int)fmt) + ") failed "
            + hrText(hr);
        return false;
    }
    out.w = desc.Width;
    out.h = desc.Height;
    out.fmt = fmt;
    return true;
}

void releaseGuideResources() {
    for (int i = 0; i < kSlots; ++i) {
        GuideSlot& s = gSlots[i];
        s.linearDepth.tex.Reset();
        s.normals.tex.Reset();
        s.motion.tex.Reset();
        s.signal.tex.Reset();
        s.denoised.tex.Reset();
        s.diffuseAlbedo.tex.Reset();
        s.specularAlbedo.tex.Reset();
        s.signalRad.tex.Reset();
        s.denoisedRad.tex.Reset();
    }
    gSlotW = 0;
    gSlotH = 0;
    gSlotsGbufMode = false;
}

// --- prepare compute shader -------------------------------------------------
//
// Turns the raw game depth (R32_FLOAT) + the existing FSR 4 camera motion
// vectors (R16G16_FLOAT) + the RT shadow mask (RGBA16F) into the resources AMD
// FSR Ray Regeneration asks for.
const char* kPrepareShader = R"(
cbuffer Params : register(b0)
{
    row_major float4x4 gCurVP;      // world -> clip (current)
    row_major float4x4 gInvVP;      // clip -> world (current)
    row_major float4x4 gPrevVP;     // world -> clip (previous)
    float4 gCameraPos;              // xyz = world camera position
    float2 gRenderSize;
    float  gRoughness;              // synthesised constant (no G-buffer)
    float  gSignalMode;             // 0 = visibility [0,1], 1 = ray hit distance
    float  gDiffuseScalar;          // synthesised (no G-buffer)
    float  gSpecularScalar;         // synthesised (no G-buffer)
    float  gPenumbraPixels;         // radius of the rotated disk tap
    float  gFramePhase;             // animated per frame so history integrates
};

Texture2D<float>   tRawDepth   : register(t0);
Texture2D<float2>  tRawMv      : register(t1);
Texture2D<float4>  tVisibility : register(t2);

RWTexture2D<float>  uLinearDepth : register(u0);
RWTexture2D<float4> uNormals     : register(u1);
RWTexture2D<float4> uMotion      : register(u2);
RWTexture2D<float>  uSignal      : register(u3);
RWTexture2D<float4> uDiffuseAlb  : register(u4);
RWTexture2D<float4> uSpecularAlb : register(u5);

float3 WorldFromPixel(int2 px, float depthValue)
{
    float2 uv = (float2(px) + 0.5) / gRenderSize;
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depthValue, 1.0);
    float4 w = mul(clip, gInvVP);
    if (abs(w.w) < 1e-7) return float3(0.0, 0.0, 0.0);
    return w.xyz / w.w;
}

// Octahedral encoding exactly as documented by AMD (denoising.md 5.3.1).
float2 NormalToOctahedronUv(float3 N)
{
    N.xy /= abs(N.x) + abs(N.y) + abs(N.z);
    float2 k = sign(N.xy);
    if (N.z < 0.0) N.xy = (1.0 - abs(N.yx)) * k;
    return N.xy * 0.5 + 0.5;
}

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{

    uint w = (uint)gRenderSize.x;
    uint h = (uint)gRenderSize.y;
    if (tid.x >= w || tid.y >= h) return;
    int2 px = int2((int)tid.x, (int)tid.y);

    float d = tRawDepth.Load(int3(px, 0));

    // Minecraft renders REVERSED-Z: the depth buffer is cleared to 0 and that
    // exact 0 is what a sky pixel (no geometry) keeps. It is NOT a distance:
    // feeding it through invVP yields the FAR-PLANE point (the projection here
    // has far = 1024), so the denoiser used to receive ~1024 blocks of "linear
    // depth" for the sky - a huge finite depth INSIDE its reprojection frustum.
    // The visible result was every sky/far texel - which is exactly the set the
    // mask marks lit - coming back as 0 from the denoiser.
    //
    // The documented way to say "no surface here" is a linear depth OUTSIDE
    // linearDepthBounds: ffx_denoiser.h @post says passthrough is enabled for
    // signal texels whose absolute linear depth is outside the bounds, and for
    // the dominant-light signal the passthrough converts the ray hit distance
    // to visibility (FP16_MAX -> 1). So sky gets depth 0, i.e. passthrough.
    const bool isSky = !(d > 1e-6);

    // --- linear depth: clip.w IS view-space z (AMD denoising.md 5.2.1) ---
    float3 P = WorldFromPixel(px, d);
    float4 curClip = mul(float4(P, 1.0), gCurVP);
    float4 prevClip = mul(float4(P, 1.0), gPrevVP);
    float linZ = isSky ? 0.0 : curClip.w;
    float prevLinZ = isSky ? 0.0 : prevClip.w;
    uLinearDepth[px] = linZ;

    // --- normals derived from depth (central differences in world space) ---
    int2 maxPx = int2((int)w - 1, (int)h - 1);
    int2 zero2 = int2(0, 0);
    int2 pxR = clamp(px + int2(1, 0), zero2, maxPx);
    int2 pxL = clamp(px - int2(1, 0), zero2, maxPx);
    int2 pxU = clamp(px + int2(0, 1), zero2, maxPx);
    int2 pxD = clamp(px - int2(0, 1), zero2, maxPx);
    float3 Pr = WorldFromPixel(pxR, tRawDepth.Load(int3(pxR, 0)));
    float3 Pl = WorldFromPixel(pxL, tRawDepth.Load(int3(pxL, 0)));
    float3 Pu = WorldFromPixel(pxU, tRawDepth.Load(int3(pxU, 0)));
    float3 Pd = WorldFromPixel(pxD, tRawDepth.Load(int3(pxD, 0)));

    float3 n = cross(Pu - Pd, Pr - Pl);
    float len = length(n);
    if (len < 1e-12) {
        n = float3(0.0, 1.0, 0.0);   // degenerate / sky: flat
    } else {
        n /= len;
        // P is camera-RELATIVE: gInvVP is inverse(projection * viewRotation)
        // (the renderer's camera-relative convention, see
        // Dx12ShaderPackRenderer's camera block). The camera therefore sits at
        // the ORIGIN, so the vector from the surface to the camera is -P.
        // Using gCameraPos here mixed camera-relative world space with the
        // absolute world camera position and flipped the normals of roughly
        // half the surfaces (ceilings, and every wall whose outward normal
        // opposed the camera's position vector) - the denoiser then treated
        // those pixels as facing away from the sun and collapsed them to 0.
        if (dot(n, -P) < 0.0) n = -n;   // always face the camera
    }
    // material type 0 (default) -> alpha = 0/3 = 0
    uNormals[px] = float4(NormalToOctahedronUv(n), gRoughness, 0.0);

    // --- motion vectors: XY reused verbatim from the FSR 4 capture, Z derived ---
    float2 mvPx = tRawMv.Load(int3(px, 0));
    uMotion[px] = float4(mvPx / gRenderSize, prevLinZ - linZ, 0.0);

    // --- noisy signal -------------------------------------------------------
    // Our RT pass traces exactly ONE ray per pixel, so the raw mask is a
    // deterministic 0/1 step. AMD's denoisers are edge-preserving and pass such
    // a step through untouched (measured). Sampling the mask at a per-pixel,
    // per-frame rotated disk offset turns the step into a stochastic visibility
    // estimate whose local mean is a soft ramp - real noise for the ML denoiser
    // to remove, resolved temporally into a stable penumbra.
    float2 jitter = float2(0.0, 0.0);
    if (gPenumbraPixels > 0.0) {
        float2 seed = (float2(px) + 0.5) * float2(0.7548776662, 0.5698402910);
        float a = frac(dot(seed, float2(1.0, 1.0)) + gFramePhase * 0.6180339887) * 6.28318530718;
        float rad = gPenumbraPixels * sqrt(frac(seed.x * 7.919 + gFramePhase * 0.4142135624));
        jitter = float2(cos(a), sin(a)) * rad;
    }
    int2 spx = clamp(px + int2(floor(jitter + 0.5)), zero2, maxPx);
    float vis = saturate(tVisibility.Load(int3(spx, 0)).r);
    uSignal[px] = (gSignalMode > 0.5) ? (vis * 65504.0) : vis;

    // Synthesised constant albedo (no G-buffer): required by the
    // dominant-light-visibility contract.
    uDiffuseAlb[px] = float4(gDiffuseScalar, gDiffuseScalar, gDiffuseScalar, 1.0);
    uSpecularAlb[px] = float4(gSpecularScalar, gSpecularScalar, gSpecularScalar, 1.0);
}
)";

// ---------------------------------------------------------------------------
// Direct-diffuse route: guide-driven DIRECT_DIFFUSE signal + resolve.
//
// The old path above builds the guides itself because there was no G-buffer.
// This one does not: it READS rt_gbuffer's textures (the same ones the hand
// denoiser reads), folds them into a direct-diffuse radiance, and lets AMD's
// denoiser run its documented radiance contract:
//
//   input   albedo * saturate(N.S) * visibility * sunStrength   (RGBA16F)
//   guides  normals/roughness/material + sqrt-encoded diffuse & specular albedo
//   output  denoised direct-diffuse radiance (RGBA16F)
//
// The composite still multiplies the world colour by a visibility factor, so a
// second tiny pass turns the denoised radiance back into visibility and writes
// it as R16_FLOAT - the exact resource the Java composite already reads.
// Nothing about the composite changed; what changed is what the denoiser was
// told the image means.
//
// The resolve is the INVERSE OF THE FORWARD MODEL, not a ratio against the
// noisy input:
//
//   forward   radiance = albedo * N.L * sun * visibility     (prepare)
//   inverse   visibility = radiance / (albedo * N.L * sun)   (resolve)
//
// The divisor is the EXPECTED LIT radiance (visibility = 1) recomputed from the
// same G-buffer guides the prepare pass used, so the albedo estimate cancels
// exactly even though it is only an estimate. Dividing by the *raw radiance*
// (the previous implementation) divides the denoiser's estimate by the single
// 1-spp sample it is replacing: wherever that sample is 0 the ratio falls back
// to the raw mask, and inside a penumbra the ratio is noise/visibility, so the
// denoised field was never actually used as a field. It is also what made the
// mapping collapse during the denoiser's warm-up: the output ramps up from
// zero while the raw input is already at full scale, so the ratio is the ramp.
// ---------------------------------------------------------------------------
const char* kGbPrepareShader = R"(
cbuffer Params : register(b0)
{
    float4 gSize;    // xy = render size, zw = 1/size
    float4 gSun;     // xyz = towards the sun (unit), w = sun radiance scale
    float4 gParams;  // x = mode (0 = prepare, 1 = resolve), y = epsilon
    float4 gPad;
};

Texture2D<float4> tNormals  : register(t0);   // octa RG, roughness B, material A
Texture2D<float4> tDiffAlb  : register(t1);   // sqrt(diffuse albedo)
Texture2D<float4> tVis      : register(t2);   // raw RT sun visibility
Texture2D<float4> tRawRad   : register(t3);   // resolve: raw radiance
Texture2D<float4> tDenRad   : register(t4);   // resolve: denoised radiance
Texture2D<float4> tRadiance : register(t6);   // radiance mode: RTGI radiance (shadowed)

RWTexture2D<float4> uRad    : register(u0);
RWTexture2D<float>  uVisOut : register(u1);

// Octahedral decode, inverse of the encode in rt_gbuffer.cpp.
float3 NormalFromOctahedronUv(float2 e)
{
    e = e * 2.0 - 1.0;
    float3 N = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-N.z);
    N.x += (N.x >= 0.0) ? -t : t;
    N.y += (N.y >= 0.0) ? -t : t;
    return normalize(N);
}

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    const uint w = (uint)gSize.x;
    const uint h = (uint)gSize.y;
    if (tid.x >= w || tid.y >= h) return;
    const int2 px = int2((int)tid.x, (int)tid.y);

    const float4 g = tNormals.Load(int3(px, 0));
    const float3 N = NormalFromOctahedronUv(g.rg);
    const float3 S = normalize(gSun.xyz);
    const float ndl = saturate(dot(N, S));

    // The guide stores sqrt(albedo) so an 8-bit format would keep precision;
    // the radiance needs the linear value.
    float3 albedo = saturate(tDiffAlb.Load(int3(px, 0)).rgb);
    albedo = albedo * albedo;

    // gParams.w = 1 selects the radiance mode: the RTGI pass already integrated
    // ALL light sources (sun cone + sky dome + block lights) into t6. The only
    // thing the DIRECT_DIFFUSE contract still needs is the same albedo
    // modulation it applies in the legacy branch, so the denoiser sees a
    // contract-correct radiance and the resolve can cancel the albedo exactly.
    const float radianceMode = gParams.w;
    float3 L;
    if (radianceMode > 0.5)
    {
        L = max(tRadiance.Load(int3(px, 0)).rgb, 0.0);
    }
    else
    {
        const float vis = saturate(tVis.Load(int3(px, 0)).x);
        L = ndl * vis * gSun.w;
    }
    uRad[px] = float4(albedo * L, 1.0);
}
)";

const char* kGbResolveShader = R"(
cbuffer Params : register(b0)
{
    float4 gSize;
    float4 gSun;     // xyz = towards the sun (unit), w = sun radiance scale
    float4 gParams;  // x = mode, y = expected-radiance epsilon, z = resolve gain
    float4 gPad;
};

Texture2D<float4> tNormals  : register(t0);   // octa RG, roughness B, material A
Texture2D<float4> tDiffAlb  : register(t1);   // sqrt(diffuse albedo)
Texture2D<float4> tVis      : register(t2);   // raw RT sun visibility (fallback)
Texture2D<float4> tDenRad   : register(t4);   // denoised direct-diffuse radiance
Texture2D<float>   tLinDepth: register(t5);   // G-buffer signed linear depth (0 = sky)
Texture2D<float4> tReference: register(t7);   // radiance mode: unshadowed reference

RWTexture2D<float> uVisOut : register(u1);

// Octahedral decode, inverse of the encode in rt_gbuffer.cpp.
float3 NormalFromOctahedronUv(float2 e)
{
    e = e * 2.0 - 1.0;
    float3 N = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-N.z);
    N.x += (N.x >= 0.0) ? -t : t;
    N.y += (N.y >= 0.0) ? -t : t;
    return normalize(N);
}

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    const uint w = (uint)gSize.x;
    const uint h = (uint)gSize.y;
    if (tid.x >= w || tid.y >= h) return;
    const int2 px = int2((int)tid.x, (int)tid.y);

    // Rebuild the EXPECTED LIT radiance exactly the way the prepare pass built
    // the input, minus the visibility term. The legacy branch uses
    // albedo*N.L*sun; radiance mode uses dot(albedo, referenceRadiance) because
    // the prepare fed albedo * (the RTGI radiance pass's shadowed radiance).
    // Either way denoised_radiance / expected is the visibility the denoiser
    // reconstructed and the albedo cancels exactly.
    const float4 g = tNormals.Load(int3(px, 0));
    const float3 N = NormalFromOctahedronUv(g.rg);
    const float3 S = normalize(gSun.xyz);
    const float ndl = saturate(dot(N, S));
    float3 albedo = saturate(tDiffAlb.Load(int3(px, 0)).rgb);
    albedo = albedo * albedo;
    const float radianceMode = gParams.w;
    float expected;
    if (radianceMode > 0.5)
    {
        const float3 refL = max(tReference.Load(int3(px, 0)).rgb, 0.0);
        expected = albedo.r * refL.r + albedo.g * refL.g + albedo.b * refL.b;
    }
    else
    {
        expected = (albedo.r + albedo.g + albedo.b) * ndl * gSun.w;
    }

    const float3 den = tDenRad.Load(int3(px, 0)).rgb;
    const float denL = den.r + den.g + den.b;

    // Facing away from the sun (or albedo 0): the forward model is not
    // invertible. Keep the raw mask so those pixels are untouched, exactly the
    // behaviour of the previous mapping in its fallback. In radiance mode the
    // raw mask is not the signal (t2 is only a placeholder there), so the safe
    // fallback is "untouched" (1.0) whenever the reference is zero.
    const float v0 = saturate(tVis.Load(int3(px, 0)).x);
    const float v = (expected > gParams.y) ? saturate(gParams.z * denL / expected)
                                           : (radianceMode > 0.5 ? 1.0 : v0);

    // Sky has no surface: the G-buffer stores the 0 linear-depth sentinel there
    // (reversed-Z depth 0), the forward model is not invertible, and the denoiser
    // output must not modulate it. Before this guard the sky picked up a noisy
    // visibility (sky patch 0.828 mean / 0.0375 std all-off -> 0.805 / 0.0670 with
    // RR on) because the estimated albedo of the bright sky made `expected` large
    // enough to take the division path. Visibility 1 = sky untouched by the
    // composite's 1 - s*(1-visibility) term.
    const float linZ = tLinDepth.Load(int3(px, 0));
    const bool isSky = !(abs(linZ) > 1e-6);
    uVisOut[px] = isSky ? 1.0 : v;
}
)";

ComPtr<ID3D12RootSignature> gRootSigGb;
ComPtr<ID3D12PipelineState> gPsoGbPrepare;
ComPtr<ID3D12PipelineState> gPsoGbResolve;
ComPtr<ID3D12DescriptorHeap> gHeapGb;
UINT gHeapGbInc = 0;
constexpr UINT kGbSrvCount = 8;   // t0..t7 (t6 radiance, t7 reference for radiance mode)
constexpr UINT kGbUavBase = kGbSrvCount;   // table offset of the UAV range == SRV count
// Descriptors owned by ONE pass: 8 SRV (t0..t7) + 2 UAV (u0,u1). The heap holds
// two such ranges (prepare = 0, resolve = 1) so recording one pass cannot change
// the descriptors the other pass reads at execution time. See the heap comment
// in ensureGbPipelines.
constexpr UINT kGbPassDescriptors = kGbSrvCount + 2;
constexpr UINT kGbPassPrepare = 0;
constexpr UINT kGbPassResolve = 1;

struct GbConstants {
    float size[4];
    float sun[4];
    float params[4];
    float pad[4];
};

bool ensureGbPipelines(std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "RayRegen: device not initialized";
        return false;
    }
    if (gPsoGbPrepare && gPsoGbResolve && gRootSigGb && gHeapGb) return true;

    if (!gRootSigGb) {
        D3D12_DESCRIPTOR_RANGE ranges[2]{};
        ranges[0].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        ranges[0].NumDescriptors = kGbSrvCount;
        ranges[0].BaseShaderRegister = 0;
        ranges[0].RegisterSpace = 0;
        ranges[0].OffsetInDescriptorsFromTableStart = 0;
        ranges[1].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
        ranges[1].NumDescriptors = 2;
        ranges[1].BaseShaderRegister = 0;
        ranges[1].RegisterSpace = 0;
        ranges[1].OffsetInDescriptorsFromTableStart = kGbUavBase;

        D3D12_ROOT_PARAMETER params[2]{};
        params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[0].Constants.ShaderRegister = 0;
        params[0].Constants.RegisterSpace = 0;
        params[0].Constants.Num32BitValues = (UINT)(sizeof(GbConstants) / 4);
        params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[1].DescriptorTable.NumDescriptorRanges = 2;
        params[1].DescriptorTable.pDescriptorRanges = ranges;
        params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

        D3D12_ROOT_SIGNATURE_DESC rsDesc{};
        rsDesc.NumParameters = 2;
        rsDesc.pParameters = params;
        rsDesc.NumStaticSamplers = 0;
        rsDesc.pStaticSamplers = nullptr;
        rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

        ComPtr<ID3DBlob> sigBlob, sigErr;
        HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
            &sigBlob, &sigErr);
        if (FAILED(hr)) {
            err = "RayRegen: serialize G-buffer root signature failed " + hrText(hr);
            return false;
        }
        hr = dc.device->CreateRootSignature(0, sigBlob->GetBufferPointer(),
            sigBlob->GetBufferSize(), IID_PPV_ARGS(gRootSigGb.GetAddressOf()));
        if (FAILED(hr)) {
            err = "RayRegen: CreateRootSignature(G-buffer) failed " + hrText(hr);
            return false;
        }
    }

    if (!gHeapGb) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // TWO disjoint ranges, one per pass. D3D12 descriptor heaps are CPU
        // memory: SetComputeRootDescriptorTable records the GPU handle, and the
        // descriptors are read when the GPU EXECUTES that dispatch. Before this
        // split the prepare pass and the resolve pass shared range 0..6, so
        // recording the resolve (which reuses index 5 for its unused u0) rewrote
        // the prepare pass's u0=signalRad descriptor before submission. The
        // prepare then wrote its radiance into slot.denoised instead of
        // slot.signalRad, the denoiser read an untouched (zero) input, and the
        // direct-diffuse path collapsed - the measured 33.9% -> 0.0% "fully lit"
        // loss. Each pass now owns kGbPassDescriptors that nothing else touches
        // in the same frame.
        hd.NumDescriptors = 2 * kGbPassDescriptors;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        const HRESULT hr = dc.device->CreateDescriptorHeap(&hd,
            IID_PPV_ARGS(gHeapGb.GetAddressOf()));
        if (FAILED(hr)) {
            err = "RayRegen: CreateDescriptorHeap(G-buffer) failed " + hrText(hr);
            return false;
        }
        gHeapGbInc = dc.device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }

    auto compile = [&](const char* src, const char* name,
                       ComPtr<ID3D12PipelineState>& pso) -> bool {
        ComPtr<ID3DBlob> cs, errBlob;
        const HRESULT hr = D3DCompile(src, std::strlen(src), name, nullptr, nullptr,
            "main", "cs_5_1", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, cs.GetAddressOf(),
            errBlob.GetAddressOf());
        if (FAILED(hr) || !cs) {
            err = std::string("RayRegen: D3DCompile(") + name + ") failed: "
                + std::string(errBlob ? (const char*)errBlob->GetBufferPointer() : "?");
            return false;
        }
        D3D12_COMPUTE_PIPELINE_STATE_DESC psoDesc{};
        psoDesc.pRootSignature = gRootSigGb.Get();
        psoDesc.CS.pShaderBytecode = cs->GetBufferPointer();
        psoDesc.CS.BytecodeLength = cs->GetBufferSize();
        const HRESULT hr2 = dc.device->CreateComputePipelineState(&psoDesc,
            IID_PPV_ARGS(pso.GetAddressOf()));
        if (FAILED(hr2)) {
            err = std::string("RayRegen: CreateComputePipelineState(") + name + ") failed "
                + hrText(hr2);
            return false;
        }
        return true;
    };
    if (!gPsoGbPrepare && !compile(kGbPrepareShader, "rt_denoise_gb_prepare.hlsl",
            gPsoGbPrepare)) {
        return false;
    }
    if (!gPsoGbResolve && !compile(kGbResolveShader, "rt_denoise_gb_resolve.hlsl",
            gPsoGbResolve)) {
        return false;
    }
    return true;
}

bool ensurePreparePipeline(std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "RayRegen: device not initialized";
        return false;
    }
    if (gPipeline && gRootSig && gHeap) return true;

    if (!gRootSig) {
        // Layout mirrors the proven compute path in dx12_device.cpp: a 32-bit
        // constants block at b0 (root constants, no constant buffer resource)
        // followed by ONE descriptor table holding [3 SRV | 4 UAV].
        D3D12_DESCRIPTOR_RANGE ranges[2]{};
        ranges[0].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        ranges[0].NumDescriptors = 3;
        ranges[0].BaseShaderRegister = 0;
        ranges[0].RegisterSpace = 0;
        ranges[0].OffsetInDescriptorsFromTableStart = 0;
        ranges[1].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
        ranges[1].NumDescriptors = 6;
        ranges[1].BaseShaderRegister = 0;
        ranges[1].RegisterSpace = 0;
        ranges[1].OffsetInDescriptorsFromTableStart = 3;

        D3D12_ROOT_PARAMETER params[2]{};
        params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[0].Constants.ShaderRegister = 0;
        params[0].Constants.RegisterSpace = 0;
        params[0].Constants.Num32BitValues = 60;   // 3x16 matrices + 12 scalars
        params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[1].DescriptorTable.NumDescriptorRanges = 2;
        params[1].DescriptorTable.pDescriptorRanges = ranges;
        params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

        D3D12_ROOT_SIGNATURE_DESC rsDesc{};
        rsDesc.NumParameters = 2;
        rsDesc.pParameters = params;
        rsDesc.NumStaticSamplers = 0;
        rsDesc.pStaticSamplers = nullptr;
        rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

        ComPtr<ID3DBlob> sigBlob, sigErr;
        HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
            &sigBlob, &sigErr);
        if (FAILED(hr)) {
            err = "RayRegen: serialize root signature failed " + hrText(hr);
            return false;
        }
        hr = dc.device->CreateRootSignature(0, sigBlob->GetBufferPointer(),
            sigBlob->GetBufferSize(), IID_PPV_ARGS(gRootSig.GetAddressOf()));
        if (FAILED(hr)) {
            err = "RayRegen: CreateRootSignature failed " + hrText(hr);
            return false;
        }
    }

    if (!gHeap) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = 12;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        const HRESULT hr = dc.device->CreateDescriptorHeap(&hd,
            IID_PPV_ARGS(gHeap.GetAddressOf()));
        if (FAILED(hr)) {
            err = "RayRegen: CreateDescriptorHeap failed " + hrText(hr);
            return false;
        }
        gHeapInc = dc.device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }

    if (!gPipeline) {
        ComPtr<ID3DBlob> cs;
        ComPtr<ID3DBlob> errBlob;
        const HRESULT hr = D3DCompile(kPrepareShader, std::strlen(kPrepareShader),
            "rt_denoise_prepare.hlsl", nullptr, nullptr, "main", "cs_5_1",
            D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, cs.GetAddressOf(), errBlob.GetAddressOf());
        if (FAILED(hr) || !cs) {
            err = "RayRegen: D3DCompile(prepare) failed: "
                + std::string(errBlob ? (const char*)errBlob->GetBufferPointer() : "?");
            return false;
        }
        D3D12_COMPUTE_PIPELINE_STATE_DESC pso{};
        pso.pRootSignature = gRootSig.Get();
        pso.CS.pShaderBytecode = cs->GetBufferPointer();
        pso.CS.BytecodeLength = cs->GetBufferSize();
        const HRESULT hr2 = dc.device->CreateComputePipelineState(&pso,
            IID_PPV_ARGS(gPipeline.GetAddressOf()));
        if (FAILED(hr2)) {
            err = "RayRegen: CreateComputePipelineState failed " + hrText(hr2);
            return false;
        }
    }

    diagLogLine("rt-denoise: prepare pipeline ready (normals from depth -> octahedral RG, "
                "synth roughness B=%.2f, material type A=0)", kSynthRoughness);
    return true;
}

bool ensureGuideResources(UINT w, UINT h, bool gbufMode, std::string& err) {
    if (!ensurePreparePipeline(err)) return false;
    if (gbufMode && !ensureGbPipelines(err)) return false;
    if (gSlotW == w && gSlotH == h && gSlotsGbufMode == gbufMode) return true;

    if (gSlotW != 0) {
        std::string waitErr;
        deviceWaitIdle(waitErr);
    }
    releaseGuideResources();

    DeviceContext& dc = deviceContextForJni();
    const D3D12_RESOURCE_FLAGS la = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    for (int i = 0; i < kSlots; ++i) {
        GuideSlot& s = gSlots[i];
        if (!createTexture2D(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.linearDepth, err) ||
            !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.normals, err) ||
            !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.motion, err) ||
            !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.signal, err) ||
            !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.denoised, err) ||
            !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.diffuseAlbedo, err) ||
            !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, la,
                D3D12_RESOURCE_STATE_COMMON, s.specularAlbedo, err)) {
            releaseGuideResources();
            return false;
        }
        if (gbufMode) {
            if (!createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, la,
                    D3D12_RESOURCE_STATE_COMMON, s.signalRad, err) ||
                !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, la,
                    D3D12_RESOURCE_STATE_COMMON, s.denoisedRad, err)) {
                releaseGuideResources();
                return false;
            }
        }
    }


    gSlotW = w;
    gSlotH = h;
    gSlotsGbufMode = gbufMode;
    diagLogLine("rt-denoise: guide resources created %ux%u x%d slots (linearDepth=R32F "
                "normals=R16G16B16A16F motion=R16G16B16A16F signal=%s denoised=%s "
                "direct-diffuse-route=%d)",
        w, h, kSlots, gbufMode ? "R16G16B16A16F(radiance)" : "R16F",
        gbufMode ? "R16G16B16A16F(radiance)" : "R16F", (int)gbufMode);
    return true;
}

// Refreshes the SRV/UAV descriptors for one slot (8 descriptors, cheap).
void writeDescriptors(GuideSlot& s, ID3D12Resource* rawDepth, ID3D12Resource* rawMv,
    ID3D12Resource* visibility) {
    DeviceContext& dc = deviceContextForJni();
    ID3D12Device* dev = dc.device.Get();
    const D3D12_CPU_DESCRIPTOR_HANDLE cpu = gHeap->GetCPUDescriptorHandleForHeapStart();
    auto at = [&](UINT index) {
        D3D12_CPU_DESCRIPTOR_HANDLE h{ cpu.ptr + (SIZE_T)gHeapInc * index };
        return h;
    };

    D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
    srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    srv.Texture2D.MipLevels = 1;
    srv.Format = DXGI_FORMAT_R32_FLOAT;
    dev->CreateShaderResourceView(rawDepth, &srv, at(kSrvBase + 0));
    srv.Format = DXGI_FORMAT_R16G16_FLOAT;
    dev->CreateShaderResourceView(rawMv, &srv, at(kSrvBase + 1));
    srv.Format = visibility ? visibility->GetDesc().Format : DXGI_FORMAT_R16G16B16A16_FLOAT;
    if (srv.Format == DXGI_FORMAT_UNKNOWN) srv.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
    dev->CreateShaderResourceView(visibility, &srv, at(kSrvBase + 2));

    D3D12_UNORDERED_ACCESS_VIEW_DESC uav{};
    uav.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    dev->CreateUnorderedAccessView(s.linearDepth.tex.Get(), nullptr, &uav, at(kUavBase + 0));
    dev->CreateUnorderedAccessView(s.normals.tex.Get(), nullptr, &uav, at(kUavBase + 1));
    dev->CreateUnorderedAccessView(s.motion.tex.Get(), nullptr, &uav, at(kUavBase + 2));
    dev->CreateUnorderedAccessView(s.signal.tex.Get(), nullptr, &uav, at(kUavBase + 3));
    dev->CreateUnorderedAccessView(s.diffuseAlbedo.tex.Get(), nullptr, &uav,
        at(kUavBase + 4));
    dev->CreateUnorderedAccessView(s.specularAlbedo.tex.Get(), nullptr, &uav,
        at(kUavBase + 5));
}

// Prepare-pass constants, laid out like the HLSL cbuffer.
struct PrepareConstants {
    float curVP[16];
    float invVP[16];
    float prevVP[16];
    float cameraPos[4];
    float renderSize[2];
    float roughness;
    float signalMode;
    float diffuseScalar;
    float specularScalar;
    float penumbraPixels;
    float framePhase;
};

// ---------------------------------------------------------------------------
// Motion-adaptive history rejection
// ---------------------------------------------------------------------------


// DX12_RT_DENOISE_MOTION_TUNE=0 turns the graduated relaxation off (hard reset
// only), for A/B runs. Read once.
void applyMotionTuneEnvOnce() {
    if (gTuneEnvApplied) return;
    gTuneEnvApplied = true;
    char buf[16] = {};
    if (GetEnvironmentVariableA("DX12_RT_DENOISE_MOTION_TUNE", buf, 16) > 0 && buf[0] == '0') {
        gGraduatedEnabled = false;
    }
    diagLogLine("rt-motion: graduated rejection %s (DX12_RT_DENOISE_MOTION_TUNE)",
        gGraduatedEnabled ? "ENABLED" : "disabled by env");
}

// Queries the backend's default disocclusion threshold once per context, so the
// graduated path scales a KNOWN default instead of guessing a value.
void queryDisocclusionDefault(ffxContext ctx) {
    if (gDisoDefaultKnown || !gDisoUsable) return;
    if (!gApi.query || !ctx) {
        gDisoUsable = false;
        return;
    }
    ffxQueryDescDenoiserGetDefaultKeyValue q{};
    q.header.type = FFX_API_QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE;
    q.header.pNext = nullptr;
    q.key = FFX_API_CONFIGURE_DENOISER_KEY_DISOCCLUSION_THRESHOLD;
    q.count = 1;
    float value = 0.0f;
    q.data = &value;
    const uint32_t rc = gApi.query(&ctx, &q.header);
    if (rc != FFX_API_RETURN_OK || !std::isfinite(value) || value <= 0.0f) {
        gDisoUsable = false;
        diagLogLine("rt-motion: ffxQuery(default disocclusion threshold) unusable "
                    "(%s, value=%.6f) - graduated rejection disabled, hard reset only",
            returnCodeText(rc), (double)value);
        return;
    }
    gDisoDefault = value;
    gDisoDefaultKnown = true;
    diagLogLine("rt-motion: backend default disocclusion threshold = %.6f", (double)value);
}

// Graduated history rejection: tighten the temporal-reprojection disocclusion
// threshold by `relax` (1.0 = backend default .. 0.5 = half the tolerance).
// Strictly better than a hard reset while the motion is only moderately fast:
// more history is rejected, but accumulation keeps running, so no noise floor
// jump. No-ops when the value would not visibly change.
void applyMotionRelaxation(ffxContext ctx, float relax) {
    if (!gGraduatedEnabled || !gApi.configure || !gDisoUsable) return;
    if (gRelaxCtx != ctx) {
        // A recreated context starts at the backend default, so our idea of the
        // applied strength is stale: force one push below.
        gRelaxCtx = ctx;
        gAppliedRelax = -1.0f;
    }
    if (!gDisoDefaultKnown) {
        queryDisocclusionDefault(ctx);
        if (!gDisoDefaultKnown) return;
    }
    float clamped = relax;
    if (!std::isfinite(clamped)) clamped = 1.0f;
    clamped = std::min(std::max(clamped, 0.5f), 1.0f);
    if (std::fabs(clamped - gAppliedRelax) < 0.02f) return;

    ffxConfigureDescDenoiserKeyValue kv{};
    kv.header.type = FFX_API_CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE;
    kv.header.pNext = nullptr;
    kv.key = FFX_API_CONFIGURE_DENOISER_KEY_DISOCCLUSION_THRESHOLD;
    kv.count = 1;
    const float value = gDisoDefault * clamped;
    kv.data = &value;
    const uint32_t rc = gApi.configure(&ctx, &kv.header);
    if (rc != FFX_API_RETURN_OK) {
        gDisoUsable = false;
        if (!gDisoDisableLogged) {
            gDisoDisableLogged = true;
            diagLogLine("rt-motion: ffxConfigure(disocclusion threshold) failed (%s) - "
                        "graduated rejection disabled, hard reset on extreme motion still active",
                returnCodeText(rc));
        }
        return;
    }
    gAppliedRelax = clamped;
    // The transition itself is worth logging a few times, then only at the
    // extremes (the per-frame value is in the rt-motion line).
    if (gRelaxLogCount < 8 || clamped <= 0.5f) {
        ++gRelaxLogCount;
        diagLogLine("rt-motion: graduated rejection disocclusion=%.6f (backend default "
                    "%.6f, strength %.2f)",
            (double)value, (double)gDisoDefault, (double)clamped);
    }
}

// Pulls this frame's metric from the motion-vector capture path.
//
// IMPORTANT: it must be the capture's matrices, not this module's camera block.
// The RT-shadow driver builds its 86-float block from `projection * viewRotation`
// (camera-RELATIVE world space, no camera translation), while the MV capture
// uses the full `projection * view` built from `viewRotation * translate(-pos)`
// (absolute world space). Only the latter reproduces the displacement that is
// actually baked into the motion-vector texture - using the camera block
// measured pure rotation and under-reported translation by the reference-plane
// distance (observed in-engine: nearest plane 132 blocks instead of 4).
RtMotionPolicyConfig motionPolicyConfig(const NgxDlssMotionSnapshot& snap) {
    RtMotionPolicyConfig cfg;
    cfg.resetPx = snap.resetPx;
    cfg.softPx = snap.softPx;
    cfg.cooldownFrames = snap.cooldownFrames;
    return cfg;
}

// Emits the tunable evidence line. Rate limited, but the frame counter makes it
// obvious the metric is computed every frame; every reset is logged at once.
void logMotionLine(const RtMotionDecision& dec, bool viaMotion, float thresholdPx,
    UINT renderW, UINT renderH) {
    std::lock_guard<std::mutex> lk(gMotionStMtx);
    ++gMotionFrames;
    gMotionInfo.viaMotion = viaMotion;
    gMotionInfo.valid = gMotionEst.valid;
    gMotionInfo.maxPx = gMotionEst.maxPx;
    gMotionInfo.p99Px = gMotionEst.p99Px;
    gMotionInfo.meanPx = gMotionEst.meanPx;
    gMotionInfo.nearestPlane = gMotionEst.nearestPlane;
    gMotionInfo.samples = gMotionEst.samples;
    gMotionInfo.planes = gMotionEst.planes;
    gMotionInfo.thresholdPx = thresholdPx;
    gMotionInfo.reset = dec.reset;
    gMotionInfo.relax = gAppliedRelax;
    gMotionInfo.frames = gMotionFrames;
    gMotionInfo.motionResets = gMotionResets;

    const bool resetNow = dec.reset;
    const bool first = (gMotionFrames == 1);
    const bool periodic = (gMotionFrames % 15) == 0;
    const bool periodicLong = (gMotionFrames % 600) == 0;
    if (!resetNow && !first && !periodic) return;

    char metric[96];
    rtMotionFormatLine(metric, (int)sizeof(metric), gMotionEst, dec);

    if (!gMotionEst.valid) {
        if (gMotionNoMetricLogged < 3) {
            ++gMotionNoMetricLogged;
            diagLogLine("rt-motion: %s frame=%lld - metric UNAVAILABLE (bad matrices / "
                        "unsupported depth convention) -> never reset on an unknown metric",
                metric, gMotionFrames);
        }
        return;
    }
    diagLogLine("rt-motion: %s frame=%lld %ux%u near=%.1fpx planes=%d samples=%d "
                "extreme=%d relax=%.2f threshold=%.1fpx resets=%lld src=capture",
        metric, gMotionFrames, renderW, renderH, (double)gMotionEst.nearestPlane,
        gMotionEst.planes, gMotionEst.samples, dec.extreme ? 1 : 0,
        (double)gAppliedRelax, (double)thresholdPx, gMotionResets);
    if (resetNow) {
        diagLogLine("rt-motion: RESET #%lld at maxPx=%.1f p99Px=%.1f (threshold %.1f px) - "
                    "denoiser history dropped for this frame",
            gMotionResets, (double)gMotionEst.maxPx, (double)gMotionEst.p99Px,
            (double)thresholdPx);
    } else if (periodicLong) {
        diagLogLine("rt-motion: summary after %lld frames: resets=%lld meanPx=%.1f p99Px=%.1f "
                    "near=%.1fpx relax=%.2f",
            gMotionFrames, gMotionResets, (double)gMotionEst.meanPx,
            (double)gMotionEst.p99Px, (double)gMotionEst.nearestPlane, (double)gAppliedRelax);
    }
}

// ---------------------------------------------------------------------------
// SEH guard: the AMD backend can AV inside D3D12Core on bad input (FSR 4 hit
// exactly that). Keep the client alive, fail one frame instead.
// Must be POD-only (MSVC C2712).
// ---------------------------------------------------------------------------
static uint32_t dispatchWithCrashGuard(ffxContext ctx, ffxDispatchDescDenoiser* desc,
    volatile LONG* crashed) {
    __try {
        return gApi.dispatch(&ctx, &desc->header);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *crashed = 1;
        return 0xFFFFFFFFu;
    }
}

// ---------------------------------------------------------------------------
// Core: prepare guide inputs + dispatch, given explicit input resources.
// Shared by the game path (inputs from the FSR 4 capture) and the self-test.
// ---------------------------------------------------------------------------
bool dispatchCore(CommandContext* ctx, ID3D12Resource* visibilityRes,
    ID3D12Resource* rawDepth, ID3D12Resource* rawMv, const RtDenoiseCamera& cam,
    float jitterX, float jitterY, UINT renderW, UINT renderH, ID3D12Resource* outRes,
    std::string& err, ID3D12Resource** outSignal = nullptr,
    ID3D12Resource** outLinearDepth = nullptr, bool syntheticMv = false,
    ID3D12Resource* radianceRes = nullptr, ID3D12Resource* referenceRes = nullptr) {
    if (!outRes) {
        err = "RayRegen: no output texture";
        return false;
    }
    if (!ctx || !ctx->listOpen || !ctx->commandList || !visibilityRes || !rawDepth ||
        !rawMv) {
        err = "RayRegen: invalid command list / guide inputs";
        return false;
    }
    if (renderW == 0 || renderH == 0) {
        err = "RayRegen: zero render size";
        return false;
    }

    int signal = 0;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        signal = gCfg.signal;
    }
    // The direct-diffuse route is automatic, not a switch. The Java driver builds
    // rt_gbuffer's guides immediately before this dispatch whenever the denoiser
    // is active (rt_denoise=1) and never otherwise, so their presence IS the
    // selection: ready -> AMD's documented DIRECT_DIFFUSE radiance contract;
    // missing (first frames, a failed build, the standalone smoke test) -> the
    // legacy dominant-light-visibility path, unchanged.
    const bool useGbuf = gbufIsReady()
        && gbufWidth() == renderW && gbufHeight() == renderH
        && gbufNormals() != nullptr && gbufDiffuseAlbedo() != nullptr
        && gbufLinearDepth() != nullptr && gbufMotion() != nullptr;
    // Radiance mode (rt_lighting=1): the prepare kernel reads the RTGI radiance
    // pass's RAW/REFERENCE pair instead of synthesising albedo*N.L*vis*sun from
    // the guides. It is still the SAME DIRECT_DIFFUSE contract and the same
    // resolve inverse, so the albedo cancels exactly as before.
    const bool radianceMode = useGbuf && radianceRes != nullptr && referenceRes != nullptr;
    const uint32_t flags = useGbuf ? (uint32_t)FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE
                                   : signalFlagsFor(signal);

    if (!ensureContext(renderW, renderH, flags, err)) return false;
    if (!ensureGuideResources(renderW, renderH, useGbuf, err)) {
        noteFailure("guide resources", err);
        return false;
    }

    ffxContext ffxCtx = nullptr;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        ffxCtx = gContext;
    }
    if (!ffxCtx) {
        err = "RayRegen: no context";
        return false;
    }

    const int slotIdx = (int)(ctx->currentListSlot % kSlots);
    GuideSlot& slot = gSlots[slotIdx];

    // Which resources the denoiser is fed. Legacy = this module's own guide
    // textures; gbuffer = rt_gbuffer's shared ones (handed straight through, no
    // copy, so every consumer truly reads the same G-buffer).
    ID3D12Resource* ffxLinearDepth = nullptr;
    ID3D12Resource* ffxNormals = nullptr;
    ID3D12Resource* ffxMotion = nullptr;
    ID3D12Resource* ffxDiffuse = nullptr;
    ID3D12Resource* ffxSpecular = nullptr;
    ID3D12Resource* ffxSignalIn = nullptr;
    ID3D12Resource* ffxSignalOut = nullptr;

    // Sun vector / radiance scale shared by the prepare and resolve kernels:
    // the resolve inverts exactly the forward model the prepare applied, so the
    // two must use bit-identical constants.
    float gcSunX = 0.0f, gcSunY = 1.0f, gcSunZ = 0.0f, gcSunW = 1.0f;
    float resolveGain = 1.0f;

    if (useGbuf) {
        // GPU timestamp start of the whole RR chain for this sampled frame (see
        // pollRrGpuTiming). One sample per ~120 dispatches keeps the readback cheap.
        {
            static int sGpuSampleTick = 0;
            if (!gRrGpuPool) {
                std::string e;
                gRrGpuPool = createQueryPool(4, e);
            }
            if (rrGpuTimingEnabled() && gRrGpuPool && !gRrGpuT0Written && (sGpuSampleTick++ % 120) == 0) {
                std::string e;
                if (writeTimestampToPool(ctx, gRrGpuPool, 0, e)) gRrGpuT0Written = true;
            }
        }
        // ---- 1a) P2 prepare: radiance from the shared G-buffer --------------
        GbConstants gc{};
        gc.size[0] = (float)renderW;
        gc.size[1] = (float)renderH;
        gc.size[2] = 1.0f / (float)renderW;
        gc.size[3] = 1.0f / (float)renderH;
        float sx = -cam.lightDirection[0];
        float sy = -cam.lightDirection[1];
        float sz = -cam.lightDirection[2];
        const float sl = std::sqrt(sx * sx + sy * sy + sz * sz);
        if (sl < 1e-6f) {
            sx = 0.0f;
            sy = 1.0f;
            sz = 0.0f;
        } else {
            sx /= sl;
            sy /= sl;
            sz /= sl;
        }
        {
            std::lock_guard<std::mutex> lk(gMtx);
            resolveGain = gCfg.gbufResolveGain > 0.0f ? gCfg.gbufResolveGain : 1.0f;
        }
        gcSunW = 1.0f;
        gcSunX = sx;
        gcSunY = sy;
        gcSunZ = sz;
        gc.sun[0] = sx;
        gc.sun[1] = sy;
        gc.sun[2] = sz;
        gc.sun[3] = gcSunW;   // sun radiance scale (linear; the resolve divides by it)
        gc.params[0] = 0.0f;   // mode: prepare
        gc.params[1] = 1e-4f;  // epsilon (resolve)
        gc.params[2] = 1.0f;
        gc.params[3] = radianceMode ? 1.0f : 0.0f;   // 1 = read the RTGI radiance pair

        ID3D12Resource* gbN = gbufNormals();
        ID3D12Resource* gbA = gbufDiffuseAlbedo();
        ID3D12Resource* gbS = gbufSpecularAlbedo();
        ID3D12Resource* gbD = gbufLinearDepth();
        ID3D12Resource* gbM = gbufMotion();

        auto gbAt = [&](UINT index) {
            return D3D12_CPU_DESCRIPTOR_HANDLE{
                gHeapGb->GetCPUDescriptorHandleForHeapStart().ptr
                + (SIZE_T)gHeapGbInc * (kGbPassPrepare * kGbPassDescriptors + index) };
        };
        DeviceContext& dcRef = deviceContextForJni();
        auto gbSrv = [&](UINT index, ID3D12Resource* res) {
            D3D12_SHADER_RESOURCE_VIEW_DESC d{};
            d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            d.Texture2D.MipLevels = 1;
            d.Format = res->GetDesc().Format;
            dcRef.device->CreateShaderResourceView(res, &d, gbAt(index));
        };
        // The UAV descriptors live in the SECOND descriptor range of the same
        // table (OffsetInDescriptorsFromTableStart = kGbUavBase). Indexing them
        // from 0 wrote them over the t0/t1 SRVs AND left the shader's u0/u1
        // descriptors unwritten, so the prepare wrote its radiance nowhere and
        // the denoiser read a zero signal (measured before the fix:
        // rt-radiance meanRaw=0.0000 coverage=0.0%).
        auto gbUav = [&](UINT index, ID3D12Resource* res) {
            D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
            d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
            dcRef.device->CreateUnorderedAccessView(res, nullptr, &d,
                gbAt(kGbUavBase + index));
        };

        // prepare bindings: t0 normals, t1 diffuse albeodo, t2 visibility,
        // t3/t4 unused (reuse two already-bound SRVs - never a resource that is
        // also a UAV in the same dispatch), t5 G-buffer linear depth (read only
        // by the resolve kernel's sky guard; bound here to keep the table dense),
        // t6/t7 the RTGI radiance/reference pair (or the albedo guide as an
        // inert placeholder outside radiance mode).
        gbSrv(0, gbN);
        gbSrv(1, gbA);
        gbSrv(2, visibilityRes);
        gbSrv(3, gbN);
        gbSrv(4, gbA);
        gbSrv(5, gbD);
        gbSrv(6, radianceMode ? radianceRes : gbA);
        gbSrv(7, radianceMode ? referenceRes : gbA);
        gbUav(0, slot.signalRad.tex.Get());
        gbUav(1, outRes);   // unused by the prepare kernel; keeps the table valid

        transitionTo(ctx, slot.signalRad.tex.Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        transitionTo(ctx, visibilityRes, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        if (radianceMode) {
            transitionTo(ctx, radianceRes, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
            transitionTo(ctx, referenceRes, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        }

        ID3D12DescriptorHeap* heapsGb[] = { gHeapGb.Get() };
        ctx->commandList->SetDescriptorHeaps(1, heapsGb);
        ctx->commandList->SetComputeRootSignature(gRootSigGb.Get());
        ctx->commandList->SetPipelineState(gPsoGbPrepare.Get());
        ctx->commandList->SetComputeRoot32BitConstants(0,
            (UINT)(sizeof(GbConstants) / 4), &gc, 0);
        ctx->commandList->SetComputeRootDescriptorTable(1,
            gHeapGb->GetGPUDescriptorHandleForHeapStart());
        ctx->commandList->Dispatch((renderW + 7) / 8, (renderH + 7) / 8, 1);
        {
            D3D12_RESOURCE_BARRIER ub{};
            ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
            ub.UAV.pResource = slot.signalRad.tex.Get();
            ctx->commandList->ResourceBarrier(1, &ub);
        }
        transitionTo(ctx, slot.signalRad.tex.Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

        ffxLinearDepth = gbD;
        ffxNormals = gbN;
        ffxMotion = gbM;
        ffxDiffuse = gbA;
        ffxSpecular = gbS;
        ffxSignalIn = slot.signalRad.tex.Get();
        ffxSignalOut = slot.denoisedRad.tex.Get();
        transitionTo(ctx, slot.denoisedRad.tex.Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        transitionTo(ctx, outRes, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    } else {
        // ---- 1b) legacy prepare: derive the guides from depth ---------------
        writeDescriptors(slot, rawDepth, rawMv, visibilityRes);

        PrepareConstants pc{};
        std::memcpy(pc.curVP, cam.viewProj, sizeof(float) * 16);
        std::memcpy(pc.invVP, cam.invViewProj, sizeof(float) * 16);
        std::memcpy(pc.prevVP, cam.prevViewProj, sizeof(float) * 16);
        pc.cameraPos[0] = cam.position[0];
        pc.cameraPos[1] = cam.position[1];
        pc.cameraPos[2] = cam.position[2];
        pc.cameraPos[3] = 1.0f;
        pc.renderSize[0] = (float)renderW;
        pc.renderSize[1] = (float)renderH;
        pc.roughness = kSynthRoughness;
        pc.signalMode = (flags == (uint32_t)FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY)
            ? 1.0f : 0.0f;
        pc.diffuseScalar = gCfgDiffuseAlbedo;
        pc.specularScalar = gCfgSpecularAlbedo;
        pc.penumbraPixels = gCfgPenumbra;
        pc.framePhase = (float)(gDispatchCount & 0xffff);

        // Guide textures live in COMMON between frames (see transitionTo's
        // model); the prepare pass writes them as UAVs, then hands them to ffx
        // as compute-read. Inside one list the tracker supplies the real prior
        // state.
        for (GuideTexture* g : { &slot.linearDepth, &slot.normals, &slot.motion,
                 &slot.signal, &slot.diffuseAlbedo, &slot.specularAlbedo }) {
            transitionTo(ctx, g->tex.Get(), D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        }
        transitionTo(ctx, visibilityRes, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);

        ID3D12DescriptorHeap* heaps[] = { gHeap.Get() };
        ctx->commandList->SetDescriptorHeaps(1, heaps);
        ctx->commandList->SetComputeRootSignature(gRootSig.Get());
        ctx->commandList->SetPipelineState(gPipeline.Get());
        ctx->commandList->SetComputeRoot32BitConstants(0, 60, &pc, 0);
        // Table base = heap start; the UAV range sits at descriptor offset 3.
        ctx->commandList->SetComputeRootDescriptorTable(1,
            gHeap->GetGPUDescriptorHandleForHeapStart());
        ctx->commandList->Dispatch((renderW + 7) / 8, (renderH + 7) / 8, 1);
        // Guarantee the guide writes are visible to the following compute reads
        // (same-list UAV -> SRV ordering, mirroring dx12_device.cpp).
        {
            D3D12_RESOURCE_BARRIER ub{};
            ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
            for (GuideTexture* g : { &slot.linearDepth, &slot.normals, &slot.motion,
                     &slot.signal, &slot.diffuseAlbedo, &slot.specularAlbedo }) {
                ub.UAV.pResource = g->tex.Get();
                ctx->commandList->ResourceBarrier(1, &ub);
            }
        }

        for (GuideTexture* g : { &slot.linearDepth, &slot.normals, &slot.motion,
                 &slot.signal, &slot.diffuseAlbedo, &slot.specularAlbedo }) {
            transitionTo(ctx, g->tex.Get(), D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        }
        transitionTo(ctx, outRes, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

        ffxLinearDepth = slot.linearDepth.tex.Get();
        ffxNormals = slot.normals.tex.Get();
        ffxMotion = slot.motion.tex.Get();
        ffxDiffuse = slot.diffuseAlbedo.tex.Get();
        ffxSpecular = slot.specularAlbedo.tex.Get();
        ffxSignalIn = slot.signal.tex.Get();
        ffxSignalOut = outRes;
    }

    // ---- 2) dispatch the denoiser -----------------------------------------
    // Diagnostic switch: stop after the prepare pass so the guide resources can
    // be inspected independently of the AMD backend.
    {
        static const bool sNoFfx = []() {
            char b[8] = {};
            return GetEnvironmentVariableA("DX12_RT_DENOISE_NOFFX", b, 8) > 0 && b[0] == '1';
        }();
        if (sNoFfx) {
            if (outSignal) *outSignal = slot.signal.tex.Get();
            if (outLinearDepth) *outLinearDepth = slot.linearDepth.tex.Get();
            diagLogLine("rt-denoise: NOFFX mode - prepare pass only (%ux%u, %ux%u groups)",
                renderW, renderH, (renderW + 7) / 8, (renderH + 7) / 8);
            return true;
        }
    }

    // ---- 2) motion-adaptive history rejection ------------------------------
    // The metric is computed EVERY frame from the camera block the caller
    // handed us, i.e. from the same matrices that produced this frame's motion
    // vectors. `dec.reset` is the only motion-driven history drop, and it is
    // throttled by the shared cooldown so a sustained fast glide cannot reset
    // every frame (which would trade a ghost for a permanently noisy image).
    float motionThreshold = 0.0f;
    RtMotionDecision dec;
    NgxDlssMotionSnapshot snap{};
    ngxDlssMotionSnapshot(snap);
    {
        const RtMotionPolicyConfig cfg = motionPolicyConfig(snap);
        motionThreshold = cfg.resetPx;
        std::lock_guard<std::mutex> lk(gMotionStMtx);
        gMotionEst = RtMotionEstimate{};
        if (snap.valid) {
            gMotionEst.valid = true;
            gMotionEst.maxPx = snap.maxPx;
            gMotionEst.p99Px = snap.p99Px;
            gMotionEst.meanPx = snap.meanPx;
            gMotionEst.nearestPlane = snap.nearestPlane;
            gMotionEst.samples = snap.samples;
            gMotionEst.planes = snap.planes;
        }
        dec = rtMotionPolicyUpdate(gMotionState, cfg, gMotionEst);
        gMotionDec = dec;
        // A synthesised (depth-only) capture writes an all-zero MV texture while
        // the camera may be moving: temporal history cannot be trusted even if
        // the metric is stale. Drop it - throttled by the same cooldown, so a
        // long fallback cannot turn into a permanently noisy image.
        if (syntheticMv) {
            const int cooldown = cfg.cooldownFrames >= 1 ? cfg.cooldownFrames : 6;
            ++gSyntheticFrames;
            if (gSyntheticSinceReset >= cooldown) {
                gSyntheticSinceReset = 0;
                dec.reset = true;
                if (gSyntheticFrames <= 2 || (gSyntheticFrames % 120) == 0) {
                    diagLogLine("rt-motion: MV capture is SYNTHESISED ZERO (#%lld) - forcing a "
                                "history drop (at most 1 per %d frames); object/camera motion "
                                "is UNKNOWN for these frames",
                        gSyntheticFrames, cooldown);
                }
            } else {
                ++gSyntheticSinceReset;
            }
        } else if (gSyntheticSinceReset != 0) {
            gSyntheticSinceReset = 0;
        }
    }

    bool reset = false;
    bool resetViaMotion = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gNeedsReset) {
            reset = true;
            gNeedsReset = false;
            gFrameCounter = 0;
        }
    }
    if (dec.reset) {
        if (!reset) {
            {
                std::lock_guard<std::mutex> lk(gMotionStMtx);
                ++gMotionResets;
            }
            resetViaMotion = true;
            // Same restart semantics the init/resize path uses: a fresh
            // sequence starts at frameIndex 0 so the backend sees a clean
            // discontinuity instead of a continued accumulation sequence.
            std::lock_guard<std::mutex> lk(gMtx);
            gFrameCounter = 0;
        }
        reset = true;
    }

    ffxDispatchDescDenoiser d{};
    d.header.type = FFX_API_DISPATCH_DESC_TYPE_DENOISER;
    d.header.pNext = nullptr;
    d.commandList = (void*)ctx->commandList;
    d.linearDepth = ffxApiGetResourceDX12(ffxLinearDepth,
        FFX_API_RESOURCE_STATE_COMPUTE_READ);
    d.motionVectors = ffxApiGetResourceDX12(ffxMotion,
        FFX_API_RESOURCE_STATE_COMPUTE_READ);
    d.normals = ffxApiGetResourceDX12(ffxNormals,
        FFX_API_RESOURCE_STATE_COMPUTE_READ);
    const bool dominant = flags == (uint32_t)FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY;
    const bool directDiffuse = flags == (uint32_t)FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE;
    if (dominant || directDiffuse) {
        // Both contracts require albedo. In gbuffer mode these are the shared
        // G-buffer albedo textures, sqrt-encoded as ffx_denoiser.h specifies;
        // the legacy path feeds its synthesised constant plane.
        d.specularAlbedo = ffxApiGetResourceDX12(ffxSpecular,
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
        d.diffuseAlbedo = ffxApiGetResourceDX12(ffxDiffuse,
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
    } else {
        // AO / specular-occlusion do not consume albedo (ffx_denoiser.h @pre).
        d.specularAlbedo = ffxApiGetResourceDX12(nullptr,
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
        d.diffuseAlbedo = ffxApiGetResourceDX12(nullptr,
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
    }

    // Motion vectors are already in UV space (PreviousUV - CurrentUV).
    d.motionVectorScale.x = 1.0f;
    d.motionVectorScale.y = 1.0f;
    d.motionVectorScale.z = 1.0f;
    d.jitterOffsets.x = jitterX;
    d.jitterOffsets.y = jitterY;

    float prevPos[3] = { cam.position[0], cam.position[1], cam.position[2] };
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gHavePrevCam && !reset) {
            prevPos[0] = gPrevCamPos[0];
            prevPos[1] = gPrevCamPos[1];
            prevPos[2] = gPrevCamPos[2];
        }
        for (int i = 0; i < 3; ++i) gPrevCamPos[i] = cam.position[i];
        gHavePrevCam = true;
    }
    d.cameraPositionDelta.x = prevPos[0] - cam.position[0];
    d.cameraPositionDelta.y = prevPos[1] - cam.position[1];
    d.cameraPositionDelta.z = prevPos[2] - cam.position[2];

    // ffx-api wants row-major storage / row vectors, which is a direct byte copy
    // of a column-major (JOML/OpenGL) matrix - 16 contiguous floats each.
    std::memcpy(&d.view, cam.view, sizeof(float) * 16);
    std::memcpy(&d.projection, cam.projection, sizeof(float) * 16);

    // Absolute linear depth bounds; outside -> passthrough (sky, far plane).
    d.linearDepthBounds.min = 0.05f;
    d.linearDepthBounds.max = 2048.0f;
    d.renderSize.width = renderW;
    d.renderSize.height = renderH;


int frameIndex = 0;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        frameIndex = gFrameCounter++;
    }
    d.frameIndex = (uint32_t)frameIndex;
    d.flags = reset ? FFX_DENOISER_DISPATCH_RESET : 0u;
    if (dominant) {
        // Albedo is authored raw (not sqrt-encoded) on purpose: it is a
        // synthesised constant, so the extra perceptual transfer buys nothing.
        d.flags |= FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO;
    }
    // DIRECT_DIFFUSE deliberately does NOT set NON_ENCODED_ALBEDO: the G-buffer
    // stores sqrt(albedo), which is the encoding ffx_denoiser.h asks for by
    // default on a linear-format resource.

    // Chain the signal descriptor after the common dispatch desc.
    ffxDispatchDescDenoiserSpecularOcclusion spec{};
    ffxDispatchDescDenoiserAmbientOcclusion ao{};
    ffxDispatchDescDenoiserDominantLight dom{};
    ffxDispatchDescDenoiserDirectDiffuse dd{};
    ffxDispatchDescHeader* signalHeader = nullptr;
    if (directDiffuse) {
        // P2: the documented radiance contract. input/output are RGBA16F direct
        // diffuse radiance; a resolve pass turns the result back into the
        // visibility multiplier the composite consumes.
        dd.header.type = FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_DIFFUSE;
        dd.header.pNext = nullptr;
        dd.signal.input = ffxApiGetResourceDX12(ffxSignalIn,
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
        dd.signal.output = ffxApiGetResourceDX12(ffxSignalOut,
            FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
        dd.signal.checkerboardOrigin = 0;
        signalHeader = &dd.header;
    } else if (dominant) {
        // The sun: direction is (light -> surface), i.e. pointing away from the
        // sun along our sun vector; angularRadius sets the penumbra width.
        float radius = 0.00465f;   // sun
        {
            std::lock_guard<std::mutex> lk(gMtx);
            radius = gCfg.angularRadius;
        }
        dom.header.type = FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT;
        dom.header.pNext = nullptr;
        dom.signal.input = ffxApiGetResourceDX12(slot.signal.tex.Get(),
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
        dom.signal.output = ffxApiGetResourceDX12(outRes,
            FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
        dom.signal.checkerboardOrigin = 0;
        dom.direction.x = cam.lightDirection[0];
        dom.direction.y = cam.lightDirection[1];
        dom.direction.z = cam.lightDirection[2];
        dom.emission.x = 1.0f;
        dom.emission.y = 1.0f;
        dom.emission.z = 1.0f;
        dom.angularRadius = radius;
        signalHeader = &dom.header;
    } else if (flags == (uint32_t)FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION) {
        ao.header.type = FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION;
        ao.signal.input = ffxApiGetResourceDX12(slot.signal.tex.Get(),
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
        ao.signal.output = ffxApiGetResourceDX12(outRes,
            FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
        ao.signal.checkerboardOrigin = 0;
        signalHeader = &ao.header;
    } else {
        spec.header.type = FFX_API_DISPATCH_DESC_TYPE_DENOISER_SPECULAR_OCCLUSION;
        spec.signal.input = ffxApiGetResourceDX12(slot.signal.tex.Get(),
            FFX_API_RESOURCE_STATE_COMPUTE_READ);
        spec.signal.output = ffxApiGetResourceDX12(outRes,
            FFX_API_RESOURCE_STATE_UNORDERED_ACCESS);
        spec.signal.checkerboardOrigin = 0;
        signalHeader = &spec.header;
    }
    d.header.pNext = signalHeader;

    // Graduated part of the policy: reject more history while the metric is in
    // the soft band, without dropping accumulation. Must happen BEFORE the
    // dispatch (it reconfigures the same context this frame uses).
    applyMotionRelaxation(ffxCtx, dec.relax);

    const double t0 = nowMs();
    volatile LONG crashed = 0;
    const uint32_t rc = dispatchWithCrashGuard(ffxCtx, &d, &crashed);
    const double dt = nowMs() - t0;
    gRrDispatchUsSum += dt * 1000.0;
    ++gRrDispatchN;

    // The AMD backend switches descriptor heaps / root signature / PSO and
    // leaves its own state behind (on the failure path too); restore ours or
    // later draws bind to the wrong heap (centralised in dx12_device.cpp).
    rebindOwnDrawState(ctx);

    if (crashed) {
        {
            std::lock_guard<std::mutex> lk(gMtx);
            gContextCreateFailed = true;
            gStatus = "RayRegen: ffxDispatch crashed natively; denoiser disabled";
        }
        err = "RayRegen: ffxDispatch raised a native exception (D3D12Core); denoiser "
              "disabled for this process";
        noteFailure("ffxDispatch crashed natively", err);
        return false;
    }
    if (rc != FFX_API_RETURN_OK) {
        err = std::string("RayRegen: ffxDispatch failed: ") + returnCodeText(rc);
        noteFailure("ffxDispatch", err);
        return false;
    }

    if (directDiffuse) {
        // ---- 3) resolve denoised radiance -> visibility multiplier ----------
        // The composite multiplies the world colour by a visibility factor, so
        // the radiance has to come back as that factor. Dividing by the same
        // quantity that was fed in is exact, and where the raw radiance is zero
        // (no direct light) we keep the raw visibility so the pixel is untouched.
        DeviceContext& dcR = deviceContextForJni();
        auto gbAtR = [&](UINT index) {
            return D3D12_CPU_DESCRIPTOR_HANDLE{
                gHeapGb->GetCPUDescriptorHandleForHeapStart().ptr
                + (SIZE_T)gHeapGbInc * (kGbPassResolve * kGbPassDescriptors + index) };
        };
        auto srvAt = [&](UINT index, ID3D12Resource* res) {
            D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
            sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            sd.Texture2D.MipLevels = 1;
            sd.Format = res->GetDesc().Format;
            dcR.device->CreateShaderResourceView(res, &sd, gbAtR(index));
        };
        // Same table-layout correction as the prepare pass: u0/u1 are the second
        // descriptor range (OffsetInDescriptorsFromTableStart = kGbUavBase), not
        // table offsets 0/1. Writing them at 0/1 clobbered the t0/t1 SRVs and left
        // uVisOut unwritten, so the resolve never produced the visibility
        // multiplier the composite reads.
        auto uavAt = [&](UINT index, ID3D12Resource* res) {
            D3D12_UNORDERED_ACCESS_VIEW_DESC ud{};
            ud.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
            dcR.device->CreateUnorderedAccessView(res, nullptr, &ud,
                gbAtR(kGbUavBase + index));
        };
        // The resolve shader rebuilds albedo*N.L*sun from t0/t1, so it needs the
        // SAME sun vector and radiance scale the prepare pass used. It reads t4
        // (denoised radiance) and writes u1 (visibility). t2 stays bound as the
        // raw-mask fallback for pixels where the forward model is not
        // invertible; t3 keeps the descriptor table dense; t5 is the G-buffer
        // linear depth the sky guard tests (0 = sky sentinel -> visibility 1).
        srvAt(0, gbufNormals());
        srvAt(1, gbufDiffuseAlbedo());
        srvAt(2, visibilityRes);
        srvAt(3, ffxSignalIn);
        srvAt(4, ffxSignalOut);
        srvAt(5, gbufLinearDepth());
        // t6 is unused by the resolve kernel; bind the raw signal to keep the
        // table dense (same trick as t3). t7 is the unshadowed reference the
        // radiance-mode expected-radiance model divides by.
        srvAt(6, ffxSignalIn);
        srvAt(7, radianceMode ? referenceRes : gbufDiffuseAlbedo());
        uavAt(0, slot.denoised.tex.Get());
        uavAt(1, outRes);

        GbConstants gc{};
        gc.size[0] = (float)renderW;
        gc.size[1] = (float)renderH;
        gc.size[2] = 1.0f / (float)renderW;
        gc.size[3] = 1.0f / (float)renderH;
        gc.sun[0] = gcSunX;
        gc.sun[1] = gcSunY;
        gc.sun[2] = gcSunZ;
        gc.sun[3] = gcSunW;
        gc.params[0] = 1.0f;    // mode: resolve
        gc.params[1] = 1e-4f;   // expected-radiance epsilon (fallback below -> raw mask)
        gc.params[2] = resolveGain;  // 1.0 unless DX12_RT_GBUF_RESOLVE_GAIN overrides it
        gc.params[3] = radianceMode ? 1.0f : 0.0f;

        transitionTo(ctx, outRes, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        transitionTo(ctx, ffxSignalIn, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        transitionTo(ctx, ffxSignalOut, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        transitionTo(ctx, gbufLinearDepth(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        if (radianceMode) {
            transitionTo(ctx, referenceRes, D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        }

        ID3D12DescriptorHeap* heapsR[] = { gHeapGb.Get() };
        ctx->commandList->SetDescriptorHeaps(1, heapsR);
        ctx->commandList->SetComputeRootSignature(gRootSigGb.Get());
        ctx->commandList->SetPipelineState(gPsoGbResolve.Get());
        ctx->commandList->SetComputeRoot32BitConstants(0,
            (UINT)(sizeof(GbConstants) / 4), &gc, 0);
        ctx->commandList->SetComputeRootDescriptorTable(1,
            D3D12_GPU_DESCRIPTOR_HANDLE{
                gHeapGb->GetGPUDescriptorHandleForHeapStart().ptr
                + (UINT64)gHeapGbInc * (kGbPassResolve * kGbPassDescriptors) });
        ctx->commandList->Dispatch((renderW + 7) / 8, (renderH + 7) / 8, 1);
        {
            D3D12_RESOURCE_BARRIER ub{};
            ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
            ub.UAV.pResource = outRes;
            ctx->commandList->ResourceBarrier(1, &ub);
        }
        // The AMD backend switches heaps / root signature / PSO; give the
        // following passes ours back (same rationale as after ffxDispatch).
        rebindOwnDrawState(ctx);

        // GPU timestamp end of the RR chain (see the start above).
        if (gRrGpuT0Written && gRrGpuPool) {
            std::string e;
            if (writeTimestampToPool(ctx, gRrGpuPool, 1, e)) {
                gRrGpuT0Written = false;
                gRrGpuPending = true;
            }
        }

        // One-shot evidence that the resolve actually executes with the
        // radiance->visibility inverse (was silently skipped/mis-bound before).
        static bool sResolveLogged = false;
        if (!sResolveLogged) {
            sResolveLogged = true;
            diagLogLine("rt-denoise: gb-resolve first dispatch slot=%d gain=%.3f "
                        "mode=%s (v = denoisedRadiance / "
                        "(albedo*N.L*sun | dot(albedo,reference))); "
                        "skyGuard=linearDepth0->v=1", slotIdx,
                (double)resolveGain, radianceMode ? "radiance" : "sun-mask");
        }

        // Remember which ring slot holds this frame's radiance pair so the
        // readback diagnostic can measure the transfer ratio.
        {
            std::lock_guard<std::mutex> lk(gMtx);
            gLastGbufSlot = slotIdx;
        }
    }

    transitionTo(ctx, outRes, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);

    // Snapshot exactly what this dispatch was given, for the readback probe.
    {
        std::lock_guard<std::mutex> lk(gProbeMtx);
        DispatchProbeInfo& pr = gProbe;
        pr = DispatchProbeInfo{};
        pr.valid = true;
        pr.useGbuf = useGbuf;
        pr.slot = slotIdx;
        pr.w = renderW;
        pr.h = renderH;
        pr.signal = ffxSignalIn;
        pr.output = outRes;
        pr.linearDepth = ffxLinearDepth;
        pr.normals = ffxNormals;
        pr.motion = ffxMotion;
        pr.rawDepth = rawDepth;
        pr.frameIndex = d.frameIndex;
        pr.dispatchFlags = d.flags;
        pr.signalFlags = flags;
        pr.jitterX = jitterX;
        pr.jitterY = jitterY;
        pr.dir[0] = dom.direction.x;
        pr.dir[1] = dom.direction.y;
        pr.dir[2] = dom.direction.z;
        pr.emission[0] = dom.emission.x;
        pr.emission[1] = dom.emission.y;
        pr.emission[2] = dom.emission.z;
        pr.angularRadius = dom.angularRadius;
        pr.depthMin = d.linearDepthBounds.min;
        pr.depthMax = d.linearDepthBounds.max;
        pr.camPos[0] = cam.position[0];
        pr.camPos[1] = cam.position[1];
        pr.camPos[2] = cam.position[2];
        pr.viewRow0[0] = d.view.rows[0].x;
        pr.viewRow0[1] = d.view.rows[0].y;
        pr.viewRow0[2] = d.view.rows[0].z;
        pr.viewRow0[3] = d.view.rows[0].w;
        pr.projRow0[0] = d.projection.rows[0].x;
        pr.projRow0[1] = d.projection.rows[0].y;
        pr.projRow0[2] = d.projection.rows[0].z;
        pr.projRow0[3] = d.projection.rows[0].w;
        pr.motionScale[0] = d.motionVectorScale.x;
        pr.motionScale[1] = d.motionVectorScale.y;
        pr.motionScale[2] = d.motionVectorScale.z;
        pr.dispatchCount = gDispatchCount + 1;
    }

    const long long n = ++gDispatchCount;
    // Evidence line for the motion policy: metric value + reset flag, every
    // frame (15-frame cadence) and on every reset. Also feeds rtDenoiseLastMotion.
    logMotionLine(dec, resetViaMotion, motionThreshold, renderW, renderH);
    {
        std::lock_guard<std::mutex> lk(gMtx);
        char b[320];
        std::snprintf(b, sizeof(b),
            "RT denoise %s %ux%u in=%s out=%s frame=%d reset=%d motion=%.1fpx",
            signalName(flags), renderW, renderH,
            useGbuf ? "RGBA16_FLOAT(radiance)" : "R16_FLOAT(visibility)",
            useGbuf ? "R16_FLOAT(vis=rad/expectedLit)" : "R16_FLOAT(visibility)",
            frameIndex, (int)reset, (double)gMotionEst.maxPx);
        gLastDispatch = b;
        if (!gLoggedActive) {
            gLoggedActive = true;
            if (useGbuf) {
                // P1/P2 evidence: the guides are no longer re-derived here. They
                // are read from the ONE G-buffer every consumer shares, and the
                // signal is the documented direct-diffuse radiance contract.
                diagLogLine("rt-denoise: first dispatch ok (%dx%d, signal=%s, provider='%s', "
                            "%.2f ms, mode=%s) - %s | resolve=denoisedRadiance/expectedLit"
                            "[N.L*albedo*sun | dot(albedo,reference)] gain=%.3f",
                    renderW, renderH, signalName(flags),
                    gProviderName.c_str(), dt,
                    radianceMode ? "radiance" : "sun-mask",
                    gbufProvenanceLine().c_str(), (double)resolveGain);
            } else {
                diagLogLine("rt-denoise: first dispatch ok (%dx%d, signal=%s, provider='%s', "
                            "%.2f ms) - legacy path: depth+MVs REAL (FSR4 capture), "
                            "normals/roughness/material SYNTHESISED from depth",
                    renderW, renderH, signalName(flags), gProviderName.c_str(), dt);
            }
            diagLogLine("rt-denoise: DESC frame=%u reset=%u flags=0x%x signal=0x%x "
                        "jitter=(%.2f,%.2f) dir=(%.3f,%.3f,%.3f) emission=(%.2f,%.2f,%.2f) "
                        "angularRadius=%.5f depthBounds=[%.2f,%.2f] camPos=(%.2f,%.2f,%.2f) "
                        "viewRow0=(%.3f,%.3f,%.3f,%.3f) projRow0=(%.3f,%.3f,%.3f,%.3f) "
                        "motionScale=(%.2f,%.2f,%.2f) | signalRes=%p outRes=%p",
                d.frameIndex, d.flags & FFX_DENOISER_DISPATCH_RESET, d.flags, flags,
                (double)d.jitterOffsets.x, (double)d.jitterOffsets.y, (double)dom.direction.x,
                (double)dom.direction.y, (double)dom.direction.z, (double)dom.emission.x,
                (double)dom.emission.y, (double)dom.emission.z, (double)dom.angularRadius,
                (double)d.linearDepthBounds.min, (double)d.linearDepthBounds.max,
                (double)cam.position[0], (double)cam.position[1], (double)cam.position[2],
                (double)d.view.rows[0].x, (double)d.view.rows[0].y, (double)d.view.rows[0].z,
                (double)d.view.rows[0].w, (double)d.projection.rows[0].x,
                (double)d.projection.rows[0].y, (double)d.projection.rows[0].z,
                (double)d.projection.rows[0].w, (void*)ffxSignalIn, (void*)outRes);
        } else if ((n % 600) == 0) {
            pollRrGpuTiming();
            if (useGbuf) {
                diagLogLine("rt-denoise ok #%lld: in=%dx%d out=%dx%d signal=%s "
                            "depth=REAL(R32F shared) mv=REAL(camera-only) "
                            "normal=REAL* albedo=REAL*sqrt roughness=REAL material=REAL "
                            "(*depth-derived, written once into the shared G-buffer) "
                            "frame=%d reset=%d motion: maxPx=%.1f p99Px=%.1f relax=%.2f",
                    n, renderW, renderH, renderW, renderH, signalName(flags), frameIndex,
                    (int)reset, (double)gMotionEst.maxPx, (double)gMotionEst.p99Px,
                    (double)gAppliedRelax);
            } else {
                diagLogLine("rt-denoise ok #%lld: in=%dx%d out=%dx%d fmt=R16_FLOAT signal=%s "
                            "depth=REAL(%ux%u,R32F) mv=REAL(%ux%u,R16G16F) normals=SYNTH "
                            "albedo=CONST roughness=CONST material=CONST "
                            "frame=%d reset=%d motion: maxPx=%.1f p99Px=%.1f relax=%.2f",
                    n, renderW, renderH, renderW, renderH, signalName(flags), renderW,
                    renderH, renderW, renderH, frameIndex, (int)reset,
                    (double)gMotionEst.maxPx, (double)gMotionEst.p99Px,
                    (double)gAppliedRelax);
            }
            diagLogLine("rt-denoise gpu: rrChain last=%.2fms avg=%.2fms n=%lld "
                        "(prepare+ffxDispatch+resolve, sampled 1/120 frames)",
                gRrGpuLastMs, gRrGpuN > 0 ? gRrGpuSumMs / (double)gRrGpuN : 0.0, gRrGpuN);
        }
    }

    if (outSignal) {
        *outSignal = useGbuf ? slot.signalRad.tex.Get() : slot.signal.tex.Get();
    }
    if (outLinearDepth) *outLinearDepth = ffxLinearDepth;
    return true;
}

}  // namespace

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

void rtDenoiseSetConfig(const RtDenoiseConfig& cfg) {
    std::lock_guard<std::mutex> lk(gMtx);
    RtDenoiseConfig next = cfg;
    switch (cfg.signal) {
        case (int)RtDenoiseSignal::AmbientOcclusion:
        case (int)RtDenoiseSignal::DominantLight:
        case (int)RtDenoiseSignal::SpecularOcclusion:
            next.signal = cfg.signal;
            break;
        default:
            next.signal = (int)RtDenoiseSignal::DominantLight;
            break;
    }
    if (!(next.angularRadius > 0.0f)) next.angularRadius = 0.00465f;
    if (!(next.penumbraPixels >= 0.0f)) next.penumbraPixels = 2.5f;

    const bool changed = next.enabled != gCfg.enabled || next.signal != gCfg.signal ||
        next.angularRadius != gCfg.angularRadius;
    gCfg = next;
    gCfgDiffuseAlbedo = next.diffuseAlbedo;
    gCfgSpecularAlbedo = next.specularAlbedo;
    gCfgPenumbra = next.penumbraPixels;
    if (changed) {
        gNeedsReset = true;
        // A signal change needs a fresh context; a plain disable does not.
        gContextCreateFailed = false;
        diagLogLine("rt-denoise: config enabled=%d legacy-fallback-signal=%s "
                    "(direct-diffuse is automatic when the shared G-buffer is ready) "
                    "angularRadius=%.5f rad",
            (int)gCfg.enabled, signalName(signalFlagsFor(gCfg.signal)),
            gCfg.angularRadius);
    }
}

RtDenoiseConfig rtDenoiseGetConfig() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg;
}

bool rtDenoiseIsActive() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg.enabled && gContext != nullptr;
}

void rtDenoiseReset() {
    std::lock_guard<std::mutex> lk(gMtx);
    gNeedsReset = true;
    gFrameCounter = 0;
    gHavePrevCam = false;
    {
        std::lock_guard<std::mutex> mlk(gMotionStMtx);
        gMotionState = RtMotionPolicyState{};
        gMotionEst = RtMotionEstimate{};
        gMotionDec = RtMotionDecision{};
        gMotionInfo = RtDenoiseMotionInfo{};
        gSyntheticSinceReset = 0;
        // Do not assume the backend went back to its default: invalidate so the
        // next frame pushes the real value (an untouched tightened threshold
        // would silently cost image stability).
        gAppliedRelax = -1.0f;
        gRelaxCtx = nullptr;
    }
}

void rtDenoiseShutdown() {
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gContext) {
            destroyContextLocked();
        }
        gMaxRenderW = 0;
        gMaxRenderH = 0;
        gContextSignalFlags = 0;
        gContextCreateFailed = false;
        gHavePrevCam = false;
        gFrameCounter = 0;
    }
    releaseGuideResources();
    gRootSig.Reset();
    gPipeline.Reset();
    gHeap.Reset();
    // Direct-diffuse pipelines + heap.
    gRootSigGb.Reset();
    gPsoGbPrepare.Reset();
    gPsoGbResolve.Reset();
    gHeapGb.Reset();

    std::lock_guard<std::mutex> lk(gMtx);
    if (gApi.denoiser) {
        FreeLibrary(gApi.denoiser);
        gApi.denoiser = nullptr;
    }
    if (gApi.loader) {
        FreeLibrary(gApi.loader);
        gApi.loader = nullptr;
    }
    gApi.createContext = nullptr;
    gApi.destroyContext = nullptr;
    gApi.configure = nullptr;
    gApi.query = nullptr;
    gApi.dispatch = nullptr;
    gLoadTried = false;
    gLoadFailed = false;
    gStatus = "RayRegen: shut down";
}

std::string rtDenoiseStatusText() {
    std::lock_guard<std::mutex> lk(gMtx);
    char buf[320];
    std::snprintf(buf, sizeof(buf),
        "%s | signal=%s maxRender=%ux%u provider='%s' | motion maxPx=%.1f p99Px=%.1f "
        "near=%.1fpx threshold=%.1fpx resets=%lld",
        gStatus.c_str(), signalName(gContextSignalFlags), gMaxRenderW, gMaxRenderH,
        gProviderName.c_str(), (double)gMotionEst.maxPx, (double)gMotionEst.p99Px,
        (double)gMotionEst.nearestPlane, (double)gMotionInfo.thresholdPx, gMotionResets);
    return buf;
}

std::string rtDenoiseLastDispatchSummary() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gLastDispatch;
}

// ---------------------------------------------------------------------------
// P2 diagnostic: read back the radiance ring and measure the denoiser's
// transfer ratio. See fsr_ray_regeneration.h for why it exists.
// ---------------------------------------------------------------------------
namespace {

// IEEE-754 half -> float, including subnormals (the same conversion the mask
// stats use; ldexp is required because the exponent can be negative).
float halfToFloatRad(uint16_t h) {
    const uint32_t sign = (uint32_t)(h >> 15) & 0x1u;
    const uint32_t exp = (uint32_t)(h >> 10) & 0x1Fu;
    const uint32_t mant = (uint32_t)h & 0x3FFu;
    float v;
    if (exp == 0) {
        v = (float)mant * (1.0f / 16777216.0f);
    } else if (exp == 31) {
        v = 0.0f;
    } else {
        v = (1.0f + (float)mant / 1024.0f) * std::ldexp(1.0f, (int)exp - 15);
    }
    return sign ? -v : v;
}

}  // namespace

bool rtDenoiseRadianceStats(std::string& summary) {
    int slotIdx = -1;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        slotIdx = gLastGbufSlot;
    }
    if (slotIdx < 0 || slotIdx >= kSlots) {
        summary = "no direct-diffuse dispatch yet (legacy visibility path)";
        return false;
    }
    ID3D12Resource* raw = gSlots[slotIdx].signalRad.tex.Get();
    ID3D12Resource* den = gSlots[slotIdx].denoisedRad.tex.Get();
    if (!raw || !den) {
        summary = "radiance ring not allocated";
        return false;
    }
    DeviceContext& d = deviceContextForJni();
    if (!d.device || !d.queue) {
        summary = "device not initialized";
        return false;
    }
    const D3D12_RESOURCE_DESC rd = raw->GetDesc();
    const D3D12_RESOURCE_DESC dd = den->GetDesc();
    if (rd.Format != DXGI_FORMAT_R16G16B16A16_FLOAT
        || dd.Format != DXGI_FORMAT_R16G16B16A16_FLOAT) {
        summary = "radiance ring is not RGBA16_FLOAT";
        return false;
    }
    const UINT w = (UINT)rd.Width, h = rd.Height;
    if (w == 0 || h == 0 || w > 8192 || h > 8192) {
        summary = "bad radiance dimensions";
        return false;
    }
    std::string err;
    if (!deviceWaitIdle(err)) {
        summary = "deviceWaitIdle failed: " + err;
        return false;
    }

    const UINT64 rowBytes = (UINT64)w * 8u;   // 4 x half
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
    ComPtr<ID3D12Resource> staging[2];
    for (int i = 0; i < 2; ++i) {
        if (FAILED(d.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
                D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
                IID_PPV_ARGS(staging[i].GetAddressOf())))) {
            summary = "radiance staging create failed";
            return false;
        }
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
    ID3D12Resource* srcs[2] = { raw, den };
    for (int i = 0; i < 2; ++i) {
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = srcs[i];
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
        cl->ResourceBarrier(1, &b);
        D3D12_TEXTURE_COPY_LOCATION src{};
        src.pResource = srcs[i];
        src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        src.SubresourceIndex = 0;
        D3D12_TEXTURE_COPY_LOCATION dst{};
        dst.pResource = staging[i].Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        dst.PlacedFootprint.Footprint.Width = w;
        dst.PlacedFootprint.Footprint.Height = h;
        dst.PlacedFootprint.Footprint.Depth = 1;
        dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch;
        cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
        cl->ResourceBarrier(1, &b);
    }
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    d.queue->ExecuteCommandLists(1, lists);
    const UINT64 fv = ++d.queueFenceValue;
    if (FAILED(d.queue->Signal(d.queueFence.Get(), fv))
        || !waitForQueueFenceValue(fv, 10'000'000'000ULL, err)) {
        summary = "radiance readback fence failed: " + err;
        return false;
    }

    const size_t n = (size_t)w * (size_t)h;
    std::vector<float> rawSum(n, 0.0f), denSum(n, 0.0f);
    for (int i = 0; i < 2; ++i) {
        void* ptr = nullptr;
        if (FAILED(staging[i]->Map(0, nullptr, &ptr))) {
            summary = "radiance Map failed";
            return false;
        }
        const uint8_t* base = (const uint8_t*)ptr;
        std::vector<float>& out = (i == 0) ? rawSum : denSum;
        for (UINT y = 0; y < h; ++y) {
            const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch);
            for (UINT x = 0; x < w; ++x) {
                const uint16_t* texel = row + (size_t)x * 4u;
                float s = halfToFloatRad(texel[0]) + halfToFloatRad(texel[1])
                    + halfToFloatRad(texel[2]);
                if (!(s >= 0.0f)) s = 0.0f;
                out[(size_t)y * w + x] = s;
            }
        }
        staging[i]->Unmap(0, nullptr);
    }

    double sumRaw = 0.0, sumDen = 0.0;
    double maxRaw = 0.0, maxDen = 0.0;
    long long covered = 0;        // pixels with direct light in the input
    long long ratioCount = 0;     // covered pixels used for mean(den/raw)
    long long closeCount = 0;     // covered pixels whose den/raw is within +-5%
    double ratioSum = 0.0;
    constexpr double kCoverEps = 1.0 / 512.0;
    for (size_t i = 0; i < n; ++i) {
        const double r = rawSum[i], dv = denSum[i];
        sumRaw += r;
        sumDen += dv;
        maxRaw = std::max(maxRaw, r);
        maxDen = std::max(maxDen, dv);
        if (r > kCoverEps) {
            ++covered;
            const double ratio = dv / r;
            ratioSum += ratio;
            ++ratioCount;
            if (ratio > 0.95 && ratio < 1.05) ++closeCount;
        }
    }
    const double meanRaw = sumRaw / (double)n;
    const double meanDen = sumDen / (double)n;
    char buf[640];
    std::snprintf(buf, sizeof(buf),
        "rt-radiance slot=%d %ux%u meanRaw=%.4f meanDen=%.4f maxRaw=%.3f maxDen=%.3f | "
        "ratio(means)=%.3f mean(den/raw)=%.3f within5%%=%.1f%% coverage=%.1f%% -> %s",
        slotIdx, w, h, meanRaw, meanDen, maxRaw, maxDen,
        meanRaw > 1e-6 ? meanDen / meanRaw : 0.0,
        ratioCount > 0 ? ratioSum / (double)ratioCount : 0.0,
        covered > 0 ? 100.0 * (double)closeCount / (double)covered : 0.0,
        n > 0 ? 100.0 * (double)covered / (double)n : 0.0,
        (meanRaw > 1e-6 && meanDen / meanRaw > 0.9 && meanDen / meanRaw < 1.1)
            ? "denoiser preserves radiance scale" : "SCALE MISMATCH/ warm-up");
    summary = buf;
    diagLogLine("rt-denoise radiance readback: slot=%d raw0=(%.4f,%.3f) den0=(%.4f,%.3f) "
                "ptrRaw=%p ptrDen=%p", slotIdx,
        (double)rawSum[0], (double)maxRaw, (double)denSum[0], (double)maxDen,
        (void*)raw, (void*)den);
    return true;
}

// ---------------------------------------------------------------------------
// Diagnostic probe: what the denoiser was given, and what it returned.
//
// Reads back (blocking, deviceWaitIdle) the exact resources the last dispatch
// bound: the signal (R16F hit distance / RGBA16F radiance), the output, and the
// depth/normal/motion guides. This is the evidence that separates "wrong input"
// from "denoiser produced zero from good input".
// ---------------------------------------------------------------------------
namespace {

// Decoded texel -> up to 4 channels.
void decodeProbeTexel(const uint8_t* row, UINT x, DXGI_FORMAT fmt, float out[4]) {
    out[0] = out[1] = out[2] = out[3] = 0.0f;
    switch (fmt) {
        case DXGI_FORMAT_R16_FLOAT: {
            out[0] = halfToFloatRad(((const uint16_t*)row)[x]);
            break;
        }
        case DXGI_FORMAT_R32_FLOAT: {
            out[0] = ((const float*)row)[x];
            break;
        }
        case DXGI_FORMAT_R16G16B16A16_FLOAT: {
            const uint16_t* t = ((const uint16_t*)row) + (size_t)x * 4u;
            for (int c = 0; c < 4; ++c) out[c] = halfToFloatRad(t[c]);
            break;
        }
        case DXGI_FORMAT_R16G16_FLOAT: {
            const uint16_t* t = ((const uint16_t*)row) + (size_t)x * 2u;
            out[0] = halfToFloatRad(t[0]);
            out[1] = halfToFloatRad(t[1]);
            break;
        }
        default: break;
    }
}

UINT probeBytesPerTexel(DXGI_FORMAT fmt) {
    switch (fmt) {
        case DXGI_FORMAT_R16_FLOAT: return 2;
        case DXGI_FORMAT_R16G16_FLOAT: return 4;
        case DXGI_FORMAT_R16G16B16A16_FLOAT: return 8;
        case DXGI_FORMAT_R32_FLOAT: return 4;
        default: return 0;
    }
}

// One-shot readback of the probe resources in ONE command list.
bool probeReadTextures(const std::vector<ID3D12Resource*>& res,
    std::vector<std::vector<float>>& decoded, UINT& w, UINT& h, std::string& errOut) {
    decoded.clear();
    DeviceContext& d = deviceContextForJni();
    if (!d.device || !d.queue) {
        errOut = "probe: device not initialized";
        return false;
    }
    if (res.empty() || !res[0]) {
        errOut = "probe: no resources";
        return false;
    }
    const D3D12_RESOURCE_DESC rd0 = res[0]->GetDesc();
    w = (UINT)rd0.Width;
    h = rd0.Height;
    if (w == 0 || h == 0 || w > 8192 || h > 8192) {
        errOut = "probe: bad dimensions";
        return false;
    }
    std::string err;
    if (!deviceWaitIdle(err)) {
        errOut = "probe: deviceWaitIdle failed: " + err;
        return false;
    }

    struct Item {
        ID3D12Resource* res = nullptr;
        DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
        UINT bytes = 0;
        UINT64 pitch = 0;
        UINT64 total = 0;
        ComPtr<ID3D12Resource> staging;
    };
    std::vector<Item> items;
    for (ID3D12Resource* r : res) {
        if (!r) continue;
        Item it;
        it.res = r;
        it.fmt = r->GetDesc().Format;
        it.bytes = probeBytesPerTexel(it.fmt);
        if (it.bytes == 0) {
            errOut = "probe: unsupported format " + std::to_string((int)it.fmt);
            return false;
        }
        if ((UINT)r->GetDesc().Width != w || r->GetDesc().Height != h) {
            errOut = "probe: guide size mismatch";
            return false;
        }
        it.pitch = ((UINT64)w * it.bytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
            & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
        it.total = it.pitch * h;
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_READBACK;
        D3D12_RESOURCE_DESC bd{};
        bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        bd.Width = it.total;
        bd.Height = 1;
        bd.DepthOrArraySize = 1;
        bd.MipLevels = 1;
        bd.SampleDesc.Count = 1;
        bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        if (FAILED(d.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
                D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
                IID_PPV_ARGS(it.staging.GetAddressOf())))) {
            errOut = "probe: staging create failed";
            return false;
        }
        items.push_back(std::move(it));
    }
    if (items.empty()) {
        errOut = "probe: nothing to read";
        return false;
    }

    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> cl;
    if (FAILED(d.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&alloc)))
        || FAILED(d.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(),
            nullptr, IID_PPV_ARGS(&cl)))) {
        errOut = "probe: command list create failed";
        return false;
    }
    for (Item& it : items) {
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = it.res;
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
        cl->ResourceBarrier(1, &b);
        D3D12_TEXTURE_COPY_LOCATION src{};
        src.pResource = it.res;
        src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        src.SubresourceIndex = 0;
        D3D12_TEXTURE_COPY_LOCATION dst{};
        dst.pResource = it.staging.Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Footprint.Format = it.fmt;
        dst.PlacedFootprint.Footprint.Width = w;
        dst.PlacedFootprint.Footprint.Height = h;
        dst.PlacedFootprint.Footprint.Depth = 1;
        dst.PlacedFootprint.Footprint.RowPitch = (UINT)it.pitch;
        cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
        cl->ResourceBarrier(1, &b);
    }
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    d.queue->ExecuteCommandLists(1, lists);
    const UINT64 fv = ++d.queueFenceValue;
    if (FAILED(d.queue->Signal(d.queueFence.Get(), fv))
        || !waitForQueueFenceValue(fv, 10'000'000'000ULL, err)) {
        errOut = "probe: readback fence failed: " + err;
        return false;
    }

    for (Item& it : items) {
        void* ptr = nullptr;
        if (FAILED(it.staging->Map(0, nullptr, &ptr))) {
            errOut = "probe: Map failed";
            return false;
        }
        std::vector<float> chans((size_t)w * h * 4u, 0.0f);
        const uint8_t* base = (const uint8_t*)ptr;
        for (UINT y = 0; y < h; ++y) {
            const uint8_t* row = base + (UINT64)y * it.pitch;
            for (UINT x = 0; x < w; ++x) {
                float v[4];
                decodeProbeTexel(row, x, it.fmt, v);
                const size_t o = ((size_t)y * w + x) * 4u;
                for (int c = 0; c < 4; ++c) chans[o + c] = v[c];
            }
        }
        it.staging->Unmap(0, nullptr);
        decoded.push_back(std::move(chans));
    }
    return true;
}

}  // namespace

bool rtDenoiseProbeStats(std::string& summary) {
    DispatchProbeInfo p;
    {
        std::lock_guard<std::mutex> lk(gProbeMtx);
        p = gProbe;
    }
    if (!p.valid) {
        summary = "probe: no dispatch yet";
        return false;
    }
    // Resource order below is fixed; nullptr entries are skipped, so decode
    // indices must be tracked the same way.
    std::vector<ID3D12Resource*> res;
    std::vector<const char*> names;
    auto add = [&](const char* n, ID3D12Resource* r) {
        if (r) {
            res.push_back(r);
            names.push_back(n);
        }
    };
    add("signal", p.signal);
    add("output", p.output);
    add("depth", p.linearDepth);
    add("normals", p.normals);
    add("motion", p.motion);
    add("rawDepth", p.rawDepth);
    std::vector<std::vector<float>> dec;
    UINT w = 0, h = 0;
    std::string err;
    if (!probeReadTextures(res, dec, w, h, err)) {
        summary = err;
        return false;
    }
    const size_t n = (size_t)w * h;
    char line[1536];
    std::snprintf(line, sizeof(line),
        "rt-probe slot=%d %s %ux%u sig=%p out=%p frame=%u reset=%u",
        p.slot, p.useGbuf ? "gbuffer/radiance" : "legacy/visibility", w, h,
        (void*)p.signal, (void*)p.output, p.frameIndex,
        p.dispatchFlags & FFX_DENOISER_DISPATCH_RESET);
    std::string out = line;

    for (size_t i = 0; i < dec.size(); ++i) {
        const std::vector<float>& c = dec[i];
        double s0 = 0.0;
        float mn = 1e30f, mx = -1e30f;
        long long z = 0, full = 0, mid = 0;
        for (size_t k = 0; k < n; ++k) {
            const float v = c[k * 4 + 0];
            s0 += v;
            mn = std::min(mn, v);
            mx = std::max(mx, v);
            if (v <= 0.001f) ++z;
            else if (v >= 0.999f) ++full;
            else ++mid;
        }
        std::snprintf(line, sizeof(line),
            " | %s min=%.4f mean=%.4f max=%.4f zero=%.1f%% one=%.1f%% mid=%.1f%%",
            names[i], (double)mn, s0 / (double)n, (double)mx,
            100.0 * (double)z / (double)n, 100.0 * (double)full / (double)n,
            100.0 * (double)mid / (double)n);
        out += line;
    }
    // Sun-relative numbers: the noise is only meaningful if the normals are.
    if (p.normals && !p.useGbuf) {
        const std::vector<float>* nc = nullptr;
        size_t ni = 0;
        for (size_t i = 0; i < names.size(); ++i) {
            if (std::strcmp(names[i], "normals") == 0) { nc = &dec[i]; ni = i; }
        }
        (void)ni;
        if (nc) {
            float L[3] = { -p.dir[0], -p.dir[1], -p.dir[2] };
            const float len = std::sqrt(L[0] * L[0] + L[1] * L[1] + L[2] * L[2]);
            if (len > 1e-6f) { L[0] /= len; L[1] /= len; L[2] /= len; }
            double ndl = 0.0, nz = 0.0;
            long long ndlPos = 0;
            for (size_t k = 0; k < n; ++k) {
                float ex = (*nc)[k * 4 + 0] * 2.0f - 1.0f;
                float ey = (*nc)[k * 4 + 1] * 2.0f - 1.0f;
                float Nx = ex;
                float Ny = ey;
                float Nz = 1.0f - std::abs(ex) - std::abs(ey);
                const float t = std::min(1.0f, std::max(0.0f, -Nz));
                Nx += (Nx >= 0.0f) ? -t : t;
                Ny += (Ny >= 0.0f) ? -t : t;
                const float l = std::sqrt(Nx * Nx + Ny * Ny + Nz * Nz);
                if (l > 1e-12f) { Nx /= l; Ny /= l; Nz /= l; }
                const double d = (double)Nx * L[0] + (double)Ny * L[1] + (double)Nz * L[2];
                ndl += d;
                nz += Nz;
                if (d > 0.0) ++ndlPos;
            }
            std::snprintf(line, sizeof(line),
                " | normals: meanNdotL=%.4f (positive=%.1f%%) meanNz=%.3f sunDir=(%.3f,%.3f,%.3f)",
                ndl / (double)n, 100.0 * (double)ndlPos / (double)n, nz / (double)n,
                (double)L[0], (double)L[1], (double)L[2]);
            out += line;
        }
    }
    // Where does the lit input go? Correlate the signal against linear depth and
    // the output. A denoiser that only preserves near-field pixels shows up as
    // "lit pixels have depth ~= far plane, output ~= 0".
    {
        size_t sigIdx = SIZE_MAX, outIdx = SIZE_MAX, depIdx = SIZE_MAX;
        for (size_t i = 0; i < names.size(); ++i) {
            if (std::strcmp(names[i], "signal") == 0) sigIdx = i;
            else if (std::strcmp(names[i], "output") == 0) outIdx = i;
            else if (std::strcmp(names[i], "depth") == 0) depIdx = i;
        }
        if (sigIdx != SIZE_MAX && outIdx != SIZE_MAX && depIdx != SIZE_MAX) {
            const std::vector<float>& sig = dec[sigIdx];
            const std::vector<float>& outv = dec[outIdx];
            const std::vector<float>& dep = dec[depIdx];
            size_t rawIdx = SIZE_MAX;
            for (size_t i = 0; i < names.size(); ++i) {
                if (std::strcmp(names[i], "rawDepth") == 0) rawIdx = i;
            }
            const std::vector<float>* rawv = (rawIdx != SIZE_MAX) ? &dec[rawIdx] : nullptr;
            double litOut = 0.0, darkOut = 0.0;
            double litDep = 0.0, darkDep = 0.0;
            float litDepMin = 1e30f, litDepMax = -1e30f;
            long long lit = 0, dark = 0, litNear = 0, litFar = 0, litSky = 0;
            long long rawSky = 0;
            const bool hitDist = (p.signalFlags
                == (uint32_t)FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY);
            for (size_t k = 0; k < n; ++k) {
                const float s = sig[k * 4 + 0];
                const float o = outv[k * 4 + 0];
                const float d = dep[k * 4 + 0];
                const bool sky = rawv && ((*rawv)[k * 4 + 0] <= 1e-6f);
                if (sky) ++rawSky;
                const bool isLit = hitDist ? (s > 32500.0f) : (s > 0.5f);
                if (isLit) {
                    ++lit;
                    litOut += o;
                    litDep += d;
                    litDepMin = std::min(litDepMin, d);
                    litDepMax = std::max(litDepMax, d);
                    if (d < 64.0f) ++litNear;
                    else ++litFar;
                    if (sky) ++litSky;
                } else {
                    ++dark;
                    darkOut += o;
                    darkDep += d;
                }
            }
            std::snprintf(line, sizeof(line),
                " | LIT n=%.1f%% out=%.4f depth(mean=%.2f min=%.2f max=%.2f) "
                "near<=64=%.1f%% far=%.1f%% rawsSky=%.1f%% | DARK out=%.4f depth(mean=%.2f) "
                "| rawDepthZeroAll=%.1f%%",
                lit + dark > 0 ? 100.0 * (double)lit / (double)(lit + dark) : 0.0,
                lit > 0 ? litOut / (double)lit : 0.0, lit > 0 ? litDep / (double)lit : 0.0,
                lit > 0 ? (double)litDepMin : 0.0, lit > 0 ? (double)litDepMax : 0.0,
                lit > 0 ? 100.0 * (double)litNear / (double)lit : 0.0,
                lit > 0 ? 100.0 * (double)litFar / (double)lit : 0.0,
                lit > 0 ? 100.0 * (double)litSky / (double)lit : 0.0,
                dark > 0 ? darkOut / (double)dark : 0.0,
                dark > 0 ? darkDep / (double)dark : 0.0,
                n > 0 ? 100.0 * (double)rawSky / (double)n : 0.0);
            out += line;

            // Cross-tab: what the denoiser returned for the exact texels the
            // "no surface" sentinel is supposed to pass through.
            if (rawv) {
                long long nZeroDepth = 0, nZeroDepthLit = 0, nRawSky = 0, nRawSkyLit = 0;
                double zOut = 0.0, zSig = 0.0, rsOut = 0.0, rsSig = 0.0;
                double bothOut = 0.0;
                long long both = 0;
                for (size_t k = 0; k < n; ++k) {
                    const float s = sig[k * 4 + 0];
                    const float o = outv[k * 4 + 0];
                    const float d = dep[k * 4 + 0];
                    const float rd = (*rawv)[k * 4 + 0];
                    const bool litPx = hitDist ? (s > 32500.0f) : (s > 0.5f);
                    const bool zDepth = (d <= 1e-4f);
                    const bool rawSkyPx = (rd <= 1e-6f);
                    if (zDepth) {
                        ++nZeroDepth;
                        zOut += o;
                        zSig += s;
                        if (litPx) ++nZeroDepthLit;
                    }
                    if (rawSkyPx) {
                        ++nRawSky;
                        rsOut += o;
                        rsSig += s;
                        if (litPx) ++nRawSkyLit;
                    }
                    if (zDepth && rawSkyPx) {
                        ++both;
                        bothOut += o;
                    }
                }
                std::snprintf(line, sizeof(line),
                    " | LINZ0 n=%.1f%% out=%.4f sig=%.0f lit=%.1f%% | RAWSKY n=%.1f%% "
                    "out=%.4f sig=%.0f lit=%.1f%% | BOTH n=%.1f%% out=%.4f",
                    n > 0 ? 100.0 * (double)nZeroDepth / (double)n : 0.0,
                    nZeroDepth > 0 ? zOut / (double)nZeroDepth : 0.0,
                    nZeroDepth > 0 ? zSig / (double)nZeroDepth : 0.0,
                    nZeroDepth > 0 ? 100.0 * (double)nZeroDepthLit / (double)nZeroDepth : 0.0,
                    n > 0 ? 100.0 * (double)nRawSky / (double)n : 0.0,
                    nRawSky > 0 ? rsOut / (double)nRawSky : 0.0,
                    nRawSky > 0 ? rsSig / (double)nRawSky : 0.0,
                    nRawSky > 0 ? 100.0 * (double)nRawSkyLit / (double)nRawSky : 0.0,
                    n > 0 ? 100.0 * (double)both / (double)n : 0.0,
                    both > 0 ? bothOut / (double)both : 0.0);
                out += line;
            }

            // PGM dumps: signal/, output/, depth, rawDepth so the masks can be
            // compared as images offline (8-bit, fixed scales).
            {
                auto dumpPgm = [&](const char* name, const std::vector<float>& src,
                                   double scale) {
                    const std::string leaf = std::string("rt-probe-") + name + ".pgm";
                    const std::string path = dx12mc::diagArtifactPath(leaf.c_str());
                    FILE* f = std::fopen(path.c_str(), "wb");
                    if (!f) return;
                    std::fprintf(f, "P5\n%u %u\n255\n", w, h);
                    std::vector<unsigned char> row(w);
                    for (UINT y = 0; y < h; ++y) {
                        for (UINT x = 0; x < w; ++x) {
                            double v = src[((size_t)y * w + x) * 4 + 0] * scale;
                            v = v < 0.0 ? 0.0 : (v > 1.0 ? 1.0 : v);
                            row[x] = (unsigned char)(v * 255.0 + 0.5);
                        }
                        std::fwrite(row.data(), 1, w, f);
                    }
                    std::fclose(f);
                };
                if (sigIdx != SIZE_MAX) {
                    dumpPgm("signal", dec[sigIdx], hitDist ? 1.0 / 65504.0 : 1.0);
                }
                if (outIdx != SIZE_MAX) dumpPgm("output", dec[outIdx], 1.0);
                if (depIdx != SIZE_MAX) dumpPgm("lindepth", dec[depIdx], 1.0 / 1024.0);
                if (rawIdx != SIZE_MAX) dumpPgm("rawd", dec[rawIdx], 1.0 / 0.04);
                out += " | wrote rt-probe-{signal,output,lindepth,rawd}.pgm";
            }
        }
    }
    std::snprintf(line, sizeof(line),
        " | desc frame=%u reset=%u jitter=(%.2f,%.2f) dir=(%.3f,%.3f,%.3f) "
        "emission=(%.1f,%.1f,%.1f) angularRadius=%.5f depthBounds=[%.2f,%.2f] "
        "camPos=(%.2f,%.2f,%.2f) viewRow0=(%.3f,%.3f,%.3f,%.3f) "
        "projRow0=(%.3f,%.3f,%.3f,%.3f)",
        p.frameIndex, p.dispatchFlags & FFX_DENOISER_DISPATCH_RESET,
        (double)p.jitterX, (double)p.jitterY, (double)p.dir[0], (double)p.dir[1],
        (double)p.dir[2], (double)p.emission[0], (double)p.emission[1],
        (double)p.emission[2], (double)p.angularRadius, (double)p.depthMin,
        (double)p.depthMax, (double)p.camPos[0], (double)p.camPos[1], (double)p.camPos[2],
        (double)p.viewRow0[0], (double)p.viewRow0[1], (double)p.viewRow0[2],
        (double)p.viewRow0[3], (double)p.projRow0[0], (double)p.projRow0[1],
        (double)p.projRow0[2], (double)p.projRow0[3]);
    out += line;
    summary = out;
    diagLogLine("%s", out.c_str());
    return true;
}

// ---------------------------------------------------------------------------
// Motion policy: public surface
// ---------------------------------------------------------------------------

void rtDenoiseSetMotionResetPixels(float px) {
    // Native side of the `rt_denoise_motion_reset` config key. The canonical
    // policy lives in ngx_dlss_render so every temporal stage shares it.
    applyMotionTuneEnvOnce();
    ngxDlssSetMotionResetPixels(px);
}

float rtDenoiseGetMotionResetPixels() {
    return ngxDlssMotionResetPixels();
}

bool rtDenoiseLastMotion(RtDenoiseMotionInfo& out) {
    std::lock_guard<std::mutex> lk(gMotionStMtx);
    out = gMotionInfo;
    return gMotionInfo.valid;
}

bool rtDenoiseDispatch(CommandContext* ctx, Dx12Object* visibility,
    Dx12Object* outDenoised, const RtDenoiseCamera& camera, UINT renderW, UINT renderH,
    std::string& err) {
    if (!outDenoised || !outDenoised->resource) {
        err = "RayRegen: no output texture";
        noteFailure("dispatch", err);
        return false;
    }
    if (!visibility || !visibility->resource) {
        err = "RayRegen: no visibility texture";
        noteFailure("dispatch", err);
        return false;
    }

    bool enabled = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        enabled = gCfg.enabled;
    }
    if (!enabled) {
        err = "RayRegen: disabled by rt_denoise=0";
        return false;
    }
    if (!ctx || !ctx->listOpen || !ctx->commandList) {
        err = "RayRegen: invalid command list";
        noteFailure("dispatch", err);
        return false;
    }

    if (!ensureLibrary(err)) return false;
    applyEnvOverridesOnce();
    applyMotionTuneEnvOnce();

    static bool loggedVersions = false;
    if (!loggedVersions) {
        loggedVersions = true;
        DeviceContext& dc = deviceContextForJni();
        logAvailableVersions(dc.device.Get());
    }

    // Guide inputs come from the SAME per-frame capture FSR 4 consumes, so there
    // is exactly one depth / motion-vector source in this build.
    NgxDlssCapturedInputs inputs{};
    if (!ngxDlssGetCapturedInputs(ctx, inputs) || !inputs.depth || !inputs.mv) {
        err = "RayRegen: no depth/motion-vector capture for this frame "
              "(FSR4 capture path inactive)";
        noteFailure("guide inputs", err);
        return false;
    }
    if (inputs.renderW != renderW || inputs.renderH != renderH) {
        char b[160];
        std::snprintf(b, sizeof(b), "capture is %ux%u but render is %ux%u", inputs.renderW,
            inputs.renderH, renderW, renderH);
        err = std::string("RayRegen: ") + b;
        noteFailure("guide inputs", err);
        return false;
    }

    return dispatchCore(ctx, visibility->resource.Get(), inputs.depth, inputs.mv,
        camera, inputs.jitterPx, inputs.jitterPy, renderW, renderH,
        outDenoised->resource.Get(), err, nullptr, nullptr, inputs.syntheticMv);
}

// ---------------------------------------------------------------------------
// Radiance-mode entry point (rt_lighting=1): denoise the RTGI radiance pass's
// linear radiance instead of the sun-only visibility mask.
//
// The prepare kernel multiplies the raw radiance by the same G-buffer albedo the
// legacy path uses and the resolve divides by dot(albedo, referenceRadiance), so
// the DIRECT_DIFFUSE contract and the albedo cancellation are identical to the
// proven sun-mask route. The visibility texture is still passed because the
// guide path binds it (and it is the fallback when the guides are unavailable).
// ---------------------------------------------------------------------------
bool rtDenoiseRadianceDispatch(CommandContext* ctx, Dx12Object* visibility,
    Dx12Object* radiance, Dx12Object* reference, Dx12Object* outDenoised,
    const RtDenoiseCamera& camera, UINT renderW, UINT renderH, std::string& err) {
    if (!outDenoised || !outDenoised->resource) {
        err = "RayRegen: no output texture";
        noteFailure("dispatch", err);
        return false;
    }
    if (!visibility || !visibility->resource || !radiance || !radiance->resource
        || !reference || !reference->resource) {
        err = "RayRegen: radiance dispatch without mask/radiance/reference textures";
        noteFailure("dispatch", err);
        return false;
    }
    bool enabled = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        enabled = gCfg.enabled;
    }
    if (!enabled) {
        err = "RayRegen: disabled by rt_denoise=0";
        return false;
    }
    if (!ctx || !ctx->listOpen || !ctx->commandList) {
        err = "RayRegen: invalid command list";
        noteFailure("dispatch", err);
        return false;
    }
    if (!ensureLibrary(err)) return false;
    applyEnvOverridesOnce();
    applyMotionTuneEnvOnce();

    static bool loggedVersions = false;
    if (!loggedVersions) {
        loggedVersions = true;
        DeviceContext& dc = deviceContextForJni();
        logAvailableVersions(dc.device.Get());
    }
    NgxDlssCapturedInputs inputs{};
    if (!ngxDlssGetCapturedInputs(ctx, inputs) || !inputs.depth || !inputs.mv) {
        err = "RayRegen: no depth/motion-vector capture for this frame";
        noteFailure("guide inputs", err);
        return false;
    }
    if (inputs.renderW != renderW || inputs.renderH != renderH) {
        err = "RayRegen: radiance dispatch capture/render size mismatch";
        noteFailure("guide inputs", err);
        return false;
    }
    return dispatchCore(ctx, visibility->resource.Get(), inputs.depth, inputs.mv,
        camera, inputs.jitterPx, inputs.jitterPy, renderW, renderH,
        outDenoised->resource.Get(), err, nullptr, nullptr, inputs.syntheticMv,
        radiance->resource.Get(), reference->resource.Get());
}

// ---------------------------------------------------------------------------
// Offscreen entry point for measurement harnesses (see fsr_ray_regeneration.h).
// Same code path as the game: dispatchCore does every validation, prepares the
// guide inputs and dispatches the real denoiser.
// ---------------------------------------------------------------------------
bool rtDenoiseOffscreenDispatch(CommandContext* ctx, ID3D12Resource* visibility,
    ID3D12Resource* rawDepth, ID3D12Resource* rawMv, const RtDenoiseCamera& cam,
    UINT renderW, UINT renderH, ID3D12Resource* outRes, std::string& err) {
    applyEnvOverridesOnce();
    applyMotionTuneEnvOnce();
    // The game path resolves the ffx-api library in rtDenoiseDispatch before it
    // reaches dispatchCore; an offscreen caller must do the same, otherwise the
    // function table is still empty and ffxCreateContext dereferences null.
    if (!ensureLibrary(err)) return false;
    static bool loggedVersions = false;
    if (!loggedVersions) {
        loggedVersions = true;
        DeviceContext& dc = deviceContextForJni();
        logAvailableVersions(dc.device.Get());
    }
    {
        std::lock_guard<std::mutex> lk(gMtx);
        gCfgDiffuseAlbedo = gCfg.diffuseAlbedo;
        gCfgSpecularAlbedo = gCfg.specularAlbedo;
        gCfgPenumbra = gCfg.penumbraPixels;
    }
    return dispatchCore(ctx, visibility, rawDepth, rawMv, cam, 0.0f, 0.0f, renderW,
        renderH, outRes, err);
}

// ---------------------------------------------------------------------------
// Self-test (no JVM). No Minecraft state involved: own command list, own
// textures, synthetic hard-edged mask -> real denoiser dispatch. This exists
// to prove formats/flags/quality *before* a Minecraft launch cycle.
// ---------------------------------------------------------------------------

namespace {

struct Offscreen {
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    HANDLE event = nullptr;
    CommandContext ctx{};

    bool init(ID3D12Device* dev, std::string& err) {
        if (FAILED(dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
                IID_PPV_ARGS(alloc.GetAddressOf())))) {
            err = "smoke: CreateCommandAllocator failed";
            return false;
        }
        // CreateCommandList starts recording immediately.
        if (FAILED(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(),
                nullptr, IID_PPV_ARGS(list.GetAddressOf())))) {
            err = "smoke: CreateCommandList failed";
            return false;
        }
        if (FAILED(dev->CreateFence(0, D3D12_FENCE_FLAG_NONE,
                IID_PPV_ARGS(fence.GetAddressOf())))) {
            err = "smoke: CreateFence failed";
            return false;
        }
        event = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!event) {
            err = "smoke: CreateEvent failed";
            return false;
        }
        ctx.commandList = list.Get();
        ctx.listOpen = 1;
        ctx.currentListSlot = 0;
        return true;
    }

    bool submitAndWait(ID3D12CommandQueue* queue, std::string& err) {
        const HRESULT hrClose = list->Close();
        if (FAILED(hrClose)) {
            err = "smoke: Close failed " + hrText(hrClose);
            return false;
        }
        ID3D12CommandList* lists[] = { list.Get() };
        queue->ExecuteCommandLists(1, lists);
        const UINT64 value = fence->GetCompletedValue() + 1;
        if (FAILED(queue->Signal(fence.Get(), value))) {
            err = "smoke: Signal failed";
            return false;
        }
        if (FAILED(fence->SetEventOnCompletion(value, event))) {
            err = "smoke: SetEventOnCompletion failed";
            return false;
        }
        if (WaitForSingleObject(event, 20000) != WAIT_OBJECT_0) {
            err = "smoke: GPU wait timed out";
            return false;
        }
        alloc->Reset();
        if (FAILED(list->Reset(alloc.Get(), nullptr))) {
            err = "smoke: Reset failed";
            return false;
        }
        // A new list starts every resource from COMMON (project-wide model).
        ctx.resourceState.clear();
        return true;
    }
};

bool uploadTexture(ID3D12Device* dev, ID3D12CommandQueue* queue, Offscreen& os,
    ID3D12Resource* dst, UINT w, UINT h, const void* texels, std::string& err) {
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{};
    UINT rows = 0;
    UINT64 rowBytes = 0, totalBytes = 0;
    const D3D12_RESOURCE_DESC desc = dst->GetDesc();
    dev->GetCopyableFootprints(&desc, 0, 1, 0, &fp, &rows, &rowBytes, &totalBytes);

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_UPLOAD;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = totalBytes;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.Format = DXGI_FORMAT_UNKNOWN;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;

    ComPtr<ID3D12Resource> staging;
    if (FAILED(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
            D3D12_RESOURCE_STATE_GENERIC_READ, nullptr,
            IID_PPV_ARGS(staging.GetAddressOf())))) {
        err = "smoke: create staging failed";
        return false;
    }

    void* mapped = nullptr;
    if (FAILED(staging->Map(0, nullptr, &mapped))) {
        err = "smoke: map staging failed";
        return false;
    }
    const unsigned char* src = (const unsigned char*)texels;
    for (UINT y = 0; y < h; ++y) {
        std::memcpy((unsigned char*)mapped + fp.Offset + (size_t)fp.Footprint.RowPitch * y,
            src + (size_t)rowBytes * y, (size_t)rowBytes);
    }
    staging->Unmap(0, nullptr);

    transitionTo(&os.ctx, dst, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_DEST);

    D3D12_TEXTURE_COPY_LOCATION dstLoc{};
    dstLoc.pResource = dst;
    dstLoc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    dstLoc.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION srcLoc{};
    srcLoc.pResource = staging.Get();
    srcLoc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    srcLoc.PlacedFootprint = fp;
    os.list->CopyTextureRegion(&dstLoc, 0, 0, 0, &srcLoc, nullptr);
    return os.submitAndWait(queue, err);
}

// float -> IEEE half, for building RGBA16_FLOAT upload payloads.
unsigned short encodeF16(float v) {
    if (v <= 0.0f) return 0x0000;
    if (v >= 1.0f) return 0x3C00;
    const uint32_t bits = *reinterpret_cast<uint32_t*>(&v);
    const uint32_t sign = (bits >> 16) & 0x8000u;
    int exp = (int)((bits >> 23) & 0xffu) - 127 + 15;
    uint32_t frac = (bits >> 13) & 0x3ffu;
    if (exp <= 0) return (unsigned short)sign;   // flush tiny values to zero
    if (exp >= 31) return (unsigned short)(sign | 0x7c00u);
    return (unsigned short)(sign | ((uint32_t)exp << 10) | frac);
}

float decodeF16(unsigned short h) {
    const unsigned int sign = (h >> 15) & 1u;
    const unsigned int exp = (h >> 10) & 0x1fu;
    const unsigned int frac = h & 0x3ffu;
    float v;
    if (exp == 0) {
        v = (float)std::ldexp((double)frac, -24);
    } else if (exp == 31) {
        v = frac ? 1.0f : 1.0f;   // NaN/Inf -> clamp to 1 (only used for imaging)
    } else {
        v = (float)std::ldexp((double)(frac | 0x400), (int)exp - 25);
    }
    return sign ? -v : v;
}

// Copies an R16_FLOAT texture into an 8-bit grayscale image.
bool readR16Texture(ID3D12Device* dev, ID3D12CommandQueue* queue, Offscreen& os,
    ID3D12Resource* src, UINT w, UINT h, std::vector<unsigned char>& out,
    std::string& err) {
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{};
    UINT rows = 0;
    UINT64 rowBytes = 0, totalBytes = 0;
    const D3D12_RESOURCE_DESC desc = src->GetDesc();
    dev->GetCopyableFootprints(&desc, 0, 1, 0, &fp, &rows, &rowBytes, &totalBytes);
    out.assign((size_t)w * h, 0);

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = totalBytes;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.Format = DXGI_FORMAT_UNKNOWN;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;

    ComPtr<ID3D12Resource> rb;
    if (FAILED(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
            D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
            IID_PPV_ARGS(rb.GetAddressOf())))) {
        err = "smoke: readback resource failed";
        return false;
    }

    transitionTo(&os.ctx, src, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE);
    D3D12_TEXTURE_COPY_LOCATION dstLoc{};
    dstLoc.pResource = rb.Get();
    dstLoc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dstLoc.PlacedFootprint = fp;
    D3D12_TEXTURE_COPY_LOCATION srcLoc{};
    srcLoc.pResource = src;
    srcLoc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    srcLoc.SubresourceIndex = 0;
    os.list->CopyTextureRegion(&dstLoc, 0, 0, 0, &srcLoc, nullptr);
    if (!os.submitAndWait(queue, err)) return false;

    void* mapped = nullptr;
    if (FAILED(rb->Map(0, nullptr, &mapped))) {
        err = "smoke: map readback failed";
        return false;
    }
    for (UINT y = 0; y < h; ++y) {
        const unsigned short* rowSrc = (const unsigned short*)((const unsigned char*)mapped
            + fp.Offset + (size_t)fp.Footprint.RowPitch * y);
        for (UINT x = 0; x < w; ++x) {
            float v = decodeF16(rowSrc[x]);
            if (!(v >= 0.0f)) v = 0.0f;
            if (v > 1.0f) v = 1.0f;
            out[(size_t)y * w + x] = (unsigned char)(v * 255.0f + 0.5f);
        }
    }
    rb->Unmap(0, nullptr);
    return true;
}

bool writePgm(const char* path, const std::vector<unsigned char>& pixels, UINT w, UINT h) {
    FILE* f = std::fopen(path, "wb");
    if (!f) return false;
    std::fprintf(f, "P5\n%u %u\n255\n", w, h);
    std::fwrite(pixels.data(), 1, pixels.size(), f);
    std::fclose(f);
    return true;
}

// Column-major (JOML-style) identity into a 16-float array.
void identity16(float* m) {
    for (int i = 0; i < 16; ++i) m[i] = 0.0f;
    m[0] = 1.0f;
    m[5] = 1.0f;
    m[10] = 1.0f;
    m[15] = 1.0f;
}

}  // namespace

std::string rtDenoiseSmokeTest(const char* outPrefix) {
    std::string err;
    if (!ensureDevice(err)) return "RayRegen smoke: FAIL ensureDevice: " + err;
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device || !dc.queue) return "RayRegen smoke: FAIL no device/queue";

    const std::string adapter = dc.adapterName;
    if (!ensureLibrary(err)) return "RayRegen smoke: FAIL " + err;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        applyEnvOverridesOnce();
        gCfg.enabled = true;
        // The self-test has no G-buffer: the automatic selection therefore falls
        // back to the legacy visibility path, which is what a standalone run (no
        // Minecraft) must exercise to prove the chain end to end.
        gCfgDiffuseAlbedo = gCfg.diffuseAlbedo;
        gCfgSpecularAlbedo = gCfg.specularAlbedo;
        gCfgPenumbra = gCfg.penumbraPixels;
        gNeedsReset = true;
    }
    logAvailableVersions(dc.device.Get());

    const UINT kW = 640, kH = 360;
    const int kFrames = 24;

    GuideTexture depthTex, mvTex, visTex, outTex;
    if (!createTexture2D(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, depthTex, err) ||
        !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, mvTex, err) ||
        !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, visTex, err) ||
        !createTexture2D(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON,
            outTex, err)) {
        return "RayRegen smoke: FAIL " + err;
    }

    Offscreen os;
    if (!os.init(dc.device.Get(), err)) return "RayRegen smoke: FAIL " + err;

    // Depth / motion-vector guide inputs are constant for both scenes.
    std::vector<float> rawDepth((size_t)kW * kH, 0.5f);
    std::vector<unsigned short> rawMv((size_t)kW * kH * 2, 0);
    if (!uploadTexture(dc.device.Get(), dc.queue.Get(), os, depthTex.tex.Get(), kW, kH,
            rawDepth.data(), err) ||
        !uploadTexture(dc.device.Get(), dc.queue.Get(), os, mvTex.tex.Get(), kW, kH,
            rawMv.data(), err)) {
        return "RayRegen smoke: FAIL " + err;
    }

    // Readback self-check, so a zero result can never be blamed on the copy path.
    {
        GuideTexture probe16;
        if (!createTexture2D(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, kW, kH,
                D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON, probe16, err)) {
            return "RayRegen smoke: FAIL probe texture " + err;
        }
        std::vector<unsigned short> known((size_t)kW * kH, 0x3800);
        for (UINT i = 0; i < kW * kH; i += 3) known[i] = 0x3C00;
        if (!uploadTexture(dc.device.Get(), dc.queue.Get(), os, probe16.tex.Get(), kW, kH,
                known.data(), err)) {
            return "RayRegen smoke: FAIL probe upload " + err;
        }
        std::vector<unsigned char> back;
        if (!readR16Texture(dc.device.Get(), dc.queue.Get(), os, probe16.tex.Get(), kW, kH,
                back, err)) {
            return "RayRegen smoke: FAIL probe readback " + err;
        }
        long long bad = 0;
        for (UINT i = 0; i < kW * kH; ++i) {
            const int expect = (i % 3 == 0) ? 255 : 128;
            if (std::abs((int)back[i] - expect) > 2) ++bad;
        }
        diagLogLine("rt-denoise smoke: readback self-check %s (mismatch=%lld/%u)",
            bad == 0 ? "OK" : "BROKEN", bad, kW * kH);
        if (bad != 0) {
            return "RayRegen smoke: FAIL readback path is broken (mismatch="
                + std::to_string(bad) + ")";
        }
    }

    RtDenoiseCamera cam{};
    identity16(cam.viewProj);
    identity16(cam.invViewProj);
    identity16(cam.prevViewProj);
    identity16(cam.view);
    identity16(cam.projection);
    cam.lightDirection[0] = 0.0f;
    cam.lightDirection[1] = -1.0f;   // light straight above, shining down
    cam.lightDirection[2] = 0.0f;

    struct SceneResult {
        double inMean = 0.0;
        double inStd = 0.0;
        double outMean = 0.0;
        double outStd = 0.0;
        double outTop = 0.0;   // mean of the top half (sky in scene C)
        double outBot = 0.0;   // mean of the bottom half
        long long changed = 0;
        long long intermediate = 0;
        bool ok = false;
        std::string files;
    };

    // Runs the real prepare + denoiser chain on one synthetic visibility signal.
    auto runScene = [&](const char* label, const std::vector<unsigned short>& visRgba16,
                        const std::vector<unsigned char>& raw8,
                        const std::vector<float>* depthOverride = nullptr) -> SceneResult {
        SceneResult r;
        if (depthOverride && !uploadTexture(dc.device.Get(), dc.queue.Get(), os,
                depthTex.tex.Get(), kW, kH, depthOverride->data(), err)) {
            diagLogLine("rt-denoise smoke: %s depth upload failed: %s", label, err.c_str());
            return r;
        }
        if (!uploadTexture(dc.device.Get(), dc.queue.Get(), os, visTex.tex.Get(), kW, kH,
                visRgba16.data(), err)) {
            diagLogLine("rt-denoise smoke: %s upload failed: %s", label, err.c_str());
            return r;
        }
        rtDenoiseReset();
        std::string lastErr;
        for (int f = 0; f < kFrames; ++f) {
            if (!dispatchCore(&os.ctx, visTex.tex.Get(), depthTex.tex.Get(),
                    mvTex.tex.Get(), cam, 0.0f, 0.0f, kW, kH, outTex.tex.Get(), lastErr)) {
                diagLogLine("rt-denoise smoke: %s dispatch frame %d failed: %s", label, f,
                    lastErr.c_str());
                return r;
            }
            if (!os.submitAndWait(dc.queue.Get(), err)) {
                diagLogLine("rt-denoise smoke: %s submit failed: %s", label, err.c_str());
                return r;
            }
        }
        std::vector<unsigned char> out8;
        if (!readR16Texture(dc.device.Get(), dc.queue.Get(), os, outTex.tex.Get(), kW, kH,
                out8, err)) {
            diagLogLine("rt-denoise smoke: %s readback failed: %s", label, err.c_str());
            return r;
        }

        double inSum = 0.0, outSum = 0.0, inSq = 0.0, outSq = 0.0;
        double topSum = 0.0, botSum = 0.0;
        long long topN = 0, botN = 0;
        for (UINT i = 0; i < kW * kH; ++i) {
            const double a = raw8[i] / 255.0;
            const double b = out8[i] / 255.0;
            inSum += a;
            outSum += b;
            inSq += a * a;
            outSq += b * b;
            if (b > 0.02 && b < 0.98) ++r.intermediate;
            if (std::abs((int)raw8[i] - (int)out8[i]) > 2) ++r.changed;
            if (i / kW < (UINT)kH / 2) { topSum += b; ++topN; }
            else { botSum += b; ++botN; }
        }
        const double n = (double)kW * kH;
        r.inMean = inSum / n;
        r.outMean = outSum / n;
        r.outTop = topN > 0 ? topSum / (double)topN : 0.0;
        r.outBot = botN > 0 ? botSum / (double)botN : 0.0;
        const double inVar = std::max(0.0, inSq / n - r.inMean * r.inMean);
        const double outVar = std::max(0.0, outSq / n - r.outMean * r.outMean);
        r.inStd = std::sqrt(inVar);
        r.outStd = std::sqrt(outVar);

        char fa[512], fb[512];
        std::snprintf(fa, sizeof(fa), "%s-%s-raw.pgm", outPrefix, label);
        std::snprintf(fb, sizeof(fb), "%s-%s-denoised.pgm", outPrefix, label);
        writePgm(fa, raw8, kW, kH);
        writePgm(fb, out8, kW, kH);
        r.files = std::string(fa) + "," + fb;
        r.ok = true;
        return r;
    };

    // ---- Scene A: hard-edged shadow mask (what our RT pass actually writes) --
    std::vector<unsigned short> visEdge((size_t)kW * kH * 4);
    std::vector<unsigned char> rawEdge((size_t)kW * kH);
    for (UINT y = 0; y < kH; ++y) {
        for (UINT x = 0; x < kW; ++x) {
            const size_t i = (size_t)y * kW + x;
            float v = 1.0f;
            if (x > kW / 4 && x < kW / 2) v = 0.0f;
            if ((float)x + (float)y * 0.5f > kW * 0.78f) v = 0.0f;
            if (x > kW * 0.60f && x < kW * 0.72f && y > kH * 0.55f && y < kH * 0.8f) {
                v = 0.0f;
            }
            visEdge[i * 4 + 0] = encodeF16(v);
            visEdge[i * 4 + 1] = encodeF16(v);
            visEdge[i * 4 + 2] = encodeF16(v);
            visEdge[i * 4 + 3] = encodeF16(1.0f);
            rawEdge[i] = (unsigned char)(v * 255.0f + 0.5f);
        }
    }

    // ---- Scene B: 1-spp stochastic visibility (what the denoiser is for) ----
    std::vector<unsigned short> visNoise((size_t)kW * kH * 4);
    std::vector<unsigned char> rawNoise((size_t)kW * kH);
    for (UINT y = 0; y < kH; ++y) {
        for (UINT x = 0; x < kW; ++x) {
            const size_t i = (size_t)y * kW + x;
            // White-noise dither around a smooth spatial gradient, i.e. exactly
            // the input shape a 1-spp AO / shadow ray produces.
            uint32_t h = x * 0x9E3779B1u ^ y * 0x85EBCA77u;
            h ^= h >> 15;
            h *= 0x2545F491u;
            h ^= h >> 13;
            const float rnd = (float)(h & 0xffffff) / (float)0xffffff;
            const float target = 0.15f + 0.7f * (float)x / (float)kW;
            const float v = (rnd < target) ? 1.0f : 0.0f;
            visNoise[i * 4 + 0] = encodeF16(v);
            visNoise[i * 4 + 1] = encodeF16(v);
            visNoise[i * 4 + 2] = encodeF16(v);
            visNoise[i * 4 + 3] = encodeF16(1.0f);
            rawNoise[i] = (unsigned char)(v * 255.0f + 0.5f);
        }
    }

    const SceneResult edge = runScene("edges", visEdge, rawEdge);
    const SceneResult noise = runScene("noise", visNoise, rawNoise);

    // ---- Scene C: reversed-Z sky (depth EXACTLY 0) over geometry ------------
    // This is the in-game failure, reproduced synthetically: the top half is
    // "sky" (depth 0 -> our sentinel -> linearDepth 0) and fully lit; the bottom
    // half is near geometry with a binary mask. If the documented passthrough
    // works, the sky half must come back as visibility ~1. If it comes back 0,
    // the sentinel approach is wrong and the denoiser must not be fed sky at all.
    std::vector<float> depthSky((size_t)kW * kH, 0.5f);
    std::vector<unsigned short> visSky((size_t)kW * kH * 4);
    std::vector<unsigned char> rawSky((size_t)kW * kH);
    for (UINT y = 0; y < kH; ++y) {
        for (UINT x = 0; x < kW; ++x) {
            const size_t i = (size_t)y * kW + x;
            const bool sky = y < kH / 2;
            depthSky[i] = sky ? 0.0f : 0.5f;
            const float v = sky ? 1.0f : ((x < kW / 2) ? 1.0f : 0.0f);
            visSky[i * 4 + 0] = encodeF16(v);
            visSky[i * 4 + 1] = encodeF16(v);
            visSky[i * 4 + 2] = encodeF16(v);
            visSky[i * 4 + 3] = encodeF16(1.0f);
            rawSky[i] = (unsigned char)(v * 255.0f + 0.5f);
        }
    }
    const SceneResult skyScene = runScene("sky", visSky, rawSky, &depthSky);

    std::string probeSummary;
    rtDenoiseProbeStats(probeSummary);

    char buf[1024];
    std::snprintf(buf, sizeof(buf),
        "RayRegen smoke: %s adapter=%s size=%ux%u frames=%d signal=%s "
        "EDGES{in_mean=%.4f out_mean=%.4f changed=%lld} "
        "NOISE{in_std=%.4f out_std=%.4f reduction=%.1f%% changed=%lld} "
        "SKY{sky_out=%.4f ground_out=%.4f (sky must be ~1.0)}",
        (edge.ok && noise.ok && skyScene.ok && skyScene.outTop > 0.9
            && (noise.inStd - noise.outStd) / std::max(1e-6, noise.inStd) > 0.20)
            ? "PASS" : "WEAK",
        adapter.c_str(), kW, kH, kFrames, signalName(gContextSignalFlags),
        edge.inMean, edge.outMean, edge.changed, noise.inStd, noise.outStd,
        100.0 * (noise.inStd - noise.outStd) / std::max(1e-6, noise.inStd), noise.changed,
        skyScene.outTop, skyScene.outBot);
    dbgLog("%s", buf);
    diagLogLine("%s", buf);
    diagLogLine("rt-denoise smoke probe: %s", probeSummary.c_str());
    {   // The probe above ran AFTER the sky scene, so its numbers describe it too.
        const bool skyOk = skyScene.ok && skyScene.outTop > 0.9;
        diagLogLine("rt-denoise smoke SKY sentinel: top(sky)=%.4f bottom(ground)=%.4f "
                    "-> %s", skyScene.outTop, skyScene.outBot,
            skyOk ? "PASS (passthrough maps hit distance to visibility 1)"
                  : "FAIL (denoiser does not passthrough sky); geometry-only masking required");
    }
    diagLogLine("rt-denoise smoke: files edges=%s | noise=%s", edge.files.c_str(),
        noise.files.c_str());
    return buf;
}

}  // namespace dx12mc

// Diagnostic entry point: lets a standalone program (no JVM) load this DLL and
// validate the whole Ray Regeneration chain.
extern "C" __declspec(dllexport) int rtDenoiseSmokeTestStandalone() {
    std::string err;
    if (!dx12mc::ensureDevice(err)) {
        std::fprintf(stderr, "[rt-denoise-standalone] ensureDevice failed: %s\n", err.c_str());
        return 1;
    }
    const std::string prefix = dx12mc::diagArtifactPath("rt-denoise-smoke");
    const std::string result = dx12mc::rtDenoiseSmokeTest(prefix.c_str());
    std::fprintf(stderr, "[rt-denoise-standalone] %s\n", result.c_str());
    return result.find("PASS") != std::string::npos ? 0 : 2;
}
