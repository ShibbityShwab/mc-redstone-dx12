# Full-primary quality improvements — E1 gain pass, E2 exposure EMA, E3 history validity (2026-12-21)

Scope: opt-in `DX12_PT_FULL_PRIMARY=1` only. Baseline `913f5eb` (`main`). No default guided,
material/emission debug, NRC-only, native/Rust/HLSL, config/UI, bench, LOD or FFX/NRC code changed.
No live client, deploy, GPU test or instance config was touched by this unit.

Companion docs: `FULL-PRIMARY-AND-TIMING-AUDIT-2026-12-21.md` (E1/E2/E3), `PATH-TRACE-PREVIEW-MODES.md`
§1/§10 (env table, verification summary), `PT-08-PRIMARY-EMISSION.md` (unchanged emission contract).

## 1. What changed

Files changed:

- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java` — full-primary-only gain pass,
  gain EMA, gain readback log, history coverage/guide-tag gate, clamp/weight sweep defines and
  env parsers. All new switches are read once at class initialization into `static final` fields.
- `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceFullPrimaryQualityTest.java` — new parser,
  CPU-mirror, shader, resource/wiring and history-gate contracts (4 existing tests updated, 3 new
  tests added).
- `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTracePreviewModesTest.java` — full-primary return
  token now carries the optional `historyTag` alpha; the guided/history assertions are unchanged.
- `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTracePrimaryEmissionTest.java` — full-primary
  return token updated from the old constant alpha to `historyTag` (the emission-before-return
  ordering assertion is unchanged; `historyTag` is 1.0 when validation is off).
- `docs/PATH-TRACE-PREVIEW-MODES.md` — Round 27 summary, env switch table rows, §10 verification
  summary.
- `docs/FULL-PRIMARY-QUALITY-IMPROVEMENTS-2026-12-21.md` — this file.

No test was removed or skipped, and no existing assertion was weakened: the changed string pins
track the new alpha/tag return and the parameterized history constants.

## 2. E1 — auto exposure once per frame (default for full-primary)

### Before

`TONEMAP_FULL_PRIMARY_TEMPLATE_PS` evaluated `FullPrimaryAutoExposure()` at **every tone-map
pixel**: 64 `LinearColor.Load` samples + 64 `log` calls per pixel (about 236 M loads/frame at
2560×1440, even if cached). The gain was GPU-only and unlogged.

### After

A new `FULL_PRIMARY_GAIN_PS` full-primary-only shader runs as a 1×1 pass between the linear
composite/history pass and the tone-map. It computes the **same** 8×8 stratified
highlight-robust log-average:

```
for gy/gx in 0..7:
    (sx,sy) = min((g+0.5)*0.125*extent, extent-1)
    lum = clamp(dot(max(LinearColor.Load(sx,sy).rgb,0), Luma), 0.01, 64.0)
    logAll += log(lum); if (lum <= 0.75) { logLit += log(lum); litCount++; }
avgLum = exp((litCount >= 8) ? logLit/litCount : logAll/64)
rawGain = clamp(AUTO_KEY / max(avgLum, 0.01), 0.05, 8.0)
```

- Two 1×1 **RGBA16F** ping-pong targets (`rt-path-trace auto exposure 0/1`) are allocated with the
  full-primary targets and closed with them. RGBA16F keeps the target readable by the existing
  `dx12RtRadianceStats` export (which decodes RGBA16F) and is far finer than one 8-bit display
  step for gains in `[0.05, 8.0]` and average luminance in `[0.01, 64.0]`.
- The gain target is exposed as tone-map `t1` (`AutoExposure : register(t1)`), independent of the
  reconstruction/history SRVs (the full-primary composite STILL binds only `t0..t8` at its own
  pipeline; the tone-map is a separate 1-SRV or 2-SRV fullscreen pipeline).
- Target channels: **r = final/smoothed gain** (what the tone-map multiplies by), **g = raw
  per-frame gain**, **b = highlight-robust average luminance**, a = 1. The tone-map uses
  `c *= AutoExposure.Load(int3(0,0,0)).r`.
- `DX12_PT_FULL_PRIMARY_GAIN_PASS=0` compiles out the gain pass and restores the old
  `c *= FullPrimaryAutoExposure()` per-pixel path. `DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0`
  compiles out both and keeps the manual-only `PT_EXPOSURE` path unchanged.
- No new native export, descriptor table slot, ABI field, UAV, HLSL file or render-graph change:
  the gain pass is two Java-recorded fullscreen draws with the existing `FULLSCREEN_VS` and
  `createPipeline`/`pushDescriptors`.
- Cost: 64 loads + 64 logs **per frame** in a 1×1 draw instead of per tone-map pixel; one
  additional 1×1 render pass and one 2-SRV tone-map descriptor push. The gain target is RGBA16F,
  so the gain is quantized to half precision (relative error ≤ ~0.05 % at gain 4.0) instead of
  FP32; expected display difference is well below one 8-bit step (the audit's MAE target is
  ≤0.1–0.2/255; a near-zero diff is expected because the sample set and formula are identical).

### Gain logging / exposure

- `DX12_PT_FULL_PRIMARY_GAIN_LOG` (default on) reads the **previous completed** 1×1 target through
  `Dx12Native.dx12RtRadianceStats` — the existing blocking five-band diagnostic export, expecting
  RGBA16F — and prints one `System.err` line to `latest.log`:
  `[rt-path-trace] full-primary auto-exposure gain=4.0000 raw=3.5000 avgLum=0.0250 key=0.100 ema=0.250 stepClamp=2.0 frame=120 (1x1 RGBA16F readback: r=finalGain,g=rawGain,b=avgLum)`.
  The summary's band-0 RGB means are parsed as `(final, raw, avgLum)` by `parseGainBandStats`;
  failures log `gain readback unavailable ... summary=...` instead of a fake value.
- `DX12_PT_FULL_PRIMARY_GAIN_LOG_INTERVAL` (default 30 frames, clamped `[1, 600]`) sets the
  diagnostics cadence. The readback is blocking (`deviceWaitIdle`), so it lands on a diagnostics
  cadence inside the harness warm-up, not every frame; set `DX12_PT_FULL_PRIMARY_GAIN_LOG=0`
  for a clean throughput A/B.
- One-time mechanism lines at first full-primary dispatch:
  - `preview mode=FULL_PRIMARY ... exposureEval=gain-pass-1x1|per-pixel-8x8 emaAlpha=<a>
    emaStepClamp=<s> gainLog=every-30-frames|off ... historyValidate=on|off
    historyClamp=<lo>/<hi> historyBias=<b> historyWeight=<w>`
  - `full-primary auto-exposure gain pass=1x1 (once per frame) target=WxH->1x1 RGBA16F
    channels=r:finalGain,g:rawGain,b:avgLum; ema=off|on alpha=<a> stepClamp=<s>
    history=previous-gain|seed/raw; log=every-30-frames|off`
- The GPU-computed gain is now readable/loggable (previously impossible). The CPU mirror
  `exposureEmaGain` and `autoExposureGain` are tested; the shader itself is not executed here.

## 3. E2 — auto-exposure temporal stability (opt-in, default off)

- `DX12_PT_FULL_PRIMARY_EXPOSURE_EMA` is the EMA alpha in `[0,1]`: blank/0/off = 0 (off),
  `on`/`true`/`yes` = 0.25, numeric values clamped to `[0,1]`, invalid/non-finite -> 0.
- Shader (`PT_GAIN_HISTORY 1`, only compiled when alpha > 0 and the continuity gate passes):
  `mixed = lerp(prev, raw, alpha); mixed = clamp(mixed, prev/step, prev*step); gain =
  clamp(mixed, 0.05, 8.0);` where `step = max(PT_FULL_EXPOSURE_EMA_STEP, 1.0)`.
- `DX12_PT_FULL_PRIMARY_EXPOSURE_EMA_STEP` is the maximum per-frame gain ratio, default **2.0**
  (gain at most doubles/halves per frame), clamped `[1,16]`; `0`/`off` disables the ratio clamp
  via the sentinel `1000000.0` (`1` freezes the gain). Invalid/non-finite falls back to 2.0.
- Reset / reseed rules (`gainHistoryContinuous`): first gain frame, failed dispatch, frame gap
  (`frameIndex != lastGainFrame + 1`), render-size change, mode change, or a single-frame camera
  translation larger than `FULL_PRIMARY_EXPOSURE_TELEPORT_DISTANCE = 16.0` blocks. Rotation/pan/
  walking keep the EMA (the EMA history is independent of the exact-static Stage-C history gate,
  which still requires the camera pose to be identical).
- On a reseed frame the Java side selects the `PT_GAIN_HISTORY 0` pipeline, so the raw gain is
  written and the next frame can smooth from it. The previous `valid` latch is cleared before
  dispatch and only set after the tone-map pass completes; a failed frame therefore resets the
  EMA on the next attempt.
- Default is **off** (`FULL_PRIMARY_EXPOSURE_EMA_DEFAULT = 0.0`), so the default full-primary
  image is the per-frame gain as before. The audit's suggested sweep alpha is 0.25 (`on`).

## 4. E3 — history coverage/guide validity and clamp/weight sweep hooks

### Coverage + guide-material tag (opt-in gate)

`FULL_PRIMARY_PS` now ends with `float historyTag = ...; return float4(radiance, historyTag);`.
With `PT_FULL_HISTORY_VALIDATE 1`, the alpha channel holds:

- `0.0` for a sky/uncovered pixel (`covered == false`);
- `0.5 + 0.5 * (hash & 255)/255` for a covered primary hit, where the hash mixes the quantized
  decoded guide: `round(saturate(diffuseAlbedo) * 255)` (8-bit) and
  `round(saturate(specularF0) * 127)` per RGB channel (7-bit). This is deterministic per
  material and changes when the jittered silhouette flips coverage or the guide material changes.

With validation off (default), `historyTag` is compiled as the historical constant `1.0`, so the
default full-primary source is behaviorally identical to before apart from the named alpha local.

`FULL_PRIMARY_HISTORY_PS` (built from `FULL_PRIMARY_PS` by the existing replacement) now does:

```
lo = max(0, current.rgb * PT_FULL_HISTORY_CLAMP_LO - PT_FULL_HISTORY_BIAS);
hi = current.rgb * PT_FULL_HISTORY_CLAMP_HI + PT_FULL_HISTORY_BIAS;
ch = clamp(hist.rgb, lo, hi);
#if PT_FULL_HISTORY_VALIDATE
    curCovered = current.a >= 0.5; histCovered = hist.a >= 0.5;
    validTag = curCovered == histCovered && abs(current.a - hist.a) <= 0.0015;
    if (!validTag || any(isnan(hist.rgb)) || any(isinf(hist.rgb))) return current;
#endif
current.rgb = lerp(current.rgb, ch, PT_FULL_HISTORY_WEIGHT);
```

- Coverage mismatch (covered↔sky) rejects the history sample, so a previous covered frame cannot
  smear a dark hole into newly uncovered sky and a previous sky sample cannot brighten a newly
  covered edge. Material-tag mismatch rejects history at jittered albedo/F0 edges; non-finite
  history is always rejected. `return current` means the fresh reconstructed (and spatially
  denoised + emissive) radiance is used, never zero.
- `DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE` default **off**: the gate is env-gated per the audit
  and is not enabled by default from static captures alone. With it off, three added defines still
  evaluate to the old constants (0.75/1.25/0.02/0.65), producing the old clamp/mix text
  byte-for-byte in value.
- Tag quantization: 256 hash levels in the covered range (half-precision alpha step ~0.0005);
  acceptance tolerance 0.0015 is larger than half-ULP rounding and smaller than one adjacent
  level (~0.00196). A hash collision has probability ~1/256 for a genuinely different material —
  residual risk documented below.
- The `historyTag` alpha write is harmless to the tone-map (it reads `.rgb` only). The Stage-C
  guided history (`COMPOSITE_HISTORY_PS`) and guided/default pipeline sources are unchanged and
  never receive `PT_FULL_HISTORY_*` defines.

### Clamp / weight sweep hooks (full-primary only, defaults unchanged)

| Env | Define | Default | Valid range |
|---|---|---|---|
| `DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_LO` | `PT_FULL_HISTORY_CLAMP_LO` | 0.75 (old `current*0.75 - 0.02`) | finite float clamped `[0,1]` |
| `DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_HI` | `PT_FULL_HISTORY_CLAMP_HI` | 1.25 (old `current*1.25 + 0.02`) | finite float clamped `[1,10]` |
| `DX12_PT_FULL_PRIMARY_HISTORY_BIAS` | `PT_FULL_HISTORY_BIAS` | 0.02 | finite float clamped `[0,1]` |
| `DX12_PT_FULL_PRIMARY_HISTORY_WEIGHT` | `PT_FULL_HISTORY_WEIGHT` | 0.65 | finite float clamped `[0,1]` |

Invalid/blank/non-finite values fall back to the defaults. Defines are prepended **only** to
full-primary composite/history pipelines (`fullPrimaryHistoryDefine()`); guided/default source
text is never prefixed.

## 5. Scope guarantees

- **Default guided preview** (`DX12_PT_FULL_PRIMARY` unset): `PREVIEW_MODE == MODE_GUIDED`; the
  composite/history shaders are the unchanged `COMPOSITE_PS`/`COMPOSITE_HISTORY_PS`, the tone-map
  is the unchanged `TONEMAP_PS` with a single `{3}` input, and no `PT_FULL_*`/`PT_GAIN_HISTORY`
  define is prepended. `fullPrimaryHistoryDefine`/`fullPrimaryGainDefine` are only applied inside
  `mode == MODE_FULL_PRIMARY` branches.
- **Material/emission debug** paths never use history and are not full-primary; unchanged.
- **NRC-only** (`DX12_PT_SIGNAL_MODE` auto + no consumers) is unaffected: no env/static change to
  `SIGNAL_MODE_NRC_ONLY`/`GUIDED_RR_BYPASS`; no new dispatch, buffer or descriptor.
- **Default full-primary behavior:** auto exposure on, gain pass on (once per frame), gain EMA
  **off**, history validation **off**, clamp/weight defaults 0.75/1.25/0.02/0.65, ACES, denoise
  1.0. The only default behavioral change is E1: same statistic/sample set evaluated once per
  frame instead of per pixel, quantized to FP16; `DX12_PT_FULL_PRIMARY_GAIN_PASS=0` restores the
  old evaluation exactly.
- **Reinhard** remains opt-in via `DX12_PT_FULL_PRIMARY_TONEMAP=reinhard` (default untouched).

## 6. Verification run by this unit

Environment: `JAVA_HOME=<workspace>\remixfeas\jdk\jdk-25.0.5.1+2`,
`GRADLE_USER_HOME=<repo>\.gradle`, `TEMP=TMP=<repo>\renderer\target\tmp-test`, Gradle offline,
`--no-daemon`. No GPU, live client, deploy, instance config or native/Rust build was run.

### 6.1 Full Java build/tests (offline)

Command:

```powershell
java-mod\gradlew.bat -p java-mod build --no-daemon --offline
```

Result: `BUILD SUCCESSFUL` exit 0. Test XML roll-up: **29 suites, 180 tests, 0 failures, 0
errors, 0 skipped**. (Round 26 recorded 25 suites / 156 tests; the new `PathTraceFullPrimaryQualityTest`
methods and the other in-tree tests are included in this count.)

### 6.2 Targeted path-trace tests (defaults)

```powershell
java-mod\gradlew.bat -p java-mod test --tests 'com.xgdt.dx12.dx12.PathTracePreviewModesTest' --tests 'com.xgdt.dx12.dx12.PathTraceDedicatedGuideTest' --tests 'com.xgdt.dx12.dx12.PathTracePrimaryEmissionTest' --tests 'com.xgdt.dx12.dx12.PathTraceEmissionDebugTest' --tests 'com.xgdt.dx12.dx12.PathTraceFullPrimaryQualityTest' --tests 'com.xgdt.dx12.dx12.PathTraceColouredF0Test' --no-daemon --offline
```

Result: `BUILD SUCCESSFUL` exit 0; **34 tests, 0 failures** (QualityTest now 7 tests, PreviewModes 8,
DedicatedGuide 4, PrimaryEmission 4, EmissionDebug 4, ColouredF0 7).

### 6.3 Targeted tests with env overrides

Same targeted command with `--rerun-tasks` and env:
`DX12_PT_FULL_PRIMARY_AUTO_EXPOSURE=0 DX12_PT_FULL_PRIMARY_AUTO_KEY=0.2
DX12_PT_FULL_PRIMARY_TONEMAP=reinhard DX12_PT_FULL_PRIMARY_DENOISE=0.5
DX12_PT_FULL_PRIMARY_EXPOSURE=0.75 DX12_PT_FULL_PRIMARY_GAIN_PASS=0
DX12_PT_FULL_PRIMARY_EXPOSURE_EMA=0.4 DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE=1
DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_LO=0.6 DX12_PT_FULL_PRIMARY_HISTORY_CLAMP_HI=1.4
DX12_PT_FULL_PRIMARY_HISTORY_WEIGHT=0.8` (with `DX12_PT_FULL_PRIMARY` **unset**, because the
existing guided-RR test asserts the default non-full-primary `GUIDED_RR_BYPASS`):
`BUILD SUCCESSFUL` exit 0, 34 tests. This proves the env parsers/static builders follow the
overrides and the generated shader sources/defines do not depend on the defaults.

### 6.4 DXC shader variant compile

`renderer/target/tmp-test/extract_pt_shaders_r27.py` (verification aid, ignored/untracked) mirrors
the Java text blocks, the `FULL_PRIMARY_HISTORY_PS` string replacement and all define prefixes,
then compiles each source with `dxc.exe -T ps_6_2 -E main -WX -Fo ...` (Windows SDK
10.0.26100.0). Result: **compiled=116 failures=0**, exit 0. Variants cover:

- 16 guided composite/history (guide 0/1 × emission 0/1) — unchanged source;
- default guided `TONEMAP_PS`;
- 4 option sets × 2 guide × 2 emission × 3 history sets (validate off / validate on / wide
  clamp) + template-defaults full-primary non-history shaders;
- full-primary history with default/manual options × 3 history sets, guide/emission coverage;
- full-primary tone-map with auto-on gain-pass, old per-pixel, auto-off, Reinhard, EMA-on and
  EMA-step-disabled define combinations;
- gain shader seed/history (`PT_GAIN_HISTORY 0/1`), gain-pass on/off, EMA on/off, disabled step,
  template defaults.

This is syntax/intrinsic checking only; no shader was dispatched on a GPU.

## 7. Expected runtime A/B (for the lead's quiet-client run)

Use a fixed pose/geometry (stable TLAS, warm-up/settle) and restart the client between variants
(all switches are class-init reads). Suggested pairs:

1. **E1 default vs old per-pixel**: `DX12_PT_FULL_PRIMARY=1` vs
   `DX12_PT_FULL_PRIMARY=1` + `DX12_PT_FULL_PRIMARY_GAIN_PASS=0`. Expected: same exposure and
   reconstruction within half-precision gain rounding (target display MAE ≤0.1–0.2/255; near 0
   expected), lower full-primary tone-map cost in a geometry-matched `gpuFrameMs`/fps A/B; the
   once-per-30-frame blocking gain readback should be removed for the clean cost row with
   `DX12_PT_FULL_PRIMARY_GAIN_LOG=0`. Evidence line:
   `full-primary auto-exposure gain pass=1x1 ... history=seed/raw` vs the mode line
   `exposureEval=per-pixel-8x8`.
2. **Gain trace**: default with log on; collect the `full-primary auto-exposure gain=...` lines
   over ~600 static frames (10 samples at 30-frame cadence). `raw` is the per-frame grid gain and
   `g`/`r` diverge only when the EMA is on.
3. **E2 EMA**: `DX12_PT_FULL_PRIMARY_EXPOSURE_EMA` unset vs `0.25` (and its step clamp default
   2.0; optionally `EXPOSURE_EMA_STEP=0/off`). Static 600-frame trace: frame-to-frame step p95/
   stddev of `gain`; pan/teleport for lag. Expected: lower raw jitter with EMA, smooth adaptation,
   reseed line `history=seed/raw` after a camera cut/teleport; no static-pose mean shift expected.
4. **E3 validation**: `DX12_PT_FULL_PRIMARY_HISTORY_VALIDATE` unset vs `1` at the same pose.
   Expected: less covered/sky edge smear and no black holes; inspect silhouette crops and
   `flatbox-strafe`/`max-quality-motion` for ghosting. Then sweep
   `HISTORY_WEIGHT` (e.g. 0.8) and `HISTORY_CLAMP_LO/HI` (e.g. 0.5/1.5) with validation on for
   geometry-identical static captures; any ghosting is an immediate reject and nothing becomes a
   default without review.
5. **Look-only Reinhard**: `DX12_PT_FULL_PRIMARY_TONEMAP=reinhard` unchanged (ACES default);
   no default look change.

Mechanism lines expected (latest.log, first full-primary dispatch):

```
[rt-path-trace] preview mode=FULL_PRIMARY env=DX12_PT_FULL_PRIMARY=1 exposure=1.0 autoExposure=on autoKey=0.1 exposureEval=gain-pass-1x1 emaAlpha=0.0 emaStepClamp=2.0 gainLog=every-30-frames tonemap=aces denoise=1.0 formula=... transfer=autoExposure*exposure->ACES->sRGB; history=Stage-C historyValidate=off historyClamp=0.75/1.25 historyBias=0.02 historyWeight=0.65
[rt-path-trace] full-primary auto-exposure gain pass=1x1 (once per frame) target=WxH->1x1 RGBA16F channels=r:finalGain,g:rawGain,b:avgLum; ema=off alpha=0.0 stepClamp=2.0 history=seed/raw; log=every-30-frames
[rt-path-trace] full-primary auto-exposure gain=4.0000 raw=3.5000 avgLum=0.0250 key=0.100 ema=0.000 stepClamp=2.0 frame=30 (1x1 RGBA16F readback: r=finalGain,g=rawGain,b=avgLum)
```

(Values are illustrative; the readback logs the previous completed 1×1 target.)

## 8. Residual risks / not done

- **No GPU runtime verification.** This unit ran no DXC-dispatched shader, no client and no
  benchmark. The gain pass uses existing Java pipeline/bind helpers and a 1×1 RGBA16F render
  target, but its actual GPU execution, target-state transitions, `dx12RtRadianceStats` readback
  timing/values and the FPS delta are unverified until the lead's rebuilt-DLL run. The fallback
  `DX12_PT_FULL_PRIMARY_GAIN_PASS=0` is the immediate safety switch.
- **Gain readback is blocking and intentionally stale by one completed frame.** It runs only on
  the 30-frame cadence and only when the previous gain pass succeeded; a slow/absent readback
  logs `unavailable` rather than affecting rendering. Disable with
  `DX12_PT_FULL_PRIMARY_GAIN_LOG=0` for clean timing.
- **Half-precision gain target.** RGBA16F quantization can produce sub-8-bit display differences
  vs the old FP32 per-pixel gain; this is expected and bounded by the audit's MAE target. If the
  lead's equality capture shows a visible difference, the env fallback restores FP32 per-pixel
  evaluation; switching the 1×1 targets to RGBA32F would require a different readback path for
  the log (not changed here to avoid native edits).
- **EMA default off; adaptation lag is untuned.** Alpha 0.25 and ratio clamp 2.0 are proposals
  from the audit, not GPU-tuned. Static captures cannot decide; motion/teleport A/B is required
  before any default change. EMA history tracks camera motion under 16 blocks/frame but does
  not reproject, matching the existing static history limitation.
- **History validation tag hash is lossy (256 levels).** Different materials can collide with
  probability ~1/256; same-material tag stability depends on the guide being deterministic under
  the same decoders (dedicated RGBA8/RGBA16F guide). Validation is default off and must be
  reviewed on edge/silhouette and motion captures. The tag lives in alpha only when validation is
  on; old capture/artifact buffers are not reused across processes.
- **`historyContinuous` still requires an exact static camera** for Stage-C history; the new
  validation gate does not add motion reprojection. History weight/clamp sweeps can increase
  ghosting on animated water/entities/sun motion; all sweep variants stay opt-in.
- **Test count in docs.** The full-build XML roll-up (29 suites / 180 tests) includes the other
  in-tree Java suites; this unit did not add an independent XML parser/committed test-count
  snapshot.
- **No changes to default guided, debug, NRC-only or Reinhard default.** Those remain as audited;
  no exposure-target (`AUTO_KEY`) retune was performed.
