# NRC closed-gate deadband long-warm-up run r8 (2026-12-21)

Status: **run executed; analyzer verdict FAIL (6 pass, 13 fail, 1 inconclusive).** The
deadband candidate C is **not validated** and remains opt-in only; no default was changed.
Evidence: `docs/evidence/nrc-deadband-long-r8-20261221/` (manifest, report JSON/TXT, three
bench JSONLs, per-arm `dll-diag.log` and `latest.log`).

## What ran

`scripts/nrc-deadband-ab.ps1 -Execute -RunId r8 -TimeoutSec 1800` executed the serial
A→B→C arms using `eval/scenarios/nrc-deadband-long.json` on the current build:

- Forest pose `[130.65,66.0,-484.32,-104.1,38.7]`, 2560×1440, all-on profile (FG off),
  path trace + NRC, `nrc_res_div=1`, LOD off, `-StableSettle -GpuTiming`.
- 4000-frame warm-up per arm + ~900 sampled frames; stable settle reached on every arm
  (protocol.settle pass), DLL `02877688…` on every arm, cloud pin active.
- A: control full-grid inference every frame; B: cadence16 exact-zero only;
  C: cadence16 + maxGate 0.02 deadband.

## Evaluator fixes made while running r8

The driver completed all three bench launches but its post-run analyzer invocation crashed;
these eval bugs were fixed on main with tests (`eval/tests/test_nrc_deadband.py` now 39 tests;
full eval suite **119 tests, 1 skipped, PASS**):

1. `eval/nrc_deadband.py` and `scripts/nrc-deadband-ab.ps1` invoked/printed
   `analyze --manifest <path>`, but the analyzer takes the manifest as a **positional**
   argument. Both now use `analyze <path>`.
2. The analyzer treated every `[dx12-nrc-gi] frame N:` line as mechanism evidence,
   including Rust provider startup notices ("promoted ... buffers") and the initial
   1715×964 pre-resize frames. Those produced `conflicting diag evidence lines` and a
   `TypeError` sorting `None` with ints. Startup lines are now ignored for mechanism/geometry
   checks; final-window lines with guides/provider counters are deduplicated and checked.
3. `eval/scenarios/nrc-deadband-long.json` carried `"hdr":1` in its embedded profile, which
   the Java scenario runner reports as `unknown profile key 'hdr' ignored`. Removed; HDR
   already comes from the shipped/live config. (r8 rows were recorded before this fix and
   still carry that warning.)

These fixes made the report readable; they did not change the r8 measurements or verdict.

## r8 analyzer verdict: FAIL

Passing gates: arms present for A/B/C; identical pose/profile/effectiveConfig; stable settle
reached on all arms; mechanism.A (82 final-window evidence lines, no cadence/threshold/provider
skip); mechanism.C (cadence 16, maxGate 0.02, 85 counter lines matched, gate crossing at frame
660); timing.arm_B_informational.

Failures / inconclusive:

- **Build comparability (harness):** `jarSha256` differs on every arm
  (A `222c821e…`, B `f26af59a…`, C `01905bdb…`) although `jarName` and `dllSha256` are identical.
  `deploy-dx12-26.4.ps1` repacks `redstonerender-1.6-ourDLL.jar` on each bench launch (even with
  `-NoBuild`), so zip-entry timestamps change the file hash. Cross-arm code identity cannot be
  proven by this hash until packaging is deterministic or a content-normalized jar digest is
  recorded.
- **Scene streaming / geometry:** `geometry.match` fails (A `captureDelta.tris=-4`); every arm
  reports tiny scene-upload/triangle changes during warm-up, sampling and/or capture
  (`dTris` ±4–48, uploads 140 KB–3 MB). `fpsValid=false` and fps window timed out after
  641/763/780 frames despite ~4906–5070 total frames; raw `fpsRendered` 79.6/94.8/97.4 is
  **not accepted** timing evidence.
- **Timing (raw only, warnings invalidate acceptance):** GPU frame mean/p50
  A 8.19/8.07 ms, B 8.17/8.06 ms, C 7.88/7.95 ms; `nrc_update` mean/p50
  A 1.58/1.56 ms, B 1.68/1.68 ms, C 1.49/1.59 ms. Analyzer: B `nrc_update` mean regressed
  **+6.0%** (>5% limit); candidate C `nrc_update` mean reduction only **5.84%** (required 25%),
  p50 **−2.0%** (regressed), GPU p50 reduction **1.47%** (required 2%). This is **not** the
  expected ≥25% NRC cost win.
- **Mechanism:** A passes, C passes; **B fails** at frame 4740: closed gate but
  `targets=full-grid` where sampled-only was expected (+1 more).
- **Training/convergence:** all three fail. Held-out early→late medians: A 0.3221→0.2274
  (−29.4%) but late-tail rise **4.20×** (>1.25 limit); B 0.3362→0.2201 (−34.5%) with tail rise
  **2.88×**; C 0.2769→0.2314 (−16.4%) with tail rise 0.67× but non-finite `rel_l1_train=nan`
  in native metrics (+3 more). Long-run convergence/stability is not demonstrated.
- **Visual:** A vs B (exact-zero identity) mean abs diff **1.684/255** (limit 0.5), max 78
  (limit 4), 18.70% channels >2 (limit 0.5%); A vs C mean **1.952/255**, max 119, 22.18% >2.
  These captures were taken after different long runs with scene streaming; no flicker burst
  was supplied (`visual.flicker` inconclusive).

## Interpretation / next

- Do **not** promote cadence/deadband defaults from this run. Defaults remain exact-zero/off.
- The C mechanism path is confirmed (cadence 16, maxGate 0.02, crossing frame 660); cost win
  and convergence are not confirmed and current raw deltas are far below the 25% requirement.
- Next deadband attempt needs: deterministic jar packaging or normalized build digest;
  a pose/scenario with no foliage streaming or a longer settle/window budget so
  `fpsValid=true` and zero geometry warnings; review of B closed-gate target-mode mismatch;
  finite training-metric reporting; and a temporal flicker burst (e.g. frames across a
  cadence boundary) for visual stability.

## Follow-up harness fixes after r8 (not retroactive)

- **Deterministic deploy packaging fixed.** Repeated deploys of the same base jar/DLL now
  produce byte-identical jars (`1102bc5e…`, 3,033,083 bytes, 179 entries); see
  `docs/DEPLOY-DETERMINISM-20261221.md`. Future NRC arms should record equal `jarSha256`;
  r8 rows retain their old differing hashes.
- **FPS window made achievable.** `Dx12BenchEntrypoint` stops the fps/GPU-timing window at a
  fixed 8 s. The original driver `-FpsFrames 900` timed out at 641/763/780 frames on r8.
  The planner/driver now uses `-FpsFrames 480` (fits 8 s at ≥60 fps rendered, still exceeds
  the timing-sample minimum and leaves the 4000-frame warm-up unchanged).
- Remaining r8 failures not yet resolved: scene-streaming/geometry warnings on the forest
  pose, B closed-gate target-mode mismatch, non-finite training metrics / late-tail rise,
  and temporal flicker-burst acquisition.
