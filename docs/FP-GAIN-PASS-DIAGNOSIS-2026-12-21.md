# FP gain-pass rejection — offline diagnosis and recommendation (2026-12-21)

Branch/worktree: `fp-gain-fix`, based on `main` `d90b0b4`. Main and the shared
phase2-swarm2 worktree were not modified. No commit was made. No GPU, live client, deploy,
instance config or native/Rust build was run by this unit.

Subject: the reverted slice `f75da2b` ("feat(full-primary): once-per-frame auto-exposure gain
pass, opt-in EMA/history validation hooks"), reverted by `1e27d12`, rejection recorded in
`docs/FLEET-WAVE-2026-12-20.md` (Phase 2 rounds 137–138). Evidence:
`bench/matrix-fleet-fp-gain-{new,old}.jsonl` and
`bench/matrix-fleet-fp-gain-{new,old}-live-forest-allon.png`.

## 1. Recommendation

**Drop the E1 once-per-frame gain pass (and do not merge `f75da2b` or a variant of it).**

No concrete offline-provable code bug in the gain pass was found. However, the runtime evidence
that rejected it is also not a clean attribution: the new/old captures were not geometry-matched,
the GPU p50 frame time did not regress, and the image histograms show the exposure gain is
globally correct. Re-adding a "fixed" pass without a root cause would be guesswork. Keep the
existing per-pixel `FullPrimaryAutoExposure()` path in full-primary (known image, no extra pass,
no extra target); it is the safe behavior. The E2/E3 hooks also have no measured runtime win and
were only carried in the same reverted commit; leave them out.

If E1 is revisited in a later slice, the minimum bar is in §5: default **off**, same-build /
same-launch A/B, geometry-settled captures (`captureDelta` zero), gain logging enabled, and an
explicit target initialization/validation pass.

## 2. What the reverted slice did (source audit)

`f75da2b` is intact in git; the shared main tree (`d90b0b4`) has none of it. Its full-primary-only
changes were:

- a 1×1 RGBA16F ping-pong target pair (`gainTextures[0/1]`);
- `FULL_PRIMARY_GAIN_PS` evaluating the same 8×8 highlight-robust log-average once per frame and
  writing `(finalGain, rawGain, avgLum, 1)`;
- a new `tonemap` input at `t1` (`AutoExposure : register(t1)`) multiplied as
  `c *= AutoExposure.Load(int3(0,0,0)).r`, with the old per-pixel helper retained behind
  `PT_FULL_GAIN_PASS=0`;
- an optional gain EMA (`PT_GAIN_HISTORY 1` at the gain `t1`) and a 30-frame
  `dx12RtRadianceStats` readback log;
- E3 history alpha tag + opt-in validity gate and clamp/weight sweep defines.

The slice was default ON for full-primary (`DX12_PT_FULL_PRIMARY=1`); runtime row used
`GAIN_LOG=0`.

### 2.1 Offline audit results (no defect found)

Checked against the concrete failure modes in the audit/lead ask:

- **Sampling coordinates / grid:** `FULL_PRIMARY_GAIN_PS` is identical to
  `FullPrimaryAutoExposure()` in the base tonemap: same `GetDimensions(0,w,h,levels)`, same 8×8
  `(g+0.5)*0.125*w/h` cell centres, same floor/cap, highlight cutoff, lit-count fallback and gain
  clamp. The DXC-built DXIL of the gain shader calls `getDimensions`/`textureLoad` on the **T0**
  resource only; it is not reading the 1×1 target as its input.
- **Tonemap binding:** compiled `tonemap_full_default_gainpass.hlsl` resource table shows
  `LinearColor` at T0 and `AutoExposure` at T1; DXIL loads T0 at pixel `p` and calls
  `textureLoad(T1, mip 0, coord 0,0)` with constant zero coordinates. The pipeline is created
  with `new int[]{3,3}` and `pushDescriptors` receives `[linearTextures[writeIndex],
  gainTextures[gainWrite]]` in that order. The gain pass receives `[linearTextures[writeIndex],
  gainTextures[gainHistory]]` in that order. Other in-tree pipelines already use exactly two
  texture inputs (`ACCUM_PS`, shadow/water passes), so two-input tables themselves are not new.
- **Pass ordering / barriers:** composite (`linear[A]`) → gain pass (`gain[write]`, sampled from
  `linear[A]`) → tonemap (`linear[A]` at t0 + `gain[write]` at t1). `dx12EndRenderPass` restores
  attachments to `COMMON`; `pushDescriptors` calls `transition_texture(..., ShaderRead)` for
  every sampled texture; this is the same path the existing tonemap already used for `linear[A]`.
  No missing transition was identified in `renderer/crates/gpu/src/cmd.rs` (`restore_attachment`,
  `transition`, `push_descriptors`) or `native/src/state.rs` (`begin_render_pass`).
  `PassViewport::for_attachment`/`render_area_for` accept a 1×1 attachment, and the fullscreen
  triangle covers the centre of a 1×1 viewport.
- **Target format / ping-pong / seed:** gain targets are RGBA16F (same format as the composite
  output, supported as render target and SRV), size 1×1; write and history indices are distinct
  and swap once per completed frame; the seed pipeline (`PT_GAIN_HISTORY 0`) ignores t1 while
  the EMA pipeline reads the previous completed target. Default EMA alpha is 0/off, so the
  default run always used the seed pipeline and did not depend on gain history. Default
  `PT_FULL_HISTORY_VALIDATE` is 0, so the E3 tag is compiled to the old constant alpha 1.0 and
  the history clamp/weight macros resolve to the old 0.75/1.25/0.02/0.65.
- **Shader model:** native compiles fragments as `ps_5_1`; the new gain and gain-pass tonemap
  sources also compile cleanly at both `-T ps_5_1` and `-T ps_6_2` with DXC `-WX` (checked
  `gain_gainpass_h0`, `gain_gainpass_h1`, `gain_ema_on_h1`,
  `tonemap_full_default_gainpass`, `tonemap_full_default_old_per_pixel`,
  `full_hist_g1_e1_default_validate`; all OK).
- **ABI / native surface:** unchanged; no new export, descriptor count, UAV or root constant.
  Only `Dx12PathTracePass.java` and tests/docs were in the commit.

So the reverted source does not contain a provable wrong formula, wrong register, wrong
ping-pong or wrong-format bug. What remains is runtime behavior that cannot be reproduced
offline (see §3).

## 3. Re-analysis of the runtime A/B (why the rejection is confounded)

Inputs: `bench/matrix-fleet-fp-gain-new.jsonl` (GAIN_PASS=1) and
`bench/matrix-fleet-fp-gain-old.jsonl` (GAIN_PASS=0), both forest pose, FG off, LOD off,
`DX12_PT_FULL_PRIMARY=1`, DLL `66a7c7db…`. Read-only analysis script (ignored, not committed):
`renderer/target/tmp-test/analyze_gain_failure.py`.

### 3.1 The two runs did not render the same scene

| field (capture point) | new GAIN_PASS=1 | old GAIN_PASS=0 |
|---|---:|---:|
| sections / built / tris | 520 / 1180 / 1,001,018 | 423 / 969 / 790,820 |
| captureDelta uploadTry / uploadOk | 0 / 0 | 2 / 2 |
| fps (75 samples, 2.2 s) | 33.46 | 35.44 |
| GPU frame p50 / mean / p95 ms | 23.80 / 26.33 / 37.02 | 23.68 / 23.85 / 25.14 |
| path_trace p50 / mean ms | 7.20 / 8.09 | 6.85 / 6.90 |
| nrc_update p50 / mean ms | 7.85 / 8.58 | 7.72 / 7.70 |

The captures differ by ~97 sections and ~210k triangles at the same camera; the old run even
uploaded two sections during the capture window. `settle` reached `built` stability but did not
require the scene/tri set to match between launches. The slice touched no scene/TLAS code, so
this is runtime streaming variance — but it means the pixel comparison is **not geometry-matched**
and cannot isolate the gain pass.

The timing claim is also weak: the **GPU frame p50 is essentially identical (23.80 vs 23.68 ms,
+0.5%)**; the mean difference comes from the p95 tail (37.0 vs 25.1 ms), and both `path_trace`
and `nrc_update` show the same tail inflation (their p50s differ by only +0.35 / +0.13 ms). A
constant extra 1×1 pass cannot explain a tail confined to other passes; this looks like
frame/clock/streaming noise over a 75-frame window, not a measured cost of the gain pass. `fps`
33.46 vs 35.44 is within that confound; the data does not establish that the gain pass is
"slower" in steady state.

### 3.2 Image statistics: exposure is globally correct; differences are content/regional

Using `analyze_gain_failure.py` on the two PNGs:

- display-linear channel means: old `(0.1646, 0.2078, 0.2267)`, new `(0.1530, 0.1993, 0.2236)`
  (slightly darker, not blown out);
- per-channel clipped ≥250: old **0.0475%**, new **0.0476%** (identical);
- luminance percentiles old/new: p1 0.33/0.0, p25 36/35.3, p50 84.3/83.0, p75 146/140.3,
  p95 219/217.7, p99 231.7/232.3 — the exposure histogram is essentially the same;
- inverting sRGB + ACES per pixel, the linear-radiance ratio `new/old` has median **1.000**,
  IQR **0.966–1.017**, p1 0.12, p99 4.17. A wrong global auto-exposure gain would move the
  whole histogram/median; it did not.
- The difference is regional, not white noise: the std of block-mean log ratio is still **0.32
  at 64×64-pixel blocks** and 0.40 at 16×16. Region size >64 px is scene-content scale, not a
  1×1 scalar gain. Per-channel log-ratios correlate only 0.80–0.93 with mean abs channel
  difference 0.09–0.15: not a pure per-pixel scalar multiplier (which would make R/G/B ratios
  identical); it is consistent with different geometry/guides and path noise between launches.
- Full-primary is inherently a noisy pure-radiance preview: the existing
  `bench/matrix-fleet-full-primary-auto-path-trace-max-quality.png` capture shows the same kind
  of black/cyan water and sparse black pixels. The old gain capture is a relatively clean
  sample; the new one is a noisier sample.

Runtime notes: the A/B ran with `GAIN_LOG=0`, so there is no logged `gain/raw/avgLum` trace to
compare frames; no failed-run log lines survive in `dll-diag.log` or the factory instance log
archives (only newer runs). We therefore cannot rule out frame-to-frame gain flicker from the
capture alone — only that the captured frame's global exposure is correct and that the claimed
spatial corruption is not explained by a scalar gain error. The 75-frame FPS window is too short
and the scene mismatch too large to support a quality/cost verdict either way.

## 4. Why no fixed slice was implemented

The lead's instruction was to implement a corrected opt-in slice only if a concrete bug was
identified, otherwise report why and recommend dropping. The offline audit above found no
concrete bug in the shader math, bindings, format, ping-pong, seed, pass ordering or state
transitions. The runtime signal is dominated by a non-geometry-matched launch pair, unchanged
p50 GPU time and a noisy preview. Any "fix" now would be a speculative rewrite (for example
clearing the 1×1 targets, switching to RGBA32F, or removing the previous-gain binding) without
evidence that it addresses the observed defect; it would still need a GPU retest and would add
another unverified full-primary-only pass. That is not a safe merge.

## 5. Retest protocol if E1 is ever attempted again

If the owner still wants a once-per-frame gain pass, require all of the following before a
default or merge decision:

1. **Opt-in default OFF**: `DX12_PT_FULL_PRIMARY_GAIN_PASS` default 0; `GAIN_PASS=1` is the
   candidate. Keep `GAIN_PASS=0` as the exact control in the **same jar**, so the only variable
   is the gain evaluation.
2. **Same-launch/geometry-settled A/B**: wait until `scene.atCapture` equals `atLastSample`
   (sections/built/tris and `captureDelta` all zero) for both rows, same world reset/template,
   same warm-up and sample window; capture more than 75 frames (or repeat launches) for timing;
   compare `gpuFrameMs` p50 as well as mean and pass p50s.
3. **Enable the gain trace**: `DX12_PT_FULL_PRIMARY_GAIN_LOG=1` on both variants (or run the
   candidate with it for one diagnostic run), record `gain/raw/avgLum` per logged frame; assert
   the default `GAIN_PASS=0` and `GAIN_PASS=1` gains agree in median and frame-to-frame step.
   Use a blocking log only outside the timed window.
4. **Clear/initialize the new targets explicitly** before first use (`dx12ClearColorTexture` or
   a clear flag) and confirm with the D3D12 debug layer / DRED that there are no
   resource-state, RTV/SRV or view-dimension validation errors.
5. **Image equality on an identical scene**: compare two captures from the same launch/scene
   state (not two launches), at the same pose, with gain logging off for the capture; require
   MAE in the audit's ≤0.1–0.2/255 band. If captures cannot be geometry-matched, use a
   frozen chunk set or compare against the `GAIN_PASS=0` control within the same process.
6. **No default-on until** the equality pass, a steady-state cost win at matched geometry, and
   visual review all agree. If any of those is missing, keep the existing per-pixel path.

## 6. Scope / files

- This branch (`fp-gain-fix`, based on `d90b0b4`) contains only this diagnosis document; no Java,
  native, test, config, script or doc table was changed.
- Main and the other workers' worktrees were not touched. No commit was made.
- Evidence files used (read-only): `bench/matrix-fleet-fp-gain-{new,old}.jsonl`,
  `bench/matrix-fleet-fp-gain-{new,old}-live-forest-allon.png`, `docs/FLEET-WAVE-2026-12-20.md`,
  and git objects `f75da2b`/`1e27d12`.
