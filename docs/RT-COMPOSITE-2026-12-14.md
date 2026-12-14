# RT-COMPOSITE-2026-12-14 — composite `Load`, unmodulated DIRECT_DIFFUSE, material id/3

Status: **implementation + contract tests only. No client and no GPU were used.** Every image
effect below is pre-registered (INFERRED from the AMD contract/code path), not measured. Baseline:
branch `swarm/rt-composite`, commit `a0208bb` (the RT prior-art audit). This is the
low-risk subset of `docs/PRIOR-ART-RT-2026-12-14.md` §9.2/§9.3/§9.5; §9.1 (surface-class mask)
and §9.4 (true view-z) are **not** in this change.

No C++ file changed: `native/` is untouched. The Java composite is shared by the C++ and Rust DLLs,
so the composite `Load` fix applies to both builds; the two HLSL fixes are Rust-owned
(`renderer/crates/shaders/hlsl/`) and deliberately diverge from the frozen C++ literals.

## 1. Files

| File | Change |
|---|---|
| `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java` | All six `COMPOSITE_*` text blocks and `nrcCompositeShader` read Visibility/Denoised/Reflections with `Load(int3((int2)position.xy, 0))`; `compositeInputIsOneToOne` guard skips the composite if an input is not the target size. `SceneColor` keeps its exact-centre `Sample`. |
| `java-mod/src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java` | Adds flag bit 3 (`FLAG_FOLIAGE`, `blockKey.contains("leaves")`) to the per-row flags and logs `glassRows`/`foliageRows`. Additive: the C++ oracle ignores unknown flag bits. |
| `java-mod/src/test/java/com/xgdt/dx12/dx12/RtCompositeShaderContractTest.java` | New Java source-contract test: every composite variant `Load`s its named 1:1 inputs and does not `Sample` them; NRC keeps `GiTex.Load`; the 1:1 size guard is present. |
| `renderer/crates/shaders/hlsl/rr_gbuffer_prepare.hlsl` | DIRECT_DIFFUSE signal is `N·L·visibility·sun` (or the RTGI radiance) with **no** first-bounce albedo. |
| `renderer/crates/shaders/hlsl/rr_gbuffer_resolve.hlsl` | Expected lit radiance is unmodulated: `3·N·L·sun` in the replicated-scalar legacy mode, `refL.r+refL.g+refL.b` in radiance mode; no albedo division. |
| `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl` | Material IDs are AMD's normalized fraction: water `2/3`, foliage `1/3` from the LabPBR leaves flag (bit 3), unknown/opaque `0`. |
| `renderer/crates/rt/src/gbuffer.rs` | `MATERIAL_TYPE_DEFAULT/FOLIAGE/WATER` constants, `material_type_id` classifier, `water_material_type` default `2/3`, `mat1` in the guide readback, HLSL contract tests. |
| `renderer/crates/rt/src/materials.rs` | `FLAG_FOLIAGE = 8`, `BlockMaterial::is_foliage`, flag test. |
| `renderer/crates/ffx/src/rayregen.rs` | Shader-contract tests for the unmodulated prepare/resolve; module/route docs updated. |
| `renderer/crates/shaders/tests/parity.rs`, `tests/catalog.rs` | The RR direct-diffuse pair is reclassified from "verbatim" to a documented rewrite: the frozen C++ literal SHA stays pinned, the authored SHA is pinned separately, and the tests assert the two texts differ on purpose. |
| `renderer/crates/shaders/src/catalog.rs` | Descriptions updated from "extracted verbatim" to the authored rewrite and its contract. |
| `renderer/docs/{SHADERS,FFX,SHADER-PARITY-AUDIT-2026-12-14,RT}.md` | Hashes, sizes and the material-type description updated. |

Formatting-only: `renderer/crates/gpu/src/pipeline.rs` and `renderer/crates/native/src/state.rs`
were reformatted by `cargo fmt --all` (the baseline was not fmt-clean). No logic changed.

## 2. Composite: exact-texel `Load`

`COMPOSITE_PS`, `COMPOSITE_REFLECTIONS_PS`, `COMPOSITE_DENOISED_PS`,
`COMPOSITE_REFLECTIONS_DENOISED_PS`, `COMPOSITE_RADIANCE_PS`,
`COMPOSITE_RADIANCE_REFLECTIONS_PS`, and the NRC composite now fetch the render-resolution
visibility/denoised/reflection buffer with

```hlsl
Texture.Load(int3((int2)position.xy, 0))
```

instead of `Texture.Sample(InSampler, uv)`. `GiTex` already used this pattern. `SceneColor` keeps
the sampler read: it is read at the same pixel centre and is not the mask term that can bleed.

`Load` reads the exact texel and has no out-of-bounds clamp, so the driver now checks every input
against `colorWidth × colorHeight` before recording the pass (`compositeInputIsOneToOne`). A
mismatch logs once through `noteFailure` and leaves the world colour untouched.

**Honest risk:** `FULLSCREEN_VS` produces UVs at the pixel centre, so the old `Sample` was already
exact for same-size inputs with a linear sampler. The 1-px silhouette bleed the audit predicted is
therefore **not proven**; the change removes sampler-state dependence and the possibility of a
filtered read, but the image delta may be zero. E2 below measures it.

## 3. DIRECT_DIFFUSE: unmodulated radiance

AMD's denoiser contract (`denoising.md` §5.1.1) requires the first-bounce albedo to be **absent**
from the radiance signal; the albedo is a separate guide and is multiplied back by the consumer
after denoising.

* prepare, legacy: `L = ndl * vis * gSun.w; uRad[px] = float4(L, 1.0);`
* prepare, radiance mode: `L = max(tRadiance.Load(...).rgb, 0.0); uRad[px] = float4(L, 1.0);`
* resolve, legacy: `expected = 3.0 * ndl * gSun.w;`
* resolve, radiance mode: `expected = refL.r + refL.g + refL.b;`
* resolve: `v = gain * denL / expected` (unchanged).

The `3.0` is the channel-sum convention for the legacy signal: the scalar `N·L·vis·sun` is
replicated across RGB by `float4(L, 1.0)`, so `denL = den.r+den.g+den.b` is three times the
reconstructed scalar and `expected` is three times the unshadowed scalar. A perfect denoiser maps
back to exactly `vis`, which the unit test pins. The albedo guide (`sqrt(diffuseAlbedo)`) and the
sqrt encoding are unchanged; the other AOVs are untouched.

**Risk:** the signal magnitude and distribution change, and the ML model is trained on AMD's
radiance contract. A/B one change at a time; this is the row that needs the client.

## 4. Material type is `id / 3`

`normals.a` now carries AMD's normalized material fraction (`denoising.md` §5.4):

| id | class | guide value | source |
|---|---|---|---|
| 0 | opaque / unknown | `0.0` | default; preserves the previous behaviour |
| 1 | foliage / cutout | `1/3` | LabPBR row flag bit 3 (`BlockMaterialLibrary` sets it for block ids containing `leaves`; `rt_gbuffer.hlsl` reads `MaterialFlags[hashEntry.y]`) |
| 2 | water | `2/3` | the frontend water mask (`isWater`); water wins over a foliage row under it |

The C++ oracle still writes its raw id (`2.0`) and is unchanged; cross-build parity is
informational (the audit's §9.5). The foliage class only exists where the LabPBR material table
covers the pixel **and** the table was uploaded. The table is pushed when `rt_lighting=1` or
`rtx_lights=1`; the shipped profile has both off, so in the shipped profile foliage stays class 0
(unknown) — exactly the previous behaviour. E5 therefore runs with `rtx_lights=1` at a daylight
pose (no local lights in view), which seeds the table without a lighting change.

The readback classifier (`material_type_id`) uses thresholds between the three fractions and
tolerates the RGBA16F quantization (`2/3 → 0.66699`, `1/3 → 0.33325`); the old raw `2.0` still
classifies as water, so a mixed-version readback stays interpretable.

## 5. Verification performed (no client/GPU)

```
cargo build --workspace                                   # ok
cargo fmt --all -- --check                                # clean
cargo clippy -p redstone-rt -p redstone-ffx -p redstone-shaders --all-targets -- -D warnings
                                                          # clean
cargo test -p redstone-shaders                            # 26 + 12 + 8 + 1 doctest passed
cargo test -p redstone-ffx --lib                          # 103 passed
cargo test -p redstone-rt --lib gbuffer                   # 12 passed
cargo test -p redstone-rt --lib materials                 # 7 passed
```

The build-time DXC pipeline compiled the changed shaders (Windows SDK 10.0.26100.0
`dxc.exe`, x64):

```
rr_gbuffer_prepare.dxil   4,612 B
rr_gbuffer_resolve.dxil   5,076 B
rt_gbuffer.dxil          11,272 B
```

The six Java composite bodies were extracted from the text blocks, prefixed with the production
`UNIFORM_HEADER`, and compiled with `dxc -T ps_6_0 -E main`: **6/6 OK**. A representative NRC
composite body (`linear=true, denoised=true, reflections=true`) also compiled: **OK**.

**Not run: Java build/tests.** This machine has no JDK (`javac`/`java` absent from `PATH`, no JDK
under `Program Files`, the user profile or `factory/env.local.json`), so
`java-mod/gradlew build` and the new `RtCompositeShaderContractTest` could not execute here. The
Java edits are source-level and the shader bodies were DXC-validated; the Java test must be run on
a machine with the documented JDK 25 toolchain before merge.

**Known pre-existing test failure:** `cargo test -p redstone-rt --lib` (full suite) fails one test
that is unrelated to this change: `radiance::tests::the_dispatch_desc_uses_three_sixty_four_byte_records`
asserts `source.contains("[shader(\"raygeneration\")]\nvoid RadianceRayGen()")`; on this CRLF
checkout the embedded `native/shaders/rt_lighting.hlsl` contains `\r\n`. The test does not
normalize newlines and neither the test nor the shader was touched here.

## 6. Visual-risk notes (pre-registered)

1. **Composite `Load`:** should be a no-op to within sampler-precision if the UVs are exact
   (`FULLSCREEN_VS` writes pixel-centre UVs). Verify at a leaf/water/cloud edge; do not claim a
   halo win unless the edge crop moves. `Load` has no clamp, hence the size guard.
2. **Unmodulated DIRECT_DIFFUSE:** the provider was trained on the unmodulated contract, so this
   should be contract-correct, but the signal amplitude changes from `albedo·L` to `L`. Expect a
   changed penumbra shape/noise; gate on footprint PSNR vs the same-build A/A floor, not on
   cross-build PSNR. The `expected <= 1e-4` fallback fraction should drop (the albedo zero no
   longer forces it), but this is inferred until read back.
3. **Material `id/3`:** the provider's decode is not observable without a client. Raw `2.0` was
   outside `[0,1]`; `2/3` and `1/3` are the documented values. Foliage only reaches class 1 when
   the LabPBR table is uploaded and covers the leaf pixel; everything else stays class 0. Water
   keeps precedence.
4. **No flag:** all three changes are unconditional in the candidate build. The A/B is
   baseline-build vs candidate-build, not a config toggle.
5. **No C++ change:** the frozen oracle still writes raw `gFlags.w`; cross-build guide-A parity is
   expected to differ and is informational.

## 7. Client A/B recipe (E4 direct-diffuse, E5 material)

> Mapping: prior-art §10 calls these E3 (unmodulated signal) and E5 (material type); the
> composite `Load` is E2. Prior-art E4 (true view-z) is **not** in this commit — the guide still
> writes `near·z`, so an E4 readback will still show the ratio; do not gate this change on it.
> The labels below follow the lead's E4/E5 request: E4 = direct-diffuse signal, E5 = material.

### Setup

Use the factory client lane (`python factory/cli.py`), not a manual launch. The harness owns the
world reset, steady-state sampling and the save hash.

1. Baseline build: `git checkout a0208bb`; build Java (`java-mod/gradlew.bat build --no-daemon`)
   and the Rust DLL (`scripts/build-renderer.ps1`). Candidate: this commit, same commands.
2. Fixed daylight pose with a leaf/water edge in view and no local lights (for E5 with
   `rtx_lights=1`, an empty-light pose keeps the light term zero).
3. Run each build with the shipped profile plus the row profile below. The harness arms 5 samples;
   sample at steady state (`AGENTS.md` §2.7).
4. Take 3 rows per build (A/A floor = the 3 same-build rows), then 3 candidate rows. Same
   pose/time/profile. Crop a 2× nearest edge patch at the leaf/water/cloud silhouette.

`bench/scenarios/rt-composite-e4e5.json` (add locally; `pose` = your fixed pose):

```json
{
  "_comment": "E4 direct-diffuse + E5 material A/B. Run the shipped profile for E4; the E5 row adds rtx_lights=1 only to seed the LabPBR table (daylight, no local lights in view).",
  "pose": [20.17, 68.62, -381.82, 45.0],
  "profile": { "rt_shadows": 1, "rt_denoise": 1, "rt_samples": 4, "rt_sun_angle": 0.267 },
  "scenarios": [
    { "id": "e4-09000-a", "time": 9000, "warmup": 160 },
    { "id": "e4-09000-b", "time": 9000, "warmup": 160 },
    { "id": "e4-09000-c", "time": 9000, "warmup": 160 },
    { "id": "e5-material", "time": 9000, "warmup": 160,
      "profile": { "rtx_lights": 1 } }
  ]
}
```

```powershell
# candidate; repeat the same command on the baseline build with -Tag rtcomp-e4e5-base
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios bench/scenarios/rt-composite-e4e5.json -Tag rtcomp-e4e5-candidate
```

### E4 — direct-diffuse signal (unmodulated)

Mechanism:
* `latest.log`: `[rt-denoise] ... route=direct-diffuse(0x2)` for the G-buffer rows.
* `dll-diag.log` / the radiance stats line: the live probe's `rawMean`/`resolvedMean` and the
  one-shot `fallback`/coverage counts if the build prints them; the `rr_gbuffer_prepare` DXIL
  hash line proves the authored artifact (not the frozen literal) is live.

Effect:
* Compare candidate vs baseline on the same-build A/A floor: the visibility/denoised footprint
  (mask mean, coverage, 5-band values) and an edge crop. Gate: **footprint PSNR >= same-build A/A
  floor** (not cross-build), no new non-finite/`resolved/raw` divergence, fallback fraction down or
  unchanged.
* Check the `[rt-denoise]` route string is still `direct-diffuse(0x2)` (not the legacy route).

### E5 — material type `id/3`

Mechanism:
* Java `latest.log`: `[rt-materials] table: java=… native=… glassRows=… foliageRows=…` with
  `foliageRows > 0` (proves the leaves flag reached the native table).
* The one-shot guide readback (`gbuffer guides …`, 30-frame gate) reports
  `mat0=…% mat1=…% mat2=…%`. In a leaf-heavy pose candidate `mat1 > 0`; baseline has `mat1 = 0`
  (old raw class 0). At a water pose candidate `mat2 > 0` with `2/3` instead of `2.0`; the class
  percentage should be stable because the classifier is tolerant.
* If a guide-A readback is added later, assert the A-channel values are `0`, `1/3`, `2/3`
  (RGBA16F reads back `0.33325…`/`0.66699…`, which is the same class).

Effect:
* Compare the leaf/water edge crop and the footprint PSNR vs the same-build A/A floor. Gate:
  **no regression vs the floor**; an improvement in cross-material bleed is a bonus, not a claim
  until the crop shows it.
* Cloud/sky footprint must be unaffected (material 0 stays 0).

## 8. Open

1. **No client/GPU measurement.** E4/E5 above are the gates; until they run, the image effects are
   predictions.
2. **Composite bleed may be zero.** The pixel-centre UV argument means `Sample` was already exact;
   E2 settles whether any halo existed.
3. **Foliage coverage is partial.** It requires the LabPBR table (not uploaded in the shipped
   profile) and a covered grid cell; a forward cutout/foliage coverage mask is the complete fix
   (prior-art §9.1/§9.5).
4. **Java lane unverified here** (no JDK). The new test and the two Java edits need a Gradle run
   before merge.
5. **Pre-existing CRLF test failure** in `radiance.rs` (see §5); fixing it is a separate
   newline-normalisation change.
