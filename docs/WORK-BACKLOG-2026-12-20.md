# Redstone Renderer — new work backlog (2026-12-20)

Owner request: stop treating the path-trace preview as finished; audit **every AMD Redstone / FSR
feature**, fix the visible overlay/ghosting/shadows, move toward **full path tracing**, and optimize
the client, D3D12 renderer and FFX passes. This is the manager's live work list; the selected
timeline tree is `tree-2ff4a91c304bc475`.

Evidence of the current P0 visual defect while moving the camera in the live `rt_path_trace=1`
session: [overlay-ghosting-20261220.webp](evidence/overlay-ghosting-20261220.webp) — large
directional ghost trails on trees/terrain, washed pale sky/fog, dark shadow-like smears. This is
not acceptable as a default or even as a "review" image.

## How to read this list

Priority: **P0** = visible break / wrong result, **P1** = major feature or measured bottleneck,
**P2** = polish/optimization after correctness. Each item names a bounded write scope and an
acceptance test a script or reviewer can run. Shipped-default changes remain owner-gated.

## P0 — correctness and visible artifacts

| ID | Title | Scope / likely files | Acceptance |
|---|---|---|---|
| **R-001** | **Path-trace temporal ghosting + white/shadow veil** | `Dx12RtShadowDriver`, `Dx12PathTracePass`, `rt_path_trace.hlsl`, `native/src/state.rs`, G-buffer/RR guide path | Reproduce in motion at fixed scripted pan; no ghost trails/white veil in same-pose captures; hybrid remains clean. Fix must address guide/motion/history mismatch rather than just lowering history mix. |
| **R-002** | **Path-trace RR input contract (albedo-free four signals + reapply)** | `rt_path_trace.hlsl`, `Dx12PathTracePass`, RR native dispatch, G-buffer hit guides | AMD FSR RR 1.2.1 §5.1.1: first-bounce diffuse/specular albedo absent from all four signals, passed separately, re-applied after denoising. CPU/shader contract tests + 4-signal RR dispatch proof + image A/B. |
| **R-003** | **Live/fallback switch + "honest image" guard** | `Dx12RtShadowDriver`, config, docs | If RR/guides/history are not ready or reset is needed, reset or fall back cleanly; never present a smeared/half-initialized frame as path-traced. Mechanism log for resets/fallback. |

## P1 — AMD Redstone / FSR feature completeness and tuning

| ID | Title | Scope / likely files | Acceptance |
|---|---|---|---|
| **F-010** | **FSR 4.1.2 upscaling audit/tune** | `renderer/crates/ffx/src/upscale.rs`, Java `Dx12Backend`/FSR capture, config/UI | Verify every supported mode (Native AA, Quality/67%, Balanced/50%, Performance, sharpness/RCAS/CAS), jitter/depth/MV/reactive/transparency inputs, HDR10 PQ, frame pacing and blit-vs-present path. Query and set actual FSR config keys if supported; no ignored knobs. Per-mode image/fps evidence. |
| **F-011** | **Ray Regeneration 1.2.1 audit/tune** | `rayregen.rs`, RR shaders, Java driver | One-signal hybrid and four-signal path trace both audit against SDK docs: guides, material IDs, roughness, motion, jitter, history/reset, config keys/debug/validation. Fix R-002; measure RR on/off cost and quality. |
| **F-012** | **Frame Generation 4.0.2 audit/tune** | `framegen.rs`, swapchain, HUD callback, Java driver/config | Verify Prepare/FG swapchain/HUD callback resource lifetimes, present modes, HDR10, interpolation gating, pacing/tearing; query/set provider config keys; prove rendered vs presented fps and frame queue health. Remove redundant per-frame work. |
| **F-013** | **Radiance Caching 0.9.0 — actually integrate or honestly disable** | `radiance_cache.rs`, `nrc_gi.hlsl`, native state, Java driver | Either train/consume NRC on the path-traced indirect signal (prediction/grid hooks, ordering, validation) and measure, or gate it out of path trace with honest status and remove dead work. No silent "all-on" claim while NRC still trains its old private grid. |
| **F-014** | **Redstone settings/UI/status truth pass** | `Dx12Config`, GUI screens, lang JSON, docs | Every FSR/Redstone control that exists is wired, persisted, and reports actual provider status; stale/dead knobs removed; presets/tuning documented. No "enabled" flag with a no-op consumer. |

## P1 — full path tracing (not a preview overlay)

| ID | Title | Scope / likely files | Acceptance |
|---|---|---|---|
| **P-020** | **True scene materials on hits** | packed vertex/UV decode, RT BLAS attributes, material store upload, path-trace/GBuffer shaders, Java capture | Per-pixel atlas UV + texture sampling, geometric/tangent normals, LabPBR roughness/metal/emissive/opacity cutout, tint; block-average fallback only when absent. Known-material test scene pins color/metal/emissive/alpha. |
| **P-021** | **Path-trace geometry ownership** | `Dx12RtScene`, `scene.rs`, `accel.rs`, Java render hooks, path tracer | Primary visibility can be fully path-traced (with raster carrier removed or explicitly fallback); entities, block entities, particles/held items as real TLAS geometry with motion; transparent/water surfaces traced. |
| **P-022** | **Transport completeness** | `rt_path_trace.hlsl`, lights/materials, sky module | Correct NEE/MIS, Lambert + GGX energy/throughput, local block lights with verified candidates (`lights>0`), sky/atmosphere/clouds in secondary rays, water/glass entry/exit transport, emissive blocks; reference tests for furnace/colour bleed/mirror/glass. |
| **P-023** | **Reconstruction and final composite** | RR histories, tone-map/exposure, FSR/FG order | Four linear-HDR signals denoised with correct guides and reapply, accumulation (RR or separate histories), exposure/ACES before FSR4/FG/HDR10; no display-space multiply, no stale carrier overlay. Fixed-pose reference vs 1-spp quality metrics + motion ghosting check. |
| **P-024** | **Path-trace coverage matrix / reference mode** | `rt_path_trace`, bench/showroom scripts | High-spp ground-truth render mode or CPU oracle; sunset/noon/night/stage/water/glass/entity poses; PSNR/SSIM/energy tests; per-feature off/on breakdown. |

## P1 — performance (DirectX, client, GPU passes, presentation)

| ID | Title | Scope / likely files | Acceptance |
|---|---|---|---|
| **X-030** | **D3D12 backend optimization** | `renderer/crates/gpu/**` | Audit barriers (legacy→enhanced available), descriptor heaps/caching, PSO cache, command list/allocation, fence waits, resource state/retirement, upload path, root constants. GPU timestamps + before/after frame-time proof; validation clean. |
| **X-031** | **Client/Java hot-path optimization** | Java backend core, RT driver, mixins, capture | Profile CPU frame time; remove per-frame allocations/JNI overhead, redundant copies, waits, logging/polling, double work; batch draws/uploads; verify no behaviour change. Client remains interactive. |
| **X-032** | **Presentation/frame pacing** | swapchain, FG, vsync/config, bench launch | Quantify FIFO/window-occlusion throttle (28–115 fps range observed); choose robust present policy/benchmark focus handling; verify rendered/presented fps, frame time, HDR10, tearing; no false regression rows. |
| **X-033** | **Per-pass GPU timing + benchmark harness** | gpu timestamp queries, bench/check/showroom, PresentMon/PIX | Timestamp breakdown for raster/path/RR/FG/FSR/HUD/composite; foreground-state recorded; paired A/B matrix reproducible within tolerance; one command outputs machine-readable report. |
| **X-034** | **Hot-path feature gating / dead passes** | driver/pass wiring | Nothing runs unread: NRC when off, hand denoise when RR uses raw mask, legacy cone when path trace owns frame, etc. Prove with pass logs + timestamps; no visual change where output is identical. |

## P2 — hardening, tests, docs

| ID | Title | Scope | Acceptance |
|---|---|---|---|
| **Q-040** | Validation-layer + DRED sweep of new path/RR/G-buffer routes | factory GPU/shader/gfx tiers, probes | 0 validation errors across full 51-probe suite and in-client path trace; DRED armed; no device loss; document any harmless warning. |
| **Q-041** | Full paired 1440p matrix + owner review packet | showroom matrix/report generation | All-on + per-feature ablated rows, screenshots/contact sheet, fps + frame times, honest verdict; owner visual signoff before any default change. |
| **Q-042** | Backlog/architecture docs sync | docs, STATUS, README | Implementation matches docs; TODOs linked to IDs; old "Stage-C prototype" claims updated/deleted. |

## Working rules for the swarm

1. **One client at a time.** The live client was stopped after capturing the artifact; any client or
   GPU run takes the factory lease. Do not kill unowned `javaw`/Prism processes.
2. **Disjoint write scopes.** Parallel fixers must own different files; the lead integrates.
3. **Evidence, not adjectives.** Every fix reports mechanism log, measured effect, and no-regression
   results; the verifier is not the author.
4. **Correctness before tuning.** P0 visual/contract fixes land before feature tuning claims.
5. **Shipped defaults remain owner-gated.** Opt-in experimentation is fine; do not silently flip the
   repo default or weaken baseline gates.

## Swarm audit reports (2026-12-20)

All eight read-only audit workstreams completed and wrote full reports under
`docs/audits-2026-12-20/`:

| Report | Main result |
|---|---|
| [overlay-detective.md](audits-2026-12-20/overlay-detective.md) | Conflated defects: double tone-map of the display-referred RGBA8 carrier (washed sky), garbage `motionVectors.z` from the legacy `prevW+12` guide, unjittered/unbobbed path-trace rays vs jittered guides/RR, missing path-trace RR resets, albedo contract. |
| [ffx-redstone-audit.md](audits-2026-12-20/ffx-redstone-audit.md) | FSR4 sharpening/tuning keys missing; RR provider defaults/key-value/debug unused and signals wrong; FG motion gate is a no-op; NRC skipped by path trace; UI claims dead controls. |
| [path-trace-architect.md](audits-2026-12-20/path-trace-architect.md) | Phased path to full path tracing: gate four-signal RR on honest guides, fix albedo contract, emit path-hit G-buffer guides, real UV/LabPBR textures, real TLAS entities, shared sky/emitters/MIS. |
| [dx12-perf-audit.md](audits-2026-12-20/dx12-perf-audit.md) | Highest-confidence hotspot: material snapshot rebuild/upload storm (15.95B cell visits, 354 full-queue `wait_idle` uploads in one session); 99 pipeline creations; ~100.9 MiB/frame RR writeback copies; per-frame descriptors/upload scratch; no pass timestamps. |
| [client-hotpath-audit.md](audits-2026-12-20/client-hotpath-audit.md) | Reflection stats readback repeated forever; camera block built twice/frame poisoning `prevViewProj`; descriptor scratch and `List.of`/record churn; unused path history copies during motion; presentation/focus truth missing. |
| [benchmark-telemetry.md](audits-2026-12-20/benchmark-telemetry.md) | Only one 75-frame rendered fps number; no per-frame percentiles, GPU timestamps, presented cadence, present mode/focus/occlusion validity; gate flips on desktop state. |
| [materials-entities-plan.md](audits-2026-12-20/materials-entities-plan.md) | 26.4 packed faces carry per-corner UV/color/brightness/lightmap (not normals/sprite); path currently discards them. Concrete slices for attribute SRV, atlas/LabPBR maps, TLAS entities, translucency classes. |
| [feature-gap-archaeology.md](audits-2026-12-20/feature-gap-archaeology.md) | Claimed-vs-actual gap matrix across old showroom/RR/NRC/FG docs; several closures were metric/performance only, not visual/product completion. |

## Lead P0 slice landed (built and exercised in-world)

- **R-001a** double tone-map removed from `TONEMAP_PS` / `PathTraceToneMap.finish`; sky carrier
  round-trips unchanged, unit test pins `[181,209,255]` identity.
- **R-001b** path-trace-owned G-buffer now always uses true previous view depth (W row + camera
  delta) instead of legacy `prevW+12`; evidence `policy=[... prev-depth=OPT-IN ...]`.
- **R-001c** path-trace primary rays now come from the raster capture's jittered/bobbed inverse
  view-projection (288-byte constants, 512-byte aligned ring slot), registering FOV/bob/jitter with
  capture MVs and RR `jitterOffsets`. GPU probe camera constants updated with the matching matrix.
- **R-001d** ported `MotionStage::RayRegen` motion-adaptive RR history reset (64/32 px tighter
  denoiser band; 64 px verified in live diag) + path-trace RR reset on `dlss_reset` + continuity
  reset on size/route gap + same-frame context recreate on resolution growth.
- **X-034** `rt_path_trace=1` alone now triggers material table upload; reflection stats readback
  is one-shot; camera block built once per frame (hybrid prevViewProj hazard fixed).
- **F-012a** FG motion gate wired: uses shared capture motion estimate scaled by render height;
  synthetic zero-MV/invalid unmetered captures force interpolation off; unit tests added. This
  extra FG-gate build is pending deployment after the in-world P0 check (no client restart while
  the owner is testing).
- Fresh 1440p all-on smoke after the P0 fixes: 125.2 fps, clean courtyard capture
  (`bench/matrix-overlay-fix-check-path-trace-smoke.png`), live screenshot clean blue sky and no
  trails in the frames inspected after stage-4 motion resets fired at 64 px.
- **FG gate validated live** on the rebuilt DLL `b3937fe686201a24`: fast scripted camera motion
  (4°/frame yaw + 0.15°/frame pitch at 1715×964) logged
  `[dx12-fg] motion gate ENGAGED: interpolation disabled — p99Px=120.9 gatePx=48.0 (threshold
  64.3 px at render height 964), synthetic=false`, with a clean capture
  `bench/matrix-motion-fast2-1440-path-trace-motion-fast.png` (84.6 fps, 17.1 s including chunk
  streaming); a moderate 0.8°/frame sweep also produced a clean capture at 108.6 fps.
- **P-020a decode landed by materials-decode fixer:** `packed_vertex.rs` now exposes per-corner
  RGB/brightness/lightmap/atlas UV, baked-palette UVs and Newell normals, with padding-mutation
  invariance and golden tests; 14 packed-vertex tests + full redstone-rt lib pass. Attributes are
  not yet consumed by renderer/SRV (P-020b/c next).
- **Client hot-path fixer landed:** `Dx12ShaderPackRenderer.pushDescriptors` reuses six scratch
  arrays; `Dx12RenderPassBackend` skips redundant dirty flags only on identical rebinding and
  clears dirty after a successful push. Java tests 69/69 pass.
- **Motion benchmark hook landed:** `Dx12BenchEntrypoint` accepts per-scenario `motion` and records
  frames applied/start/end angles; scenarios `path-trace-motion-smoke.json` (0.8°/frame) and
  `path-trace-motion-fast.json` (4°/frame) replay camera motion deterministically. Bench whitelist
  now exposes `fg_interp_gate_px`, upscale mode/sharpness, NRC gain/res_div and hand strength;
  factory static schema accepts them.
- **F-014 partial (2026-12-20 later):** deleted the copied RSO-style video settings screen and its
  replacement/layout mixins; vanilla Video Settings is restored untouched with an appended
  `Redstone Renderer Settings...` button opening our own submenu. Own submenu now exposes render/
  upscale, HDR, distant LOD, RT shadows, path tracing/reflections, NRC and AMD FG/motion gate, and
  no longer shows the dead built-in frame-gen/interpolation-weight controls. Evidence:
  [OWN-SETTINGS-MENU-2026-12-20.md](OWN-SETTINGS-MENU-2026-12-20.md).
- **All-on max-quality tuning (2026-12-20):** live factory instance set to render_scale 100,
  rt_samples 8, shadow/hand strengths 100, NRC res_div 1, LOD high/unlimited, rtx_sky/lights,
  path_trace, FG gate 32 and RR active; 54–68 rendered fps at native 2560×1440 with FG presented
  uplift ~1.7–1.9× when stationary (see
  [MAX-QUALITY-ALL-ON-2026-12-20.md](MAX-QUALITY-ALL-ON-2026-12-20.md)). Fixed all-on-only
  failures: hybrid-only rtx_reflections probe was rejected every frame under path trace and is
  now gated with a one-shot notice; rtx_sky was briefly wired to the path-trace carrier but its
  heuristic cloud matte caused sky seams on upward views, so it is now explicitly gated hybrid-only
  as well. NRC remains F-013-A open and reports effective-off under path trace. FG motion ghosting
  fixed with gate 32 (64 px at 1440p) + RayRegen per-frame history reset (`cooldown_frames=1`);
  real-window motion snapshots clean. Bench present-dump PNGs during active FG motion can show
  stale/generated buffers and are not reliable visual verdicts.
- **Fleet wave (2026-12-20 later):** PT-05 physical path-trace sky, R-002/F-011-A albedo-free RR
  contract + alpha-guide reapply, P-020b typed hit-attribute payload/SRV/shading, P-021a particle
  proxy + path-trace-only material grid fixes, F-010-A/F-011-C provider tuning/default queries,
  X-030.1 incremental MaterialStore + 3-slot upload ring, X-030.3 ping-pong preview history, and
  X-033 frame-time/focus telemetry landed and verified in tests/runtime. F-013-A path→NRC bridge
  runs mechanically but its first output smeared; conservative retune is implemented yet opt-in
  (`DX12_NRC_PATH_BRIDGE=1`, default off) pending clean A/B. Remaining: P-020c/d textures and
  alpha cutout, P-021b/c real TLAS geometry, P-022 optical transport, F-014 UI/provider wiring,
  X-033 GPU timestamps/presentation truth. See [FLEET-WAVE-2026-12-20.md](FLEET-WAVE-2026-12-20.md).
