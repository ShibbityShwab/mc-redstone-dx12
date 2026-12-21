# Guided carrier look/exposure knob — default-off slice (2026-12-21)

Status: **Java-only implementation + CPU tests complete in worktree `carrier-look`
(`swarm/carrier-look`). No client, GPU, deploy, benchmark, or shipped-default change was made by
this slice.** The paired runtime A/B below is the next step and is owned by the lead.

Related evidence: `docs/ATRIUM-EXPOSURE-AB-20261221.md` and
`docs/EXPOSURE-ATRIUM-ROOTCAUSE-2026-12-21.md` established that the default all-on path-trace
passthrough returns the raw raster carrier (`Dx12PathTracePass.COMPOSITE_PS`, guided modulation
off, emission/NRC/rtx_lights ruled out as global causes of the Atrium washout). This slice adds
the missing default-off carrier look stage so that a real paired A/B of that carrier is possible
without silently changing the default image.

## 1. Mechanism

Environment switch: `DX12_PT_GUIDED_CARRIER_EXPOSURE` (one exposure multiplier, default **1.0**).

- Source: `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java`.
- Domain: linear-light multiplier on the **sRGB-decoded guided raster carrier**. It is applied
  at the carrier decode in `COMPOSITE_PS`, so it precedes guided modulation, the additive
  primary-emission term, the coverage lerp and the final `TONEMAP_PS` sRGB encode.
- Default source template (unchanged, still the literal text block):

  ```hlsl
  float3 sceneLinear = SrgbToLinear(scene);
  ```

- Non-default generated statement (for example exposure `0.65`):

  ```hlsl
  float3 sceneLinear = SrgbToLinear(scene) * 0.650000;
  ```

  The generated guided source is the existing `COMPOSITE_PS` chain plus an additional
  `.replace(GUIDED_CARRIER_DECODE, guidedCarrierDecode(GUIDED_CARRIER_EXPOSURE))` before the
  existing emission replacement. At `1.0`
  `guidedCarrierDecode` returns the original decode statement, so the replacement is an exact
  no-op and the generated source is byte-for-byte the previous source. At non-default the
  replacement swaps that one statement; no other line changes and no new declaration is added
  to the shader.
- `COMPOSITE_HISTORY_PS` is derived from `COMPOSITE_PS`, so the Stage-C guided history composite
  inherits the same carrier stage.
- Parsing: `guidedCarrierExposure(String)` delegates to the existing `boundedFinite` parser.
  Null, blank, unparsable and non-finite values fall back to `1.0`. Finite values are clamped
  to **[0.1, 4.0]** (so `0` and negatives become `0.1`; `9` becomes `4.0`). `1.0` is the only
  value treated as the inactive default. The env is read once at class initialization, like the
  other `DX12_PT_*` switches; each arm of a sweep is a separate process launch.
- Once-per-session mechanism log, emitted only when the guided preview is active (the default
  route, `PREVIEW_MODE == MODE_GUIDED`) and exposure is non-default. The flag is
  `guidedCarrierExposureLogged`, set true on first use and reset in `close()` with the other
  per-session log flags:

  ```text
  [rt-path-trace] guided carrier exposure=0.65 env=DX12_PT_GUIDED_CARRIER_EXPOSURE (default 1.0; applied to sRGB-decoded raster carrier before guided modulation/emission; DX12_PT_PRIMARY_EMISSION_SCALE remains independent)
  ```

  At unset/`1.0` no line is emitted and the default log stream is unchanged. The log is written
  to `System.err`, which reaches Minecraft's `latest.log`, not `dll-diag.log`.

### What is scaled, and what is not

- **Scaled:** the `sceneLinear` carrier itself, for every pixel of the guided composite, before
  `#if PT_GUIDED_MODULATION` and before emission. Because the final return is
  `lerp(sceneLinear, NonNeg(outColor), coverage)`, the carrier exposure also applies to
  uncovered/sky pixels (they receive the scaled `sceneLinear`); it is a uniform exposure of the
  whole guided carrier.
- **Emission stays independent.** `DX12_PT_PRIMARY_EMISSION_SCALE` (default `1.0`, clamped
  `[0, 4]`) is orthogonal to this knob. With modulation off the guided output is
  `sceneLinear(exposure) + AcesFitted(PrimaryEmission * emissionScale)`. Lowering carrier
  exposure **does not dim emission**, and changing emission scale does not alter the carrier.
  This is deliberate: the A/B can attribute a carrier change to exposure alone while emission
  remains fixed, and either knob can be swept independently. In particular, with exposure
  `0.65` the additive emission term is numerically identical to exposure `1.0` at the same
  emission scale.
- **Guided modulation opt-in:** when `DX12_PT_GUIDED_MODULATION=1`, the default branch
  `outColor = sceneLinear * diffuseGain * tint` uses the scaled carrier, so the diffuse
  gain/tint term is scaled too. The additive path-evidence fill and specular terms are added
  afterwards and are not scaled by this knob.
- **Full-primary is unaffected.** `FULL_PRIMARY_PS` and `FULL_PRIMARY_HISTORY_PS` never read the
  guided carrier or this replacement; they have their own `DX12_PT_FULL_PRIMARY_EXPOSURE`,
  auto-exposure and tone-map path. The same is true for the material/emission debug views,
  which do not build from `COMPOSITE_PS`.
- **No second knob was added.** A contrast or soft-highlight-shoulder control would be a second
  look stage; a single uniform exposure multiplier is enough to test whether the washout is
  carrier brightness. Keeping the slice to one audited statement preserves the exact default
  source and keeps the first A/B interpretable.

## 2. Default behavior

- Unset or `1.0`: generated guided (`COMPOSITE_PS`, `COMPOSITE_HISTORY_PS`) and full-primary
  sources are byte-for-byte the previous sources; no log line; no shipped config or default
  changed. This is pinned by `PathTraceCarrierExposureTest` (exact string equality, not only
  whitespace-normalized equality) and by the existing `PathTraceHistoryKnobsTest` /
  `PathTracePreviewModesTest` default-source contracts.
- Non-default is strictly an environment-gated look-dev probe; it is not read from
  `Dx12Config`, not exposed in the GUI, and not persisted. A shipped default change would
  require owner visual review and approval after runtime evidence.
- Full-primary behavior is identical to before for every value of this env var.

## 3. Values to sweep

Run at least these arms on the same build and pose (each requires its own launch because the env
is read at class initialization):

| Arm | Environment | Purpose |
|---|---|---|
| A0 control | `DX12_PT_GUIDED_CARRIER_EXPOSURE` unset (or `1.0`) | Current shipped all-on passthrough; its log has no carrier exposure line. |
| A1 | `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.8` | Mild linear exposure reduction (about -0.32 EV). |
| A2 | `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.65` | Primary candidate: about -0.62 EV on the linear carrier. |
| Optional A3 | `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.5` | Stronger bound (-1 EV) to see whether brightness alone recovers contrast or crushes shadows. |
| Optional orthogonality check | `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.65` with `DX12_PT_PRIMARY_EMISSION_SCALE=0` | Confirms emission and carrier knobs act independently; emission-off alone was already measured at MAE 0.89 vs control. |

Keep every other value at the factory all-on config used for the Atrium evidence, including
`rt_path_trace=1`, `rt_nrc=1`, `rt_denoise=1`, `rtx_lights=1`, `hdr=1`, and the same showcase
scenario/capture settings. Do not change the DLL or jar between arms of one sweep; this slice is
Java-only and the native build is untouched.

## 4. Runtime A/B protocol (for the lead; not executed here)

1. Build/package the worker commit on `swarm/carrier-look` through the normal lane. Do not mix
   jars between arms. Confirm the factory/client lease and instance ownership rules before
   launching (this worker did not launch anything).
2. For each arm, launch the client/factory matrix with only the environment above changed.
   Arm order should be serial and repeat A0 at the end if drift is suspected. Capture the hero
   pose from `docs/ATRIUM-EXPOSURE-AB-20261221.md` (Atrium, 2560x1440 all-on, `amd_fg=1`,
   geometry-settled capture) plus at least one non-Atrium showcase scene to check that a uniform
   exposure does not over-darken normal scenes.
3. Verify mechanism before reading the image: A1/A2/A3 must each print the one-time
   `[rt-path-trace] guided carrier exposure=<value> env=DX12_PT_GUIDED_CARRIER_EXPOSURE ...`
   line in `latest.log`; A0 must not. All arms must show the same default preview mechanism
   lines (`primary emission=RGBA16F ...`, `path signal mode=...`) and no preview-mode change.
   If a line is missing, the env did not reach the JVM or the preview was not the guided route;
   do not read that capture as an exposure arm.
4. Record per arm: PNG capture(s), JSONL row, mean RGB, luma mean / p50 / p90 / p99, threshold
   fractions (e.g. luma >= 200, >= 220, >= 230, >= 250), any-channel and all-channel >= 250,
   MAE vs A0 and a difference/contact-sheet image. Keep the JSONL evidence under a dated
   `docs/evidence/...` directory as in the prior Atrium A/B.
5. Pre-registered reading (do not reverse it after seeing images): if A1/A2 lower mean luma and
   the high-luma fractions while retaining texture/detail and not crushing shadows, that is
   evidence the washout is carrier exposure and identifies a candidate look value. If they
   darken uniformly without recovering contrast or detail, or harm non-Atrium scenes, uniform
   exposure is insufficient and the next slice is a tone/highlight-shoulder or path-traced
   primary radiance change. A default change is only a candidate after owner review; it is not
   made by this slice.
6. Optional check: compare the 0.65 arm with emission scale 0 and `0.65` alone. Emission pixels
   should differ only by the emission-off delta already measured; carrier-only pixels should
   move by the exposure amount.

## 5. Tests and verification (this slice)

New `java-mod/src/test/java/com/xgdt/dx12/dx12/PathTraceCarrierExposureTest.java` (plus the
test-only `PathTraceCarrierExposureProbe.java` helper) pins:

- env name, default `1.0`, bounds `0.1`/`4.0`, and static wiring;
- parser fallback for unset/blank/unparsable/non-finite values and clamping at both ends;
- `guidedCarrierDecode(1.0f)` returning the exact original statement and non-default values
  producing the multiplicative scale literal;
- **exact byte-for-byte** equality of the generated default `COMPOSITE_PS` and `FULL_PRIMARY_PS`
  with their previous sources (one occurrence of the unscaled decode, no new text at `1.0`);
- the non-default replace is chained into the `COMPOSITE_PS` initializer (before the unchanged
  emission replace) and only on `COMPOSITE_PS`
  (history inherits it; full-primary does not);
- simulated non-default source contains the scaled carrier before modulation/emission and keeps
  the emission statement independent and untouched;
- the once-per-session log is gated to the guided preview + non-default value and reset in
  `close()`;
- a fresh JVM launched with `DX12_PT_GUIDED_CARRIER_EXPOSURE=0.65` actually generates the scaled
  guided source while full-primary source is exactly unchanged.

Existing tests and assertions were not removed or weakened. Runtime CPU commands/results are
recorded in the worker report and commit message; the worker does not claim any image effect.

## 6. Limits / residual risk

- Uniform exposure is a **look-dev probe**, not a solution to missing path-traced primary
  radiance. It cannot add bounced light, contact shadow, reflection detail or geometry; it only
  scales what the raster carrier already contains before the existing encode.
- It has no highlight shoulder, local adaptation, contrast curve or material-aware treatment.
  Scaling linear values uniformly can deepen shadows and reduce bright-end separation; a
  pleasing result on Atrium may not generalize. Sweep non-Atrium scenes before any proposal.
- Because it scales the sRGB-decoded carrier, low-exposure arms may expose banding/noise already
  present in the 8-bit carrier (the decode saturates/clips at 1.0 before scaling; it cannot
  recover clipped raster highlights).
- Emission remains independent by design: a low-exposure arm will show relatively stronger
  additive emission on emissive pixels. That is intentional for orthogonality and must be read
  as such; use emission scale 0 for a carrier-only view if needed.
- Runtime effect is unmeasured here. Only a paired GPU/client A/B on the same build and pose can
  decide whether the washout is recoverable by carrier exposure; no runtime claim is made.
- The env is process-global and read once; changing it requires relaunching the JVM. A default
  change needs owner approval and is out of scope for this worktree.
- No native code, ABI pins, shipped defaults, config, or GUI were changed; no push/merge was
  performed.
