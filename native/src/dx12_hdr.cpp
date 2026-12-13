// HDR10 presentation support (see dx12_hdr.h for the scope/contract).
//
// Why a separate module: the swapchain format/colour-space decision, the
// display capability probe and the PQ reference math are independent of the
// D3D12 device code, which keeps them testable off-box (native/tests/
// hdr_swapchain_harness.cpp links this file directly).

#include "dx12_hdr.h"

#include "dx12_diag_log.h"

#include <dxgi1_6.h>
#include <wrl/client.h>

#include <algorithm>
#include <atomic>
#include <climits>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>

using Microsoft::WRL::ComPtr;

namespace dx12mc {

namespace {

std::atomic<int> gHdrMode{kHdrOff};
std::atomic<unsigned> gPaperWhite{203};
std::atomic<float> gPeakNits{0.0f};

// The last display detection, for hdrStatusText().
std::mutex gInfoMtx;
HdrOutput gLastOutput;
std::string gLastNote = "not probed yet";

// hdrChooseSwapChainFormat cache: configureSurface can be called in a resize
// storm, and enumerating every adapter/output for each WM_SIZE is wasteful.
// A 2 s TTL is short enough that toggling Windows HDR is picked up by the next
// resize/config call.
struct ChoiceCache {
    HWND hwnd = nullptr;
    uint64_t tick = 0;
    DXGI_FORMAT format = DXGI_FORMAT_R8G8B8A8_UNORM;
    bool hdr = false;
    std::string note;
    bool valid = false;
};
std::mutex gCacheMtx;
ChoiceCache gCache;

bool envInt(const wchar_t* name, int& out) {
    wchar_t buf[32] = {};
    const DWORD n = GetEnvironmentVariableW(name, buf, 32);
    if (n == 0 || n >= 32) return false;
    out = (int)wcstol(buf, nullptr, 0);
    return true;
}

unsigned clampPaperWhite(int nits) {
    if (nits < 80) return 80;
    if (nits > 2000) return 2000;
    return (unsigned)nits;
}

bool isHdrColorSpace(UINT cs) {
    switch (cs) {
        case 1:   // DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709  (scRGB)
        case 12:  // DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 (HDR10)
        case 13:  // DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_LEFT_P2020
        case 14:  // DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
        case 16:  // DXGI_COLOR_SPACE_YCBCR_STUDIO_G2084_TOPLEFT_P2020
        case 25:  // DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P2020 (scRGB wide gamut)
            return true;
        default:
            return false;
    }
}

const char* colorSpaceName(UINT cs) {
    switch (cs) {
        case 0:  return "RGB_FULL_G22_NONE_P709 (SDR)";
        case 1:  return "RGB_FULL_G10_NONE_P709 (scRGB)";
        case 12: return "RGB_FULL_G2084_NONE_P2020 (HDR10/PQ)";
        case 14: return "RGB_STUDIO_G2084_NONE_P2020 (HDR10/PQ studio)";
        case 17: return "RGB_FULL_G22_NONE_P2020 (wide-gamut SDR)";
        case 25: return "RGB_FULL_G10_NONE_P2020 (scRGB P2020)";
        default: return "other";
    }
}

// Chooses the output whose desktop rectangle contains the window centre; when
// none does (minimised/offscreen window) the one with the largest overlap,
// else the primary output.
bool pickOutput(HWND hwnd, ComPtr<IDXGIOutput6>& best, HdrOutput& info,
    std::string& err) {
    ComPtr<IDXGIFactory1> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) {
        err = "CreateDXGIFactory1 failed";
        return false;
    }
    RECT wr{};
    bool haveWindow = hwnd && GetWindowRect(hwnd, &wr);
    POINT centre{};
    if (haveWindow) {
        centre.x = (wr.left + wr.right) / 2;
        centre.y = (wr.top + wr.bottom) / 2;
    }

    long long bestScore = -1;
    for (UINT ai = 0;; ++ai) {
        ComPtr<IDXGIAdapter1> adapter;
        if (factory->EnumAdapters1(ai, &adapter) == DXGI_ERROR_NOT_FOUND) break;
        for (UINT oi = 0;; ++oi) {
            ComPtr<IDXGIOutput> output;
            if (adapter->EnumOutputs(oi, &output) == DXGI_ERROR_NOT_FOUND) break;
            DXGI_OUTPUT_DESC desc{};
            if (FAILED(output->GetDesc(&desc))) continue;
            const RECT r = desc.DesktopCoordinates;
            long long score = 0;
            if (haveWindow) {
                if (PtInRect(&r, centre)) {
                    score = LLONG_MAX;
                } else {
                    RECT is{ std::max(r.left, wr.left), std::max(r.top, wr.top),
                             std::min(r.right, wr.right), std::min(r.bottom, wr.bottom) };
                    const long long iw = std::max<long>(0, is.right - is.left);
                    const long long ih = std::max<long>(0, is.bottom - is.top);
                    score = iw * ih;
                }
            }
            if (!haveWindow && desc.AttachedToDesktop) score = 1;
            if (!desc.AttachedToDesktop) score = -1;
            if (score > bestScore) {
                bestScore = score;
                info = HdrOutput{};
                info.valid = false;
                info.desktopRect = r;
                info.primary = (desc.DesktopCoordinates.left == 0
                    && desc.DesktopCoordinates.top == 0);
                ComPtr<IDXGIOutput6> o6;
                if (SUCCEEDED(output.As(&o6))) {
                    DXGI_OUTPUT_DESC1 d1{};
                    if (SUCCEEDED(o6->GetDesc1(&d1))) {
                        info.valid = true;
                        info.colorSpace = (UINT)d1.ColorSpace;
                        info.minLuminance = d1.MinLuminance;
                        info.maxLuminance = d1.MaxLuminance;
                        info.maxFullFrameLuminance = d1.MaxFullFrameLuminance;
                        info.hdrActive = isHdrColorSpace((UINT)d1.ColorSpace);
                        best = o6;
                    }
                }
                if (!info.valid) {
                    // IDXGIOutput6 unavailable: cannot know the colour space;
                    // leave hdrActive false (SDR) rather than guess.
                    best.Reset();
                }
            }
            if (bestScore == LLONG_MAX) break;
        }
        if (bestScore == LLONG_MAX) break;
    }
    if (!best) {
        err = "no DXGI output could be queried (IDXGIOutput6 unavailable)";
        return false;
    }
    return true;
}

}  // namespace

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

void hdrSetConfig(int mode, int paperWhiteNits) {
    int m = (mode == kHdrAuto || mode == kHdrForce) ? mode : kHdrOff;
    int envMode = 0;
    if (envInt(L"DX12_HDR", envMode)) {
        // Automation override (bench/deploy scripts) so a run can force the
        // mode without rewriting gl4dx12.properties.
        m = (envMode == kHdrAuto || envMode == kHdrForce) ? envMode : kHdrOff;
    }
    int envNits = 0;
    if (envInt(L"DX12_HDR_PAPER_WHITE", envNits) && envNits > 0) {
        paperWhiteNits = envNits;
    }
    const unsigned pw = clampPaperWhite(paperWhiteNits);
    gHdrMode.store(m);
    gPaperWhite.store(pw);
    {
        std::lock_guard<std::mutex> lk(gCacheMtx);
        gCache.valid = false;
    }
    diagLogLine("[dx12-hdr] config: mode=%d (%s) paperWhite=%u nits",
        m, m == kHdrOff ? "off" : (m == kHdrAuto ? "auto" : "force"), pw);
}

int hdrMode() { return gHdrMode.load(); }
bool hdrRequested() { return gHdrMode.load() != kHdrOff; }
unsigned hdrPaperWhiteNits() { return gPaperWhite.load(); }
float hdrDisplayPeakNits() { return gPeakNits.load(); }

// ---------------------------------------------------------------------------
// Detection
// ---------------------------------------------------------------------------

bool hdrDetectOutput(HWND hwnd, HdrOutput& out, std::string& err) {
    ComPtr<IDXGIOutput6> output;
    if (!pickOutput(hwnd, output, out, err)) return false;
    gPeakNits.store(out.maxLuminance);
    {
        std::lock_guard<std::mutex> lk(gInfoMtx);
        gLastOutput = out;
    }
    return true;
}

DXGI_FORMAT hdrChooseSwapChainFormat(HWND hwnd, bool* outHdr, std::string& note) {
    if (outHdr) *outHdr = false;
    const int mode = gHdrMode.load();
    if (mode == kHdrOff) {
        note = "hdr=0 (SDR swapchain)";
        return DXGI_FORMAT_R8G8B8A8_UNORM;
    }
    {
        std::lock_guard<std::mutex> lk(gCacheMtx);
        if (gCache.valid && gCache.hwnd == hwnd
            && GetTickCount64() - gCache.tick < 2000) {
            if (outHdr) *outHdr = gCache.hdr;
            note = gCache.note;
            return gCache.format;
        }
    }

    HdrOutput info{};
    std::string derr;
    const bool detected = hdrDetectOutput(hwnd, info, derr);
    bool hdr = false;
    char buf[512];
    if (!detected) {
        snprintf(buf, sizeof(buf),
            "hdr=%d but display detection failed (%s); staying SDR",
            mode, derr.c_str());
    } else if (mode == kHdrAuto && !info.hdrActive) {
        snprintf(buf, sizeof(buf),
            "hdr=auto: output colourSpace=%u (%s) is SDR (Windows HDR off); "
            "staying SDR. peak=%.0f nits -> enable HDR in Windows or set hdr=2",
            info.colorSpace, colorSpaceName(info.colorSpace), info.maxLuminance);
    } else {
        hdr = true;
        snprintf(buf, sizeof(buf),
            "hdr=%s: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace=%u %s, "
            "peak=%.0f nits, paperWhite=%u nits)",
            mode == kHdrForce ? "force" : "auto", info.colorSpace,
            colorSpaceName(info.colorSpace), info.maxLuminance,
            hdrPaperWhiteNits());
    }
    note = buf;
    // The caller needs BOTH outputs: the format alone is not enough (a 10-bit
    // buffer without PQ would be marked SDR). Missing this assignment shipped
    // once and produced `fmt=24 hdr=0` on a real client launch.
    if (outHdr) *outHdr = hdr;

    {
        std::lock_guard<std::mutex> lk(gCacheMtx);
        gCache.hwnd = hwnd;
        gCache.tick = GetTickCount64();
        gCache.format = hdr ? kHdrSwapChainFormat : DXGI_FORMAT_R8G8B8A8_UNORM;
        gCache.hdr = hdr;
        gCache.note = note;
        gCache.valid = true;
    }
    {
        std::lock_guard<std::mutex> lk(gInfoMtx);
        gLastNote = note;
    }
    // One line per decision; diagLogLine always lands on disk, which is the
    // only channel Minecraft's log can see from native code.
    diagLogLine("[dx12-hdr] %s", note.c_str());
    return hdr ? kHdrSwapChainFormat : DXGI_FORMAT_R8G8B8A8_UNORM;
}

bool hdrApplyColorSpace(IDXGISwapChain3* sc, bool hdr, std::string& err) {
    if (!sc) {
        err = "swapchain is null";
        return false;
    }
    const UINT space = hdr ? kHdrColorSpace : kSdrColorSpace;
    UINT support = 0;
    HRESULT hr = sc->CheckColorSpaceSupport((DXGI_COLOR_SPACE_TYPE)space, &support);
    if (FAILED(hr)) {
        char b[128];
        snprintf(b, sizeof(b), "CheckColorSpaceSupport(space=%u) hr=0x%08lX",
            space, (unsigned long)hr);
        err = b;
        return false;
    }
    if ((support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT) == 0) {
        char b[128];
        snprintf(b, sizeof(b), "colour space %u not presentable (support=0x%X)",
            space, support);
        err = b;
        return false;
    }
    hr = sc->SetColorSpace1((DXGI_COLOR_SPACE_TYPE)space);
    if (FAILED(hr)) {
        char b[128];
        snprintf(b, sizeof(b), "SetColorSpace1(space=%u) hr=0x%08lX",
            space, (unsigned long)hr);
        err = b;
        return false;
    }
    diagLogLine("[dx12-hdr] swapchain colour space set to %u (%s), support=0x%X",
        space, hdr ? "PQ/P2020 HDR10" : "sRGB SDR", support);
    return true;
}

std::string hdrStatusText() {
    char b[512];
    if (gHdrMode.load() == kHdrOff) {
        snprintf(b, sizeof(b), "HDR: off (hdr=0)");
        return b;
    }
    std::lock_guard<std::mutex> lk(gInfoMtx);
    if (!gLastOutput.valid) {
        snprintf(b, sizeof(b), "HDR: mode=%d, display not probed yet (%s)",
            gHdrMode.load(), gLastNote.c_str());
        return b;
    }
    snprintf(b, sizeof(b),
        "HDR: mode=%d %s | panel peak=%.0f nits min=%.3f | colourSpace=%u (%s) "
        "| paperWhite=%u nits",
        gHdrMode.load(),
        gLastOutput.hdrActive ? "ACTIVE" : "display is in SDR mode",
        gLastOutput.maxLuminance, gLastOutput.minLuminance,
        gLastOutput.colorSpace, colorSpaceName(gLastOutput.colorSpace),
        hdrPaperWhiteNits());
    return b;
}

// ---------------------------------------------------------------------------
// PQ / sRGB reference math (matches the HLSL in dx12_device.cpp)
// ---------------------------------------------------------------------------

float hdrSrgbToLinear(float v) {
    if (v <= 0.0f) return 0.0f;
    if (v >= 1.0f) return 1.0f;
    return (v <= 0.04045f) ? (v / 12.92f)
                           : std::pow((v + 0.055f) / 1.055f, 2.4f);
}

float hdrLinearToSrgb(float v) {
    if (v <= 0.0f) return 0.0f;
    if (v >= 1.0f) return 1.0f;
    return (v <= 0.0031308f) ? (v * 12.92f)
                             : (1.055f * std::pow(v, 1.0f / 2.4f) - 0.055f);
}

float hdrLinearToPq(float nits) {
    // SMPTE ST 2084 EOTF^-1. `nits` is absolute luminance; the code is
    // normalised to 10,000 nits.
    const float m1 = 0.1593017578125f;
    const float m2 = 78.84375f;
    const float c1 = 0.8359375f;
    const float c2 = 18.8515625f;
    const float c3 = 18.6875f;
    float y = nits / 10000.0f;
    if (y < 0.0f) y = 0.0f;
    const float yp = std::pow(y, m1);
    return std::pow((c1 + c2 * yp) / (1.0f + c3 * yp), m2);
}

float hdrPqToLinear(float pq) {
    const float m1 = 0.1593017578125f;
    const float m2 = 78.84375f;
    const float c1 = 0.8359375f;
    const float c2 = 18.8515625f;
    const float c3 = 18.6875f;
    if (pq <= 0.0f) return 0.0f;
    const float p = std::pow(pq, 1.0f / m2);
    const float num = std::max(p - c1, 0.0f);
    const float den = c2 - c3 * p;
    if (den <= 1e-9f) return 10000.0f;
    return 10000.0f * std::pow(num / den, 1.0f / m1);
}

float hdrSdrToPq(float sdrValue) {
    const float lin = hdrSrgbToLinear(sdrValue);
    return hdrLinearToPq(lin * (float)gPaperWhite.load());
}

float hdrPqToSdr(float pqCode) {
    const float nits = hdrPqToLinear(pqCode);
    const float lin = nits / (float)gPaperWhite.load();
    return hdrLinearToSrgb(lin);
}

namespace {
inline uint8_t to8(float v) {
    const float c = v * 255.0f + 0.5f;
    if (c <= 0.0f) return 0;
    if (c >= 255.0f) return 255;
    return (uint8_t)c;
}
}  // namespace

void hdrDecodeTexelToSdr8(const uint8_t* texel, DXGI_FORMAT format,
    uint8_t outRgba[4]) {
    if (!texel || !outRgba) return;
    if (format == kHdrSwapChainFormat) {
        uint32_t v = 0;
        std::memcpy(&v, texel, 4);
        const float r = (float)(v & 0x3FFu) / 1023.0f;
        const float g = (float)((v >> 10) & 0x3FFu) / 1023.0f;
        const float b = (float)((v >> 20) & 0x3FFu) / 1023.0f;
        const float a = (float)((v >> 30) & 0x3u) / 3.0f;
        outRgba[0] = to8(hdrPqToSdr(r));
        outRgba[1] = to8(hdrPqToSdr(g));
        outRgba[2] = to8(hdrPqToSdr(b));
        outRgba[3] = to8(a);
        return;
    }
    outRgba[0] = texel[0];
    outRgba[1] = texel[1];
    outRgba[2] = texel[2];
    outRgba[3] = texel[3];
}

}  // namespace dx12mc
