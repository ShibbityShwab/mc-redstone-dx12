# Benchmark cloud pin fix — MC 26.4 `cloudStatus` (round 47)

Status: **fixed in bench harness; verified with a full calibrated pack that retains
`textures/environment/clouds.png`.** This corrects the earlier assumption that the renderer
ignored `renderClouds:false`: the benchmark was writing only the legacy key, which MC 26.4
no longer reads.

## Defect

`scripts/bench.ps1` pinned captures with `renderClouds:"false"` and `cloudRange:64`.
MC 26.4 `Options` exposes `getCloudStatus()` / `OptionInstance<CloudStatus> cloudStatus()`
(`OFF`, `FAST`, `FANCY`); `renderClouds` is a legacy key retained in options.txt but ignored
by the cloud renderer. Consequently clouds were never actually pinned off during benchmark
captures. Control packs without visible cloud textures appeared clean; packs bundling a
custom `textures/environment/clouds.png` rendered beige cloud slabs/horizon shapes in
Horde/Foundry, previously worked around by stripping environment textures from the pack.

## Fix (`scripts/bench.ps1`)

- Cloud pin now saves and writes **`cloudStatus:"false"`** together with legacy
  `renderClouds:"false"` and `cloudRange:64`.
- Restore now handles keys that were originally absent: after the run `cloudStatus` is
  **removed** if it did not exist before; existing values are restored unchanged.
  Added `Remove-KeyFile`; syntax parsed.
- No renderer/native/Java/default visual change; benchmark-only harness correction.

## Verification

- Full calibrated pack **`RedstonePBR-1.1.0-em1_32-relocated-v2full.zip`** (8,200,725 B,
  environment textures retained, fixed helper leaves particle `sga_s` untouched) on
  fresh-reset Horde5 serial, tag `cloudfix-20261223-horde`: all5 captures OK.
  `crimson-hero` image is **pure sky with no clouds, slabs or horizon hills** (archived).
  Luma 142.6 / 92.6 / 107.5 / 121.7 / 59.5, matching the no-environment clean arm
  (142.6 / 92.8 / 107.3 / 121.8 / 59.9; no-pack baseline hero142.9).
- First three Horde shots warned `settle timeout (TLAS never stopped growing)`; balcony and
  lava-night were warnings[]. That is a separate full-payload settle-budget concern (the
  image is clean); the noenv canonical arm on final main had all29 warnings[].
- Options after smoke: `renderClouds:"true"`, `cloudRange:128`, **no residual
  `cloudStatus` line** — restore verified.
- Gates on fixed bench: unit `RUN-20261222-053507-8dc617` **PASS 23 steps**; smoke retry
  `RUN-20261222-053840-7d192f` **PASS 10 checks** — 217.9 fps (+2.3%), maskRaw .303
  (−1.5%), maskResolved .300 (−0.8%), packaged jar3,033,425 B sha `2de6fab26073735d`
  (same canonical embedded DLL `02877688…`; jar metadata hash differs from the preserved
  deterministic build `58698790…`), `CHECK RESULT: PASS`. A first smoke attempt failed its
  `guard.world_install` step transiently (exit3221225786) before any run; the retry passed.

## Implication

- **Benchmark cloud option now works.** A pack with environment textures is no longer
  penalized by benchmark clouds when clouds are pinned off; `--strip-environment` is no
  longer required for capture cleanliness, though the canonical `noenv-v3` artifact remains
  a validated clean vector and is still recommended for reproducible captures.
- For real play with clouds enabled, a pack's custom cloud texture rendering is expected
  game behaviour, not a renderer option bug. Any remaining preference to hide custom clouds
  in play is a separate visual/product choice.
- Evidence: `docs/evidence/pr110-pack-test-20261222/cloudfix-v2full-horde.jsonl`,
  `cloudfix-v2full-horde-hero-pure-sky.png`, summary key `cloud_status_pin_fix_round47`.

## Round 51 retry — full v2full Horde5: pure sky, 4/5 warnings empty

Same full calibrated pack retaining environment textures, corrected pin, fresh reset,
tag `cloudfix2-20261223-horde`: all5 captures OK; luma142.9/92.5/107.4/121.5/59.9; hero/image
clean pure sky. Warnings: **only crimson-crowd-sweep** `settle timeout (TLAS never stopped
growing)`; the other four rows (hero, herd-pan, balcony-dolly, lava-night) warnings empty,
versus first run's hero/herd-pan/crowd-sweep warnings. **Pack diff check:** v2full and
noenv-v3 contain identical files except the 14 environment textures (14,433 vs 14,419
entries; zero changed common entries), so this is not a payload-size/loading penalty. The
warning is the legacy built-count settle (`Dx12BenchEntrypoint` waits for built count to
stop changing for >600 frames) on animated Horde mobs/particles; it is intermittent and
also appeared in the two-client `q-settle7` run across arms. Separate from cloud rendering.
Canonical `noenv-v3` (all29 warnings[] on final main `pr110final`) remains the recommended
clean capture vector. Evidence `cloudfix2-v2full-horde-retry.jsonl`, updated summary.
