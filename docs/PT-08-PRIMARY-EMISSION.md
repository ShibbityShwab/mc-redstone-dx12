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
  - `PATH_TRACE_UAV_COUNT = 11` and `PATH_TRACE_DESCRIPTORS = 25` (14 SRVs `t0..t13` plus
    11 UAVs `u0..u10`);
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
