# Final RedstonePBR 1.1.0 zip — first live test on current main (round 56)

Status: **tested end-to-end, not acceptable as-is; branch shading/tooling not yet merged.**
This is the first live-client run of the pack archive from the separate user resource-pack
worktree, not a helper-rebuilt derivative.

## Artifact and branch

- Branch `feat/redstone-pbr-1.1`, unique commit `64adcaf` on top of older main (`9c8b3ba`);
  at test start it was **ahead 1 / behind main 47** commits.
- Archive `.agents/worktrees/dsh-95668fda-c3de/dist/RedstonePBR-1.1.0.zip`:
  **8,202,794 B**, SHA-256 `a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1`,
  14,433 entries, 1,428 PNGs under `textures/block`, 2,644 relocated sidecars under
  `textures/labpbr/block` (zero `_s`/`_n` under block), all 14 environment textures retained.
- Branch files relative to current main: pack tools/tests/docs/branding plus renderer/Java
  shading changes in four files (`rt_path_trace.hlsl` +143/−?; `path_trace.rs` +331,
  `rtpso.rs` +31, `BlockMaterialLibrary.java` +540 lines changed). `git merge-tree
  --write-tree main feat/redstone-pbr-1.1` exited **0** with clean tree
  `b3a446d806e6115a768e8f22a00275a1c589a610` — no textual merge conflicts.

## Live test — raw final zip on main `9325617` (jar58698790 / DLL02877688)

Installed the archive raw (no helper recalibration) in factory `resourcepacks`, pointed
`options.txt` at it, reset FrozenAB2 template, ran focused serial Atrium5 + Foundry5
(`finalzip-20261223-*`):

- Both jobs passed; **10/10 captures OK, all warnings[]**.
- Startup mechanism: `path-trace LabPBR sidecar atlases: sprites=1332 labpbr_s=1322
  labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=67014
  _s.alpha255=0` — the relocated sidecars load correctly on current main.
- **Atrium visibly clips:** hero luma126.2, p99 253.3, all≥245 **1.1313%**; glass-vault
  p99 254.0/all≥245 1.2947%; ember-apse p99 254.1/all≥245 2.2193%; reflection-closeup p99
  237.9/.0501%. Hero shows blown chandelier/lamps plus white flame-like streaks on walls/floor.
- **Foundry:** hero luma142.0, p99 220.5, all≥245 .1796%; night-glow p99 222.5; but
  **be-pan shows banners black again** with warnings[] and dark<8 1.443% (other shots
  ≤.108%). Raw final zip is therefore not visually acceptable yet.

Evidence: `docs/evidence/redstone-pbr-1.1-final-zip-20261222/` (summary.json, four raw
JSONLs, hero/be-pan/glass-vault/Foundry-hero PNGs, branch-vs-main shader diff, merge-tree
output).

## What the branch adds (not yet in main)

From `branch-vs-main-rt_path_trace.diff` and branch docs (claims are branch-side until
independently tested):

- `_s.B` split properly: B≤64 porosity; B>64 subsurface `sss=(B·255−65)/190`.
- Porosity nudges roughness: `roughness = saturate(roughness + 0.08·porosity·(1−roughness))`.
- SSS sun-diffuse wrap: `wrap=0.10·sss`, `ndlDiffuse=saturate((rawNdotL+wrap)/(1+wrap))`;
  specular stays ordinary cosine; shadow gates light.
- `_n.A` height decoded; material AO `saturate(ao + 0.10·height·(1−ao))`; AO attenuates
  local block-light diffuse and primary diffuse indirect lobe only; direct sun/specular/
  emission untouched. No parallax.
- Neutral defaults when sidecars absent: AO1/SSS0/porosity0/height1.
- Emission formula is unchanged (`saturate(baseAlbedo) * emissive * 4.0`), so the raw zip's
  clipping is not fixed by the branch shader alone. AI material proposals assigned full
  emission alpha; helper calibration (1/32) previously needed for the PR artifact may be
  needed for this final archive too.

## Next steps (lead-owned, no user technical decisions needed)

1. Bring branch `64adcaf` onto a current-main integration worktree (clean merge), build
   Java+Rust isolated, run tests/gates.
2. Produce a calibrated final archive (e.g. fixed helper `--factor 0.03125` on this final
   zip) and compare raw vs calibrated on Atrium/Foundry; separately diagnose black banners
   under the full final pack (block-entity proxies already default off).
3. Run full29 on merged shading + calibrated final pack; judge visible PBR benefit
   (porosity/SSS/AO/height metadata effects) and choose before/after images for the user.
4. Only then promote as canonical; raw final zip must not ship as-is.

## Round 57 — branch merged/built/tested in isolated integration worktree

- Created worktree `.agents/worktrees/pbr11-merge`, branch `integration/pbr11-merge`,
  merged `feat/redstone-pbr-1.1` onto main `b0ff8b7`: merge commit **`67c5e79`**, no conflicts.
- Isolated worker `pbr11`: Java build **BUILD SUCCESSFUL**, **217 tests pass**; Rust build
  success, merged DLL 3,880,960 B sha `51ffd7c42f8c5965…`; `redstone-rt` CPU tests **241
  passed / 0 failed / 15 ignored**; `redstone-shaders` **48 passed / 0 failed**. Packaged
  merged jar 3,040,248 B sha `2ed1313f6ba22903…`; deployed to factory for tests only.

### Merged build + raw final zip (`mergedraw-20261223-*`)

- Atrium5+Foundry5 passed, 10/10 captures OK warnings[], atlases1322/1322 decodeFail0.
- Atrium clipping persists/worse: hero luma126.5 p99 254.0 all≥245 **1.3707%**; glass-vault
  1.3783%; ember-apse 2.3632%.
- Foundry hero luma142.9 p99 221.6 all≥245 .1412%. **be-pan banners visually COLORED**
  in this run (dark<8 .536%). So branch shading does not fix raw emission clipping.

### Merged build + calibrated final zip (`mergedcal-20261223-*`)

- Calibration of the final archive itself: helper `--factor 0.03125` →
  `.eval/packs/RedstonePBR-1.1.0-final-em1_32.zip` **8,200,643 B** sha
  `7aeef1c9cf339de93568e063d61968594dddc2fa3cc0e76e973965196a377d48`; 1,322 specular PNGs
  scaled, 58,118 non-sentinel alpha values changed, 493,818 zero alpha preserved, no further
  relocation needed.
- Atrium/Foundry both passed, 10/10 captures OK warnings[].
  **Clipping fixed:** Atrium hero luma123.2 p99 234.1 all≥245 **0.0%**, dark0.0%;
  glass-vault p99 198.3/.0028%; ember-apse p99 234.4/.066%. Foundry hero luma140.5 p99
  219.5 all≥245 **0%**, dark .001%; coolant-pan/night-glow all≥245 0%.
- **Banner regression still present under the final pack:** Foundry be-pan dark<8 **1.433%**
  and visually **banners BLACK again**, warnings[] — even though the raw merged run just
  before had them colored. Blackness is nondeterministic under the merged build/full final
  pack; it is not fixed by emission calibration. This remains a release blocker.

Evidence copied under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`
(`mergedraw-*`, `mergedcal-*` JSONLs; colored raw be-pan; black calibrated be-pan; fixed
calibrated Atrium hero). Merged branch is **not merged to main yet**; main stays
`b0ff8b7`+docs, canonical runtime artifacts remain jar58698790/DLL02877688. Factory was
restored from preserved known-good canonical artifacts after tests.

### Next

1. Diagnose/stabilize banner blackness under merged shading/full final pack (colored raw vs
   black calibrated both warnings[]; likely state-dependent renderer, not pack calibration).
2. Once banners stable, run full29 merged shading + calibrated final archive; compare
   against clean5 control and no-pack/PR1.1 derivative; judge visible PBR benefit.
3. Only then merge integration branch to main and promote a calibrated final pack vector.

## Round 58 — banner blackness is nondeterministic and NOT caused by proxies

- **Identical-config repeat:** merged build jar2ed1313f/DLL51ffd7c4 + calibrated final zip
  on fresh-reset Foundry5 (`mergedcal2-20261223-foundry`): 5/5 captures OK/warnings[],
  hero luma140.5 p99 219.5, be-pan luma122.4 dark<8 **.541%**, visually **banners
  COLORED**. Earlier `mergedcal` used the same build/pack and had be-pan dark<8 **1.433%**
  with banners BLACK. So the banner state alternates between identical runs.
- **All path-trace proxies disabled:** set `DX12_PT_PROXIES=0`; log confirms
  `[rt-path-trace] entity proxies disabled by DX12_PT_PROXIES=0 (proxy-off control)`.
  Same merged build + calibrated final zip, fresh-reset Foundry5
  (`proxyoff-20261223-foundry`): 5/5 captures OK/warnings[], hero140.4 p99 219.5, but
  be-pan luma121.5 dark<8 **1.446%**, visually **banners BLACK**. With ALL proxies off the
  defect persists, so earlier proxy correlation was coincidental; banner blackness is not
  caused by entity/particle/held-item/block-entity TLAS proxy boxes.
- Pixel check: black-run banner cloth is pure near-zero RGB with equal channels, while the
  colored run has patterned coloured cloth. Startup logs show `entity_banner` /
  `entity_banner_pattern` pipelines compiled and the banner_patterns atlas created, with no
  errors; provenance of the black output (entity lighting/pipeline/texture state vs RT
  interaction) is still unknown. Next isolate `rt_path_trace=0` vs `rt_shadows=0` under the
  same merged calibrated pack to locate which subsystem flips the banners black.
- Evidence copied under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`
  (`mergedcal2-*`, `proxyoff-*` JSONLs/PNGs; summary keys `round58_banner_diagnosis`).
  Canonical main/runtime untouched; merged integration branch still isolated.

## Round 59 — `rt_path_trace=0` isolation attempt aborted (invalid all-on combination)

- Deployed merged build + calibrated final pack for a Foundry5 diagnostic suite with
  `rt_path_trace=0` (shadows/NRC/other all-on flags left at profile values) and
  `rt_shadows=0`. The first variant captured only `foundry-hero` (no banners in view) and
  then stalled; no further rows/artifacts were produced, the job remained `running`, and the
  suite was cancelled. No banner-colour evidence was obtained from this attempt; the
  `rt_path_trace=0` mixed all-on combination is not a valid diagnostic profile as launched.
- Canonical runtime was restored immediately: jar58698790/DLL02877688, no pack, template
  world reset, options/profile aligned. A cleaner next isolation would toggle one subsystem
  with its dependent flags (e.g. path_trace=0 with NRC/denoise-requiring path flags off, or
  `rt_shadows=0` alone in a separate run), not leave the all-on path flags half-enabled.

## Round 60 — RT shadows OFF colours the banners (diagnostic only)

- Deployed merged build jar2ed1313f/DLL51ffd7c4 + calibrated final zip, fresh-reset Foundry5
  with **`rt_shadows=0`** and path tracer/other flags unchanged (`diag-noshadows2`; fresh
  job id because cancelled-suite state held the old id). 5/5 captures OK.
- Every row carries the expected diagnostic warnings `settle timeout (TLAS never stopped
  growing)` and `no mask texture available for sampling (rt_shadows off?)`, so this is
  **not shippable**.
- Images: hero140.4, be-pan luma121.4 dark<8 **.509%**, **all five banners visibly
  COLORED**; no black-banner instance.
- Combined with round58: black banners occur only with `rt_shadows=1`, alternate across
  identical runs, and persist with **all path-trace proxies disabled**. Therefore the
  defect is tied to the **RT sun-shadow pass/mask interaction with banner cloth**, not
  path-trace proxy boxes, pack emission calibration, or missing banner textures.
- Evidence: `docs/evidence/redstone-pbr-1.1-final-zip-20261222/noshadows-foundry.jsonl`,
  `noshadows-foundry-bepan-colored.png`, summary key `round60_shadows_off_isolation`.
  Canonical runtime restored; merged branch still isolated; release blocker open.

## Round 61 — shadow-mask code inspection (no code change yet)

`renderer/crates/shaders/hlsl/rt_sun_cone_shadow.hlsl` shows how the RT shadow pass
produces the visibility used when `rt_shadows=1`:

- It loads a depth value per pixel (`DepthTex.Load`), treats depth≤1e-6 as sky, requires all
  four neighbours to be geometry, reconstructs world positions `P`, builds a normal from
  central depth differences (`cross(Pu-Pd, Pr-Pl)`), flips it toward the camera, and offsets
  the ray origin by `normalOffset + 0.05*(1-nDotL)` along that normal (lines175–243).
- It then traces `RT_SUN_CONE_SAMPLES` cone rays toward the sun with opaque first-hit rays
  and writes `visibility` to the mask (lines281–343).
- Because all path-trace proxies were disabled in round58, banners are not in the
  proxy-instance TLAS; the remaining likely cause is the **mask value computed for banner
  pixels from the depth/normal reconstruction (or the depth content at the time the mask is
  dispatched)**. Thin vertical cloth next to a deep background can produce a bogus
  reconstructed normal/origin, and depending on what depth/previous-frame state is present
  at mask time the banner can end up with visibility0 (black) or correctly lit.
- Candidate renderer fixes to test in the isolated merged worktree: (a) treat depth
  discontinuities / tiny central-difference normal as unshadowed for thin silhouette pixels
  instead of returning an arbitrary normal; (b) raise/clamp the normal-offset bias for
  near-planar grazing pixels; (c) determine whether the shadow mask is dispatched before or
  after banner/block-entity depth is committed and align it so banner pixels see their own
  depth. This is a hypothesis; no change has been made or claimed as fixed.
- Main unchanged; canonical runtime/live client remain on jar58698790/DLL02877688; merged
  branch remains isolated until banners are stable.

## Round 62 — shadow-mask hypothesis needs narrowing: mask is skipped when path tracer owns lighting

- Follow-up code read of `Dx12RtShadowDriver`: line965 sets `pathTraceOn =
  getRtPathTrace()==1`; lines1027–1036 explicitly say the legacy sun-cone visibility mask
  is dispatched **only when `!pathTraceOn`** ("When the opt-in DXR path tracer owns lighting
  it is not dispatched at all"). Therefore the round61 mask-depth hypothesis cannot by
  itself explain black banners in our `rt_path_trace=1` runs, unless a different mask/guide
  path is involved. No code has been changed on that hypothesis.
- Also from the header: `rt_shadows=1` opens `Dx12RtScene.enabled`, letting mixins upload
  chunk geometry/TLAS; `rt_shadows=0` (round60) disables the RT shadow scene path more
  broadly, not only a final shadow multiply. So the colour difference could be caused by RT
  scene/BLAS capture, guide/denoiser input, or another consumer gated by `rt_shadows=1`,
  rather than the legacy mask shader.
- Refined next step: trace every consumer of `rt_shadows`/`Dx12RtScene.enabled` that touches
  block-entity/banner pixels or the path-trace guides (composite, NRC/RR guides, raster
  entity shading), and compare the same Foundry view with `rt_shadows=1` but RT scene
  geometry upload disabled/stubbed if such a diagnostic exists. Do not treat the shadow
  mask as confirmed cause.
- Main/canonical runtime unchanged; merged branch still isolated; banner blocker open.

## Round 63 — refined hypothesis: path-trace preview coverage / raster fallback on banner pixels

- Reading `Dx12RtShadowDriver` lines1130–1186: with `rt_path_trace=1`, the DXR path tracer
  owns the complete lighting route and its **preview composite writes the final world
  colour**; the hybrid legacy composite is skipped. `rt_shadows=1` is what enables the
  driver/RT scene at all; `rt_shadows=0` disables the driver (line2172 "disabled
  (rt_shadows=0) — RT scene released, plain rendering"), so the round60 colored result was
  effectively plain raster rendering, not merely "shadows off".
- After the block-entity proxy opt-in fix, the path tracer has **no banner geometry** in its
  proxy TLAS. Banner pixels must come from the raster carrier fallback / uncovered-pixel
  handling in the path preview composite. A nondeterministic coverage or guide-state flip at
  those pixels (e.g. treating banner pixels as path-covered with black radiance instead of
  falling back to the raster carrier) would produce the observed pure-zero banner cloth
  while neighbouring terrain renders normally. This is a hypothesis; not confirmed.
- It explains more of the evidence than the legacy mask idea: legacy mask is skipped when
  pathTraceOn; disabling all proxies didn't help because banner geometry is absent either
  way; raw/calibrated pack changes only timing of the preview state; `rt_shadows=0` bypasses
  the path-preview composite entirely.
- Next test without the invalid all-on mix: clean hybrid/plain profile
  (`rt_path_trace=0`, NRC/path-dependent flags off) versus path trace on, repeated Foundry
  be-pan; if banners are reliably colored without path trace, inspect native preview
  composite/uncovered fallback on banner/block-entity pixels and fix coverage classification
  or restore a correct raster-carrier fallback. No code changed yet.

## Round 64 — two consecutive coloured runs with NRC path bridge disabled; causation not yet proven

- With merged build + calibrated final pack, exported `DX12_NRC_PATH_BRIDGE=0` and ran
  fresh-reset Foundry5 twice (`nrcbridgeoff`, `nrcbridgeoff2`). Log confirms
  `rt_nrc effective=off on path-traced frames: NRC inactive or disabled by
  DX12_NRC_PATH_BRIDGE=0 (hybrid NRC is unaffected)`.
- Both runs: 5/5 captures OK/warnings[]; hero140.5/140.4, be-pan luma122.2/122.1
  dark<8 **.535%/.531%**, and the image shows **all banners COLORED**. Earlier identical
  runs with the bridge enabled alternated colored/black.
- **Caveat from code:** `nrc_gi.hlsl` bridge delta is
  `displayLin * clamp(relErr*PATH_BRIDGE_RESPONSE, ±PATH_BRIDGE_MAX_REL) * agree *
  gain*mask*ramp`, hard-bounded to **±4% of the pixel's own display-linear value** and
  zero on black. The correction cannot directly turn a coloured banner pure zero. Disabling
  the bridge may only shift NRC workload/frame timing/state that triggers the black flip.
  Two colored runs are suggestive, not proof of a fix; need more bridge-off repeats and
  bridge-on controls, and no env workaround should be shipped as a fix.
- Evidence: `nrcbridgeoff-foundry.jsonl`, `nrcbridgeoff2-foundry.jsonl`,
  `nrcbridgeoff2-foundry-bepan-colored.png`, summary key `round64_nrc_bridge_off`.
- Round-64 live restore needed a second relaunch: first relaunch inherited `rt_shadows=0`
  from the previous diagnostic config (effective row showed0) and pinned options from the
  job; corrected by restoring options + config rt_shadows=1 **before** launch. Final live
  row verified effective `rt_shadows=1`, options true/128 no cloudStatus.

## Round 65 — preview reads a copied raster carrier; suspect copy timing/hazard for banner pixels

- `Dx12RtShadowDriver` lines1037–1038, 1075–1076, 1767–1784: when `rt_shadows=1` the driver
  copies the world colour target into `this.colorCopy`; with `rt_path_trace=1`,
  `rtx_sky` is skipped so `sceneTex/sceneView = colorCopyView`, passed as
  `pf.sceneColorCopyView` to the path-trace preview. The Java preview composite
  (`Dx12PathTracePass.COMPOSITE_PS`) loads `SceneColor` (that carrier copy), and with guided
  modulation OFF (default) `outColor = sceneLinear` and `lerp(sceneLinear,outColor,coverage)`
  is exactly `sceneLinear`, plus additive primary emission. Therefore if banner pixels are
  missing/black in `colorCopy`, the preview writes black cloth even though the live raster
  target has coloured banners.
- This fits the observed subset: driver active only with `rt_shadows=1`; plain raster
  (`rt_shadows=0`) always colored; path-trace proxies irrelevant; pack calibration only
  changed frame timing; disabling the NRC bridge (round64) changed workload/timing and two
  runs colored. NRC's own correction cannot zero pixels (bounded ±4%).
- Working hypothesis: a **copy timing/synchronization hazard** lets `colorCopy` omit or read
  stale/zero data for banner/block-entity draws on some runs (or the copy is taken before
  those draws are committed). Verify by dumping `colorCopy`/carrier on a black-banner run
  vs colored run, or moving/duplicating the copy after entity draws with proper resource
  barriers; inspect line1038 call ordering relative to block-entity/entity render submission.
  Not yet confirmed; no code changed.

## Round 66 — Stage-C history math rules out history darkening; carrier copy itself must be black

- `Dx12PathTracePass.COMPOSITE_HISTORY_PS` (lines505–517): when camera/size/frame are
  continuous, it clamps previous history to `[current*0.75-0.02, current*1.25+0.02]` and
  returns `lerp(current, clampedHistory, 0.65)`. Even with a black history texel and
  coloured current, the result is `0.35*current + 0.65*max(0,0.75*current-0.02)`, about
  0.8375*current-0.013 — darkening of at most ~16%, never pure zero. Camera discontinuities
  bypass history entirely. Therefore Stage-C history cannot turn coloured banner pixels
  black.
- Combined with the preview formula (guided modulation OFF: current=sceneLinear carrier
  exactly), the pure-zero banner cloth must already be present in the **raster carrier
  `colorCopy`** (or its copy to the path pass) on black runs. The problem is upstream of the
  preview composite/history; focus on line1038 `dx12CopyTextureToTexture(color→colorCopy)`
  ordering, resource barriers/state for the color target, and whether banner/block-entity
  draws are committed to that target at copy time. No code change yet.

## Round 67 — late carrier-refresh experiment reverted (1 coloured / 2 black)

- Tested an uncommitted integration-worktree change: repeat
  `dx12CopyTextureToTexture(color → colorCopy)` immediately before `tryPathTrace` consumes
  the carrier (so if the earlier copy was stale/early, the late same-list copy would carry
  final banner pixels). Java worker pbr11 build succeeded (experimental jar
  `35e799744a7f242a…`); no native change.
- Ran calibrated final zip + merged shading on fresh-reset Foundry5 three times:
  `refresh1` be-pan luma122.4 dark<8 **.545%**, banners **coloured**; `refresh2` luma121.7
  dark<8 **1.436%**, banners **black**; `refresh3` luma121.5 dark<8 **1.437%**, banners
  **black**. All runs warnings[].
- Repeating the carrier copy immediately before the preview **did not stabilize banners**.
  If the late copy executes correctly, either the live colour target is already black at
  banner pixels while the driver is active, or the copy/resource-state hazard affects both
  copies. Negative result; experiment **reverted** in the integration worktree (clean at
  `67c5e79`, not merged). Evidence `refresh{1,2,3}-foundry.jsonl`,
  refresh1 colored/refresh2 black PNGs, summary key
  `round67_late_carrier_refresh_experiment`.

## Round 68 — descriptor/state-leak inspection after the negative late-copy test

- Java `Dx12ShaderPackRenderer.pushDescriptors` (lines1296–1380) has no descriptor cache: its
  scratch arrays are filled per call and handed synchronously to `Dx12Native.dx12PushDescriptors`;
  `invalidate()` only releases pipelines/views/intermediates. Native `state.rs` lines7665–7745
  rebuilds the typed binding list for every call and forwards to `context.push_descriptors`.
  So there is no obvious stale Java descriptor scratch that could explain banners only.
- Native `gpu` copy (`cmd.rs` lines2338–2399) emits `transition_texture(source,CopySource)` and
  `transition_texture(destination,CopyDest)` around `CopyTextureRegion`, then returns both to
  Common; a missing barrier is therefore not obvious at this call site either. A state-tracker
  mismatch or draw/pipeline-state leak left by the driver's full-screen passes remains possible
  but is not proven.
- What the round67 negative test does narrow: a late `color→colorCopy` copy before
  `tryPathTrace` still leaves banners black 2/3 runs, so either (a) the live world-colour target
  already has black/dark banner draws while the driver is active, or (b) both copy attempts hit
  the same unresolved resource-state hazard. Next diagnostic: read back/dump the live colour
  target (or compare its banner region) immediately before the carrier copy on a black run,
  and/or run with the preview tonemap writing to a separate target so the live carrier is not
  overwritten frame-to-frame. No code change merged; only docs updated this round.

## Round 69 — clean path-trace-OFF hybrid run: banners coloured, but profile is diagnostic only

- Ran merged build + calibrated final zip on fresh Foundry5 with `rt_shadows=1` but
  `rt_path_trace=0, rt_nrc=0, rt_denoise=0, rt_hand_denoise=0, amd_fg=0, rtx_lights=0,
  rtx_sky=0, rtx_reflections=0, rt_lighting=0` (`hybridclean`, overrides read back correctly).
  5/5 captures OK, warnings[]; hero luma136.9, be-pan luma112.7, dark<8 11.21%.
- **Important visual caveat:** the legacy hybrid path under this stripped profile produces
  severe black RT-shadow blobs/black roof regions across the floor/blocks and the vanilla
  hotbar is captured (FG off); this is **diagnostic only, not a shippable quality profile**.
- Diagnostic value: with `rt_shadows=1` (driver/RT scene active) but the **path-trace preview
  path off**, all five banners are visibly **coloured**. Therefore black banners specifically
  require the **path-trace preview route**, not merely `rt_shadows=1`/driver-active state.
  Combined with the round67 negative late-refresh, the defect is narrowed to path-trace
  preview/carrier handling (rather than generic raster or RT-scene activation).
- Evidence archived under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`:
  `hybridclean-foundry.jsonl`, `hybridclean-foundry-bepan-colored-shadowartifacts.png`,
  summary key `round69_clean_hybrid_path_off`.

## Round 70 — reconciling the invariants: preview writes back into the same colour target

- Putting the proven pieces together: hybrid `rt_path_trace=0` (driver active, `rt_shadows=1`)
  gives coloured banners; plain raster (`rt_shadows=0`) gives coloured banners; path-preview
  `rt_path_trace=1` alternates coloured/black. The Java preview with guided modulation OFF
  returns `lerp(sceneLinear, outColor, coverage)` where `outColor=sceneLinear` (carrier), plus
  positive emission, and its history clamp cannot zero a pixel. A late same-list
  `color→colorCopy` refresh before the preview still left banners black in 2/3 runs.
- The remaining explanation consistent with all of those: the preview's **tonemap pass
  overwrites the live world-colour target** (`Dx12PathTracePass.run` Pass2 writes `color`),
  and on a black run it writes a black/missing banner carrier into that target; that frame's
  result (or its persistence into the next frame's raster colour target) stays black at
  banner pixels, even though a fresh hybrid/raster frame without preview would colour them.
  In other words the corruption may be **self-sustaining across frames** once the preview
  writes it, rather than present in the original raster draw of that frame.
- Testable prediction: if preview tonemap writes to a separate colour target (or if the
  carrier/emission/history outputs are read back before Pass2), the live raster target should
  retain coloured banners across repeated runs; alternatively dumping `colorCopy` right after
  line1038 on a black run should show whether it is already black before the preview. This
  needs a debug readback/separate-target instrumentation — no code changed or merged this
  round. Hypothesis is not yet confirmed.

## Round 71 — carrier instrumentation is available; also a parity caveat on what the merged shading visibly changes

- Found existing native diagnostics usable for the next experiment:
  `Dx12Native.dx12DumpTextureToFile(long texHandle, String tag)` writes the full texture as
  `dx12_dump_<tag>.bmp` in the working directory plus an ASCII thumbnail, and
  `dx12ReadbackTexturePixels(texHandle)` returns a 3×3 sample. These can dump `colorCopy`
  immediately after line1038 (and/or the live `color` target before preview writeback) on a
  black-banner run without adding a new native export. Plan: env-gated (`DX12_DUMP_CARRIER…`)
  dumps every N frames into the factory workspace, compare banner regions on black vs
  coloured runs, then remove the diagnostic. Not yet instrumented.
- **Parity caveat for the merged branch:** in the default guided preview,
  `GUIDED_MODULATION` is OFF (comment/default line124–125; the experimental modulated path
  was previously judged to give lagging ghost masks). With modulation off, `COMPOSITE_PS`
  sets `outColor = sceneLinear` (the raster carrier) and `lerp(carrier,carrier,coverage)`
  is a no-op; the only path-trace contribution to final colour is additive primary emission
  (`PT_EMISSION_AVAILABLE`). That means the merged branch's LabPBR shading changes
  (roughness porosity, SSS wrap, height-weighted AO) feed path-trace signals that are **not
  visibly applied to the default guided-off final carrier** — only the emission term alters
  the shipped look. This is a real parity gap: even after banner stability, visible material
  improvement needs a validated guided-modulation/full-primary route, not just more material
  decoding. No default/flag changed.

## Round 72 — opt-in guided modulation ON: banners still dark, plus ghost artifacts (negative)

- Tested `DX12_PT_GUIDED_MODULATION=1` with merged build + calibrated final zip on
  fresh-reset Foundry5 (`guidedon`). Log confirms the opt-in ran:
  `guided modulation opt-in: path signals=raw (path-trace RR bypassed; ...)`.
- 5/5 captures OK, warnings[]. Hero luma139.0 p99 219.5 all≥245 0%, `dark<8` 0.0%;
  be-pan luma124.4 p99 220.2 `dark<8` **0.0%** — **but the be-pan image still shows banners
  BLACK**. The guided ambient fill lifts near-zero cloth above the dark<8 threshold, so
  `dark<8` is no longer a reliable banner indicator under guided modulation; visual
  inspection is required. Lamp flyover also shows pink flame/smoke ghost artifacts near the
  top of the frame.
- Negative result: guided-on does not fix the dark banners and adds ghosting; env reverted,
  no code/default changed. Evidence `guidedon-foundry.jsonl`,
  `guidedon-foundry-bepan-dark.png`, summary key `round72_guided_modulation_on`.

## Round 73 — dump/readback APIs turned out to be intentional native stubs; no carrier evidence obtained

- Round71 identified `dx12DumpTextureToFile` / `dx12ReadbackTexturePixels` as usable
  instrumentation; that was wrong. Implemented the env-gated dump attempt in the
  integration worktree (after `color→colorCopy`, if `DX12_DUMP_CARRIER_EVERY` divides
  `frameIndex`, call `dx12DumpTextureToFile` on live `color` and `colorCopy`). Java worker
  pbr11 build succeeded, experimental jar `175c73e178d867b5…`.
- Ran merged build + calibrated final zip on fresh Foundry5 (`carrierdump`): 5/5 captures OK,
  warnings[], hero140.5, be-pan luma122.5 dark<8 .54% (banners coloured this run). **No
  `dx12_dump_carrier_*.bmp` files were produced anywhere in the workspace/user profile.**
- Root cause: `renderer/crates/native/src/exports/w3.rs` lines96–107 —
  `dx12DumpTextureToFile` is an **INTENTIONAL STUB** returning `Ok(())` without writing
  anything; `dx12ReadbackTexturePixels` lines122–129 is also a stub. So the round71
  instrumentation plan is invalid as-is. A real diagnostic needs a native texture
  readback/dump export implemented (or another working readback path).
- Experiment reverted; integration worktree clean at `67c5e79`, not merged. Evidence:
  `carrierdump-foundry.jsonl` (colored run), summary key `round73_carrier_dump_attempt`.

## Round 75 — additive primary emission disabled gave three consecutive coloured runs (new lead; not shippable)

- Tested merged build + calibrated final zip on fresh-reset Foundry5 with `DX12_PT_PRIMARY_EMISSION_SCALE=0` (path preview additive primary-emission term disabled), three times (`noemit`, `noemit2`, `noemit3`).
- All three: 5/5 captures OK/warnings[]; hero luma140.2/140.2/140.3; be-pan luma122.3/122.4/122.6, dark<8 **.540%/.542%/.541%**, banners visibly **COLOURED** each run (noemit2 PNG archived). This is the first config giving 3/3 coloured fresh-reset runs since the banner work began; default emission-on alternated coloured/black.
- Interpretation still cautious: could be a direct fault in the additive emission path on banner pixels (e.g. NaN/uninitialized PrimaryEmission data turning output black after tonemap), or the reduced workload/Timing avoids a race. Three coloured runs are encouraging but not a root-cause proof. Setting the scale to0 also removes the only visible default guided-off contribution from the path tracer (additive emission), so **it is not a shippable fix and no env workaround is being shipped**. Next: inspect PrimaryEmission NaN/alpha handling/tonemap for uncovered vs covered banner pixels, and repeat with small nonzero emission scales to see whether black returns as a function of emission work.
- Evidence: noemit/noemit2/noemit3-foundry.jsonl, noemit2-founded-bepan-colored.png (see folder for exact name), summary key round75_primary_emission_scale_zero.
- Round-75 live hand-back: canonical restored from preserved copy, pack removed, options restored/config aligned prelaunch, world reset hashOK. PID11996 owned48 launch52.0fps masks1.0/1.0 capture yes FG1286/2295 uplift1.78 prepareOk1286/1286 guard released HUD failures0 canonical jar/DLL world hashOK.

## Round 76 — code inspection narrows the emission-off lead toward workload/timing rather than direct NaN

- `guidedEmissionAdd(scale)` (Dx12PathTracePass.java lines1560–1566) for scale≠1 emits `outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p,0)).rgb) * scale);`. At scale 0 the shader still loads PrimaryEmission and multiplies it by 0. With any NaN texel, 0×NaN stays NaN and `max(NaN,0)`/Aces would not rescue it; yet the three scale-zero runs were coloured. With finite non-negative emission, adding AcesFitted(emission) can only brighten, never turn a coloured pixel pure black. The path shader writes zero emission on sky/uncovered (rt_path_trace.hlsl line2301) and clamps primary emission on covered hits (line2645/clamp).
- Therefore the round75 3/3 coloured runs are more consistent with a **workload/timing change** than with NaN in PrimaryEmission as the direct cause; or with a driver/shader-compile state difference from the scale-zero variant. Not settled. The emission path loads/evaluates per pixel even at scale0 except scale1 exact text; the scale-zero source differs only by `* 0.000000`, so compile optimization may eliminate the load/add entirely and change GPU timing.
- Next experiments: small non-zero scales (e.g. 1e-6/0.001) to see if workload/optimization change tracks banner colour; lower other per-frame work (samples/denoise) at emission-on to test whether reducing timing load alone colours banners; if timing is confirmed, instrumentation should capture the race window rather than chase emission math. No code/default changed.

## Round 77 — tiny non-zero emission scale reproduces black banners; strengthens workload/timing hypothesis

- Ran merged build + calibrated final zip on fresh Foundry5 with `DX12_PT_PRIMARY_EMISSION_SCALE=0.000001` (`emittiny`). Log confirms `primary emission scale=1.0E-6 env=DX12_PT_PRIMARY_EMISSION_SCALE`.
- 5/5 captures OK warnings[]; hero luma140.3 dark .001%, be-pan luma121.7 dark<8 **1.436%** — banners visibly **BLACK** (PNG archived). Compare scale exactly 0: three runs coloured dark .54%; tiny positive scale1e-6 reproduces black.
- A 1e-6 emission contribution is visually negligible and finite/positive, so emission arithmetic cannot be causing the black cloth; NaN would also persist at1e-6 and would not have been fixed at exact0 (the shader still evaluates `NonNeg(load)*0`). The key difference is likely compiler constant-folding: at exact0 the load/add is eliminated, changing GPU workload/timing; at1e-6 it is retained. This strongly supports a workload/timing race (or shader-variant state difference) rather than an emission-data bug. Not yet a root-cause fix.
- Evidence: emittiny-foundry.jsonl, emittiny-foundry-bepan-black.png, summary key round77_emission_scale_1e-6.
- Round-77 live hand-back: canonical restored from preserved copy, pack removed, options/config aligned prelaunch, world reset hashOK. PID12952 owned48 launch53.2fps masks1.0/1.0 capture yes FG1115/1954 uplift1.75 prepareOk1115/1115 guard released HUD failures0 canonical jar/DLL world hashOK.

## Round 78 — working conclusion: intermittent banner black is a timing-sensitive path-preview defect, not pack math

- Evidence chain now: same merged build/calibrated pack alternates coloured/black; all proxies off still black; late colorCopy refresh 1 coloured/2 black; emission exact0 3/3 coloured; emission1e-6 black (visually negligible finite positive term cannot zero cloth); plain raster and clean hybrid path-off coloured (legacy profile diagnostic only); guided-on still dark plus ghosts. No tested material/emission arithmetic explains pure-zero cloth; the strongest remaining explanation is a timing-sensitive resource/state hazard in the path-preview carrier/writeback route (or its shader workload variant), not the LabPBR pack content.
- Practical next step if work resumes: add a bounded synchronization experiment around the path preview/carrier copy in the integration worktree (serialize GPU work or fence between raster world colour completion and the preview's colorCopy), compare repeated fresh-reset Foundry runs at emission-on default. Only if that stabilises banners should the merged branch proceed to full showcase. No simple Java GPU-idle API is exposed (`Dx12Native` only shows fence/async wait exports), so this likely needs a small native diagnostic/fence helper rather than another env flag. No code/default changed this round.

## Round 85 — swarm resumed: native wait helper + finite guard + ring widen tested; negative so far; correction on eval route

- Correction: evalctl runs invoked scripts/bench.ps1 with cwd main, so earlier "merged build" evalctl runs repackaged/deployed canonical main DLL02877688 despite preceding worktree deploy. True integration-worktree tests require direct scripts/bench.ps1 -RepoRoot .agents/worktrees/pbr11-merge -InstanceId DX12-26.4-factory (worktree artifact/JSONL confirms dll5061e7d3). Earlier merged image metrics should be treated as canonical-main+pack unless build.dllSha starts 5061/earlier51ffd.
- Worker native-helper implemented dx12WaitGpuIdle export + env-gated DX12_WAIT_GPU_IDLE_BEFORE_CARRIER before colorCopy (integration/pbr11-merge dca4b01, Rust build/tests/ABI OK; DLL5061e7d3 3,885,568B). Direct worktree idle-wait Foundry run: 5/5 warnings[], be-pan luma120.3 dark<8 .407% coloured; log confirms GPU idle before carrier copy ok count1/300/600/900 elapsed_ms0. Subsequent repeats not yet shown stable.
- Worker preview-audit: default guided-off preview outColor=carrier+emission; Inf emission gives NonNeg->0 collapse => black; 1e-6 can turn Inf*1e-6=Inf black while exact0 Inf*0=NaN sanitized0 => colored, so non-finite emission/copy still plausible; CONST_RING=3 unsynchronized hazards; NRC/history exonerated.
- Worker guard-ring-fix added non-finite fallback in guided/full-primary composites and widened CONST_RING=16 (85e6753, Java220 tests pass). Direct worktree tests (dll5061e7d3, jar3fcd335c): guard1 be-pan dark1.257% BLACK, guard2 dark.38% coloured, guard3 dark1.24% BLACK; with wait env guard+ring waitfix1 dark.407% coloured, waitfix2 dark1.26% BLACK. No fix yet; finite guard/ring change did not stabilize. Artifacts worktree bench copied to evidence r85-*.
- Restore: canonical jar58698790/DLL02877688 bytes, options, configs, factory world reset restored; launch_playable final relaunch exit2 because untracked Prism PID2920 for DX12-26.4-factory remained (owned0, no javaw child). Per hard rule did not kill unowned Prism. Live relaunch needs factory/client cleanup when Prism exits or user closes it.

## Round 86 (post-relaunch) — live canonical client restored
- Stale untracked Prism PID2920 exited on its own; first relaunch attempt stalled with no client process and was cleaned by stopping only our own launch/bench processes. Second launch_playable.py exited0.
- Verified live: PID26448 owned48 in-world live-forest all-on canonical jar58698790/DLL02877688 world hashOK, effective rt_shadows=1; launch row 50.1fps masks1.0/1.0 capture yes. Steady FG t~31.4s rendered1134/presented1996 uplift1.76 prepareOk1134/1134 guard released HUD failures0. Factory options renderClouds true/cloudRange128 no cloudStatus; resourcePacks only built-in ["vanilla"] (no test PBR pack). No code/default change; goal active.

## Round 87 — separate pass-owned display targets implemented and tested 8 fresh runs: 6 coloured / 2 black, not a fix yet

- Worker preview-audit implemented P4 commit7ef0391 on integration/pbr11-merge: path preview Pass2 tonemap and NRC correction render to pass-owned display textures of caller format, then copy to live color; new source tests; Java 222 tests 0 failures. Deployed true worktree build DLL5061e7d3 jar51a63d5a with calibrated final pack, direct bench -RepoRoot worktree -InstanceId factory (1280x720 capture route), default emission on, fresh world reset each run: septarget1-8 be-pan dark<8 .420,.410,.415,.408,1.237,1.225,.413,.406%; luma120.40,120.28,120.44,120.18,119.62,119.81,120.15,120.25; all warnings[]. Six coloured, runs5/6 black. Visual inspect septarget4 colored, septarget5 black; PNGs archived r87-septarget*.jsonl r87-septarget4-colored.png r87-septarget5-black.png.
- Conclusion: separate targets plus finite guard/ring/native idle helper reduce apparent black frequency but do NOT eliminate; no promotion/merge. Need true readback evidence of emission/carrier before finalizing.
- Restore: canonical jar58698790/DLL02877688 copied both instances, factory options/model/backup/config/world reset restored. launch_playable exit2 again refused due untracked Prism PID20520 for DX12-26.4-factory (owned0 no javaw); not killed per rule. Needs stale Prism exit/close then relaunch.

## Round 84 — real native texture dump/readback implemented by worker (commit4cfbb6e); GPU validation pending

- Worker readback-real replaced both intentional stubs (dx12DumpTextureToFile/dx12ReadbackTexturePixels) with real native implementation in integration worktree: new renderer/crates/native/src/texture_dump.rs. Supports RGBA8_UNORM/BGRA8/RGBA16F; bounded 5s idle, one-shot raw copy COMMON->COPY_SOURCE->COMMON into 256-byte-row-pitch READBACK staging, fence signal+5s wait, maps/writes BMP under DX12_WORKSPACE. RGBA16F downcast x/(1+x)+sRGB with NaN=magenta, Inf=cyan. dx12ReadbackTexturePixels returns real 3x3 int[36] or null.
- Java env gate DX12_DUMP_PREVIEW_FRAMES=N (positive integer, every completed preview frame frameIndex%N==0; cap8 sets/pass): at start of next pass run dumps previous completed frame emissionTexture u10 as dx12_dump_pt_emission_fNNNNNN.bmp, colorCopy carrier as dx12_dump_pt_colorcopy_fNNNNNN.bmp, pass-owned display as dx12_dump_pt_display_fNNNNNN.bmp. Unset behavior unchanged. Artifacts worktree DLL7D483348539F67B0 (3,916,288B) jarA8214B5E (1,438,071B) plus ourDLL jar51A63D5A. Build rust exit0, java exit0 tests pass, native package tests94 passed/0 failed/22ignored, ABI check/regen/verify-dll all exit0 expected211 actual211 missing0 extra0. No GPU/client run performed by worker; GPU validation still pending.
- Canonical files/options/config/world restored (jar58698790/DLL02877688); live relaunch remains blocked by untracked Prism PID20520 (owned0, no javaw) from our earlier worktree bench runs; not killed per safety rule. Next: when Prism is gone (or user closes it) deploy worktree readback build to factory, run calibrated final pack default emission with DX12_DUMP_PREVIEW_FRAMES set, inspect emission BMP for magenta/cyan (NaN/Inf) vs carrier/display black; then choose targeted fix. Goal active.

## Round 86 — real readback exercised on live worktree build; first evidence: no NaN/Inf emission sentinels; sparse dumps finite, frame-local readback perturbs timing

- Built worktree DLL7D483348 + jar c1731103/00a1eac9 with calibrated final pack, direct factory bench. Real BMP dumps produced (verified actual files, unlike prior stubs). Runs dump1-dump8: be-pan black in dump1,2,3,4,5,8 (dark~1.23-1.27%) and coloured in dump6,7 (.407/.417%). All warnings[].
- Sparse dumps: dump1 f1000 showed coolant scene colorcopy=display identical colored, emission mostly zero + lamp texels max142 finite, zero magenta/cyan sentinel pixels. dump2/dump3/dump4/dump5 frames prove emission values finite (max85-142), no NaN/Inf sentinels in any sampled frame.
- Added diagnostic frame-range env DX12_DUMP_PREVIEW_START/END commit0cabd19 (worktree) to target be-pan window; per-frame dumps stall GPU and shift be-pan to earlier frame indices, so dump8 range878-885 captured hero frames, not final be-pan. In dump8, even frames colorcopy=display colored (e.g. f882 hero), odd frames (879,881,883,885) both colorcopy and display entirely black (~99.97% dark) while emission still finite with lamps max88. Final bench be-pan image for same run shows black banners on colored scene, so odd-frame whole-black dumps are readback/timing perturbation or separate alternating-frame issue; not yet reconciled. No evidence yet that t6 emission contains Inf/NaN; poison hypothesis weakened but readback itself perturbs frame cadence, so need a non-stalling single-shot capture timed by scenario/pose or read specific texels.
- Evidence copied r86-dump*.jsonl + r86-dump1-f1000-colorcopy/emission png + r86-dump8-f882-colorcopy.png. Worktree commits 4cfbb6e(readback),0cabd19(range gate); not merged.
- **Live restored:** orphan Prism PID9676 was closed gracefully via CloseMainWindow (our test-spawned console, no javaw), launch_playable exit0. Verified live PID11916 owned48 canonical jar58698790/DLL02877688 world hashOK effective rt_shadows1, launch row58.7fps masks1.0/1.0 capture yes; resourcePacks[] clouds true/128 no cloudStatus. Main docs/evidence only; goal active.

## Round 87 — single targeted dump (dump9) colored run; readback cadence sensitivity confirmed; live restored
- dump9 env DX12_DUMP_PREVIEW_FRAMES=1 START=END=880 produced exactly one dump f880; run colored be-pan dark.414 warnings[]; f880 copy mean[141.7,140.0,145.3] is hero static frame, i.e. single readback still shifts be-pan frame index slightly vs sparse dump5. No black-banner single-shot emission/carrier evidence yet. Artifact r86-dump9.jsonl; worktree range gate0cabd19. Full-frame readback stalls are perturbing timing; next use texel-region readback or scenario-triggered single shot rather than per-frame full BMPs.
- Live restored after gracefully closing our orphan Prism PID6560: PID11100 owned48 canonical jar58698790/DLL02877688 world hashOK effective rt_shadows1; launch54.0fps masks1.0/1.0 capture yes; FG t~31.9s rendered1132/presented1987 uplift1.76 prepareOk1132/1132 guard released failures0. Options/resourcePacks[] restored. Main docs/evidence only; goal active.

## Round 92 — delivered validated pack; tested guided modulation ON with it on canonical main (promising visible shading, but clipping/fps cost)

- Delivered `deliverables/RedstonePBR-1.1.0/`: validated calibrated noenv-v3 pack zip8,173,910B sha256c1d16df8..., README, five matched before/after hero panels; main commit9430b33. Timeline ship-pr110-pack done.
- First carrier-look experiment: canonical main DLL02877688 + validated pr110 pack, env DX12_PT_GUIDED_MODULATION=1, fresh Atrium5+Foundry5 via evalctl (repackages canonical main). Both jobs passed; **10/10 captures OK, warnings[]**; be-pan banners colored, no pink lamp ghosts in these images. Guided modulation visibly changes carrier: MAE vs guided-off pr110final captures 6.8-12.4 on Atrium and most Foundry, 30.6 on moving lamp flyover. But Atrium-pan p99 254.0 and fully-saturated pixels 2.589% (vs guided-off p99 233.4 sat .004%) -> white clipping/hotspots on bright surfaces. Foundry metrics clean (hero luma138.8 p99220.5 sat0; be-pan125.2 dark0). FPS lower on guided-on (e.g. Atrium hero35.6 vs44.0, Foundry hero50.5 vs70.6) because raw signals bypass RR; not a free win.
- Tried DX12_PT_GUIDED_CARRIER_EXPOSURE=0.85 to tame clamps: Atrium hero luma115.8 p99254.4 sat2.343%, pan sat1.26%; overall darker and still clipping; not a fix. Guided-on default not changed; experiment env only.
- Conclusion: guided modulation on the clean validated pack is a viable direction for visible material shading (clean warnings/banners), but needs clamping/tonemap/exposure rework to stop bright-pixel clipping and a performance decision (RR-bypassed guided-on costs fps). Next worker slice: add a bounded highlight-safe guided modulation variant (e.g. compress diffuseGain above threshold, cap ambient add, avoid lifting already-bright pixels) in isolated worktree and A/B on Atrium hero/pan + Foundry; do not ship current guided-on as-is.
- Evidence copied under docs/evidence/pr110-pack-test-20261222/guidedpr110-*.jsonl, guidedpr085-atrium.jsonl, guidedpr110-foundry-bepan-colored.png, guidedpr110-atrium-pan-clipped.png.

## Round 93 — highlight-safe guided modulation variant implemented by worker and A/B tested on validated pack (clean, clipping fixed, modest visible change, still opt-in)

- New worktree .agents/worktrees/carrier-safe branch feat/guided-highlight-safe commit e0e88cb (based on main5dd2876, only Java changes): env DX12_PT_GUIDED_SAFE=1 (requires GUIDED_MODULATION=1) adds max-channel carrier protection smoothstep0.45..0.85 blending guided result back to unmodulated sceneLinear, lowers diffuseGain clamp upper1.55->1.25; emission added after unchanged; default gate off source identity proven by fresh-JVM tests. Java tests203 pass0fail33suites including5 new; worktree jar sha FFA58110 / deployed packaged jar814cbd74 with canonical DLL02877688.
- True carrier-safe worktree + canonical DLL + validated pr110 pack tests (1280x720 direct route): safe Atrium5 and Foundry5 all warnings[], sat>=245 all0 except pan.003%/ember.021% (vs unsafe guided pan2.589%), p99 Atrium hero234.1/pan232.0/glass191.9/ember234.6, Foundry p99<=210, dark<8 all0. Clipping fixed; banners colored; images look clean with slightly calmer highlights. Same-route guided-off Atrium control MAE safe vs off: hero5.14, reflection5.65, pan8.26, glass6.32, ember7.57; luma mostly within~0.5 except reflection +3.08. FPS off/on same route hero95.9->87.7, reflection64.2->39.7, pan75.0->66.6, glass79.0->78.3, ember87.7->81.4; typical ~8-11% cost (reflection outlier), so not free and not defaulted.
- Candidate is a conservative opt-in look (visible shading with protected highlights), branch isolated not merged; next: Foundry same-route control retry, broader full29/performance validation and decide whether modest look gain justifies cost/default change. Evidence docs/evidence/guided-safe-20261223/.
- Live restored canonical no-pack after graceful close orphan Prism7964: PID3604 owned48 canonical jar58698790/DLL02877688 world hashOK effective rt_shadows1 launch52.7fps masks1.0/1.0 capture yes FG1147/2009 uplift1.75 prepareOk1147/1147 guard released HUD failures0. Main docs/evidence only; goal active.

## Round 94 — Foundry same-route guided-off control completed; safe guided-on comparison
- off_foundry2 (carrier-safe worktree+validated pack, no guided env) 5/5 warnings[]: hero138.24 p99205.9, lamp110.13, be-pan119.55 dark1.241% BLACK banners, coolant141.8, night81.94. Prior safe guided-on Foundry: all warnings[], be-pan122.42 dark0 colored banners. Single samples: safe guided run colored while off control hit intermittent black; not proof of fix, timing-sensitive defect persists in off arm.
- Same-route safe-on vs off Foundry MAE: hero6.04, lamp33.16, be-pan10.90, coolant7.12, night11.88. FPS off/on: hero116.8/116.2, lamp63.8/65.1, be-pan85.5/82.9, coolant82.9/92.2, night110.0/98.3 -> Foundry cost ~nil on average, Atrium earlier 39.7-11% lower. Safe guided candidate remains opt-in, clean-clipping, modest look gain; still needs broader repeated A/B (including banner stability) before default.
- Live restored canonical no-pack after closing test-spawned orphan Prism: PID22736 owned48, launch52.5fps masks1.0/1.0 capture yes, effective rt_shadows1/all-on, world hashOK. Evidence matrix-off_foundry2.jsonl archived. Main docs/evidence only; goal active.

## Round 95 — highlight-safe guided candidate run across all 29 showcase shots (worker safe-full): capture/warnings clean, but NOT visually clean — opt-in only

- Worker safe-full ran remaining Forge/Horde/Cavern/Vista scenes with carrier-safe worktree + validated pr110 pack under DX12_PT_GUIDED_MODULATION=1 + DX12_PT_GUIDED_SAFE=1 (DLL02877688, deployed mod jar689943d5). All 19 new shots plus prior safe Atrium5/Foundry5 = **29/29 captures ok, fgEnabled=true, warnings[]**, masks raw1.000 all, resolved1.000 except Vista .9850. Mechanism log confirms guided highlight-safe active (smoothstep0.45..0.85 gainMax1.25).
- Clipping control: p99 Forge148-170 sat~0; Horde192-206 sat<=.078%; Cavern156-182 sat0; Vista187-208 sat0; Atrium p99<=235.2 sat<=.021%; Foundry p99<=210 sat0. No white clipping in inspected images.
- **Correction to round94 visual claim:** worker visual inspection finds `safe_foundry1-foundry-be-pan` STILL shows BLACK banners (dark<8 metric reads0 because guided ambient lifts black cloth, so metric cannot judge banners). Earlier claim that safe guided-on Foundry run had coloured banners was wrong; same metric pitfall as round72. Intermittent banner defect affects guided-safe too; not a fix.
- Residual visual risks: Vista wing-waterfall appears much hazier and lacks distant terrain vs older canonical pr110final capture; pillar inset panels render black rather than teal; faint pale sky/pillar patches similar to older pr110final capture. Attribution unresolved (guidance/LOD/pack/timing). Forge/Horde/Cavern/Atrium images otherwise clean, no obvious ghosting.
- Conclusion: highlight-safe guided variant clean on capture/warnings/clipping but not visually clean (banners/Vista), and mixed fps cost. Keep as isolated opt-in experiment only; do not merge/default/promote. Evidence copied to docs/evidence/guided-safe-20261223 incl 19 new safe PNGs/JSONLs + guided-safe-showcase-summary.json.
- Live restored by worker: canonical jar58698790/DLL02877688 both instances, options resourcePacks[], no test pack, world template hashOK, configs all-on aligned after launch; javaw PID17320 owned48, live row capture.ok=true warnings[] masks751=1.0/1.0 fps44.2. Main docs/evidence only; goal active.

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
