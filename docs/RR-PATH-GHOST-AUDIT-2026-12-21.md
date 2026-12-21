# AMD RR denoising of the four path-trace signals — ghost audit (2026-12-21)

Status: **audit + controlled opt-in behaviour change; the root cause of the RR ghost is narrowed,
not proven inside the provider.** No client launch/stop/deploy, GPU test, instance-config edit,
commit or FFX-SDK edit was made. Default mitigation is preserved: guided modulation stays off
(`PT_GUIDED_MODULATION 0`), and the opt-in guided preview now runs on the **raw** path signals by
default (RR skipped for that preview only). Branch `redstone-render`, base HEAD `3bc41da`.

Related: [`GUIDED-PREVIEW-GHOST-2026-12-21.md`](GUIDED-PREVIEW-GHOST-2026-12-21.md) (user report,
A/B, default-off mitigation), [`PT-01-RR-PATH-GUIDES.md`](PT-01-RR-PATH-GUIDES.md) (u7..u9 guides),
[`PATH-TRACE-RR-ALBEDO-2026-12-20.md`](PATH-TRACE-RR-ALBEDO-2026-12-20.md) (albedo-free signals),
[`PATH-TRACE-COLOURED-F0-2026-12-21.md`](PATH-TRACE-COLOURED-F0-2026-12-21.md) (RGB F0 in u9).

## 1. Answer in one paragraph

Nothing in the FFX dispatch is transposed, mis-ordered or double-modulated: the four signals are
handed over in the right order, the u7/u8/u9 guide layouts match `ffx_denoiser.h` and AMD's own
Denoiser sample, depth/motion/jitter/reset/frame-index match the API contract, and the Java
composite applies the first-bounce guide exactly once to signals that are albedo-free. What the
committed captures show is that **RR's denoised buckets are not mean-preserving on this input**:
with RR off the guided gain field over the flat quartz wall is uniform (16 px block-mean gain
std **0.010–0.013**, whole-region std 0.030–0.034); with RR on, the same pose and the same
G-buffer produce **block-face-aligned panels and radial moiré rings** (block-mean std
**0.055–0.065**, whole-region std 0.061–0.074; range ≈0.83–1.05 against 0.89–0.98). RR is
therefore the amplifier, and the guided composite is the amplifier's output stage: it multiplies
the raster carrier by a gain/tint derived from the RR-denoised diffuse bucket, so any low-frequency
structure or noise RR leaves is imprinted on a uniform wall as a translucent "environment" layer
(and the additive specular term is a second, smaller channel of the same kind). Two concrete
input-contract defects in the path shader are identified that make the four-signal input
out-of-distribution for the learned denoiser — an indirect hit-distance of **0 for a continuation
miss** (AMD's sample writes `FP16_MAX`), and a **missing 1/(1−pSpec) normalisation on the bounce-0
diffuse lobe** — but neither has been GPU-tested, and the shader file is outside this unit's write
scope, so they are specified here as the next patch, not applied.

## 2. What was checked against the FFX contract (all verified, no mismatch found)

Sources: `ffx_denoiser.h` (FSDK main = Ray Regeneration 1.2.1) and `denoising.md` §5.1.1/§5.2/§5.3/
§5.4/§5.5, plus AMD's own Denoiser sample (`Samples/Denoisers/FidelityFX_Denoiser/dx12`:
`denoiserrendermodule.cpp`, `shaders/PathTracing.cs.hlsl`, `shaders/DenoisingCompose.cs.hlsl`).
(`native/third_party/fsr4` from the pre-W7 tree is not present in this checkout; the headers/docs
were read from the public SDK repository.)

| Dispatch item | Ours (`dispatch_path_trace`, `rayregen.rs`) | FFX 1.2.1 requirement | Verdict |
|---|---|---|---|
| signal chain | direct diffuse → direct specular → indirect diffuse → indirect specular | same four `FfxApiDenoiserSignal`s | match; `signals_in[0..3]` order and `PathTraceTargets::all()` (`u0` DD, `u1` ID, `u2` DS, `u3` IS) agree |
| signal format | RGBA16F in/out, distinct textures (`rt_path_trace_rr_outputs`), writeback copy | RGBA16F preferred; in ≠ out | match |
| `directDiffuse`/`directSpecular` RGB | albedo-free NEE radiance; alpha = legacy in-band guide (input "Undefined") | first-bounce albedo absent | match; alpha is documented "Undefined" input / "Preserved" output (not consumed per contract) |
| `indirectDiffuse`/`indirectSpecular` RGB | bounce-0 albedo/F0 removed, later bounces kept | first-bounce albedo absent, subsequent applied | match in structure; **estimator defect in §4.2** |
| indirect alpha | first-continuation hit distance, **0 = miss / no continuation** | "ray hit distance" (sample: hit length, **`g_fp16_max` on miss**) | **mismatch, §4.1** |
| `normals` (u7) | RG octa (SignNotZero/OctEncode), B linear roughness, A material type 0 / 1⁄3 / 2⁄3, **world space** | denoising.md §5.3/§5.4; sample encodes `nWorld` and decodes it back to world space | match (`u7` alpha is the *normalised* type; the shared raster G-buffer still writes the legacy raw water id 2.0, but the path route uses u7) |
| `diffuseAlbedo` (u8) | `sqrt(saturate(albedo))`, RGBA16F, full-res | `sqrt(Albedo)` unless `NON_ENCODED_ALBEDO` | match; flag stays clear |
| `specularAlbedo` (u9) | `sqrt(saturate(F0.rgb))`; quartz ≈ 0.2 giving F0 0.04 | `sqrt(SpecularAlbedo)` | encoding match; **content is raw F0, not the BRDF-LUT effective specular albedo of denoising.md §5.5** (`F0·brdf.x + brdf.y`, which the sample uses). Deliberate: the preview re-applies the same u9 as its F0 so the pair stays self-consistent; it is a guide-fidelity gap, not a scaling bug |
| `linearDepth` | shared G-buffer R32F, `clip.w` = view-axis distance in blocks, sky = 0 | signed linear depth; `linearDepthBounds` passthrough outside | plausible; hybrid RR route has always used this same guide. Positive vs sample's `pView.z` sign is consistent with its own bounds `{0.05, 2048}`; not the ghost trigger (raw path is clean with this depth) |
| `motionVectors` | shared G-buffer RGBA16F: `prevUV−curUV` from the capture's `mv_cs`, B = prevLinDepth−curLinDepth | RG `PreviousUV − CurrentUV`, B `PreviousLinearDepth − CurrentLinearDepth` | match (`motionVectorScale = (1,1,1)`; `mv_cs.hlsl` `prevNdc − curNdc`, y-flipped, jitter-cancelled via unjittered `curVP/prevVP` from `invVPJittered` depth) |
| `view`/`projection` | Java camera block: view = `viewRotation·T(−cam)`, projection unjittered | row-major / row-vector, projection unjittered | match; same conversion as the live hybrid route |
| `jitterOffsets` | FSR4 capture Halton jitter in render pixels (±0.5) | subpixel offset in screen pixels | match (`DlssFrameCapture` jitterX/Y are render pixels) |
| `cameraPositionDelta` | `previous_position − current`, from the camera block populated by `dx12RtGbufferFrame` | `PreviousPosition − CurrentPosition` | match |
| `frameIndex` / `flags` | increments per dispatch; 0 + `FFX_DENOISER_DISPATCH_RESET` on reset/resize/config/failure-context | `previous+1`; any jump resets | match. Live `dll-diag.log` confirms both: `frame=0 reset=1 … dispatches=1`, later `frame=203 … 6423 reset=0`, and resets visible as frame restarts (e.g. `frame=69` at 5400, `frame=7` at 6000) |
| `checkerboardOrigin` | 0, no checkerboard flags | 0 | match |
| provider defaults | `stability-bias=1.0`, `max-radiance=65504`, `radiance-clip-std-k=50`, `disocclusion-threshold=0.01`, `gaussian-kernel-relaxation=0`, `cross-bilateral-normal-strength=1.0` (from live log) | sensible defaults | not tuned; the permissive clip leaves the path fireflies (clamp 64) to the network |

**Double modulation: none.** The path shader removes first-bounce diffuse albedo / F0 / Fresnel
(`AddDirectPrimary`, `DirectSpecularWithoutF0`, bounce-0 `throughput`), RR is never handed the
albedo as something to multiply (it only receives them as guides; `NON_ENCODED_ALBEDO` clear), and
`COMPOSITE_PS` multiplies by the decoded guide once (`diffuse = NonNeg(dd+id)*diffuseAlbedo`,
`specular = NonNeg(ds+is)*specularF0`). The defective part is not the count of applications but
what the guided branch does with the result: it never uses it as radiance. It computes a
**luminance-driven gain** `clamp(0.66 + 0.95*diffuseLum, 0.78, 1.55)` (plus a bounded colour tint,
an ambient fill and an additive specular term) and multiplies the *raster carrier*. That is a
different, nonlinear transfer from the denoised bucket to the screen than the path radiance the
denoiser was trained to reconstruct, and it is why structure in RR's output becomes a visible
layer instead of a noise level.

## 3. What the committed captures say (measured, not judged)

`bench/matrix-fleet-flatbox-real-{notrace,nofg,norr}.jsonl|png` are the corrected flatbox A/B rows
of `3bc41da` (same loaded quartz room, `flatbox-loaded-allon`). `notrace` = no path-trace
(modulation irrelevant), `nofg` = path trace + RR on + guided modulation on, `norr` = path trace +
`rt_denoise=0` (RR skipped via no G-buffer) + guided modulation on. I decoded the carrier back to
linear light and divided by the `notrace` capture per pixel, giving the total gain
(`sceneLinear·diffuseGain·tint + fills`)/`sceneLinear`; wall interior only, luma > 0.25.

| Capture (pose `flatbox-loaded-allon`, yaw0) | mean | p5 | p50 | p95 | std | **16 px block-mean std** |
|---|---|---|---|---|---|---|
| RR off (norr) / notrace | 0.931 | 0.885 | 0.929 | 0.988 | 0.031 | **0.011** |
| RR on (nofg) / notrace | 0.920 | 0.832 | 0.911 | 1.046 | 0.070 | **0.061** |

Second box (lower wall, y 820–1000): 0.936/0.034/0.013 (RR off) vs 0.917/0.061/0.055 (RR on).
At yaw28 the whole-box std is dominated by the wall's own shading gradient in both captures
(≈0.16), but the 16 px block-mean std still doubles: 0.055–0.059 (RR off) → 0.098–0.114 (RR on).
The first capture pair is the clean comparison: same room, same pose, same guide/Stage-C code; the
only difference is whether RR replaced the four buckets. The ghost is visible in both yaw0 and
yaw28 (`bench/matrix-fleet-flatbox-real-nofg-flatbox-loaded-yaw28.png`): rectangular panels whose
edges follow the quartz block faces plus concentric ring patterns around points near the horizon.
The panel structure is present in the **diffuse gain** (the ratio map), i.e. it comes from
`dd+id` after RR (times the decoded albedo), not only from the additive specular bucket.

Interpretation, with confidence:

* **Proven from data:** RR on vs RR off, same pose, changes the guided gain field from a nearly
  uniform 0.93 to a ±7 % (std) structured field; the default-off mitigation is what makes the
  screen clean; `rt_path_trace=0` is clean because the modulation never runs.
* **Not proven:** which internal RR step produces the structure (learned spatial/temporal kernel vs
  history). It is deterministic enough to repeat at the same pose after 240 warm-up frames + 416
  sampled frames, and it survives `rt_nrc=0`, `amd_fg=0` and both guide sources (`PATH_GUIDES=raster`
  vs `path-primary` differed by <1/255 mean in `fleet-rr-guides-*`), so it is not NRC, FG, the
  u7..u9 guide content, or history reset timing. It is consistent with the denoiser being fed
  inputs outside the distribution it was trained on (§4).

## 4. Concrete defects found in the RR inputs (shader file, outside this unit's write scope)

`renderer/crates/shaders/hlsl/rt_path_trace.hlsl` was **not edited** (not named in the write
scope). Patch below is the recommendation for its owner; both are CPU-pinned next steps, neither
is claimed to fix the ghost until a GPU A/B says so.

### 4.1 Indirect alpha: a continuation miss is written as hit distance 0

The shader initialises `firstContinuationDistance = 0.0` (line ~2270), keeps 0 when the first
continuation misses (`next.instance == 0u` → `firstContinuationDistance` stays 0, lines 2644–2647),
and writes it to `OutIndirectDiffuse.a` / `OutIndirectSpecular.a` (2699–2701). Primary sky and the
water/glass branch write indirect RGB **and alpha** 0 (2233–2235, 2484–2485). So every secondary
ray that escapes to the sky is reported to RR as "the secondary ray hit at distance 0" — i.e. at
the primary surface point. AMD's sample writes the opposite: `indirectSpecularHitDistance =
g_fp16_max` / `indirectDiffuseHitDistance = g_fp16_max` before the trace (PathTracing.cs.hlsl
391–392) and overwrites with `length(origin − hit)` only on a hit (472, 495); `g_fp16_max` (65504)
is the exposed / no-hit sentinel and is what its own AO derivation divides by (508–510). The header
calls the channel "Indirect diffuse ray hit distance" (output "Preserved"). Our `0 = miss`
convention was a project choice (`PATH-TRACE-RR-ALBEDO-2026-12-20.md` line 24) with no vendor
basis found. A miss is at infinite distance, not zero.

Recommended patch: define `RT_PATH_RR_HIT_DISTANCE_MISS 65504.0`, initialise
`firstContinuationDistance = RT_PATH_RR_HIT_DISTANCE_MISS`, initialise sky/water/specular-only
writes' indirect alpha to the same constant, and keep `0.0` only for "maxBounces == 0 && no ray"
(which is also a no-hit → the same sentinel). Update the CPU mirrors (`path_trace.rs`,
`path_trace_gpu.rs`) and the pins in the docs above. This is a small, isolated change: the
composite never reads the indirect alphas.

### 4.2 Bounce-0 diffuse continuation is missing its 1/(1−pSpec) lobe-probability weight

`pSpec` is the GGX-vs-cosine selection probability (line ~2586). The specular branch divides its
throughput by `pSpec` (2617). The diffuse branch multiplies by `albedo / max(1−pSpec, 1e-4)` only
for `bounce > 0` (2626); at bounce 0 the throughput stays 1.0. Because the albedo-free estimator
must be unbiased for the denoiser to see the radiance it will later re-modulate, the diffuse branch
needs `1/(1−pSpec)` at bounce 0 as well (the sample weights both lobes by their 0.5 selection
probability: `sampleWeight = 0.5f / max(pdf, ε)` at PathTracing.cs.hlsl 458 and 481, for one and
the same reason). With `pSpec = clamp(FresnelSchlick(0.04, N·V), 0.05, 0.95)` the albedo-free
indirect diffuse is biased **low by a factor (1−pSpec)**: ~5 % at normal incidence on quartz, but
0.5–2× at grazing view angles, and up to 20× for smooth/grazing pixels. This is a smooth,
view-dependent bias, not panel-shaped, so it does not explain the ghost on its own; it does mean
the indirect-diffuse input RR sees is not the quantity the composite's gain treats it as.
Patch: in the `else` (diffuse) branch,
`if (bounce == 0) throughput *= 1.0 / max(1.0 - pSpec, 1e-4); else throughput *= albedo / max(1.0 - pSpec, 1e-4);`

### 4.3 Secondary observations (not defects, do not change)

* Direct-signal alphas still carry the 31-bit legacy in-band guide payload (`guideLow/guideHigh`).
  The header says direct-diffuse/specular alpha input is "Undefined" and output "Preserved", so
  RR should ignore the value; the dedicated u6 guide is what the preview decodes. If the provider
  ever starts reading direct alpha, this payload would be garbage to it — a reason to consider
  retiring it once u6 is the only path, not a demonstrated cause.
* u9 is raw F0 (0.04 for quartz → 0.2 after sqrt). `denoising.md` §5.5 recommends the effective
  BRDF-LUT specular albedo (`F0·brdf.x + brdf.y`, sample lines 437–445), which is angle- and
  roughness-dependent and much larger at grazing. Not changed: the preview uses the same u9 copy
  as its F0 multiply, so the two would have to be split first.
* No path-specific history bug was found: `needs_reset` starts true, the first dispatch is
  `frame=0 reset=1`, resets are token-driven (`DX12` motion pulse, `dx12DlssReset`, config,
  failures) and were observed in the live log; the Stage-C preview history is separately guarded
  and re-seeds on any pose/size/frame discontinuity (`historyContinuous`).
* Guide validity on flat dielectric quartz: u7 is the geometric face normal (octa-coded world
  space, roughness 0.70, material type 0), u8 is the sqrt block albedo and u9 is sqrt(0.04); there
  is nothing singular about a flat dielectric that would break the guides themselves. The
  `DX12_RR_PATH_GUIDES=0` control (raster G-buffer guides instead of u7..u9) did not change the
  picture, so guide content is excluded as the trigger.

## 5. Change implemented in this unit — raw signals for the guided-modulation opt-in

Because the flatbox A/B already shows the guided modulation is clean on the raw buckets and
ghosts on the RR-denoised ones, the opt-in guided preview no longer feeds RR into the carrier.
This is the "path tint without RR" mode proposed as next-slice item 1 in
`GUIDED-PREVIEW-GHOST-2026-12-21.md`, implemented natively so that RR, NRC and full-primary keep
their denoised signals everywhere else.

* `renderer/crates/ffx/src/rayregen.rs` — `path_trace_rr_bypass_decision(guided_modulation,
  full_primary, rr_allow, force_bypass)` and the process-cached `path_trace_rr_bypass()` evaluate:
  bypass when `DX12_PT_RR_BYPASS` is truthy (diagnostic, any mode), or when
  `DX12_PT_GUIDED_MODULATION` is truthy and neither `DX12_PT_FULL_PRIMARY` nor `DX12_PT_RR_ALLOW`
  is. Truthiness is the Java `flag()` vocabulary (trimmed, case-insensitive `1|on|true|yes`;
  everything else off). With everything unset the decision is `None`.
* `renderer/crates/native/src/state.rs` — in `rt_dispatch_path_trace`, inside the successful
  path-dispatch arm and **before** the RR block: if `path_trace_rr_bypass()` is `Some(reason)`,
  log once (via `evidence`, so `dll-diag.log`)
  `[rt-denoise] path-trace 4-signal RR bypassed: <reason>; raw path signals kept for this frame's
  preview (no RR dispatch, no denoised writeback)` and skip the RR dispatch/writeback. The four
  raw signals stay as the raygen wrote them; `rt_dispatch_path_trace` still returns `Ok(true)`,
  the TLAS/water/NRC `path_trace_indirect` handoff is unchanged, and the NRC bridge therefore
  trains on raw indirect diffuse while bypassed (same as the RR-off A/B). No new export, handle,
  ABI, root constant or texture.
* `java-mod/.../Dx12PathTracePass.java` — mirrors the rule (`RR_ALLOW_ENV = "DX12_PT_RR_ALLOW"`,
  `RR_BYPASS_ENV = "DX12_PT_RR_BYPASS"`, `guidedRrBypass(...)`, `GUIDED_RR_BYPASS`) and, only when
  `DX12_PT_GUIDED_MODULATION=1` is active, prints one `latest.log` line:
  `[rt-path-trace] guided modulation opt-in: path signals=raw (path-trace RR bypassed;
  DX12_PT_RR_ALLOW=1 re-enables RR)` (or `RR-denoised (…)`), and states that the native
  `[rt-denoise] … RR bypassed` evidence line is authoritative. Nothing else in Java changed;
  the modulation switch, its default-off value and the composite shader text are untouched.

Environment matrix (all read at process start; restart the client to change):

| `DX12_PT_GUIDED_MODULATION` | `DX12_PT_RR_ALLOW` | other | guided preview reads | RR four-signal dispatch |
|---|---|---|---|---|
| unset / 0 (default) | any | — | carrier passthrough (modulation off); full-primary and NRC still get RR | runs, unchanged |
| 1 | unset / 0 | — | **raw** path buckets | **skipped** (bypass line once) |
| 1 | 1 | — | RR-denoised buckets (previous experimental behaviour) | runs |
| any | any | `DX12_PT_RR_BYPASS=1` | raw path buckets (any preview mode) | skipped |
| any | any | `DX12_PT_FULL_PRIMARY=1` (and no forced bypass) | full-primary, RR-denoised | runs |

## 6. Verification run here

```
cd renderer; TEMP=TMP=<repo>/renderer/target/tmp-test
cargo test -p redstone-ffx --lib --offline      -> 159 passed; 0 failed; 0 ignored  (was 157; +2 new)
cargo test -p redstone-native --lib --offline   -> 88 passed; 0 failed; 22 ignored
cargo fmt --all -- --check                      -> clean (exit 0, no diff)
cd java-mod; JAVA_HOME=<jdk-25.0.5.1+2-jre>; GRADLE_USER_HOME=<repo>/.gradle;
TEMP=TMP=<repo>/renderer/target/tmp-test; gradlew.bat test --offline --no-daemon
                                                -> BUILD SUCCESSFUL; 27 suites, 167 tests, 0 failures,
                                                   0 errors, 0 skipped (was 166; +1 new)
```

New tests: `rayregen::tests::path_trace_rr_bypass_is_guided_modulation_opt_in_only` (decision
table + `flag()` vocabulary), `rayregen::tests::path_trace_rr_bypass_is_wired_into_the_native_path_handoff`
(source pins: helper tokens, state.rs static/call/evidence, the bypass sits before the RR block and
before the NRC handoff), `PathTracePreviewModesTest.guidedModulationRunsOnRawSignalsAndRrAllowRestoresTheDenoisedBuckets`
(Java mirror + defaults + log tokens). No test or assertion was removed. DXC was not re-run: no
HLSL file changed.

## 7. Runtime experiment the lead/client owner should run (no GPU access here)

1. **Fix path (default).** No new env. Restart the client, all-on incl. `rt_path_trace=1`,
   `rt_denoise=1`. Expect in `latest.log` no `guided modulation opt-in` line and in `dll-diag.log`
   no `RR bypassed` line, plus the usual `[rt-denoise] path-trace 4-signal dispatch ok: … frame=0
   reset=1 …` and a growing frame index. Flatbox capture should equal the clean default-off
   capture (`flatbox-modulation-off-clean-20261221.png`); RR/NRC/full-primary unchanged.
2. **Opt-in guided preview, new default = raw buckets.** `DX12_PT_GUIDED_MODULATION=1` only.
   Expect `dll-diag.log`: `[rt-denoise] path-trace 4-signal RR bypassed: DX12_PT_GUIDED_MODULATION
   runs the guided preview on the raw path signals …` once, and **no** `path-trace 4-signal
   dispatch ok` line during the run; `latest.log`: `[rt-path-trace] guided modulation opt-in: path
   signals=raw (path-trace RR bypassed; DX12_PT_RR_ALLOW=1 re-enables RR)`. Flatbox static
   yaw0/yaw28 + strafe/stop should look like `flatbox-real-norr-20261221.png` (clean wall, faint
   raw GI at the base), not like `flatbox-real-nofg-20261221.png`.
3. **Confirmation control.** `DX12_PT_GUIDED_MODULATION=1 DX12_PT_RR_ALLOW=1`. Expect the `RR
   bypassed` line **absent** and the `path-trace 4-signal dispatch ok … frame=0 reset=1 …` line
   present; the ghost from `flatbox-real-nofg-20261221.png` should return. This is the A/B that
   proves the RR-denoised bucket is the amplifier at identical pose/inputs with the new code.
4. **After the shader owner lands §4.1/§4.2:** re-run 3 and compare block-mean gain std against
   the 0.061 baseline. If it drops toward the RR-off 0.011 the input contract was the cause; if it
   stays, the remaining explanation is the learned denoiser's response to 1-spp, 2-bounce signals
   with fireflies clamped at 64 and the composite's luminance gain as the amplifier, and the
   guided-modulation default should stay raw-only. (`DX12_RR_STABILITY_BIAS`, `DX12_RR_MAX_RADIANCE`,
   `DX12_RR_RADIANCE_CLIP_STD_K` provider overrides exist for a tuning sweep; none were changed
   here.)
5. Optional guide-fidelity A/B: `DX12_RR_PATH_GUIDES=0` (raster guides) vs default already showed
   no ghost difference; a `DX12_PT_GUIDED_SPECULAR=0` row isolates the additive specular channel.

## 8. Residual risk / not done

* **No GPU or live-client execution in this unit.** The bypass is verified by unit tests, source
  pins and a clean compile only; the runtime lines in §7 are expected, not observed.
* The root cause **inside RR** remains a hypothesis: RR's denoised diffuse bucket has block-scale
  structure that the raw bucket does not. Whether that structure is a learned-filter response to
  out-of-distribution inputs or an internal spatial/temporal weighting of the provider cannot be
  proven from the public SDK (the denoiser is a signed DLL); §7.4 is the discriminating test.
* The two shader defects (§4) are unpatched (file outside write scope) and therefore unverified.
* While the guided opt-in bypass is active, the NRC path bridge trains on the raw indirect-diffuse
  signal (it did the same in the RR-off A/B); `rt_nrc=0` remains independently clean.
* `DX12_PT_RR_ALLOW`/`DX12_PT_RR_BYPASS` are read once per process; changing them needs a client
  restart (same as `DX12_PT_GUIDED_MODULATION` on the Java side). The native rule duplicates the
  Java env names; both sides pin the names in tests, but a future rename must touch both.

## Lead addendum — shader contract defects §4.1/§4.2 patched (not yet GPU-verified)

After this audit, the lead patched `renderer/crates/shaders/hlsl/rt_path_trace.hlsl`:

* Added `#define RT_PATH_RR_HIT_DISTANCE_MISS 65504.0`; `firstContinuationDistance` now
  initialises to it, a first-continuation miss writes it, and the primary-sky / water branches
  write `OutIndirectDiffuse/Specular = float4(0,0,0, RT_PATH_RR_HIT_DISTANCE_MISS)` instead of
  alpha 0. Hit paths still write `next.t` / `nextWater.t`.
* Bounce-0 diffuse continuation now applies `throughput *= 1.0 / max(1.0 - pSpec, 1e-4)`; later
  bounces keep `albedo / (1-pSpec)` as before, and the bounce-0 specular branch `/pSpec` is
  unchanged. This removes the `(1-pSpec)` low bias from the albedo-free indirect diffuse input.
* Pins in `renderer/crates/rt/src/path_trace.rs` updated and extended to cover the miss sentinel
  writes and the new diffuse weight. `redstone-rt --lib` 223 passed, 1 ignored; shader crate
  compile tests green. The release DLL was not rebuilt while the user was in the live client, and
  the effect on the RR ghost is not yet GPU-verified. The default guided-modulation-off
  mitigation and the opt-in RR bypass remain in place. Next: rebuild, then flatbox A/B default /
  `DX12_PT_GUIDED_MODULATION=1` / `+DX12_PT_RR_ALLOW=1` with the corrected inputs and compare
  RR-on block-mean gain structure against the 0.061 (RR on) / 0.011 (RR off) baseline.

### Runtime verification (lead, 15:37–15:45; new DLL `0885eb99…` + jar)

The release DLL was rebuilt with both the opt-in RR bypass and the shader fixes and tested in the
**relocated quartz room at x=2400.5, z=2399** (>=564 blocks from every gfx arena pose):

- **Relocated room builds and default is clean:** `fleet-flatbox2400-default` (amd_fg=0 for
  rendered frames, rt_path_trace=1 rt_denoise=1 rt_nrc=1 effectiveConfig verified): static yaw0,
  yaw28, pitch18 and slow/fast motion captures clean; 42.9/41.1/38.1/39.5/26.1 fps, masks
  raw/resolved 1.0000/0.9990, warnings[]. Evidence
  `docs/evidence/flatbox2400-default-clean-20261221.png`.
- **Opt-in raw guided modulation works and is clean:** env `DX12_PT_GUIDED_MODULATION=1` with no
  allow flag: native diag `[rt-denoise] path-trace 4-signal RR bypassed …`; Java
  `guided modulation opt-in: path signals=raw (path-trace RR bypassed; DX12_PT_RR_ALLOW=1
  re-enables RR)`; flatbox-loaded 55.1/60.9 fps, masks1.0, wall clean with bounded diffuse tint.
  Evidence `docs/evidence/flatbox2400-modraw-clean-20261221.png`.
- **RR still ghosts with corrected inputs:** env `DX12_PT_GUIDED_MODULATION=1
  DX12_PT_RR_ALLOW=1`: native log `[rt-denoise] path-trace 4-signal dispatch ok … frame=204
  reset=0 guides=path-primary` (RR active); wall shows the large panel/moiré ghost again
  (40.8/45.2 fps, masks1.0). Evidence
  `docs/evidence/flatbox2400-modrrfix-ghost-20261221.png`. **The two shader input defects are
  physically correct fixes but are NOT the ghost cause.** The default mitigation (modulation off)
  and opt-in raw-signals path remain required; diagnosing the provider's learned denoise response
  to our low-spp four-signal input is still open.
- **Scripted translation/stop regression on default build:** `fleet-flatbox2400-strafe2-default`,
  amd_fg=0, rt_path_trace=1 rt_denoise=1 rt_nrc=1 verified, no env:
  - `flatbox-strafe-stop` (strafe left-to-right while moving, then stop at capture; cam
    x2400.93 after 125 motion frames): **clean flat quartz wall**, 38.3 fps, masks1.0, no pose
    warnings. Evidence `docs/evidence/flatbox2400-strafe-stop-clean-20261221.png`.
  - `flatbox-forward-stop` (forward then stop; cam z2399.64): 34.7 fps, masks1.0, capture ok.
  - `flatbox-strafe-moving` (capture during strafe; cam x2401.10): **clean wall while moving**,
    40.3 fps, masks1.0. Evidence `docs/evidence/flatbox2400-strafe-moving-clean-20261221.png`.
  - Motion in bench advances through WARMUP/SAMPLE/FPS until capture, so per-frame steps were
    scaled down (dx -0.015, dz +0.02) after the first attempt moved the camera past the wall edge;
    rows confirm camera positions inside the room and warnings[].
- **Live:** `fleet-round51-live` relaunched on final DLL `0885eb99e8ab1e3e733bb06a668b8eef5c3b15c8db7a5bcc6cf35a844e7ca601`
  + new jar, garden pose, max-quality all-on incl. rt_path_trace=1 / amd_fg=1 + guard / RR / NRC,
  **29.9 fps**, masks raw/resolved **1.0000/1.0000**, capture ok; config aligned all-on; client left
  running. Java167 tests; ffx159; rt223; shaders green; DXC guided variants green.
