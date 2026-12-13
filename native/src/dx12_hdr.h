#pragma once

// ---------------------------------------------------------------------------
// HDR10 presentation (Rec.2020 primaries + SMPTE ST 2084 PQ transfer) for the
// DXGI flip-model swapchain.
//
// Scope: this makes the renderer *present* its existing SDR-authored image on
// an HDR display with the correct HDR10 signalling (10-bit PQ in Rec.2020).
// The world pipeline is still SDR (the colour target is RGBA8 already
// gamma-encoded), so paper white is the only absolute-luminance anchor: SDR
// 1.0 maps to `hdr_paper_white_nits` (203 nits by default, the reference white
// Windows uses for SDR content in an HDR desktop). There is no extra highlight
// headroom to recover until the world pass renders linear HDR.
//
// Config (mode):
//   0 = off  (SDR 8-bit swapchain - the shipped default; byte-identical path)
//   1 = auto (HDR10 iff the output the window is on currently reports a PQ /
//             scRGB colour space, i.e. Windows "Use HDR" is on)
//   2 = force (HDR10 even when the output reports SDR; for probes and for
//             HDR-capable displays whose HDR toggle is off. Falls back to SDR
//             if the presentation path rejects the colour space.)
// ---------------------------------------------------------------------------

#ifndef NOMINMAX
#define NOMINMAX
#endif

#include <windows.h>
#include <dxgi.h>
#include <dxgi1_4.h>

#include <cstdint>
#include <string>

namespace dx12mc {

enum : int {
    kHdrOff = 0,
    kHdrAuto = 1,
    kHdrForce = 2,
};

// Swapchain format used when HDR10 is active.
constexpr DXGI_FORMAT kHdrSwapChainFormat = DXGI_FORMAT_R10G10B10A2_UNORM;
// Colour space set on the swapchain when HDR10 is active (DXGI_COLOR_SPACE_TYPE
// value 12; spelled numerically so older SDK headers still compile).
constexpr UINT kHdrColorSpace = 12;   // DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
constexpr UINT kSdrColorSpace = 0;    // DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709

// Push the config (Java Dx12Backend.pushHdrConfig -> JNI). Safe before the
// device/surface exists; the surface path reads it.
void hdrSetConfig(int mode, int paperWhiteNits);
int hdrMode();
// True when the config asks for HDR10 (auto or force). The display may still
// turn it down -> the surface then stays SDR.
bool hdrRequested();
unsigned hdrPaperWhiteNits();
// Peak luminance of the most recently detected output, nits (0 = unknown).
float hdrDisplayPeakNits();

struct HdrOutput {
    bool valid = false;
    bool hdrActive = false;   // desktop is presenting HDR on this output
    UINT colorSpace = 0;      // DXGI_OUTPUT_DESC1::ColorSpace
    float minLuminance = 0.0f;
    float maxLuminance = 0.0f;
    float maxFullFrameLuminance = 0.0f;
    RECT desktopRect{};
    bool primary = false;
};

// Detects the output that contains (or is nearest to) the window.
// Never throws; returns false with err set when no output can be queried.
bool hdrDetectOutput(HWND hwnd, HdrOutput& out, std::string& err);

// Picks the swapchain format for a window and reports whether HDR10 was
// selected. `note` always receives a one-line human-readable reason. The
// decision is cached briefly (2 s) per window so a resize storm does not
// re-enumerate adapters every call; callers may force a re-check by passing
// the same window after the TTL.
DXGI_FORMAT hdrChooseSwapChainFormat(HWND hwnd, bool* outHdr, std::string& note);

// Sets the swapchain colour space. Returns false with err set when the
// presentation path does not support the requested space; callers must then
// fall back to an SDR swapchain (a 10-bit buffer without a colour space would
// present the wrong transfer function).
bool hdrApplyColorSpace(IDXGISwapChain3* sc, bool hdr, std::string& err);

// One-line status for logs / the settings screen.
std::string hdrStatusText();

// ---------------------------------------------------------------------------
// CPU reference of the blit-shader conversion. Used by the readback/dump
// diagnostics (PQ -> SDR) and by the off-box harness to check the GPU.
// ---------------------------------------------------------------------------
float hdrSrgbToLinear(float v);
float hdrLinearToSrgb(float v);
// Absolute luminance in nits -> PQ code, 0..1 (1.0 == 10,000 nits).
float hdrLinearToPq(float nits);
// PQ code -> absolute luminance in nits.
float hdrPqToLinear(float pq);
// sRGB-encoded SDR value 0..1 -> PQ code 0..1 at the configured paper white.
float hdrSdrToPq(float sdrValue);
// Inverse of hdrSdrToPq: PQ code -> SDR-encoded 0..1.
float hdrPqToSdr(float pqCode);
// Decodes one swapchain texel to SDR-equivalent 8-bit RGBA. Supports
// R8G8B8A8_UNORM (pass-through) and R10G10B10A2_UNORM (PQ decoded back to
// sRGB, so readbacks/dumps stay comparable between SDR and HDR sessions).
void hdrDecodeTexelToSdr8(const uint8_t* texel, DXGI_FORMAT format,
    uint8_t outRgba[4]);

}  // namespace dx12mc
