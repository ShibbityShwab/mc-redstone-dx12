# NRC dynamic parity isolation (2026-12-14)

Scope: the Rust port of AMD FidelityFX Radiance Caching 0.9.0 in
`renderer/crates/ffx/src/radiance_cache.rs` against the frozen C++ oracle
(`native/src/nrc_gi.cpp`, `native/src/jni_bridge_nrc.cpp`) and the shared Java
composite (`Dx12RtShadowDriver.nrcCompositeShader`).

No client, GPU, or lease was taken for this task. The numbers below are the
lead's existing all-on A/B captures (PXG `bench/matrix-*-parity-*.png`) and the
`dll-diag.log` evidence from those runs; the code fixes are CPU-verified only.

## 1. Question and answer

The lead's summary attributed the dynamic delta to an "RT radiance raw mean"
of **0.3654 (C++) vs 0.3439 (Rust)** and asked whether it is training/reset
state, composite gain/scale, or the debug-view path.

**Answer: none of those three.** The `rt-radiance` line that reports
`meanRaw` is measured *before* NRC runs and is unchanged by NRC:

* `Dx12RtShadowDriver` order per frame: 4a0 sky → 4a2 RTGI radiance → 4b
  `tryDenoise` (writes the RR ring's `signal_rad`) → 4c `tryNrc`
  (`dx12NrcFrame`) → NRC composite → `maybeDumpRadianceStats`.
* `dx12RtDenoiseRadianceStats` reads the ring slot written by the
  direct-diffuse prepare pass in 4b. That signal is
  `albedo * N·L * visibility * gSun.w`, from the shared G-buffer; NRC's
  prediction/composite is not one of its inputs.
* The same ~6% delta survives with NRC off: `0.3686` (C++) vs `0.3481` (Rust)
  in the warm-nonrc rows (NRC on: `0.3654` vs `0.3439`). A metric that does not
  move when the system under test is removed is not a metric of that system.

The delta is therefore in the upstream RT scene / G-buffer radiance path, not
in NRC. That is a separate workstream (the parallel guide/G-buffer fix).

## 2. Evidence that NRC dynamic state matches at steady state

The frozen oracle and the Rust port both log Stage-D2 calibration/composite
band means. At matched frames of the `parity-dynamic-long` runs
(2,400-frame warmup; same pose/time; C++ 855 sections / Rust 844):

| Run (frame ≈ 3110) | ratio | kAmb | shadow term/scene | side term/scene | flat term/scene |
|---|---|---|---|---|---|
| C++ f=3139/3149 | 0.1096 / 0.1094 | 0.1576 / 0.1630 | 0.348/0.116 / 0.345/0.114 | 0.343/0.107 / 0.339/0.106 | 0.169/0.062 / 0.170/0.063 |
| Rust f=3100/3110 | 0.1113 / 0.1115 | 0.1588 / 0.1581 | 0.346/0.116 / 0.343/0.116 | 0.336/0.107 / 0.333/0.107 | 0.169/0.061 / 0.163/0.061 |

Earlier in the same runs (frame ≈ 810, both still on the partial-sample
counters) the shadow/side term means are also within a few hundredths:
C++ `sh 0.161/0.038 side 0.186/0.050` vs Rust `sh 0.214/0.038 side
0.231/0.049`; by frame ≈ 2600 both converge (`sh 0.186/0.038` vs
`0.183/0.038`) before the sample-window state change at frame ≈ 3030-3060.
Both runs have `resets=2`, `lr=0.002`, one training step per frame, the same
`gain=0.25`, `frac=0.35`, `debugView=0`, masks, gamma and prior.

The image delta reproduces exactly from the PNGs (same ROI definition as
`renderer/tools/parity_compare.py`):

```text
long all-on   whole 37.02 dB  wall 47.68 dB  sky 32.72 dB  >0.05 1.58%
view all-on   whole 37.50 dB  wall 46.87 dB  sky 33.27 dB  >0.05 1.51%
view NRC-off  whole 22.37 dB  wall 26.61 dB  sky 18.74 dB  >0.05 22.7%
```

The residual is concentrated in the animated sky/water ROI, not the wall, and
the NRC band stats say the two renderers are adding the same indirect term
there. NRC-off is worse because the NRC composite is a large part of the
shadowed image and its absence exposes the upstream radiance delta directly;
it is not evidence that NRC is the source of the delta.

## 3. Oracle shader asymmetry (must be known when reading NRC A/Bs)

The frozen DLL compiles `kNrcGiHlsl` from `native/src/nrc_gi_hlsl.h`, a
generated header. That header is **stale**:

* header-declared source SHA-256: `eba62f2b…`
* `native/shaders/nrc_gi.hlsl` and `renderer/crates/shaders/hlsl/nrc_gi.hlsl`
  (LF-normalised): `ba30a880…`

The missing delta is commit `1e57e27`'s three unbounded-prediction guards
(sanitise NaN/inf and clamp to 64) in `NrcGiCalib` and `NrcGiModulate`. The
Rust port follows the *source*, which `PORTING-MANIFEST-ffx.md` §8 requires
("regenerate it and port the source, not the header"). Consequences:

1. NRC A/Bs compare different shader revisions; the guards only alter
   pathological inf/NaN predictions, which is why the steady-state bands above
   still agree.
2. Do not "fix" Rust back to the header. The correct future fix is to regenerate
   the oracle header (C++ tree is frozen for features; this is a build artifact)
   before the next A/B, and re-run the long-warm comparison.

## 4. Divergences found and fixed in this commit

All four are oracle-parity fixes; none fakes brightness or tunes output:

1. **Learning-rate re-push did not reset the cache.** `nrcGiConfigure`
   (`nrc_gi.cpp:902-920`) sets `g.resetNext = true; g.trainSteps = 0` on any
   change of `learningRate`, `lrHalfLife` or `lrFloor`. The Rust `set_config`
   only logged "(recorded; stage C/D dispatch is deferred)" and never touched
   `frame_state`, so a `DX12_NRC_LIVE=1` learning-rate A/B kept the old weights
   and clock. Fixed: schedule the explicit reset and restart the clock; new CPU
   test `a_learning_rate_change_schedules_the_frozen_cache_reset`.
2. **The five provider buffers were never promoted.** The oracle creates them
   in `COMMON` and emits one explicit `COMMON -> UNORDERED_ACCESS` transition on
   the first frame (`providerBuffersPromoted`, `nrc_gi.cpp:1899-1909`). Rust
   relied on COMMON's implicit-promotion path. Fixed: a runtime-level
   `provider_promoted` latch records the five transitions before the first
   Stage-A dispatch and logs the frozen wording ("promoted the five provider
   buffers COMMON -> UNORDERED_ACCESS").
3. **Engine working buffers were created in `COMMON`.** The oracle creates every
   engine-owned working buffer directly in `UNORDERED_ACCESS`
   (`nrc_gi.cpp:1092-1118`) because only the seven kernels and the readback
   copies touch them. With the previous `COMMON` creation the readback's
   declared `UNORDERED_ACCESS -> COPY_SOURCE -> UNORDERED_ACCESS` transitions
   described a state the resources were not actually in. Fixed: create them in
   `UNORDERED_ACCESS`.
4. **Learning-rate schedule counted the current training frame.** The oracle
   computes `lr = base · 0.5^(completedTrainingFrames / halfLife)` before
   incrementing `trainSteps` (`nrc_gi.cpp:1717-1731`); Rust incremented first,
   shifting the half-life by one training frame. Fixed with the extracted,
   CPU-tested `scheduled_learning_rate` helper.

The module doc now also records the live A–D path and the stale-header caveat
instead of the old "deferred" text.

## 5. Verification

```text
cargo fmt -p redstone-ffx -- --check                 # clean
cargo clippy -p redstone-ffx --all-targets -- -D warnings   # clean
cargo test -p redstone-ffx --lib                     # 90 passed; 0 failed
```

New/changed CPU tests: `a_learning_rate_change_schedules_the_frozen_cache_reset`,
`the_learning_rate_schedule_matches_the_frozen_half_life_math` (plus the
existing config/readback/reset suite still green).

No in-world run was made (no client/GPU/lease). The reset and promotion changes
are therefore code-verified, not image-verified.

## 6. Remaining unknowns / what would settle them

* **In-world reset proof:** a leased run with `DX12_NRC_LIVE=1` toggling
  `nrc_learning_rate` mid-session should log `RESET #n ... reason=init` within a
  frame or two; before this fix it logged nothing and kept training.
* **In-world promotion proof:** the first `rt_nrc=1` frame should log the
  "promoted the five provider buffers…" line exactly once per context.
* **The ~6% `rt-radiance` meanRaw delta is upstream** (RT scene G-buffer /
  RR direct-diffuse signal). It needs the same band-stat isolation on the
  G-buffer outputs (albedo, octahedral normal, visibility), not another NRC A/B.
* NRC is stochastic by construction: `Misc0.z` is the NRC frame counter and
  seeds every traced direction, so two runs cannot be bit-identical. Parity is
  statistical and requires matched scene state, which the long-warm rows now
  provide.
* The sample window itself changes the NRC inputs: both renderers flip to
  "all depth samples non-sky" at NRC frame ≈ 3030-3060 in the long run, so the
  sampled frames are a distinct scene state. This is not an NRC divergence
  (both do it), but future captures should note it.

## 7. Cherry-pick readiness

* Branch: `swarm/nrc-dynamic`, one commit on top of `ea3c773`.
* Files: `renderer/crates/ffx/src/radiance_cache.rs`, this doc,
  `renderer/docs/PARITY.md`, `docs/STATUS.md`.
* No C++/Java/ABI change; the fix is inside the FFX crate and invisible to the
  Java contract. It applies cleanly to any branch that has the live A–D path
  (the same worktree as `ea3c773`).
