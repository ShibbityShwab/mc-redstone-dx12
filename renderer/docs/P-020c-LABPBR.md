# P-020c LabPBR per-texel `_s` / `_n` sidecars on path-trace hits

Status: implemented and CPU-verified; **not GPU/in-world verified** (live client not launched,
no deploy, no GPU test lane). Shaders compile with DXC `lib_6_3` at build time.

## 1. What this slice adds

On top of P-020c atlas base colour (`t11`, unchanged), the opt-in path tracer now binds two
aligned per-texel LabPBR sidecar atlases sampled at the same interpolated typed-hit UVs with
the same explicit-footprint trilinear helper:

| register | binding | content |
|---|---|---|
| `t12` | `BlockSpecularAtlas` | LabPBR `_s` atlas, RGBA8_UNORM, stitched `minecraft:blocks` layout |
| `t13` | `BlockNormalAtlas` | LabPBR `_n` atlas, RGBA8_UNORM, same layout |
| `b2` | `PathTraceLabPbrFlags` (`uint4` root constants) | x bit 0 = `t12` bound, bit 1 = `t13` bound |

Root signature: SRV table grows 12 -> 14 descriptors (`t0..t13`), UAV base 14, descriptors/set
14 + 4 = **18**, still 3 ring sets (`HEAP_SETS = 3`). `b1` keeps its 4 DWORDs. `b2` is root
parameter 4 with 4 DWORDs. With both `b2` bits clear, `ApplyLabPbrTextures` is a no-op: vanilla
packs (`labpbr_s=0 labpbr_n=0`) keep the exact block-average roughness/F0/metal/emission and
geometric normal path.

## 2. Java bridge and atlas builder

* `LabPbrAtlas` (pure, no Minecraft/AWT): the 2048x2048 RGBA8 sidecar atlas pair, neutral fill,
  nearest-scaled first-frame blit into a sprite rectangle, LabPBR 1.3 channel decode helpers.
  (`LabPbrAtlasTest`, 6 JUnit tests: neutral fill/flags, specular rect placement, normal nearest
  scaling, animated-strip first frame, out-of-bounds clipping, byte decode contract.)
* `LabPbrAtlasLoader`: iterates the stitched atlas sprite list (private `TextureAtlas.sprites`
  via reflection with a resource-list + `TextureAtlas.getSprite` fallback), reads
  `TextureAtlasSprite.getX()/getY()` and `SpriteContents.width()/height()`, resolves
  `<namespace>:textures/<path>_s.png` / `_n.png` from `ResourceManager.listResources("textures",
  ...)` (top pack wins), decodes with ImageIO and copies the first frame into the sprite rect.
  Animation strips use the first `width x width` frame, matching `LabPbrSidecar.average`.
* `Dx12RtShadowDriver.syncPathTraceLabPbrAtlases` runs on the render thread next to the existing
  atlas view lookup. It rebuilds only when the atlas object, Dx12 view handle or resource-manager
  identity changes (and skips while the atlas has 0 stitched sprites). It sends the two arrays
  once per rebuild; when a sidecar is absent the corresponding array is empty. No per-frame
  copies; no pack is faked.
* JNI (ABI v2 addition, manifest + `java-signatures.txt` + `ABI.md` regenerated):
  `Dx12Native.dx12RtPathTraceSetLabPbrAtlases(int width, int height, byte[] specular,
  byte[] normal)` -> `Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceSetLabPbrAtlases`.
  Validation: each non-empty array must be exactly `width*height*4` bytes (<= 64 MiB); both
  empty or width/height 0 clears the binding.
* Native (`state.rs`): the setter only stores the pending byte vectors + bumps a generation
  (bounded one-shot state, no GPU work on the JNI thread). At the next `dx12RtDispatchPathTrace`,
  if the pipeline generation differs, `PathTracePipeline::upload_labpbr_atlas` creates the
  RGBA8_UNORM texture, maps an UPLOAD buffer, records `copy_buffer_to_texture` on the same open
  command list, leaves the texture in `SHADER_RESOURCE`, and keeps the upload buffer alive with
  the texture. `path_trace::dispatch` writes the SRVs (or NULL SRVs) and the `b2` flags.
  Expected `dll-diag.log` line (once per rebuild):
  `[dx12-native] path-trace LabPBR sidecar atlases bound: generation=<n> size=2048x2048 specular=<bound|absent> normal=<bound|absent> (t12/t13, RGBA8_UNORM uploaded once; block-average fallback when absent)`
  and Java `latest.log` / stderr:
  `<prefix> path-trace LabPBR sidecar atlases: sprites=<n> labpbr_s=<n> labpbr_n=<n> decodeFail=<n> flags=<0..3> size=2048x2048 (<ms> ms)`.

## 3. LabPBR 1.3 semantics used everywhere

Source: shaderLABS LabPBR Material Standard (rev 935, Feb 2026)
<https://shaderlabs.org/wiki/LabPBR_Material_Standard>. The byte semantics are mirrored in
`LabPbrAtlas` (Java), `path_trace.rs` (Rust CPU mirrors + test) and `rt_path_trace.hlsl`:

| map.channel | LabPBR meaning | decode in this slice |
|---|---|---|
| `_s`.R | perceptual smoothness `255 = smooth` | `roughness = clamp((1 - R/255)^2, 0.04, 1)` |
| `_s`.G 0..229 | linear dielectric F0 in 0..8% | `f0 = G/255 * 0.08`, `metalness = 0` |
| `_s`.G 230..255 | predefined (230..254) / custom (255) metal | `metalness = 1`, `f0 = albedo`, diffuse albedo *= 0 (custom-metal path; predefined N/K table not evaluated) |
| `_s`.B 0..64 | porosity | `porosity = B/64` decoded and carried; not shaded yet |
| `_s`.B 65..255 | subsurface scattering | `sss = (B-65)/190` decoded and carried; not shaded yet |
| `_s`.A 0..254 | linear emissive | `emissive = A/255`, emission = base albedo * emissive * 4.0 (same 4x as the block-average contract) |
| `_s`.A 255 | ignored / no emission | `emissive = 0` |
| `_n`.RG | tangent-space normal XY, DirectX Y-down | `xy = rg*2-1`, `z = sqrt(saturate(1-dot(xy,xy)))` (B is not a normal component) |
| `_n`.B | material AO | decoded as `ao` (carried; not yet applied to ambient occlusion) |
| `_n`.A | height | neutral fill 255; not shaded |

Neutral fill: `_s = (42, 128, 0, 0)` (roughness ~0.697, dielectric F0 ~0.0402, no metal, no
emission); `_n = (128, 128, 255, 255)` (flat normal, AO 1). Sprites without a sidecar in a
LabPBR pack therefore shade as the default dielectric, not the block-average heuristic.

The pre-existing **block-average** `LabPbrSidecar` packing (bits 8..15 roughness, 16..19
metalness, 20..27 emissive; `_s` R smoothness `1-R/255`, G metalness average, B emissive) is
unchanged and still supplies the no-sidecar fallback. It is a legacy heuristic, not the LabPBR
1.3 per-texel contract above; with `b2 == 0` nothing in this slice changes it.

## 4. Shader shading changes

* `SampleLabPbrSidecars` samples `t12`/`t13` with `LabPbrSampleFiltered` + `LabPbrBilinear` +
  `LabPbrLoad` (same `AtlasMipLodFromFootprint`, UV clamp, no V flip, no hardware sampler).
  The sidecar atlases have one mip (the atlas builder uploads a single level), so the helper
  reduces to a bilinear sample at the footprint-derived mip-0; the LOD argument remains explicit
  because DXR `lib_6_3` forbids `ddx`/`ddy`. Sidecar texels are linear data and are never
  sRGB-decoded; base colour keeps its existing EOTF + per-face tint.
* `ApplyLabPbrTextures` runs after `LoadMaterial` + `ResolveAtlasAlbedo` on:
  primary opaque hits, opaque reflection hits of the water/glass primary,
  opaque transmission-exit hits, and secondary bounce hits. Water/glass primary optical-class
  selection (IOR, absorption, TIR loop, exit-family check) is unchanged; entities are unchanged.
  With a valid `_s` sample: roughness is replaced by the texel roughness; dielectric F0 is
  replaced by the texel F0; a metal sets F0 = saturate(baseAlbedo) and removes diffuse albedo;
  emission is replaced by `saturate(baseAlbedo) * emissive * 4.0`. Primary RR albedo-free guide
  packing happens after this, so the guide sees the per-texel diffuse albedo and scalar F0 (for
  metal, `f0.x` is the albedo red channel — the scalar-F0 BRDF approximation is unchanged).
* Normal mapping: `_n` is decoded to tangent space and rotated through a box-projected
  orthonormal frame derived from the geometric face normal and Minecraft's +u/+v texture axes
  (`Y`-dominant: T=+X, B=+Z; `X`-dominant: T=+Z, B=+Y; else T=+X, B=+Y). The mapped normal is
  blended `normalize(lerp(N, mapped, 0.35))` (bounded to 35%), accepted only when
  `dot(perturbed, N) > 0.05`, else N is kept. This is a detail perturbation for direct diffuse
  and GGX continuation/reflection; it does not rotate per-face UVs (grass tops/side rotations,
  arbitrary models) and is not a full tangent-space PBR normal map. Ray-origin bias still uses
  the resulting N, bounded by the 35% blend.

## 5. Verification run in this slice

```
cargo fmt --all                                      exit 0
cargo test -p redstone-rt --lib --offline            190 passed; 0 failed; 1 ignored
cargo test -p redstone-shaders --offline             27 + 12 + 8 + 1 doctest passed; 0 failed
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline   compiles (new ignored probe included)
cargo test -p redstone-native --lib --offline        86 passed; 0 failed; 22 ignored
python renderer/tools/abi/gen_abi.py --check         OK java=204 exports=199 implemented=147 stubs=59 additions=7 doc=fresh
gradlew.bat test --offline --no-daemon               BUILD SUCCESSFUL (110 tests incl. 6 new LabPbrAtlasTest)
gradlew.bat build --offline --no-daemon              BUILD SUCCESSFUL
```

New CPU tests: `LabPbrAtlasTest` (Java), `labpbr_sidecar_decode_mirrors_the_shader_contract`
(Rust), expanded `hit_attribute_srv_and_shading_contract_is_pinned` tokens (t12/t13/b2/decode/
apply sites), `rtpso` descriptor/root-signature pins (14 SRVs, UAV base 14, 18 descriptors,
root parameter 4 b2), and an ignored GPU probe
`path_trace_labpbr_sidecars_override_the_block_average_material` (synthetic all-metal `_s`
atlas vs fallback; compiled, not run).

## 6. Residual risks / not done

* **No GPU or in-world run.** The new probe is `#[ignore]` and was not executed; the live client
  was not launched per the task. Shader compilation + CPU tests are the only evidence here.
  Validation of the 16 MiB texture uploads, SRV format compatibility, and the visual effect in a
  real LabPBR pack remains outstanding.
* Predefined LabPBR metals (G 230..254) use the custom-metal approximation (F0 = albedo) instead
  of their N/K tables; G is treated as binary metal, not partial metalness.
* `_s` B porosity/SSS and `_n` B AO/A height are decoded but not shaded; emission B-vs-A legacy
  interpretation of the block-average path is intentionally left untouched for fallback parity.
* The box-projected tangent frame ignores UV rotation/mirroring and is not a true per-face
  tangent basis; normal perturbation is deliberately bounded to 35%.
* In a LabPBR pack, a sprite without a `_s` sidecar gets the neutral default (roughness 0.70,
  F0 0.04) instead of the block-average heuristic. Vanilla packs (zero sidecars) are unaffected.
* The sidecar atlas upload buffer is retained with the texture and replaced on the next rebuild
  without an explicit per-buffer retire fence; rebuilds happen only on resource reload, after
  earlier frames have retired. A ring/retire fence would harden a pathological reload storm.
* `TextureAtlas.sprites` is accessed reflectively with a resource-list fallback; a future MC
  change to either the field name or the sprite-name/resource-id mapping would silently yield
  an empty sidecar atlas (flags 0) and keep the fallback rather than crash.

## 7. Round 22 diagnostic: raw `_s` primary-sample probe

`DX12_PT_LABPBR_DEBUG=1|rgb|alpha|metal` (native env, default off) sets a probe mode stored on
`PathTracePipeline` and packed into `LabPbrAtlasFlags.x` bits 8..15. On opaque primary hits the
shader calls the same new `LabPbrSampleSpecularSidecar(attributes, atlasFootprint, out valid)`
helper used by `SampleLabPbrSidecars` and replaces only the u10 emission RGB with the raw sample:
`rgb` = raw RGB, `alpha` = `raw.a` replicated, `metal` = `raw.g` replicated. Combined with
`DX12_PT_EMISSION_DEBUG=1` this shows the actual sampled `_s` channels on screen. u10 alpha stays
1 because the Java debug preview uses it as a covered-hit sentinel; sample alpha is viewed via
RGB replication. Proxies and unbound sidecars read black. The default shading/emission path is
unchanged when the env is unset. The probe was not GPU/client-run by this unit; findings guide
the lead's runtime diagnosis (see `docs/PT-08-PRIMARY-EMISSION.md`, Round 22).
