# Registration precondition in the A/A parity pipeline — 2026-12-14

Branch `swarm/gate-registration`. Scope: CPU-only tooling (`renderer/tools/parity_repro.py`), its
CPU tests, and docs. **No client, no GPU, no renderer/DLL/shader change, no gate threshold moved.**

**Answer in one line.** `parity_repro.py report` now phase-correlates every same-side and cross-side
pair before computing a metric; a pair whose median tile displacement exceeds **1.0 px** makes the
verdict **`inconclusive`** (never pass/fail), all nine tile shifts are recorded, and the only
override is `--allow-registration-shift "<reason>"` with a non-empty reason recorded in the report.
The known-bad `matrix-attr-nrc-cpp` capture is refused at **7.78–7.95 px**; the fresh masked 3+3
corpus itself measures **registered** (worst median **0.0299 px**), so its published masked FAIL
(35.53 dB) is not a camera artifact.

---

## 1. Why

The harness records the **requested** pose (`camPose`/`yaw`/`pitch`). It cannot prove two captures
show the same camera, and the 2026-12-14 foliage probe proved that: the committed C++
`matrix-attr-nrc-cpp` capture reports the canonical pose while its image is displaced **7.62 px**
(`docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md` §1). The fresh 3+3 masked dynamic gate was produced
before any registration check existed, so a masked number could have been a camera difference.

The probe tools already had the estimator (`tools/foliage_water_probe.py`, `tools/rr_cloud_probe.py`):
3×3 tile grid, per-tile luma, Hann-windowed whitened cross-power, parabolic sub-pixel peak, and the
**median** tile displacement as the gate (a camera difference is not a uniform translation; the near
field barely moves). The probes refuse a pair at >1.0 px. That method and calibration are ported into
`parity_repro.py`; the probe files are unchanged.

## 2. What changed

| file | change |
|---|---|
| `renderer/tools/parity_repro.py` | `registration()` + `_phase_shift()` (ported estimator), `_registration_block()` for every same-side/cross-side pair, `registration` precondition check for all gates, `registration` JSON block with all tile shifts, Markdown section, `--allow-registration-shift REASON` (non-empty, ≤500 chars, recorded) |
| `renderer/tools/test_parity_repro.py` | shared synthetic scene texture (phase correlation needs structure; added equally to all channels so no classifier rule changes); 6 new tests (sub-pixel estimator, full 15-pair report, shifted dynamic-masked refusal, waiver semantics, pinned constants); 2 corpus tests |
| `renderer/docs/PARITY-REPRO.md` | §4.1 method/threshold/behaviour/waiver; §3 usage; §8 tests; §9 open items |
| `renderer/docs/PARITY.md` | masked-gate section now states the registration precondition |

No threshold was lowered. `REGISTRATION_MAX_MEDIAN_TILE_PX = 1.0`, `REGISTRATION_TILE_GRID = 3` and
every `GATES[...]` entry are pinned by tests.

## 3. Threshold and why the median tile

A pair is misregistered when the **median of its nine tile displacements** exceeds **1.0 px**.

| set | median tile | worst tile |
|---|---:|---:|
| committed 3+3 A/A family (15 pairs) | ≤ 0.06 px | ≤ 0.26 px |
| fresh 2026-12-14 masked 3+3 (15 pairs) | **≤ 0.0299 px** | ≤ 1.41 px (one cloud tile) |
| `matrix-attr-nrc-cpp` vs the same pose | 7.62 px (published); **7.78–7.95 px** vs the fresh masked captures | 13.34 px |

1.0 px is >16× the A/A median, >3× its worst tile, and 7.6× below the defect. The worst tile is
**recorded but not gated**: the fresh corpus's worst tile reaches 1.41 px in a textureless cloud tile
while its median is 0.03 px. Gating the worst tile would fail a registered pair on aliasing.

## 4. Evidence (exact commands, CPU only)

`$py` is the bundled Python (numpy + Pillow); `$bench` is the machine-local bench directory holding
the fresh 2026-12-14 masked artifacts (bench artifacts are ignored, not committed).

```powershell
$py = "C:\Users\ShibbityShwab\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe"
$bench = "C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12\bench"
```

### 4.1 CPU suite

```powershell
& $py renderer\tools\test_parity_repro.py -v
# Ran 30 tests
# OK (skipped=2)
```

The two skipped tests are the real-corpus evidence tests; run them with the corpus path:

```powershell
$env:PARITY_CAPTURE_CORPUS = $bench
& $py renderer\tools\test_parity_repro.py CorpusEvidenceTests -v
# Ran 2 tests
# OK
```

`test_real_corpus_registration` measures all 15 pairs of the six committed A/A PNGs (worst median
0.046 px) and asserts the `matrix-attr-nrc-cpp` PNG next to them is detected (>3 px).

### 4.2 Fresh masked 3+3 replay

```powershell
& $py renderer\tools\parity_repro.py report `
  --cpp "$bench\parity-cpp-masked.manifest.json" `
  --rust "$bench\parity-rust-masked.manifest.json" `
  --gate dynamic-masked --allow-missing-mask --out-dir _scratch\fresh-report
```

Result: **verdict FAIL (exit 1)**, unchanged from the pre-change report — but now with

```text
Registration: PASS (0 misregistered of 15 pairs; median tile threshold 1.00 px;
               worst median 0.0299 px on cpp[2] x rust[0])
masked kept region.psnr observed 35.53 misses >= 41.5
masked kept region.mae  observed 0.00288 misses <= 0.0028
```

The pair medians span **0.002–0.030 px**; the largest tile displacement in any registered pair is
1.41 px (cloud tile, aliased peak). So the corpus is registered and the masked FAIL is not a camera
difference. It is still a FAIL: 35.53 dB vs the 41.5 dB bound is unchanged, and no threshold moved.

### 4.3 The known-bad capture is refused

A constructed side manifest replaces capture 0 of the same C++ manifest with the real
`matrix-attr-nrc-cpp` row and PNG (the row's own `sections/tris/camPose` and PNG hash, built with
`parity_repro._capture_from_row`). The Rust side is unchanged. The constructed manifest is
machine-local evidence, not a committed fixture.

```powershell
& $py renderer\tools\parity_repro.py report `
  --cpp _scratch\attr-mixed-cpp.manifest.json `
  --rust "$bench\parity-rust-masked.manifest.json" `
  --gate dynamic-masked --allow-missing-mask --out-dir _scratch\attr-mixed-report
```

Result: **verdict INCONCLUSIVE (exit 3)**:

```text
precondition failed: registration: 5/15 pairs misregistered (median tile |shift| > 1.00 px):
  cpp[0] x cpp[1]  median 7.946 px (worst 13.344)
  cpp[0] x cpp[2]  median 6.984 px (worst 12.026)
  cpp[0] x rust[0] median 7.882 px (worst 12.464)
  cpp[0] x rust[1] median 7.783 px (worst 12.261)
  cpp[0] x rust[2] median 7.839 px (worst 12.541)
```

Every pair containing the bad capture is refused; every pair without it is registered. The masked
gate metrics stay informational in the report but cannot produce a verdict.

### 4.4 Waiver is explicit and does not bypass the floor

```powershell
& $py renderer\tools\parity_repro.py report `
  --cpp _scratch\attr-mixed-cpp.manifest.json `
  --rust "$bench\parity-rust-masked.manifest.json" `
  --gate dynamic-masked --allow-missing-mask `
  --allow-registration-shift "known 2026-12-14 camera defect in matrix-attr-nrc-cpp; accepted only to reproduce the old number" `
  --out-dir _scratch\attr-mixed-waived
```

Result: **verdict INCONCLUSIVE (exit 3)** — registration `WAIVED` with the reason recorded, but the
same-side pairs involving the shifted capture collapse the masked A/A floor:

```text
Registration: WAIVED (5 misregistered of 15 pairs; ... worst median 7.9456 px)
A/A floor on masked is 24.10 dB, below the required 47.0 dB: the measurement cannot certify a gate
```

The waiver accepts the registration defect explicitly; it does not make the run certifiable. An
empty/whitespace reason exits `4` (`--allow-registration-shift needs a non-empty reason`), covered by
`test_registration_waiver_needs_reason_and_is_recorded`.

## 5. What is not settled

* No in-world capture was taken with the precondition in place. The replay above uses the fresh
  2026-12-14 masked 3+3 that was captured before this change; a post-change 3+3 session is still the
  provenance step.
* The registration check is conservative on textureless content: a pose with no structure can read
  as unregistered and produce `inconclusive` rather than a silent pass. That is the intended
  fail-closed direction.
* The 2026-12-14 RR-on E4-B/E4-C numbers that used `matrix-attr-nrc-cpp` remain VOID; this change
  makes the pipeline refuse such a pair, it does not repair the old evidence.
