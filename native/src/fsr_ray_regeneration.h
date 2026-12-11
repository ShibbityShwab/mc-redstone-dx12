#pragma once

// ===========================================================================
// AMD FSR Ray Regeneration 1.2.1 (FSR SDK 2.4 denoiser) - DX12 integration.
//
// Role in our renderer:
//   dx12_rt_scene.cpp traces exactly ONE shadow ray per pixel against the chunk
//   TLAS, so the visibility mask it writes is binary (0 or 1). Compositing that
//   mask directly produces hard-edged, temporally unstable shadow boundaries.
//   This module feeds the mask through AMD's ML denoiser in its *standalone
//   visibility* mode (1.2.1 added FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION and
//   FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION), which spatial-filters and
//   temporally accumulates it into a soft, stable penumbra at render
//   resolution, before FSR 4 upscales.
//
// Guide inputs (see fsr_ray_regeneration.cpp for the provenance table):
//   linearDepth   REAL      game depth (copied to R32_FLOAT by the same MV
//                           compute path FSR 4 already uses)
//   motionVectors REAL XY   same capture FSR 4 uses (camera-only MVs)
//                 SYNTH Z   prev.w - cur.w computed in the prepare pass
//   normals       REAL*     *from rt_gbuffer: depth-derived but written ONCE and
//                           shared with the hand denoiser (P1). The legacy path
//                           (the legacy fallback) still derives its own copy.
//   roughness     TABLE     0.70 default block / 0.05 water, from rt_gbuffer
//   materialType  TABLE     0 = default opaque, 2 = water
//   albedo        ESTIMATED from the rendered colour / illuminant model, then
//                           sqrt-encoded as ffx_denoiser.h asks (P1/P2)
//   signal        RADIANCE  albedo * N.L * visibility * sunStrength, denoised
//                           under FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE (P2), then
//                           resolved back to a visibility multiplier so the
//                           composite math is unchanged
//
// Design rules:
//   - The denoiser is opt-in (rt_denoise=1). When disabled this module is
//     never entered, so the raw-mask composite stays byte-identical.
//   - Every failure (missing DLL, context creation failure, missing depth/MV
//     capture, dispatch failure, native exception) logs once and returns false
//     so the caller falls back to the raw composite. The client never crashes.
//   - Follows the ffx-api loader pattern already proven in fsr4_upscale.cpp:
//     LoadLibraryW + GetProcAddress for ffxCreateContext / ffxQuery /
//     ffxConfigure / ffxDispatch / ffxDestroyContext.
// ===========================================================================

#include <string>

#include "dx12_device.h"

namespace dx12mc {

// Which standalone visibility signal the denoiser context is created with.
// Both are single-channel [0,1] signals, which is exactly what our binary
// sun-visibility mask is.
enum class RtDenoiseSignal : int {
    // Default: the standalone visibility mode 1.2.1 added. Measured to be a pure
    // passthrough for a deterministic binary mask (see the report), so it is not
    // the default in Dx12Config any more.
    SpecularOcclusion = 0,      // FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION
    AmbientOcclusion = 1,       // FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION
    // The sun-shadow mode: input is ray hit distance (FP16_MAX = fully
    // exposed), output is visibility in [0,1], and `angularRadius` *controls the
    // width of the penumbra* (ffx_denoiser.h). This is what turns a 1-spp hard
    // edge into a soft penumbra.
    DominantLight = 2,          // FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY
};

struct RtDenoiseConfig {
    // Mirrors Dx12Config.isRtDenoiseActive() (rt_shadows=1 AND rt_denoise=1).
    bool enabled = false;
    // RtDenoiseSignal. Env overrides (for A/B runs, read once at startup):
    //   DX12_RT_DENOISE_SIGNAL = specular | ao | dominant
    //   DX12_RT_DENOISE_ANGULAR_RADIUS = <radians, default 0.00465 = the sun>
    int signal = (int)RtDenoiseSignal::DominantLight;
    float angularRadius = 0.00465f;
    // The direct-diffuse route is AUTOMATIC, not a switch: whenever rt_gbuffer
    // has built this frame's guides (the Java driver builds them only while the
    // denoiser is active, i.e. rt_denoise=1) this module creates/uses the
    // FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE contract, the albedo is sqrt-encoded per
    // the ffx_denoiser.h contract, and the denoised radiance is resolved back to
    // a visibility multiplier before the composite. When no guides exist (first
    // frames, a failed build, or the standalone smoke test) the original
    // dominant-light-visibility path runs unchanged, which is the fallback.
    // Verified 2026-12-09: see docs/G-BUFFER-2026-12-09.md.
    // Diagnostics-only calibration of the radiance->visibility resolve:
    //   visibility = gain * denoised_radiance / (albedo * N.L * sun)
    // The shipped value is exactly 1.0 (the inverse of the forward model). Any
    // other value exists solely to MEASURE a residual scale bias of the
    // denoiser without rebuilding; env override DX12_RT_GBUF_RESOLVE_GAIN.
    float gbufResolveGain = 1.0f;
    // Synthesised (documented) albedo: only used by the legacy visibility path.
    float diffuseAlbedo = 0.25f;
    float specularAlbedo = 0.04f;
    // Radius (render pixels) of the per-pixel, per-frame rotated disk tap applied
    // to the binary mask. This is what turns a deterministic hard edge into a
    // *stochastic* visibility estimate whose local mean is a soft ramp - i.e.
    // something the denoiser actually has noise to remove. 0 disables it (the
    // denoiser then passes the hard mask through unchanged).
    // Env override: DX12_RT_DENOISE_PENUMBRA=<pixels>
    float penumbraPixels = 2.5f;
};

// Per-frame camera data. All 16-float arrays use the exact byte order produced
// by JOML Matrix4f.get(float[]), i.e. the same convention the existing RT
// shadow uniform and the ffx-api DX12 backend expect.
struct RtDenoiseCamera {
    float viewProj[16] = {};      // world -> clip (current frame)
    float invViewProj[16] = {};   // clip -> world (current frame)
    float prevViewProj[16] = {};  // world -> clip (previous frame)
    float view[16] = {};          // world -> view (ffx dispatchDesc.view)
    float projection[16] = {};    // view -> clip unjittered (dispatchDesc.projection)
    float position[3] = {};       // world-space camera position
    // Direction from the light source to the target, i.e. -sunDir. Used by the
    // dominant-light-visibility signal (direction + angularRadius define the
    // penumbra cone).
    float lightDirection[3] = { 0.0f, -1.0f, 0.0f };
};

void rtDenoiseSetConfig(const RtDenoiseConfig& cfg);
RtDenoiseConfig rtDenoiseGetConfig();

// True once the library resolved AND a denoiser context exists. The Java side
// only reads this for status text; the dispatch itself re-checks everything.
bool rtDenoiseIsActive();

// Drop temporal history and allow one more context-creation attempt.
void rtDenoiseReset();

// Release context + GPU resources + unload the DLLs (device teardown / flag
// turned off). Safe to call multiple times, safe to call before any dispatch.
void rtDenoiseShutdown();

// One-line status for the log / settings screen.
std::string rtDenoiseStatusText();

// ---------------------------------------------------------------------------
// Per-frame work: prepare guide inputs, dispatch the denoiser.
//
//   ctx          recording command list (caller owns begin/end)
//   visibility   RGBA16_FLOAT RT shadow mask, R = visibility in [0,1]
//                (the UAV that rtDispatch just wrote; PIXEL_SHADER_RESOURCE)
//   outDenoised  caller-owned R16_FLOAT texture with UAV; receives the result
//   renderW/H    render resolution (e.g. 1715x964 at render_scale=67)
//
// On success returns true, leaves the denoised R16_FLOAT result in
// PIXEL_SHADER_RESOURCE, and stores it in *outDenoised. On failure returns
// false with err set (caller must use the raw mask instead).
// ---------------------------------------------------------------------------
bool rtDenoiseDispatch(CommandContext* ctx, Dx12Object* visibility,
    Dx12Object* outDenoised, const RtDenoiseCamera& camera, UINT renderW, UINT renderH,
    std::string& err);

// ---------------------------------------------------------------------------
// Radiance-mode dispatch (rt_lighting=1): same DIRECT_DIFFUSE contract and the
// same resolve-to-visibility inverse, but the signal the denoiser filters is the
// RTGI radiance pass's linear radiance (radiance) instead of albedo*N.L*vis*sun.
// `reference` is the pass's unshadowed twin, used to rebuild the expected-lit
// irradiance the resolve divides by (dot(albedo, reference)), which cancels the
// albedo estimate exactly as the legacy branch does. `visibility` is still
// required by the shared guide path and is the fallback when the G-buffer guides
// are unavailable (then the legacy sun-mask signal runs unchanged).
// ---------------------------------------------------------------------------
bool rtDenoiseRadianceDispatch(CommandContext* ctx, Dx12Object* visibility,
    Dx12Object* radiance, Dx12Object* reference, Dx12Object* outDenoised,
    const RtDenoiseCamera& camera, UINT renderW, UINT renderH, std::string& err);

// Diagnostic summary of the last dispatch (input/output sizes + signal).
std::string rtDenoiseLastDispatchSummary();

// ---------------------------------------------------------------------------
// Direct-diffuse diagnostic: read back the CURRENT slot's radiance ring (the
// signal that was fed to the denoiser and the radiance it returned) and report
// their means plus the per-pixel transfer ratio. Only valid after a
// direct-diffuse dispatch.
//
// Why this exists: the resolved visibility is `denoised_radiance /
// expected_lit_radiance`, so if the denoiser systematically rescales its output
// the visibility is wrong by exactly that factor. This makes the factor
// measurable instead of inferred. A converged denoiser on a static pose must
// report ratio(means) ~= 1.00 and a large "within 5%" population; a warm-up ramp
// shows as a ratio well below 1 that climbs across the sampling series.
//
// Blocking (deviceWaitIdle) - diagnostics only. Returns false with a reason when
// there is no direct-diffuse dispatch yet (legacy path).
// ---------------------------------------------------------------------------
bool rtDenoiseRadianceStats(std::string& summary);

// ---------------------------------------------------------------------------
// Diagnostic probe of the LAST dispatch (blocking readback, deviceWaitIdle).
//
// Reads back the exact resources dispatchCore bound: the signal, the output and
// the depth/normal/motion guides, plus the dispatch descriptor's key fields
// (frameIndex, reset, jitter, light direction/emission/angularRadius, depth
// bounds, camera position, first matrix rows). Answers, with numbers:
//   - was the signal written at all (mean/min/max/histogram)?
//   - did the denoiser return 0, or the same scale as the input?
//   - are the guides sane (depth range, mean N.L, motion magnitude)?
// Logs one `rt-probe ...` line to dll-diag.log and returns it.
// ---------------------------------------------------------------------------
bool rtDenoiseProbeStats(std::string& summary);

// ---------------------------------------------------------------------------
// Motion-adaptive history rejection (see rt_motion_policy.h).
//
// The denoiser used to reset its temporal history only on init / resize, never
// on motion, so a fast camera move smeared the accumulated penumbra across the
// screen ("shadows ghost when I move really fast"). Every dispatch now:
//
//   1. computes the per-frame camera motion metric from the SAME matrices the
//      motion-vector capture uses (max / p99 pixel displacement of a static
//      surface at 4 / 8 / 16 blocks),
//   2. graduatly tightens the temporal-reprojection disocclusion threshold via
//      ffxConfigure while the metric is in the soft band (rejects more history
//      without dropping it, so the image cannot turn permanently noisy),
//   3. drops the history (FFX_DENOISER_DISPATCH_RESET) only when the metric
//      crosses `rt_denoise_motion_reset`, at most once per cooldown, so normal
//      walking / sprinting keeps accumulating and stays clean.
//
// Policy is shared with the other temporal stages through ngx_dlss_render.
// Config key: `rt_denoise_motion_reset` (pixels, default 64, 0 = disabled).
// Env override: DX12_RT_DENOISE_MOTION_RESET (also ..._SOFT / ..._COOLDOWN).
// ---------------------------------------------------------------------------

// Threshold in render pixels. 0 disables the motion feature (metric still logs).
// This is the native side of the `rt_denoise_motion_reset` config key: any
// JNI/Java owner can wire it with a single call, see the report.
void rtDenoiseSetMotionResetPixels(float px);
float rtDenoiseGetMotionResetPixels();

// Last frame's metric + decision (diagnostics / status text).
struct RtDenoiseMotionInfo {
    bool valid = false;
    float maxPx = 0.0f;
    float p99Px = 0.0f;
    float meanPx = 0.0f;
    float nearestPlane = 0.0f;
    int samples = 0;
    int planes = 0;
    float thresholdPx = 0.0f;
    bool reset = false;        // history was dropped this frame
    bool viaMotion = false;    // ... because of the motion metric (not init/resize)
    float relax = 1.0f;        // graduated rejection strength actually applied
    long long frames = 0;      // frames measured since start
    long long motionResets = 0;  // resets caused by motion
};
bool rtDenoiseLastMotion(RtDenoiseMotionInfo& out);

// ---------------------------------------------------------------------------
// Offscreen entry point for measurement harnesses (no JVM, no FSR4 capture):
// runs the exact same prepare + denoiser path as rtDenoiseDispatch, but with
// caller-supplied guide resources. Used by rt_hand_denoise_measure.cpp to
// measure "hand denoiser + Ray Regeneration" against raw on identical inputs.
// Returns false with err set on any failure.
// ---------------------------------------------------------------------------
bool rtDenoiseOffscreenDispatch(CommandContext* ctx, ID3D12Resource* visibility,
    ID3D12Resource* rawDepth, ID3D12Resource* rawMv, const RtDenoiseCamera& cam,
    UINT renderW, UINT renderH, ID3D12Resource* outRes, std::string& err);

// ---------------------------------------------------------------------------
// Self-test (no JVM): builds its own offscreen resources, runs the real
// prepare + denoiser path on a synthetic hard-edged mask for N frames, and
// writes raw-vs-denoised evidence files to `<outPrefix>-raw.pgm` and
// `<outPrefix>-denoised.pgm`. Returns a one-line PASS/FAIL summary.
// ---------------------------------------------------------------------------
std::string rtDenoiseSmokeTest(const char* outPrefix);

}  // namespace dx12mc
