#pragma once

// ===========================================================================
// rt_hand_denoise - classical ("hand") spatiotemporal denoiser for the RT sun
// shadow visibility signal, running BEFORE AMD FSR Ray Regeneration.
//
// Why this stage exists
// ---------------------
// The canonical FSR "Redstone" chain is:
//     ray samples -> hand denoiser -> FSR Radiance Caching -> FSR Ray
//     Regeneration -> FSR Upscaling -> FSR Frame Generation
// This renderer implemented every stage except the hand denoiser: the raw
// ray-traced visibility mask went straight into AMD's ML denoiser. That works,
// but the ML denoiser is fed 1-2 spp of pure noise and has to do 100% of the
// work itself. A cheap classical pre-filter is what the architecture expects,
// and it directly attacks residual shadow noise / shimmer.
//
// What it does
// ------------
//   SPATIAL   cross-bilateral (a.k.a. joint-bilateral) filter whose weights come
//             from the *guides*, never from the signal: depth difference and the
//             depth-derived surface normal. Filtering only across "same surface"
//             pixels is what preserves shadow edges between different surfaces
//             while smoothing the stochastic sun-visibility noise on one
//             surface. A signal-space edge stop is deliberately NOT used - the
//             shadow boundary we want to soften lives inside one surface (the
//             penumbra), so stopping on signal gradients would preserve exactly
//             the noise we are trying to remove.
//   TEMPORAL  reprojects last frame's result with the SAME camera motion vectors
//             FSR 4 / Ray Regeneration already consume, and rejects history with
//             the standard TAA neighbourhood clamp: the reprojected history is
//             clamped into the min/max box of the current frame's spatially
//             filtered signal over a 3x3 window. Disocclusions and fast motion
//             fall outside that box and are rejected instead of smeared.
//
// Motion policy
// -------------
// History is dropped through the shared per-frame camera motion metric
// (rt_motion_policy.h / ngx_dlss_render.cpp) via the new, backward-compatible
// stage id NGX_MOTION_STAGE_HAND_DENOISE. A hard renderer reset (a) also drops
// this stage's history, and the graduated band (32..64 px) tightens the
// accumulation weight instead of dropping it.
//
// Flags / fallbacks
// -----------------
//   rt_hand_denoise = 0 (default) -> this module is never entered. No GPU
//   resources, no dispatches, no log lines: the command stream is byte
//   identical to the pre-hand-denoiser build.
//   Any failure (no device, no FSR4 depth/MV capture, PSO creation, dispatch)
//   logs once and returns false; the caller then feeds Ray Regeneration the raw
//   mask exactly as before. The client never crashes.
//
// Honest limits (unchanged by this stage)
// ---------------------------------------
//   * Minecraft motion vectors are camera-only. Entities, particles, the player
//     hand and animated geometry carry no motion vector, so their ghosting
//     cannot be detected by the reprojection here (or by any MV-based TAA).
//   * Frame Generation interpolates shading discontinuities it is given; a
//     denoiser cannot change what FG does between two real frames.
//   * The signal is single-channel visibility; this stage has no albedo /
//     radiance information and therefore cannot invent detail, only average
//     stochastic samples.
// ===========================================================================

#include <string>

#include "dx12_device.h"

namespace dx12mc {

struct RtHandDenoiseConfig {
    // Mirrors Dx12Config.isRtHandDenoiseActive() (rt_shadows=1 AND
    // rt_hand_denoise=1). Env override: DX12_RT_HAND_DENOISE=0|1 (read once).
    bool enabled = false;
    // 0..1. Drives BOTH the spatial tap radius and the maximum history weight:
    //   strength >= 0.70 -> 5x5 spatial taps, else 3x3
    //   historyMaxWeight  = clamp(0.50 + 0.45 * strength, 0, 0.95)
    // 0.6 (default) is the measured sweet spot: ~4 frame time constant, no
    // visible crawl at rest, recovers from a large MV within one frame.
    float strength = 0.6f;
};

void rtHandDenoiseSetConfig(const RtHandDenoiseConfig& cfg);
RtHandDenoiseConfig rtHandDenoiseGetConfig();

// True once a dispatch has succeeded; diagnostics only (the dispatch re-checks
// everything every frame).
bool rtHandDenoiseIsActive();

// Drop temporal history (scene change / resize / config change).
void rtHandDenoiseReset();

// Release all GPU resources. Safe to call multiple times / before any dispatch.
void rtHandDenoiseShutdown();

// One-line status for logs / settings UI.
std::string rtHandDenoiseStatusText();

// Per-frame camera subset the filter needs. Same byte layout as the
// RtDenoiseCamera fields of the same name (JOML / row-vector convention).
struct RtHandCamera {
    float viewProj[16] = {};      // world -> clip (current)
    float invViewProj[16] = {};   // clip -> world (current)
    float position[3] = {};       // world-space camera position
};

// ---------------------------------------------------------------------------
// One frame of the hand denoiser.
//
//   ctx          recording command list (caller owns begin/end)
//   visibility   the RT shadow mask UAV that rtDispatch just wrote; read-only
//                here. Accepts RGBA16_FLOAT (R = visibility in [0,1]) or
//                R16_FLOAT - the SRV format is taken from the resource.
//   outHand      caller-owned R16_FLOAT texture with UAV; receives the filtered
//                signal, left in PIXEL_SHADER_RESOURCE for the composite path
//                or transitioned by the caller for Ray Regeneration.
//   renderW/H    render resolution (1286x723 at render_scale=67)
//
// Returns false with err set on any failure (caller must fall back to the raw
// mask). Never throws.
// ---------------------------------------------------------------------------
bool rtHandDenoiseDispatch(CommandContext* ctx, Dx12Object* visibility,
    Dx12Object* outHand, const RtHandCamera& camera, UINT renderW, UINT renderH,
    std::string& err);

// Diagnostics of the last successful/failed dispatch.
struct RtHandDenoiseInfo {
    bool enabled = false;
    bool ok = false;
    UINT width = 0;
    UINT height = 0;
    int spatialRadius = 1;          // 1 => 3x3, 2 => 5x5
    float historyMaxWeight = 0.0f;  // max history contribution
    float relaxation = 1.0f;        // graduated rejection multiplier this frame
    bool reset = false;             // history was dropped this frame
    bool resetViaMotion = false;    // ... because of the shared motion metric
    float motionMaxPx = 0.0f;       // shared metric value for this frame
    long long frames = 0;
    long long resets = 0;
};
bool rtHandDenoiseLastInfo(RtHandDenoiseInfo& out);

// ---------------------------------------------------------------------------
// Self-test / measurement harness (no JVM - also exported as a plain C symbol
// so a standalone process can load the DLL and run it, exactly like
// rtDenoiseSmokeTestStandalone).
//
// Runs the REAL spatial + temporal shaders and, optionally, the REAL AMD
// Ray Regeneration pass on top of them, on a synthetic but fully consistent
// scene (perspective camera, ground plane, 2 spp stochastic sun visibility).
// It then reads the results back and reports:
//   * stdev of the signal inside a penumbra ("shadow") region  -> noise
//   * mean |frame_t - frame_{t-1}| inside that region          -> crawl at rest
//   * frames to converge after a 96 px scene jump              -> ghosting
//   * contrast kept between a fully lit and a fully shadowed region -> smearing
// All numbers go to the native file sink (dll-diag.log).
// ---------------------------------------------------------------------------
std::string rtHandDenoiseSmokeTest(const char* outPrefix);

}  // namespace dx12mc
