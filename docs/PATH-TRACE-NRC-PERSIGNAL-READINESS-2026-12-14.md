# Path trace NRC / per-signal HDR / populated-proxy readiness — code trace and design (not implemented)

Status: design/blocker report requested by lead after C11 (`d44c9ce`) client validation and
history-contract tests (`20145f8`). **No NRC retraining, no extra per-signal accumulation and no
populated-entity pose were implemented in this report.** C8 remains reverted/unverified; path trace
remains opt-in (`rt_path_trace=1`, default 0).

## 1. What NRC currently trains on and consumes (concrete code path)

1. Java invokes the NRC frame path in
   `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java:3051`:
   `dx12NrcFrame(ctx, depthView, nrcPred, nrcGi, colorCopy, cameraBlock, width, height)`.
   The NRC GI sampling/composite hooks are at lines **566**, **1076**, **2204**, **2488**, **3051**.
2. Native `Bridge::nrc_frame` (`renderer/crates/native/src/state.rs:2573`) resolves only:
   `depth_view`, `prediction`, `composite` (RGBA16F `nrcGi`), `scene_color` (`colorCopy`),
   plus camera/config. It builds `NrcFrameInputs` at lines **2663–2675** and calls
   `radiance_cache.record_frame(&session.device, &mut inputs)` at line **2675**.
3. `NrcFrameInputs` (`renderer/crates/ffx/src/radiance_cache.rs:2377`) has **no path-trace texture,
   hit-distance, throughput or indirect-signal field**. `NrcRuntime` owns the fixed five provider
   buffers (`prediction_inputs`, `prediction_outputs`, `train_inputs`, `train_targets`, and
   prediction/composite contract — `NrcBuffers` around line 389; 44/12/4 B contract; config around
   lines 191–225).
4. `NrcRuntime::record_frame` (`radiance_cache.rs:3949`) records the frozen seven-kernel order:
   - **Stage A** at line **4187**: counters + metric + NRC grid emission;
   - **Stage C** at line **4195**: provider inference and training **on a training frame**;
   - **Stage B/D** at line **4254**: measured error, predictions → reduced-res texture,
     calibration and composite terms (`nrcGi`).
   Training targets are the NRC kernels' own emitted grid samples; the only full-res scene input is
   `colorCopy`/depth/camera. The path-tracer's four RGBA16F signals are not passed to this route.
5. The Java path-trace path runs later in the same frame:
   `Dx12RtShadowDriver.java:1201–1209` is the `if (pathTraceOn)` hook (entity proxy upload at
   `1209`), after the hybrid composite/NRC stage. Native `rt_dispatch_path_trace`
   (`state.rs:3739`) writes direct/indirect diffuse and direct/indirect specular; the four-signal RR
   dispatch is at `state.rs:3920`/`rayregen.rs:1086`. Java `Dx12PathTracePass` consumes the RR-
   denoised targets plus the raw `colorCopy` carrier; **NRC prediction/composite is not an input to
   the path-trace composite**, and the path-trace indirect signal is not an NRC training target.
6. Therefore C11's NRC “active” log/evidence means the existing hybrid NRC route is still running
   on its old inputs. It does not mean NRC is trained on or consuming path-traced indirect light.

### Concrete blocker

NRC is an FFX Radiance Caching provider with a **fixed internal training/inference buffer
contract** (`PredictionInputs`, `PredictionOutputs`, `TrainInputs`, `TrainTargets`; radiance_cache.rs
lines 389–498) and a fixed shader pipeline whose A–D stages read only depth, camera, scene colour
and their own emitted samples. Feeding path-trace indirect light into training would require:

1. a new sample-emission bridge that converts path-trace primary hits (position, geometric normal,
   hit distance, throughput, indirect RGB, material ID/roughness) into the provider's
   `PredictionInputs`/`TrainInputs` layout and space, with clock/sample budgets;
2. a new native path-to-NRC frame ordering (currently NRC records before path trace; either move
   path trace before NRC or add a stage E/inference pass after path trace with its own command-list
   ordering and fences);
3. extending `NrcFrameInputs` and `NrcRuntime::record_frame` with the new signal/guide resources and
   a provider train dispatch after path-trace indirect exists, while preserving provider capacity,
   reset/clock and the existing hybrid fallback when any part fails;
4. consuming the predicted indirect radiance in `Dx12PathTracePass` before RR/composite (or adding it
   to `OutIndirectDiffuse`) with confidence/fallback to the current RR indirect signal;
5. validation/DRED and a benchmark proving NRC training error/variance improves without temporal
   ghosting or regressing the currently verified hybrid NRC path.

This is a multi-file provider/ABI/order-of-operations change, not a flag flip or an extra texture
bind. No code path in this repo currently accepts an external path-trace training buffer.

### Proposed safe implementation order (when pursued)

- **Phase N1 (opt-in, fallback only):** behind `rt_path_trace=1 && rt_nrc=1`, add an A/B-gated
  “path-NRC” route with a new native export that takes path-trace indirect + hit-distance textures
  and the existing guide/camera resources; train from a quarter-res hit reservoir; leave old NRC
  context and all hybrid behavior untouched when off. Write a distinct diag line only after a
  provider dispatch succeeds.
- **Phase N2:** allow `Dx12PathTracePass` to select predicted indirect (NRC) vs RR indirect with a
  bounded confidence blend and an immediate raw/RR fallback on missing/failed training; compare
  indirect signal variance and stable-stage images against the C11 baseline.
- Until N1/N2 are captured with validation/DRED, keep claiming only “NRC active on its existing
  hybrid inputs”.

## 2. True per-signal linear-HDR accumulation vs the current RR outputs

- `RayRegenRuntime::dispatch_path_trace` (`renderer/crates/ffx/src/rayregen.rs:1086`) creates a
  combined four-signal FFX Ray Regeneration context (`PATH_TRACE_RR_SIGNAL_FLAGS` at line 2344:
  `DIRECT_DIFFUSE | DIRECT_SPECULAR | INDIRECT_DIFFUSE | INDIRECT_SPECULAR`) and passes all four
  RGBA16F inputs/outputs plus the shared G-buffer guides. FFX RR **already performs temporal
  denoising/reprojection internally** and returns four denoised signals. Native then copies those
  denoised outputs back over the caller's four targets (state.rs RR block around lines 3900–3990).
- Therefore the four targets read by `Dx12PathTracePass` are the **final RR-denoised signals**.
  C11 (`COMPOSITE_HISTORY_PS`, `Dx12PathTracePass.java:134`, history ensure at `282`, active log at
  `556`) accumulates the **post-RR linear-light guided composite** in RGBA16F; it does **not**
  accumulate the four signals separately.
- A naive extra per-signal temporal accumulator *after* RR would be a second temporal filter over
  already-denoised signals. Likely costs: extra latency/ghosting, double-filtered direct light,
  need for per-pixel motion vectors/disocclusion and four independent history lifetimes/barriers;
  with static camera it would mostly only add output history persistence already provided by RR
  and C11. It could add real value only for: independent confidence-based clamping of RR indirect
  artifacts, rejecting RR temporal bleed across disocclusions, or preserving raw signals when
  `rt_denoise=0` and RR is bypassed.
- If pursued, the clean design is **before mixing, per-signal:** allocate four RGBA16F raw or RR
  outputs + four separate RGBA16F history textures, reproject with G-buffer motion/depth, apply
  per-signal luminance/neighbourhood clamps and confidence weights, then feed the four accumulated
  signals into RR (if RR is to remain the final filter) or replace RR only under an explicit
  experiment key. This requires new native-owned histories + ABI/helper targets and validation; it
  should be A/B compared against the current C11 route and must not silently double-denoise.
- Current honest statement: **AMD RR outputs are the final temporally filtered per-signal data;
  C11 adds a linear-HDR temporal stabilizer over their guided composite, not a per-signal HDR
  history stack.** No extra per-signal accumulation was implemented here.

## 3. Populated entity/particle visual validation

- The deterministic GPU proxy probe (`renderer/crates/rt/tests/path_trace_gpu.rs`, commit
  `e1d7e1e`/`902ac2e`, lead-confirmed `entityProxyPixels=370`) proves the t6 analytic AABB path on
  the synthetic scene. The real showroom stage pose logs `entities=0 particles=0 boxes=0`; it has no
  proxy to visualize.
- Feasible follow-up without changing production code: add a **new showroom pose** (e.g.
  `stage-props`) whose commands summon dropped item entities / armor stands and emit particles near
  the stage camera, then capture `on` vs `pt-off` and a proxy-off control. Alternatively add a
  small world-side fixture builder; do not mutate the existing 27-row poses. This was not captured
  or committed here because no client lane was available in this worktree.

## 4. Bottom line

Substantive gaps remain real: NRC retraining on path-traced indirect light and true four-signal
HDR histories are **not** implemented. This report pins what the current NRC route trains on and
why it is blocked, confirms RR already provides per-signal temporal output, and gives the safe
design/fallback order for both. C11 and the passing GPU probe remain the latest verified behavior;
no Remix parity claim is made.
