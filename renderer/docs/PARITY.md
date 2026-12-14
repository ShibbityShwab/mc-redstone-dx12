# C++/Rust parity gate

The frozen C++ DLL is the oracle. Parity is measured on the **same pose/time**
with both captures taken through the real present-surface dump (top-down,
window resolution). Do not compare the old screenshot fallback.

## Scenarios

- `bench/scenarios/parity-static.json` — wall-facing pose, no animated sky/water
  in frame. This is the **strict renderer gate**.
- `bench/scenarios/parity-dynamic.json` — normal view with animated clouds,
  water and trees. The whole-frame value is **informational**; the
  `dynamic-masked` gate below thresholds the cloud+halo/foliage/HUD-excluded
  region instead, because the whole-frame gap is a known non-opaque-material
  delta (see `docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md`).

Both scenarios run with the Redstone effects off so the comparison isolates the
core renderer:

```text
-Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;
            rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0"
```

## Run

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench\scenarios\parity-static.json -Tag cpp-parity-static `
  -PidScoped -InstanceId DX12-26.4-factory -NoBuild `
  -DllPath native\out\dx12_mc.dll `
  -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0"

powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench\scenarios\parity-static.json -Tag rust-parity-static `
  -PidScoped -InstanceId DX12-26.4-factory -NoBuild `
  -DllPath renderer\out\dx12_mc.dll `
  -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0"

python renderer\tools\parity_compare.py `
  --cpp bench\matrix-cpp-parity-static-parity-wall-09000.png `
  --rust bench\matrix-rust-parity-static-parity-wall-09000.png --mode static
```

`parity_compare.py` uses the bundled Python's Pillow/numpy. Static gate:
wall ROI PSNR >= 50 dB and wall MAE <= 0.002. Dynamic mode exits 0 and reports
whole/wall/sky metrics.

## Current evidence (2026-12-14)

Static wall:

```text
whole  PSNR 53.45 dB MAE 0.00044 >0.05 0.08%
wall   PSNR 58.75 dB MAE 0.00031 >0.05 0.00%
sky    PSNR 50.23 dB MAE 0.00058 >0.05 0.25%
gate={"min_wall_psnr":50.0,"max_wall_mae":0.002,"pass":true}
```

Dynamic view:

```text
whole  PSNR 26.60 dB MAE 0.01533 >0.05 11.14%
wall   PSNR 46.46 dB MAE 0.00188 >0.05 0.13%
sky    PSNR 24.77 dB MAE 0.02379 >0.05 20.73%
```

RT-off and FSR4-off runs still show a 24–25 dB whole-frame delta, so the
dynamic gap is dominated by animated clouds/water timing, not shading, FSR4,
NRC or capture. Static renderer parity is the meaningful gate until a
temporally aligned dynamic capture exists.

## All-on Redstone parity (2026-12-14)

Same wall scenario with the full stack:

```text
FSR4 + RR + NRC + RT on:        whole 51.01 dB, wall 50.30 dB  PASS (50 dB gate)
HDR10 + FG + the same stack:    whole 50.15–50.64 dB, wall 49.59–49.82 dB
                                MAE 0.0017, 0.00% >0.05       PASS (49 dB HDR/FG gate)
```

The HDR/FG variant uses `--min-wall-psnr 49`: PQ conversion and FG frame
selection add a small deterministic delta, while the pixel-outlier rate stays
0.00%.

## Frozen dynamic capture

`bench/scenarios/parity-dynamic-frozen.json` runs `tick freeze` before sampling
so clouds, water and foliage animation cannot explain a delta. It does not
close the whole-frame gap:

```text
wall  50.17 dB
sky   24.14 dB   (distant cutout foliage and water are darker in Rust)
whole 25.61 dB
```

That makes the remaining visual gap a material-path issue, not animation:
inspect the cutout/translucent terrain pipelines (blend, fog, lightmap,
samplers) rather than the static wall gate.

## Mip-viewport fix (2026-12-14)

The material gap was the pass viewport using base texture dimensions instead of
the attached mip. Atlas mips were drawn into a fraction of each level, so every
distant cutout/translucent surface sampled broken mips. The fix
(`AttachmentSize::for_mip_level`) makes the frozen core capture:

```text
whole 49.12 dB   wall 62.48 dB   sky/water 53.10 dB   0.19% >0.05
```

The all-on frozen capture is **not** a valid steady-state signal: `tick freeze`
also freezes NRC/RR history, and the two renderers capture different training
states (whole 37.06 dB, NRC-off 15.58 dB). Use the warm static all-on gate for
the full stack until a non-frozen, steady-state dynamic method exists.

## Warm dynamic all-on

Normal animation, full stack, no `tick freeze`:

```text
whole 37.50 dB   wall 46.87 dB   sky/water 33.27 dB
RR radiance raw mean 0.3455 vs 0.3474; ratio 0.959 vs 0.963; coverage 22.3/23.1%
NRC off: whole 22.37 dB (worse)
```

The RR radiance statistics agree within 0.5%. The remaining dynamic image delta
tracks NRC/composite state, not the core material or RR path; NRC dynamic
parity is the next target.

## Long-warm settle

`bench/scenarios/parity-dynamic-long.json` raises warmup to 2,400 frames. RT
scene counts then converge (C++ 855 sections / 1,481,478 tris; Rust 844 /
1,487,448), but all-on dynamic parity stays at 37.02 dB. RT radiance raw means
are 0.3654 vs 0.3439 (Rust ~6% lower), so the remaining delta is RTGI/shadow
radiance, not streaming content. Frozen all-on captures are not a steady-state
signal (1517 vs 861 sections under tick freeze).

## Bench artifact audit (2026-12-14)

Full corpus: `docs/PARITY-BENCH-ANALYSIS-2026-12-14.md`. All published pixel
numbers reproduce, but the supporting metrics do not support the stronger claims:

- A/A floors (same renderer, pose, config, binary): C++ **47.56 dB**, Rust
  **30.88 dB** on `parity-dynamic`; Rust wall pose **57.45 dB**.
- RT scene content varies at fixed warmup: C++ 845–978 sections / +26% tris,
  Rust 823–864. Only the 2,400-frame pair is content-matched (+0.4% tris), and
  that is one sample.
- 42/77 fps rows sit at the 120 cap; the 79.1 baseline used a 120-frame warmup
  inside NRC/RR warmup. Do not use those rows as throughput.
- The all-on wall gate passes by **0.30 dB** (50.30 vs 50.0) while A/A wobble is
  ±1.5 dB; it can flap and cannot detect small regressions.

Consequences: the dynamic full-stack 37.0–37.5 dB comparison is **informational,
not a gate**, until an A/A reproducibility run exists. The RT radiance means are
0.3654 vs 0.3439, but image means agree to 0.41% — the residual is spatial, not a
global gain. Do not tune NRC/RTGI against a single capture.

## Stable-settle A/A remeasure (2026-12-14)

Three captures per build with `-StableSettle`, matched scene content (855–865
sections, 1.48–1.51M tris), zero `windowDelta`:

```text
C++ A/A:  whole 48.20–48.46 dB, wall 53.88–55.00
Rust A/A: whole 46.67–47.16 dB, wall 52.53–54.72
C++ vs Rust: whole 36.47 dB, wall 47.15, sky 32.09
```

The cross-renderer result is still roughly 10 dB below the worst A/A pair, so the
dynamic difference is real, not just noise. It is nonetheless not safe to tune a
single capture; future dynamic gates need these repeated A/A runs. Full evidence:
`docs/AA-REPRO-2026-12-14.md`. The older fixed-warmup corpus figures
(C++47.56/Rust30.88) are superseded by this stable-settle measurement.

## RT G-buffer guide fix (2026-12-14)

The Rust guide mixed camera-relative `P` with world-space camera/material
coordinates. The oracle-conformant fix (`e9e9cd6`) makes the offscreen guide
camera-independent:

```text
old shader, far camera: 3.003% normals face the sun
fixed, origin/offset: 85.522% both, radiance proxy bit-identical
LabPBR lookup: 0.5210 (blended) -> 0.6910 (table, 100% covered)
```

Validation/DRED clean. One in-game long-warm sample after the fix is 35.73 dB
whole / 47.79 wall / 31.31 sky, radiance 0.3376 / 22.0% coverage. This is
**mechanism evidence only**, not a parity gate: the A/A study above shows the
single-capture metric is not attributable, and the three-sample mean is required.

## Dynamic masked regression gate (2026-12-14)

The dynamic-pose gap is not a general renderer regression. On the six
stable-settle captures the squared error is **clouds 56.7%**, **foliage 21.5%**
and sky 11.7% (mostly cloud spill), while the opaque wall (45% of the frame) is
already at 1.5x its own A/A floor
(`docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md`). Gating the whole frame therefore
asks for a parity certification of a known, separately tracked material delta.

The `dynamic-masked` gate (`renderer/tools/parity_repro.py report --gate
dynamic-masked`) measures the **cloud + 4 px halo / foliage / HUD-excluded
region** and keeps the whole frame and every excluded class informational:

```text
masked kept region            79.23% of the frame (excluded 20.77%)
masked A/A floor              50.15 dB  (3 C++ pairs 50.15-50.36, 3 Rust 50.78-51.94)
masked cross-vendor           42.60 dB median (42.38-42.89, 9 pairs, sd 0.18)
masked MAE / >0.05%           0.00238 median (max 0.00251) / 0.600% (max 0.635%)
whole frame (informational)   36.44 dB
excluded (informational)      cloud 25.51 dB (57.1% SSE), foliage 32.85 (22.1%),
                              HUD 49.30 (0.3%)
```

The gate thresholds are masked PSNR **≥ 41.5 dB**, masked MAE **≤ 0.0028**,
masked `>0.05%` **≤ 0.8%**, with a required masked A/A floor **≥ 47.0 dB**. The
PSNR threshold is 8.65 dB below the measured A/A floor (outside same-renderer
noise) and 1.10 dB below the measured cross median, so it detects a >1.1 dB
regression in the kept region while the corpus cross spread is 0.18 dB. This is
a regression bound, **not** a parity claim: the kept region is still 7.55 dB
below its A/A floor, and the excluded material deltas stay open work.

The mask is rebuilt on every report from the per-pixel median of all captures
(3+3), uses only colour/position rules on that content template (never the
diff), and refuses to certify a scene it cannot prove: a black/failed frame, a
different composition, a non-matching partition or a content (triangle) mismatch
is `inconclusive`, not `pass`. Exact commands, mask rules, preconditions and the
CPU test/corpus command are in
[PARITY-REPRO.md](PARITY-REPRO.md) §3 and §5.

Every report also runs a **registration precondition** on every same-side and
cross-side pair: the harness' `camPose` is the requested pose, not proof that
the two captures show the same camera (the 2026-12-14 `matrix-attr-nrc-cpp`
capture is 7.62 px off its reported pose). A phase-correlation median tile
shift over **1.0 px** makes the verdict `inconclusive` for every gate; all nine
tile shifts are recorded, nothing is resampled, and
`--allow-registration-shift "<reason>"` is the only explicit override. The
method, calibration and waiver semantics are in
[PARITY-REPRO.md](PARITY-REPRO.md) §4.1.

Historical context: the older `dynamic` gate (`parity_compare --mode dynamic`)
still exists as the informational whole-frame reading; it applies no parity
threshold.
