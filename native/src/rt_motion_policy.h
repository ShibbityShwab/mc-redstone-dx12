#pragma once

// ===========================================================================
// rt_motion_policy - per-frame screen-space motion metric + reset policy for
// the temporal stages of the DX12 renderer.
//
// Why this exists
// ---------------
// Three temporal stages accumulate history and can ghost when the camera moves
// fast: the FSR 4 upscaler, the FSR Ray Regeneration ("RayRegen") denoiser and
// AMD FSR Frame Generation. All three consume the SAME camera-derived motion
// vector capture (ngx_dlss_render.cpp, kMvShader). Before this module, every
// one of them only reset its history on init / resize - never on motion.
//
// What it computes
// ----------------
// A cheap, CPU-side estimate of "how many render pixels does a static world
// point move this frame". It is derived from the *same* matrices the motion
// vector shader uses (curVP, prevVP, invVP) and reproduces that shader's
// reprojection math exactly:
//
//     world  = clip_ndc * invVP ; world /= world.w
//     cur    = world * curVP  ; prev = world * prevVP
//     mv_px  = (prevNdc - curNdc) * (0.5 * W, -0.5 * H)
//
// The estimate is sampled over a frustum lattice at a few reference distances
// (default 4 / 8 / 16 blocks) instead of being reduced from the actual MV
// texture. That is deliberate:
//   * a GPU reduction would need a UAV + a readback and would stall the CPU,
//     and a delayed readback would reset one frame too late;
//   * a raw max over the MV texture is dominated by far-plane / grazing pixels
//     and would fire constantly.
// The trade-off is documented honestly: this metric is a *predictor* ("how
// much does a static surface at 4 blocks move"), not a histogram of the MV
// texture. It is monotonic in camera angular + translational velocity, which
// is all the reset heuristic needs.
//
// What it deliberately is NOT
// ---------------------------
// Minecraft motion vectors are camera-only (no per-object motion). Entities,
// particles, the player hand and animated geometry have no MV at all, so their
// ghosting cannot be detected or fixed by this or any motion-vector metric.
// See the report that shipped with this file.
//
// This translation unit is pure C++17: no D3D12, no Windows headers. That is
// intentional - it lets tools/rt-motion-harness compile and exercise the exact
// same code off-box (see that directory), so the metric and the policy can be
// validated without launching Minecraft.
// ===========================================================================

namespace dx12mc {

// ---------------------------------------------------------------------------
// Metric
// ---------------------------------------------------------------------------

// Camera inputs for one frame. The matrices are the ones handed to the motion
// vector shader: row-major storage, row-vector convention (v' = v * M), i.e. a
// direct memcpy of a column-major (JOML/OpenGL) matrix. See ffx_denoiser.h for
// the compatibility table that documents exactly this convention.
struct RtMotionInputs {
    const float* curVP = nullptr;    // 16 floats, world -> clip (current)
    const float* prevVP = nullptr;   // 16 floats, world -> clip (previous)
    const float* invVP = nullptr;    // 16 floats, clip -> world (current)
    float camPos[3] = { 0.0f, 0.0f, 0.0f };
    unsigned renderW = 0;            // motion vectors live at render resolution
    unsigned renderH = 0;
};

struct RtMotionEstimate {
    // False when no sample survived validation (zero / degenerate matrices, or
    // a depth convention this estimator cannot interpret). Consumers must then
    // do nothing: never reset on an unknown metric.
    bool valid = false;
    // Worst sampled |mv| over the whole lattice, in render pixels.
    float maxPx = 0.0f;
    // 99th percentile of the same samples. Tracks maxPx but resists a single
    // grazing-corner outlier, so it is the more useful long-term tunable.
    float p99Px = 0.0f;
    float meanPx = 0.0f;
    // Distance (world units) of the closest reference plane that could be
    // reached through invVP. Logged so the threshold can be interpreted.
    float nearestPlane = 0.0f;
    int samples = 0;   // samples that passed validation
    int planes = 0;    // distinct reference distances used
    // Render height the estimate was built for. The metric is in render
    // pixels, so a 1440p target produces exactly 2x the displacement of a 720p
    // target for the same camera rotation; the policy scales its thresholds by
    // renderH/720 so "soft at ~4 deg, reset at ~10 deg" holds at every
    // resolution (2026-12-10, RR pop-in fix).
    unsigned renderH = 0;
};

// Builds the estimate for one frame. Pure function of its inputs; never
// touches the GPU, never throws, ~650 4x4 transforms (a few microseconds).
RtMotionEstimate rtMotionEstimateFromCamera(const RtMotionInputs& in);

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

// Reset thresholds. `resetPx` is the key exposed as `rt_denoise_motion_reset`
// (native default 160 px, env override DX12_RT_DENOISE_MOTION_RESET, 0 = off).
//
// 2026-12-10 (RR pop-in fix): the previous defaults (reset 64 / soft 32) fired
// graduated rejection at ~2 deg of yaw and hard resets at ~4.5 deg of yaw at
// 1280x720, i.e. halfway through a normal mouse flick. Minecraft's motion
// vectors are camera-only, so a pure rotation reprojects EXACTLY - rejecting
// history for it only produced visible pops/smearing without removing any
// actual ghosting. New defaults put soft at ~4 deg and reset at ~10 deg of yaw
// at 720p, so ordinary looking keeps full accumulation and only violent flicks
// (or a real teleport) trade history for stability. Measured with the
// small-yaw-step scenario: before the change relax hit 0.5 during ordinary
// 2 deg steps and resets fired 2-5 times per 30 deg; after it, relax stays 1.0
// through the whole sweep and resets only appear on the harness pose jumps.
struct RtMotionPolicyConfig {
    // Metric value at which the stage resets its temporal history. 0 disables
    // the whole feature (the metric is still computed and logged).
    float resetPx = 160.0f;
    // Metric value at which *graduated* history rejection starts (the denoiser
    // lowers its disocclusion threshold from here up to the reset threshold).
    float softPx = 64.0f;
    // Minimum number of frames between two hard resets of the same stage.
    // This is what stops extreme motion from turning into a permanently noisy
    // image: a sustained fast glide resets at most once per `cooldownFrames`.
    int cooldownFrames = 6;
    // Hysteresis: the "extreme" latch - once entered at resetPx - is only left
    // when the metric drops below resetPx * exitFraction.
    float exitFraction = 0.75f;
};

// Per-stage state. Every consumer (denoiser, upscaler, frame generation) keeps
// its own instance: each has its own history and therefore its own cooldown.
struct RtMotionPolicyState {
    bool extreme = false;         // latched, hysteretic
    // Deliberately starts large: before the first history drop the throttle
    // window is open, so a flick that starts on frame 1 can reset immediately.
    int framesSinceReset = 1000;
    long long frames = 0;         // frames observed
    long long resets = 0;         // hard resets issued
    long long aboveSoft = 0;      // frames with metric >= softPx
    long long aboveReset = 0;     // frames with metric >= resetPx
    float relax = 1.0f;           // last graduated rejection strength (1 = off)
};

struct RtMotionDecision {
    bool reset = false;     // the stage must discard its history this frame
    bool extreme = false;   // latched extreme-motion state
    float relax = 1.0f;     // graduated rejection strength, 1.0 .. 0.5
};

// Advances one frame of one stage. Semantics:
//   * still / walking   : reset = false, relax = 1.0 (full accumulation)
//   * metric in (soft, reset) : relax ramps 1.0 -> 0.5 (more history rejected,
//     no reset, so the image stays stable)
//   * metric >= resetPx : the frame that ENTERS the extreme latch resets
//     immediately; while it stays extreme further resets are spaced by
//     `cooldownFrames`
//   * metric invalid / feature disabled : reset = false, latch cleared,
//     relax = 1.0 (never trade a ghost for a permanently noisy image)
RtMotionDecision rtMotionPolicyUpdate(RtMotionPolicyState& st,
    const RtMotionPolicyConfig& cfg, const RtMotionEstimate& est);

// One-line formatter for the log sink: "maxPx=.. p99Px=.. reset=0/1".
// `buf` must hold at least 160 chars. Returns buf.
char* rtMotionFormatLine(char* buf, int bufLen, const RtMotionEstimate& est,
    const RtMotionDecision& dec);

}  // namespace dx12mc
