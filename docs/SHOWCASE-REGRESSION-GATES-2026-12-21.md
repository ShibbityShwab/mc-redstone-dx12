# REDSTONE SHOWCASE regression gates — 2026-12-21

Status: **implemented and verified offline**. This page documents
`eval/showcase_gate.py`, its committed baseline image envelope, the
`showcase-regression` eval suite job, and the defaults a future owner may
override with `--config`.

The showcase set is **29 shots**, not 27: Atrium 5, Forge 5, Horde 5, Foundry 5,
Cavern 5, Vista 4. The gate treats that shape as fixed and compares the newest
current capture rows against the committed evidence in
`docs/evidence/showcase-baseline-20261221/`.

Python standard library only. The gate never launches a client, GPU job,
PowerShell harness, build or network request, and it never modifies the
baseline or capture directories (the explicit `--write-image-envelope`
maintenance mode writes only the requested output file).

## Files

| File | Role |
|---|---|
| `eval/showcase_gate.py` | Gate CLI, thresholds, row selection, stdlib PNG decoder, envelope generator |
| `eval/tests/test_showcase_gate.py` | 32 offline tests (fixtures are generated with zlib in temp dirs) |
| `eval/suites/showcase-regression.json` | `redstone.eval.suite/1` CPU-only `correctness`/`command` job |
| `docs/evidence/showcase-baseline-20261221/showcase-baseline-image-envelope.json` | Committed per-shot luma/exposure envelope for all 29 baseline shots |
| `docs/SHOWCASE-REGRESSION-GATES-2026-12-21.md` | This document |

No existing eval library, `evalctl.py`, `bench.ps1`, web or workflow file is
modified.

## Quick start

Run from the repo root (paths default to this checkout's `bench/` and
`docs/evidence/showcase-baseline-20261221/`):

```powershell
# Normal gate over the newest showcase-performance rows in bench/
python eval/showcase_gate.py
python eval/showcase_gate.py --json

# Self-check: the committed baseline rows/files must pass against themselves
python eval/showcase_gate.py --current docs/evidence/showcase-baseline-20261221

# Quality rows make no fps claim; allow that explicitly
python eval/showcase_gate.py --rows quality --allow-no-fps

# Optional exposure envelope (decodes current PNGs; slower, ~1 s per capture)
python eval/showcase_gate.py --image-health

# Threshold overrides for a deliberate policy change
python eval/showcase_gate.py --config my-thresholds.json --json
```

Exit codes are the contract:

| Exit | Meaning |
|---:|---|
| `0` | Pass: all checks green |
| `1` | Regression or incomplete capture (row count, warning, missing PNG, fps/mask/image floor, …) |
| `2` | Usage, configuration, missing directory/file, unreadable or malformed JSONL/envelope/PNG header |

`--json` prints one JSON document to stdout. Without `--json` the same result is
rendered as a human summary (PASS/FAIL header, per-scene fps/mask table, every
failure with its code). On exit 2 with `--json`, stdout carries
`{"schema":"redstone.showcase.gate/1","ok":false,"verdict":"error","errors":[...],"failures":[]}`
and stderr carries `showcase_gate: ERROR: ...`; without `--json`, only the
stderr line is printed. Missing/unreadable inputs fail clearly; nothing raises
an uncaught traceback.

## Row selection rules

The baseline row files are fixed: `showcase-perf-<scene>.jsonl` in the baseline
directory. Current rows are selected from the **current capture directory**:

| Mode | Trigger | Files considered for each scene |
|---|---|---|
| `perf` (default for a normal capture dir) | default, or `--rows perf` | `matrix-<tag-prefix>-<scene>*.jsonl`, default prefix `showcase-perf` → `matrix-showcase-perf-<scene>*.jsonl` |
| `quality` | `--rows quality` or `--quality` | `matrix-<tag-prefix>-*<scene>*.jsonl`, default prefix `showcase-quality`; the quality job tag embeds the scene and an `-iN` instance suffix |
| `baseline` | `--rows baseline`, or automatically when `--current` resolves to `--baseline` | `showcase-perf-<scene>.jsonl` |

Exactly **one** newest file per scene is chosen:

1. All candidate files for the scene are sorted by `(st_mtime_ns, name)`
   descending; the first is selected.
2. `--tag-prefix` replaces the tag stem in the pattern (e.g.
   `--tag-prefix eval-showcase-perf` reads `matrix-eval-showcase-perf-atrium*.jsonl`;
   `--tag-prefix showcase-quality-20261221b` reads
   `matrix-showcase-quality-20261221b-*atrium*.jsonl`). It is restricted to
   letters, digits, `.`, `_`, `-` — no glob characters.
3. If two or more candidates share the newest mtime, the selection is
   **ambiguous**: the gate exits 2 and names the tied files. It never guesses.
   Remove stale files or narrow with `--tag-prefix`.
4. All candidates and the chosen file are reported under `selection` in the
   JSON result; the human summary shows the chosen tag prefix.
5. No candidate for a scene is a regression (`row_file_missing`, exit 1), not a
   usage error: a clean checkout without a showcase capture must not silently
   pass. A nonexistent `--current` directory is exit 2.

`--tag-prefix` is rejected with baseline rows. `--rows` and `--quality` are
mutually exclusive. `--baseline` may point at another evidence directory, but
that directory must contain the six `showcase-perf-<scene>.jsonl` files and a
`showcase-baseline-image-envelope.json` that matches them.

### Capture PNG resolution

Capture images are resolved **inside the supplied current capture directory**,
keyed by the basename of the row's `capture.png` value. Absolute paths stored
in baseline rows (they point at the machine that recorded the evidence) are
never trusted, so copied rows cannot accidentally validate an unrelated file in
another directory.

The evidence folder commits only six hero PNGs, under numbered alias names
(`01_lumen_atrium-hero.png`, …). They are byte-identical to the six bench hero
captures. Mapping:

| Scene / shot | Committed baseline hero alias |
|---|---|
| `atrium/atrium-hero-colonnade` | `01_lumen_atrium-hero.png` |
| `forge/forge-hero-lava` | `02_soul_forge-hero.png` |
| `horde/crimson-hero` | `03_crimson_horde-hero.png` |
| `foundry/foundry-hero` | `04_redstone_foundry-hero.png` |
| `cavern/cavern-hero-bridge` | `05_crystalline_cavern-hero.png` |
| `vista/vista-avenue-glide` | `06_vista_skyloop-hero.png` |

For **normal current rows** (`perf` or `quality`), every one of the 29 rows
must have a physical PNG in the current directory; there is no fallback.

For **baseline-kind rows** (baseline self-check or an explicitly copied
evidence set), a shot resolves to, in order: the physical
`matrix-showcase-perf-<scene>-<shot>.png` in the current directory; the
committed hero alias for the six hero shots; otherwise the committed envelope
entry (dimensions and stats pinned by the envelope, `capture.source ==
"baseline-envelope"`). In the real baseline self-check, 6 shots resolve to
physical PNGs and 23 to the envelope. The envelope itself was derived from all
29 actual baseline PNGs (see below); those 23 full images are not committed
because of their size.

## What is checked

For every run, baseline integrity is validated first: six row files, exactly
5/5/5/5/5/4 rows, unique `scene/shot` keys, `warnings == []`,
`capture.ok is True`, parseable masks, a positive numeric fps for every
baseline row, and an image envelope with exactly the same 29 keys, matching
`file` basenames, `2560x1440` dimensions and valid stat ranges. A baseline
problem is an input error (exit 2), never a regression.

Current rows are then checked per shot and per scene:

| Check | Pass condition | Failure code(s) |
|---|---|---|
| Row files | One newest file per scene; no mtime tie | `row_file_missing` (1), tie → input error (2) |
| Row count | Each scene has exactly 5/5/5/5/5/4 rows | `row_count` |
| Total rows | Exactly 29 unique `scene/shot` keys | `row_count_total`, `duplicate_shot` |
| Shot set | Same 29 scene/shot keys as the baseline | `missing_shot`, `unexpected_shot` |
| Warnings | `row["warnings"] == []` (missing or non-empty fails) | `unexpected_warning` |
| Capture flag | `row["capture"]["ok"] is True` | `capture_failed` |
| Capture file | Physical PNG exists in the current capture directory | `capture_missing` |
| PNG header | File is a PNG whose IHDR decodes | `png_invalid` |
| Dimensions | `width x height == 2560 x 1440` (baseline dimensions) | `png_dimensions` |
| FPS claim | Row has a finite non-negative numeric `fps` and `fpsValid` is not `false`; otherwise `--allow-no-fps` is required | `fps_missing`, `fps_invalid` |
| FPS floor per row | `current fps >= baseline row fps * fpsFloorRatio` | `fps_below_floor` |
| FPS floor per scene | Mean of current claimed fps >= mean baseline fps of those same claimed shots `* fpsFloorRatio` | `fps_mean_below_floor` |
| Masks per row | `maskRaw >= floorRaw` and `maskResolved >= floorResolved` (formula below) | `mask_raw_below_floor`, `mask_resolved_below_floor`, `mask_*_missing`, `mask_*_invalid` |
| Image health (optional, `--image-health`) | Per-shot luma mean/p99/bright/dark/clip within tolerance of the baseline envelope | `image_luma_mean`, `image_luma_p99`, `image_bright_frac`, `image_dark_frac`, `image_clip_frac`, `image_decode` |

Masks are parsed from the harness format `"<sampleCount>=<value>"` (the value
after the last `=`) as well as plain numbers; a value outside `[0, 1]` or an
unparseable string fails that row. `fpsValid: false` or `fps: null` means the
row makes no fps claim. `--allow-no-fps` skips the fps check only for rows
that make no claim; any row that does claim fps is still floor-checked, and
scene means are computed over claimed rows against the baseline mean of the
same rows. Quality rows are `mode: "parallel"`, `fps: null`, `fpsValid: false`.

## Default thresholds

All defaults live in `DEFAULT_THRESHOLDS` in `eval/showcase_gate.py` and are
echoed back under `thresholds` in every JSON result.

### FPS

`fpsFloorRatio = 0.80` for every scene. The floor is relative to the matching
baseline row; the scene mean floor is relative to the baseline mean of the
claimed shots. Baseline rows come from the committed first pass
(`docs/BENCHMARK-SHOWCASE-2026-12-21.md`); these single-pass numbers are the
reference, not a new measurement:

| Scene | Baseline fps per shot | Baseline mean | Mean floor at 0.80 |
|---|---|---:|---:|
| atrium | 52.3, 40.3, 41.1, 45.2, 40.5 | 43.90 | 35.12 |
| forge | 46.8, 41.1, 38.8, 41.7, 43.9 | 42.46 | 33.96 |
| horde | 64.2, 52.1, 49.5, 50.5, 48.1 | 52.86 | 42.29 |
| foundry | 73.7, 38.9, 40.8, 57.4, 55.9 | 53.32 | 42.66 |
| cavern | 61.3, 56.0, 57.3, 52.1, 53.4 | 56.01 | 44.81 |
| vista | 64.1, 73.9, 43.1, 61.7 | 60.67 | 48.54 |

### Masks

For a matched shot:

```
floor(maskRaw)      = max(sceneOverride.maskRawMin,      baseline.maskRaw      - sceneOverride.maskTolerance)
floor(maskResolved) = max(sceneOverride.maskResolvedMin, baseline.maskResolved - sceneOverride.maskTolerance)
```

Defaults: `maskRawMin = 0.99`, `maskResolvedMin = 0.98`,
`maskTolerance = 0.015` for every scene **except** Crimson Horde, where
`maskRawMin = 0.80`, `maskResolvedMin = 0.80`, `maskTolerance = 0.02`.

The Horde exception is deliberate and documented in the baseline notes: its
large unlit dark colosseum silhouette / bossbar / player hand produce raw
0.836 and resolved 0.835, while every other scene is ≥0.992 resolved and 1.000
raw. The gate therefore does **not** compare Horde to the old garden mask
baseline or to the non-Horde floors, but it does not waive Horde either — it
must stay in its own band (baseline − 0.02, and never below 0.80).

Effective per-row floors against the committed baseline:

| Scene | Raw floor | Resolved floor |
|---|---:|---:|
| atrium | 0.990 | 0.985 |
| forge | 0.990 | 0.980 |
| horde | 0.816 | 0.815 |
| foundry | 0.990 | 0.982 |
| cavern | 0.990 | 0.980 |
| vista | 0.990 | 0.985 |

## `--config` JSON overrides

`--config FILE` deep-merges a JSON object over the defaults. Unknown keys,
unknown scenes, non-numeric values and out-of-range values are usage errors
(exit 2). `sceneOverrides` is additive per scene and per scalar key, so an
override of one Horde key keeps the other Horde defaults and all other scene
defaults.

```json
{
  "fpsFloorRatio": 0.80,
  "maskRawMin": 0.99,
  "maskResolvedMin": 0.98,
  "maskTolerance": 0.015,
  "sceneOverrides": {
    "horde": {"maskRawMin": 0.80, "maskResolvedMin": 0.80, "maskTolerance": 0.02},
    "atrium": {"fpsFloorRatio": 0.75}
  },
  "imageHealth": {
    "lumaMeanDelta": 12.0,
    "lumaP99Delta": 10.0,
    "brightFracDelta": 0.05,
    "darkFracDelta": 0.05,
    "clipFracDelta": 0.05
  }
}
```

Ranges: `fpsFloorRatio` in `(0, 1]`; mask minima and tolerance in `[0, 1]`;
image deltas non-negative, fraction deltas at most 1. `sceneOverrides.<scene>`
accepts `fpsFloorRatio`, `maskRawMin`, `maskResolvedMin`, `maskTolerance`.
Changing a default is a policy decision and should be explained in the change
that updates the config; weakening a threshold to make a failing capture pass
is not a fix.

## Optional image-health envelope

To catch exposure/washout regressions (the known Lumen Atrium problem) the gate
can compare per-shot image statistics with a committed baseline envelope. It is
**off by default** (`--image-health` enables it) because it decodes every
current PNG; the normal capture-integrity/fps/mask gate does not need pixel
decoding. The stdlib decoder handles 8-bit RGB and RGBA, non-interlaced PNGs
with all five row filters and verifies chunk CRCs. A decode failure is the
`image_decode` failure code (exit 1), not a crash.

The envelope file is
`docs/evidence/showcase-baseline-20261221/showcase-baseline-image-envelope.json`
(schema `redstone.showcase.image-envelope/1`). For each of the 29 baseline
captures it records `scene`, `shot`, the capture basename `file`, `width`,
`height`, `bytes`, `sha256`, and these statistics:

| Stat | Definition |
|---|---|
| `lumaMean` | Arithmetic mean of luma over all pixels, 0..255 scale |
| `lumaP99` | Nearest-rank 99th percentile: smallest luma value whose cumulative pixel count is `>= ceil(0.99 * N)` |
| `brightFrac` | Fraction of pixels with luma `>= 235` |
| `darkFrac` | Fraction of pixels with luma `<= 16` |
| `clipFrac` | Fraction of pixels where **any** of R, G, B is `>= 250` |

Luma uses Rec.709 weights on sRGB-encoded 8-bit channel values (no
linearisation): `luma = (54*R + 183*G + 19*B + 128) >> 8` (integer 0..255).
These definitions reproduce the numbers in the parity-gap matrix: Atrium hero
p99 luma is 234 (matrix: 234.1 on its float computation) and the Atrium
reflection close-up has `clipFrac = 0.076109` (matrix: 7.61% of pixels with any
channel ≥ 250). Atrium hero baseline stats are `lumaMean = 141.299`,
`lumaP99 = 234`, `brightFrac = 0.001599`, `darkFrac = 0.002778`,
`clipFrac = 0.009631`.

### Envelope tolerances (symmetric absolute deltas)

| Stat | Default tolerance | Failure code |
|---|---:|---|
| `lumaMean` | `abs(current - baseline) <= 12.0` (0..255 units) | `image_luma_mean` |
| `lumaP99` | `<= 10.0` | `image_luma_p99` |
| `brightFrac` | `<= 0.05` (5 percentage points) | `image_bright_frac` |
| `darkFrac` | `<= 0.05` | `image_dark_frac` |
| `clipFrac` | `<= 0.05` | `image_clip_frac` |

The envelope is a regression *look* gate, so it is symmetric: an intentional
look change (including a successful fix for Atrium washout) re-records the
baseline and regenerates the envelope. Tolerances are overridable under
`imageHealth` in `--config`.

### Exact generator method

The committed envelope was generated by the gate's own stdlib implementation:

```powershell
# from the repo root, on a machine that still has the 29 full baseline PNGs in bench/
python eval/showcase_gate.py --write-image-envelope `
  docs/evidence/showcase-baseline-20261221/showcase-baseline-image-envelope.json `
  --baseline docs/evidence/showcase-baseline-20261221 --current bench
```

`--write-image-envelope PATH` loads the baseline rows (no envelope needed),
resolves each row's capture PNG by basename in `--current` (falling back to
the six committed hero alias names), decodes it with `decode_png`, computes
`stats_from_pixels`, records byte length + SHA-256 of the PNG, rounds
`lumaMean` to 3 decimals, keeps `lumaP99` as an integer and rounds the three
fractions to 6 decimals, then writes deterministic sorted JSON. The envelope
entry's `file` always remains the baseline row's `capture.png` basename even
when a hero alias file supplied the pixels. Re-running the command against
the same PNGs reproduces the committed file.

Only the six hero PNGs are committed in the evidence folder; the envelope
pins dimensions and statistics for all 29 baseline captures, and records
`bytes`/`sha256` derived from the actual files when it was recorded. The unit
test recomputes the six committed hero PNGs with the documented method and
checks their envelope entries and hashes, in addition to checking the
29-entry shape. The 23 non-hero full baseline PNGs live in the untracked
`bench/` of the recording checkout and are not reproducible from git alone;
that is why the envelope JSON is committed.

When `--image-health` is used in baseline self mode, the six hero shots are
decoded and checked against the envelope and the 23 envelope-only shots are
treated as envelope-vs-envelope (`capture.source == "baseline-envelope"`,
delta 0). In a normal current run every physical PNG is decoded and compared.

## Suite registration

`eval/suites/showcase-regression.json` uses `redstone.eval.suite/1` with one
CPU-only correctness job:

```json
{
  "schema": "redstone.eval.suite/1",
  "name": "showcase-regression",
  "qualityParallel": 2,
  "jobs": [
    {"id": "showcase-regression-gate", "kind": "correctness",
     "title": "Showcase / regression gate (29 shots, CPU only)",
     "type": "command", "argv": ["python", "eval/showcase_gate.py", "--json"],
     "tags": ["showcase", "regression", "gates", "cpu", "no-gpu"]}
  ]
}
```

It validates with `eval.lib.suites.load_suite` / `build_plan` unchanged (the
test asserts the normalized job kind, lane, type and argv). It runs in the
serial-exempt correctness lane; no performance/quality lock or GPU is
involved. Run it through the command center or:

```powershell
python eval/evalctl.py plan --suite eval/suites/showcase-regression.json
python eval/evalctl.py run --suite eval/suites/showcase-regression.json
```

The default gate invocation expects showcase-performance rows and captures in
that checkout's `bench/`. In a clean checkout with no showcase capture it
exits 1 with six `row_file_missing` failures — that is the intended
"no evidence, not pass" behavior, not a crash. Run a showcase capture first,
or point `--current` at the capture directory to gate another artifact set.

## Structured JSON result

Top-level keys of `redstone.showcase.gate/1`:

- `ok`, `verdict` (`pass` | `fail` | `error`), `schema`
- `currentDir`, `baselineDir`, `rowsKind` (`perf` | `quality` | `baseline`),
  `tagPrefix`, `allowNoFps`
- `imageHealth`: `{enabled, envelope}`
- `thresholds`: the fully merged defaults + overrides actually used
- `selection`: per scene `{scene, file, candidates, pattern}`
- `summary`: `{expectedShots, expectedByScene, checkedShots, uniqueRows,
  checksEvaluated, failures}`
- `scenes.<scene>`: `{ok, expectedShots, checkedShots, shots[], fps{currentMean,
  baselineMean, floor, ratio, claimedShots, status, ok}, maskRaw{currentMin,
  baselineMin, floorMin, ok}, maskResolved{...}, imageHealth{ok, measuredShots,
  envelopeShots}}`
- `scenes.<scene>.shots[]`: per shot `ok`, `warnings`, `capture{declaredPng,
  source, png, width, height}`, `fps{status, current, baseline, floor, ok}`,
  `maskRaw{current, baseline, floor, ok}`, `maskResolved{...}`,
  `imageHealth` (null unless enabled; then metrics with current/baseline/delta/
  limit/ok)
- `failures[]`: `{code, scene, shot, message, ...numeric evidence}` — empty on pass

Failure records carry the measured value, baseline value, effective floor and
threshold inputs where applicable, so a CI log or the command center can show
why a shot failed without re-running the gate.

## Verification

Run from the worktree root:

```powershell
python -m unittest eval.tests.test_showcase_gate -v
python eval/evalctl.py selftest
python eval/showcase_gate.py --current docs/evidence/showcase-baseline-20261221
python eval/showcase_gate.py --current docs/evidence/showcase-baseline-20261221 --image-health
```

The new module contributes 32 tests (all offline). They cover:

- real committed baseline passes against itself (29/29, 6 physical hero PNGs
  + 23 envelope-pinned captures; human and JSON output);
- missing row count, duplicate shot, unexpected shot id, missing scene row
  file, empty current directory;
- unexpected warning, `capture.ok == false`, missing PNG, invalid PNG,
  wrong dimensions (1280x720);
- fps below floor, `--allow-no-fps` / quality rows, fps missing vs claimed;
- non-Horde mask regression (raw and resolved), Horde exception band pass
  (0.82) and fail below its own floor (0.81 resolved / 0.815 raw), non-Horde
  rejecting the Horde-like 0.82 value, missing/invalid masks;
- config overrides for fps, per-scene fps, masks and image-health tolerances;
  invalid/config unknown key/out-of-range as exit 2;
- newest-file selection, equal-mtime ambiguity exit 2, `--tag-prefix`
  narrowing against a newer decoy;
- missing current/baseline directory, corrupt JSONL, missing envelope,
  malformed config as exit 2;
- PNG decoder: all five row filters, RGB and RGBA, CRC/truncation errors,
  exact luma statistics on known pixels;
- committed envelope shape (29 keys, 2560x1440, file names), hero PNG
  stat/hash consistency, parity-matrix numbers;
- `--image-health` baseline self-check, Atrium washout detection and
  tolerance override;
- `eval/suites/showcase-regression.json` validating with `eval.lib.suites`
  and planning with the exact required argv.

The exact test count and selftest output are recorded in the worker report
that accompanies this change.

## Limits and maintenance

- **Image health is opt-in** and costs a full Python decode of every current
  PNG (about 1 s per 2560x1440 capture in the recording environment). The
  default suite job intentionally runs the fast integrity/fps/mask gate. A
  team that wants washout gating in CI can add `--image-health` to the job's
  argv (still CPU-only; expect tens of seconds).
- **Baseline evidence has only six committed hero PNGs.** The other 23
  baseline captures are pinned by the committed envelope's dimensions and
  statistics (and SHA-256 from the recording files), not by committed PNG
  bytes. Normal current runs always require all 29 physical PNGs; the
  envelope fallback exists only for baseline-kind rows.
- The gate checks the artifact set only: it does not prove the world,
  renderer build, overrides, scenario or camera were the recorded ones. It
  also does not re-run captures or judge motion smoothness, ghosting or
  aesthetics beyond the numeric luma envelope.
- FPS baselines are single-pass observations, not a counterbalanced A/B. The
  0.80 floor is a regression alarm, not a performance claim; process noise
  (background load, GPU clocks, running a "quality" capture alongside) can
  still fail it. Run performance captures on the exclusive quiet lane.
- The image envelope is a coarse exposure/shape signal. It catches gross
  washout/darkening/clipping changes; it is not a perceptual or pixel-parity
  check and will not catch small local artifacts.
- To record a new baseline (deliberate look/performance change): replace the
  six `showcase-perf-<scene>.jsonl` baseline files and hero PNGs, keep the
  shot IDs/counts in sync, regenerate
  `showcase-baseline-image-envelope.json` with the documented command, and
  update this document's default tables if the measured baseline changed.
  Adding a scene or changing shot counts requires editing `SCENES` /
  `EXPECTED_COUNTS` in `eval/showcase_gate.py` and the tests.
- Selection uses filesystem modification time. Copying artifacts can reset or
  equalize mtimes; the gate reports tied newest candidates as ambiguous (exit
  2) rather than silently choosing, and lists every candidate for audit.
