# RT-composite — opt-in gated re-application (`DX12_RT_COMPOSITE=1`)

Status: **implementation + CPU/shader contract tests only; no client and no GPU were used.**
The first RT-composite attempt (`swarm/rt-composite` `1c86153`; also `ba350c6` in main history) was
reverted by `77d725b`; it is **not** in main. This change re-applies the same three contract
fixes to the current Rust-only tree (`redstone-render` `a954704`, branch
`swarm/res-rt-options`) **behind one opt-in switch, default off**, so the shipped path stays
byte-for-byte the pre-change behaviour. No C++/`native/` file is added or changed: `native/`
remains absent from the working tree. The Java composite is shared by the C++ oracle and the
Rust DLL; the two HLSL fixes are Rust-owned.

All visual effects below are **pre-registered, not measured**. The client A/B commands are in §6.

## 1. The switch

| environment variable | default | enabled values | read by |
|---|---|---|---|
| `DX12_RT_COMPOSITE` | **off** | `1`, `on`, `true`, `yes` (trimmed, case-insensitive) | Java `RtOptions.RT_COMPOSITE` once at class init; Rust `redstone_shaders::options::rt_composite_enabled()` per process (G-buffer session + FFX runtime) |

Set it in the shell that launches the client (the offline client inherits the environment). One
variable switches all four consumers together:

| consumer | default (off) | `DX12_RT_COMPOSITE=1` |
|---|---|---|
| Java composite (`Dx12RtShadowDriver`) | shipped text blocks: `Visibility`/`Denoised`/`Reflections` use `Sample(InSampler, uv)`; no size guard | `RtOptions.compositeLoadReads` rewrites those reads to `Load(int3((int2)position.xy, 0))`; `SceneColor` keeps its pixel-centre `Sample`; a 1:1 `compositeInputIsOneToOne` guard skips the composite on a mismatch |
| Java material table (`BlockMaterialLibrary`) | no bit 3; log unchanged | sets bit 3 (`FLAG_FOLIAGE = 8`) on block ids containing `leaves`; log adds `glassRows=… foliageRows=…` |
| Rust G-buffer (`rt_gbuffer.hlsl` + `gbuffer.rs`) | `rtComposite` constant word 51 = 0; normals A = raw water id `2.0` / opaque `0.0` | constant word 51 = 1; normals A = AMD's normalized id/3: water `2.0/3.0`, foliage `1.0/3.0` from LabPBR flag bit 3, unknown/opaque `0.0`; water wins over foliage |
| Rust Ray Regeneration (`rr_gbuffer_prepare/resolve.hlsl` + `rayregen.rs`) | `gPad.x = 0`; prepare writes `albedo * (N.L·vis·sun)` (or albedo × RTGI radiance); resolve divides by the albedo-modulated expected radiance | `gPad.x = 1`; prepare writes the **unmodulated** radiance `N.L·vis·sun` (or the RTGI radiance); resolve divides by the albedo-free expected radiance (`3·N.L·sun`, or the channel sum of the RTGI reference) |

The switch is read once per process start by each consumer; changing it requires a client
restart (same as `DX12_RT_SURFACE_CLASS` / `DX12_RT_PREV_DEPTH`). It composes with those two
independent switches; the RT-composite opt-in does not change their defaults.

### 1.1 Default-off equivalence

Off is the shipped behaviour, not a third code path:

* Java: `withRtCompositeReads` returns the original text block unchanged; the `RtOptions.RT_COMPOSITE`
  size guard is skipped; `BlockMaterialLibrary`'s `foliageLike` is false so the uploaded flags and
  the `[rt-materials]` log line are unchanged; the class initializer prints nothing.
* Rust: `RtDenoiseConfig::default().rt_composite == false`; `GbufferRuntime::new().rt_composite() == false`;
  `GbufConstants` writes `rtComposite = 0`; both RR passes get `gPad.x = 0`.
* Shaders keep both branches in one artifact. With `gPad.x == 0` / `rtComposite == 0` the HLSL
  executes the original expressions (`albedo * L`, the albedo-modulated `expected`, the raw
  material id `2.0`/`0.0`). The default branch is required by the parity/catalog tests and
  pinned by the unit tests; `cargo test -p redstone-shaders` and the FFX/RT tests pass.

## 2. What changed (files)

| File | Change |
|---|---|
| `renderer/crates/shaders/src/options.rs` (new) | Shared `DX12_RT_COMPOSITE` parser (`RT_COMPOSITE_ENV`, `flag`, `rt_composite_from_value`, `rt_composite_enabled`) + default-off/values test |
| `renderer/crates/shaders/src/lib.rs` | exports `pub mod options` |
| `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl` | word 51 renamed `rtComposite`; defines for legacy raw water id, id/3 fractions, foliage flag bit; gated foliage/water material type; default path keeps raw `2.0`/`0.0` |
| `renderer/crates/rt/src/gbuffer.rs` | `MATERIAL_TYPE_*`, `material_type_id` tolerant of legacy raw ids + RGBA16F fractions, `material1_pct` readback, `GbufferRuntime::set_rt_composite/rt_composite`, constant word 51, provenance `rt-composite=off|OPT-IN`, tests |
| `renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl` | `gPad.x` opt-in; default branch keeps `albedo * L`, opt-in branch writes `L` |
| `renderer/crates/shaders/hlsl/rr_gbuffer_resolve.hlsl` | `gPad.x` opt-in; default branch keeps the albedo-modulated expected model, opt-in branch uses `3·N.L·sun` / channel sum of reference |
| `renderer/crates/ffx/src/rayregen.rs` | `RtDenoiseConfig.rt_composite` (default false, parsed from the shared switch), `gPad.x` written by `gbuf_pass_constants`, evidence line `rt-composite=off|OPT-IN`, tests for both branches + packing |
| `renderer/crates/native/src/state.rs` | session creation calls `gbuffer.set_rt_composite(redstone_shaders::options::rt_composite_enabled())` |
| `renderer/crates/shaders/src/catalog.rs`, `tests/catalog.rs`, `tests/parity.rs` | RR G-buffer pair reclassified from "verbatim" to a documented gated rewrite (frozen C++ literal hashes stay pinned; authored hashes pinned); `rt_gbuffer` source pin updated; notes describe both branches |
| `java-mod/.../RtOptions.java` (new) | Java opt-in switch + `compositeLoadReads` pure rewrite + one-line opt-in mechanism log |
| `java-mod/.../Dx12RtShadowDriver.java` | `withRtCompositeReads` at all 7 composite pipeline creation sites; gated 1:1 size guard + helper |
| `java-mod/.../BlockMaterialLibrary.java` | `FLAG_GLASS=4`, `FLAG_FOLIAGE=8`; gated leaves bit 3; opt-in-only `glassRows/foliageRows` log suffix |
| `java-mod/src/test/.../RtCompositeShaderContractTest.java` (new) | source/runtime contract tests for default-off text, the Load rewrite (all six variants + NRC), every pipeline call site, gated guard, flag parser, gated foliage bit |
| `bench/scenarios/rt-composite-ab.json` (new) | fixed-pose A/B scenario (3× E4 + 1× E5 material row with `rtx_lights=1`) |
| docs | this file; `renderer/docs/{RT,FFX,SHADERS,SHADER-PARITY-AUDIT-2026-12-14}.md`; `docs/STATUS.md`; `renderer/docs/SURFACE-CLASS-2026-12-14.md` (class-only re-analysis) |

No `native/` path, Java JNI signature, config key or shipped default changes. No gate threshold
is changed.

## 3. Shader provenance (pinned)

Source hashes are SHA-256 over LF-normalised text; artifacts are the build-time DXC (`cs_6_0 -O3
-HV 2018 -E CSMain`) outputs.

| shader | source bytes / lines | source SHA-256 | artifact bytes | artifact SHA-256 |
|---|---:|---|---:|---|
| `rt_gbuffer` | 20,057 / 385 | `8a257c380389120923878c8d159c01b11c358eb13e45eaab93a9dc88951393b7` | 11,688 | `14dcb44ae1397a52d8af4a74dfe2804dd5501fe9087e0a661dcc5a964529c509` |
| `rr_gbuffer_prepare` | 2,865 / 74 | `ee21a7ef733092020291945f3b33627c8fe6857a1e642cd19d6ac6123fa67d76` | 4,828 | `5749dbc54795e3c03d69b88f1b3637ce89b3848f6de729cffc19100c57ad4d36` |
| `rr_gbuffer_resolve` | 4,500 / 103 | `6db26a42567a1108ceaef048bf4af8f401dfbd060aef6aad722da0c06ded8243` | 5,372 | `ad10d7bb4718d98f914240ea15284ac3331324ff740b60c31f66ea84f28a4e7a` |

The C++ literal hashes (`cca5316a…`, `3fa7b8d4…`) stay pinned as the oracle reference and are
asserted distinct from the authored text on purpose. `rr_prepare` remains verbatim.

## 4. Verification performed (CPU / source-contract only; no GPU, no client)

Run after the edits (2026-12-14; all exit 0):

```
scripts/build-renderer.ps1                        # release DLL 3,056,640 B sha256 93a35005…14fc2d; DXC compiled the three changed shaders
scripts/test-renderer.ps1                         # 39 targets: 657 passed, 0 failed, 61 ignored (GPU probes)
cargo fmt --all -- --check                        # clean
cargo clippy --workspace --all-targets --offline -- -D warnings   # clean (0 warnings)
java-mod: gradlew.bat build --no-daemon           # BUILD SUCCESSFUL; 9 suites / 58 tests: 0 failures, 0 errors, 0 skipped; redstonerender-1.6.jar
```

New/updated tests that prove the gates:

* `redstone_shaders::options::tests::the_rt_composite_switch_is_opt_in_and_default_off`.
* `redstone_rt::gbuffer::tests::material_types_follow_the_opt_in_denoiser_contract`,
  `the_rt_composite_material_encoding_is_opt_in_by_default`,
  `the_foliage_flag_matches_the_java_material_table`, and the extended HLSL/cbuffer contract
  assertions (both branches present, `rtComposite` word 51, defaults preserved).
* `redstone_ffx::rayregen::tests::the_direct_diffuse_pair_keeps_both_contracts_behind_the_opt_in_word`,
  `the_unmodulated_resolve_recovers_the_same_visibility`,
  `the_rt_composite_switch_is_opt_in_and_packed_in_gpad_x`.
* `RtCompositeShaderContractTest` (6 JUnit tests, **ran** in this session): default text still
  samples; the opt-in rewrite turns every composite/NRC Visibility/Denoised/Reflections read into
  `Load` while `SceneColor` stays sampled; all 7 pipeline sites call `withRtCompositeReads`; the
  1:1 guard exists and is gated; flag parser table; foliage flag bit 3 is gated.
* Shader compile check (CPU, DXC 1.9.2602.17, `-T ps_6_0 -E main`): the six composite text blocks
  extracted from the Java source, with the production `UNIFORM_HEADER` prefixed, compile **6/6**
  as shipped (`Sample`) and **6/6** after the opt-in `Load` rewrite.

**Not verified:** no GPU executed the changed shaders, no client ran the opt-in, no frame was
captured. No visual improvement or performance claim is made.

## 5. Risks (pre-registered, unchanged from the reverted attempt)

1. **Composite `Load`:** `FULLSCREEN_VS` gives pixel-centre UVs, so the old `Sample` was already
   exact for 1:1 linear sampling. The image delta may be zero; the change removes sampler-state
   dependence, and the guard prevents an out-of-bounds `Load` on a future size mismatch. Check
   leaf/water/cloud edges; do not claim a halo win unless the crop moves.
2. **Unmodulated DIRECT_DIFFUSE:** the provider was trained on the unmodulated contract, but the
   signal magnitude/distribution changes; expect changed penumbra shape/noise. The `expected <=
   1e-4` fallback fraction should drop (albedo 0 no longer forces it) — inferred until read back.
3. **Material `id/3`:** the provider's decode of `normals.a` is not observable without a client.
   Raw `2.0` was outside `[0,1]`; the opt-in writes `2/3` / `1/3` / `0`. Foliage only reaches
   class 1 when the LabPBR table is uploaded **and** covers the leaf pixel: the table is pushed
   only when `rt_lighting=1` or `rtx_lights=1`, so the shipped profile leaves foliage at class 0.
   E5 runs with `rtx_lights=1` at a daylight pose (no local lights in view) to seed the table.
4. **Composite Load is shared with the C++ oracle through the Java driver.** With the env enabled,
   the C++ build also gets the Load rewrite/guard (and foliage flag bit, which the C++ oracle
   ignores); the Rust-only HLSL parts (material id/3, unmodulated DIRECT_DIFFUSE) diverge from the
   C++ oracle by design. Do not use the C++ parity gate as the opt-in acceptance gate.
5. **Interaction with RT-depth opt-ins:** none in code; they read separate env vars. Keep the
   RT-composite run with `DX12_RT_SURFACE_CLASS` / `DX12_RT_PREV_DEPTH` unset (their defaults) so
   one change is measured at a time.

## 6. Client A/B commands (pre-registered; to run by the lead)

All commands are from the candidate repo root in a PowerShell shell with a client lease free.
`bench.ps1` builds/deploys the current worktree; both arms use the **same build** (only the
process environment differs). The offline client inherits the environment through
`CreateProcess` (`scripts/offline-launch.ps1`), the same path used by `DX12_RT_SURFACE_CLASS`.

### 6.1 Default-off regression gate (required before any opt-in claim)

```powershell
Remove-Item Env:DX12_RT_COMPOSITE -ErrorAction SilentlyContinue
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\parity-gate.ps1 -Cases allon
```

Expected: the same PASS as the current default-off baseline (`wall >= 50.00 dB`, `MAE <=
0.002000`; last measured 50.38 dB / 0.001354). If the run shows the transient vertical capture
artefact, repeat it — do **not** relax thresholds (see the class-only re-analysis in
`renderer/docs/SURFACE-CLASS-2026-12-14.md` §0.4).

### 6.2 Same-build A/B: opt-in off vs on

```powershell
# Arm A — default off
Remove-Item Env:DX12_RT_COMPOSITE -ErrorAction SilentlyContinue
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench\scenarios\rt-composite-ab.json -Tag rtcomp-off -StableSettle

# Arm B — opt-in on (same build; restart reads the env once)
$env:DX12_RT_COMPOSITE = "1"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench\scenarios\rt-composite-ab.json -Tag rtcomp-on -StableSettle
Remove-Item Env:DX12_RT_COMPOSITE -ErrorAction SilentlyContinue
```

For a single-change isolation if needed, the same variable gates everything; the sub-parts are
independent in code but share the switch by design. There is no separate switch per sub-feature.

### 6.3 Mechanism lines to capture

* Java (`latest.log`, stderr): `[rt-composite] opt-in enabled via DX12_RT_COMPOSITE=1: Java
  composite Load reads + 1:1 guard; Rust G-buffer material id/3 and RR direct-diffuse unmodulated
  contract read the same variable` — present only in arm B.
* Java `latest.log`: `[rt-materials] table: java=… native=… (… ms) glassRows=… foliageRows=… | …`
  with `foliageRows > 0` in arm B (E5 row with `rtx_lights=1`); arm A prints the old line with no
  `glassRows`/`foliageRows` suffix.
* Rust `dll-diag.log`: `gbuffer: first frame built … policy=[surface-class=off prev-depth=off
  rt-composite=OPT-IN] | guides … rt-composite=OPT-IN …` and the one-shot `gbuffer guides …
  mat0=…% mat1=…% mat2=…% …` readback. Arm A shows `rt-composite=off` and `mat1=0.0%`; arm B in a
  leaf-heavy/table-uploaded E5 row should show `mat1 > 0` and `mat2 > 0` (2/3 through RGBA16F).
* Rust `dll-diag.log`: `[rt-denoise] config defaults: … rt-composite=OPT-IN (env …)` in arm B;
  `rt-composite=off` in arm A. The RR live pipelines log `shader=rr_gbuffer_prepare` /
  `rr_gbuffer_resolve` at the same DXIL sizes as §3.

### 6.4 What to compare / gates (pre-registered; no gate threshold is weakened)

* **E2 (composite Load, no regression):** arm B vs arm A at the same row/pose, steady state
  (warm-up 600; 3 samples); leaf/water/cloud silhouette crops and whole-frame PSNR/MAE. Gate:
  B is at least the same-build A/A floor; an edge win is a bonus, a zero delta is an acceptable
  null result. If it regresses outside the floor, keep the switch off.
* **E4 (unmodulated DIRECT_DIFFUSE):** compare the same-build off/on rows at the wall/daylight
  pose: visibility/denoised footprint (mask means, coverage, 5-band values), an edge crop, and
  the `rr_gbuffer_prepare`/`resolve` stats. Gate: footprint PSNR vs the same-build A/A floor
  (not cross-build), no new non-finite/`resolved/raw` divergence, fallback fraction down or
  unchanged. `rr_gbuffer_prepare` must be the gated authored artifact (its DXIL hash/size in
  §3); check `[rt-denoise]` still reports `direct-diffuse(0x2)`.
* **E5 (material id/3):** in the E5 row (`rtx_lights=1`, daylight, no local lights in view),
  `foliageRows > 0` and the guide readback `mat1 > 0`; `mat2` stays the water class and cloud/sky
  footprint must remain class 0. Gate: no regression vs the same-build A/A floor; any
  cross-material-bleed improvement is a bonus, not a claim until the crop shows it.
* Record the four arm-B PNGs + the arm-A PNGs (bench writes them under `bench/matrix-<tag>-*.png`),
  the `latest.log` mechanism lines and `dll-diag.log` readbacks in the evidence note. Do not report
  a visual win without them.

## 7. Open

1. No client/GPU run yet on this gated re-application: every effect claim is pre-registered.
2. The original ungated `swarm/rt-composite` attempt was held for gate noise (vertical capture
   artefacts on both C++ and Rust), not because a contract test failed; the A/B above uses
   off/on same-build rows rather than the C++ parity gate.
3. `rr_gbuffer_prepare`/`resolve` remain a documented rewrite of the frozen C++ literals; the
   C++ oracle keeps the old albedo-modulated pair and is unchanged.
4. Foliage coverage is partial: only LabPBR-covered leaves rows with the table uploaded get
   class 1; a forward cutout/foliage coverage mask is a separate future change.
