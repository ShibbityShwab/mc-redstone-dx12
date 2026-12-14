# Parity A/A reproducibility gate

Status: tooling implemented 2026-12-14; **no in-world run yet** (this worktree
had no client/GPU/lease). The CPU paths and thresholds are tested; the capture
commands are ready to run and are documented below exactly.

Companion docs: [PARITY.md](PARITY.md) (the gate procedure and published
evidence), [PARITY-BENCH-ANALYSIS-2026-12-14.md](../../docs/PARITY-BENCH-ANALYSIS-2026-12-14.md)
(the audit that showed why a single capture is not a gate).

---

## 1. Why three captures

The 2026-12-14 audit recomputed the same-renderer repeatability on the committed
A/A pairs:

| repeat (same pose, config, binary) | whole-frame PSNR |
|---|---|
| C++ vs C++ (`cpp-nort` vs `cpp-nofsr`) | **47.56 dB** |
| Rust vs Rust (`rust-nort` vs `rust-nofsr`) | **30.88 dB** |
| Rust vs Rust (wall pose, HDR+FG) | **57.45 dB** |

The published dynamic cross-vendor pairs are 26.6 dB and 37.0–37.5 dB. Those
numbers are the same size as Rust's own run-to-run noise, so a single pair cannot
tell a renderer difference from a re-run. A gate also cannot flap on the A/A
floor, and it must be reported next to that floor.

This tool therefore requires **three captures per DLL/side** and reports:

* pairwise PSNR/MAE within each side (the three A/A pairs) with median and range;
* pairwise PSNR/MAE for every content-valid C++ × Rust pair, with median and range;
* the conservative A/A floor per ROI (minimum PSNR and maximum MAE over both
  sides' pairs);
* a verdict (`pass` / `fail` / `inconclusive`) that is explicit about whether
  the measurement can resolve a difference at all.

A third derivation it enforces: **never compare the last JSON sample** for
radiance or mask. A row's `radiance` string is the last of its five in-process
samples, and `maskRaw/maskHand/maskResolved` are series. The report takes a
**3-sample mean across the three captures** for radiance and averages **every
sample of every capture** for masks; each row's last value is kept in the JSON
(`last_values`) only to prove it was not used.

---

## 2. Files

| File | Role |
|---|---|
| `renderer/tools/parity_repro.py` | `capture` (run one side, write a manifest) and `report` (JSON + Markdown + verdict) |
| `renderer/tools/test_parity_repro.py` | CPU-only tests; no Minecraft, no GPU, no lease |
| `bench/scenarios/parity-aa-static.json` | quick in-session A/A: wall pose × 3 scenarios in one launch |
| `bench/scenarios/parity-aa-dynamic.json` | quick in-session A/A: dynamic pose × 3 scenarios in one launch |

The existing one-scenario files (`parity-static.json`, `parity-dynamic.json`,
`parity-dynamic-frozen.json`, `parity-dynamic-long.json`) are used unchanged
with `--launches 3`. That is the **strict** A/A mode (three launches), which is
the method the corpus floors were measured with. The `parity-aa-*` files are a
cheaper in-session variant (three rows in one launch); they measure NRC/RR
history drift across scenarios but not launch-to-launch variance. Prefer
`--launches 3` for a gate decision.

---

## 3. Exact commands

Run from the repository root. `$py` is any Python with numpy + Pillow (the
bundled DSH runtime works). The capture command wraps `scripts/bench.ps1`; it
passes `-NoBuild` unless `--build` is given, so the DLL you name is the DLL
measured. With `--launches 3` the runs are tagged `<tag>-r1`, `<tag>-r2`,
`<tag>-r3`, so the harness artifacts are `bench\matrix-<tag>-rN.jsonl` and the
per-run captures are `bench\matrix-<tag>-rN-<scenario>.png`.

```powershell
$py = "<python with numpy+Pillow>"

# --- C++ oracle, strict across-launch A/A: three launches, one capture each ---
& $py renderer\tools\parity_repro.py capture --side cpp `
  --tag cpp-aa-static --launches 3 `
  --scenario bench\scenarios\parity-static.json `
  --dll native\out\dx12_mc.dll `
  --instance-dir "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory" `
  --overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0" `
  --pid-scoped --instance-id DX12-26.4-factory

# --- Rust side: identical scenario, overrides and instance; different DLL ---
& $py renderer\tools\parity_repro.py capture --side rust `
  --tag rust-aa-static --launches 3 `
  --scenario bench\scenarios\parity-static.json `
  --dll renderer\out\dx12_mc.dll `
  --instance-dir "$env:APPDATA\PrismLauncher\instances\DX12-26.4-factory" `
  --overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0" `
  --pid-scoped --instance-id DX12-26.4-factory

# --- report: JSON + Markdown under bench\ ---
& $py renderer\tools\parity_repro.py report `
  --cpp bench\parity-cpp-aa-static.manifest.json `
  --rust bench\parity-rust-aa-static.manifest.json `
  --gate static --out-dir bench
```

Outputs: `bench\parity-repro-report.json` and `bench\parity-repro-report.md`
(override with `--json-out` / `--md-out`). Exit code is the verdict:
`0` pass, `1` fail, `3` inconclusive, `4` unusable input.

For a quick in-session A/A (one launch, three scenarios) swap the scenario and
launches:

```powershell
--scenario bench\scenarios\parity-aa-static.json --launches 1
```

The same pair of commands with `parity-aa-dynamic.json` / `parity-dynamic.json`
and `--gate dynamic` measures the dynamic A/A floor. Dry-run the capture path
without launching by pointing `--no-launch` at artifacts that already exist:

```powershell
& $py renderer\tools\parity_repro.py capture --side cpp --tag cpp-aa-static `
  --launches 3 --scenario bench\scenarios\parity-static.json --no-launch `
  --bench-dir bench
```

### Gate variants

The scenario and overrides select what is measured; the gate selects the
thresholds. Both sides must use the *same* scenario hash and overrides — the
report refuses otherwise.

| measured | scenario | `--overrides` | `--gate` |
|---|---|---|---|
| core static (wall, effects off) | `parity-static.json` | all-off string above | `static` |
| core frozen (material) | `parity-dynamic-frozen.json` | all-off string above | `core-frozen` |
| full stack SDR (wall) | `parity-static.json` | `amd_fg=0;hdr=0;render_scale=100;hud_native=0` | `full-sdr` |
| full stack HDR+FG (wall) | `parity-static.json` | `amd_fg=1;hdr=2;render_scale=100;hud_native=1` | `full-hdr` |
| dynamic (informational) | `parity-dynamic.json` | config of the number being interpreted | `dynamic` |

`tick freeze` also freezes NRC/RR history; frozen all-on captures are not a
steady-state signal (PARITY.md). Use `core-frozen` only for the effects-off
material gate.

---

## 4. Thresholds

Every number below comes from
[PARITY-BENCH-ANALYSIS-2026-12-14.md](../../docs/PARITY-BENCH-ANALYSIS-2026-12-14.md)
§8. `--margin-db` defaults to **3.0** and `--max-tris-delta` to **0.02**.

| gate | checks (median of the content-valid cross-vendor pairs) | required per-side A/A floor |
|---|---|---|
| `static` | wall PSNR ≥ 50.0 dB; wall MAE ≤ 0.0020 | wall PSNR ≥ **55.0 dB** |
| `core-frozen` | whole PSNR ≥ 47.0; wall PSNR ≥ 55.0; whole >0.05 ≤ 0.5% | whole and wall PSNR ≥ **55.0 dB** |
| `full-sdr` | whole PSNR ≥ 49.5; wall PSNR ≥ 49.0; wall MAE ≤ 0.0020; wall >0.05 ≤ 0.05% | whole and wall PSNR ≥ **50.0 dB** |
| `full-hdr` | whole PSNR ≥ 49.0; wall PSNR ≥ 48.5; wall MAE ≤ 0.0019 | whole and wall PSNR ≥ **50.0 dB** |
| `dynamic` | no parity threshold (informational) | whole PSNR ≥ **45.0 dB** |

The 3 dB margin also puts an implicit floor under each PSNR threshold: a
threshold T can only be certified when the A/A floor is at least T + 3 dB. In
practice that is the stricter of this and the table:

| gate | threshold | implicit A/A floor |
|---|---|---|
| `static` | wall 50.0 | wall ≥ 53.0 (table requires 55.0) |
| `core-frozen` | wall 55.0 | wall ≥ 58.0 (table only requires 55.0) |
| `full-sdr` | wall 49.0 | wall ≥ 52.0 (table requires 50.0) |
| `full-hdr` | wall 48.5 | wall ≥ 51.5 (table requires 50.0) |

Noise rules, enforced in addition to the table:

* Every gated PSNR threshold must be at least `--margin-db` **below** the
  corresponding A/A floor. If not, the session cannot certify the gate and the
  verdict is `inconclusive` (the gate would sit inside the noise: the current
  all-on wall gate passes by 0.30 dB while the A/A wobble is ±1.5 dB).
* Every MAE threshold must be at least the A/A MAE floor, and every `>0.05%`
  threshold at least the A/A outlier floor.
* `--min-aa-psnr` is not separately configurable on the CLI in v1; the
  per-gate value in the table is the requirement. The report prints the floor
  next to every gated number.

### Verdict rules

1. **Preconditions must hold** (captures, scene content, state/config, scenario,
   PNG hashes, mask presence, launch constancy). Otherwise `inconclusive`.
2. The A/A floor for every PSNR-gated ROI must meet the gate's minimum.
   Otherwise `inconclusive` — a noisy session fails loudly instead of passing
   quietly.
3. Every threshold must be outside the noise (rules above). Otherwise
   `inconclusive`.
4. If every check passes → **pass**; if a check misses → **fail** (the threshold
   is already at least 3 dB outside the floor, so the miss is attributable).
5. `dynamic` has no threshold: **pass** means the cross-vendor PSNR is at least
   3 dB worse than the A/A floor, i.e. the difference is attributable to the
   renderers; **inconclusive** means it is indistinguishable from same-renderer
   noise. The report says which in the "Why" list.

A pass can still be *noise-dominated* when the cross-vendor value is better than
the A/A floor; the report notes that the value is a similarity bound, not an
attributable per-renderer delta. That is the honest reading of the wall pose,
where Rust repeats at 57.45 dB.

---

## 5. What each manifest records

`capture` writes one manifest per side (`bench\parity-<side>-<tag>.manifest.json`):

| block | contents |
|---|---|
| `scenario` | path, SHA-256, scenario ids |
| `overrides` | the raw `bench.ps1 -Overrides` string |
| `build` | DLL SHA-256, jar name + content id, adapter, Java version |
| `config` | the **full** `effectiveConfig` read back from the properties file after the setters ran (no whitelist) |
| `state` | maxFps cap, vsync, HDR requested (`hdr=`), HDR10 output active parsed from `[dx12-hdr] surface created` in `dll-diag.log`, surface format, window, guiScale, inactivity limit |
| `launches` | per launch: tag, bench command, done marker, options.txt snapshot (full key/value map + SHA-256) |
| `captures` | per capture: PNG path + SHA-256 + size, scene `sections/built/tris/tlas`, camPose, worldTime, sunDeg, mask series (all values + mean + last), parsed radiance line (all fields + last sample) |
| `repo` | git commit/branch/dirty flag |
| `warnings` | missing options/diag log, row warnings (e.g. unsafe player) |

`report` re-hashes every PNG; a capture that changed after the manifest was
written fails a precondition and the verdict is `inconclusive`. The Markdown
report prints the two manifest hashes, the per-capture PNG hashes, the full
effective config for both sides, and the scene/state tables.

### Scene-content precondition

* 3+ captures per side, equal count, same scenario ids, same capture dimensions.
* Same `poseRequested`/`camPose` (0.01), `worldTime`, `sunDeg` (0.15°).
* If `rt_shadows=1`: every capture must have a built TLAS (`tlas=yes`, `tris>0`)
  and a non-empty mask series. The audit found nine rows that claimed RT with
  `sections=0 built=0 tris=0 tlas=no`; those now fail the precondition.
* Every C++ × Rust pair used for an image number must have
  `|tris_cpp / tris_rust − 1| ≤ 0.02`. At least 3 valid pairs are required. The
  report lists all nine pairs with their ratio; invalid pairs are excluded.
* `sections` is recorded and shown but is **not** gated: the same C++ binary at
  the same pose produced 845–978 sections (+15.7%) across runs, so a section
  count cannot be a precondition without failing valid content.

### State/config precondition

Reported as individual checks: `max_fps`, `vsync`, `hdr_requested`,
`hdr_output_active`, `window`, `gui_scale`, `effectiveConfig` (full key-by-key),
`mod_jar`, `adapter`, `overrides`, and per-side launch constancy. Any mismatch
names the axis and makes the verdict `inconclusive`: the pair is a config
experiment, not parity. HDR/state values that were not recorded are a failure by
default; `--allow-unknown-state` downgrades that to a pass-with-warning for
post-hoc analysis.

---

## 6. 3-sample radiance/mask semantics

* **Radiance.** Each row's `radiance` string is the last of its five in-process
  samples. The report uses the **mean of the three captures' `meanRaw`** (and
  mean `coverage`/`ratio(means)`), reports the capture-to-capture range, and
  keeps each row's last value in `last_values`. When RT denoise is off the field
  is empty and the section says so instead of inventing a zero.
* **Mask.** `maskRaw`/`maskHand`/`maskResolved` are `frame=value` series (three
  samples in the committed parity scenarios). The report averages **every sample
  of every capture** (3 captures × 3 samples = 9 values per side), reports each
  capture's mean and range, and keeps the last values only as proof they were
  not used. The cross-vendor delta is compared with the A/A capture range.
* **Images.** All three within-side pairs and all nine cross-vendor pairs are
  computed with `renderer/tools/parity_compare.py`'s metric functions and ROIs
  (whole, wall `x∈[0.47,1] × y∈[0,0.70]`, sky/water `x∈[0,0.47] × y∈[0,0.70]`),
  so the numbers are directly comparable to every published gate value.

---

## 7. Tests (no client)

```powershell
& $py renderer\tools\test_parity_repro.py -v
```

13 CPU-only tests build synthetic rows + PNGs + options.txt + a `dll-diag.log`
and cover: pass, one-launch/three-scenario mode, scene-content mismatch, state
mismatch, noisy A/A floor, a real regression, unknown HDR state (strict and
`--allow-unknown-state`), fewer-than-three captures, a missing PNG, the dynamic
informational gate both ways, and `--help`. They also assert that the radiance
statistic is the 3-sample mean (0.11) and not the last sample (0.12), and that
the mask mean is over all samples (0.3667) and not the last (0.1).

---

## 8. What this does not settle

* No in-world A/A run has happened from this worktree. The thresholds in §4 are
  the W6 proposals, not re-derived from a fresh three-capture session.
* The dynamic A/A floor is still the open W6 blocker. Run the `dynamic` gate with
  both sides on the same config; if the floor is below 45 dB the report will say
  `inconclusive`, which is the correct outcome for the current 30.88 dB Rust
  floor.
* The capture command wraps `bench.ps1`; it does not change the harness. Every
  row's `radiance` is still the last in-process sample — the three-capture mean
  is the workaround until the harness records per-sample radiance (M6).
* The HDR10 output state comes from the renderer's own `[dx12-hdr] surface
  created` diag line. If a future build stops emitting it, the state check will
  go `inconclusive` (or `--allow-unknown-state` is required); that is deliberate.
