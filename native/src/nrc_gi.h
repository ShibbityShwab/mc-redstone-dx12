#pragma once

// ===========================================================================
// NRC GI sampling loop - AMD FidelityFX Radiance Caching (NRC) 0.9.0 doing real
// work inside the D3D12 client.
//
// Stages (all behind rt_nrc, default 0):
//   A  emit NrcInput for a reduced-resolution sample grid (quarter-res by
//      default: one sample per 2x2 render pixels), counters filled by atomics
//   B  trace 2 diffuse bounces per training / hold-out sample against the
//      existing chunk TLAS (inline RayQuery), write trainTargets
//   C  per frame: INFERENCE, and TRAINING every nrc_train_every frames, with
//      sampleCounters managed explicitly by the app (cleared by our own kernel
//      at the top of the frame, so the readback shows exactly this frame's
//      emission - no CLEAR_* dispatch flags, nothing to race with)
//   D  predicted radiance -> reduced-res texture, composited as indirect
//      diffuse (or shown directly by the debug view)
//
// rt_nrc=0 means this file does nothing: no modules loaded, no context, no
// buffers, no dispatches, no log lines.  Every entry point early-outs on the
// config flag before touching the device.
// ===========================================================================

#include <cstdint>
#include <string>

#include <d3d12.h>

namespace dx12mc {

struct NrcGiConfig {
    int enabled = 0;
    int resDiv = 2;             // render pixels per grid sample (2 = quarter-res)
    int trainSamples = 2048;    // training samples traced per training frame
    int trainEvery = 1;         // frames between TRAINING dispatches
    int holdoutSamples = 256;   // held-out samples used for the error metric
    int holdoutEpoch = 96;      // frames a held-out set stays fixed
    // 0 = composite (default).  1..7 = debug views, see nrc_gi.hlsl
    // (NrcGiModulate): 1 prediction, 2 albedo, 3 masking weight,
    // 4 raw bilinear prediction, 5 GI term only, 6 surface normal,
    // 7 sun visibility.
    int debugView = 0;
    float roughness = 0.9f;     // perceptual roughness (constant, stated)
    float albedo = 0.6f;        // diffuse albedo input to the network (constant)
    float gain = 1.0f;          // composite blend (0 = untouched image, 1 = calibrated)

    // ---- GI composite (2026-12-09 visual integration) ---------------------
    // The prediction is applied IN PLACE OF a fraction of the existing lighting
    // rather than added on top of it:
    //     out = scene * (1 - giFraction*gain*mask) + prediction*albedo*gain*mask
    // giFraction is how much of the image's energy is attributed to the flat
    // "ambient" term the cache is supposed to replace.  The prediction is
    // converted into scene units by a MEASURED ratio (see NrcGiCalib), so the
    // mean of the added light equals the mean of the light that was removed and
    // the composite cannot brighten or darken the frame as a whole.
    float giFraction = 0.35f;
    // Bilateral-upample tolerances.  giMaskDepth is a RELATIVE view-distance
    // difference (0.06 = 6%); giMaskNormal is the minimum dot(n_cell, n_pixel).
    float giMaskDepth = 0.06f;
    float giMaskNormal = 0.75f;
    // The scene is display-encoded (RGBA8_UNORM, no _SRGB view), so the
    // composite de-gammas, adds in linear light and re-encodes.  This is the
    // "invert the tonemap for the addition" option, stated explicitly: the
    // preferred "add before tonemapping" is not reachable because this
    // composite runs after the world render, whose shaders have already
    // encoded the colour target.
    float displayGamma = 2.2f;
    // Mean albedo the illuminant calibration targets.  Only a scale: the shape
    // of the albedo estimate comes from the measured lighting.
    float albedoPrior = 0.45f;

    float maxRadiance = 10.0f;  // AMD's firefly clamp
    float maxRayDist = 128.0f;  // blocks
    float normalOffset = 0.05f; // shadow-ray origin bias, blocks
    float sunStrength = 3.0f;   // sun irradiance/pi scale
    float skyStrength = 0.9f;   // sky radiance scale

    // ---- learning-rate schedule (nrc_learning_rate / nrc_lr_*) ------------
    // 0 = do NOT override the provider's own learning rate (the only value that
    // leaves the provider exactly as it behaves today).  Any positive value is
    // pushed with FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE.  AMD's reference
    // RenderManager.cpp ships 0.002, which is why the config default is 0.002.
    float learningRate = 0.002f;
    // Exponential decay of the rate with the number of TRAINING frames since the
    // last reset: lr = base * 0.5^(trainedFrames / lrHalfLife), clamped at
    // base * lrFloor.  0 disables the decay (constant rate = AMD's reference).
    int lrHalfLife = 0;
    float lrFloor = 0.05f;

    // ---- scene-change reset heuristics (nrc_reset_*) ----------------------
    // The cache's input space is bbox-normalised, so the normalisation box is
    // part of the input encoding.  bboxSnapBlocks quantises it OUTWARD to a
    // world-aligned grid, which is what makes a standing player's encoding
    // stationary (a sliding box would reshuffle every input every few frames).
    // 0 disables quantisation (the pre-2026-12-09 behaviour).
    float bboxSnapBlocks = 64.0f;
    // Reset when the box change moves any scene position by more than this, in
    // normalised coordinates (0.05 = 5% of the box).  Chunk streaming that only
    // nudges the box does not fire; a new dimension / far teleport does.
    float resetBboxNorm = 0.05f;
    // Reset when the camera translates more than this in one frame (blocks).
    // Walking is ~0.1 block/frame, elytra ~2.5; a teleport is hundreds.
    float resetCameraBlocks = 16.0f;
    // Reset when the sun direction jumps by more than this in ONE frame
    // (degrees).  The day cycle moves ~0.005 deg/frame, so this only fires on a
    // dimension change / time set, never on the normal day cycle.
    float resetSunDeg = 5.0f;
    // Minimum frames between two resets (the first reset is exempt).
    int resetCooldown = 30;
};

// ---------------------------------------------------------------------------
// Session lifecycle.  Context creation compiles the driver's unrolled kernels
// and takes ~20 s the FIRST time in a process; nrcGiPrewarm() runs it on a
// worker thread so the frame path never has to.  Call it once, early (config
// load / world join), then nrcGiEnsure() on the render thread each frame until
// it returns true.
// ---------------------------------------------------------------------------
void nrcGiConfigure(const NrcGiConfig& cfg);
NrcGiConfig nrcGiGetConfig();

// Kick off module load + ffxCreateContext on a worker thread.  Idempotent.
// Safe to call when rt_nrc=0 (does nothing).
void nrcGiPrewarm(ID3D12Device* device, int renderW, int renderH);

// True once prewarm finished (successfully or not).  Non-blocking.
bool nrcGiPrewarmDone();
const char* nrcGiPrewarmError();

// Allocate buffers + compile the compute kernels for this render size, and
// bind the documented 44/12/4 contract.  Must be called on the render thread
// with the D3D12 device alive.  Returns true when the stage is ready to record.
bool nrcGiEnsure(ID3D12Device* device, int renderW, int renderH, std::string& err);

// True when the stage is ready (context + buffers + pipelines).
bool nrcGiReady();

// Release everything (device recreation, rt_nrc turned off, session end).
void nrcGiShutdown();

// One-line status for the periodic engine log.
std::string nrcGiStatus();

// ---------------------------------------------------------------------------
// Per-frame recording
// ---------------------------------------------------------------------------
struct NrcGiFrameParams {
    ID3D12Resource* depth = nullptr;  // reversed-Z depth, sky == 0.  The caller
                                      // guarantees NON_PIXEL_SHADER_RESOURCE.
    ID3D12CommandQueue* queue = nullptr;  // for the non-blocking readback fence
    // Reduced-res RGBA16_FLOAT UAV texture that receives the predictions.  The
    // caller owns the resource (the client creates it as a Dx12GpuTexture so the
    // composite pass can bind it directly); this stage only owns the UAV view
    // and leaves the texture in PIXEL_SHADER_RESOURCE at the end of every frame.
    ID3D12Resource* predTex = nullptr;
    // Full-res RGBA16_FLOAT UAV texture that receives the composite terms
    // (rgb = linear radiance to add, a = attenuation).  Caller-owned, same
    // contract as predTex.  Written by NrcGiModulate.
    ID3D12Resource* giTex = nullptr;
    // Display-encoded scene colour (RGBA8_UNORM): the copy of the world colour
    // made just before this stage runs (dx12CopyTextureToTexture leaves it in
    // COMMON).  This stage brackets it with COMMON -> NON_PIXEL_SHADER_RESOURCE
    // -> COMMON so the caller's tracked state stays correct.
    ID3D12Resource* sceneColor = nullptr;
    uint64_t sceneTlas = 0;           // GPU VA of the TLAS (dx12_rt_scene)
    float invViewProj[16] = {};       // column-major (JOML Matrix4f.get order)
    float cameraPos[3] = { 0, 0, 0 };
    float sunDir[3] = { 0, 1, 0 };    // unit, towards the sun
    int renderW = 0;
    int renderH = 0;
    // Optional scene AABB (world).  When present it becomes the cache's
    // position-normalization box, expanded immediately and shrunk on a timer so
    // the box never jitters.  Without it the box is camera +/- 48 blocks.
    bool haveSceneBounds = false;
    float sceneLower[3] = { 0, 0, 0 };
    float sceneUpper[3] = { 0, 0, 0 };
};

// Records the whole NRC frame into `list` (which must be open, and must not be
// inside a render pass).  Returns false + err on the first validation failure;
// the caller disables NRC for the session in that case.
bool nrcGiRecordFrame(ID3D12GraphicsCommandList* list, const NrcGiFrameParams& p,
    std::string& err);

// The prediction texture last passed to nrcGiRecordFrame (caller-owned).
ID3D12Resource* nrcGiPredictionTexture();
int nrcGiGridWidth();
int nrcGiGridHeight();
// The calibrated blend factor currently in effect (0..1): the composite gain
// knob, NOT the old "albedo * gain" multiplier.  The scene-unit conversion is
// measured on the GPU and applied inside NrcGiModulate, so nothing in the Java
// composite has to scale anything.
float nrcGiIndirectGain();

// ---------------------------------------------------------------------------
// Diagnostics.  The readback is polled, never waited on: the engine logs one
// line every few seconds and proves the counters transition as expected.
// ---------------------------------------------------------------------------
struct NrcGiDiag {
    bool valid = false;
    long long frame = 0;
    uint32_t counterInference = 0;   // sampleCounters[0] after the frame
    uint32_t counterTraining = 0;    // sampleCounters[1] after the frame
    // The clear kernel writes a canary + an echo of the parameters it saw, so a
    // host/shader parameter mismatch cannot look like "no samples were
    // produced". 0x00C0FFEE == the kernel really ran.
    uint32_t canaryClear = 0;
    uint32_t canaryGridCount = 0;
    int shaderGridCount = 0;
    int shaderGridW = 0;
    int shaderRenderW = 0;
    float predOut0[4] = {};   // predictionOutputs[0] as written by the provider
    float predIn0[12] = {};   // predictionInputs[0] as written by our emit pass
    int gridSamples = 0;
    int trainSamples = 0;
    int holdoutSamples = 0;
    float relL1Heldout = 0;          // mean |pred-target| / (|target| + 0.05)
    float absL1Heldout = 0;          // mean |pred-target| (max-component L1)
    float meanTargetHeldout = 0;
    int nHeldout = 0;
    float relL1Train = 0;
    float absL1Train = 0;
    float meanTargetTrain = 0;
    int nTrain = 0;
    // ---- convergence accounting (appended 2026-12-09) ---------------------
    // Written by the host, not read back from the GPU.
    int resets = 0;            // FFX_RADIANCE_CACHE_RESET dispatches so far
    float learningRate = 0;    // rate actually pushed on THIS frame (0 = default)
    float relL1HeldoutRolling = 0;  // mean relL1 over the last ~one holdout epoch
    int nRolling = 0;          // samples in that mean (0 = window not full yet)
    // Target-stability probe: mean |target_t - target_{t-1}| / |target_t| over
    // the held-out samples that were valid on both frames, i.e. the target
    // estimator's own frame-to-frame Monte-Carlo noise.  This is a FLOOR: no
    // prediction of the mean can score better than roughly this in relL1.
    float relDriftHeldout = 0;
    int nDrift = 0;            // samples in that mean (0 = probe off / epoch changed)

    // ---- GI composite accounting (appended 2026-12-09) --------------------
    // Measured on the GPU every frame by NrcGiCalib and logged with the metric
    // line.  "term" is luma(prediction * albedo) in the network's own units,
    // "scene" is the display-linearity-corrected luma of the rendered pixel.
    // The verdict on whether the prediction behaves like GI is decided by
    // whether term rises where the scene is structurally darker (shadow, side
    // walls, creases) rather than tracking the flat lit ground.
    float giRatio = 0;         // pred*albedo -> scene units (measured, this frame)
    float giKAmb = 0;          // ambient illuminant constant (scene linear)
    float giKSun = 0;          // sun illuminant constant (scene linear)
    float giMeanSceneLit = 0;     // up-facing, sun visible
    float giMeanSceneShadow = 0;  // up-facing, sun occluded
    float giTermFlat = 0;         // flat lit ground
    float giSceneFlat = 0;
    float giTermShadow = 0;       // shadowed cells (any orientation)
    float giSceneShadow = 0;
    float giTermSide = 0;         // side-facing (walls)
    float giSceneSide = 0;
    float giTermCorner = 0;       // normals disagree -> crease / corner
    float giSceneCorner = 0;
    int giCalSamples = 0;         // cells the calibration summed
    int giCalGroups = 0;          // groups that reported (sanity: expected 16)
};
bool nrcGiPollDiag(NrcGiDiag& out);

}  // namespace dx12mc
