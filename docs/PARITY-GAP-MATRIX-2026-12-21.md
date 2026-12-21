# RTX Remix parity gap matrix — Redstone route (2026-12-21)

Status: **living audit document**, written by the lead from the handoff and the
committed baseline evidence. It separates what is implemented from what the
default player actually sees. No claim below is an RTX Remix parity claim.

Snapshot: `main` at `2836777` (clean, pushed). The baseline under
`docs/evidence/showcase-baseline-20261221/` contains **29 rows and 29 PNGs**
(Atrium 5, Forge 5, Horde 5, Foundry 5, Cavern 5, Vista 4). Several handoff
sentences say 27 shots; that count is stale. The suites and evidence are
authoritative.

## 1. What the default all-on route actually renders

Runtime evidence from the showcase baseline (`dll-diag.log` and factory
`latest.log`) shows:

- `dx12RtPathTrace=1`, `rt_nrc=1`, `rt_denoise=1`, `rt_shadows=1`, HDR requested
  (`hdr=1`), but the Windows output is SDR (`hdr=auto: ... is SDR; staying SDR`)
  because Windows HDR is off. Surface format is R8G8B8A8 (SDR).
- Path signal mode is `nrc-only`. Default guided modulation is off, so the
  path-trace RR four-signal dispatch is bypassed. The composite is:
  `SceneColor (raster carrier, sRGB-decoded to linear) + ACES-fitted additive primary
  emission`, then the guided tone-map does a linear-to-sRGB round-trip. It does
  not reconstruct path-traced primary shading, GI or reflections over the
  carrier when guided modulation is off.
- The carrier is therefore the principal image. That is why the baseline looks
  like textured Minecraft with vanilla sky/clouds, vanilla entity shading and
  limited screen-space appearance rather than a Remix-class path-traced frame.
- `rtx_lights=1`/path-trace/NRC continue to run for emission and (tiny,
  confidence-gated) path-NRC correction, but those are not a visible full
  path-traced transport replacement.

## 2. Gap matrix

Scores are candid engineering grades for RTX Remix–class expectations, not
benchmark scores: **0 absent**, **1 prototype/opt-in**, **2 partial**, **3 solid**,
**4 parity**. "Evidence" is the shortest pointer to a measured fact.

| Dimension | Current grade | What is real today | What Remix-class parity requires | Gap / evidence |
|---|---:|---|---|---|
| Primary visibility & radiance | **1** | Raw path trace exists; default preview is raster carrier + additive primary emission. Full-primary opt-in reconstructs four albedo-F0-demodulated signals. | Every primary pixel is path- or hybrid-path radiance with stable coverage, textures, materials, sky and dynamic geometry; no hidden carrier dependency. | Baseline PNGs are carrier-dominated; `nrc-only` skips direct NEE, primary specular/water secondary and RR writes. Full-primary captures remain noisy/ragged, water has black/cyan holes, and clouds/entities are absent. **Runtime validation (relocated calibrated pack):** full-primary hero no-pack vs pack luma73.3→75.1, p99253.2→252.9, all>=245 4.51→4.19%, dark<8 33.69→31.27%, MAE14.0; both visually blocky/ragged with black holes. Full Atrium `DX12_PT_FULL_HISTORY_VALIDATE` 0 vs1: mechanism Stage-C history active; validate changes every shot (MAE7.66–14.87, p99diff115–193, >10% channels17–35%), but both remain ~60–69 MAE from guided control, dark<8 20–36% vs 0.05–0.92%, up to4.4% fully saturated; validate1 no visual/perf win. Full-primary stays opt-in, not a candidate; dominant defects are primary coverage/reconstruction holes + HDR clipping. |
| Exposure / tone mapping / HDR | **1** | Guided path round-trip is linear-safe; full-primary auto exposure + ACES/Reinhard opt-in; HDR10 auto exists in the native path. Default-off `DX12_PT_GUIDED_CARRIER_EXPOSURE` knob added for paired carrier look A/B. Cloud-pinned harness makes showcase captures deterministic. | Scene-adaptive, temporally stable exposure and HDR presentation that handles bright interiors and midnight emissives without pastel washout or clipping. | Atrium hero root cause: path-trace passthrough returns raw raster carrier; emission scale 0, NRC off and rtx_lights off all leave luma ~140. **Cloud-pinned clean 29-shot paired review** (both arms 29/29 capture OK, warnings empty): 0.8 lowers luma in **29/29** shots (mean 109.69→99.32, ratios 0.888–0.933), mean luma≥220 **2.627%→0.774%**, all-channel≥245 **0.0111%→0.0033%**, dark<8 mean 0.423→0.417%, worst 1.848%, no shadow crush or visible knob artifacts; fps one-pass 52.85→50.92 (noise, shader multiply). Default remains 1.0 pending owner approval; 0.8 is the recommended candidate. |
| Sky / atmosphere / weather | **2** | Physical single-scattering Rayleigh/Mie sky with sun disk, twilight, stars is implemented in the path tracer (`SkyRadiance`). Guided preview uses raster sky/clouds. | Shared physical sky/atmosphere, clouds, moon/weather radiance and consistent secondary-sky energy in every view and reflection. | Full-primary path sky documents "no clouds"; screenshots show flat vanilla blue sky and blocky clouds. Baseline confirms path signal mode `nrc-only` with carrier sky. |
| Reflections / refractions / translucent transport | **1** | Primary dielectric IOR/TIR/Fresnel/absorption class logic exists; four-signal RR path exists; default bypasses RR; carrier does raster translucency. | Correct sorted/refracted glass, tinted glass, water, ice with energy-conserving internal transport, reflections integrated with GI and denoising in the visible frame. | Cavern/Vista baseline shows the raster glass/water look; `nrc-only` explicitly skips primary water/glass secondary transport. Full-primary assessment records black/cyan water holes; secondary rays remain opaque TLAS. |
| Materials / textures | **2** | Typed hit attributes (UV, lightmap, brightness, normal), block atlas sampling with trilinear footprint filtering, LabPBR `_s`/`_n` sidecar decode/sampling, cutout AnyHit, coloured-metal F0 guide. **Tangent-frame fix integrated (`3fdc0d3`)**: sign-correct default cube-face T/B/handedness (old abs(N) frame matched only UP). Production RedstonePBR pack loaded in-world: 1,322 `_s` + 1,322 `_n` at 4096², 0 decode fails; full-primary changed MAE 45.2/94.8% pixels vs empty pack. Offline `eval/labpbr_pack_calibrate.py` scales `_s.A` and can relocate sidecars in a pack copy. | Production-validated per-texel albedo/normal/roughness/metal/emissive/AO/height, alpha and translucency, coloured-metal F0 across raster/path/RR/NRC, real object textures. | Vanilla default `labpbr_s=0/n=0` unaffected. Pack emission sweep: `_s.A` additive emission ~32× too hot (global scale0.5→0.03125→0 p99 250→234.14; all≥245 .709%→.0001%→0). Pack-side 1/32 calibration fixed Atrium hero clipping (luma123.23/p99234.21/all≥245 .0002%), **but full 29-shot calibrated-pack showcase NOT promotable:** severe texture/pattern mismatches — Cavern dark_prismarine floor appears cyan prismarine tiles/purple glyphs, Vista dark path white, Forge cyan strips, Foundry palette shifts, some Atrium glass patterns; all captures OK/warnings[]. **Sidecar-only isolation (zero base PNGs): same artifacts; persist at emission0 (MAE9.95), rtx_lights=0 (11.64), and rt_path_trace=0 legacy chain (MAE15.33, no path-trace atlas log).** `_s` maps green/specular, `_n` purple/blue; rendered patterns show sidecar texels as albedo. Atlas sprites count 1332→3976. Base overrides/emission/rtx_lights/path-trace composite ruled out; defect in base raster/carrier texture sampling or D3D12 backend atlas handling when sidecar PNGs are present. **Fix integrated:** `LabPbrAtlasLoader` prefers relocated `textures/labpbr/<sprite>_s/_n` with legacy fallback, and `eval/labpbr_pack_calibrate.py --relocate-sidecars` moves 2644 sidecars out of block. Relocated full calibrated pack (`6cff2716...`) with new loader logs `sprites=1332 labpbr_s=1322 labpbr_n=1322 flags=3 size=2048x2048`; Cavern all5 luma matches control within0.4, static MAE0.70-1.06 (old mislocated10-16); Vista static MAE0.65-1.06, moving pan high/timing-confounded; sidecar-only relocated MAE0.86 vs control; visual palette clean. **Full 29-shot relocated-pack showcase completed:** both arms29/29 capture OK/warnings[]; MAE mean5.39 vs old8.55 (min0.38 max26.02), luma109.69→109.88, p99220.48→220.61, all>=245 .0111→.0123% (max.1321%), dark<8 .423→.364%; static shots~0.4–3.2 MAE, higher values moving/animated timing; visual review all six scenes clean/faithful (no cyan tiles/purple glyphs/white path/cyan strips; Foundry palette correct). Pack candidate for owner review, not promoted/defaults unchanged; missing-emission textures/custom UV/mirrored faces remain. |
| Geometry coverage | **1** | Terrain/water TLAS, cube proxy TLAS for entities/block entities/particles/held item, rigid block-entity meshes opt-in branch (chest/trapped chest/bell/enchanting table; 3 objects/144 tris/0 boxes in lab, 77.7 vs 72.0 fps in lab) behind `DX12_PT_RIGID_MESHES=1`. | Skinned living entities, held/dropped items, particles, block entities with real meshes and textured/cutout shading, bounded animation rebuild cost. | Default is still AABB cubes; Horde's 222 entities are raster-carrier textured models while the path TLAS sees boxes. Rigid branch is unmerged, opt-in, flat-tinted and covers only 4 block-entity types; no ABI pin merge without owner approval. Beige lower-right hand/proxy shape appears in showcase baselines and needs attribution (carrier vs proxy) before blaming geometry. |
| Emissive / local lights / volumetrics / caustics | **1** | Primary emission channel u10 copied to Java and added with ACES fit; local-light grid/NEE and emission on later bounces; campfires/lava/lamps have block-average emission tables. New opt-in `DX12_PT_PRIMARY_EMISSION_SCALE` (default 1.0) allows calibrated A/B. | Physically calibrated emission, stable local light transport, shadowed volumetrics, caustics, bloom/atmosphere coupling. | Atrium A/B with emission scale 0 changed luma only 140.11→140.06 (MAE 0.89, local emissive pixels): additive emission is **not** the global washout cause. Synthetic emission test previously showed no visible glow; baseline shows carrier emissive textures, no convincing GI/glow/bloom. No volumetrics or caustics implementation found. |
| Denoise / temporal stability | **1** | AMD RR 1.2.1 integration for hybrid and path four-signal route, guide contract fixes, coloured F0 guide, default guided-modulation-off ghost mitigation, full-primary 3×3 guide denoise + static-camera history. Opt-in full-primary history now tags coverage/guide hash in alpha and can reject/down-weight mismatched history (187 Java tests; default off). | Motion-reprojected, per-pixel validity-gated temporal denoise; no ghost/tint on flat surfaces or thin edges; stable on moving pan/crane and animated content. | RR-on guided modulation still ghosts; raw-signal guided preview is opt-in. Full-primary history validation is integrated but **runtime-unverified**; default still exact-camera static history with ±25% clamp, and no motion reprojection. Default bypass has no denoised path image. |
| Performance / cost | **2** | Measured GPU timestamps; path_trace ~10–14 ms, nrc_update ~8–10 ms, RR ~6.6 ms at 2560×1440; NRC deadband cadence opt-in (16 / 0.02); LOD anchor/retry fixes; default RR bypass for passthrough. Showcase baseline mean 43.9–60.7 fps across scenes. Cloud-pinned showcase pass clean. | Competitive frame time at Remix-class effects; adaptive cost with convergence proof; full NRC savings without quality loss; stable long-run LOD. | Six-scene paired NRC on/off A/B: NRC costs 8.1–10.1 ms/frame (mean 8.84 ms); NRC off GPU mean 17.45→9.73 ms, fps 53.43→83.23 (+55.8%), luma/p99 within ~0.3; streaming confounds exact fps. **NRC deadband long-warmup r8 executed: verdict FAIL** (6 pass/13 fail/1 inconclusive). Mechanism C passed (cadence16/maxGate0.02/crossing frame660) but raw nrc mean win only 5.84% (p50 −2.0%), timing evidence invalid from scene streaming/fps timeout, mechanism B target mismatch, training non-converged/non-finite, no flicker burst. Defaults unchanged (exact-zero/off); r8 not promoted. Eval fixes: analyzer startup-line filter, positional manifest CLI, scenario hdr key. **Post-r8 harness fixes:** deterministic deploy repack (two deploys byte-identical jar `1102bc5e…`, 179 entries) removes jarSha drift for future arms; NRC driver `-FpsFrames 480` fits fixed 8 s fps window. |
| Evaluation & regression gates | **2** | Command center, exclusive perf/exclusive lanes, 6 scenes/29 shots, golden world template, vendor evidence, worker isolation. 118-test eval suite includes a deterministic 29-shot regression gate (`eval/showcase_gate.py`, 32 tests; row count, warnings, captures, dimensions, fps/masks, optional image health; default PASS on baseline/current rows). 29-shot paired exposure review completed. | Every scene/shot has numeric pass/fail gates; reliable two-client quality pass; reproducible baseline; failures caught before dispatch. | Full two-client pass executed 6/6 jobs but **2/58 PNGs invalid with `warnings=[]`** → diagnostic only. **Serial reproducibility defect root-caused/fixed:** clouds intersecting sky-build arenas caused pale overlays; bench.ps1 pins clouds off/restores (+`-NoCloudPin` for live). Full 29-shot pinned pass: 29/29 capture OK, warnings empty; Forge/Horde/Cavern/Vista match v1 luma/p99 closely. Atrium repeat static shots luma identical within 0.6, MAE 0.57–1.90 → run-to-run deterministic; residual Atrium v1 shots0/2/4 are stale-reference differences. Moving shots not pixel-deterministic. **Pinned baseline refresh candidate prepared** (`docs/evidence/showcase-baseline-pinned-20261221-candidate/`: six current pinned JSONLs, six hero PNGs, 29-shot image envelope): gate self-check vs pinned pass exits0 PASS, 29/29 shots, 245 checks, zero failures with image-health on. Original v1 baseline/gate defaults unchanged pending owner approval; moving shots tolerance-only. |

## 3. Highest-impact defects visible in the baseline

1. **Default image is not path-traced.** Carrier dominates; GI, reflections,
   shadows-with-GI and primary radiance are not the default visual.
2. **Lumen Atrium washout / low contrast.** Root cause measured as the raw raster
   carrier under the path-trace passthrough route (not emission/NRC/rtx_lights);
   the preview has no carrier exposure/look stage while guided modulation is off.
3. **No full-primary production look.** Existing full-primary captures show
   noisy, ragged silhouettes, dark/cyan water holes, missing clouds/entities,
   and static-only history.
4. **Geometry is proxies by default.** 212 Horde mobs + armor stands, Foundry
   chests/bells/enchanting tables, held items and particles are boxes in the
   path TLAS until the opt-in slices are validated and enabled.
5. **Material response is inert on the shipped pack.** `labpbr_s=0/n=0`; the
   LabPBR pipeline has only synthetic/absent-pack validation.
6. **Showcase framing/artifacts.** Foundry hero v2 is fixed and measured
   (matrix legible, 570/570 top centres unobstructed, warnings empty). Cavern
   glass still reads as dense blue sheets; Vista wing-waterfall has a grey sheet
   whose attribution is open. The beige/tan first-person hand shape is present
   in the serial carrier and is not a path-mesh proof; needs attribution before
   geometry work claims it.
7. **Parallel capture reliability.** Two-client quality pass now runs end-to-end
   and 56/58 frames are clean, but slot-2 frames intermittently lose the image/
   texture atlas with valid metadata. Regression gate exists for serial rows;
   quality rows remain diagnostic until the concurrency defect is isolated.

## 4. Immediate work packages (disjoint owner scopes)

| Package | Owner scope | Deliverable / acceptance |
|---|---|---|
| **W0 quality suite unblock** (lead, in progress) | `scripts/bench.ps1`, `eval/lib/{suites,runner}.py`, `eval/evalctl.py`, `eval/suites/showcase-quality.json`, `eval/suites/nightly.json`, eval tests | Suite validates; PSModulePath sanitised for Windows PowerShell children; factory instance targeted; parallel capture remains on the supported 640×360 small window (2560×1440 concurrent attempt produced invalid slot-1 frames); selftest green; full six-scene two-client pass completes. |
| **W1 exposure/emission root-cause + fix candidate** | `Dx12PathTracePass.java` emission/guided composite + Java tests; read-only logs/PNG analysis | Mechanism showing whether additive primary emission or carrier/HDR drives Atrium washout; env-gated/default-safe candidate or documented rejection; Atrium geometry-settled A/B before any default change. |
| **W2 full-primary history validity + look-dev** | `Dx12PathTracePass.java` full-primary shader templates + Java tests (coordinate with W1; if both touch same file, give one owner the file or merge sequentially) | Env-gated per-pixel history validity tag (coverage/guide), stable clamp/weight sweep constants, auto-exposure trace; CPU tests; runtime evidence when GPU window opens. Defaults unchanged. |
| **W3 showcase regression gates + command center** | `eval/showcase_gate.py` (new), `eval/tests/test_showcase_gate.py` (new), `eval/suites/showcase-regression.json` (new), optionally `eval/web/**` only if no overlap | Deterministic gate over captured JSONL/PNG: row count 29, warnings empty, capture ok, mask floor with documented Horde exception, fps floor vs baseline, luma/exposure envelopes, missing-file/dim check. Tests green and usable from CLI/command center. |
| **W4 Foundry hero framing** | `eval/scenarios/showcase/04_redstone_foundry*` (generator/JSON/notes), `docs/BENCHMARK-SHOWCASE-2026-12-21.md` only if lead delegates | Deterministic `--check`-passing camera update that makes the 570-lamp matrix legible in hero while preserving original baseline as v1; no renderer/default changes. |
| **W5 rigid mesh branch hardening** | branch `phase2-swarm2` / worktree `rigid-mesh-perf` only; no ABI pin merge | Re-verify CPU tests on current branch, document GPU validation gap, maybe add object atlas/cutout plan; no merge. |
| **W6 NRC deadband / performance evidence protocol** | `docs/` analysis + bench scenario/suite files only (no default flips) | Long-warm-up A/B protocol with convergence gates, threshold arms, capture diff bounds; flags stay opt-in exact-zero defaults. |

All code workers use a worktree under `.agents/worktrees/<name>`, disjoint
write scopes, and `scripts/worker-isolation.ps1` for Java/Gradle builds. Only
the lead owns the client/GPU window. ABI pins and visual defaults remain
owner gates.
