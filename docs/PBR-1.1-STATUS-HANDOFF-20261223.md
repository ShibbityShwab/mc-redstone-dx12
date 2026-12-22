# RedstonePBR 1.1 + merged shading — candid status handoff (round 74)

## What is ready

- Pack branch `feat/redstone-pbr-1.1` (`64adcaf`) and final archive
  `RedstonePBR-1.1.0.zip` (8,202,794 B, sha256 `a466b0ea…`) load live on current main:
  `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3`, all renders complete with
  no warnings.
- Integration worktree `.agents/worktrees/pbr11-merge`, branch `integration/pbr11-merge`,
  merge commit `67c5e79` (main `b0ff8b7` + branch), clean merge. Worker `pbr11` Java build
  passes 217 tests; Rust build DLL `51ffd7c4…` (3,880,960 B); `redstone-rt` 241 passed /
  0 failed / 15 ignored; `redstone-shaders` 48 passed / 0 failed. Worktree clean, not merged
  to main.
- Calibrating the **final archive itself** with `eval/labpbr_pack_calibrate.py --factor
  0.03125` produces `.eval/packs/RedstonePBR-1.1.0-final-em1_32.zip` (8,200,643 B, sha
  `7aeef1c9…`): 1,322 specular PNGs scaled, 58,118 non-sentinel alpha values changed,
  493,818 zero alpha preserved, relocation 0. On merged shading this fixes highlight
  clipping: Atrium hero luma123.2 p99 234.1 all≥245 0.0%, Foundry hero luma140.5 p99 219.5
  all≥245 0%; focused Atrium/Foundry 10/10 captures OK warnings[] on clean runs.
- Current main canonical runtime remains jar `58698790…` / DLL `02877688…`; factory gates
  from round47 unchanged (unit PASS23, smoke PASS10) because main only advanced docs/evidence
  since then.

## Release blockers (not fixed)

1. **Intermittent dark/black banners under the path-trace preview.**
   - Same merged build + calibrated final pack alternates coloured vs black banners across
     identical fresh-reset Foundry runs (e.g. mergedcal black, mergedcal2 coloured;
     refresh1 coloured, refresh2/3 black).
   - All path-trace proxies disabled (`DX12_PT_PROXIES=0`, confirmed in log) still black.
   - RT shadows off (`rt_shadows=0`) colours banners but disables the driver entirely/plain
     raster and emits diagnostic warnings; clean path-trace-off hybrid (`hybridclean`)
     colours banners but its stripped legacy profile produces severe shadow artifacts.
   - Late refresh of `colorCopy` immediately before path preview did not fix (1 coloured /
     2 black).
   - NRC path bridge off gave two coloured runs, but its correction is hard-bounded ±4% and
     zero on black, so that is unproven/timing only.
   - Guided modulation ON (`DX12_PT_GUIDED_MODULATION=1`) still shows dark banners (ambient
     lifts them above dark<8 so that metric reads 0.0%) and introduces pink ghost artifacts
     near lamp particles.
   - `dx12DumpTextureToFile` / `dx12ReadbackTexturePixels` are intentional native stubs, so
     carrier evidence cannot be read back without implementing a native readback/dump path.
2. **Guided-off parity gap.** Default guided preview has guided modulation OFF; the preview
   returns the raster carrier unchanged plus additive emission only. Merged branch LabPBR
   shading (porosity roughness, SSS wrap, height-weighted AO) feeds path-trace signals that
   do not visibly alter the shipped guided-off carrier. Even after banners stabilise, a
   validated guided-modulation/full-primary route is needed for visible material shading;
   guided-on was negative this round (ghosts/dark banners).

## Next engineering steps that would settle blockers

- Implement a real native texture readback (or texture→staging dump) for `color` and
  `colorCopy`; borrow the working back-buffer readback machinery in `state.rs`
  (`readback_surface_pixels` / `read_back_buffer_bytes`) or `gpu` copy helpers. Dump on a
  black-banner run before preview writeback to decide whether the live colour target is
  already black or the carrier copy is.
- Test preview tonemap writing to a separate target so writeback cannot self-sustain a
  black banner state across frames.
- Do not promote the calibrated final archive or merge the shading branch to main until a
  repeated fresh-reset run gives stable coloured banners and a visible measured material
  gain over the clean5 baseline.

## Live state at round 74 start

- Canonical factory running (PID 4676 from round73 verified): in-world live-forest all-on,
  canonical jar/DLL, no pack, options true/128 no cloudStatus, world template hash OK,
  launch62.2 fps masks .9990/.9910, steady FG1206/2123 uplift1.76× prepareOk1206/1206 guard
  released HUD failures0.
- Latest detailed experiment log lives in `docs/FINAL-PACK-LIVE-TEST-20261222.md` and
  `docs/RTX-PARITY-CAMPAIGN-2026-12-21.md`; evidence in
  `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`.

## Addendum after rounds 75–78 — timing-sensitive preview defect (latest conclusion)

- Disabling the path-preview additive emission term exactly
  (`DX12_PT_PRIMARY_EMISSION_SCALE=0`) gave **3/3 coloured** fresh Foundry runs
  (dark<8 .540/.542/.541%, warnings[]). A visually negligible non-zero scale
  (`0.000001`, log-confirmed) brought the **black banners back** (dark<8 1.436%,
  warnings[]). The difference is most likely compiler constant-folding removing/retaining
  the emission load/add and changing workload/timing; a finite positive 1e-6 contribution
  cannot turn coloured cloth pure zero, and NaN would persist at either scale.
- Guided modulation ON (`DX12_PT_GUIDED_MODULATION=1`) was negative: be-pan banners still
  dark (ambient lifted them above dark<8 so the metric read 0.0%, visual inspection needed)
  and lamp flyover showed pink flame/smoke ghost artifacts.
- The native dump/readback APIs are intentional stubs (`exports/w3.rs` lines96–107,122–129),
  so carrier readback evidence needs a new native helper. A bounded synchronization/fence
  experiment between raster colour completion and the preview carrier copy is the next
  concrete test; no code/default was changed.
- Live factory canonical verified after rounds 75–77: PID12952, owned48, launch53.2 fps,
  masks1.0/1.0, FG1115/1954 uplift1.75, prepareOk1115/1115, guard released, HUD failures0.

## Final delivered vector and parked experiments (rounds 91–95)
- **Delivered and committed on main at9430b33:** `deliverables/RedstonePBR-1.1.0/` — validated calibrated noenv-v3 pack zip8,173,910B sha256c1d16df8..., README, five matched before/after hero panels. pr110final full29 29/29 warnings[] on canonical main, banners colored/clouds pure sky, MAE5.17 vs clean4, static heroes0.69–1.19, luma109.75->110.00, saturated.0082% unchanged, dark.3034->.2847%. Direct clean5 differential still not recomputed; vista panel omitted due pose mismatch. This is the safe shippable pack vector.
- **Highlight-safe guided modulation candidate:** worktree `.agents/worktrees/carrier-safe`, branch `feat/guided-highlight-safe` commit e0e88cb, env DX12_PT_GUIDED_MODULATION=1 + DX12_PT_GUIDED_SAFE=1. Full29 safe run:29/29 captures warnings[], masks raw1.0/resolved1.0 except Vista.985, p99<=235.2 sat<=.078%, no white clipping. BUT worker visual inspection confirmed Foundry be-pan banners still BLACK (dark<8 metric reads0 because guided ambient lifts cloth) and Vista wing-waterfall haze/lost terrain + dark pillar panels residual. Mixed fps cost (Foundry near0 avg, Atrium~8-11%). Not merged/defaulted; carrier-look task paused. Evidence docs/evidence/guided-safe-20261223/ (29 PNGs/JSONLs + summary).
- **Parked experimental branch-final archive/shading:** integration/pbr11-merge through5b562d7 (native idle wait, finite guards/ring16, separate display targets, real texture readback, region probe); banner defect timing-sensitive and unfixed; guided-off preview only adds emission. Do not promote.
- **Live canonical verified after worker restore:** PID17320 owned48, jar58698790/DLL02877688, no test pack, options resourcePacks[], configs all-on, world template hashOK, live row capture.ok=true warnings[] masks1.0/1.0 fps44.2. Main latest1373fe3 docs/evidence only after delivery. Goal remains active with carrier-look paused.

## RESUME ROUND 101 — region probe captured a real black-banner frame: emission is zero and finite; black cloth is ALREADY in the colorCopy raster carrier and display output

- Deployed integration/pbr11-merge build DLL d078deb8982014ad (jar978a2e21) with final-em1_32 archive, direct factory bench. Region single-shot probe API/env worked: native readbackTextureRegion log + three BMPs for exact frame.
- Located frame index via single-shot probes: f884 hero; f920/f950 lamp area; **f1450 was be-pan on a BLACK-banner run (final be-pan dark<8 1.244%, warnings[])**. Probe region x0,y200,w512,h128 captured four black banner silhouettes on coloured floor/wall.
- Quantitative region result on f1450: **emission region all zeros (mean0, min0,max0, nonzero0, mag0, cyan0)**; colorcopy mean RGB[150.73,152.34,154.96], dark<8 3.82%; **display identical mean/dark and same PNG look (black silhouettes)**. Native log confirms readbackTextureRegion ok, NaN=0 Inf=0 neg=0 nonzero counts; mechanism log preview region probe single-shot frame=1450.
- Interpretation: for this black-banner frame the pure black is already present in the raster carrier copied to colorCopy BEFORE the preview; the path preview emission is zero and finite, and the display output simply propagates the same black banner pixels. This rules out NaN/Inf emission and preview composite darkening for this captured frame; defect is upstream in raster/live colour target content or self-sustaining writeback state. Earlier late-refresh copy negative is consistent: copying an already-black live target cannot fix it.
- Next experiment: env-gated skip of path-preview composite/writeback (while rt_shadows1 path tracer still runs or disabled NRC correction) across repeated Fresh Foundry runs. If banners stay coloured with preview writeback skipped, the writeback is self-sustaining the black state and bypass/preserve-carrier fix is justified; if banners still black, raster banner draw under driver-active is at fault. No default changed this round.
- Evidence docs/evidence/region-probe-20261223/ (probe1450 emission/colorcopy/display BMP+PNG, matrix-probe*.jsonl).
- Live restored canonical no-pack: PID5524 owned48, launch51.7fps masks1.0/1.0 capture yes effective rt_shadows1/all-on, world hashOK. Main docs only; goal active resumed with max140.

## RESUME ROUND 102 — skipping path-preview writeback entirely still reproduced black be-pan in 1 of 4 fresh runs: defect is upstream in raster carrier/driver-active state, not preview writeback

- Diagnostic worktree commit b8abefd on integration/pbr11-merge adds env DX12_PT_SKIP_PREVIEW_WRITEBACK=1: after Stage-A DXR dispatch returns true immediately, before guide copies/composite/Pass2; run with DX12_NRC_PATH_BRIDGE=0 so NRC correction also does not write colour. Deployed DLLd078deb8 jar c3396724; final-em1_32 pack direct Foundry fresh runs skipwb1-4 all warnings[].
- Results: skipwb1 colored dark<8 .408% luma120.13; skipwb2 colored .411% luma120.31; **skipwb3 BLACK dark<8 1.237% luma119.43**; skipwb4 colored .415% luma120.01. So 3/4 colored,1 black.
- Interpretation: even with the path preview and NRC correction not writing the live colour, the black-banner frame still occurs. Combined with region probe f1450 (emission zero finite, colorCopy already black, display same), the black cloth originates in the raster world-colour target (or its copy) while the RT driver/scene is active, not from preview/NRC/emission writeback. Remaining suspect: raster entity-banner draw state/pipeline/descriptor or copy of live target under driver-active multi-pass frame; plain raster rt_shadows=0 colors them. Not fixed; next inspection should target the raster banner draw and live colour target state under rt_shadows=1 (e.g. compare dump of live colour before copy on a skip-writeback black run, inspect entity_banner descriptors/lighting or RT scene interaction).
- Evidence docs/evidence/region-probe-20261223/matrix-skipwb1..4.jsonl.
- Live restored canonical no-pack PID27320 owned48 launch53.3fps masks1.0/1.0 capture yes effective rt_shadows1/all-on, world hashOK. Main docs only; goal active.

## RESUME ROUND 103 — deeper driver isolation: black banners persist without path dispatch/G-buffer; skipping driver execute entirely makes it deterministic (4/4 black)

- Worktree integration/pbr11-merge diagnostics (final-em1_32 pack, calibrated final archive, direct factory Foundry):
  - commit5ae09b6 env DX12_PT_SKIP_DISPATCH=1 skips entire tryPathTrace attempt (plus NRC_PATH_BRIDGE=0). Runs skipdispatch1..5 warnings[]: be-pan dark .414,.413,.406 colored in1/3/5; **1.256/1.256 black in2/4** -> 2/5 black. Path-trace dispatch itself is not required.
  - commit3164ef1 env DX12_RT_SKIP_GBUFFER=1 (with SKIP_DISPATCH1+NRC bridge0) bypasses shared G-buffer guides. skipgb1..4 warnings[]: dark .409,.407 colored1/2; **1.256,1.256 black3/4** -> 2/4 black. G-buffer pass is not required.
  - commitb9aae88 env DX12_RT_SKIP_DRIVER_EXECUTE=1 returns after enableScene/frameIndex before execute, so no driver GPU passes/copy at all while rt_shadows config still enables RT scene/ownership. skipexec1..4: be-pan dark **1.261,1.260,1.263,1.260 — 4/4 BLACK**, luma119.08–119.41, warnings [settle timeout TLAS never stopped growing, no mask texture available for sampling (rt_shadows off?)] expected because driver compose skipped. So removing driver work does not fix; raw raster under driver-inactive/RT-scene-enabled is deterministically black banners in this diagnostic.
- Synthesis: path-preview writeback, NRC correction, path-trace dispatch and G-buffer are all ruled out as necessary causes. Under rt_shadows=1 with driver execute skipped, banners are always black; with normal driver execute they are coloured ~60–75% of fresh runs and black otherwise. Defect is upstream in raster world-colour content for banners; driver's executed passes apparently change state/timing that usually lets raster banners colour again, but not reliably. Next probe target: raster entity_banner draw state/pipeline/descriptors across frames with/without driver execute; inspect what driver leaves restored/changed that affects raster draws, and compare raw live colour target before copy.
- Evidence copied docs/evidence/region-probe-20261223/matrix-skipdispatch1..5, matrix-skipgb1..4, matrix-skipexec1..4.
- Live restored canonical no-pack: PID3704 owned48 launch59.1fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 104 — frame-start GPU idle wait does not fix banners; RT upload is CPU-only; raster/driver GPU state contention remains

- Code inspection: SectionRenderDispatcherRtGeometryMixin calls Dx12RtScene.uploadSection/removeSection; uploadSection validates packed mesh then Dx12Native.dx12RtUpdateSection -> native state.rs3610-3622 session.rt.update_section (CPU registry only, no GPU command/binding). So enableScene alone does not touch GPU render state.
- New worktree diagnostic commit636e3aa env DX12_WAIT_GPU_IDLE_AT_FRAME_START=1 waits via dx12WaitGpuIdle(sharedEncoder.nativeHandle()) at GameRenderer.render HEAD (Dx12RtShadowDriver.preparePipeline), before world rendering. Log confirms frame-start GPU idle wait ok count1/300/600/900/1200 in each run. Final-em1_32 pack direct Foundry waitstart1-4 warnings[]: be-pan dark .420 colored luma120.30; **1.246 BLACK luma119.88**; .415 colored120.38; .418 colored120.54 -> 1/4 black. Serialization at frame start before raster does not stabilize; cross-frame GPU overlap alone is not the cause.
- Combined with skipexec4/4 black vs normal mostly colored and skipdispatch/skipgb intermittently black: raster entity-banner draws under rt_shadows-active state are spontaneously black; driver GPU work changes probability but no tested wait/skip fixes. Remaining target: entity_banner raster pipeline/descriptor/lighting state and whether driver GPU work leaves a resource/state that banner draw consumes; next inspect Java renderer pipeline binding for entity_banner + compare raw color target on skipexec black frame.
- Evidence matrix-waitstart1..4.jsonl archived region-probe-20261223. Live canonical no-pack restored: launch exit0, effective rt_shadows1/all-on, world hashOK; current PID from status verified.

## RESUME ROUND 105 — raster draw-ring/SRV/pipeline-rebind gates tested: none fixes; ring-by-main-submits worsens rendering. Audit points to SRV/banner atlas or descriptor lifetime but unproven

- Worker raster-audit (read-only) confirmed entity_banner_pattern pipeline structure plausible: uniform table [Projection,DynamicTransforms,Lighting,Fog,Sampler2,Sampler0]; native PSO topoQUADS blend11>9 depthGE write0; Java scratch push appears correctly dirty/refilled. Black run shows every banner part including base/poles black while other entities colored -> unique factor is banner_patterns atlas SRV/texture, not global Lighting/lightmap. Identified real latent hazards: shared DrawHeap begin_frame global bump reset across encoders; descriptor section selection uses global device fence while command ring waits main submissions (helper readbacks may skew); SrvTableCache key omits descriptor format/register/view kind; deferred rebind after foreign state.
- Worker raster-gates implemented env gates on integration/pbr11-merge commit b53b6a8 (renderer/crates/gpu/src/cmd.rs only; Rust build DLL ae0ec56e84cff6e9 3,927,552B; redstone-gpu tests277 pass0fail6ignored incl2 new; native94/0/22). Defaults off; strict=1.
- True worktree + final-em1_32 direct Foundry tests (all warnings[]):
  - **DX12_DISABLE_SRV_TABLE_CACHE=1** nosrvcache1..4: be-pan dark **1.243 black**, .417 colored, .419 colored, **1.261 black** -> 2/4 black. Disabling SRV table reuse does not fix.
  - **DX12_FORCE_PIPELINE_REBIND=1** forcerebind1..4: dark **1.262 black**, **1.256 black**, .409 colored, .415 colored -> 2/4 black. Forced full pipeline/root/heap rebind does not fix.
  - **DX12_DRAW_RING_BY_MAIN_SUBMITS=1** ringmain1..4: all four warnings[] but be-pan dark **11.541,11.758,11.409,10.695%** and luma107.1,105.95,109.58,107.26 -> gate corrupts much more of scene (likely wrong section alignment); rejected diagnostic, not fix.
- Conclusion: SRV cache reuse and lazy pipeline rebind are not the cause. Ring selector remains a real latent hazard but naive self.submits substitution is invalid. Banner-specific factor still points at banner_patterns atlas/SRV or descriptor lifetime; need P0.1 live-color/atlas readback and P0.4 banner unlit/magenta fragment diagnostic rather than more timing knobs. Evidence matrix-{nosrvcache,forcerebind,ringmain}1..4.jsonl archived.
- Live restored canonical no-pack: launch exit0, PID17940 owned48, launch58.6fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Branch integration/pbr11-merge at b53b6a8 not merged; main docs/evidence only; goal active.

## RESUME ROUND 106 — banner fragment diagnostic implemented (magenta/unlit gates); magenta cloth visible proves fragment output reaches target on coloured runs; black-run capture not yet obtained

- Worker banner-shader-diag commit7a0ab3b on integration/pbr11-merge: Dx12ShaderCompiler env gates DX12_BANNER_DIAG_MAGENTA=1 replaces frag_main for pipelineLocation containing entity_banner with opaque magenta output; DX12_BANNER_DIAG_UNLIT=1 returns unlit Sampler0 texture (cutout preserves alpha); both default off, log `banner diag magenta active pipeline=...`/NOT applied. Java tests230 pass0fail39suites including8 new; jar27787821.../packaged61df23c9... with Rust DLL ae0ec56e...
- Deployed worktree to factory+final-em1_32 pack; magenta1 direct Foundry warnings[] be-pan dark.414 colored, log showed `banner diag magenta active pipeline=minecraft:pipeline/entity_banner_pattern`. Image archived shows ALL banner cloth panels bright MAGENTA at correct silhouettes while bases/poles remain dark (entity_banner base pipeline not matched or not compiled with diag); this proves the fragment shader output is written/visible on that run (not discarded/post-overwritten) and that only entity_banner_pattern cloth path was changed. magenta2 also colored dark.404 warnings[].
- magenta3/4 attempts stalled at factory launch without javaw (stale orphan Prism/bench churn); cleaned our own stuck benches and closed orphan Prism; no artifacts. Therefore we have not yet observed whether forced magenta stays visible or turns black on a black-banner run; that discriminator remains pending. Unlit gate not yet GPU-tested.
- Evidence matrix-magenta1/2.jsonl + magenta1 PNG archived region-probe-20261223. Live restored canonical no-pack: PID19232 owned48 launch57.4fps masks1.0/.9910 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 107 — magenta diagnostic under driver-execute-skip: cloth renders bright magenta instead of black! Banner fragment shader is executing; normal shader inputs produce black

- magenta3 and magenta4 normal magenta-diag runs both warnings[] and coloured (be-pan dark .405/.408%); still no black sample under normal execute.
- **Decisive deterministic test:** env DX12_BANNER_DIAG_MAGENTA=1 + DX12_RT_SKIP_DRIVER_EXECUTE=1 on same worktree jar/ DLLae0ec. Earlier without magenta, SKIP_DRIVER_EXECUTE gave black cloth in 4/4 runs (dark1.26%, luma119.1). With magenta diagnostic, be-pan dark **.414%**, luma119.97, warnings [settle timeout, no mask] expected skipped compose; archived image shows ALL banner cloth panels **bright magenta** at correct silhouettes on normal coloured scene, bases/poles dark (unmatched pipelines). Mechanism previous log confirms magenta active entity_banner_pattern.
- Interpretation: when normal shader produced pure black under raw raster/skip-execute, bypassing texture/lighting/vertex-color via opaque magenta makes cloth visible. Therefore banner fragment draws/executes and its output reaches colour target in the black condition too; pure black comes from the normal fragment's inputs/computation (Sampler0 banner_patterns atlas sample, vertex colour, or lighting/lightmap), NOT from post-shader overwrite/blend/copy failure. Combined with audit's observation all banner parts black and other entities colored, banner_patterns atlas/Sampler0 SRV zero sample is prime suspect; vertex colour/lightmap path secondary.
- UNLIT diagnostic (`DX12_BANNER_DIAG_UNLIT=1`) launched twice but attempts stalled before client start (no javaw) after bench churn; no artifact. It remains the direct discriminator: with skip-execute deterministic raw raster, if unlit textured cloth shows pattern colours -> Sampler0 intact so lighting/vertex colour causes black; if unlit cloth is black -> Sampler0/atlas sample is zero. Need retry unlit when factory launch healthy.
- Evidence matrix-magenta3/4.jsonl, matrix-magenta_skipexec1.jsonl, magenta_skipexec1-foundry-bepan-magenta.png.
- Live restored canonical no-pack launch exit0 PID18360 owned48 launch55.0fps masks raw/resolved .9490/.9320 (below1 this launch noted, capture yes) effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 108 — UNLIT texture-only banner diagnostic under deterministic skip-execute renders WHITE cloth, not black: Sampler0/banner_patterns atlas is intact; black comes from vertex-colour/lighting computation, not zero texture

- Env DX12_BANNER_DIAG_UNLIT=1 + DX12_RT_SKIP_DRIVER_EXECUTE=1 on worktree jar61df23c9/DLLae0ec56e with final-em1_32 pack. Log confirms `banner diag unlit active pipeline=minecraft:pipeline/entity_banner_pattern`. Run was slow (~10fps due skipped compose/settle) but completed clean exit0, warnings [settle timeout, no mask] expected skipped compose. be-pan luma122.88 p99206.6 dark.412%, colored scene.
- Archived image: all banner cloth panels render **bright WHITE** at correct silhouettes/letters/pattern mask; floor and other entities normal colour. No black cloth. Under identical SKIP_DRIVER_EXECUTE without diag, normal shader gave black cloth 4/4 dark1.26%. Unlit returns `Sampler0.Sample(UV).rgb` with alpha1 ignoring vertex colour/lighting/lightmap.
- Interpretation: banner_patterns atlas/Sampler0 texture is intact and samples non-zero (white base texture as expected); blackness is not zero texture/SRV. It arises in the normal fragment's remaining computation multiplying texture by vertex colour/dye and/or lighting/lightmap path (or code after texture sample). Magenta diagnostic already proved post-shader/blend/copy not at fault. Next discriminator: add fragment diagnostics preserving vertex colour only (tex*vertexColor) and/or lightmap only (tex*lightmap/Lighting) under deterministic skip-execute to identify which multiplier is zero/black on failing runs. Note this raw-raster skip-execute state may differ from intermittent normal-execute black runs, but it is our first deterministic reproducer.
- Evidence matrix-unlit_skipexec3.jsonl + unlit_skipexec3-foundry-bepan-white.png.
- Live canonical restored after closing test-spawned Prism/javaw; launch exit0 PID26444 owned48 launch61.8fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 109 — FINAL DISCRIMINATOR: banner vertexColor intact, but lightMapColor-multiplied texture is BLACK. Fault is banner lightmap varying/input (Sampler2 lightmap), not atlas Sampler0 or vertex dye

- Worker banner-shader-diag commitac2db6 adds env DX12_BANNER_DIAG_VCOLOR=1 (return Sampler0 tex.rgb * vertexColor.rgb only; bypasses lightMapColor/fog/ColorModulator) and DX12_BANNER_DIAG_LIGHT=1 (return Sampler0 tex.rgb * lightMapColor.rgb only, forcing vertex colour white). Java237 tests pass0fail39suites (15 banner tests), jar4197e1ab..., packaged deployed9f323183 with DLLae0ec56e.
- Deterministic SKIP_DRIVER_EXECUTE raw-raster state (normal shader was black cloth 4/4 dark1.26): full Foundry be-pan:
  - **VCOLOR1** vcolor_skipexec2: log active vcolor entity_banner_pattern expr tex*vertexColor. Result warnings settle/no mask expected; be-pan luma119.95 dark.407%; archived image shows ALL banner cloths **vividly dyed/painted** (purples, blues, teals, greens, pinks, yellows etc.) at correct silhouettes, pattern masks visible, no black cloth. Thus Sampler0+vertexColor varying (dye*directional lighting) are intact and bright.
  - **LIGHT1** light_skipexec1: log active light entity_banner_pattern expr tex*lightMapColor. Result warnings settle/no mask expected; be-pan luma119.13 dark1.323%; archived image shows ALL banner cloth **PURE BLACK** silhouettes while all other entities/scene normal colored (their normal shading uses their own lightmap correctly).
- Complete discriminator chain under deterministic black condition: normal → black cloth; magenta bypass all → magenta cloth; unlit tex-only → white cloth; vcolor tex*vertexColor → brightly dyed coloured cloth; light tex*lightMapColor → BLACK cloth. Therefore the zero factor is the banner's **lightMapColor varying / lightmap input (Sampler2 t4)** or the multiplication using it; Sampler0 atlas, vertex colour/dye, fragment execution, output merging and driver preview writeback are all exonerated for this deterministic reproducer.
- Prime suspects now: banner pipeline Sampler2/lightmap SRV or descriptor-table binding resolves to zero/wrong texture specifically for entity_banner_pattern draws (uniform-table order [Projection,DynamicTransforms,Lighting,Fog,Sampler2,Sampler0]), or banner lightmap varyings/vertex attributes/descriptor ring reuse at those late entity draws. Other entities sharing lightmap work; banner-specific failure fits Sampler2 binding of banner pipeline or its UV attributes. Next: instrument/log banner draw bindings for Sampler2 vs Sampler0 view/resource/texture labels on a skip-execute deterministic run, compare with a normal entity pipeline, and inspect lightMapColor varying/UV inputs; candidate test use unlit fallback only as diagnostic confirmation not final fix.
- Evidence matrix-vcolor_skipexec2.jsonl + vcolor_skipexec2-foundry-bepan.png; matrix-light_skipexec1.jsonl + light_skipexec1-foundry-bepan.png. (vcolor_skipexec1 single-scenario screenshot was invalid world-only and discarded; not used.)
- Live restored canonical no-pack: launch exit0 PID22040 owned48 launch63.4fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 110 — VCOLOR diagnostic shows vivid dyed cloth; LIGHT (tex*lightMapColor) shows BLACK cloth under same deterministic skip-execute condition. Banner lightMapColor varying/input is zero; atlas and dye intact

- Worker banner-shader-diag ac2db6f adds DX12_BANNER_DIAG_VCOLOR=1 and DX12_BANNER_DIAG_LIGHT=1; Java237 tests pass0fail39suites/15diag tests. Worktree jar4197e1ab/9f323183 deployed with DLLae0ec56e, final-em1_32 pack, full Foundry under DX12_RT_SKIP_DRIVER_EXECUTE=1 (settle/no-mask warnings expected skipped compose).
- **VCOLOR1** vcolor_skipexec2: log active vcolor expr tex*vertexColor. be-pan luma119.95 dark.407 warnings settle/no-mask; archived image all banner cloths vividly dyed (purple,blue,teal,green,pink,yellow...) at correct silhouettes with pattern masks, no black cloth. Sampler0 texture and vertexColor varying (dye*directional lighting) are intact/bright.
- **LIGHT1** light_skipexec1: log active light expr tex*lightMapColor. be-pan luma119.13 dark1.323 warnings settle/no-mask; archived image all banner cloth PURE BLACK silhouettes while other scene/entities normal colored. LightMapColor multiplier is zero/black specifically in banner pattern fragment; other entities light correctly.
- Decisive chain under deterministic raw-raster skip-execute (normal cloth black 4/4): normal black; magenta output bright magenta; unlit texture-only white; tex*vertexColor vivid dyed colored; tex*lightMapColor black. Zero factor is banner lightMapColor varying / lightmap sample input (Sampler2 t4) or the multiplication using it. Exonerated: Sampler0 atlas, dye/vertexColor, fragment execution/output merge, preview/NRC/copy. Prime suspects now banner-specific lightmap SRV/descriptor binding (Sampler2 t4) or banner lightmap UV/varying vertex attributes; other entities sharing lightmap work.
- Next: diagnostic output lightMapColor.rgb directly (confirm zero varying) and log banner draw bindings for Sampler2 vs Sampler0 (view handle/resource/label) against a normal entity pipeline; inspect banner vertex attributes TEXCOORD1/lightmap UV and shader varying mapping. Temporary unlit/white-lightmap fallback only diagnostic. Also skip-execute slowness ~10fps due settle/no-mask; full Foundry runs take ~7-9min, single-scenario-only files are invalid (no world setup) — do not use them.
- Evidence matrix-vcolor_skipexec2 + vcolor_skipexec2-foundry-bepan.png; matrix-light_skipexec1 + light_skipexec1-foundry-bepan.png.
- Live restored canonical no-pack: launch exit0 PID22548 owned48 launch57.7fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 111 — lightMapColor-only output bright white; banner bindings confirmed correct (Sampler2=Lightmap16x16 RGBA8, Sampler0=banner atlas1024x512 RGBA8); RGB split run coloured with all three inputs nonzero. Cross-run diagnostic variance complicates SKIP_EXECUTE baseline

- Worker f8bef8b adds DX12_BANNER_DIAG_LIGHTRAW=1 (return lightMapColor.rgb only) and DX12_BANNER_DIAG_BIND=1 (one-shot banner bind summary/detail). Worker52964f adds DX12_BANNER_DIAG_SPLIT=1 returning float4(Sampler0tex.r, lightMapColor.r, vertexColor.r,1). Java244 tests pass0fail40suites (19 diag tests); deployed jar e34bcd07 then b4690bc4 with DLLae0ec56e.
- lightraw_skipexec1: log active lightraw expr float4(lightMapColor.rgb,1). be-pan luma121.92 p99232.1 sat245.956 dark.412 warnings settle/no-mask expected; image shows banner cloth bright white/near-clipped. So the lightMapColor varying itself is NOT zero/bright on that run.
- Binding log in same run: `banner bind summary pipeline=entity_banner_pattern declaredSamplers=[Sampler2,Sampler0] boundSamplers=[Sampler2,Sampler0] missingSamplers=[] otherBound=[Sampler1,SkySampler]`; Sampler2 view0x10000002e texture0x10000002d label="Lightmap" formatRGBA8_UNORM16x16 mips1 usage0xd; Sampler0 view0x5000002b5 texture0x5000002b7 label="" RGBA8_UNORM1024x512 mips1 usage0xf. Both bound/live, no fallback/missing. Bindings appear correct at first push.
- split_skipexec1: log active split expr float4(bannerTex.r,lightMapColor.r,vertexColor.r,1). be-pan luma121.68 p99217.8 dark.415 warnings settle/no-mask expected; banner cloth renders bright yellow; pixel samples on cloth R228/G239/B154 etc => all three inputs nonzero in that run (texture R bright, lightmap G bright, vertexColor.r B ~154/255 nonzero).
- Nuance: changing diagnostic shader code changes workload/timing enough that these diagnostic runs land on coloured state; LIGHT earlier was black but lightraw/split/vcolor/unlit were colored. Under SKIP_EXECUTE normal shader was black4/4 earlier, yet diagnostic variants colored, so the zeroed input is state-dependent and cross-run expression comparisons are confounded. The LIGHT black result may reflect the same failing state affecting one input, not proof lightMapColor always zero. Bindings are correct at least early; still possible intermittent descriptor corruption later or vertex/lightmap varying state on normal shader.
- Next: need a failing-state capture WITH richer encoding/sampling in the same shader or repeated diagnostic runs until one lands black (e.g. split run reproducing black; or add a checkbox that outputs all three inputs normalized and sample on a black run). Also log banner bind state repeatedly during be-pan (not just one-shot first push) to see if handles change before banner draws. No final fix yet.
- Evidence matrix-lightraw_skipexec1 + PNG, matrix-split_skipexec1 + PNG, r111-banner-bind-and-lightraw-split-lines.txt.
- Live restored canonical no-pack: launch exit0 PID26836 owned48 launch56.7fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 112 — guarded tex*vertexColor fallback when fragColor max<=0.002 did NOT eliminate black banners (fb3 still black)

- Worker af62776 adds env DX12_BANNER_DIAG_FALLBACK=1 after normal frag_main: if max(fragColor.rgb)<=0.002, replace rgb with Sampler0.Sample(UV).rgb*vertexColor.rgb (preserve alpha/discard). Java247 tests pass0fail40suites/22diag tests; deployed jar b49e88b2 with DLLae0ec56e.
- Normal execute default all-on + final-em1_32 full Foundry: fb1 launch failed exit2 (test churn/orphan); fb2 warnings[] be-pan luma120.19 dark.409 colored; **fb3 warnings[] luma119.32 dark1.253 BLACK**. Mechanism log confirms `banner diag fallback active pipeline=entity_banner_pattern threshold=0.002 expr=Sampler0...*vertexColor.rgb`. Guard did not rescue the black frame: either actual failing fragColor is above0.002 linear (dark but not black in linear/tonemap), or vertexColor/other input also zero in the actual failure state. Evidence matrix-fb2/3.jsonl + fb2/3 PNG.
- Not a fix; env diagnostic only. Next: raise/inspect actual output value distribution in failing state (e.g. encode max channel into an unused alpha? or fallback threshold 0.05/0.1 with texture-only fallback), and repeat SPLIT until black to identify zeroed channel in the real failing state. Note diagnostics perturb state; normal-execute fb3 reproduces actual default-path black under FALLBACK env, so this is a valid test of guard trigger.
- Live restored canonical no-pack: launch exit0 PID20032 owned48 launch56.0fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 113 — split diagnostic normal runs always coloured; guarded fallback threshold raised to 0.1 still failed on fb01_2 black. Fallback not sufficient; failing output/inputs issue persists

- Worker8215ca2 extends FALLBACK: env DX12_BANNER_DIAG_FALLBACK_THRESHOLD clamped[0,1] default.002, optional FALLBACK_EXPR=tex. Java250 tests pass0fail40suites/25diag tests; jar22396ef7 deployed with DLLae0ec56e.
- SPLIT normal default execute splitnorm1..4: all warnings[] coloured be-pan dark .410/.414/.408/.409 luma121.2-121.7. Split diagnostic itself perturbs enough to avoid black state in 4/4 normal runs, so could not sample failing-state channels this way.
- Raised guarded fallback threshold0.1 + default tex*vertexColor expression normal default execute fb01_1..4: warnings[]; fb01_1 colored .410 luma120.15; **fb01_2 BLACK dark1.270 luma119.27**; fb01_3 colored .410; fb01_4 colored .414. Mechanism log confirms fallback active threshold=0.1 expr=tex*vertexColor. Even .1 guard did not rescue: either failing fragColor channel max >0.1 linear or tex/vertexColor inputs are also dark in failing state. Not a fix.
- Current honest status: diagnostics prove fragment runs; in separate non-failing runs texture, lightMapColor, vertexColor channels are bright and bindings correct; but in actual failing normal runs an unknown state makes final output black and simple guard thresholds/fallback inputs fail. Need failing-state same-frame instrumentation that does not change shader cost/outcome (e.g. write intermediate values to sideband debug buffer/alpha unused channel without altering computation) or inspect vertex/lightmap resource state at failing draws; brute forcing shader variants is perturbing the bug.
- Evidence matrix-splitnorm1..4.jsonl; matrix-fb01_1..4.jsonl + fb01_2-foundry-bepan-black.png.
- Live restored canonical no-pack: launch exit0 PID4844 owned48 launch51.2fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 114 — texture-only guarded fallback also returns near-black in failing normal runs (fbtex1, fbtex4). Failure is in Sampler0 sample/dark atlas state in the actual black state, not vertexColor

- Env FALLBACK=1 THRESHOLD=0.1 EXPR=tex -> generated guard replaces dark rgb with Sampler0.Sample(texCoord0).rgb only (ignores vertexColor/lightMapColor). Log confirms `threshold=0.1 expr=Sampler0.Sample(...).rgb`. Normal all-on default-execute Foundry final-em1_32 fbtex1..4 warnings[]:
  fbtex1 luma119.51 dark1.244 BLACK; fbtex2 luma120.21 dark.411 colored; fbtex3 luma120.10 dark.409 colored; fbtex4 luma119.39 dark1.259 BLACK. So 2/4 black despite texture-only fallback active.
- fb01_2 earlier black pixel stats: cloth min sRGB [1,2,3], means low; original output is far below linear0.1 threshold, so guard would trigger; fallback output remains dark => Sampler0 texture sample itself returns near-zero/black in the actual failing state (or the fallback guard was not actually executed for another reason; no log per-trigger). This reconciles with audit's prime suspect banner_patterns atlas/Sampler0 SRV zero intermittently; earlier diagnostic variants (unlit/vcolor/split/lightraw) rendered bright only because changing shader workload moved the run out of failing state.
- Root-cause working hypothesis now: banner-pattern atlas texture/SRV intermittently samples zero/dark in normal-execute banner draws (while other entities/Sampler0 block atlas work); possible descriptor-ring/SRV alias or atlas GPU texture content loss. Next: make a *non-perturbing* fallback trigger marker/log inside the guard (constant magenta or counter) to confirm trigger; instrument Sampler0 view/resource and atlas GPU content at banner draws; inspect descriptor table reuse/ring lifetime again specifically for banner atlas view0x5000002b5 texture0x5000002b7 1024x512.
- Evidence matrix-fbtex1..4.jsonl + fbtex1-foundry-bepan-black.png.
- Live restored canonical no-pack: launch exit0 PID24316 owned48 launch54.9fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 115 — constant-magenta guard (threshold0.1, preserves original alpha) did NOT trigger on black normal run fbmag_2: original fragment output was not <=0.1, or alpha/guard path differs; post-fragment/alpha or layered banner cause remains possible

- Worker0536542 adds FALLBACK_EXPR=magenta: guard body sets fragColor.rgb=float3(1,0,1) only if normal output max<=threshold; preserves original alpha/discard. Java251 tests pass0fail40suites/26diag tests; deployed jarFC4AE6A8? packaged via worktree.
- Normal all-on default Foundry final-em1_32 fbmag2..4 (fbmag1 launch failed transient): fbmag2 warnings[] luma119.27 dark1.266 BLACK cloth image despite active log `fallback active ... threshold=0.1 expr=constant-magenta`; fbmag3 colored .413 luma120.45; fbmag4 colored .412 luma120.12.
- Since constant magenta inside guard would be unmistakable, fbmag2 black proves the guard did not fire: normal fragColor.rgb max was above0.1 at output time (or alpha-related; guard tests rgb only and preserves alpha). Yet final cloth is near-black sRGB. Therefore blackening can occur AFTER the pattern fragment's numeric output—e.g. normal pattern alpha ~0 makes its bright rgb invisible so black base/background shows through, or a later draw/blend/state overwrites. Earlier unconditional magenta set alpha=1 and bypassed discard, so it rendered visible; unconditional diagnostics cannot distinguish rgb vs alpha. Texture-only fallback also preserved alpha and could be invisible if alpha0. This revises round114 conclusion: not proven Sampler0 zero in failing state; alpha/visibility or post-fragment blend/layering is back as primary suspect.
- Next: guard on alpha too or force alpha1 in fallback (e.g. if maxrgb<=0.1 OR fragColor.a<=0.1 -> magenta rgb and alpha1) and encode original alpha/rgb; test normal failing runs. Also inspect base `entity_banner` pipeline vs pattern overlay draw order/blend state. Evidence matrix-fbmag2..4.jsonl+fbmag2-foundry-bepan-black.png.
- Live restored canonical no-pack launch exit0 PID26264 owned48; **this launch live row masks raw0.0000 resolved "-" capture yes fps51.3** (RT mask missing/zero this launch, effective config rt_shadows1). Needs recheck/relaunch next round; noted not a gate pass. World hashOK options restored.

## RESUME ROUND 116 — alpha-aware magenta guard TRIGGERED on fbalpha_2 (magenta cloth on would-be black frame), proving normal pattern alpha was <=0.1 while RGB above threshold. But alpha-only repair AF runs still black 3/6: alpha is part of failing state, not sole cause

- Workerbaaeefa adds DX12_BANNER_DIAG_FALLBACK_ALPHA=1: guard also fires when fragColor.a<=threshold and sets alpha1; expr magenta sets constant magenta+alpha1. Java253 tests pass0fail40suites/28diag tests.
- Normal all-on default execute final-em1_32 fbalpha_1..4 with FALLBACK=1 THRESHOLD0.1 EXPR=magenta FALLBACK_ALPHA=1: logs confirm `fallback active threshold=0.1 alphaGuard=true expr=constant-magenta`. Metrics all warnings[] colored dark .406-.420 luma120.16-120.54; pixel analysis of cloth found **fbalpha_2 contains 9143 bright-magenta pixels**, others0; archived fbalpha_2 image shows ALL banner cloths bright MAGENTA on normal coloured scene. So on that run the alpha guard fired: original pattern fragColor.a<=0.1 while rgb-only guard in fbmag2 had not fired. This proves pattern alpha can be near-zero in a real failing frame, making its output invisible; magenta+alpha1 is visible.
- Worker16013bb adds DX12_BANNER_DIAG_ALPHAFIX=1: guard only `if (fragColor.a<=threshold) fragColor.a=1.0f;` preserving original RGB/lighting/texture. Java256 tests pass0fail40suites/31diag tests. Normal all-on default execute af1..6 warnings[]: **af1 BLACK dark1.259 luma119.73; af2 colored .411; af3 BLACK dark1.243 luma119.44; af4 colored .413; af5 BLACK dark1.261 luma119.62; af6 colored .409**. Mechanism log active alphafix threshold0.1. So merely forcing alpha1 on low-alpha pattern fragments did not rescue af1/3/5 (original RGB dark or guard state varied). Alpha-zero is part of the failing state but not the complete explanation.
- Narrowed status: in some failing frames pattern alpha is near-zero while RGB is bright (fbalpha2); in other failing frames RGB is also dark (af1/3/5). Root cause likely banner pattern inputs/SRV state intermittently zeroing both channels; or layered pattern/base interplay. Immediate mitigation candidates must handle both (e.g. when alpha<=0.1 OR rgb dark, restore both rgb and alpha from texture/vertexColor? but texture-only fallback failed, so not proven); diagnostic constant guard proves shader branch executes in real failing frame, a reliable trigger to log/repair.
- Evidence matrix-fbalpha1..4 + fbalpha_2-foundry-bepan-magenta-guard-triggered.png; matrix-af1..6 + af1-foundry-bepan-black.png.
- Live restored canonical no-pack after correcting relaunch typo: launch exit0 PID26340 owned48 launch43.5fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 117 — combined RGB+alpha guarded fallback (tex*vertexColor + alpha1) still failed on fbboth_1 black; loop stalled after run2, cleaned

- Env FALLBACK=1 THRESHOLD=0.1 FALLBACK_ALPHA=1 with default expr tex*vertexColor generated guard fires on rgb<=0.1 OR alpha<=0.1 and sets rgb=Sampler0.Sample(UV).rgb*vertexColor.rgb and alpha1. Deployed worktree jar eb7efb10 packaged with DLLae0ec56e, final-em1_32 pack.
- Normal all-on default-execute Foundry: **fbboth_1 warnings[] luma119.59 dark1.311 BLACK** despite active guard; fbboth_2 warnings[] colored dark.401 luma120.37. fbboth_3.. loop stalled after run2 (bench/factory orphan churn); killed own leftover loop and restored live. Negative: even restoring both rgb from tex*vertexColor and alpha1 in guard does not rescue at least fbboth_1, implying those inputs themselves are dark/zero on that failing frame, or guard branch state varied. Constant magenta guard proved visibility only when constant color used.
- Status: mitigation not found. Diagnostics show real failing frames can have alpha<=.1 (fbalpha2 guard triggered) or rgb<=.1 (alphafix runs black), and texture*vertexColor fallback can still be dark (fbboth1, fb01_2). Root cause remains banner-pattern input/SRV/binding state intermittently zeroing channels; simple shader fallbacks insufficient. Evidence matrix-fbboth1/2.jsonl + fbboth1-foundry-bepan-black.png.
- Live restored canonical no-pack: launch exit0 PID21332 owned48 launch56.1fps masks1.0/1.0 capture yes effective rt_shadows1/all-on world hashOK. Main docs/evidence only; goal active.

## RESUME ROUND 118 — BREAKTHROUGH: DX12_DRAW_HEAP_PER_ENCODER=1 (bb62e32) eliminated black/dark artifact across 10/10 fresh Foundry runs = 50/50 captures warnings[]. Per-encoder descriptor heaps; FPS neutral

- Worker raster-gates bb62e32 (integration/pbr11-merge parent16013bb): native state.rs Bridge::create_command_encoder skips context.set_draw_heap(session shared heap) when env strict DX12_DRAW_HEAP_PER_ENCODER=1; each drawing encoder lazily creates/owns private DrawHeap (~20MiB each, shared unused). Native tests 95 pass0fail22ignored; gpu277 pass0fail6ignored; DLL227298d9ddf668de size3,929,088B.
- Direct worktree+final-em1_32 pack Foundry default all-on, main calibration: **10 fresh runs heapiso1..10, all warnings[] across all 5 scenarios (50/50 rows)**. be-pan darkLt8 .022-.028% (heapiso1 .024,2 .028,3 .026,4 .025,5 .026,6 .022,7 .028,8 .027,9 .028,10 .025) vs default colored baseline .40-.42% and black failures1.24-1.31%; luma120.30-120.84 p99205.9 sat2450.0. Visual heapiso1 image: all banners vividly dyed colored, other entities also brighter/cleaner (likely prior descriptor alias was darkening more draws). This is first intervention to eliminate defect across repeated fresh normal runs.
- FPS neutral vs19 default fb runs: hero115.0 vs115.5; lamp-flyover71.1 vs70.1; be-pan96.5 vs96.6; coolant-pan97.7 vs96.8; night-glow108.9 vs109.2.
- Mechanism fits audit: shared DrawHeap begin_frame reset bump pointer across multiple encoders; second encoder mid-frame overwrote descriptor slots used by earlier banner/entity draws, zeroing alpha/rgb inputs; dedicated heaps remove cross-encoder overwrite. Evidence matrix-heapiso1..10.jsonl + heapiso1-foundry-bepan-colored.png.
- Next: integrate clean default-on fix into main from current main993e2dd via fresh branch/worktree heap-fix (worker raster-gates now doing only state.rs port), validate clean build full Foundry/showcase and memory/perf, preserve no-regression gates. Goal active.

## RESUME ROUND 119 — INTEGRATED TO MAIN: default per-encoder DrawHeap fix merged (aad131a, clean port d9f5527 on main993e2dd). Clean default-on build validated 35/35 Foundry rows + full showcase 29/29 captures warnings[] gate pass; live restored on new build

- Clean worker port d9f5527 (worktree heap-fix, branch fix/per-encoder-draw-heap): main state.rs now leaves draw_heap unset per command encoder by default; first descriptor push lazily creates encoder-owned DrawHeap. DX12_DRAW_HEAP_SHARED=1 strict opt-out restores legacy shared ring. Only renderer/crates/native/src/state.rs changed (+64/-6); no banner diagnostics/Java experiments included. Native tests89 pass0fail22ignored incl opt-out parser test; redstone-gpu tests275 pass0fail6ignored. Clean release DLL b0a11d34961cee5c... size3,866,112B. Merged cleanly to main (merge commit aad131a) and pushed.
- Main package used for showcase: redstonerender-1.6-ourDLL.jar embedded DLL b0a11d... main renderer/out/dx12_mc.dll updated clean build; canonical p2/instances updated with new jar/DLL.
- **Clean default-on Foundry runs hf1..hf7 (no env gate, main jar+clean DLL b0a11d, final-em1_32 stress pack, normal all-on default execute): every run 5 rows => 35/35 captures warnings[] and all be-pan darkLt8 colored .023-.027%** (hf1 .026,hf2 .025,hf3 .023,hf4 .027,hf5 .027,hf6 .023,hf7 .026), luma120.30-120.68, p99205.9. Contrast env-gated bb62e32 10 runs =50/50 rows clean; prior default was colored .40-.42% or black1.24-1.31%. Evidence docs/evidence/heapfix-showcase-20261222/foundry-hf1..7.jsonl.
- **REDSTONE SHOWCASE full performance suite run on integrated main build (`python eval/evalctl.py run --suite eval/suites/showcase-performance.json --tag heapfix`): 6/6 jobs passed exit0 in 54-79s each.** Artifacts bench/matrix-heapfix-showcase-perf-{atrium,forge,horde,foundry,cavern,vista}.jsonl: **29 shots total, 29 captures present, 0 warnings, 0 rows with warnings** (5/5/5/5/5/4). CPU gate `python eval/showcase_gate.py --json` **verdict pass, ok true, failures []**. Captured gate result copied docs/evidence/heapfix-showcase-20261222/showcase-gate-result.json; Foundry be-pan 2560x1440 capture shows all banners vividly coloured/dyed, other entities clean; archived showcase-foundry-be-pan-heapfix.png.
- Suite per-scene FPS means: atrium45.5, forge44.3, horde68.5, foundry67.4, cavern58.2, vista68.0. Mask raw/resolved: atrium1.0/1.0, forge.999/.999, horde.836/.844 (documented exception), foundry.997/.989, cavern1.0/1.0, vista1.0/.999.
- Impact: shared DrawHeap bump pointer could be reset by another encoder beginning mid-frame, overwriting descriptors still used by banner/entity draws -> zeroed alpha/rgb inputs producing black cloth; per-encoder ownership removes cross-encoder overwrite. Likely also removes dark/dull tints seen in default runs (dark % dropped from .40-.42 to .02-.03). FPS neutral on repeated Foundry: hero115.0 vs115.5, lamp71.1/70.1, be-pan96.5/96.6, coolant97.7/96.8, night108.9/109.2. Memory caveat: unused shared session ring still allocated (~20MiB) plus ~20MiB per drawing encoder lazily; acceptable validated default, future cleanup can stop allocating unused shared ring.
- **Live restored and verified on integrated build:** new main jar/hash58558a1d... embedded DLL b0a11d34 copied to p2/default/factory; factory options restored no experimental pack; configs all-on both instances; world template installed; launch_playable.py exit0; tracked client PID19432 owned48, in-world live-forest all-on, launch row **65.1 fps, masks raw1.0000 resolved.9940, capture yes**, effective rt_shadows1. Verified installed DLL hash b0a11d34.
- Deliverable unchanged deliverables/RedstonePBR-1.1.0 validated pack; parity gap matrix honest: rendering correctness win (black banners/dark descriptor corruption eliminated) integrated; broader RTX-class material-shading parity remains open/paused experiments. Evidence dir docs/evidence/heapfix-showcase-20261222. Goal updated/armed revision12 max140, timeline per-encoder-heap-fix done.
