# Feature gap archaeology — Redstone/FSR/RT claims vs code (2026-12-20)

Audit scope: commit `8c31d025be67da8769006d5a7955a08e1f5c911b` (`redstone-render`), read-only static audit.
No client, build, GPU probe or test was run. Findings below are code/static facts except where explicitly
marked as documented measurements or hypotheses.

Working-tree caveat: during the audit another actor modified `renderer/crates/ffx/src/motion.rs` and
`renderer/crates/native/src/state.rs` (uncommitted, adding `MotionStage::RayRegen` and passing a motion reset
into single- and four-signal RR). This report is pinned to HEAD; that partial patch does not fix jitter,
guide provenance, the albedo contract or RR context recreation. `docs/REFINEMENT/REMIX-ARCHITECTURE-PORT.md`
does not exist in this checkout; the root `docs/REMIX-ARCHITECTURE-PORT.md` and every other requested dated
doc were read.

## Summary

The opt-in path-traced route is still a raster-carrier-guided preview with an incorrect Ray Regeneration
contract, not a complete Redstone path tracer. The most important current defect is temporal/guide
inconsistency: path-trace rays are unjittered while RR is given the raster capture's jitter, RR's normals,
depth, motion and albedo come from a raster-derived G-buffer rather than path-trace hits, path-trace RR has
no reset on cuts/motion/recovery at HEAD, and it can permanently stop denoising after a size increase that
the provider context cannot cover.

Several claims are stronger than the implementation:

- FSR 4.1.2 upscaling runs, but the FSR4 sharpening path is unreachable, reactive/transparency inputs are
  always null, frame delta is fixed 16.667 ms, and the quality enum is display-only.
- Frame Generation 4.0.2 runs with HUD callback and async workloads, but the documented fast-motion gate
  (`fg_interp_gate_px`) is stored and logged only; it never changes `frameGenerationEnabled`. The visible
  "Frame Generation (Built-in)" and "Interpolation Weight" controls are explicitly recorded as having no
  GPU effect.
- NRC 0.9.0 runs on the default hybrid route's private emitted grid, but the path-trace-owned branch returns
  before NRC dispatch and never reads NRC output. `rt_nrc=1` is a no-op in path-trace mode with no status.
- The path tracer does not load materials or local lights unless `rt_lighting=1` or `rtx_lights=1` is also
  set. `rt_path_trace=1` alone silently uses neutral 0.8 albedo/0.7 roughness. Even with material loading,
  it has block-average materials, no UV/atlas or normal maps, no alpha-tested cutouts, primary-only AABB
  entity proxies, two-colour sky, opaque-only secondary rays, and an 8-bit raster carrier multiplied by
  heuristic gains rather than replaced by linear-HDR path radiance.
- "27 rows / mechanical COMPLETE / 0 gaps" is not visual product completion. The owner-review record itself
  says `awaiting_user_review`, and factory CASE-0002/CASE-0004 are narrow metric/performance closures, not
  proof of path-NRC integration or artifact-free FG/RR output.

Priority: fix the path-trace RR contract (R-001/R-002/R-003) before tuning visuals or promoting path trace;
then repair the dead FG gate and dead settings, then truthful FSR4/NRC settings, then full materials,
geometry and transport.

## Findings

### F01 — P0 — Path-trace RR temporal inputs do not describe its primary rays (R-001)

- Path-trace primary rays use pixel centres and camera basis only; the shader constant block has no jitter
  input (`renderer/crates/shaders/hlsl/rt_path_trace.hlsl:52-68,563-567`; constants written in
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java:332-410`).
- The shared G-buffer records the FSR4 capture jitter, and path-trace RR is explicitly passed it
  (`renderer/crates/native/src/state.rs:4157-4160,3915-3917`; `renderer/crates/ffx/src/rayregen.rs:1251-1254`).
  Thus RR reprojects/denoises as if the path-trace frame had been jittered when it was not.
- RR guides are raster-derived, not path-hit-derived. With path trace owning lighting, the G-buffer gets
  `visibility=0` and `colorCopy` (`Dx12RtShadowDriver.java:1650-1653`), falls back to capture/raster depth
  (`state.rs:4161-4177`), derives normals from depth neighbours and albedo from rendered colour
  (`renderer/crates/shaders/hlsl/rt_gbuffer.hlsl:203-295`), and writes a constant default roughness
  (`:277`). Path-trace primary normals/materials come from a different shader path.
- Static evidence: contract mismatch. Hypothesis for the observed directional ghost trails: RR history is
  guided/reprojected with geometry, sampling and material guides that do not match the path-traced primary
  surface. This needs the scripted-pan capture to attribute causally.

### F02 — P0 — C11 history is static-camera-only; moving-camera ghosting is not from it

`Dx12PathTracePass.historyContinuous` requires exact equality of camera position and every basis/tan-half
vector (`java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java:298-311`), and each frame copies
the current linear target over history (`:548-559`). On any camera movement history is disabled and the
current frame is re-seeded; it is a same-pose stabilizer, not reprojected or neighbourhood history. The
comment claiming "bounded neighbourhood clamp" (`:130-132`) is also inaccurate: the shader clamps only the
same pixel (`:141-146`). Therefore the owner's moving-camera ghost trails are primarily suspect in RR or the
guide/jitter contract, not this history.

### F03 — P0 — Path-trace RR reset/resize/fallback lifecycle is incomplete (R-003)

- At HEAD both RR routes pass `reset: false` (`renderer/crates/native/src/state.rs:2418,3917`). The shared
  motion pulse is only consumed by NRC (`state.rs:2662`), and `rayregen_path_trace` has no other
  reset/shutdown call.
- `ensure_context_flags` returns `ContextRecreateRequired` when the requested render size exceeds the
  context's creation size (`renderer/crates/ffx/src/rayregen.rs:723-739,1097`). `rt_dispatch_path_trace`
  catches every error as a warning and keeps raw preview (`state.rs:3919-3977`); it never waits idle, shuts
  down and recreates the context. Raising `render_scale` or window size can silently disable path-trace RR
  for the rest of the session while logs still count the path-trace dispatch as successful.
- No reset is sent on scene/dimension cuts, after a fail-open interruption/recovery, or on fast camera
  motion at HEAD. The uncommitted concurrent patch adds a RayRegen motion-reset stage; it does not address
  size recreation or the guide/jitter mismatches above.

### F04 — P0 — RR receives first-bounce albedo/F0 already baked into the four signals (R-002/F-011)

- Direct diffuse adds `albedo/pi * sunIrradiance * NdotL` and direct specular includes the F0-dependent GGX
  term (`renderer/crates/shaders/hlsl/rt_path_trace.hlsl:541-543`). Indirect throughput multiplies albedo
  and F0 (`:823,830,866-868`). All four signals are written after this modulation (`:876-879`).
- `Dx12PathTracePass` never multiplies first-bounce diffuse/specular albedo back after denoising; it turns
  signals into luminance gain, tint, ambient and specular evidence (`Dx12PathTracePass.java:86-120`).
- Indirect alpha is constant 1.0 for covered pixels (`rt_path_trace.hlsl:876-879`), whereas the contract
  comment says alpha is hit distance (`ffx/src/rayregen.rs:2325-2331`).
- This is the AMD FSR RR 1.2.1 §5.1.1 contract violation already flagged in the 2026-12-20 docs, but it
  invalidates any claim that four-signal RR is correctly denoising a conformant path-traced signal.

### F05 — P0 — RR guide material encoding is out of contract by default; the fix is unvalidated opt-in

Default `rt_gbuffer.hlsl` writes raw water material id `2.0` (outside the provider's normalized `id/3`
`[0,1]` range) and class 0 otherwise (`rt_gbuffer.hlsl:277-280,357,378`). Foliage class 1 and normalized
IDs require `DX12_RT_COMPOSITE=1`, which is default off and whose document explicitly says no GPU/client
capture was run (`docs/RT-COMPOSITE-2026-12-14.md:3,115-116,215-222`). Specular albedo is a constant
roughness-derived F0 (`rt_gbuffer.hlsl:380-381`), not the path-hit metalness/F0. Path-trace material
metal/roughness/emission values are therefore not represented consistently to RR in the default setup.

### F06 — P1 — FSR 4.1.2 is running, but several claimed controls/inputs are not wired (F-010)

- Quality in `Fsr4Config` is explicitly "display-only; FSR selects its mode from renderSize/upscaleSize"
  (`renderer/crates/ffx/src/upscale.rs:325-345`, log text `:336-338`). Java maps render_scale to a quality
  ordinal used for logging/status (`Dx12Backend.java:292-308`); it is not a provider config key.
- `enable_sharpening` defaults false and `sharpness` 0 and there is no code path that assigns them
  (`upscale.rs:49-67,599-600`). Java's Sharpness slider pushes only `dx12SetUpscaleParams`
  (`Dx12Backend.java:247-250`), which drives fallback CAS and is bypassed by FSR4
  (`state.rs:7587-7591,7624-7643`). The user-facing Sharpness control therefore has no effect when FSR4
  is active (the default).
- Reactive and transparency/composition resources are always null (`upscale.rs:575-577,611-615`). Frame
  time delta is fixed at 16.667 ms (`:601-602`), pre-exposure fixed 1.0. Current RGBA8 world target selects
  `NON_LINEAR_COLORSPACE`, not `HIGH_DYNAMIC_RANGE` (`:104-126,541`; `state.rs:393-409`). No FSR provider
  configuration query/set exists beyond version queries.
- FSR4 itself is active and validated (provider 4.1.2/4.0.2 etc. per docs); the gap is tuning/input
  completeness and dead controls, not total absence.

### F07 — P1 — Frame Generation's documented fast-motion gate is silently dead (F-012)

- `fg_interp_gate_px` is stored, clamped and logged (`renderer/crates/ffx/src/framegen.rs:1209-1233`) and
  printed in stats (`:2078-2091`), but `prepare` computes
  `enable_interpolation = have_capture && callbacks_ready` (`:1789-1809`) and never reads the gate.
  `frame_generation_enabled` comes only from that boolean (`:1841`). No `gatedFrames` counter or transition
  logging exists in Rust.
- The motion policy's `Upscaler`, `FrameGen` and `HandDenoise` stages are not consumed at HEAD; only NRC
  calls `take_motion_reset` (`state.rs:2662`). FG reset is only `inputs.reset || needs_reset`
  (`framegen.rs:1787`); `framegen_prepare_frame` passes only synthetic-capture reset (`state.rs:730-749`).
- This contradicts `docs/FG-SHADOW-ARTIFACTS.md:22-27,288-334` and
  `renderer/docs/PORTING-MANIFEST-ffx.md:49`, which say the interp gate was ported and validated end-to-end
  (uplift 2.00x -> 1.00x as gatedFrames climbed). FG itself, async workloads and the HUD callback are
  wired; the claimed mitigation is not.

### F08 — P1 — Visible settings controls with no consumer (F-014)

- The Video Settings screen exposes "Frame Generation (Built-in)" and "Interpolation Weight"
  (`java-mod/src/main/java/com/xgdt/dx12/gui/Dx12VideoSettingsScreen.java:232-249,391`; labels
  `assets/redstonerender/lang/en_us.json:8-9`). They push `dx12SetFrameGenParams`, which
  `FramegenRuntime::set_legacy_frame_gen_params` explicitly records with "no GPU effect"
  (`ffx/src/framegen.rs:1236-1248`). The real switch is a separate `amd_fg` toggle in Settings.
- `rt_hand_denoise` defaults on but is skipped whenever RR has G-buffer guides
  (`Dx12RtShadowDriver.java:1086-1094`), contrary to its UI description ("runs before the ML denoiser").
- In path-trace mode `rt_shadow_strength`, `rt_samples`, `rt_nrc`, hand-denoise and `rt_lighting` are
  ignored; `rt_path_trace` itself has no GUI control or status display. Config-loaded logging omits
  `rt_path_trace`, `rtx_lights`, `rt_lighting`, `rtx_sky`, `rtx_reflections`.

### F09 — P1 — NRC is bypassed by path trace; `rt_nrc=1` is a no-op there (F-013)

- The path-trace-owned branch returns before NRC dispatch (`Dx12RtShadowDriver.java:1047-1054` vs
  `1122-1127`). `NrcFrameInputs` has only depth, prediction, composite terms, scene colour, chunk TLAS,
  bounds, motion reset, camera and size (`renderer/crates/ffx/src/radiance_cache.rs:2377-2400`); no
  path-trace indirect, throughput or hit distance exists. Native `nrc_frame` builds exactly those inputs
  (`state.rs:2663-2675`).
- Default hybrid NRC still runs on its own emitted grid. The path-trace composite never reads NRC output.
  The default settings still write `rt_nrc=1`, with no path-trace status saying it is unused.
- CASE-0002 "done" closed narrow fixed-pose sky/veil numeric bounds on an older candidate
  (`factory/cases/CASE-0002.json:2-12,27-44,87-92`), not path-NRC integration or dynamic visual quality.
  `docs/OWNER-DECISIONS.md:118-130` records dynamic residual and outstanding visual sign-off/waiver.

### F10 — P1 — Materials and local lights require a hidden second switch (P-020/P-022)

- `BlockMaterialLibrary.pushToNative` is started only when `rt_lighting=1 || rtx_lights=1`
  (`Dx12RtShadowDriver.java:905-914`), not for `rt_path_trace=1`. The path-trace smoke scenario therefore
  adds `rtx_lights=1` (`bench/scenarios/path-trace-smoke.json:14-15`).
- With only `rt_path_trace=1`, the material view is empty and the shader uses neutral 0.8 albedo and 0.7
  roughness (`Dx12PathTracePass.java:390-399`; `rt_path_trace.hlsl:216-271`). This is a silent coupling
  and makes "opt-in via rt_path_trace=1" materially incomplete.
- Even with the table loaded, lookup is block-average albedo by floor(world position) plus sidecar flags
  and packed per-block averages (`rt_path_trace.hlsl:148-274`); there is no atlas UV, per-pixel texture
  sample, normal perturbation, per-pixel roughness/metal/emissive map. The installed pack has no `_s`
  sidecars (`docs/PATH-TRACE-STAGE-C-2026-12-14.md:219-240`), so those values are not visually exercised.
- Captured path-trace rows set `rtx_lights=1` but report `lights=0` (`docs/RT-RESUME-2026-12-20.md:119-121`;
  `docs/PRIOR-ART-GI-RT-2026-12-20.md:169-171`); local block-light NEE remains unverified.

### F11 — P1 — Geometry coverage and transport are still partial (P-021/P-022)

- TLAS geometry is always `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` with no any-hit shader
  (`renderer/crates/rt/src/accel.rs:1170`; `renderer/crates/rt/src/dxr/gpu.rs:461-462`), so leaves/grass
  cast full-quad shadows and path hits have no alpha cutout.
- Entities/dropped items are analytic primary-only AABBs (`rt_path_trace.hlsl:328-373,761-770`), refreshed
  only every second rendered frame (`PathTraceEntityCapture.java:62-66`), excluded if the box contains the
  camera (`:94-99`), and never present in secondary rays. Particle enumeration still reflects a `particles`
  field that fails on 26.4 (`:134-140`; measured `NoSuchFieldException` in `docs/STATUS.md:272-278`). No
  held items or skinned meshes.
- Primary water/glass does Fresnel reflection and bounded refraction/TIR, then returns with zero indirect
  signals (`rt_path_trace.hlsl:626-759`); all continuation rays trace opaque `Scene` only (`:846-847`),
  never `WaterScene` or entity proxies. No secondary translucent transport, caustics or dispersion.
- Environment is a two-colour sky gradient (`:276-281`), fixed two continuations (`Dx12PathTracePass.java:385-389`),
  no MIS, clouds or physical atmosphere in secondary rays.

### F12 — P1 — The final image is modulated raster, not reconstructed path radiance (P-023)

`Dx12PathTracePass` always loads the 8-bit display-encoded render copy, linearizes it, applies luminance
gain, bounded coloured tint, fixed ambient/specular constants and a coverage lerp
(`Dx12PathTracePass.java:71-126`), then runs exposure 0.65 + ACES + sRGB on the whole frame including sky
(`:149-169`). It does not replace primary visibility/textures/sky with path-traced radiance. Fixed constants
(`PT_EXPOSURE=0.65`, ambient 0.018/0.045, specular 0.20, `:45-48`) were explicitly never client-calibrated
(`docs/PATH-TRACE-STAGE-C-2026-12-14.md:410-416`). Pale sky and dark smears are consistent with this
heuristic composite plus bad RR guides, not just an exposure tuning problem.

### F13 — P1 — Residual dead work and misleading measurements (X-034/X-033)

- When path trace owns the frame, optional `rtx_reflections` and `rtx_sky` passes still run before it
  (`Dx12RtShadowDriver.java:979-1012`), yet `tryPathTrace` always uses `this.colorCopy` and discards their
  outputs (`:1597-1601`). The maskless G-buffer still runs every frame as RR input.
- The quoted "0.07 ms" RR dispatch time wraps only the CPU `guarded::dispatch_guarded` call
  (`ffx/src/rayregen.rs:1270-1288`), not GPU completion or a timestamp query. 2026-12-20 path-vs-hybrid
  1440p fps rows are single runs (`docs/RT-RESUME-2026-12-20.md:87-90,112-118`); there is no full paired
  matrix or validation-layer run for the maskless route.

### F14 — P2 — "Completed" documentary language overstates product readiness

- C11 showroom "27 rows, mechanical COMPLETE, 0 gaps" has verdict `awaiting_user_review` and the review
  document lists carrier dependence, no path-NRC, block-average materials, proxies and missing transport as
  open (`docs/SHOWROOM-OWNER-REVIEW-2026-12-14.md:3,23,44-64`; `docs/STATUS.md:255-259`). Mechanical
  capture gates are not visual/product acceptance; the new P0 artifact confirms the gap.
- CASE-0004 closes the old "RR+FG costs ~31%" premise through async-FG optimization and core check/soak
  (`factory/cases/CASE-0004.json:2-12,84-95`), not visual ghosting quality.
- Stale source comments claim the path tracer is "not wired" (`rt_path_trace.hlsl:2-28`,
  `rt/src/path_trace.rs:3-16`), `framegen.rs:29-31` still says HUD UI is not wired, and `docs/STATUS.md:27`
  names an old HEAD `b6f00dc`. `docs/REFINEMENT/REMIX-ARCHITECTURE-PORT.md` is absent.

## Work items (recommended implementation order)

| ID | Priority | Work | Write scope | Acceptance |
|---|---|---|---|---|
| **R-001** | P0 | Make path-trace primary-ray jitter and RR guides agree: either jitter path rays and report that jitter, or report zero; move normals/roughness/material/depth/motion guides to actual primary path hits. Add literal reset/recovery/resize handling for the path-trace RR context. | `rt_path_trace.hlsl`, `rt_gbuffer.hlsl`, `gbuffer.rs`, `state.rs`, `rayregen.rs`, `Dx12PathTracePass.java` | Scripted-pan/teleport capture has no ghost overlay; log shows reset on cut/motion/recovery and RR survives render-scale increase; guide readback matches path hits; validation/DRED clean. |
| **R-002** | P0 | Emit unmodulated first-bounce four-signal radiance; pass first-bounce diffuse/specular albedo separately and reapply once after denoise; use meaningful indirect alpha/hit distance or documented zero. | `rt_path_trace.hlsl`, `rayregen.rs`, `state.rs`, `Dx12PathTracePass.java` | Contract tests prove first-bounce albedo cancels/reapplies exactly once; 4-signal dispatch proof and preserved-energy image A/B. |
| **R-003** | P0 | Make path-trace RR state explicit: raw vs denoised, recreate on size growth after idle, reset on fallback/recovery, rate-limited reason log; no silent raw output labelled denoised. | `state.rs`, `rayregen.rs`, `Dx12RtShadowDriver.java` | Forced missing guides/context grow/dispatch failure/recovery each logs once with deterministic reset/fallback; screenshot/test matches status. |
| **F-012** | P1 | Wire `fg_interp_gate_px` from capture motion metric into `prepare` (`enable_interpolation = have_capture && callbacks_ready && !gateEngaged`), expose `gatedFrames`, add transitions; remove/hide the two dead Built-in FG controls. | `framegen.rs`, `state.rs`, `Dx12SettingsScreen.java`, `Dx12VideoSettingsScreen.java`, `Dx12Backend.java` | 1 px threshold walk yields uplift 2.00x -> 1.00x with gatedFrames increasing; 48 px normal motion stays 2.00x; no no-op UI. |
| **F-010** | P1 | Decide FSR4 sharpening/RCAS ownership; wire or remove Sharpness; supply reactive/transparency masks if supported; pass measured frame delta; verify HDR mode and query/set real provider keys; relabel display-only quality. | `upscale.rs`, `state.rs`, `capture.rs`, `Dx12Backend.java`, `Dx12VideoSettingsScreen.java` | Per-mode 1440p captures/fps; descriptor/status proof inputs and sharpening actually used; HDR10/FG path checked; no inert knob. |
| **F-011** | P1 | Default normalized RR material IDs if required, verify provider acceptance; drive guides from real per-pixel material/roughness/F0/albedo; complete C++/Rust `DX12_RT_COMPOSITE` A/B or remove the unmeasured opt-in. | `rt_gbuffer.hlsl`, `gbuffer.rs`, `rayregen.rs`, `state.rs`, docs | Guide readback in range and matching known blocks; roughness/albedo A/B shows reduced bleed; opt-in evidence captured or code deleted. |
| **F-013** | P1 | Until a path-NRC bridge exists, explicitly skip/disable NRC on path-trace route and surface status; optionally bridge path indirect samples later only after RR contract fixes. | `Dx12RtShadowDriver.java`, `Dx12SettingsScreen.java`, `radiance_cache.rs`, `state.rs` | Path-trace status never claims NRC contribution; UI/config truth test; any bridge proof includes train/inference dispatch + measured variance/quality win. |
| **F-014** | P1 | Trigger material push for `rt_path_trace=1`; log all Redstone keys; remove/disable controls with no consumer in active route; add path-trace toggle/status; fix stale tooltips. | `Dx12RtShadowDriver.java`, `Dx12Config.java`, GUI/lang files | Only `rt_path_trace=1` loads nonempty material table and changes shading; no enabled control is unread on shipped route; status reflects actual RR/NRC/material state. |
| **P-020** | P1 | Carry UV/tangents/material IDs through hit geometry; sample atlas albedo/normal/roughness/metal/emission per pixel; geometric/tangent normals; ship test sidecar pack. | `BlockMaterialLibrary.java`, `LabPbrSidecar.java`, `materials.rs`, `rt_path_trace.hlsl`, `rtpso.rs` | Known-material scene pins colour/metal/emissive/alpha; test pack visibly changes roughness/metal/emission; validation clean. |
| **P-021** | P1 | Add alpha-tested cutout any-hit; real BLAS/TLAS instances for entities, block entities, particles, held items; include in secondary rays and translucent surfaces; per-object motion. | `PathTraceEntityCapture.java`, `Dx12RtScene.java`, `scene.rs`, `accel.rs`, `rt_path_trace.hlsl` | Leaf/mob/item/particle/glass pose has correct silhouettes, shadows, reflections, motion; secondary GI sees entities; particle census matches. |
| **P-022** | P1 | Physical sky/clouds in secondary paths; NEE/MIS for sun/local/emissive; verify `lights>0`; configurable bounces with energy tests; secondary water/glass/entities and bounded translucent interior transport. | `rt_path_trace.hlsl`, `Dx12PathTracePass.java`, `rtpso.rs`, `path_trace.rs` | White-furnace/colour-bleed/mirror/glass/furnace/lamp reference scenes; energy converges; logs prove local lights; no firefly regressions. |
| **P-023** | P1 | Replace carrier multiplication for covered pixels with four denoised/reapplied linear-HDR signals + primary-hit material G-buffer; carrier only as explicit unowned fallback; calibrate scene exposure before ACES/FSR4/FG/HDR10. | `Dx12PathTracePass.java`, `PathTraceToneMap.java`, `rt_path_trace.hlsl`, `state.rs` | Fixed-pose reference metrics across sunset/noon/night/stage/water/glass/entity; no pale sky/dark veil; motion check clean; HDR highlights preserved; owner visual sign-off. |
| **X-034** | P1 | Gate optional `rtx_reflections`/`rtx_sky` when path trace owns frame; remove unused passes; GPU timestamp/fence-resolved per-pass timing; record foreground/vsync state. | `Dx12RtShadowDriver.java`, `state.rs`, `rayregen.rs`, `scripts/bench.ps1` | Pass counters prove zero unused dispatches; GPU breakdown matches paired A/B; no fps change when dead passes off. |
| **Q-042** | P2 | Correct docs/comments and closure claims (FG gate, C11 mechanical-only, path-trace prototype wording, old HEAD/missing refinement link); publish gap matrix/status. | docs and stale source comments | Docs/UI/status lines match executed paths; reader can distinguish active/waived/unimplemented. |

## Quick wins

1. Add `rt_path_trace` to the material-table push predicate in `Dx12RtShadowDriver.java:907-914`; add a
   regression test/status line. Cheap, immediately removes the neutral-material surprise for plain opt-in.
2. Implement the FG motion gate or hide the slider. The capture already exposes the camera motion metric;
   wire `threshold -> frame_generation_enabled=false`, count gated frames, log transitions. Also delete the
   two dead built-in FG controls from Video Settings.
3. Gate off `rtx_reflections`/`rtx_sky` when path trace owns the frame; they currently run and their output
   is discarded because `tryPathTrace` uses only `colorCopy`.
4. Add explicit-size/context-recreate/reset handling and a distinct raw-vs-RR status line for path-trace RR;
   keep the concurrent `RayRegen` motion-reset patch only after it is tested alongside this lifecycle fix.
5. Retract/label stale claims immediately: `PORTING-MANIFEST-ffx.md:49` gate-ported claim,
   `FG-SHADOW-ARTIFACTS.md` shipped-gate claim, shader/module "not wired" comments, and stale HEAD in
   `STATUS.md`.
6. After R-001/R-002, run one scripted moving-camera/teleport validation with jitter/guide/reset readbacks
   before any broader matrix or default promotion.
