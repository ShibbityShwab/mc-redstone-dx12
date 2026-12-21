# PT-08 / P-020d — additive linear-HDR primary emission (2026-12-21)

Status: implemented in the option-gated path-trace preview (`rt_path_trace=1`), source/CPU-tested,
ABI-checked and DXC-compiled; **not run on a GPU or in the live client** by this unit. The live
client was not launched, stopped, deployed or GPU-tested, and no instance/config/deploy script was
changed.

## Problem and contract

The four AMD Ray Regeneration 1.2.1 signals (`u0..u3`) are first-bounce-albedo/F0-free and
additive emission cannot be re-modulated by the first-bounce guide. Emission at a continuation
vertex is subsequent-bounce radiance and remains in the indirect signals; **primary emission**
was absent from all four outputs, so emissive blocks and proxies lost their self-lit appearance
in full-primary and did not glow in the guided preview.

This slice adds a separate, full-resolution, linear-HDR primary-emission channel. RR never reads
or writes it. The four RR signal RGB values and alphas, the dedicated RGBA8 preview guide (`u6`),
the NRC bridge guides (`u4/u5`), the path-primary RR guides (`u7..u9`), atlas/LabPBR/cutout/proxy
semantics, RR internals, FSR4/FG ordering and the existing history reset rules are unchanged.

## Channel layout and source

`renderer/crates/shaders/hlsl/rt_path_trace.hlsl` declares:

```hlsl
#define RT_PATH_PRIMARY_EMISSION_MAX 64.0
RWTexture2D<float4> OutPrimaryEmission : register(u10);
```

Every ray-generation path writes this channel on every dispatch:

- **Sky / uncovered:** `OutPrimaryEmission[pix] = float4(0, 0, 0, 0)`.
- **Opaque terrain and dynamic proxy cubes:** the raygen captures the `emission` resolved by
  `ResolveHitSurface` before any continuation vertex can overwrite it and writes
  `float4(primaryEmission, 1.0)` at the end of the path:
  - terrain block averages come from `LoadMaterial`:
    `saturate(albedo) * (emissiveCode / 255) * 4`;
  - when LabPBR `_s` sidecars are bound, `ApplyLabPbrTextures` overwrites emission with
    `saturate(baseAlbedo) * texel.emissive * 4` (255 is the LabPBR ignore/no-emission sentinel);
  - proxy cubes come from `ResolveProxySurface`:
    `albedo * max(attributes.emission, 0) * 4`;
  - the captured RGB is clamped to `[0, 64]` and non-negative; alpha is the covered-hit flag.
    Emission is not multiplied by the primary baked-lightmap attenuation (it is self-lit
    additive radiance, matching the secondary-vertex `dd + ds + emission` treatment).
- **Primary dielectric (water/glass/ice) entry:** the first interface itself is not emissive, so
  it writes `float4(0, 0, 0, 1)`. Emission of surfaces seen through its reflection/transmission
  branches is already secondary radiance in `u0..u3` and is not duplicated here.

The CPU mirror in `renderer/crates/rt/src/path_trace.rs` is
`PRIMARY_EMISSION_MAX`, `PRIMARY_EMISSION_SCALE`, `primary_emission_rgb`,
`clamp_primary_emission`, `primary_emission_texel`, `full_primary_add_emission`, `aces_fitted`
and `guided_display_add_emission`.

## Native ownership and descriptors

- `renderer/crates/rt/src/rtpso.rs`:
  - `PATH_TRACE_PRIMARY_EMISSION_UAV = 10`;
  - `PATH_TRACE_UAV_COUNT = 11` and `PATH_TRACE_DESCRIPTORS = 26` (15 SRVs `t0..t14` plus
    11 UAVs `u0..u10`; `t14` is the round-23 LabPBR emissive atlas, see "Round 23" below);
  - `PathTracePipeline::primary_emission: Option<Texture>` is a persistent RGBA16F texture
    (`GpuFormat` ordinal 43, `TEXTURE_BINDING | UAV`) created with the guides at the dispatch
    size and recreated together only on a render-size change or if the group is missing;
  - `PathTracePipeline::primary_emission()` exposes it to the hand-off;
    `ensure_path_guides` allocates six RGBA16F textures (NRC pair, RR trio, emission) plus the
    one RGBA8_UNORM guide.
- `renderer/crates/rt/src/path_trace.rs`: each dispatch binds the `u10` UAV in every descriptor
  ring set (no extra allocation on a same-size frame), transitions it
  `UNORDERED_ACCESS -> SHADER_RESOURCE` with the guide textures, and leaves RR reading only
  `u7..u9`.
- `renderer/crates/native/src/state.rs`: the new bridge method
  `rt_path_trace_copy_emission(ctx, emission_texture)` validates source/destination with
  `path_trace_emission_copy_extent`: both must be RGBA16F (ordinal 43), non-empty and the same
  size. It records `copy_texture_to_texture` on the same open command list and returns false
  (logging once at the failure) when unavailable; the `rt.path_trace.emission_copy` counter
  increments on success.
- `renderer/crates/native/src/exports/w4.rs`: new JNI export
  `Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceEmissionCopy`.
- `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java`: new ABI-v2 declaration
  `public static native boolean dx12RtPathTraceEmissionCopy(long ctx, long emissionTexHandle)`.

### ABI / pins

`renderer/tools/abi/abi_manifest.json` gains one `additions` record and one `methods` record for
`dx12RtPathTraceEmissionCopy`. `data/java-signatures.txt`, `renderer/docs/ABI.md` and the ABI
check output are regenerated:

```
python renderer/tools/abi/gen_abi.py --dump-signatures   # 206 Java descriptors
python renderer/tools/abi/gen_abi.py --doc-only          # ABI.md
python renderer/tools/abi/gen_abi.py --check
# OK java=206 exports=199 manifest=208 orphans=2 implemented=149 stubs=59
#    unaccounted=0 signatures=206 additions=9 mode=v2 doc=fresh regen=safe
```

The frozen C++ DLL snapshot remains 199 `Java_*` exports; the new entry is one of the 9 declared
v2 additions. No frozen export name or descriptor was changed.

## Java target, bindings and preview formulas

`Dx12PathTracePass` allocates its own full-resolution `emissionTexture`/`emissionView`
(`RGBA16F`, `TEXTURE_BINDING | USAGE_UAV`) with the four signal targets and dedicated guide.
After `dx12RtDispatchPathTrace` (and the RR dispatch inside it) it calls
`dx12RtPathTraceEmissionCopy(ctx, emissionTexture.handle())` on the same command list. On error
it disables emission for that frame and logs once; the existing radiance composite remains.

The composite input table is dense and fixed:

| register | binding |
|---|---|
| `t0` | `SceneColor` carrier (guided/debug only; unused by full-primary) |
| `t1..t4` | the four RR-denoised signals |
| `t5` | `PrimaryGuide` (RGBA8_UNORM, u6 copy; only when `PT_GUIDE_DEDICATED=1`) |
| `t6` | `PrimaryEmission` (RGBA16F, u10 copy; only when `PT_EMISSION_AVAILABLE=1`) |
| `t7` | optional Stage-C history (`*_HISTORY_PS` only) |

The guide and emission slots are always bound so the descriptor table stays dense even when a
copy failed; the shader defines (`#define PT_GUIDE_DEDICATED 0|1` and
`#define PT_EMISSION_AVAILABLE 0|1`) control whether each SRV is declared/read. PSO caches are
keyed by mode, format, dedicated-guide availability and emission availability. The compile-time
defines are emitted by `guideDefine(dedicated)` and `emissionDefine(emission)`.

### Full-primary (`DX12_PT_FULL_PRIMARY=1`)

```hlsl
float3 radiance = covered ? (diffuse + specular) : NonNeg(DirectDiffuse.rgb);
#if PT_EMISSION_AVAILABLE
radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb);
#endif
return float4(radiance, 1.0); // then TONEMAP_FULL_PRIMARY_PS: exposure -> ACES -> sRGB
```

The emission is linear scene radiance and is added **before** the dedicated tone-map's
`PT_EXPOSURE`, Narkowicz ACES fit and single sRGB encode. Sky writes zero emission and keeps its
`DirectDiffuse.rgb` sentinel. `FULL_PRIMARY_HISTORY_PS` wraps the same combined value in the
unchanged relative-HDR clamp / 0.65 history blend, so history is mode-tagged and resets on camera
cuts, size/frame discontinuities, mode changes or failures exactly as before.

### Guided (default)

The guided target is display-linear carrier radiance. Emission is tone-mapped on its own with
the existing ACES fit and added before the final linear-light return / existing sRGB encode:

```hlsl
#if PT_EMISSION_AVAILABLE
outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb));
#endif
return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);
```

`AcesFitted(0) == 0`, so a zero-emission pixel gets exactly the old guided result. Emissive
blocks get a visible additive glow; `4.0` emission maps to about `0.97` display-linear before
the sRGB encode, rolling off rather than hard-clipping in scene units. The legacy guide fallback
and Stage-C history carry this addition unchanged; history still uses `t7`.

### Material debug (`DX12_PT_MATERIAL_DEBUG=...`)

The debug shader does not declare or read `PrimaryEmission`; emission is ignored. It still
never blends Stage-C history.

## Mechanism log lines

`System.err` (reaches `latest.log`) emits once on success:

```
[rt-path-trace] primary emission=RGBA16F <w>x<h> native=u10 copy=dx12RtPathTraceEmissionCopy preview=t6 additive=linear-HDR; sky=0
```

and once when the copy is unavailable / throws:

```
[rt-path-trace] primary emission=unavailable (dx12RtPathTraceEmissionCopy failed; preview emission addition disabled for this frame)
```

The full-primary mode line now includes `+primaryEmission` in its formula and
`emission=u10 linear-HDR added before transfer`. The existing dedicated/legacy guide lines and
first-dispatch log are unchanged.

## Verification performed

All commands were run from the repository root unless noted; `renderer` cargo commands were run
in `renderer/`. Java/Rust native tests used the workspace temp directory
`renderer/target/tmp-test` for `TEMP`/`TMP`.

1. `cargo fmt --all` — exit 0.
2. `cargo test -p redstone-rt --lib --offline` — **213 passed, 0 failed, 1 ignored** (including
   the new emission CPU/formula and source/wiring pins; descriptor pins `UAV_COUNT=11`,
   `DESCRIPTORS=25`, `PATH_TRACE_PRIMARY_EMISSION_UAV=10`).
3. `cargo test -p redstone-shaders --offline` — 27 + 12 + 8 + 1 doctest = **48 passed, 0 failed**
   (the build script recompiled the updated `rt_path_trace.hlsl`); a direct
   `dxc -T lib_6_3 -WX rt_path_trace.hlsl` also exited 0.
4. `cargo test -p redstone-rt --test path_trace_gpu --no-run --offline` — compiled, exit 0.
5. `cargo test -p redstone-native --lib --offline` — **88 passed, 0 failed, 22 ignored** with
   `TEMP`/`TMP` set to the workspace temp dir (the first run without that env hit an unrelated
   `surface_dump` temp-dir permission failure; rerun with the workspace temp dir is the
   acceptance result). Includes the new same-size RGBA16F emission-copy validation test.
6. Java:
   `java-mod\gradlew.bat -p java-mod test --tests 'com.xgdt.dx12.dx12.PathTracePreviewModesTest' --tests 'com.xgdt.dx12.dx12.PathTraceDedicatedGuideTest' --tests 'com.xgdt.dx12.dx12.PathTracePrimaryEmissionTest' --no-daemon`
   with `JAVA_HOME=C:\Users\ShibbityShwab\AppData\Roaming\PrismLauncher\java\temurin25\jdk-25.0.5.1+2-jre`,
   `GRADLE_USER_HOME=<repo>\.gradle`, `TEMP=TMP=<repo>\renderer\target\tmp-test` — exit 0
   (16 tests). Full `build --no-daemon` was also run (see final report for result).
7. DXC extracted Java preview variants: script
   `renderer/target/tmp-test/extract_pt_shaders.py` mirrors the Java text-block and `.replace`
   transformations, writes guided/full-primary × history/no-history × guide 0/1 × emission 0/1
   (16), material-debug views 1–4 × guide 0/1 × emission 0/1 (16), plus both tone-maps (2) and
   compiles each as `ps_6_2 -E main -WX` with Windows SDK `10.0.26100.0/x64/dxc.exe`:
   **34 variants compiled, exit 0**.
8. ABI: `gen_abi.py --dump-signatures`, `--doc-only`, `--check` — OK as recorded above.

No test or assertion was removed or skipped; existing guide/preview tests were updated only for
the new dense binding table (`t7` history, seven/eight-input PSO arrays) and new Rust descriptor
pins.

## Expected runtime behavior (for lead's live A/B)

- With `DX12_PT_FULL_PRIMARY=1` and an emissive synthetic pack: blocks with non-zero LabPBR
  scalar emission or proxies with emission become brighter than the reconstructed
  `diffuse + specular` path, with ACES roll-off; non-emissive pixels are unchanged versus the
  previous emission-free full-primary reconstruction. Sky stays unchanged (zero channel).
- Default guided preview: emissive blocks/proxies gain an additive glow; non-emissive pixels
  are unchanged at the formula level when the emission channel is zero. The guided preview
  remains carrier-based, so the glow adds to the existing textured carrier rather than
  replacing it; because the default has no exposure/ACES on the carrier, bright emission will
  roll off through its isolated ACES fit and then combine in display-linear space.
- Material-debug views do not glow and still show only the decoded guide.
- Mechanism lines should show the dedicated RGBA8 guide and `primary emission=RGBA16F ... native=u10`
  on the first successful frame. If only `primary emission=unavailable` appears, check the new
  DLL export and the new RGBA16F Java target; emission is disabled for that frame and the old
  look is retained.
- Full-primary history remains continuous for a static camera and re-seeds on cuts/resizes/mode
  changes; emission is inside the same history value, not a separate unfiltered overlay.

## Residual risk / open items

1. **No live/GPU verification in this unit.** DXC compilation and CPU/source tests do not prove
   the u10 write -> native copy -> Java t6 sample or the visual result on hardware.
2. One extra render-resolution RGBA16F copy per frame plus one extra SRV descriptor and one
   additional persistent render-size RGBA16F texture; cost is unmeasured (expected small, but
   the allocation is ~8 B/texel and must be recreated on resize).
3. The emission channel is block-average for terrain without `_s` sidecars; per-texel emissive
   colour requires the sidecar atlas. Primary dielectric entry interfaces themselves contribute
   zero emission (their secondary emission stays in the RR signals).
4. Very bright emission is clamped at 64 and then ACES-compressed; exact tuning against the
   synthetic pack/owner HDR paper-white expectation is a live-verification decision.
5. NRC path bridge (`DX12_NRC_PATH_BRIDGE`) remains default off, as documented in the preview
   modes doc; emission is not routed through NRC.

## Round 21 (2026-12-21) — emission debug view, alpha breadcrumbs and diagnosis

Round 20's synthetic A=100 vs A=0 LabPBR A/B showed no additive glow even though the guide copy,
the emission copy and the dedicated `u10` texture were all active in the runtime logs. This round
re-audited every link of the chain and added instrumentation that localizes the loss without a
GPU run by this unit.

### What the audit established

- **Shader decode is the LabPBR 1.3 contract.** `SampleLabPbrSidecars` reads `_s` alpha as
  emissive (`s.a >= 0.9995` is the 255 ignore sentinel, otherwise `saturate(s.a)`);
  `ApplyLabPbrTextures` overwrites `emission = saturate(baseAlbedo) * texel.emissive * 4.0`.
  `ResolveHitSurface` calls `LoadMaterial -> ResolveAtlasAlbedo -> ApplyLabPbrTextures` before
  the raygen captures `primaryEmission`; the capture precedes the bounce loop. No formula change
  was made: a 100/255 alpha on the wall's base albedo is ~1.57x albedo of linear emission, which
  either preview path would display prominently.
- **Binding/copy chain is consistent by construction.** `OutPrimaryEmission : register(u10)` is
  written on every raygen path; `PATH_TRACE_UAV_COUNT=11`, `PATH_TRACE_DESCRIPTORS=25`,
  `PATH_TRACE_PRIMARY_EMISSION_UAV=10`; `ensure_path_guides` creates the sixth RGBA16F texture
  and writes its UAV at slot 24; the dispatch transitions it to SHADER_RESOURCE; the native copy
  validates same-size RGBA16F and records source->destination on the same command list; Java
  allocates the RGBA16F target, copies into it and pushes it at `t6` between the guide (`t5`)
  and history (`t7`). History is demonstrably live, so the dense preview table order is right.
  No register overlap, format mismatch or stale-PSO key was found in the round-18 diff.
- **Java `_s` alpha copy preserves non-opaque alpha.** The loader uses
  `ImageIO.read` + `BufferedImage.getRGB(...)`, which returns non-premultiplied ARGB for PNG
  RGBA sources; `LabPbrAtlas.blit` copies `(argb >>> 24) & 0xFF` into the atlas alpha byte.
  The new `PathTraceEmissionDebugTest.labpbrEmissiveAlphaSurvivesPngDecodeAndIsCountedInTheAtlas`
  writes a synthetic `(120,128,0,100)` RGBA PNG, decodes it through the production
  `LabPbrAtlasLoader.decodePng`, blits it into a `LabPbrAtlas` and asserts RGB **and** alpha
  100 survive. The neutral fill is `(42,128,0,0)` (alpha 0 -> no emission).
- **Round-17 material-debug re-check.** The dedicated guide stores the **post-LabPBR**
  `diffuseAlbedo = albedo * (1 - metalness)` and `specularF0 = f0.x` (the raygen assigns
  `primaryDiffuseAlbedo = albedo` after `ResolveHitSurface` and `WritePrimaryGuide` uses that
  value). A fully metallic LabPBR block must therefore be black in the left `diffuseAlbedo`
  panel and bright/warm in the middle F0 panel. The round-17 screenshot's bright left third is
  textured base albedo, so it does not show metallic on those sprites; note the three mosaic
  panels show different screen thirds (different world regions), and with `sprites=3976` vs
  `labpbr_s=1322` in that run, sprites without a sidecar legitimately keep the neutral fill
  (bright albedo / F0 0.04). The round-17 guided wall mean of 65.60 equals the carrier wall mean
  seen in round 20 (65.4-65.6), which is what metallic `diffuseAlbedo -> 0` (diffuse modulation
  off) would produce, so the screenshot alone is not evidence that `_s` was unbound; it needs
  the emission/atlas breadcrumbs below to settle per-sprite coverage.

### New instrumentation (opt-in, no effect when env unset)

1. **Emission debug view** — `DX12_PT_EMISSION_DEBUG=1` (or `raw`/`linear`/`on`) shows the
   copied `t6` channel as `saturate(raw.rgb * 0.25)` display-linear for the plain `TONEMAP_PS`
   sRGB encode; `DX12_PT_EMISSION_DEBUG=brightness` (or `aces`/`tonemap`/`2`) shows
   `AcesFitted(raw.rgb * 2.0)`. Uncovered/sky texels (`raw.a < 0.5`) render the dark blue-gray
   sentinel `(0.012, 0.016, 0.024)` so sky is distinct from a covered but zero-emission hit
   (black). If `dx12RtPathTraceEmissionCopy` returned false that frame, the debug frame is solid
   magenta `(1, 0, 1)` because `t6` was not written (`PT_EMISSION_AVAILABLE=0`). The same raw
   view is reachable through `DX12_PT_MATERIAL_DEBUG=emission` (or `emissive`). Precedence:
   emission debug (env switch or material-debug alias) > material debug > full-primary >
   guided. Emission debug never uses Stage-C history and never reads the four RR signals, the
   guide, the carrier or a radiance bucket. Mechanism line (once):

   ```
   [rt-path-trace] preview mode=EMISSION_DEBUG env=DX12_PT_EMISSION_DEBUG value=<raw|brightness> source=t6(PrimaryEmission RGBA16F linear-HDR u10 copy); sentinel=uncovered(alpha<0.5) dark-blue-gray; copy=<available|unavailable(magenta)> view=<raw linear*0.25->sRGB|AcesFitted(linear*2)->sRGB>; history=off
   ```

   The shader is `EMISSION_DEBUG_BASE_PS` (+ `#define PT_EMISSION_DEBUG_VIEW <1|2>`), compiled
   through the existing dense seven-input preview pipeline (t0..t6) and the existing
   `guideDefine + emissionDefine` prefix; PSO caches are already keyed by mode.
2. **Java atlas emissive count** — `LabPbrAtlas.emissiveTexelCount()` (alpha 1..254) and
   `emissiveSentinelTexelCount()` (alpha 255) are computed from the built `_s` atlas and printed
   in the existing runtime summary as `_s.emissiveTexels=<n> _s.alpha255=<n>`, e.g.

   ```
   [rt-shadow] path-trace LabPBR sidecar atlases: sprites=... labpbr_s=... ... flags=3 size=4096x4096 _s.emissiveTexels=... _s.alpha255=... (... ms)
   ```
3. **Native upload alpha count** — `upload_labpbr_atlas` logs once per `_s` rebuild:

   ```
   [rt-path-trace] LabPBR _s atlas uploaded: 4096x4096 alpha0=<n> emissive(1..254)=<n> sentinel255=<n> (LabPBR A = emissive; 255 = ignored)
   ```
   The pure helper `labpbr_specular_alpha_counts` is unit-tested in `rtpso.rs`.

### How to read the A/B in one run

Run the A=100 pack with `DX12_PT_EMISSION_DEBUG=1` (and again with `=brightness`) and look at the
log + screenshot:

| Finding | Conclusion |
|---|---|
| `_s.emissiveTexels` / native `emissive(1..254)` is 0 for the A=100 pack | Alpha is lost between the pack PNG and the atlas bytes (loader/decode/sidecar match); the shader formula is not the suspect. |
| Counts are non-zero but the debug view is all sentinel dark blue-gray | `t6` copy is empty/stale or the debug shader is reading a cleared target; check the `copy=available` token and the emission-copy counter. |
| Debug view is black on the wall | `t6` is zero on covered pixels: emission decoded as 0 at the hit (alpha 255 sentinel or sampled texel not the intended sprite). |
| Debug view is magenta | `dx12RtPathTraceEmissionCopy` returned false that frame (`PT_EMISSION_AVAILABLE=0`); the existing `primary emission=unavailable` line is also printed once. |
| Debug view shows the expected ~albedo*1.57 glow, but the default guided capture still does not brighten | The loss is after `t6`: compare the same frame with `DX12_PT_FULL_PRIMARY=1` (pre-ACES addition) and check for a downstream pass overwriting the preview (NRC path correction/FSR/FG are the only remaining consumers). |

No shader formula, binding, PSO key or Java alpha-copy change was necessary from the static
audit; if the breadcrumbs show the atlas alpha is present and `t6` is non-zero while guided still
does not brighten, the next fix belongs downstream of `t6` and is outside this round's write
scope. This unit did not launch, stop, deploy or GPU-test the live client.

### Round 21 tests run

- `cargo fmt --all` — exit 0.
- `cargo test -p redstone-rt --lib --offline` — **214 passed, 0 failed, 1 ignored** (new
  `labpbr_specular_alpha_counts` unit test).
- `cargo test -p redstone-shaders --offline` — 27 + 12 + 8 + 1 doctest, exit 0.
- `cargo test -p redstone-native --lib --offline` — **88 passed, 0 failed, 22 ignored**.
- Java: `PathTraceEmissionDebugTest` (4 new tests), `PathTracePreviewModesTest` (updated
  `previewMode` arity and the emission-debug history guard; 8 tests), plus
  `PathTracePrimaryEmissionTest`, `PathTraceDedicatedGuideTest`, `LabPbrAtlasTest`: all pass;
  full `java-mod\gradlew.bat -p java-mod build --no-daemon` succeeded.
- No test or assertion was removed or skipped. The emission debug view was not GPU- or
  client-verified by this unit; DXC compilation of the Rust path-trace shader was unchanged
  (no HLSL edits in this round).

## Round 22 — opt-in raw `_s` sample probe (primary-emission diagnosis)

Round 22 adds a diagnostic path for the synthetic all-block LabPBR `_s=(120,128,0,100)` pack:
the atlas bytes contain 551,936 emissive texels and the t6 emission copy is live, yet covered
terrain emission is near zero. To separate "the sampled `_s` alpha is wrong at the primary hit"
from "the shading formula/downstream consumer drops emission", the shader can now replace the
opaque primary hit's u10 emission RGB with the **exact raw `_s` sample used by shading**.

* **Enable:** `DX12_PT_LABPBR_DEBUG=1|rgb` (raw RGB), `=alpha` (alpha replicated into RGB), or
  `=metal` (green replicated into RGB). Unset, `0`, or any other value = off (default path is
  bit-exact). View the result with `DX12_PT_EMISSION_DEBUG=1` (plain-sRGB raw view, linear 1.0
  displays as 0.25, i.e. mid-gray).
* **Plumbing:** a native-side `std::env::var("DX12_PT_LABPBR_DEBUG")` in `state.rs` is parsed by
  `rtpso::labpbr_debug_mode` and stored on `PathTracePipeline`; `labpbr_flags()` packs it into
  `LabPbrAtlasFlags.x` bits 8..15. No ABI/JNI/config/root-signature change. A one-shot evidence
  line `[rt-path-trace] LabPBR raw _s sample probe active: env=DX12_PT_LABPBR_DEBUG mode=...`
  is emitted on the first opt-in dispatch.
* **Sampling:** the shader factors the specular sidecar into
  `LabPbrSampleSpecularSidecar(attributes, atlasFootprint, out valid)`; both the real shading
  decode and the probe call it, so they share the bound-bit check, `GetDimensions`, footprint
  LOD and `LabPbrSampleFiltered` bilinear/trilinear read at `attributes.uv`. The probe cannot
  silently drift from the material path.
* **Alpha contract:** the u10 alpha stays `1.0` (covered-hit sentinel); the probe only replaces
  RGB. The Java `EMISSION_DEBUG_PS` treats `raw.a < 0.5` as sky, so writing `sample.a` into u10
  alpha would turn an A=100 (0.392) hit into the sky sentinel. Sample alpha is therefore read
  through `alpha` mode's RGB replication, not through payload alpha. Proxies and unbound
  sidecars yield black on covered hits.
* **Reading the probe:** `alpha` black on the wall means the sampled `_s` alpha is zero/ignored
  (UV/atlas alignment or upload/format issue); `alpha` bright (~0.392) while default emission
  stays near zero points downstream of the sampled texel (decode or consumer). `metal` mode
  (`_s.G=128` -> ~0.502) is a positive control for the same sampling path.
* **Tests:** new `rtpso` unit test for env parsing and mode-bit packing; new `path_trace` source
  pin covering the shader helper/probe tokens, ordering after `ResolveHitSurface`, final u10
  alpha 1 write, Java sky-sentinel contract, native env/setter plumbing. No test removed or
  skipped.
* **Not run by this unit:** the live client/GPU probe (per task rules); the lead must launch with
  both env vars set and capture the debug view. No concrete bug was fixed from this static slice
  alone beyond the probe itself.

## Round 23 (2026-12-21) — dedicated LabPBR emissive atlas (`t14`), primary emission fix

**Runtime finding that drove this round (round-23 probe, lead-run):** the sampled `_s` RGB/G
channels work (`metal` probe wall mean 89 / p99 101 for G=128), but the sampled `_s` alpha is
near-zero (`alpha` probe wall mean 0.5 / max 48; grass 0.6 / max 8) even though the uploaded
`_s` bytes contain 551,936 emissive texels (Java `_s.emissiveTexels` and the native
`LabPBR _s atlas uploaded: ... emissive(1..254)=...` breadcrumb agree). The loss is therefore
channel-specific to the sampled `.a` path of the `_s` RGBA8 texture — not the LabPBR decode
formula, not the loader, not `u10`, not the Java preview. The root cause inside the native
RGBA8 upload/copy/SRV/hardware alpha path was **not isolated further**; this round ships a
workaround that never reads `.a`.

### Mechanism

* **Derived atlas.** `PathTracePipeline::upload_labpbr_atlas` (with `normal == false`, i.e. the
  `_s` upload) now also derives a dedicated **emissive atlas** from the same validated `_s`
  bytes: `labpbr_emissive_atlas_from_specular(pixels)` emits one RGBA8 texel
  `(alpha, alpha, alpha, 255)` per `_s` texel. The LabPBR emissive byte is therefore carried in
  **R, G and B** of a separate `RGBA8_UNORM` texture of the same width/height/layout, with
  `A = 255` unused. RGBA8 (ordinal 6) was chosen over `R8_UNORM` (ordinal 0) deliberately:
  RGBA8 is the format the runtime probe proved samples correctly, and replicating into all
  three RGB channels survives a loss of any single channel; `R8_UNORM`'s 1-byte upload path is
  untested on this driver. The same `upload_labpbr_texture` helper creates the texture, maps one
  UPLOAD buffer, records `copy_buffer_to_texture` on the open path-trace command list and
  transitions to `SHADER_RESOURCE`; the upload buffer is retained in
  `labpbr_emissive_upload` alongside the texture. Size cost: one extra 2048x2048 RGBA8 texture
  (16 MiB at the current atlas size), uploaded only once per atlas rebuild, on the same
  generation as `_s`. Unbinding `_s` (`pixels == None`) unbinds the emissive atlas too.
* **Bindings / pins.** New `PATH_TRACE_EMISSIVE_SRV = 14` (`t14`), bound as
  `BlockEmissiveAtlas : register(t14)`. `PATH_TRACE_SRV_COUNT` 14 -> **15**, `PATH_TRACE_UAV_BASE`
  14 -> **15**, `PATH_TRACE_UAV_COUNT` unchanged 11, `PATH_TRACE_DESCRIPTORS` 25 -> **26** per
  set (3 ring sets = 78 descriptors). `LabPbrAtlasFlags.x` bit 2
  (`PATH_TRACE_LABPBR_FLAG_EMISSIVE = 4`) is set in `labpbr_flags()` when the emissive atlas
  exists (`labpbr_emissive()` accessor). All other root parameter indices are unchanged
  (`b0`=0, SRVs=1, UAVs=2, `b1`=3, `b2`=4, `b3`=5). `path_trace::dispatch` writes the `t14`
  SRV (or an explicit NULL SRV) from `pipeline.labpbr_emissive()` next to `t12`/`t13`.
* **Shader decode.** `LabPbrLoad`/`LabPbrBilinear`/`LabPbrSampleFiltered` now take an
  `atlasKind` (`RT_PATH_LABPBR_ATLAS_SPECULAR=0`, `_NORMAL=1`, `_EMISSIVE=2`) and share one
  explicit-footprint path for `t12`/`t13`/`t14` (same `AtlasClampUv`, `GetDimensions`,
  `AtlasMipLodFromFootprint`, bilinear/trilinear `Load` taps, no hardware sampler). The new
  `LabPbrSampleEmissiveSidecar(attributes, atlasFootprint, out valid)` gates on bit 2 and reads
  `t14.r`. In `SampleLabPbrSidecars`, `rawEmissive` starts as the sampled `_s` alpha `s.a`;
  when bit 2 is set and the emissive sample is valid it is replaced by `e.r`; the existing
  sentinel decode `rawEmissive >= 0.9995 ? 0.0 : saturate(rawEmissive)` is then applied
  unchanged (0 = none, 1..254 = emissive/255, 255 = ignored). **Fallback:** with the emissive
  atlas absent (bit 2 clear) the shader reads `_s.a` exactly as before; with all LabPBR bits
  clear `ApplyLabPbrTextures` is still a no-op, so vanilla packs stay bit-exact.
* **Alpha probe.** `DX12_PT_LABPBR_DEBUG=alpha` now samples the t14 emissive atlas
  (`LabPbrSampleEmissiveSidecar`, `.r` replicated into RGB) whenever it is bound and valid, and
  only falls back to `raw.aaa` (`_s.a`) when it is absent. `metal`/`rgb` modes still read the
  `_s` atlas. With the synthetic A=100 pack and `DX12_PT_EMISSION_DEBUG=1` the wall's wall
  probe should now read ~100/255 (comparable to the G=128 metal wall mean 89 / p99 101, scaled
  by 100/128) instead of the previous mean 0.5 / max 48; an A=0 pack must stay black.
  `DX12_PT_LABPBR_DEBUG=metal` (G=128 wall mean ~89-101) remains the positive control for the
  shared sampler.
* **Evidence lines (new, once per upload / generation).**
  - `[rt-path-trace] LabPBR emissive atlas uploaded: <w>x<h> RGBA8_UNORM t14 (R=G=B=_s alpha, A=255; separate texture sampled via .r, <bytes> bytes)`
    immediately after the existing `LabPBR _s atlas uploaded` line (same `_s` rebuild).
  - `[dx12-native] path-trace LabPBR sidecar atlases bound: generation=<n> size=<w>x<h> specular=<bound|absent> normal=<bound|absent> emissive=<bound|absent> (t12/t13/t14, RGBA8_UNORM uploaded once; block-average fallback when absent)`
  - `[dx12-native] LabPBR emissive atlas checked: t14 bound=<true|false> (separate RGBA8_UNORM atlas, R=G=B=_s alpha, A=255; shader reads .r; falls back to _s alpha when absent)`
  - The probe activation line keeps its prefix `[rt-path-trace] LabPBR raw _s sample probe active: env=DX12_PT_LABPBR_DEBUG mode=...` and now names the alpha source as `t14 emissive atlas R (falls back to _s alpha)`.

### Tests / verification in this round (CPU + compile only; no GPU/client run by this unit)

* `cargo fmt --all` (from `renderer/`) — exit 0.
* `cargo test -p redstone-rt --lib --offline` — **218 passed, 0 failed, 1 ignored** (new
  `rtpso::tests::labpbr_emissive_atlas_replicates_alpha_into_rgb_and_never_reads_its_own_alpha`,
  new `path_trace::tests::labpbr_emissive_atlas_is_a_separate_rgb_replicated_t14_signal`;
  updated descriptor/flag/source pins in `hit_attribute_srv_and_shading_contract_is_pinned`,
  `path_trace_hit_attribute_descriptors_and_root_constants_are_pinned`,
  `the_descriptor_rings_never_overlap`, `labpbr_raw_sample_probe_is_opt_in_and_reuses_the_shading_sample`).
* `cargo test -p redstone-shaders --offline` — 27 + 12 + 8 + 1 doctest, exit 0 (DXC
  `lib_6_3` recompiled `rt_path_trace.hlsl`; the new `t14` Load path and samplers compile).
* `cargo test -p redstone-rt --test path_trace_gpu --no-run --offline` — compiles, including the
  updated ignored `path_trace_labpbr_sidecars_override_the_block_average_material` (flags now
  `SPECULAR | EMISSIVE` and `labpbr_emissive().is_some()`) and the new ignored
  `path_trace_labpbr_emissive_atlas_drives_primary_emission` (A=0 vs A=100 `_s` uploads, reads
  u10 and requires brightened primary hits). **Not executed** (GPU lease reserved for the lead).
* `cargo test -p redstone-native --lib --offline` (with `TEMP=TMP=<repo>/renderer/target/tmp-test`)
  — **88 passed, 0 failed, 22 ignored**.
* Java: no Java source change; `java-mod\gradlew.bat -p java-mod build --offline --no-daemon`
  (JAVA_HOME temurin25, GRADLE_USER_HOME=<repo>\.gradle, TEMP=TMP=<repo>\renderer\target\tmp-test)
  — **BUILD SUCCESSFUL** (all tasks up-to-date). No Java test was added, removed or skipped.

### Residual risk / outstanding

* The underlying `_s` `.a` loss is worked around, not root-caused. If the same driver/upload
  issue also zeroes individual R/G/B channels (it did not for the probed `_s`), the replicas
  provide redundancy but not a guarantee; the `emissive=<bound|absent>` + `LabPBR emissive atlas
  checked` + probe lines localize any remaining failure to upload vs shader in one run.
* Bilinear filtering of the emissive atlas filters the replicated byte linearly, identical to
  the old `_s` alpha filter. The 255 sentinel is still a hard threshold after filtering, so a
  texel whose A=255 sentinel blends with emissive neighbours can shift across the sentinel;
  this is the same behaviour the old `_s.a` decode had and is unchanged by this round.
* The extra 16 MiB texture + upload buffer is persistent per pipeline; rebuilds happen only on
  resource reload (same retention rule as `_s`/`_n`; no per-buffer retire fence).
* **Not GPU/in-world verified by this unit.** The lead must rebuild, launch with
  `DX12_PT_LABPBR_DEBUG=alpha` / `DX12_PT_EMISSION_DEBUG=1`, and run the A=100 vs A=0 A/B to
  confirm the probe wall mean rises to the expected ~89-99 hex and that the default (non-debug)
  emission now renders.

## Round 24 (2026-12-21) — root cause of the neutral LabPBR sample: sidecar atlas ignored stitcher UV padding

**Runtime finding that drove this round (round-24 probe, lead-run):** with the all-block synthetic
LabPBR pack `_s=(120,128,0,100)` + `_n`, `DX12_PT_LABPBR_DEBUG=rgb` and
`DX12_PT_EMISSION_DEBUG=1` on terrain give wall meanRGB `[52.28, 91.62, 0.52]`, matching the
NEUTRAL `_s` fill `(42,128,0,0)` rather than the synthetic `(120,128,0)` (expected sRGB ≈
`[96,99,0]`); the `alpha` probe is near zero. So `LabPbrSampleSpecularSidecar(attributes.uv, ...)`
samples unpainted/neutral atlas texels on every real terrain hit.

**Diagnosis (MC 26.4 client bytecode + source audit; see `renderer/docs/P-020c-LABPBR.md` §9):**

* The baked UVs are NOT local: `FaceBakery.bakeVertex` stores `sprite.getU(u)/getV(v)` in
  `BakedQuad.packedUV`, `SectionBufferBuilder.writeBakedQuad` writes it verbatim into palette
  corner `+12`, and the Rust decoder/hit-attribute record forwards it verbatim. They are
  normalized atlas-global `[0,1]` coordinates. `t11` base-albedo sampling is therefore correct.
* `TextureAtlasSprite`'s UV basis origin is `(getX() + padding, getY() + padding)`:
  `u0 = (x+padding)/W`, `u1 = (x+padding+contents.width())/W`. `Stitcher` sets
  `padding = (1 << mipLevel) << Math.clamp(maxAnisotropyBit - 1, 0, 4)` (16 px for mipLevel 4,
  anisotropic filtering off), while `getX()` returns the raw stitch `x`.
* `LabPbrAtlasLoader` blitted sidecars at `getX()/getY()`, i.e. `padding` texels left/above the
  baked UV basis. At padding 16 a 16×16 sprite sample lands in the next cell's unpainted padding
  — neutral fill — which is exactly the observed result.

**Fix (Java atlas builder only; no shader/Rust/ABI/descriptor/config change):**
`LabPbrAtlasLoader.uvBasisOrigin(u0, atlasSize)` (`round(u0 * atlasSize)`, clamped) is now used
with `sprite.getU0()`/`getV0()` as the sidecar blit origin. Zero padding reproduces `getX()`
exactly. `BuildResult`/summary add `uvOriginPadded=<n> uvOriginPadMax=<n>px` so the runtime
`path-trace LabPBR sidecar atlases:` line proves the fix engaged.

**Tests run (CPU + compile only; no GPU/client run by this unit):** `cargo fmt --all` exit 0;
`cargo test -p redstone-rt --lib --offline` 218 passed / 1 ignored; `cargo test -p
redstone-shaders --offline` 27+12+8+1 passed; `cargo test -p redstone-rt --test path_trace_gpu
--no-run --offline` compiles; `cargo test -p redstone-native --lib --offline` 88 passed / 22
ignored; `java-mod\gradlew.bat -p java-mod build --offline --no-daemon` BUILD SUCCESSFUL (133
tests, 0 failures). New `LabPbrAtlasLoaderTest` (3 tests) pins the UV-basis origin formula and
that baked-UV-basis sampling of a padded sprite returns the synthetic `_s`/`_n` paint with the
fixed placement while the old raw-origin placement reproduces the neutral-fill failure.

**Expected after rebuild/deploy:** `rgb` probe wall mean ≈ `[96,99,0]`; `alpha` probe ≈ 88 hex
(A=100 → 0.392 → ×0.25 → sRGB) for the t14 emissive atlas / `_s.a`; `A=0` black; `metal` ≈ 99
positive control. Vanilla/no-sidecar fallback is untouched (flags clear → shader no-op; zero
padding → identical blit origin). The earlier "`_s.a` is lost" conclusion is superseded: the
`.a`/t14 path was reading neutral texels too. Residual risk: sidecar padding texels stay neutral
(no edge extrusion), only first animation frame, and the fix was not GPU-verified by this unit.

## Round 25 (2026-12-21) — block-average `LabPbrSidecar` decode aligned with LabPBR 1.3

The legacy block-average fallback that supplies terrain emission (and roughness/metalness) when
the per-texel `_s` sidecar atlas is not bound/valid previously read `_s` **B** as emissive and
**A** as an opacity weight, so a LabPBR 1.3 pack's alpha emission was lost and its metal/roughness
averages were wrong. `LabPbrSidecar.average()` (Java only; used by `BlockMaterialLibrary`) now
mirrors `LabPbrAtlas` and the shader:

* `_s`.R → per-texel `clamp((1 - R/255)^2, 0.04, 1)`, equal-weight mean, final clamp
  `[0.04, 0.97]` for the 8-bit roughness code (old: `1 - mean(R/255)`).
* `_s`.G → fraction of texels with `G >= 230` = metal (old: continuous `mean(G/255)`).
* `_s`.A `1..254` → linear emissive `A/255`; `A=255` ignored/no emission. Alpha is emissive, not
  opacity: all texels have equal weight and an all-zero-alpha frame is valid neutral data, not
  null (old: alpha-weighted, `a < 8` skipped, B emissive).
* `_s`.B → porosity (0..64) / subsurface scattering (65..255), never emissive.
* Neutral `(42,128,0,0)` → roughness `0.6977` (code 178), non-metal, zero emission. A missing `_s`
  sidecar still defaults to roughness 0.70 / no metal / no emission.

The flags word (bits 8..15 roughness, 16..19 metalness, 20..27 emissive), ABI, native material
struct, shader and Rust are unchanged. **No F0 field exists in the block-average flags:**
`LoadMaterial` keeps its existing dielectric F0 default/heuristic (0.04, 0.055 for the specular
bit, 0.07 for glass) and blends F0 toward base albedo by the averaged metal fraction. Exact
per-texel F0 (`G/255 * 0.08` for `G < 230`, albedo for `G >= 230`) remains atlas-only, so neutral
block-average rows can still differ from the per-texel neutral F0 0.0402; changing that needs a
native/shader/ABI change outside this slice.

Primary-emission effect: for blocks without a valid per-texel `_s` sample, `LoadMaterial` now
feeds `emission = saturate(albedo) * (emissiveCode / 255) * 4` from the LabPBR 1.3 alpha average
instead of the old B-channel heuristic; `u10` capture, `t6` copy, additive preview formulas and
the t14 path are untouched. Verified by `LabPbrSidecarTest` (13 JUnit tests incl. A=100 →
emissive 100/255, A=255 → 0, B never emits, neutral fill, G 230 metal threshold, first-frame
animation, PNG round trip) and full `gradlew.bat -p java-mod build --offline --no-daemon`
(BUILD SUCCESSFUL; 24 suites, 139 tests, 0 failures, 0 errors, 0 skipped). No GPU/client run by
this unit; see `renderer/docs/P-020c-LABPBR.md` §10 for
the full old-vs-new table and residual risks. Stale prose in
`docs/PATH-TRACE-STAGE-C-2026-12-14.md` and `docs/STATUS.md` was not edited (outside write scope).

## Full-primary quality slice (2026-12-21) — emission placement unchanged

The opt-in `DX12_PT_FULL_PRIMARY=1` preview gained shader-side auto exposure, an optional
Reinhard transfer and a default-on 3x3 guide-edge-aware spatial denoise (see
[`PATH-TRACE-PREVIEW-MODES.md`](PATH-TRACE-PREVIEW-MODES.md) §3.3, §3.4 and §8). The primary-
emission contract is unchanged: `u10` is still copied to `t6` after the path-trace/RR dispatch
and `FULL_PRIMARY_PS` still adds `NonNeg(PrimaryEmission.rgb)` as linear scene radiance after
the reconstructed `covered ? diffuse + specular : DirectDiffuse.rgb` radiance. With denoise
enabled in its default full-primary form the spatial filter runs on the reconstructed radiance
**before** that emission addition, so emissive texels are not spatially filtered; then the
combined linear HDR value goes through auto exposure (default on, key 0.10) × manual
`PT_EXPOSURE`, the ACES (default) or Reinhard fit, and one sRGB encode. The guided preview's
ACES-fitted additive emission and the material-debug exclusion are untouched. No HLSL, native
channel, copy export, descriptor or ABI changed in this slice.

## Coloured-metal specular F0 slice (2026-12-21) — emission contract unchanged

The opt-in path-trace preview gained a full-RGB specular F0 guide: the path raygen's `u9`
specular-albedo guide now carries `rgb = sqrt(saturate(F0.rgb))` (coloured LabPBR metal F0),
and the additive export `dx12RtPathTraceSpecularGuideCopy` copies the same RGBA16F texture into
the Java preview target sampled at `t8` for guided/full-primary/material-debug. Emission is
untouched: `u10` is still the dedicated additive linear-HDR channel, `dx12RtPathTraceEmissionCopy`
still copies it to `t6`, full-primary still adds it after the RGB-F0 re-applied reconstruction
(and before auto exposure/ACES/sRGB), the guided preview still adds its ACES-fitted contribution,
and material debug still excludes it. History remains `t7`; the preview pipeline SRV table grew
from 7/8 to a dense 9 entries `t0..t8` (specular F0 guide at `t8`), which is the only emission-
adjacent binding change (none to `t6`). The four RR signal RGB values, `u6` and the albedo-free
contract are unchanged. Details, ABI impact, tests and residual risk:
[`PATH-TRACE-COLOURED-F0-2026-12-21.md`](PATH-TRACE-COLOURED-F0-2026-12-21.md). No GPU/live
validation was run in this slice.
