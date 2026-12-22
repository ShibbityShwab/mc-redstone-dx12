# RTX parity campaign — round 1 closeout (2026-12-21 evening)

Status: **paused at a verified checkpoint, goal remains active/open**. This campaign advanced
the visual/performance/evaluation loop with measured findings and new opt-in infrastructure,
but it did **not** reach RTX Remix parity. Defaults and ABI pins are unchanged.

## Integrated on main (pushed to origin/main)

| Commit | Change |
|---|---|
| `a758c8b` | Publish `docs/PARITY-GAP-MATRIX-2026-12-21.md`; fix eval suite validation (parallel vs pidScoped), Windows PowerShell `PSModulePath` sanitisation for eval children, factory targeting; initial selftests. |
| `8d78d70` | Keep showcase-quality parallel capture on the supported 640×360 small window; reject high-res parallel path after invalid slot-1 frames. |
| `023f543` | Add deterministic 29-shot showcase regression gate (`eval/showcase_gate.py`, 32 tests, suite job, image-health envelope). |
| `48c00d3` | Integrate Java-only opt-in look-dev knobs: `DX12_PT_PRIMARY_EMISSION_SCALE` (default 1.0), full-primary history validation tag + clamp/weight/mismatch-weight envs (defaults unchanged). 187 Java tests / 31 suites pass. |
| `e227d86` | Add NRC deadband long-warmup A/B protocol, offline analyzer and dry-run-safe driver (38 tests). Defaults remain exact-zero; `-Execute` not run. |
| `440619c` | Reframe Foundry hero via deterministic generator + framing gate; runtime v2 verified. |
| `cf1b3b0` | Record five-arm geometry-settled Atrium A/B evidence; pin showcase-performance/nightly suites to factory instance. |
| `4b81be4` | Record two-client quality-pass capture defect, Foundry v2 runtime evidence, update parity matrix/benchmark notes/exposure root-cause addendum. |

## Measured results

- **Candid parity gap matrix:** default all-on image is still a raster carrier (path-trace
  passthrough, guided modulation off); full-primary is experimental; proxies, LabPBR absence
  and RR ghost remain. See `docs/PARITY-GAP-MATRIX-2026-12-21.md`.
- **Atrium root cause:** path-trace passthrough of the raw bright raster carrier, not additive
  primary emission (scale 0 luma 140.06 vs 140.11), not NRC (140.02), not rtx_lights (140.08).
  `rt_path_trace=0` enters the darker legacy hybrid chain (luma 114.16, MAE 27.53).
  **No-NRC arm:** GPU frame mean 16.51→9.68 ms, fps 59.68→75.35, global luma unchanged on
  this hero — a large candidate performance win, but not promoted to default without
  multi-scene/long-run validation. Evidence `docs/ATRIUM-EXPOSURE-AB-20261221.md`.
- **Foundry hero v2:** 68.18 fps, luma 139.6, p99 220.5, warnings empty, captureDelta zero;
  570/570 lamp top centres unobstructed in offline projection, real image shows the full
  matrix. Original v1 baseline/evidence preserved.
- **Two-client quality pass:** 6/6 jobs exit 0, 58 PNGs, all warnings empty, masks clean;
  however 2/58 slot-2 PNGs are visibly invalid (blurred cyan/grey) and FG-off probe showed
  texture mismatch. Marked diagnostic only; serial matrix remains trusted.
- **Full-primary history knobs:** implemented and DXC-validated offline; runtime validation
  pending. Defaults byte-for-byte unchanged; tests pin default source.
- **NRC protocol:** analyzer/driver ready; long warmup 4000 frames requires a future exclusive
  GPU window and flicker burst; no runtime claim.

## Gates on the final code tree

- Java: 31 suites / **187 tests, 0 failures/errors/skipped** (isolated `fp-history` worker
  build/test; main integrated tree).
- Eval: **118 tests OK (1 skipped)**; showcase gate baseline self-check and current 29-shot
  matrix PASS (216 checks, 0 failures).
- Factory unit `RUN-20261221-212934-a26665`: **PASS**, 23 steps, 49.28 s; ABI 210 exports
  (199 frozen + 11 v2), 208 Java natives, 11 additions; no gate failures.
- Factory smoke `RUN-20261221-213030-16da9c`: **PASS**, 158.26 s, 10 checks, no gate
  failures; robust 3-launch FPS median **226.1** (209.4/226.1/226.9, spread 7.8%, +6.2% vs
  baseline 213.0 within 15%); masks raw 0.311 (+1.1%), resolved 0.304 (+0.6%), hand skipped
  intentionally; watcher/save guard/DRED/no-regression checks pass.
- Showcase regression gate on current matrix rows: PASS 29/29, 216 checks, 0 failures.

## Live hand-back

Tracked factory client pid **21404** (owned state, `owned=48`) is running in-world at the
live-forest all-on pose on DLL `8522e537…` + main jar. Launch row: 60.2 fps, masks
raw/resolved **1.0000/1.0000**, capture ok. Factory and user instance
`redstonerender.properties` were realigned to the playable max-quality all-on profile:
`render_scale=100`, `rt_samples=8`, `rt_path_trace=1`, `rt_nrc=1` (`nrc_res_div=1`,
`nrc_gain=100`), `rt_denoise=1`, `rt_hand_denoise=1` at 100%, `amd_fg=1` + guard 32,
`rtx_lights/sky/reflections=1`, `rt_lighting=0`, `hdr=1`, `upscale_mode=0`,
`upscale_sharpness=100`, LOD `1024/quality2`. The harness restores config to shipped on
exit; the file has been re-aligned after this launch.

## Open items (ranked)

1. **Parallel capture concurrency defect** — two-client run produces occasional invalid frames
   with valid metadata. Needs single-client A/A control and per-process D3D12/DRED/validation
   isolation; until fixed use serial matrix captures for acceptance.
2. **Default look/exposure** — Atrium needs a real carrier exposure/look stage or genuine
   path-traced primary radiance; default change is an owner decision.
3. **NRC cost vs quality** — Atrium no-NRC win is large and clean globally; run showcase-wide
   and long-warmup NRC analyzer before considering any default cadence/mode change.
4. **Full-primary runtime** — validate history validity tag/clamp/weight knobs on a moving
   and static pose; then tackle coverage-aware silhouette/denoise, clouds and dynamic meshes.
5. **Geometry/materials** — rigid block-entity branch remains opt-in/unmerged (no ABI pin
   approval); real skinned mobs/items/particles and object textures/cutout absent; production
   LabPBR pack absent (`labpbr_s=0/n=0`).

## Round 2 addendum (same evening, goal round 1 continuation)

- **Carrier look knob (default-off):** `DX12_PT_GUIDED_CARRIER_EXPOSURE` implemented on main at
  `91e7c74` (from `swarm/carrier-look` `4c92a4e`), 32 suites / **195 Java tests** pass. Default
  guided/full-primary source remains byte-for-byte unchanged. Atrium paired A/B:
  control luma 126.22, exposure 0.8 →114.48 with luma ≥220 pixels **11.17%→0.89%**, dark <8
  still 0.01%; exposure 0.65 →104.36. No default changed; owner/all-scene review needed before
  promoting 0.8. Evidence `docs/CARRIER-EXPOSURE-AB-20261221.md`.
- **Six-scene NRC on/off A/B:** 12 serial jobs, all warnings empty/captures OK. NRC costs
  **8.06–10.13 ms** per frame (`nrc_update`) across scenes; GPU frame mean 17.45→9.73 ms and
  mean fps 53.43→83.23 (+55.8%) when NRC off, global luma/p99 within ~0.3 per scene. Streaming
  geometry differences confound exact fps in some scenes; GPU pass removal matches the delta.
  Defaults remain unchanged pending settled-geometry repeat and long-warmup convergence/flicker
  validation. Evidence `docs/NRC-SHOWCASE-AB-20261221.md`.
- Open follow-ups after round 2: parallel capture defect; owner look decision on carrier
  exposure; settled-geometry NRC repeat + long-warmup deadband/slow protocol; full-primary
  runtime; LabPBR normal tangent-frame bug found in branch `dsh-95668fda-c3de` review (5/6
  default cube faces have inverted tangent/bitangent axes; fix not yet applied to main) plus
  installing the production RedstonePBR pack for runtime validation; rigid mesh/owner ABI gate.
- **Round-2 gates/live hand-back (code at `16f70f1`, pushed):** factory unit
  `RUN-20261221-215528-d70962` **PASS** (23 steps); factory smoke
  `RUN-20261221-215616-b98368` **PASS** (10 checks; 3-launch median **209.7 fps** −1.5% vs
  baseline, masks raw 0.303 −1.6%, resolved 0.301 −0.6%, spread 4.5%, no gate failures).
  Tracked client **PID 11156** (owned 48) is live in-world at the live-forest max-quality
  all-on pose on DLL `8522e537…` + main jar; launch row **57.4 fps**, masks **1.0000/1.0000**,
  capture yes; FG rendered 1231 / presented 2186, uplift 1.78×, prepareOk 1231/1231,
  guard released, HUD failures 0. Factory and user configs realigned to playable all-on.

## Round 3 addendum (goal round 2 continuation)

- **LabPBR default-cube tangent-frame fix integrated** at main `3fdc0d3` (from
  `swarm/labpbr-tangent` `7659a60`): replaces the `abs(N)` frame (matched only UP) with
  sign-correct six-face T/B axes (`T x B = -N`, DirectX Y-down) and Gram-Schmidt projection for
  tilted normals. Isolated CPU verification: redstone-rt **227 passed / 1 ignored**, shader
  suite 27+12+8+1 passed, cargo fmt clean; rebuilt release DLL `6f4adbd2…` (3,868,160 B).
- **Production RedstonePBR-1.0.0 pack runtime-tested on main** (extracted from branch
  `dsh-95668fda-c3de`; 8,165,166 B, 14,433 entries). Logs confirm `labpbr_s=1322 labpbr_n=1322`,
  4096×4096, `decodeFail=0`, `pbrSmooth=728 pbrMetal=36 pbrEmissive=27`, 65,426 `_s` emissive
  texels. Full-primary with pack vs empty pack (same geometry): MAE **45.24/255**, 94.8% pixels
  >2, luma 70.44→90.63, warnings empty. Default guided with pack: 55.52 fps, masks 1.0/1.0,
  warnings empty, but **new bright white streaks/chandelier clipping** (p99 254 vs 234, luma
  130.4 vs 126.2 on near-matched control). Pack is consumed but **not promoted as default**;
  emission calibration vs padded-atlas alignment needs isolation. Factory `options.txt` restored
  to `resourcePacks:[]` and pack removed after test. Evidence
  `docs/LABPBR-TANGENT-AND-PACK-RUNTIME-20261221.md`.
- **Pack emission isolation completed:** re-ran pack/default with `DX12_PT_PRIMARY_EMISSION_SCALE=0`
  (mechanism log present). White streaks/all-white clipping vanish: p99 254→234.14, all
  channels≥245 1.343%→0.0%, luma 130.40→126.62, packed-vs-em0 MAE 4.92, warnings empty.
  Root cause is over-strong additive primary emission from the pack's 65,426 `_s.A` emissive
  texels (`albedo*emissive*4`) over the already-lit carrier, not atlas alignment. Needs an
  emission calibration/policy before promoting the pack; factory pack state restored again.
- **Round-3 gates/live hand-back (code `eb43a03`):** factory unit
  `RUN-20261221-220744-9cb4ad` **PASS** (23 steps); factory smoke
  `RUN-20261221-220838-815d88` **PASS** (10 checks; 3-launch median **213.1 fps** +0.1%,
  spread 1.4%, masks raw 0.307 −0.1%, resolved 0.302 −0.1%; final installed DLL
  `02877688…`). Final tracked client **PID 20568** (owned 48) is live in-world at live-forest
  max-quality all-on: launch row **62.0 fps**, capture yes, masks raw **0.9580** / resolved
  **0.9500** (slightly below prior 1.0; no warning, watch at steady state), FG 1324 rendered /
  2363 presented, uplift 1.78×, prepareOk 1324/1324, guard released, HUD failures 0. Factory
  and user configs realigned all-on; `resourcePacks:[]` verified and test pack removed.

## Round 4 addendum (goal round 3 continuation)

- **Full 29-shot paired carrier-exposure review** on current build: control `carrier00-*` vs
  `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8` `carrier08-*`, all-on serial 2560×1440. All 29
  exposure captures/warnings clean (3 control Horde rows had settle-timeout warnings).
  Exposure 0.8 lowered luma in **29/29 shots** (mean 114.79→104.26, ratios 0.893–0.921),
  mean luma≥220 pixels **3.92%→1.15%**, all-channel≥245 **0.0254%→0.0027%**, dark<8 mean
  0.325%→0.327%, worst shot dark<8 1.92% unchanged, mean fps 51.81→52.15 (no perf penalty).
  Paired contact sheets reviewed for all six scenes; result: viable owner-review candidate,
  default stays 1.0. Evidence `docs/CARRIER-EXPOSURE08-SHOWCASE-20261221.md`.
- **Showcase reproducibility blocker found:** current-build control itself differs from the
  committed v1 baseline in scene content on Atrium glass-vault (blue glass roof vs pale
  ceiling), Cavern hero/tunnel and Vista rings (large pale translucent planes), independent
  of exposure and still present with FG off. Geometry counts can match nearly exactly
  (`21/47/45,726 tris` for Cavern shot0) with `warnings=[]`; cause (scene-build/world state,
  streaming or renderer glass/cloud difference) not isolated. Historical v1 PNGs are not
  currently safe as exact-content regression baselines; paired same-build controls were used
  for the exposure decision. FG-off pass also exposed vanilla hotbar/crosshair in
  `hud_native` captures, so not used for look evidence.
- **Round-4 live hand-back (docs commit `9f10540`):** tracked client **PID 12516** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **62.7 fps**,
  masks raw/resolved **1.0000/1.0000**, capture yes; FG 1216 rendered / 2148 presented, uplift
  1.77×, prepareOk 1216/1216, guard released, HUD failures 0; `resourcePacks:[]`, configs
  realigned. Code unchanged since round-3 factory unit/smoke PASS runs; this round added only
  docs/evidence and stop/start GPU runs.

## Round 5 addendum (goal round 4 continuation)

- **Showcase reproducibility root cause isolated: vanilla clouds.** Current-build control's
  pale overlays/white roof on Atrium glass-vault, Cavern and Vista were caused by
  `renderClouds:"true"` (cloud layer intersecting y=180–215 sky-build arenas). Controlled
  options tests: `cloudRange:64` alone no effect; `renderClouds:"fast"` worsens Atrium; with
  `renderClouds:"false"` Cavern luma/p99 match baseline exactly (97.4/96.5, p99
  207.4/220.3) and Vista all four shots match baseline within 0.1–0.2 luma/identical p99;
  Atrium glass-vault restores blue glass roof visually. Residual Atrium shots 0/2/4
  brightness variance remains (~7–19 luma vs v1).
- **Harness fix integrated in `scripts/bench.ps1`:** every benchmark capture saves/pins
  `renderClouds:"false", cloudRange:64` and restores the user's values at exit. Verified
  `cloudpin-atrium` without manual option edit matched manual clouds-off luma
  `[122.5,117.8,113.6,107.1,136.3]`; options restored to true/128 after run. Details
  `docs/SHOWCASE-REPRO-ROOTCAUSE-20261221.md`.
- **Cloud-pin final gates/live hand-back (code `bf2d0d3`):** `-NoCloudPin` added so playable
  launches keep user cloud settings while benchmark captures still pin clouds off. Factory
  unit `RUN-20261221-225953-9a269e` **PASS** (23 steps); smoke
  `RUN-20261221-230042-cea755` **PASS** (10 checks; 3-launch median **202.3 fps** −5.0% vs
  baseline, spread 6.9%, masks raw **0.314** +2.0%, resolved **0.306** +1.1%, no gate
  failures; cloud options restored true/128). Tracked live client **PID 19528** (owned 48)
  in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **61.2 fps**,
  masks **1.0000/1.0000**, capture yes; FG 1244 rendered / 2200 presented, uplift 1.77×,
  prepareOk 1244/1244, guard released, HUD failures 0; clouds retained true/128,
  `resourcePacks:[]`, configs aligned.

## Round 6 addendum (goal round 5 continuation)

- **Full 29-shot cloud-pinned showcase pass completed** (`pinned-20261221-*`, six serial
  matrix jobs, 2560×1440, current build): **29/29 capture OK, 29/29 warnings empty**. Luma/p99
  match v1 baseline closely on Forge (all 5), Horde (all 5), Cavern (all 5), Vista (all 4);
  Foundry non-hero shots match within 1.0 luma (hero differs intentionally, v2 framing).
  Atrium shot1 matches (117.5 vs 117.8); shots0/2/3/4 remain systematically darker than the
  v1 PNGs.
- **Atrium fresh-launch repeat under pinned harness:** static shots luma identical within 0.6
  (hero 122.6→122.6, reflection 117.4→117.4, glass vault 107.1→107.1), MAE 0.57–1.90 on
  static shots (hero geometry counts identical); moving pan/ember MAE 5.65/1.90 from pose
  timing/streaming. Conclusion: cloud pin removed option-dependent run-to-run spikes; static
  captures are deterministic, moving shots are not pixel-exact. Atrium v1 mismatch is a stale
  v1 reference/content-state difference, not per-run cloud drift. Evidence
  `docs/SHOWCASE-PINNED-PASS-20261221.md` + `docs/evidence/showcase-pinned-20261221/`.
- **Round-6 live hand-back (docs commit `942a4fe`):** tracked client **PID 26068** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **65.8 fps**,
  masks raw/resolved **1.0000/1.0000**, capture yes; FG 1287 rendered / 2299 presented,
  uplift 1.79×, prepareOk 1287/1287, guard released, HUD failures 0; clouds retained
  true/128 via `-NoCloudPin`, `resourcePacks:[]`, configs aligned. Code unchanged since
  round-5 factory unit/smoke PASS runs; round 6 added showcase evidence/docs only.

## Round 7 addendum (goal round 6 continuation)

- **Clean cloud-pinned carrier-exposure paired review (29 shots):** control `pinned-20261221-*`
  vs `pinned08-20261221-*` (env `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8`), same suite/build,
  both arms **29/29 capture OK, 29/29 warnings empty**. Luma mean 109.69→99.32 (−9.45%),
  reduced in **29/29** shots (ratios 0.888–0.933). Mean luma≥220 **2.627%→0.774%** (−70.5%),
  all-channel≥245 **0.0111%→0.0033%** (−70%), dark<8 mean 0.423→0.417% (worst 1.848%, no
  shadow crush); one-pass fps 52.85→50.92 (noise, no performance claim). Paired sheets reviewed
  for Atrium/Cavern/Vista (clean, richer, textures/glass preserved) and prior Forge/Horde/
  Foundry pattern; evidence `docs/CARRIER-EXPOSURE08-PINNED-20261221.md`. 0.8 recommended
  candidate; shipped default remains 1.0 pending owner approval. Earlier clouds-on review is
  marked superseded for visual acceptance.
- **Round-7 live hand-back (docs commit `3da78d5`):** tracked client **PID 9092** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **60.3 fps**,
  masks raw/resolved **1.0000/1.0000**, capture yes; FG 1134 rendered / 2000 presented,
  uplift 1.76×, prepareOk 1134/1134, guard released, HUD failures 0; clouds retained
  true/128, `resourcePacks:[]`, configs aligned. Code unchanged since round-5 factory
  unit/smoke PASS runs; round 7 added exposure evidence/docs and GPU runs only.

## Round 8 addendum (goal round 7 continuation)

- **NRC deadband long-warm-up r8 executed live** (`scripts/nrc-deadband-ab.ps1 -Execute
  -RunId r8`, arms A→B→C serial, 4000-frame warm-up + ~900 sampled frames, 2560×1440 forest
  all-on FG-off, stable settle). **Verdict FAIL** (6 pass, 13 fail, 1 inconclusive); no
  defaults changed. Mechanism C passed (cadence16/maxGate0.02, gate crossing frame660);
  raw `nrc_update` mean reduction only 5.84% (p50 −2.0%), GPU p50 −1.47%; B exact-zero had
  closed-gate `targets=full-grid` mismatch; training A/B late-tail rise 4.20×/2.88× and C
  non-finite train metric; timing evidence invalid from forest scene streaming warnings and
  fps-window timeout (raw fpsRendered 79.6/94.8/97.4 not accepted); jarSha differs per arm
  because deploy repacks the jar every launch (same DLL/jarName); no flicker burst supplied.
  Evidence `docs/NRC-DEADBAND-LONG-RUN-20261221.md` + `docs/evidence/nrc-deadband-long-r8-20261221/`.
- **Eval fixes integrated with tests:** analyzer/driver now pass manifest positionally;
  startup `frame N:` notices and pre-resize 1715×964 frames are excluded from mechanism
  evidence/conflict checks (new regression test); unknown `hdr` key removed from deadband
  scenario profile. `eval/tests/test_nrc_deadband.py` **39 tests PASS**; full eval suite
  **119 tests, 1 skipped, PASS**. These made r8 reportable but did not change its verdict.
- **Round-8 gates/live hand-back (code commit `c81d0ab`):** factory unit
  `RUN-20261221-233623-6345b2` **PASS** (23 steps). No Java/Rust/default change; round-5
  smoke remains the latest smoke gate (bench.ps1 unchanged). Tracked live client **PID 21256**
  (owned 48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row
  **60.7 fps**, masks **1.0000/1.0000**, capture yes; FG 1206 rendered / 2135 presented,
  uplift 1.77×, prepareOk 1206/1206, guard released, HUD failures 0; clouds retained
  true/128, `resourcePacks:[]`, configs aligned; driver-restored timeout/config verified.

## Round 9 addendum (goal round 8 continuation)

- **Deterministic deploy repack fixed** (`scripts/deploy-dx12-26.4.ps1`): created zip entries
  use a fixed timestamp and both FidelityFX manifests use the DLL's `LastWriteTimeUtc`
  provenance stamp instead of wall clock. Two consecutive `-SkipBuild -NoLaunch` deploys now
  produce **byte-identical** jars: 3,033,083 bytes, 179 entries, SHA-256 `1102bc5e…` both;
  staged/installed manifest hash `6be8cb05…` both. This removes the per-launch `jarSha256`
  drift that failed r8 `comparability.build`; r8 itself remains FAIL/not retroactively
  changed. Evidence `docs/DEPLOY-DETERMINISM-20261221.md` +
  `docs/evidence/deploy-determinism-20261221/`.
- **NRC fps window corrected for future runs:** harness aborts fps/GPU-timing window at a
  fixed 8 s; planner/driver changed from `-FpsFrames 900` (timed out at 641/763/780 frames on
  r8) to `-FpsFrames 480`, which fits 8 s at ≥60 fps rendered while leaving the 4000-frame
  warm-up unchanged. Protocol/scenario docs updated.
- **Tests:** new `eval/tests/test_deploy_reproducibility.py`; NRC 39 + deploy 1 = 40 targeted
  pass; full eval suite **120 tests, 1 skipped, PASS**. No Java/Rust renderer/default change.
- **Round-9 gates/live hand-back (code commit `110016f`):** factory unit
  `RUN-20261221-234128-70ca08` **PASS** (23 steps); smoke `RUN-20261221-234217-951a66`
  **PASS** (10 checks; 3-launch median **209.7 fps** −1.5%, spread 35.3% [one 148.7 fps
  launch], masks raw **0.304** −1.2%, resolved **0.301** −0.5%, no gate failures; packaged jar
  hash `1102bc5e…` matches deterministic deploy evidence). Tracked live client **PID 26352**
  (owned 48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row
  **40.8 fps** (lower than earlier 60–66 fps runs; no gate failure), masks
  **1.0000/1.0000**, capture yes; steady FG stats at t=67.9 s: rendered 1938 / presented 2423,
  uplift **1.25×**, prepareOk 1938/1938, HUD failures 0, guard intermittently engaged
  (rotation guard toggling) → interpolation not consistently released. Clouds retained
  true/128, `resourcePacks:[]`, configs aligned. Performance is lower after the sustained
  NRC/thermal load; watch on next hand-back rather than treating this row as a perf claim.

## Round 10 addendum (goal round 9 continuation)

- **LabPBR production pack emission calibration sweep completed** on Atrium hero-colonnade,
  all-on 2560×1440, cloud-pinned; six arms with pack installed and
  `DX12_PT_PRIMARY_EMISSION_SCALE` = 0.5, 0.25, 0.125, 0.0625, 0.03125, 0. All six captures
  OK, `warnings=[]`, identical geometry `202/421/324,738 tris`; mechanism logs confirmed
  pack `labpbr_s=1322/n=1322`, flags3, 4096² and the emission scale value. Results (p99 /
  all≥245): 0.5 → 249.96 / 0.709%; 0.25 → 242.88 / 0.398%; 0.125 → 234.35 / 0.091%;
  0.0625 → 234.28 / 0.0008%; **0.03125 → 234.14 / 0.0001%, luma 122.82** (no-pack control
  122.60 / 234.14 / 0.016%); **0.0 → 234.14 / 0.0%, luma 122.56**, clean chandelier detail
  and no smears (visual review of 0.25/0.0625/0.03125/0). Pack `_s.A` additive emission is
  ~32× too hot on the lit guided carrier. Temporary workaround: env 0.03125 for subtle
  glow or 0 for cleanest; preferred next slice is per-texel LabPBR emission calibration in
  native shader without changing vanilla emission. Defaults unchanged/pack unpromoted;
  pack removed, factory options restored `resourcePacks:[]`, clouds true/128.
  Evidence `docs/LABPBR-EMISSION-CALIBRATION-20261221.md` +
  `docs/evidence/labpbr-emission-calibration-20261221/`.
- **Round-10 live hand-back (docs commit `e81b70e`):** tracked client **PID 15504** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **65.4 fps**
  (recovered from round-9's transient 40.8 fps), masks **1.0000/1.0000**, capture yes;
  FG 1231 rendered / 2180 presented, uplift **1.77×**, prepareOk 1231/1231, guard released,
  HUD failures 0. Pack removed, `resourcePacks:[]`, clouds true/128, configs aligned; startup
  log confirms vanilla atlas `sprites=1332 labpbr_s=0 labpbr_n=0 flags=0 size=2048x2048`.
  Code unchanged since round-9 factory unit/smoke PASS runs; round 10 added material
  calibration evidence/docs and GPU runs only.

## Round 11 addendum (goal round 10 continuation)

- **Pack-side LabPBR emission calibration implemented and runtime-proven.** New offline
  `eval/labpbr_pack_calibrate.py` scales `_s.png` non-sentinel emission alpha in a copy
  (factor 1/32; alpha0 and sentinel255 preserved); 3 new tests in
  `eval/tests/test_labpbr_pack_calibrate.py`; full eval suite **123 tests, 1 skipped, PASS**.
  Calibrated RedstonePBR copy (`fb20e6c4…`, 8,163,246 B, 14,433 entries, 57,970 non-sentinel
  alpha texels changed, 494,022 zero +8 sentinel preserved) installed alone and run with
  **default emission scale 1.0** (no env): capture OK, warnings[], geometry 202/421/324,738;
  log `sprites=3976 labpbr_s=1322/n=1322 flags=3 size=4096² _s.emissiveTexels=60851`.
  Results: **luma 123.23, p99 234.21, luma≥220 10.88%, all≥245 0.0002%, dark<8 0%** vs
  original pack 130.40/254.00/14.23%/1.343% and no-pack control 122.60/234.14/11.95%/0.0161%.
  Visual: normal-map relief preserved, chandelier detail intact, no white streaks/smears,
  subtle glow; MAE vs emission-zero 1.21/255. Calibrated zip archived under
  `docs/evidence/labpbr-pack-calibration-20261221/`, doc
  `docs/LABPBR-PACK-CALIBRATION-20261221.md`. Pack removed from factory instance; options
  restored resourcePacks[]. Candidate only, not promoted; arbitrary-pack fix still preferred
  renderer-side.
- **Round-11 gates/live hand-back (code commit `2fe36d8`):** factory unit
  `RUN-20261221-235746-b4aba9` **PASS** (23 steps); full eval 123 tests/1 skipped pass
  (3 new pack-calibration tests). No Java/Rust renderer/default change; round-9 smoke remains
  latest smoke gate for the same renderer/deploy tree. Tracked live client **PID 27520**
  (owned 48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row
  **60.3 fps**, masks **1.0000/1.0000**, capture yes; FG 1208 rendered / 2127 presented,
  uplift **1.76×**, prepareOk 1208/1208, guard released, HUD failures 0. Calibrated test pack
  removed from instance, `resourcePacks:[]`, clouds true/128, configs aligned; startup log
  vanilla atlas `sprites=1332 labpbr_s=0 labpbr_n=0 flags=0 size=2048x2048`.

## Round 12 addendum (goal round 11 continuation)

- **Full 29-shot calibrated-pack showcase executed → NOT promotable.** Calibrated pack
  `fb20e6c4…` installed alone, serial cloud-pinned all-on 2560×1440, default emission1.0;
  both pack and no-pack control 29/29 capture OK, warnings empty. Aggregate looked benign
  (MAE mean8.55, luma109.69→109.87, p99220.48→221.20, all≥245 .0111→.0075%, dark<8 .423→.107%).
  **Visual review of all six paired sheets found severe content mismatches:** Cavern
  dark_prismarine floor renders as bright cyan prismarine-bricks tile and purple glyph-like
  (amethyst-like) patterns cover surfaces; Vista dark center path renders white; Forge cyan
  speckled conduit/window strips; Foundry palette/pattern changes; even Atrium has new cyan
  tile patterns on glass/windows. Horde closest to control.
- **Diagnostic emission-zero rerun on Forge/Cavern/Vista** (same calibrated pack,
  `DX12_PT_PRIMARY_EMISSION_SCALE=0`, captures OK/warnings[]): Cavern/Vista artifacts persist
  unchanged in kind; they are **not additive emission**. Zip base textures inspect as
  plausible vanilla-style files (dark_prismarine dark green, prismarine_bricks cyan, etc),
  so likely a native renderer resource-pack terrain atlas block→sprite/UV mapping defect
  (or pack assets not matching declared names). Next isolation: tiny single-texture override
  or sidecar-only pack, compare atlas layout/UV sampling. Pack removed from factory instance,
  options restored `resourcePacks:[]`; calibrated zip remains archived as evidence only.
  Doc `docs/LABPBR-CALIBRATED-MULTISCENE-REVIEW-20261221.md` + evidence
  `docs/evidence/labpbr-calibrated-multiscene-20261221/`.

## Round 13 addendum (goal round 12 continuation)

- **Sidecar-only isolation narrows LabPBR atlas defect.** Built pack with `pack.mcmeta` +
  2,644 `_s/_n` PNGs and **zero base textures**; installed alone. Cavern/Vista rendered nearly
  identical to full calibrated pack (Cavern hero MAE vs full pack 0.94; luma93.5/p99206.4 vs
  control97.4/207.4) — base texture overrides are NOT the cause (earlier base-file hypothesis
  retracted). With **emission0**, sidecar-only Cavern still shows the same cyan/purple
  pattern artifacts (luma93.4, MAE9.95 vs control, >10% channels 20.39%); with emission0 +
  **rtx_lights=0** patterns persist (luma102.8, MAE11.64). Sidecar `_s` maps are green
  specular (dark_prismarine mean `[71,128,9]`), `_n` maps purple/blue (`[128,128,236]`),
  matching the rendered cyan tiles/purple glyphs shown as albedo. Mechanism log with
  sidecar-only pack: `sprites=3976 labpbr_s=1322 labpbr_n=1322 flags=3 size=4096²`; vanilla
  is `sprites=1332` → **2644 sidecar PNGs are enumerated as atlas sprites**. Likely native
  base-albedo sprite/UV mapping or texture binding is contaminated by sidecar enumeration.
  Next: inspect/fix native terrain atlas indexing with base-only sprite list and add
  sidecar-only emission0 regression (Cavern palette must match control). Pack removed,
  options restored resourcePacks[]; doc `docs/LABPBR-SIDECAR-ISOLATION-20261221.md` +
  evidence `docs/evidence/labpbr-sidecar-isolation-20261221/`. No renderer/default change.
- **Round-13 live hand-back (docs commit `e8ccf70`):** tracked client **PID 23356** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **49.7 fps**
  (still below earlier 60–65 fps rows after sustained runs), masks **1.0000/1.0000**, capture
  yes; steady FG at t≈36.6 s: rendered 1220 / presented 2164, uplift **1.77×**, prepareOk
  1220/1220, guard released, HUD failures 0. Sidecar test pack removed,
  `resourcePacks:[]`, clouds true/128, configs aligned; startup log vanilla atlas
  `sprites=1332 labpbr_s=0 labpbr_n=0 flags=0 size=2048x2048`. Code unchanged since
  round-11 unit / round-9 smoke; round 13 added evidence/docs and GPU runs only.

## Round 14 addendum (goal round 13 continuation)

- **Path-trace-off sidecar diagnostic:** sidecar-only pack Cavern with `rt_path_trace=0`
  (legacy chain) still shows the same cyan/purple patterns (hero luma92.2, p99207.4,
  MAE15.33 vs control); no path-trace LabPBR atlas log appears. Combined with emission0
  (MAE9.95) and rtx_lights0 (MAE11.64), this rules out additive emission, local-light color,
  and the path-trace composite/sidecar-atlas pass as sole cause. Defect is in the base
  raster/carrier texture sampling or D3D12 backend atlas handling once sidecar PNGs are
  present in the resource pack/atlas (`sprites`1332→3976). Next fix native/D3D12 raster
  sprite registration/mapping: exclude `_s/_n` from base sprite enumeration/index or correct
  UV/index lifetime; regression sidecar-only emission0 palette=control on both path-trace
  modes. Evidence added under `docs/evidence/labpbr-sidecar-isolation-20261221/`; pack
  removed, options restored. No code/default change.
- **Round-14 live hand-back (docs commit `3b348e0`):** tracked client **PID 16984** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **50.3 fps**,
  masks **1.0000/1.0000**, capture yes; steady FG at t≈31.9 s: rendered 1094 / presented 1908,
  uplift **1.74×**, prepareOk 1094/1094, guard released, HUD failures 0. Sidecar test pack
  removed, `resourcePacks:[]`, clouds true/128, configs aligned; startup log vanilla atlas
  `sprites=1332 labpbr_s=0 labpbr_n=0 flags=0 size=2048x2048`. Code unchanged since round-11
  unit / round-9 smoke; round 14 added diagnostic evidence/docs and GPU runs only.

## Round 15 addendum (goal round 14 continuation)

- **LabPBR sidecar contamination FIXED and runtime-verified.** Moved 2,644 `_s/_n` PNGs out
  of `textures/block/` into `textures/labpbr/block/`; Java `LabPbrAtlasLoader.sidecarResource`
  now prefers the relocated tree and falls back to legacy co-located sidecars. Added
  `--relocate-sidecars` to `eval/labpbr_pack_calibrate.py`; new Java test + Python test.
  Java build with isolated worker `lead-r15` **PASS**; eval suite **124 tests, 1 skipped, PASS**.
- Relocated full calibrated pack `RedstonePBR-1.0.0-em1_32-relocated.zip` (`6cff2716…`,
  8,200,262 B) with rebuilt jar: mechanism log **`sprites=1332 labpbr_s=1322 labpbr_n=1322
  decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=60851`** (atlas size back to 2048,
  sprites back to vanilla1332 while all sidecars load). Cavern/Vista cloud-pinned all-on
  default emission1.0: all captures OK/warnings[]; Cavern luma matches control within0.4 on
  all5 shots, static MAE **0.70–1.06** (old mislocated pack10–16); Vista static MAE
  **0.65–1.06**, moving pan high/timing-confounded; sidecar-only relocated emission0 Cavern
  MAE **0.86**. Visual review Cavern hero: correct dark green/blue/dark palette with packed
  normal relief, no cyan tiles/purple glyphs. Evidence
  `docs/evidence/labpbr-relocated-pack-fix-20261221/`, doc
  `docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`. Test packs removed, options restored
  resourcePacks[]. Pack remains candidate pending full six-scene relocated review; defaults
  unchanged; factory gates/live hand-back next.
- **Round-15 gates/live hand-back (code commit `5ae536f`):** factory unit
  `RUN-20261222-003809-5402e8` **PASS** (23 steps); smoke `RUN-20261222-003900-1bc109`
  **PASS** (10 checks; **209.9 fps** −1.5%, masks raw **0.305** −0.7%, resolved **0.301**
  −0.4%, no gate failures; packaged jar0f6c7468). Tracked live client **PID 4988** (owned48)
  is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **43.7 fps**
  (lower after sustained runs/load; no gate failure), masks **1.0000/1.0000**, capture yes;
  steady FG at t≈37.4 s: rendered1259/presented2234, uplift **1.77×**, prepareOk1259/1259,
  guard released, HUD failures0. Test packs removed, resourcePacks[], clouds true/128,
  configs aligned; vanilla startup atlas sprites1332 flags0 size2048.

## Round 17 addendum (goal round 16 continuation)

- **Full-primary runtime validation with relocated pack + history validity knob.**
  `DX12_PT_FULL_PRIMARY=1` Atrium: hero no-pack vs relocated calibrated pack luma73.3→75.1,
  p99253.2→252.9, all≥245 4.51→4.19%, dark<8 33.69→31.27%, pack changes pixels (MAE14.0) but
  both remain severely blocky/ragged with large black holes and blown windows (visual review).
  Full Atrium `DX12_PT_FULL_HISTORY_VALIDATE=0` vs1 (relocated pack): 5/5 captures OK,
  warnings[], identical geometry202/421/325,756; mechanism Stage-C history active. Validate
  knob confirmed active (per-shot MAE7.66–14.87, p99diff115–193, >10% channels17–35%), but
  both arms remain ~60.7–69.1 MAE from guided control, dark<8 20–36% vs0.05–0.92%, up to4.4%
  pixels fully saturated; validate1 slightly darker/higher dark fraction in3/5 shots, no
  visual/perf win. Full-primary stays opt-in/non-candidate; dominant defects are primary
  coverage/reconstruction holes + HDR clipping, not history tag. Clamp/weight/mismatch not
  swept. Evidence `docs/evidence/full-primary-runtime-knobs-20261221/`, doc
  `docs/FULL-PRIMARY-RUNTIME-KNOBS-20261221.md`. Test pack removed/options restored; no code
  or default change.
- **Round-17 live hand-back (docs commit `d8214f9`):** tracked client **PID 14504** (owned48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **44.3 fps**
  (lower after sustained full-primary load; no gate failure), masks **1.0000/1.0000**, capture
  yes; steady FG at t≈36.5 s: rendered1141/presented2001, uplift **1.75×**, prepareOk1141/1141,
  guard released, HUD failures0. Relocated test pack removed, `resourcePacks:[]`, clouds
  true/128, configs aligned; vanilla startup atlas sprites1332 flags0 size2048. Code unchanged
  since round15 unit/smoke pass (`5ae536f`); round17 added evidence/docs and GPU runs only.

## Round 18 addendum (goal round 17 continuation)

- **Cloud-pinned baseline refresh candidate prepared and validated (not promoted).**
  `docs/evidence/showcase-baseline-pinned-20261221-candidate/` contains the six
  `pinned-20261221` JSONLs renamed to `showcase-perf-<scene>.jsonl`, six hero PNGs under
  original baseline names, and `showcase-baseline-image-envelope.json` generated by the
  gate's maintenance mode (**29 shots, 2560×1440, 14,705 B**, schema
  `redstone.showcase.image-envelope/1`). Gate self-check against the pinned pass:
  `--rows perf --tag-prefix pinned-20261221 --image-health` → exit0 **PASS**, expected29 /
  checked29 / unique29, **245 checks evaluated, zero failures**. Candidate proposed to
  supersede stale v1 Atrium shots and add Foundry hero v2 under cloud pin; original v1
  baseline and gate defaults remain untouched pending owner approval. Doc
  `docs/SHOWCASE-BASELINE-PINNED-CANDIDATE-20261221.md`. No code/default change; GPU runs/docs
  only this round (gates remain round15 unit/smoke PASS on code `5ae536f`).
- **Round-18 live state:** offline-only round; the tracked client from round17 (**PID 14504**,
  owned48) remains running in-world on all-on config (render_scale100/FG1/NRC1/path_trace1/
  rtx_sky1 verified), `resourcePacks:[]`, clouds true/128 — no relaunch or config drift.

## Round 19 addendum (goal round 18 continuation)

- **Two-client parallel capture probe on current deterministic harness → defect persists,
  not FG-specific.** FG-on focused Forge/Vista: Forge clean/consistent; Vista moving-pan-fg
  corrupt in both slots (i1 luma43.1 blurred red/purple + tiny icon; i2 luma197.7 sky/roof
  wrong frame; MAE153.4) despite capture.ok/warnings[]. FG-off focused Vista appeared clean
  once (4/4 slots, MAE0.69–4.03), but **full six-scene FG-off suite**: 58 rows all
  capture.ok/warnings[] at640×360 yet ≥3 visually confirmed corrupt pairs — Horde
  crimson-balcony-dolly i2 luma31.69 vs i1 124.30 MAE98.94 garbled geometry/hotbar; Vista
  moving-pan i1 luma109.28 vs i2 196.39 MAE98.26 blurred blocks/tiny icon/hotbar; Cavern pan
  i2 luma140.53 vs i1 80.74 MAE73.61 stretched icon/orange frame; Foundry lamp-flyover
  MAE29.15 etc suspect. Corruption is not removed by deterministic deploy/cloud pin nor
  disabling FG; capture/present concurrency path needs inspection. `showcase-quality.json`
  unchanged diagnostic-only; serial matrix remains trusted. Evidence
  `docs/evidence/two-client-probe-20261222/`, doc `docs/TWO-CLIENT-PARALLEL-PROBE-20261222.md`.
  GPU runs/docs only; no code/default change.
- **Round-19 live hand-back (docs commit `ff81c0a`):** after probes, a leftover PrismLauncher
  console for `--launch DX12-26.4-factory` briefly blocked preflight; it was an orphan console
  from our own probe launch with no javaw child and exited/closed cleanly without touching
  any game process. Relaunch succeeded. Tracked live client **PID 3648** (owned48) is in-world
  at live-forest max-quality all-on on DLL `02877688…`: launch row **49.9 fps**, masks
  **1.0000/1.0000**, capture yes; steady FG at t≈31.8 s: rendered1090/presented1912, uplift
  **1.75×**, prepareOk1090/1090, guard released, HUD failures0. `resourcePacks:[]`, clouds
  true/128, configs aligned; vanilla startup atlas sprites1332 flags0 size2048.

## Round 20 addendum (goal round 19 continuation)

- **RedstonePBR 1.1.0 PR pack tested as canonical non-vanilla vector.** Branch
  `feat/redstone-pbr-1.1` (`57cdb7c`) `dist/RedstonePBR-1.1.0.zip` (8,165,862 B, sha
  `6af42862…`) has 1,322 base block PNGs + 2,644 `_s/_n` sidecars all co-located under
  `textures/block` (zero labpbr), plus full vanilla assets tree and a custom
  `atlases/blocks.json` filter. Raw emission full-strength (non-sentinel alpha max235 /
  mean124.84 vs calibrated1/32 max7/mean4.16). Applied existing helper offline only.
- **Relocated-only, default emission1.0 Atrium hero:** luma126.67, p99 253.8, all≥245
  **1.156%**, dark<8.002%, fps54.2; overexposed chandelier/glow. **Relocated +1/32 alpha
  calibration:** luma123.22, p99234.1, all≥245 **0.0001%**, dark<8.001%; MAE0.97 vs
  same-session no-pack hero; log sprites1332 labpbr flags3 size2048, emissiveTexels64075.
  Full 29-shot cloud-pinned vs same-session control `r20ctrl-20261222-*`: both arms29/29
  capture OK/warnings[]. MAE mean**5.91** min0.71/max26.48; static blocks ~0.7–2.0 (Atrium
  1.25/1.03/1.32/3.0, Forge hero0.78, Horde hero0.96, Foundry hero0.99, Cavern
  1.35/1.05/0.72, Vista0.85/0.71); moving/animated higher. Mean luma109.61→109.85, p99
  220.50→220.49, all≥245 .0114→.0102%, dark<8 .2689→.3769%. Normal relief/subtle emission
  visible, block palette faithful.
- **New finding — full bundled PR zip renders colored standing banners black** in Foundry
  and Vista (v1 relocated full pack did too); full PR log reports labpbr_s1332 vs1322.
  **Minimal pack** (only `textures/block`, relocated `textures/block`→`labpbr`, `redstone_pbr`,
  `pack.png`, clean pack.mcmeta; 4,075 entries) re-run Foundry: banners colored correctly
  like control, hero MAE**0.73**, per-shot luma `[140.1,111.7,122.4,144.5,83.4]` vs control
  `[139.8,111.5,122.4,144.6,83.1]`, log sprites1332 labpbr_s1322/n1322 flags3. So banner
  regression is in the bundled vanilla asset tree/custom atlas/filter path under our loader,
  not PBR sidecar data. Minimal pack archived at
  `docs/evidence/pr110-pack-test-20261222/RedstonePBR-1.1.0-em1_32-relocated-minimal.zip`;
  use it as the canonical relocated+calibrated non-vanilla test vector until full-pack
  atlas/banner handling is fixed. PR1.1.0 also declares porosity/SSS/height/AO fields not
  yet decoded/validated on main; helper has `particle/sga_s.png` suffix false positive.
- **World drift discovered:** old pinned-20261221 vs new same-session no-pack control
  `r20ctrl-20261222` differ mean MAE**6.84**, max31.73 (Horde hero3.55, Foundry hero2.42,
  Vista pan31.7) with no pack either; current world shows shared beige cloud/terrain shapes
  in Horde and horizon hills in Foundry in both pack and no-pack current runs. Use
  same-session controls; baseline refresh candidate must be recaptured from clean/reset
  world before promotion (round18 candidate remains unpromoted, original v1 untouched).
  Evidence `docs/evidence/pr110-pack-test-20261222/` (summary, minimal zip, JSONLs, key PNGs,
  six same-session paired sheets); doc `docs/PR110-RESOURCEPACK-TEST-20261222.md`. No code,
  default, or PR branch change; GPU runs/docs only.
- **Round-20 live hand-back:** PR test packs removed from instance (`resourcepacks/` empty),
  options restored `resourcePacks:[]`, clouds true/128. Tracked live client **PID 22224**
  (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row
  **53.3 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈31.5 s:
  rendered1084/presented1898, uplift **1.75×**, prepareOk1084/1084, guard released, HUD
  failures0; configs aligned, vanilla startup atlas sprites1332 flags0 size2048.

## Round 21 addendum (goal round 20 continuation)

- **Full-pack black-banner cause narrowed:** built full-minus-atlas variant from calibrated
  relocated PR1.1.0 zip by deleting only `assets/minecraft/atlases/blocks.json` and removing
  pack.mcmeta filter (14,432 entries kept). Foundry re-run: banners **still black**; log
  normalizes to `sprites=1332 labpbr_s=1322 labpbr_n=1322 flags=3 size=2048x2048` (so custom
  atlas/filter only confused the sidecar count, not the banner defect); luma
  `[140.0,112.0,121.6,144.5,83.5]`, capture OK/warnings[]. Pack banner textures are
  byte-identical to vanilla (`entity/banner/base.png` sha prefix `ee3c0b5e…`). Therefore the
  regression is tied to the bundled vanilla asset tree / pack-provided non-atlas/entity
  textures under our loader, not PBR sidecars; minimal block+labpbr-only pack (tested round20)
  renders banners colored correctly and remains canonical current-main test vector. Evidence
  added to `docs/evidence/pr110-pack-test-20261222/` (`noatlas-full-foundry*.jsonl/png`,
  updated summary); doc `docs/PR110-RESOURCEPACK-TEST-20261222.md` corrected. No code/default
  change; GPU run/docs only.
- **Round-21 live hand-back:** noatlas test pack removed, `resourcePacks:[]`, clouds true/128,
  configs aligned. Tracked live client **PID 3896** (owned48) is in-world at live-forest
  max-quality all-on on DLL `02877688…`: launch row **59.5 fps**, masks **1.0000/1.0000**,
  capture yes; steady FG at t≈31.7 s: rendered1138/presented2002, uplift **1.76×**,
  prepareOk1138/1138, guard released, HUD failures0; vanilla startup atlas sprites1332 flags0
  size2048.

## Round 26 addendum (goal round 25 continuation) — clean-template world, baseline candidate, full-pack residual

- **Factory benchmark save reset from hash-verified FrozenAB2 template** (`python factory/cli.py world install --json`; treeSha256 `eafb3de89ac86778…`,36 files,9,484,368B; bench save only, user save untouched). Clean no-pack control `cleanctrl-20261222-*`: **29/29 captures OK, 29/29 warnings[]**; Horde hero pure sky with no beige slabs, Foundry hero pure sky with no horizon hills. Old pinned vs clean reset MAE mean6.15/max25.89; drifted r20ctrl vs clean reset mean5.48/max26.46; static shots close. Confirms earlier slabs/hills were world drift.
- **New clean baseline candidate** `docs/evidence/showcase-baseline-clean-20261222-candidate/`: six cleanctrl JSONLs renamed baseline rows, six hero PNGs under original baseline names, 29-shot 2560×1440 image envelope14,789B. Gate self-check `--tag-prefix cleanctrl-20261222 --image-health`: exit0 **PASS**, expected/checked/unique29/29/29, **245 checks, 0 failures**. Original v1 baseline/gate defaults untouched pending owner approval; supersedes round18 drifted candidate (kept as historical evidence). Doc `docs/SHOWCASE-BASELINE-CLEAN-CANDIDATE-20261222.md`.
- **Full PR1.1.0 `v2full` pack is NOT clean-validated after all.** On clean-template world it keeps banners colored (sga_s fix real) but still induces extra beige slabs in Horde hero, horizon hills in Foundry hero, and Horde `crimson-hero` warning **`settle timeout (TLAS never stopped growing)`** (capture ok); 28/29 warnings empty. MAE mean**5.95** max36.74 (Horde hero3.56, Foundry hero1.86; Atrium/Cavern/Vista static mostly0.69–2.99). Earlier full29 `pr110v2` mean4.94 was on drifted world where both arms shared slabs/hills, masking residual full-pack environment effect. **Minimal relocated+1/32 pack on clean-template world:** Horde full5 all capture OK, **warnings[]**, pure sky/no slabs, hero luma142.6 vs control142.9, **hero MAE0.73** (moving9.47/9.86/5.47/3.74 timing), combined with clean earlier Foundry minimal hero0.73/warnings[]. **Canonical current-main non-vanilla vector is back to minimal block+labpbr payload**; full pack needs further bundled-asset/environment root-cause fix and is not promotion-ready. PR porosity/SSS/height/AO decode still open. Docs/parity/calibration/evidence summary corrected; artifacts `pr110clean-full-*.jsonl`, residual PNGs, `minclean-horde*`.
- **Round-26 live hand-back:** test packs removed, factory world reset again from template then live launched; `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client **PID 25784** (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **56.7 fps**, masks raw/resolved **0.9580/0.9400**, capture yes; steady FG at t≈31.4 s: rendered1317/presented2343, uplift **1.78×**, prepareOk1317/1317, guard released, HUD failures0; vanilla startup atlas sprites1332 flags0 size2048. World template hash still OK. No code/default changes this round; GPU runs/docs only.

## Round 25 addendum (goal round 24 continuation) — corrected full PR1.1.0 29-shot showcase

- **Full corrected PR1.1.0 pack (`v2full`, sha`952c7494…`, relocated+1/32 via fixed helper,
  `sga_s` untouched) completed cloud-pinned all-on 29-shot showcase vs same-session no-pack
  `r20ctrl-20261222`.** Both arms **29/29 captures OK, 29/29 warnings[]**; mechanism
  `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048
  _s.emissiveTexels=64075`. MAE mean**4.94** (min0.71/max29.83) vs old corrupted-sga full
  run5.91 (max26.48). Per-scene MAE: Atrium1.18/0.98/8.78/1.28/3.28; Forge
  1.01/2.98/8.49/9.89/0.98; Horde1.23/6.04/10.15/6.99/2.21; Foundry
  0.78/2.39/**0.76**/4.49/7.65 (banners now match control); Cavern1.19/1.24/0.90/2.13/19.31;
  Vista5.46/0.71/29.83/0.83. Mean luma109.61→109.87, p99220.50→220.54, luma≥220
  2.681→2.685%, all≥245 .0114→.0146% (max shot.264%), dark<8 .2689→.2498%. One-pass fps
  context: Atrium43.3, Forge40.6, Horde52.8, Foundry58.8, Cavern56.2, Vista65.6. Visual
  review all six paired sheets: banners colored correctly in Foundry/Vista, no black
  banners/wrong-texture/chroma artifacts, shared world drift equally in both same-session
  arms. Evidence `docs/evidence/pr110-pack-test-20261222/pr110v2-full-*.jsonl` (6),
  `pr110v2-paired-*.png` (6), `pr110v2-paired-report.json`, updated summary; doc
  `PR110-RESOURCEPACK-TEST-20261222.md` section5 and parity row updated. Full relocated+
  1/32-calibrated pack is validated canonical non-vanilla vector; owner promotion pending,
  PR porosity/SSS/height/AO decode still open. No code/default change; GPU runs/docs only.
- **Round-25 live hand-back:** v2full test pack removed, `resourcePacks:[]`, clouds true/128,
  configs aligned. Tracked live client **PID 20652** (owned48) is in-world at live-forest
  max-quality all-on on DLL `02877688…`: launch row **60.6 fps**, masks **1.0000/1.0000**,
  capture yes; steady FG at t≈31.4 s: rendered1251/presented2217, uplift **1.77×**,
  prepareOk1251/1251, guard released, HUD failures0; vanilla startup atlas sprites1332 flags0
  size2048.

## Round 23 addendum (goal round 22 continuation)

- **Black-banner elimination trials on full PR1.1.0 pack.** Single `foundry-be-pan` shot was
  sufficient (~42 s/job) to reproduce. Full-minus-bundled-shaders (93 files removed) and
  full-minus-entity-textures (762 entries removed) both still render banners **black**
  (luma121.8 /121.7, capture OK/warnings[]); custom atlas removal was already
  shown negative round21. Hash comparison against vanilla client jar: `models/block`2,953,
  `blockstates`1,313, `models/item`1,314, `items`1,686, GUI textures627, item textures836,
  environment14, shaders93, banner textures — **all byte-identical to vanilla**. Only block
  sidecars (relocated/calibrated), PR atlas/meta and the old helper's particle/sga_s
  calibration differed. Trigger is therefore the **presence of the redundant full vanilla
  asset tree through our loader path**, not a content mismatch; atlas/filter, shaders and
  entity textures are individually ruled out, exact code path not yet located. Minimal
  block+labpbr payload avoids it and remains canonical. Evidence added:
  `docs/evidence/pr110-pack-test-20261222/noshader-foundry-bepan*.jsonl/png`,
  `noentity-foundry-bepan*.jsonl/png`, updated summary/doc/parity row. No code/default change
  this round; GPU runs/docs only.
- **Round-23 live hand-back:** all trial packs removed (`resourcepacks/` empty),
  `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client **PID 13472**
  (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row
  **55.0 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈37.8 s:
  rendered1281/presented2282, uplift **1.78×**, prepareOk1281/1281, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 28 addendum — canonical noenv-v3 clean-world 29-shot showcase + control banner anomaly

- **Canonical `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip`** (`c1d16df8…`,8173910B,
  entries14419, built with fixed helper `--factor0.03125 --relocate-sidecars
  --strip-environment`) on freshly reset FrozenAB2 world vs clean-template no-pack
  `cleanctrl-20261222`: **both arms29/29 capture OK,29/29 warnings[]**. MAE mean**5.04**,
  min0.50, max16.62 (down from unmodified full/drifted max29.83; no Horde TLAS warning).
  Per-scene: Atrium1.49/0.93/5.83/1.31/2.64; Forge1.11/4.38/6.15/13.08/1.73; Horde
  0.50/6.08/2.33/3.84/10.54; Foundry0.95/16.62/12.49/6.78/12.94; Cavern
  0.81/0.64/0.53/5.84/13.09; Vista8.17/0.98/3.69/0.71. Mean luma109.64→109.96,
  p99220.55→220.51, luma≥220 2.716→2.574%, all≥245 .0085→.0114% (max.1476%), dark<8
  .3888→.2472%. One-pass fps Atrium45.8/Forge44.4/Horde49.3/Foundry55.7/Cavern56.2/Vista57.0.
  Pack arm visually clean all six: Horde pure sky no slabs, Foundry pure sky no horizon
  hills/warnings, colored banners, faithful normal relief/calibrated emission.
- **Control banner anomaly discovered:** cleanctrl no-pack arm rendered Foundry be-pan and
  Vista banners **black** while the pack arm rendered them colored; earlier r20ctrl no-pack
  on drifted world rendered colored. This inflates moving Foundry be-pan MAE12.49 and Vista
  pan3.69; static heroes low. Banner color state appears order/cache-dependent independent
  of pack. **Clean baseline candidate must be recaptured after dedicated banner-stability
  fix and is not promotion-ready**; docs/evidence/parity updated. Evidence
  `docs/evidence/pr110-pack-test-20261222/pr110v3-full-*.jsonl` (6), `pr110v3-paired-*.png`
  (6), `pr110v3-paired-report.json`, updated summary. No code/default change this round;
  GPU runs/docs only.
- **Round-28 live hand-back:** canonical pack removed, factory world reset from template
  (hash OK), `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client
  **PID 14904** (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`:
  launch row **55.4 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈31.6 s:
  rendered1234/presented2183, uplift **1.77×**, prepareOk1234/1234, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 24 addendum (goal round 23 continuation) — black-banner false lead corrected

- **Root cause found: old calibration helper corrupted `particle/sga_s.png`.** Testing the
  full PR1.1.0 pack rebuilt with the fixed helper (`--factor0.03125 --relocate-sidecars`,
  no `--minimal`, so `sga_s.png` stays byte-identical SHA prefix `9d70856a97d3`) rendered
  **banners colored correctly**. Old helper scaled `sga_s.png` alpha1/32; that corrupted
  particle was inherited by every earlier full/no-atlas/no-shader/no-entity/no-models
  variant, which explains all black-banner results and invalidates the temporary
  "bundled asset tree triggers loader bug" attribution.
- **Corrected canonical artifact:** `RedstonePBR-1.1.0-em1_32-relocated-v2full.zip`,
  8,200,725 B, SHA-256 `952c749475b6f89f1f6e7b1ae3837e2c4197553b3283fcde43f362cf062e1d3c`,
  14,433 entries, specularPngs1,322, relocatedSidecars2,644, nonSentinelAlphaChanged58,118,
  alphaZeroPreserved493,818, sentinel255Preserved0. Single `foundry-be-pan`: banners colored,
  luma122.5, capture OK/warnings[]. Full Foundry5: luma
  `[140.0,111.9,121.9,144.4,83.5]` vs same-session control
  `[139.8,111.5,122.4,144.6,83.1]`, hero MAE**0.90**, be-pan MAE12.62 (moving pan timing),
  all capture OK/warnings[]; mechanism `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0
  flags=3 size=2048x2048 _s.emissiveTexels=64075 _s.alpha255=0`. Minimal pack (hero MAE0.73)
  also remains valid but is no longer required for banner correctness. Full relocated+
  1/32-calibrated PR1.1.0 is now the canonical non-vanilla test vector. Docs
  `PR110-RESOURCEPACK-TEST-20261222.md`, `LABPBR-PACK-CALIBRATION-20261221.md`, parity row,
  evidence summary/PNGs/JSONLs corrected. No code/default/PR merge; GPU runs/docs only.
- **Round-24 live hand-back:** v2full test pack removed, `resourcePacks:[]`, clouds true/128,
  configs aligned. Tracked live client **PID 25228** (owned48) is in-world at live-forest
  max-quality all-on on DLL `02877688…`: launch row **56.0 fps**, masks **1.0000/1.0000**,
  capture yes; steady FG at t≈38.0 s: rendered1289/presented2304, uplift **1.79×**,
  prepareOk1289/1289, guard released, HUD failures0; vanilla startup atlas sprites1332 flags0
  size2048.

## Round 22 addendum (goal round 21 continuation)

- **Pack calibration helper fixed and made canonical-pack reproducible (code `7fc85e4`).**
  `_s.png` alpha calibration now accepts only specular sidecars under `textures/block/` or
  `textures/labpbr/`, so `assets/minecraft/textures/particle/sga_s.png` is copied
  byte-identical (old helper counted1323 specular PNGs and 8 sentinel255 from that particle;
  corrected PR1.1.0 full stats: specularPngs1322, sentinel255Preserved0, 58,118 non-sentinel
  alpha texels changed at1/32). Added `--minimal` option: keeps only block textures,
  relocated labpbr sidecars, `redstone_pbr/`, `pack.png`, and pack.mcmeta without atlas
  filter. Command
  `python eval/labpbr_pack_calibrate.py <PR1.1.0-zip> <out.zip> --factor 0.03125 --relocate-sidecars --minimal --json`
  reproduces the archived canonical minimal pack payload/meta exactly: entries original
  14,433 / kept 4,075 / skipped 10,358, relocatedSidecars2,644, specularPngs1,322,
  nonSentinelAlphaChanged58,118, alphaZeroPreserved493,818; generated zip 3,396,090 B sha256
  `45bd6dce81b669ba…` (payload/meta byte-identical to archived manual minimal pack, container
  metadata differs). Tests: new `test_particle_suffix_is_not_treated_as_a_specular_sidecar`
  and `test_minimal_strips_bundled_assets_and_filter_but_keeps_pbr_payload`; pack-helper
  **6 tests PASS**; full eval suite **126 tests, 1 skipped, PASS**; factory unit
  `RUN-20261222-015057-61bcc8` **PASS**, 23 steps on `7fc85e4`. No Java/native/DLL change;
  round15 smoke remains valid for renderer/jar `5ae536f`.
- **Round-22 live hand-back:** tracked live client **PID 17532** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…`: launch row **52.1 fps**, masks
  **1.0000/1.0000**, capture yes; steady FG at t≈36.5 s: rendered1216/presented2163, uplift
  **1.78×**, prepareOk1216/1216, guard released, HUD failures0. `resourcePacks:[]`, clouds
  true/128, configs aligned; vanilla startup atlas sprites1332 flags0 size2048.

## Round 16 addendum (goal round 15 continuation)

- **Full 29-shot relocated calibrated-pack showcase completed → viable owner-review
  candidate.** Pack `RedstonePBR-1.0.0-em1_32-relocated.zip` (`6cff2716…`) installed alone,
  default emission1.0, cloud-pinned all-on vs `pinned-20261221` control. Both arms **29/29
  capture OK, warnings[]**. Mechanism `sprites=1332 labpbr_s=1322/n=1322 flags=3 size=2048²`.
  MAE mean **5.39** (min0.38/max26.02) vs old mislocated pack8.55; mean luma109.69→109.88,
  p99220.48→220.61, luma≥220 2.627→2.664%, all≥245 .0111→.0123% (max.1321%), dark<8
  .423→.364%. Static shots ~0.4–3.2 MAE; moving/animated shots higher from crowd/pan/frame
  timing. Visual review all six paired sheets: Atrium/Forge/Horde/Foundry/Cavern/Vista
  palettes and textures faithful; cyan tile/purple glyph/white path/cyan strips/Foundry
  purple-teal shifts all gone; normal-map relief and subtle glow retained without clipping
  surge. Per-scene one-pass fps:45.5/44.1/58.2/64.6/55.6/60.4 (context only). Doc
  `docs/LABPBR-RELOCATED-PACK-SHOWCASE-20261221.md` + evidence
  `docs/evidence/labpbr-relocated-multiscene-20261221/` (six JSONLs, six paired sheets,
  report, summary). Pack candidate only, not promoted; defaults unchanged. Test pack removed,
  options restored resourcePacks[]; GPU runs/docs only this round (gates remain round15
  unit/smoke pass on code `5ae536f`).
- **Round-16 live hand-back (docs commit `edbbef1`):** tracked client **PID 5340** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **63.3 fps**
  (recovered after sustained load), masks raw/resolved **0.9310/0.9200**, capture yes; steady
  FG at t≈32.0 s: rendered1145/presented2008, uplift **1.75×**, prepareOk1145/1145, guard
  released, HUD failures0. Relocated test pack removed, `resourcePacks:[]`, clouds true/128,
  configs aligned; vanilla startup atlas sprites1332 flags0 size2048.
- **Round-12 live hand-back (docs commit `dbc73da`):** tracked client **PID 11236** (owned 48)
  is live in-world at live-forest max-quality all-on on DLL `02877688…`: launch row **48.6 fps**
  (lower than earlier 60–65 fps rows after sustained pack/showcase load), masks
  **1.0000/1.0000**, capture yes; steady FG at t≈46.7 s: rendered 1746 / presented 3212,
  uplift **1.84×**, prepareOk 1746/1746, guard released, HUD failures 0. Calibrated pack
  removed, `resourcePacks:[]`, clouds true/128, configs aligned; startup log vanilla atlas
  `sprites=1332 labpbr_s=0 labpbr_n=0 flags=0 size=2048x2048`. Code unchanged since round-11
  factory unit pass / round-9 smoke; round 12 added evidence/docs and GPU runs only.

## Round 27 addendum — pack-cloud root cause + `--strip-environment`

- **Residual full-pack slabs/hills root-caused to pack-provided clouds texture.** On a freshly
  reset FrozenAB2 world, removing **only** `assets/minecraft/textures/environment/clouds.png`
  from full `v2full` gives Horde hero single-shot luma142.9, `warnings=[]`, pure sky/no slabs
  (same as clean control/minimal). Removing all14 environment textures also gives clean
  Foundry hero luma140.7, `warnings=[]`, no horizon hills, MAE1.67 vs clean control. The
  benchmark pins `renderClouds:false`, yet a pack-supplied clouds texture renders; renderer
  cloud option handling with pack cloud texture is the open renderer fix.
- **Helper code `f1f0c06`:** added `--strip-environment`, dropping all14
  `assets/minecraft/textures/environment/` entries while keeping full payload; stats adds
  `skippedEnvironmentEntries=14`. Output `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip`,
  8,173,910 B, sha256 `c1d16df8534d0c4f5d7aca20687cd216d01791d9ab8fbd00440a87706616d4ac`,
  entries14419, specularPngs1322, relocatedSidecars2644, nonSentinelAlphaChanged58118;
  payload byte-identical to manual no-env variant. Recommended canonical full-pack command:
  `--factor 0.03125 --relocate-sidecars --strip-environment --json`; minimal payload also
  excludes environment and remains valid. Full unmodified v2full still renders pack clouds
  and is not clean-validated/promotion-ready. New test
  `test_strip_environment_removes_cloud_textures_but_keeps_full_payload`; helper **7 tests
  PASS**; full eval suite **127 tests, 1 skipped, PASS**; factory unit
  `RUN-20261222-023714-df324b` **PASS**, 23 steps on `f1f0c06`. Java/native unchanged since
  round15 smoke PASS. Docs/parity/calibration/evidence summary updated; artifacts
  `noenv-helper-foundry-hero*`, `noenv-manual-horde-hero*`, `noclouds-horde-hero*`.
- **Round-27 live hand-back:** all trial packs removed, factory world reset from template
  (hash OK), `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client
  **PID 3648** (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`:
  launch row **58.1 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈31.6 s:
  rendered1276/presented2271, uplift **1.78×**, prepareOk1276/1276, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 29 addendum — banner-rendering stability trials

- **Banner blackness is non-deterministic across fresh runs.** After resetting to FrozenAB2:
  `ctrlfoundry1` (Foundry-only) rendered banners **colored** (all5 warnings[]); then
  `clean2-20261223` (reset + full29) rendered all29 captures OK/warnings[] but Foundry
  be-pan banners **black** while Vista banners were **colored**. Earlier `cleanctrl` full
  pass had Foundry and Vista black; r20ctrl drifted pass colored. Pack `pr110v3`/noenv arm
  renders colored. Trigger appears transient texture/resource order/cache state independent
  of pack; not yet isolated.
- `clean2` vs canonical pack `pr110v3`: MAE mean5.03 min0.39 max24.87; Foundry be-pan2.20
  (pack colored/control black), Vista pan1.58 (both colored); static heroes Foundry1.15,
  Horde0.99. `clean2` vs earlier `cleanctrl`: mean4.47/min0.53/max27.04, mostly moving
  timing.
- **Baseline candidate remains NOT promotion-ready:** its cleanctrl frames include
  black-banner Foundry/Vista shots, and no fresh full no-pack pass yet has every banner
  colored. Dedicated banner texture/order/cache stability fix + fresh verified recapture are
  required before promotion. Docs/parity/evidence summary updated with
  `bannerstability-*` PNGs/JSONLs. No code/default change this round; GPU runs/docs only.
- **Round-29 live hand-back:** test packs absent, factory world reset from template (hash OK),
  `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client **PID 22952**
  (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`: launch row
  **54.8 fps**, masks **1.0000/0.9920**, capture yes; steady FG at t≈31.7 s:
  rendered1291/presented2293, uplift **1.78×**, prepareOk1291/1291, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 30 addendum — black-banner mechanism narrowed to proxy self-shadowing

- **Proxy/shadow mechanism tests (no pack, Foundry5):** `rt_shadows=0` with default proxies
  rendered banners **colored**, but rows report diagnostic warnings (`settle timeout (TLAS
  never stopped growing)`, `no mask texture available for sampling (rt_shadows off?)`), so
  not a clean gate setting. **`rt_shadows=1` + `DX12_PT_PROXIES=0`:** all5 captures OK,
  **warnings[]**, banners colored, luma `[139.8,111.1,122.5,144.5,83.0]`.
- Strong evidence black banners are **path-trace block-entity proxy boxes self-shadowing
  banners** in the RT sun-shadow pass: the kind-3 proxy AABB coincides with the banner's
  render cell, so shadow rays can hit the banner's own proxy. Disabling RT shadows OR
  proxies colors them. Why default `ctrlfoundry1` colored while `clean2`/`cleanctrl` were
  black is still state-dependent in proxy capture/TLAS timing, not fully isolated.
- Fix direction: exclude banners/block-entity proxies from shadow visibility or bias shadow
  rays to avoid self-hits inside inflated proxy AABB, then recapture clean no-pack baseline
  and verify every banner colored. Defaults/proxy capture unchanged this round; docs/
  parity/baseline caution/evidence updated (`bannerstability-shadows0-*`,
  `bannerstability-noproxy-*`, summary). No code/default change; GPU runs/docs only.
- **Round-30 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 3916** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…`: launch row **58.3 fps**, masks
  raw/resolved **0.8540/0.8450** (lower after sustained GPU test load; no gate failure),
  capture yes; steady FG at t≈31.3 s: rendered1257/presented2227, uplift **1.77×**,
  prepareOk1257/1257, guard released, HUD failures0; vanilla startup atlas sprites1332
  flags0 size2048.

## Round 31 addendum — banner-only proxy exclusion experiment insufficient, reverted

- Tested an uncommitted Java fix in `PathTraceEntityCapture`: exclude `BannerBlockEntity`
  from kind-3 proxy capture by default (`DX12_PT_BANNER_PROXIES=1` rollback) + unit test +
  exclusion log. Isolated Java build **BUILD SUCCESSFUL** (197 tests), temporary jar
  `345670cac…` deployed. `bannerfix2` single be-pan and `bannerfix3` full Foundry5 rendered
  banners colored, warnings[], log `banner proxy excluded: …BannerBlockEntity`.
- **But fresh full29 `clean3-20261223` with same jar:** all29 captures OK/warnings[] and
  exclusion logged, yet Foundry be-pan banners still **black**. clean3 vs pack pr110v3 MAE
  mean5.66/min0.65/max19.25; Foundry hero1.96, Horde0.84, Vista static0.65/0.73. Excluding
  only banner proxies is insufficient/unreliable; other proxy kinds or native shadow
  bias/state matter. Clean colored control remains rt_shadows=1 + DX12_PT_PROXIES=0 (all5
  warnings[]).
- **Reverted experiment; no code merged.** Main clean at `fd58c18`; rebuilt via worker
  `lead-r15` and deployed jar back to **`0f6c7468eefd7923`** (3,033,254 B). Evidence
  `bannerstability-clean3-bannerfix-foundry-black.png`,
  `bannerstability-bannerfix3-foundry-colored.png`,
  `bannerstability-clean3-foundry.jsonl`, updated summary/doc/parity. Next direction: native
  shadow-ray bias/self-proxy fix or broader proxy policy, not a banner-only Java filter.
- **Round-31 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 17576** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…` with restored jar `0f6c7468…`: launch row
  **57.4 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈31.6 s:
  rendered1252/presented2212, uplift **1.77×**, prepareOk1252/1252, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 32 addendum — block-entity proxies opt-in fix + proxy-fix baseline candidate

- **Fix integrated (`8f7c1be`):** `PathTraceEntityCapture.captureBlockEntities` now returns
  zero unless `DX12_PT_BLOCK_ENTITY_PROXIES=1`; all kind-3 block-entity AABB proxies are
  off by default (entity/particle/held-item proxies unchanged). Banner-only exclusion was
  insufficient; disabling all block-entity proxies removed the self/neighbour proxy shadow
  hits. New test `blockEntityProxiesAreOptInToAvoidBannerSelfShadowing`; worker `lead-r15`
  Java **BUILD SUCCESSFUL**, **197 tests**; packaged/deployed jar **3,033,353 B**
  sha prefix **`9f97ad9072f150a3`** (DLL unchanged `02877688…`).
- **Clean-world verification:** `nobeproxy-foundry` Foundry5 fresh reset all5 warnings[],
  banners colored, log blockEntities=0. `clean4-20261223` fresh reset full29 no-pack:
  **29/29 captures OK, 29/29 warnings[]**, blockEntities=0, particles still proxied up to64;
  Foundry be-pan and Vista banners **colored**, Horde pure sky/no slabs. clean4 vs canonical
  pack `pr110v3`: MAE mean6.03/min0.61/max17.04, mean luma109.75→109.96, static heroes
  ~1.0 (Atrium0.47–0.89 vs clean2, Foundry hero1.07, Horde0.85, Vista0.62/0.84). Trade-off:
  removes flat block-entity proxies from path-trace TLAS all-ray approximation; native
  shadow-ray self-hit fix preferable long-term. Rollback env restores old boxes/banner risk.
  Doc `docs/BANNER-PROXY-OPTIN-FIX-20261222.md`; evidence `clean4-proxyoff-*` under PR folder.
- **New proxy-fix baseline candidate** `docs/evidence/showcase-baseline-proxyfix-20261222-candidate/`:
  clean4 rows/hero PNGs, image envelope **14,682 B**; gate self-check `--tag-prefix
  clean4-20261223 --image-health` exit0 **PASS**, 29/29/29 shots, **245 checks, 0 failures**.
  Supersedes black-banner `showcase-baseline-clean-20261222-candidate` (kept historical);
  original v1 baseline/gate defaults untouched pending owner approval. Doc
  `docs/SHOWCASE-BASELINE-PROXYFIX-CANDIDATE-20261222.md`.
- **Gates:** factory unit `RUN-20261222-033128-40747b` **PASS** 23 steps; smoke
  `RUN-20261222-033215-a5ac51` **PASS** 10 checks: **198.0 fps** (−7.0%), masks raw
  **0.310** (+0.8%), resolved **0.304** (+0.5%), packaged jar same `9f97ad90…`; no gate
  failures.
- **Round-32 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 26200** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…` with fixed jar `9f97ad90…`: launch row
  **62.6 fps**, masks raw/resolved **1.0000/0.9920**, capture yes; steady FG at t≈32.1 s:
  rendered1308/presented2340, uplift **1.79×**, prepareOk1308/1308, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 33 addendum — canonical pack on proxy-fix jar: clean visuals, one transient settle warning

- Canonical `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip` on fixed jar `9f97ad90…`
  (block-entity proxies default off), fresh-reset clean-world full29 vs `clean4` no-pack:
  all29 captures OK, **28/29 warnings empty**; one **`settle timeout (TLAS never stopped
  growing)`** on moving Horde `crimson-herd-pan` (capture ok). No black banners; Foundry/Vista
  banners colored; proxies log `entities=0 blockEntities=0 heldItems=0 particles=64 boxes=64`.
- MAE mean**4.84** / min0.64 / max21.21 vs clean4: Atrium1.15/0.68/8.57/1.31/2.08; Forge
  1.46/3.27/9.61/2.74/2.04; Horde0.64/9.84/15.17/3.85/6.65; Foundry0.94/1.06/1.51/6.87/1.76;
  Cavern1.02/1.23/0.71/7.89/21.21; Vista7.38/1.03/17.91/0.77. Mean luma109.75→109.75,
  p99220.52→220.56, all≥245 .0082→.0060% (max shot.0994%), dark<8 .3034→.3905% (max3.0748%).
  One-pass fps Atrium44.5/Forge44.4/Horde52.6/Foundry60.1/Cavern56.4/Vista57.9.
- The moving-Horde TLAS settle warning means this pack run cannot be called warnings[]-clean
  (earlier pr110v3 run was warnings[] with old jar); doesn't invalidate clean visuals or
  no-pack `clean4` baseline candidate (29/29 warnings[]). Evidence `pr110fix-full-*.jsonl`
  six, updated summary/doc/parity. No code/default change this round; GPU runs/docs only.
- **Round-33 live hand-back:** test pack removed, factory world reset from template (hash OK),
  `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client **PID 2264**
  (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…` with fixed jar
  `9f97ad90…`: launch row **63.2 fps**, masks raw/resolved **0.9630/0.9510**, capture yes;
  steady FG at t≈31.4 s: rendered1263/presented2236, uplift **1.77×**, prepareOk1263/1263,
  guard released, HUD failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 34 addendum — Horde settle warning transient, pack retry clean

- Canonical `noenv-v3` + fixed jar `9f97ad90…`, fresh reset, focused Horde full5
  (`pr110fix2-20261223-horde`): **all5 captures OK, warnings[]**, luma
  `[142.6,92.8,107.3,121.8,59.9]` vs cleanctrl `[142.9,92.6,107.3,121.4,59.5]`, hero MAE0.91
  (moving4.63–16.12 timing). The single moving `crimson-herd-pan` TLAS settle warning from
  the full pass did not reproduce; treat as transient, not a stable pack defect. Pack visuals
  and no-pack `clean4` proxy-fix baseline candidate unaffected. Evidence
  `pr110fix-horde-retry.jsonl`, updated summary; PR110 doc section13 note.
- **Round-34 live hand-back:** test pack removed, world reset from template (hash OK),
  `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client **PID 9540**
  (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…` with fixed jar
  `9f97ad90…`: launch row **57.9 fps**, masks **1.0000/1.0000**, capture yes; steady FG at
  t≈32.1 s: rendered1241/presented2196, uplift **1.77×**, prepareOk1241/1241, guard released,
  HUD failures0; vanilla startup atlas sprites1332 flags0 size2048. No code/default change;
  GPU runs/docs only.

## Round 35 addendum — parallel capture corruption persists with hud_native=0

- Two-client parallel Vista quality job with **`hud_native=0`** (native HUD callback off,
  vanilla HUD), `amd_fg=1`: 8 rows capture OK/warnings[], static frames visually valid, but
  `vista-moving-pan-fg` still **corrupt in both slots**: i1 blurred icon/image-like frame
  (luma151.0), i2 blurred cyan slabs + icon overlay (luma150.5), slot MAE67.28. So parallel
  corruption is not native-HUD-only; persists FG on/off and HUD native on/off. Likely
  swapchain/present-dump or GPU concurrency state. Evidence `q-nohud-vista-*` JSONLs/corrupt
  PNGs under `docs/evidence/two-client-probe-20261222/`, updated summary, doc
  `TWO-CLIENT-PARALLEL-PROBE-20261222.md`, parity row. Parallel lane remains diagnostic-only;
  serial captures trusted. No code/default change this round; GPU runs/docs only.
- **Round-35 live hand-back:** factory world reset from template (hash OK) before relaunch.
  A leftover PrismLauncher console for `DX12-26.4-factory-p2` from our parallel probe was
  untracked/blocking preflight; it had no javaw child and exited cleanly after graceful
  CloseMainWindow requests (no game process killed). Relaunch succeeded. Tracked live client
  **PID 15516** (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…`
  with fixed jar `9f97ad90…`: launch row **64.5 fps**, masks **1.0000/1.0000**, capture yes;
  steady FG at t≈31.4 s: rendered1246/presented2214, uplift **1.78×**, prepareOk1246/1246,
  guard released, HUD failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 36 addendum — two-client parallel capture fixed by 45-frame settle window

- **Root cause:** parallel slots skipped serial FPS phase and entered `P_CAPTURE` on the
  first post-warm-up frame, present-dumping a not-yet-settled swapchain/texture/RR/FG state
  under concurrent presentation -> blurred/icon/garbage frames despite capture.ok/warnings[].
- **Fix (`0d530ba`):** `Dx12BenchEntrypoint` sets `captureStartFrame = frames +
  PARALLEL_CAPTURE_SETTLE_FRAMES` (**45**) for parallel slots and `tickCapture` waits until
  that frame before capture. New pure test `parallelCaptureWaitsForPresentedFrameSettleWindow`;
  worker `lead-r15` Java **BUILD SUCCESSFUL**, **198 tests**; final jar **3,033,425 B** sha
  prefix **`586987907251f7bf`**. Bench-only Java change; serial matrix path/default visuals
  unchanged; parallel remains quality-only (no fps claims) with moving timing variation.
- **Verification:** focused Vista intermediate jar: 8 rows warnings[], moving-pan valid frames
  191.3/189.7 MAE13.62; **full six-scene two-client quality** `q-settle-20261223-*`:
  **58/58 rows capture OK, all warnings[]**, max slot luma gap6.24, no blurred/icon
  corruption; worst pairs (Foundry lamp-flyover, Cavern pan) visually inspected both valid.
  Final jar focused Vista: warnings[], avenue178.0/178.2 MAE6.24, rings184.2/184.4 MAE0.99,
  moving pan190.0/190.6 MAE5.69, wing159.8/159.7 MAE1.06. Evidence `q-settle-*` JSONLs
  (12), clean PNGs, stats under two-client-probe folder; doc
  `docs/PARALLEL-CAPTURE-SETTLE-FIX-20261222.md`, updated probe doc summary/parity.
- **Gates:** factory unit `RUN-20261222-040555-762c38` **PASS** 23 steps; smoke
  `RUN-20261222-040652-c3b9b9` **PASS** 10 checks: **219.2 fps (+2.9%)**, maskRaw **0.309**
  (+0.5%), maskResolved **0.304** (+0.6%), packaged jar same `58698790…`; no gate failures.
  Leftover p2 PrismLauncher console from the parallel probe closed cleanly via CloseMainWindow
  (no javaw/unowned kill).
- **Round-36 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 26508** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…` with final jar `58698790…`: launch row
  **53.6 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈32.5 s:
  rendered1305/presented2331, uplift **1.79×**, prepareOk1305/1305, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 37 addendum — correction to parallel "all58 valid"; stale p2 copy + fresh rebuild

- **Correction:** round36's all58-valid claim was overstated. Re-inspecting every slot image
  found round36 passes still had **slot2 wrong block palettes** (Atrium purple/green
  ornaments instead of teal/gold columns; Vista wing purple floor instead of cyan) with
  capture.ok/warnings[]. These were valid-shaped frames with wrong textures, not the earlier
  blurred/icon present-dump garbage (which the45-frame settle fixed).
- **Cause/fix (`ae15206`):** old existing `DX12-26.4-factory-p2` copy carried stale
  instance-side state; bench refreshed only mods/dll/save. `scripts/bench.ps1`
  `New-InstanceCopy` now closes the harness-owned p2 wrapper, removes/recreates the slot
  fresh from the primary every run, and robocopy-mirrors FrozenAB2 excluding
  `session.lock`. `q-freshp2b` focused Vista with rebuilt slot: wing160.4/160.4 MAE0.86,
  rings MAE0.77, avenue5.30, pan8.19, warnings[].
- **Final fresh-rebuild full `q-settle5` (final jar58698790):** 58/58 captures OK,
  **57/58 warnings[]** (one transient Horde i1 crimson-lava-night settle timeout), mean slot
  MAE4.74; Atrium hero120.84/120.75 MAE0.97, Forge hero54.28/54.20 MAE0.84, Horde hero
  140.17/140.23 MAE0.97, Foundry hero139.59/139.70 MAE0.84, Cavern hero95.97/95.82 MAE1.36,
  Vista rings184.37/184.71 MAE0.83. Most wrong-palette Atrium frames fixed by fresh slot.
  **Residual:** Vista wing in full run still differed in i2 palette (159.91 vs136.30
  MAE16.38) despite matching when focused; likely animated/world-state timing in sequential
  suite, not fully isolated. Parallel remains diagnostic/quality-only, not claimed fully
  clean; `fix-parallel-capture` reopened pending. Evidence `q-settle5-*` JSONLs/stats and
  correction PNGs under two-client-probe folder; docs corrected.
- **Gates:** round36 Java fix gates still valid (unit PASS23, smoke PASS10, 219.2fps +2.9%,
  masks .309/.304, jar58698790). Round37 bench.ps1 parallel-only path changed and syntax-
  parsed; serial factory lanes not rerun this round. No native/default visual change.
- **Round-37 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 23484** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…` with jar `58698790…`: launch row
  **63.2 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈31.4 s:
  rendered1265/presented2246, uplift **1.78×**, prepareOk1265/1265, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 38 addendum — sequence probe clean; wait for exiting slot javaw

- `q-seq` fresh reset, final jar `58698790…`, rebuilt slots, **Cavern then Vista**: both jobs
  passed warnings[]; Cavern hero95.8/95.9 MAE0.93, tunnel77.0/77.0 MAE1.18, pan76.8/76.9
  MAE3.41; Vista avenue178.2/178.3 MAE3.12, rings184.3/184.4 MAE0.58, moving pan
  190.7/190.9 MAE8.64, **wing159.8/159.8 MAE0.86**. Purple Vista wing in q-settle5 is
  intermittent, not deterministic from preceding Cavern.
- Hardened `New-InstanceCopy` (`f34eb0f`): after closing p2 launcher wrapper it waits up
  to8 s for previous slot javaw to exit before deleting/copying slot dir (force-stops only
  exact harness-owned slot process at deadline), preventing half-updated save/texture
  state. Script syntax parsed. Parallel remains diagnostic/quality-only, not claimed fully
  clean pending repeated full passes; serial matrix unaffected. Evidence `q-seq-*` JSONLs/
  summary/doc/parity.
- **Round-38 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 17084** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…` with jar `58698790…`: launch row
  **55.5 fps**, masks raw/resolved **0.9990/0.9540**, capture yes; steady FG at t≈31.4 s:
  rendered1202/presented2112, uplift **1.76×**, prepareOk1202/1202, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048. No Java/native change this
  round; bench.ps1 parallel path only, gates from round36 remain valid.

## Round 39 addendum — exit-wait hardened full two-client pass clean

- `q-settle6-20261223-*`, fresh reset, final jar `58698790…`, exit-wait hardened rebuild:
  **58/58 captures OK, all 58 warnings[]** (transient Horde settle warning did not appear).
  **Max slot luma gap1.54**, **mean slot MAE4.07**, max MAE21.72 (Cavern moving pan; both
  visually inspected valid same-scene frames, slight camera timing).
- Heroes: Atrium120.79/120.90 MAE0.93; Forge54.26/54.39 MAE1.06; Horde140.28/139.98
  MAE0.79; Foundry139.62/139.72 MAE0.90; Cavern95.99/95.86 MAE1.20; Vista rings184.37/184.56
  MAE0.96; **Vista wing159.84/159.72 MAE0.99** (same cyan palette; purple frame did not
  reproduce); Vista moving pan191.01/191.47 MAE1.53. Residual intermittent palette
  divergence from q-settle5 did not reproduce after exit-wait hardening. Parallel remains
  quality-only (no fps/mask gating) with moving timing; serial matrix unchanged/trusted.
  Evidence `q-settle6-*`12 JSONLs, stats, Vista wing PNGs, updated summary/docs/parity.
- **Round-39 live hand-back:** world reset from template (hash OK), `resourcePacks:[]`, clouds
  true/128, configs aligned. Tracked live client **PID 22460** (owned48) is in-world at
  live-forest max-quality all-on on DLL `02877688…` with jar `58698790…`: launch row
  **62.9 fps**, masks **1.0000/1.0000**, capture yes; steady FG at t≈31.6 s:
  rendered1239/presented2199, uplift **1.77×**, prepareOk1239/1239, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048. No Java/native change this
  round; gates from round36 remain valid.

## Round 40 addendum — owner decision brief consolidated

- Added `docs/OWNER-DECISION-BRIEF-20261222.md`: approval queue with evidence links for
  (1) proxy-fix baseline candidate promotion, (2) canonical relocated+1/32 `noenv-v3` pack
  channel, (3) exposure0.8 look, (4) rigid-mesh ABI branch. Geometry row in parity matrix
  updated: branch `rigid-mesh-perf` is ahead5/behind main90 from merge-base `00743e4`, adds
  ABI export `dx12RtPathTraceSetRigidMeshes` and entity-box semantics changes; owner ABI
  approval + fresh rebase/verification required; not merged, default stays proxy cubes.
- No code/GPU change this round; goal remains active with open priorities in brief section5
  (native banner proxy shadow bias, cloud option with pack textures, PR1.1.0 material
  channel decode, NRC deadband blockers, full-primary coverage/HDR). Main unchanged except
  docs; live playable client from round39 left running.

## Round 41 addendum — current-main gates revalidated after parallel bench changes

- Re-ran factory gates on main containing the Java settle fix plus bench slot-rebuild/
  exit-wait changes (`bench.ps1`), so gates now cover the post-round36 harness state:
  unit **`RUN-20261222-050117-bb635f` PASS 23 steps**; smoke
  **`RUN-20261222-050205-5f0793` PASS 10 checks** — **207.1 fps (−2.8%)**, maskRaw **0.314**
  (+2.1%), maskResolved **0.306** (+1.1%), packaged jar **3,033,425 B sha
  `586987907251f7bf`**, `CHECK RESULT: PASS`. No regression/gate failures; minor fps/mask
  variation vs round36 smoke (219.2 fps/.309/.304) is run noise, masks remain within gate.
- No code change this round. **Round-41 live hand-back:** world reset from FrozenAB2
  template (hash OK), `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live
  client **PID 28596** (owned48) is in-world at live-forest max-quality all-on on DLL
  `02877688…` with jar `58698790…`: launch row **62.6 fps**, masks **1.0000/1.0000**,
  capture yes; steady FG at t≈31.4 s: rendered1255/presented2231, uplift **1.78×**,
  prepareOk1255/1255, guard released, HUD failures0; vanilla startup atlas sprites1332
  flags0 size2048.

## Round 42 addendum — second hardened parallel pass not clean; stability remains open

- Re-ran full hardened two-client quality (`q-settle7`, final jar58698790, fresh reset):
  58/58 captures OK, but **5 Horde warnings** `settle timeout (TLAS never stopped growing)`
  (i1 crimson-herd-pan; i1/i2 crimson-balcony-dolly and crimson-lava-night; captures ok).
  Max slot luma gap7.84, mean slot MAE5.74.
- Vista wing stayed clean159.78/159.72 MAE0.98, rings0.60, pan5.67; Atrium/Forge/Foundry/
  Horde heroes MAE0.90–1.23. But Cavern i2 was darker in reflection83.87/76.03 MAE23.86 and
  tunnel77.04/72.14 MAE15.69 (similar to earlier q-settle2 outlier), Foundry flyover MAE
  24.49 timing. No blurred/icon/wrong-palette frames observed.
- Interpretation: original capture corruption defects remain fixed, but parallel lane has
  **intermittent TLAS settle warnings and slot lighting/history divergence**; q-settle6
  alone was not proof of full stability. Keep parallel diagnostic/quality-only; serial
  matrix remains trusted. `fix-parallel-capture` reopened pending. Evidence `q-settle7-*`
  12 JSONLs + stats under two-client-probe; summary/doc/parity updated.
- **Round-42 live hand-back:** world reset from FrozenAB2 template (hash OK),
  `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live client **PID 9440**
  (owned48) is in-world at live-forest max-quality all-on on DLL `02877688…` with jar
  `58698790…`: launch row **60.0 fps**, masks **1.0000/1.0000**, capture yes; steady FG at
  t≈31.4 s: rendered1190/presented2097, uplift **1.76×**, prepareOk1190/1190, guard
  released, HUD failures0; vanilla startup atlas sprites1332 flags0 size2048. No code
  change this round; round41 gates remain valid.

## Round 43 addendum — canonical noenv-v3 pack full29 clean on final hardened main

- Canonical `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip` on final hardened main
  (jar58698790, fresh reset FrozenAB2, full serial showcase `pr110final-20261223-*`):
  **all29 captures OK, all29 warnings[]** — no Horde settle warning this run; proxies log
  `entities=0 blockEntities=0 heldItems=0 particles=64 boxes=64`.
- Pair vs `clean4` no-pack control: MAE mean**5.17**/min0.59/max22.40 (max moving Vista
  pan timing); per scene Atrium1.13/0.59/6.05/1.37/2.21; Forge1.19/2.88/5.13/9.77/1.71;
  Horde0.69/11.78/13.60/5.42/3.31; Foundry1.11/2.37/9.84/4.33/7.74; Cavern0.87/1.05/0.73/
  9.44/14.71; Vista7.07/0.68/22.40/0.78. Static heroes ≤1.19 except Vista avenue moving.
  Mean luma109.75→110.00; p99220.52→220.52; all≥245 mean **0.0082→0.0082%** (pack max
  shot0.1274%); dark<8 .3034→.2847%. One-pass fps Atrium41.8/Forge43.7/Horde51.4/
  Foundry60.8/Cavern56.3/Vista62.4. Banners colored/no pack clouds; strongest canonical
  pack evidence to date, owner channel approval still pending.
- Evidence `pr110final-full-*.jsonl` six under PR evidence folder, updated summary,
  PR110 doc section14, parity Materials row, owner brief section2 refreshed.
- **Round-43 live hand-back:** test pack removed, options restored, world reset from
  template (hash OK), `resourcePacks:[]`, clouds true/128, configs aligned. Tracked live
  client **PID 6672** (owned48) is in-world at live-forest max-quality all-on on DLL
  `02877688…` with jar58698790: launch row **56.5 fps**, masks raw/resolved
  **1.0000/0.9990**, capture yes; steady FG at t≈31.4 s: rendered1266/presented2248, uplift
  **1.78×**, prepareOk1266/1266, guard released, HUD failures0; vanilla startup atlas
  sprites1332 flags0 size2048. No code change; round41 gates remain valid.

## Round 44 addendum — LabPBR channel decode audit (documentation only)

- Added `docs/LABPBR-CHANNEL-DECODE-GAP-20261222.md` from code inspection of
  `rt_path_trace.hlsl`: consumed `_s.R` smoothness→roughness, `_s.G` F0/metal,
  `_s.A` emissive (t14 derived atlas preferred), `_n.RG` normal relief with reconstructed Z
  and35% blend cap. **Unused gaps:** `LabPbrTexel.porosity` filled for B≤64/255
  (`B*255/64`), SSS>64 dropped, and `.porosity`/`.ao` appear only in struct/init/assignment
  — no shading term consumes them; `_n.B` AO decoded but unused; height/parallax `_n.A` not
  decoded. Emission visually exercised via clean pack renders but no raw per-channel probe
  sweep yet.
- Parity Materials row and owner brief section2 updated with this candid material-
  completeness status. No code, defaults, or GPU runs this round; live playable client
  from round43 remains running, world/profile unchanged, round41 gates remain valid.

## Round 45 addendum — LabPBR channel distribution measured offline

- Measured canonical `noenv-v3` sidecars (1323 `_n`, 1323 `_s`, 552,000 px each, 0 decode
  failures): normal-map B material AO mean0.9594, p10.8471, p501.0; 34.08% pixels<0.99,
  6.37%<0.80, ≤0.50 only0.01%; per-block mean0.141/0.955/1.0 (min/median/max), 76/1323
  block sidecars mean<0.90; darkest `sga_n`0.141 (particle, must not map to terrain),
  bee_nest_top.834, chiseled_nether_bricks.846, etc.
- Specular B: 82.49% texels B≤64 porosity domain, **17.51% (96,661 px) B>64 SSS domain
  currently dropped to porosity0**; B p90113. So SSS is material-completeness relevant,
  not niche; AO diffuse multiply would be modest average attenuation but crevice-visible
  and needs GPU A/B plus terrain-only mapping. Stats in PR evidence summary key
  `labpbr_channel_distribution_round45`; audit doc expanded.
- Offline analysis only; no code/default/GPU change. Live playable client PID6672 remains
  running, world/profile unchanged, round41 gates remain valid. Goal active; material
  shading gaps remain open.

## Round 46 addendum — LabPBR material-AO shading experiment reverted

- Tested consuming decoded `_n.B` AO as diffuse albedo multiplier in
  `ApplyLabPbrTextures` (`albedo *= saturate(texel.ao)` after normal apply, metal F0 and
  emission construction). Isolated `build-rust` succeeded (~19 s), experimental DLL 3,871,744 B
  sha`2ab8acb6…`, jar3,032,353 B sha`9e2e475b…`.
- Focused canonical pack A/B Atrium5+Foundry5: all10 new rows passed warnings[]; old/new
  luma mostly within run noise (Atrium hero123.04→123.20, Foundry hero140.49→140.44,
  be-pan122.64→121.69); static MAE0.57–2.63, moving timing higher. No ground truth or clear
  measurable win; changing default all-on look not justified. **Reverted, not merged.**
- Rebuilding reverted source produced a different native hash (`8aa49890…` vs canonical
  `02877688…`), so the rebuild was not kept. Restored known-good canonical jar
  `58698790…` + DLL `02877688…` to factory, default instance and `renderer/out`; live
  logs verified. Evidence `aoexperiment-{atrium,foundry}.jsonl`, summary key
  `labpbr_ao_shading_experiment_round46`, doc
  `docs/LABPBR-AO-SHADING-EXPERIMENT-20261222.md`, parity row. Material gaps (AO
  terrain-only mapping/validation, SSS>64 real term, height) remain open.
- **Round-46 live hand-back:** canonical pack removed/options restored; world reset from
  template hash OK, resourcePacks[], clouds true/128, configs aligned. Tracked live client
  **PID 23800** (owned48) in-world live-forest all-on with restored jar58698790/DLL02877688:
  launch row**56.6 fps**, masks**1.0000/1.0000**, capture yes; steady FG t≈31.4 s:
  rendered1193/presented2099, uplift**1.76×**, prepareOk1193/1193, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048. No main code change; round41
  gates remain valid for canonical restored artifact.

## Round 47 addendum — real MC26.4 cloudStatus pin fixes benchmark clouds with full pack

- **Defect found:** `scripts/bench.ps1` pinned only legacy `renderClouds:"false"` plus
  `cloudRange:64`; MC26.4 `Options` actually reads `cloudStatus` (`OFF/FAST/FANCY`). Clouds
  were never pinned off, so packs bundling `textures/environment/clouds.png` rendered cloud
  slabs/horizon hills in benchmark captures. Earlier attribution to a renderer option bug
  was wrong; `--strip-environment` was a workaround.
- **Fix:** cloud pin now saves/writes **`cloudStatus:"false"`** along with legacy keys;
  restore removes `cloudStatus` if originally absent via new `Remove-KeyFile`, or restores
  the saved value. Syntax parsed; no renderer/Java/default visual change.
- **Verification:** full calibrated pack `em1_32-relocated-v2full.zip` (8,200,725 B,
  environment textures retained) on Horde5 fresh reset serial: all5 captures OK;
  `crimson-hero` image **pure sky/no clouds/slabs/hills**, luma142.6/92.6/107.5/121.7/59.5
  matching noenv clean142.6/92.8/107.3/121.8/59.9. First3 Horde shots warned `settle
  timeout (TLAS never stopped growing)` (full payload settle budget concern); balcony/
  lava-night warnings[]. Options after smoke restored original renderClouds:true/
  cloudRange:128, **no residual cloudStatus key**.
- **Gates with fixed bench:** unit `RUN-20261222-053507-8dc617` **PASS23**; smoke retry
  `RUN-20261222-053840-7d192f` **PASS10** — **217.9 fps (+2.3%)**, maskRaw **.303(−1.5%)**,
  maskResolved **.300(−0.8%)**, jar3,033,425 B sha`2de6fab26073735d` (same canonical
  embedded DLL02877688; jar metadata hash differs preserved deterministic build58698790),
  CHECK PASS. First smoke attempt failed transient `guard.world_install` exit3221225786
  before retry passed.
- Evidence `cloudfix-v2full-horde.jsonl`, `cloudfix-v2full-horde-hero-pure-sky.png`, summary
  key `cloud_status_pin_fix_round47`; new doc `docs/CLOUD-OPTION-PIN-FIX-20261222.md`,
  parity Materials row/owner brief updated. `noenv-v3` remains validated canonical vector;
  full pack clouds under enabled game option are expected game behaviour.
- **Round-47 live hand-back:** deploy initially picked the freshly rebuilt non-canonical
  cargo DLL (`e8556818…`) for the live client; restored known-good canonical DLL
  `02877688…` / jar `58698790…` to factory, default instance and both deploy candidates
  (`renderer/out/dx12_mc.dll`, `renderer/target/release/redstone_native.dll`) then
  relaunched. Pack removed/options restored; world reset template hash OK,
  resourcePacks[], clouds true/128, no residual cloudStatus, configs aligned. Tracked live
  client **PID 4104** (owned48) in-world live-forest all-on with canonical artifacts: launch
  row **64.2 fps**, masks **1.0000/1.0000**, capture yes; steady FG t≈31.5 s:
  rendered1233/presented2180, uplift **1.77×**, prepareOk1233/1233, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0 size2048.

## Round 48 addendum — fresh clean5 baseline showcase under corrected cloudStatus pin

- Fresh-reset no-pack full29 serial (`clean5-20261223-*`) on final hardened canonical
  artifacts under the **fixed real `cloudStatus` pin**: **29/29 captures OK, 29/29
  warnings[]**; Foundry/Vista banners colored, Horde pure sky/no slabs; proxies
  `blockEntities=0`, particles proxied. One-pass fps means Atrium43.8/Forge45.0/Horde53.8/
  Foundry59.5/Cavern56.6/Vista63.5.
- Vs prior clean4: MAE mean6.01/min0.40/max26.02 (moving timing dominates); static heroes
  Atrium0.57, Forge1.04, Horde0.58, Foundry0.87, Cavern0.84, Vista static0.78/0.75.
- **New candidate** `docs/evidence/showcase-baseline-clean5-20261222-candidate/`: six rows,
  six hero PNGs, envelope **14,694 B**; gate self-check `--tag-prefix clean5-20261223
  --image-health` exit0 **PASS**, expected/checked/unique29/29/29, **245 checks/0
  failures**. Supersedes proxyfix clean4 candidate (envelope14,682B, legacy cloud pin) and
  older black-banner candidate; original v1/gate defaults untouched pending owner approval.
  Doc `docs/SHOWCASE-BASELINE-CLEAN5-CANDIDATE-20261222.md`, owner brief section1 updated.
- No code change this round; round47 gates remain valid for fixed bench (unit PASS23,
  smoke retry PASS10 217.9fps +2.3%, masks.303/.300). World/profile restored and live client
  relaunched after the showcase. **Round-48 live hand-back:** world reset from template
  (hash OK), resourcePacks[], clouds true/128, no cloudStatus residue, configs aligned;
  tracked live client **PID 11172** (owned48) in-world live-forest all-on with canonical
  jar58698790/DLL02877688: launch row **56.7 fps**, masks raw/resolved **1.0000/0.9990**,
  capture yes; steady FG t≈31.6 s: rendered1278/presented2279, uplift **1.78×**,
  prepareOk1278/1278, guard released, HUD failures0; vanilla startup atlas sprites1332
  flags0 size2048.

## Round 49 addendum — handoff audit refreshed; goal remains active

- Re-read active goal (`goal-d08a7b90…`, phase active, roundsStarted48 at start): objective
  not complete; parity gaps remain. Refreshed owner brief bottom "Current stable handoff"
  from outdated round39/main8b56e6d to current **main d54a094**, canonical jar58698790/DLL
  02877688, fixed cloudStatus pin (`78e1c3b`), clean5 candidate + pr110final pack evidence,
  round47 gates and live PID11172 metrics. Corrected parallel status in brief: capture
  corruption fixed, q-settle6 clean but q-settle7 not clean -> diagnostic-only.
- Repo clean/pushed; no code or GPU work this round. Live playable client PID11172
  (owned48) still running in-world with canonical artifacts, factory world reset hash OK,
  no test pack, resourcePacks[], clouds true/128, no cloudStatus residue, profile aligned.
- Remaining work is either owner-gated (clean5 baseline promotion, canonical pack channel,
  exposure0.8 look, rigid-mesh ABI) or open engineering gaps (full-payload settle budget,
  parallel residual, material AO/SSS/height shading, native banner proxy restore, NRC
  deadband blockers, full-primary coverage/HDR). Goal kept active; not marked complete.

## Round 50 addendum — parity matrix snapshot refreshed to current handoff

- Updated `docs/PARITY-GAP-MATRIX-2026-12-21.md` intro: original snapshot main2836777
  retained as provenance; current handoff snapshot **main1521389** (docs tip; code includes
  cloudStatus pin78e1c3b and clean5 evidence df5da8b). Added prepared-but-not-promoted clean5
  candidate summary (29/29 warnings[], envelope14,694B, gate PASS245 checks0fail; supersedes
  clean4 proxy-fix candidate captured under broken legacy pin) and canonical noenv-v3 pack
  pr110final clean full29 MAE5.17 evidence; original v1 baseline/gate defaults pending owner.
- Documentation only; no code/default/GPU change. Live playable client PID11172 (owned48)
  remains running, canonical jar58698790/DLL02877688, world/profile unchanged, gates from
  round47 remain valid. Goal active; not complete.

## Round 51 addendum — full v2full Horde retry: pure sky, 4/5 warnings empty

- Retried full calibrated `em1_32-relocated-v2full.zip` (environment textures retained) on
  Horde5 fresh reset under corrected cloudStatus pin, tag `cloudfix2-20261223-horde`:
  all5 captures OK; luma142.9/92.5/107.4/121.5/59.9, hero pure sky/no clouds/slabs.
  **Only crimson-crowd-sweep** warned `settle timeout (TLAS never stopped growing)`; hero,
  herd-pan, balcony-dolly, lava-night warnings[]. First cloudfix run had warnings on
  hero/herd-pan/crowd-sweep, so full-payload settle warning is intermittent/scene-timing,
  separate from cloud rendering. Canonical noenv-v3 (`pr110final`, all29 warnings[])
  remains recommended clean capture vector. Evidence
  `cloudfix2-v2full-horde-retry.jsonl`, updated summary, cloud doc note.
- **Round-51 live hand-back:** pack removed/options restored, world reset template hash OK,
  resourcePacks[], clouds true/128, no cloudStatus residue, configs aligned. Tracked live
  client **PID 17524** (owned48) in-world live-forest all-on with canonical jar58698790/DLL
  02877688: launch row **61.5 fps**, masks **1.0000/1.0000**, capture yes; steady FG
  t≈31.8 s: rendered1262/presented2243, uplift **1.78×**, prepareOk1262/1262, guard
  released, HUD failures0; vanilla startup atlas sprites1332 flags0 size2048. No code
  change; round47 gates remain valid.

## Round 52 addendum — Horde settle warning attributed to legacy built-count settle, not payload

- ZIP diff check: `RedstonePBR-1.1.0-em1_32-relocated-v2full.zip` (14,433 entries) and
  `…noenv-v3.zip` (14,419 entries) contain **identical files except the14 environment
  textures** (zero changed common entries). Therefore the Horde settle warning difference
  between cloudfix/retry and noenv runs is **not a payload-size/loading penalty**; earlier
  "full-payload settle budget" attribution corrected in summary, cloud doc, owner brief,
  parity row.
- Actual mechanism from `Dx12BenchEntrypoint`: legacy settle waits for built count to stop
  changing for >600 frames, otherwise warns `settle timeout (TLAS never stopped growing)`.
  Animated Horde mobs/particles can keep built count changing; warning is intermittent
  (hero/herd-pan/crowd-sweep first retry, only crowd-sweep second retry; also q-settle7),
  separate from GPU corruption/cloud rendering. Stable-settle protocol could quantify it
  in a future run; default bench behavior unchanged.
- Documentation/evidence summary only; no code/GPU change. Live client PID17524 (owned48)
  remains running canonical jar58698790/DLL02877688, world/profile unchanged, round47 gates
  valid. Goal remains active; not complete.

## Round 53 addendum — offline eval tests and clean5 gate rechecked green

- Offline eval test suite on current main via `python -m unittest discover -s eval/tests -q`:
  **Ran127 tests in40.5s, OK (skipped1)**, exit0. (`python -m pytest` unavailable in the
  system Python — "No module named pytest"; not a test failure.)
- Re-ran clean5 candidate gate self-check
  `eval/showcase_gate.py --baseline docs/evidence/showcase-baseline-clean5-20261222-candidate --current bench --rows perf --tag-prefix clean5-20261223 --image-health --json`:
  exit0 **PASS**, expected/checked/unique29/29/29, 245 checks/0 failures.
- Owner brief bottom refreshed to current main `a0e4942` and these rechecks. No code/default/
  GPU change; live client PID17524 (owned48) unchanged, canonical jar58698790/DLL02877688,
  round47 factory gates remain valid. Goal active; not complete.

## Round 54 addendum — regression tests lock the real cloudStatus pin

- Added `eval/tests/test_bench_cloud_pin.py` (3 tests) guarding the round47 fix:
  save/write list includes `cloudStatus` alongside legacy `renderClouds`/`cloudRange`,
  `cloudStatus:'false'` is pinned, null-saved keys are removed via `Remove-KeyFile` while
  existing values are restored, and the live `.eval/launch_playable.py` helper uses
  `-NoCloudPin` so play never inherits the benchmark pin.
- Targeted run: **3 tests OK**; full offline suite:
  **Ran130 tests in40.9s, OK (skipped1)**, exit0.
- Test-only change; no runtime/default/GPU change. Live client PID17524 (owned48) remains
  running canonical jar58698790/DLL02877688; round47 factory gates remain valid. Goal
  active; parity not complete.

## Round 55 addendum — invalid manual StableSettle invocation discarded; live restored

- Tried invoking the saved Horde bench argv directly with `-StableSettle` outside the eval
  runner. It exited2 before launch (deploy could not see the selected DLL/child environment;
  no rows/captures produced). This is an **invalid harness-env invocation, not renderer or
  StableSettle evidence**; no StableSettle conclusion is drawn. A proper future test should
  use a suite/job through `evalctl`/`Runner` with its child environment.
- Pack removed/options restored immediately, world reset FrozenAB2 template hash OK,
  resourcePacks[], clouds true/128, no cloudStatus residue, configs aligned. Canonical
  artifacts unchanged jar58698790/DLL02877688. Tracked live client **PID 9012** (owned48)
  in-world live-forest all-on: launch row **61.5 fps**, masks **1.0000/1.0000**, capture
  yes; steady FG t≈32.5 s: rendered1238/presented2188, uplift **1.77×**, prepareOk1238/1238,
  guard released, HUD failures0; vanilla startup atlas sprites1332 flags0 size2048.
- No code/docs outside this note changed; round54 tests130 OK/1 skipped and round47 gates
  remain valid. Goal active; not complete.

## Round 56 addendum — user intent reset; first live test of FINAL branch pack zip

- After the independent council review, resumed goal with user-focused direction: test the
  actual final resource-pack archive from the user's separate worktree, reconcile with
  current main, demonstrate visible PBR benefit without asking the user to referee internal
  candidates. Details `docs/FINAL-PACK-LIVE-TEST-20261222.md`.
- **Final archive tested live for the first time:** branch `feat/redstone-pbr-1.1` commit
  `64adcaf` (ahead1/behind main47), `.agents/worktrees/dsh-95668fda-c3de/dist/RedstonePBR-1.1.0.zip`
  8,202,794 B sha256 `a466b0ea…`, 14,433 entries, sidecars relocated under
  `textures/labpbr/block` (2,644), all14 environment textures retained. Raw archive
  installed on main9325617 canonical jar58698790/DLL02877688, fresh reset, focused serial
  Atrium5+Foundry5 (`finalzip-20261223-*`): both jobs passed, **10/10 captures OK,
  warnings[]**, startup `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3
  size=2048x2048 _s.emissiveTexels=67014 _s.alpha255=0`.
- **Raw final zip is not acceptable as-is:** Atrium highlights clip badly — hero luma126.2
  p99253.3 all≥245 **1.1313%**, glass-vault p99254.0/1.2947%, ember-apse p99254.1/2.2193%,
  with blown chandelier/lamps and white flame-like streaks on walls/floor. Foundry be-pan
  shows **black banners again** (warnings[], dark<8 1.443%, others≤.108%); hero luma142.0
  p99220.5. Raw zip must not ship as-is.
- **Integration check:** `git merge-tree --write-tree main feat/redstone-pbr-1.1` exit0
  clean tree `b3a446d8…`. Branch renderer/Java differences vs current main are only four
  feature files; branch adds `_s.B` porosity→roughness nudge (+0.08·porosity·(1−roughness)),
  SSS>64 diffuse sun wrap (wrap0.10·sss), `_n.A` height decode and height-gated AO
  (`ao+0.10·height·(1−ao)`) attenuating local block-light diffuse and primary diffuse
  indirect only; no parallax; emission formula unchanged (`*4.0`), so branch shading alone
  will not fix raw zip clipping. Evidence archived under
  `docs/evidence/redstone-pbr-1.1-final-zip-20261222/` including branch-vs-main shader diff.
- **Next:** merge/rebase branch onto a current-main integration worktree, build/tests,
  calibrate final archive emission (e.g. helper1/32 on this final zip) and diagnose banner
  blackness under final pack, run full29 + visual before/after. Lead-owned; no user
  technical approval needed for internal test vector.
- **Round-56 live hand-back:** final zip removed/options restored, world reset template
  hash OK, resourcePacks[], clouds true/128, no cloudStatus residue, configs aligned.
  Canonical jar58698790/DLL02877688 unchanged. Tracked live client **PID 17960** (owned48)
  in-world live-forest all-on: launch row **50.9 fps**, masks **1.0000/1.0000**, capture
  yes; latest FG line guard released, prepareOk1262/1262, prepareFail0, HUD failures0
  (uplift1.45× at t≈46.7 s was below earlier runs'1.77–1.79×; noted, not a gate failure);
  vanilla startup atlas sprites1332 flags0.

## Round 57 addendum — PBR branch merged/built in isolated worktree; calibration works, banners still intermittent

- Integration worktree `.agents/worktrees/pbr11-merge`, branch `integration/pbr11-merge`
  commit **67c5e79** (clean merge of main b0ff8b7 + feat/redstone-pbr-1.1 64adcaf). Isolated
  worker pbr11: Java BUILD SUCCESSFUL **217 tests**; Rust build success DLL3,880,960B
  sha`51ffd7c4…`; `redstone-rt` CPU tests **241 passed/0 failed/15 ignored**;
  `redstone-shaders` **48 passed/0 failed**. Packaged merged jar3,040,248B sha`2ed1313f…`.
- **Merged + raw final zip (`mergedraw`):** 10/10 captures OK/warnings[]; Atrium clipping
  persists/worse hero all≥245 **1.3707%**, glass-vault1.3783%, ember-apse2.3632%;
  Foundry hero142.9 p99221.6; be-pan banners visibly **COLORED** (dark<8.536%).
  Branch shading does not fix raw emission clipping.
- **Final archive calibrated itself:** fixed helper `--factor 0.03125` on branch
  `dist/RedstonePBR-1.1.0.zip` → `.eval/packs/RedstonePBR-1.1.0-final-em1_32.zip` 8,200,643B
  sha`7aeef1c9…`; 1,322 specular PNGs scaled, 58,118 non-sentinel alpha values changed,
  493,818 zero-alpha preserved, relocation0.
- **Merged + calibrated final zip (`mergedcal`):** 10/10 captures OK/warnings[];
  **clipping fixed** Atrium hero luma123.2 p99234.1 all≥245 **0.0%** dark0%; glass-vault
  .0028%, ember-apse .066%; Foundry hero140.5 p99219.5 all≥245 **0%**. **BUT Foundry
  be-pan banners BLACK again** (dark<8 **1.433%**, warnings[]) despite colored raw run just
  before → banner blackness nondeterministic under merged/full final pack, not fixed by
  calibration. Release blocker remains.
- Evidence copied under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/` (mergedraw/m
  ergedcal JSONLs, colored raw be-pan, black calibrated be-pan, fixed Atrium hero);
  `FINAL-PACK-LIVE-TEST-20261222.md` updated. Integration branch **not merged to main yet**;
  default/canonical runtime untouched.
- **Round-57 live hand-back:** canonical jar58698790/DLL02877688 restored to factory from
  preserved known-good copy; final pack removed/options restored, world reset template hash
  OK, resourcePacks[], clouds true/128, configs aligned. Tracked live client **PID 26836**
  (owned48) in-world live-forest all-on: launch row **38.4 fps** (low after heavy test
  churn; no gate claim), masks **1.0000/1.0000**, capture yes; steady FG t≈36.7 s:
  rendered1173/presented2066, uplift **1.76×**, prepareOk1173/1173, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0. Main advanced only docs/evidence.

## Round 58 addendum — banner blackness nondeterministic even with ALL path-trace proxies off

- **Same config repeat:** merged build (jar2ed1313f/DLL51ffd7c4) + calibrated final zip,
  fresh Foundry5 `mergedcal2`: 5/5 captures OK/warnings[], hero140.5 p99 219.5, be-pan luma
  122.4 dark<8 **.541%**, banners **COLORED**. Earlier `mergedcal` same build/pack had be-pan
  dark<8 **1.433%**, banners **BLACK**. Nondeterminism confirmed within identical config.
- **All proxies off:** exported `DX12_PT_PROXIES=0`; log shows `[rt-path-trace] entity
  proxies disabled by DX12_PT_PROXIES=0 (proxy-off control)`. Same merged/calibrated
  Foundry5 `proxyoff`: 5/5 captures OK/warnings[], hero140.4 p99 219.5, but be-pan luma121.5
  dark<8 **1.446%**, banners **BLACK** visually. Therefore black banners are **not caused by
  proxy self-shadow/TLAS boxes** of any kind; earlier proxy correlations were coincidental.
- Black-run banner pixels near pure-zero RGB (equal channels); colored run patterned cloth.
  Logs show `entity_banner` / `entity_banner_pattern` pipelines COMPILE OK and
  banner_patterns atlas created, no visible errors. Next isolation: `rt_path_trace=0` vs
  `rt_shadows=0` under merged calibrated pack to identify subsystem flipping banner output
  black. Release blocker remains; merged branch not merged to main.
- Evidence copied under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/` (`mergedcal2-*`,
  `proxyoff-*`, updated summary); FINAL-PACK-LIVE-TEST updated. Canonical main/runtime
  unchanged.
- **Round-58 live hand-back:** canonical jar58698790/DLL02877688 restored to factory from
  preserved copy; merged calibrated pack removed/options restored; world reset template hash
  OK, resourcePacks[], clouds true/128, configs aligned (alignment typo `rt_reflections` from
  restore script removed; rtx_reflections=1 retained). Tracked live client **PID 20140**
  (owned48) in-world live-forest all-on: launch row **53.1 fps**, masks **1.0000/1.0000**,
  capture yes; latest FG at t≈66.9 s: rendered1982/presented2844, uplift **1.43×**
  (below earlier 1.76–1.79× runs; noted, prepareOk1982/1982, guard released, HUD failures0);
  vanilla startup atlas sprites1332 flags0. No code change on main; docs/evidence only.

## Round 59 addendum — path-trace-off isolation stalled; aborted and live restored

- Deployed merged build51ffd7c4 jar2ed1313f + calibrated final zip for diagnostic suite
  `diag-nopathtrace` (`rt_path_trace=0` with other all-on flags including NRC still on) and
  `diag-noshadows` (`rt_shadows=0`). First variant captured only `foundry-hero` (no banners
  visible), then stalled with job still running; no further artifacts. Cancelled job; no
  banner-colour evidence obtained. The path-trace-off mixed all-on combination is not a
  valid clean diagnostic as launched; next attempt should toggle a subsystem with its
  dependent flags consistently (path_trace=0 with NRC/path-dependent flags off; shadows=0
  alone in a separate job).
- **Round-59 live hand-back:** canonical jar58698790/DLL02877688 restored to factory from
  preserved known-good copy; calibrated final pack removed/options restored; world reset
  template hash OK, resourcePacks[], clouds true/128, configs aligned (no rt_reflections
  typo). Tracked live client **PID 24200** (owned48) in-world live-forest all-on: launch
  row **46.7 fps**, masks raw/resolved **0.9990/0.9500**, capture yes; steady FG t≈36.5 s:
  rendered1217/presented2154, uplift **1.77×**, prepareOk1217/1217, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0. Main unchanged except docs; gates
  remain those from round47; merged integration branch still isolated, banner blocker open.

## Round 60 addendum — RT shadows OFF colours banners; black defect tied to RT shadow pass/mask, not proxies

- Merged build51ffd7c4/jar2ed1313f + calibrated final zip, fresh Foundry5 with
  **`rt_shadows=0`** (`diag-noshadows2`, fresh job id because cancelled-suite state held old
  id): 5/5 captures OK; every row emits expected diagnostic warnings `settle timeout (TLAS
  never stopped growing)` + `no mask texture available for sampling (rt_shadows off?)` ->
  not shippable. Images: hero140.4, be-pan luma121.4 dark<8 **.509%**, **all five banners
  visibly COLORED**; no black instance.
- Combined with rounds58–59: black banners occur only with `rt_shadows=1`, alternate across
  identical runs, and persist with ALL path-trace proxies disabled (`DX12_PT_PROXIES=0`).
  Therefore black banners are tied to the **RT sun-shadow pass/mask interaction with banner
  cloth**, not proxy boxes, emission calibration, or missing textures. Next investigate RT
  shadow visibility/mask handling for block-entity/entity-banner pixels (and why it flips
  nondeterministically); shadows-off is diagnostic only.
- Evidence copied under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`
  (`noshadows-foundry.jsonl`, colored be-pan PNG, summary key
  `round60_shadows_off_isolation`); FINAL-PACK-LIVE-TEST updated.
- **Round-60 live hand-back:** canonical jar58698790/DLL02877688 restored to factory from
  preserved copy; calibrated pack removed/options restored; world reset template hash OK,
  resourcePacks[], clouds true/128, configs aligned. Tracked live client **PID 23360**
  (owned48) in-world live-forest all-on: launch row **50.7 fps**, masks raw/resolved
  **0.9990/0.9900**, capture yes; steady FG t≈36.6 s: rendered1226/presented2180, uplift
  **1.78×**, prepareOk1226/1226, guard released, HUD failures0; vanilla startup atlas
  sprites1332 flags0. Main advanced docs/evidence only; merged branch still isolated.

## Round 61 addendum — RT shadow-mask inspection points to depth/normal reconstruction on banner pixels

- Code inspection (no code change, no GPU run): `rt_sun_cone_shadow.hlsl` reconstructs world
  position P from depth, requires geometry neighbours, derives normal from central depth
  differences `cross(Pu-Pd, Pr-Pl)`, flips toward camera, offsets ray origin by
  `normalOffset+0.05*(1-nDotL)`, and traces opaque sun-cone rays; writes visibility mask.
- With all path-trace proxies disabled, banner geometry is not a proxy TLAS instance; the
  remaining suspect is the **shadow mask value on banner pixels** from depth/normal
  reconstruction (thin vertical cloth in front of deep background can yield a bogus
  normal/origin), or depth content/ordering at mask dispatch time flipping between runs.
  Candidate experiments: treat depth-discontinuity/tiny-normal silhouette pixels as
  unshadowed; raise/clamp grazing bias; verify mask dispatch ordering vs banner depth commit.
  Hypothesis only, not claimed fixed.
- Docs updated (`FINAL-PACK-LIVE-TEST-20261222.md`); main unchanged; canonical runtime/PID
  23360 from round60 remain running, merged branch isolated, banner blocker open.

## Round 62 addendum — mask hypothesis narrowed; legacy mask skipped when path tracer owns lighting

- Follow-up code read: `Dx12RtShadowDriver` line965 `pathTraceOn=getRtPathTrace()==1`;
  lines1027–1036 state legacy sun-cone mask is dispatched only when `!pathTraceOn` and not
  at all when the DXR path tracer owns lighting. Thus the round61 mask-depth hypothesis
  cannot alone explain black banners in our `rt_path_trace=1` runs unless another guide/
  mask path is involved. No code changed on that hypothesis.
- `rt_shadows=1` opens `Dx12RtScene.enabled` (chunk geometry uploads/TLAS); `rt_shadows=0`
  disables the RT shadow scene more broadly, so round60's colour difference could come from
  RT scene/BLAS capture, guide/denoiser input, or another `rt_shadows=1` consumer—not
  necessarily the legacy mask shader. Next: trace every `rt_shadows`/`Dx12RtScene.enabled`
  consumer touching banners/block-entity pixels or path-trace guides; seek a diagnostic
  with shadows on but RT scene upload stubbed. Hypothesis not confirmed.
- Docs only; main unchanged, canonical runtime/live PID23360 remain, merged branch isolated,
  banner release blocker open.

## Round 63 addendum — refined suspect: path-trace preview coverage / raster-carrier fallback on banners

- `Dx12RtShadowDriver` lines1130–1186: with `rt_path_trace=1`, the DXR path tracer owns the
  complete lighting route and its preview composite writes final world colour (hybrid
  composite skipped). `rt_shadows=0` disables the driver/RT scene entirely (line2172 plain
  rendering), so round60's colored result was plain raster, not just shadows-off.
- After the block-entity proxy opt-in fix the path tracer has no banner geometry in its
  proxy TLAS; banners must come from the raster-carrier fallback / uncovered-pixel handling
  in the path preview composite. A nondeterministic coverage/guide-state flip (treating
  banner pixels as path-covered with black radiance instead of falling back to raster)
  would produce pure-zero banner cloth while terrain is normal. Hypothesis, not confirmed.
- This fits more evidence than the legacy mask idea: mask skipped with pathTraceOn; all
  proxies disabled didn't help since banner geometry absent either way; pack calibration
  only shifts timing; rt_shadows0 bypasses path preview. Next: clean hybrid/plain
  (`rt_path_trace=0` with NRC/path-dependent flags off) repeated Foundry be-pan vs path
  trace on; then inspect/fix native preview composite uncovered fallback for banner pixels.
- Docs only; main unchanged; live PID23360 canonical remains; merged branch isolated,
  banner release blocker open.

## Round 64 addendum — NRC path bridge off gave two consecutive colored banner runs, causation unproven

- Merged build51ffd7c4/jar2ed1313f + calibrated final zip, env `DX12_NRC_PATH_BRIDGE=0`,
  fresh-reset Foundry5 twice (`nrcbridgeoff`, `nrcbridgeoff2`): log confirms `rt_nrc
  effective=off on path-traced frames: NRC inactive or disabled by DX12_NRC_PATH_BRIDGE=0
  (hybrid NRC is unaffected)`. Both runs 5/5 captures OK/warnings[]; hero140.5/140.4,
  be-pan luma122.2/122.1 dark<8 **.535%/.531%**, banners visually **COLORED** both times.
  Bridge-enabled identical runs earlier alternated colored/black.
- **Code caveat:** `nrc_gi.hlsl` bridge delta is bounded to ±4% of the pixel's own
  display-linear value and zero on black, so the NRC correction cannot itself turn colored
  cloth pure zero. Disabling the bridge may only change workload/timing/state triggering the
  flip. Suggestive, not proof; do not ship env workaround. Need more bridge-off repeats and
  bridge-on controls before attributing cause.
- Evidence copied under `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`
  (`nrcbridgeoff*` JSONLs, colored be-pan PNG, summary key `round64_nrc_bridge_off`);
  FINAL-PACK doc updated. Main docs only; merged branch still isolated, blocker open.
- **Round-64 live hand-back (after correcting a restore-order slip):** first relaunch read
  leftover rt_shadows=0 from previous diagnostic because config alignment ran after launch
  and options inherited job pins; stopped it, restored options backup + config rt_shadows=1
  **before** relaunch. Final verified effective row rt_shadows=1, resourcePacks[], options
  renderClouds true/cloudRange128/no cloudStatus, canonical jar58698790/DLL02877688,
  world hash OK. Tracked live client **PID 27420** (owned48) in-world live-forest all-on:
  launch row **53.7 fps**, masks **1.0000/1.0000**, capture yes; steady FG t≈31.6 s:
  rendered1157/presented2035, uplift **1.76×**, prepareOk1157/1157, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0.

## Round 65 addendum — refined suspect: carrier copy timing/hazard for banner pixels

- `Dx12RtShadowDriver` lines1037–1038,1075–1076,1767–1784: with rt_shadows1 driver copies
  world color into colorCopy; path-trace-on skips rtx_sky so sceneTex/sceneView=colorCopyView
  passed as pf.sceneColorCopyView. Java preview composite loads SceneColor (carrier copy);
  guided modulation off => outColor=sceneLinear and lerp(sceneLinear,outColor,coverage) is
  exactly sceneLinear plus additive emission. If colorCopy lacks/blackens banner pixels, the
  preview outputs black cloth despite live raster target colored.
- Fits evidence: driver only with rt_shadows1; plain raster colored; proxies irrelevant;
  pack calibration changes timing only; NRC-bridge-off changed workload/timing and two runs
  colored while NRC correction itself bounded ±4%. Working hypothesis: copy
  timing/synchronization hazard omits stale/zero banner/block-entity draws from colorCopy
  (or copy runs before those draws commit). Next: dump/compare colorCopy carrier on black vs
  colored run, or move/repeat copy after entity draws with proper barriers; inspect line1038
  ordering relative to block-entity/entity submission. Unconfirmed, no code change.
- Docs only; main unchanged, canonical runtime/live PID27420 remain, merged branch isolated,
  banner blocker open.

## Round 72 addendum — guided modulation ON still dark banners + pink ghost artifacts (negative)

- Merged build+calibrated final zip, env DX12_PT_GUIDED_MODULATION=1, fresh Foundry5
  `guidedon`: log confirms guided modulation opt-in path signals raw RR bypassed. 5/5 captures
  OK warnings[]; hero139.0 p99219.5 all>=245 0 dark<8 0; be-pan luma124.4 p99220.2 dark<8
  **0.0%** yet be-pan image visibly shows banners **BLACK**; ambient fill lifts near-zero
  cloth above dark<8 threshold so metric no longer reliable for banners under guided mode.
  Lamp flyover shows pink flame/smoke ghost artifacts near top. Negative: guided-on doesn't
  fix dark banners and adds ghosting. Env only, no code/default change. Evidence guidedon
  JSONL+be-pan PNG, summary key round72_guided_modulation_on; FINAL-PACK updated.
- **Round-72 live hand-back:** canonical jar58698790/DLL02877688 restored from preserved copy;
  calibrated pack removed/options restored & config aligned prelaunch; world reset hash OK,
  resourcePacks[], clouds true/128 no cloudStatus; launch effective rt_shadows=1. Tracked live
  client **PID 14328** (owned48) live-forest all-on: launch row **48.7 fps**, masks
  raw/resolved **0.9020/0.8980** (below 1.0 this launch; noted, capture yes), steady FG
  t≈31.5 s: rendered1127/presented1981, uplift **1.76×**, prepareOk1127/1127, guard
  released, HUD failures0; vanilla startup atlas1332 flags0. Main docs/evidence only; merged
  branch isolated67c5e79, blocker open.

## Round 67 addendum — late carrier-refresh experiment negative (1 coloured / 2 black), reverted

- Uncommitted integration-worktree experiment: repeat dx12CopyTextureToTexture(color→colorCopy)
  immediately before tryPathTrace consumes sceneCopy. Java worker pbr11 build success
  experimental jar35e799744a7f242a; no native change.
- Calibrated final zip + merged shading, fresh Foundry5 three times: refresh1 be-pan luma122.4
  dark<8.545% banners COLORED; refresh2 luma121.7 dark1.436% banners BLACK; refresh3
  luma121.5 dark1.437% banners BLACK; all warnings[]. Late refresh did NOT stabilize.
  Either live color target is already black at banner pixels while driver active, or
  copy/resource-state hazard affects both copies. Experiment reverted; integration worktree
  clean at67c5e79, not merged. Evidence refresh{1,2,3} JSONLs + colored/black be-pan PNGs,
  summary key round67_late_carrier_refresh_experiment; FINAL-PACK doc updated.
- **Round-67 live hand-back:** canonical jar58698790/DLL02877688 restored to factory from
  preserved copy; pack removed/options restored & verified pre-launch, config aligned;
  world reset hash OK, resourcePacks[], clouds true/128 no cloudStatus. Tracked live client
  **PID 9972** (owned48) in-world live-forest all-on: launch row **52.9 fps**, masks
  **1.0000/1.0000**, capture yes, effective row rt_shadows=1 verified; steady FG t≈36.4 s:
  rendered1274/presented2278, uplift **1.79×**, prepareOk1274/1274, guard released, HUD
  failures0; vanilla startup atlas sprites1332 flags0. Main docs/evidence only; banner
  blocker open.

## Round 68 addendum — descriptor/copy state inspection; no merged code change

- Java `Dx12ShaderPackRenderer.pushDescriptors` lines1296–1380: no Java descriptor cache;
  scratch arrays filled per call handed synchronously to native `dx12PushDescriptors`;
  `invalidate()` releases pipelines/views/intermediates only. Native `state.rs` 7665–7745
  rebuilds typed bindings per call and forwards. No obvious stale Java scratch suspect.
- Native `gpu` copy `cmd.rs` 2338–2399 transitions source CopySource/destination CopyDest,
  records CopyTextureRegion, returns both Common; missing barrier not obvious at call site.
  State-tracker mismatch or draw/pipeline state leak from driver full-screen passes remains
  possible but unproven.
- Round67 negative late-copy test narrows: either live world-colour target already has
  black/dark banner draws while driver active, or both copy attempts hit same resource-state
  hazard. Next diagnostic: read back/dump live colour target banner region just before
  carrier copy on a black run, and/or write preview tonemap to separate target so live carrier
  is not overwritten frame-to-frame. No code merged; main docs only; canonical runtime/live
  PID9972 from round67 remain, merged branch isolated at67c5e79, banner blocker open.

## Round 69 addendum — clean rt_path_trace=0 hybrid colours banners (legacy profile diagnostic only)

- Merged build+DLL51ffd7c4 jar2ed1313f + calibrated final zip, fresh Foundry5 `hybridclean`
  with rt_shadows=1, rt_path_trace=0, rt_nrc=0, rt_denoise=0, rt_hand_denoise=0, amd_fg=0,
  rtx_lights=0, rtx_sky=0, rtx_reflections=0, rt_lighting=0: 5/5 captures OK warnings[];
  hero136.9, be-pan luma112.7 dark<8 11.21%. **Diagnostic only:** legacy hybrid profile
  produces severe black RT-shadow blobs/black roof regions and captures vanilla hotbar
  (FG off); not shippable quality.
- Diagnostic value: with rt_shadows=1 driver/RT scene active but path-trace preview off, all
  five banners visibly COLORED. So black banners specifically require path-trace preview
  route, not generic rt_shadows/driver active; with round67 negative late refresh defect is
  narrowed to path-trace preview/carrier handling. Evidence hybridclean JSONL + PNG, summary
  key round69_clean_hybrid_path_off; FINAL-PACK updated.
- **Round-69 live hand-back:** canonical jar58698790/DLL02877688 restored from preserved copy;
  calibrated pack removed/options restored & config aligned pre-launch; world reset hash OK,
  resourcePacks[], clouds true/128 no cloudStatus; launch log effective row rt_shadows=1
  (other all-on flags aligned). Tracked live client **PID 13404** (owned48) live-forest all-on:
  launch row **51.1 fps**, masks raw/resolved **1.0000/0.9940**, capture yes; steady FG
  t≈33.0 s: rendered1152/presented2027, uplift **1.76×**, prepareOk1152/1152, guard released,
  HUD failures0; vanilla startup atlas sprites1332 flags0. Main docs/evidence only; merged
  branch isolated at67c5e79, banner blocker open.

## Round 70 addendum — path preview writes back into live colour; self-sustaining black hypothesis

- Synthesized invariants: hybrid path_trace=0 rt_shadows=1 colored; plain raster rt_shadows=0
  colored; path preview rt_path_trace=1 alternates. Guided-off preview returns carrier exactly
  plus positive emission; history clamp cannot zero; late same-list color→colorCopy refresh
  before preview still black 2/3. Remaining consistent explanation: preview tonemap Pass2
  overwrites live world-colour target (`Dx12PathTracePass.run` writes `color`), and on a black
  run writes black/missing banner carrier into that target; result persists into next raster
  frame's colour target, so corruption may be self-sustaining across frames rather than the
  original raster draw.
- Testable prediction: separate preview tonemap output target (or read back carrier/emission/
  history before Pass2) should leave live raster target colored across repeats; dumping
  colorCopy immediately after line1038 on a black run should show whether already black.
  Needs debug readback/separate-target instrumentation. No code changed/merged; hypothesis
  unconfirmed. Main docs only; canonical runtime/live PID13404 from round69 remain; merged
  branch isolated67c5e79; banner blocker open.

## Round 71 addendum — existing texture-dump instrumentation found; guided-off preview leaves material shading out of final carrier

- Existing native diagnostic `Dx12Native.dx12DumpTextureToFile(texHandle,tag)` writes full
  texture to `dx12_dump_<tag>.bmp` (work dir) + ASCII thumbnail; `dx12ReadbackTexturePixels`
  gives 3x3 samples. Can env-gate dump of colorCopy after line1038 and/or live color before
  preview writeback on black runs without new native exports. Not instrumented yet.
- **Parity caveat:** default guided preview has GUIDED_MODULATION OFF (default/comment
  lines124–125; modulated path earlier judged to ghost). COMPOSITE_PS then outColor=sceneLinear
  (raster carrier) and lerp(carrier,carrier,coverage) is no-op; only additive primary
  emission changes final colour. So merged branch LabPBR shading (porosity roughness, SSS
  wrap, height AO) feeds path-trace signals not visibly applied to default guided-off final
  carrier; only emission alters shipped look. Even with banners fixed, visible material gain
  needs validated guided-modulation/full-primary route, not just more decoding. No default
  changed. Docs only; live PID13404 canonical unchanged; merged branch isolated, blockers open.

## Round 66 addendum — Stage-C history ruled out; black is upstream in colorCopy carrier

- Code read `Dx12PathTracePass.COMPOSITE_HISTORY_PS` lines505–517/1926–1962: history is
  clamped to [current*0.75−0.02, current*1.25+0.02] and blended0.65 when pose/size/frame
  continuous; with black history and coloured current result ≈0.8375*current−0.013, at most
  ~16% darkening, never zero; discontinuous poses bypass history. So Stage-C history cannot
  produce pure-zero banners.
- Preview guided-mod-off uses current=sceneLinear carrier exactly; therefore black cloth
  must already exist in raster carrier colorCopy (or the copy into the path pass) on black
  runs. Problem is upstream of preview composite/history; focus line1038
  dx12CopyTextureToTexture(color→colorCopy) ordering, resource state/barriers for color
  target, and whether banner/block-entity draws are committed at copy time.
- Docs only; main unchanged, canonical runtime/live PID27420 remain, merged branch isolated,
  banner blocker open.

## Round 73 addendum — texture dump/readback APIs are intentional native stubs; instrumentation attempt produced no files

- Added uncommitted env-gated (DX12_DUMP_CARRIER_EVERY) dumps after color->colorCopy in integration worktree calling Dx12Native.dx12DumpTextureToFile on live color and colorCopy; worker pbr11 Java BUILD SUCCESSFUL experimental jar175c73e178d867b5. Merged build+calibrated final zip fresh Foundry5 carrierdump: 5/5 captures OK warnings[], hero140.5, be-pan luma122.5 dark<8.54% colored this run.
- No dx12_dump_carrier_*.bmp appeared anywhere in workspace/user profile. Native renderer/crates/native/src/exports/w3.rs lines96-107: dx12DumpTextureToFile is an INTENTIONAL STUB returning Ok without writing; dx12ReadbackTexturePixels lines122-129 is also a stub. Round71 assumption that these APIs were usable was wrong. Instrumentation reverted; worktree clean67c5e79. A real diagnostic needs implementing a native texture readback/dump export or another readback path.
- **Round-73 live hand-back:** canonical jar58698790/DLL02877688 restored from preserved copy; calibrated pack removed/options restored & config aligned prelaunch; world reset hash OK, resourcePacks[], clouds true/128 no cloudStatus; launch effective rt_shadows=1. Tracked live client **PID 4676** (owned48) live-forest all-on: launch row **62.2 fps**, masks raw/resolved **0.9990/0.9910**, capture yes; steady FG t≈31.5 s: rendered1206/presented2123, uplift **1.76x**, prepareOk1206/1206, guard released, HUD failures0; vanilla startup atlas1332 flags0. Main docs/evidence only; merged branch isolated, blockers open.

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
