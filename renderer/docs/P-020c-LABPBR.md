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
  nearest-scaled first-frame blit into a sprite rectangle, clamped-edge padding extrusion with
  painted-texel ownership, LabPBR 1.3 channel decode helpers. (`LabPbrAtlasTest`, 13 JUnit tests:
  neutral fill/flags, specular rect placement, normal nearest scaling, animated-strip first
  frame, out-of-bounds clipping, seven extrusion/ownership cases, byte decode contract.)
* `LabPbrAtlasLoader`: iterates the stitched atlas sprite list (private `TextureAtlas.sprites`
  via reflection with a resource-list + `TextureAtlas.getSprite` fallback), reads
  `TextureAtlasSprite.getU0()/getV0()` (and `getX()/getY()` for padding) and
  `SpriteContents.width()/height()`, resolves
  `<namespace>:textures/<path>_s.png` / `_n.png` from `ResourceManager.listResources("textures",
  ...)` (top pack wins), decodes with ImageIO and copies the first frame into the sprite rect.
  Animation strips use the first `width x width` frame, matching `LabPbrSidecar.average`. After
  all content blits, each blitted sprite's UV-padding ring is extruded from its clamped content
  edge (§11).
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
  (round 23 appends `emissive=<bound|absent>` and changes the suffix to `(t12/t13/t14, ...)`;
  see §8).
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

The **block-average** fallback (`LabPbrSidecar`, used by `BlockMaterialLibrary` to fill the
existing flags word: bits 8..15 roughness, 16..19 metalness, 20..27 emissive) now uses the same
LabPBR 1.3 channel interpretation as the per-texel atlas, within the scalar fields that word can
carry (see §10 for the round-25 alignment):

* `_s` R: each texel decodes to `clamp((1 - R/255)^2, 0.04, 1)`; the equal-weight mean is
  finally clamped to `[0.04, 0.97]` for the 8-bit code.
* `_s` G: `G >= 230` is metal (predefined 230..254 / custom 255), `G < 230` is dielectric; the
  average stores the fraction of metal texels, quantised to 4 bits. The flags word has no F0
  field, so dielectric F0 remains `LoadMaterial`'s existing default/heuristic and the metal
  fraction blends F0 toward the base albedo (`albedo *= 1 - fraction`). Exact per-texel F0
  (`G/255 * 0.08` dielectric, albedo for metal) is only carried by the sidecar atlas.
* `_s` B: porosity (0..64) / subsurface scattering (65..255); it is not part of the scalar
  average and never produces emission.
* `_s` A: linear emissive `A/255` for `A = 1..254`; `A = 255` is ignored/no emission. Alpha is
  emissive, not opacity: every sampled texel has equal weight and an all-zero-alpha frame is
  valid neutral data, not a transparent frame.

Neutral `_s = (42,128,0,0)` therefore decodes to roughness `(1 - 42/255)^2 = 0.6977` (code 178),
non-metal, zero emission. With `b2 == 0` the shader still consumes only this block-average
flags-word contract.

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
* Normal mapping: `_n` is decoded to tangent space and rotated through the sign-correct
  Minecraft default-cube face frame (`LabPbrFaceUVTangentBasis`): UP T=+X,B=+Z; DOWN
  T=+X,B=-Z; WEST T=+Z,B=-Y; EAST T=-Z,B=-Y; NORTH T=-X,B=-Y; SOUTH T=+X,B=-Y
  (`T x B = -N`, DirectX Y-down). For tilted normals the basis is Gram-Schmidt projected into
  the shading plane. The mapped normal is blended `normalize(lerp(N, mapped, 0.35))` (bounded
  to 35%), accepted only when `dot(perturbed, N) > 0.05`, else N is kept. This is a detail
  perturbation for direct diffuse and GGX continuation/reflection; custom per-face UV rotations
  or mirrored model faces are still not represented and it is not a general tangent-space PBR
  normal map. Ray-origin bias still uses the resulting N, bounded by the 35% blend.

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

New CPU tests: `LabPbrAtlasTest` (Java), `labpbr_sidecar_decode_mirrors_the_shader_contract`,
`labpbr_default_face_tangent_basis_matches_minecraft_face_uvs` (six-face T/B/handedness + tilted
orthonormality + shader source pins),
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
* `_s` B porosity/SSS and `_n` B AO/A height are decoded but not shaded. The block-average
  fallback reads A (not B) as emissive, G >= 230 as metal and squared R as roughness, but it
  carries no dielectric F0 or predefined-metal N/K table; those remain per-texel-atlas-only.
* The corrected default-cube face frame still ignores custom per-face UV rotation/mirroring and
  is not a general tangent basis for arbitrary models; normal perturbation is deliberately
  bounded to 35%. The earlier `abs(N)` frame was wrong on 5/6 default faces (reviewed in
  `docs/PBR-PACK-REVIEW.md` on branch `dsh-95668fda-c3de` F1).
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

## 8. Round 23 — dedicated emissive atlas (`t14`) for LabPBR alpha

**Finding (round-23 runtime probe, lead-run):** sampled `_s` RGB/G works (metal probe wall mean
89 / p99 101 for G=128), but sampled `_s` alpha is near-zero (alpha probe wall mean 0.5 / max 48)
although the uploaded `_s` bytes carry 551,936 emissive texels. The loss is specific to the
sampled alpha path; the decode formula, loader, `u10` channel and Java preview are not the cause.
The root cause inside the native RGBA8 upload/copy/SRV/hardware alpha path was not isolated; the
fix stops reading `.a` at all.

### What changed

| register | binding | content | bound flag (`LabPbrAtlasFlags.x`) |
|---|---|---|---|
| `t12` | `BlockSpecularAtlas` | `_s` RGBA8_UNORM (`R` smoothness, `G` F0/metal, `B` porosity/SSS, `A` legacy emissive) | bit 0 (`= 1`) |
| `t13` | `BlockNormalAtlas` | `_n` RGBA8_UNORM | bit 1 (`= 2`) |
| **`t14`** | **`BlockEmissiveAtlas`** | **derived emissive atlas: RGBA8_UNORM, `R=G=B=_s alpha`, `A=255` unused; same size/layout/UVs as `t12`; sampled via `.r`** | **bit 2 (`= 4`)** |

Descriptor pins: `PATH_TRACE_SRV_COUNT` 14 -> **15** (`t0..t14`), `PATH_TRACE_UAV_BASE` 14 -> **15**,
`PATH_TRACE_UAV_COUNT` stays 11 (`u0..u10`), `PATH_TRACE_DESCRIPTORS` 25 -> **26** per set
(3 ring sets = 78 slots). Root parameter indices are unchanged. The sRGB/linear flags, `b1`/`b2`/
`b3` layouts and all other descriptor slots are unchanged.

* **Derivation (native, `rtpso.rs`).** `labpbr_emissive_atlas_from_specular(pixels)` maps each
  `_s` RGBA8 texel `(r,g,b,a)` to `(a,a,a,255)`; a pure helper with a unit test
  (`labpbr_emissive_atlas_replicates_alpha_into_rgb_and_never_reads_its_own_alpha`). The
  `upload_labpbr_atlas(..., normal=false, ...)` path validates the `_s` byte length as before,
  uploads `_s` through the shared `upload_labpbr_texture` helper (RGBA8_UNORM ordinal 6, UPLOAD
  buffer, `copy_buffer_to_texture`, `SHADER_RESOURCE`), then uploads the derived emissive atlas
  the same way on the same command list and generation. `labpbr_emissive_upload` retains the
  upload buffer. Unbinding `_s` clears `labpbr_emissive`/`labpbr_emissive_upload` too.
* **Why RGBA8, not R8_UNORM.** `R8_UNORM` is ordinal 0 in the `GpuFormat` table and the copy
  planner can handle 1-byte texels, but that upload/format path has no runtime evidence on this
  driver. RGBA8 is the format the round-23 probe proved samples correctly, and replicating the
  alpha byte into `R`, `G` and `B` keeps the signal alive even if one channel were affected. The
  cost is 16 MiB at the current 2048x2048 sidecar size, uploaded once per atlas rebuild.
* **Shader (`rt_path_trace.hlsl`).** `LabPbrLoad`/`LabPbrBilinear`/`LabPbrSampleFiltered` take
  an `atlasKind` (`0` = `_s`, `1` = `_n`, `2` = emissive) so all three atlases share the exact
  same `AtlasClampUv`, `GetDimensions`, `AtlasMipLodFromFootprint`, bilinear/trilinear `Load`
  filter contract. `LabPbrSampleEmissiveSidecar(attributes, atlasFootprint, out valid)` checks
  `attributes.valid`, bit 2 and dimensions, then samples `t14`. `SampleLabPbrSidecars` uses
  `rawEmissive = s.a` as the fallback and replaces it with `e.r` when bit 2 is set and the
  emissive sample is valid; the sentinel decode is unchanged
  (`rawEmissive >= 0.9995 ? 0.0 : saturate(rawEmissive)`). When bit 2 is clear (older/absent
  atlas) the `_s` alpha path is byte-for-byte the old behaviour; when all bits are clear
  `ApplyLabPbrTextures` remains a no-op (vanilla fallback exact).
* **Debug probe.** `DX12_PT_LABPBR_DEBUG=alpha` samples the t14 emissive atlas `.r` when it is
  bound/valid (and falls back to the sampled `_s` alpha otherwise); `metal` continues to read
  `_s.G` as the positive control; `rgb` continues to read `_s.rgb`. With an all-A=100 synthetic
  pack, `alpha` mode + `DX12_PT_EMISSION_DEBUG=1` should now show the wall at ~100/255 (the
  old probe measured wall mean 0.5 / max 48). A=0 remains black.
* **Evidence lines.**
  - `[rt-path-trace] LabPBR emissive atlas uploaded: <w>x<h> RGBA8_UNORM t14 (R=G=B=_s alpha, A=255; separate texture sampled via .r, <bytes> bytes)`
  - `[dx12-native] path-trace LabPBR sidecar atlases bound: generation=<n> size=<w>x<h> specular=<bound|absent> normal=<bound|absent> emissive=<bound|absent> (t12/t13/t14, RGBA8_UNORM uploaded once; block-average fallback when absent)`
  - `[dx12-native] LabPBR emissive atlas checked: t14 bound=<true|false> (separate RGBA8_UNORM atlas, R=G=B=_s alpha, A=255; shader reads .r; falls back to _s alpha when absent)`

### Tests run (CPU + compile; no GPU/client run by this unit)

```
cargo fmt --all                                                        exit 0
cargo test -p redstone-rt --lib --offline                              218 passed; 0 failed; 1 ignored
cargo test -p redstone-shaders --offline                               27+12+8+1 passed; 0 failed
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline     compiles
cargo test -p redstone-native --lib --offline (TEMP=TMP=renderer/target/tmp-test)  88 passed; 0 failed; 22 ignored
java-mod\gradlew.bat -p java-mod build --offline --no-daemon           BUILD SUCCESSFUL (up-to-date; no Java change)
```

New/updated tests: `rtpso::tests::labpbr_emissive_atlas_replicates_alpha_into_rgb_and_never_reads_its_own_alpha`,
`path_trace::tests::labpbr_emissive_atlas_is_a_separate_rgb_replicated_t14_signal`, updated
descriptor/flag pins (15 SRVs, `t14`, UAV base 15, 26 descriptors, flag 4), updated ignored GPU
probe `path_trace_labpbr_sidecars_override_the_block_average_material` (flags
`SPECULAR|EMISSIVE`) and new ignored probe
`path_trace_labpbr_emissive_atlas_drives_primary_emission` (A=0 vs A=100 `_s` uploads, reads
`u10`, requires brightened primary hits; compiled, not executed). No test or assertion removed.

### Residual risk

* Root cause of the `_s` alpha loss is still unknown; this is a workaround that never reads `.a`.
* The sentinel/blend behaviour is unchanged from the `_s` alpha decode (hard 0.9995 threshold
  after filtering).
* An extra 16 MiB texture + upload buffer persist per pipeline, rebuilt only on resource reload.
* The lead must rebuild/deploy and run the A=100 vs A=0 A/B plus `alpha` probe to confirm.

## 9. Round 24 — root cause: sidecar blit ignored the stitcher's UV padding

**Runtime finding (round-24 lead probe):** with the all-block synthetic LabPBR pack
`_s = (120,128,0,100)` and `_n`, `DX12_PT_LABPBR_DEBUG=rgb` + `DX12_PT_EMISSION_DEBUG=1` on
terrain gives wall meanRGB `[52.28, 91.62, 0.52]` — the NEUTRAL `_s` fill `(42,128,0,0)`, not
the synthetic `(120,128,0,0)` — and `alpha` is near zero despite 1322 painted sidecars. The
sampled texel is the unpainted neutral fill for every terrain hit. The round-23 "`_s.a` loss"
was a symptom of this: once the fix below is applied, `.a` is expected to sample 100 as well
(the t14 replicas remain a harmless belt-and-braces path; nothing in the upload/copy path was
ever broken).

### Diagnosis (Minecraft 26.4 client bytecode, jar `minecraft-client-11758013b2-26.4.jar`)

1. **The baked UVs are normalized, atlas-global, and in a *padded* UV basis — not local.**
   `FaceBakery.bakeVertex` computes `u = sprite.getU(uModel)`, `v = sprite.getV(vModel)` and
   packs them with `UVPair.pack`; `SectionBufferBuilder.writeBakedQuad` writes that 8-byte
   long at baked-palette corner `+12` — the exact two little-endian `f32`s
   `packed_vertex::BakedQuad` reads and `hit_attributes` forwards verbatim. So the hit-attribute
   `attributes.uv` values are `[0,1]` atlas-global coordinates already; no local→atlas remap is
   needed and `t11` base-albedo sampling is correct (the base atlas texture really stores the
   sprite at that padded origin).
2. **`TextureAtlasSprite` defines the UV origin as `(getX() + padding, getY() + padding)`.**
   The constructor computes `u0 = (x + padding) / atlasWidth`,
   `u1 = (x + padding + contents.width()) / atlasWidth` (same for `v`), and
   `getU(u) = u0 + (u1 - u0) * u`; `getX()` returns the raw stitch `x`.
3. **`Stitcher` padding is non-zero.** In `SpriteLoader.stitch`, `new Stitcher(width, height,
   mipLevel, maxAnisotropyBit)`; the `Stitcher` constructor sets
   `padding = (1 << mipLevel) << Math.clamp(maxAnisotropyBit - 1, 0, 4)` (with anisotropic
   filtering off `maxAnisotropyBit = 0`, so `padding = 1 << mipLevel`; 16 px for the usual
   `mipLevel = 4`). `Stitcher.Region.walk` passes that padding to the sprite factory, which
   forwards it to the `TextureAtlasSprite` constructor.
4. **The sidecar builder painted at the raw origin.** `LabPbrAtlasLoader.build` used
   `sprite.getX()/getY()` as the blit origin and `contents.width()/height()` as the rect. With
   padding `p`, the painted rect is `[x, x + dw)` while every baked UV addresses
   `[x + p, x + p + dw)`: a shift of `p` texels. For the common 16×16 sprite at `p = 16` the
   sample lands exactly in the next cell's padding, which the sidecar atlas leaves at NEUTRAL
   fill; since all 3976 sprites share the same shift, the whole terrain reads neutral.
   `flags`, `labpbr_s`/`labpbr_n` counts and `_s.emissiveTexels` count copied texels, so none
   of them could expose the misalignment.

### Fix (Java only; no shader, Rust, ABI, descriptor or config change)

* `LabPbrAtlasLoader.uvBasisOrigin(u0, atlasSize)` returns the UV-basis atlas texel origin
  (`round(u0 * atlasSize)`, clamped to `[0, atlasSize - 1]`; 0 for non-positive/NaN `u0`).
* `LabPbrAtlasLoader.build` now derives the blit origin from `sprite.getU0()` / `sprite.getV0()`
  (`uvBasisOrigin(sprite.getU0(), width)`, `uvBasisOrigin(sprite.getV0(), height)`) instead of
  `getX()/getY()`. With zero padding `round((x / W) * W) == x`, so a zero-padding atlas is
  byte-identical to the old placement; the public UV accessors track the engine's own basis
  without reflecting the private `padding` field.
* `BuildResult` adds `paddedOriginSprites` and `maxOriginPadding`; the existing Java summary
  line is appended with `uvOriginPadded=<n> uvOriginPadMax=<n>px`.
  Expected runtime log after rebuild/deploy:
  `... labpbr_s=<n> labpbr_n=<n> decodeFail=0 flags=3 size=4096x4096 _s.emissiveTexels=... _s.alpha255=... uvOriginPadded=<sprites with padding> uvOriginPadMax=<16 for mipLevel 4>px (<ms> ms)`.
  A non-zero `uvOriginPadded`/`uvOriginPadMax` proves the fix engaged; `uvOriginPadMax=0` would
  mean this engine build has no padding and the symptom must be elsewhere.

### Tests run in this slice (CPU + compile; no GPU/client run by this unit)

```
cargo fmt --all                                                        exit 0
cargo test -p redstone-rt --lib --offline                              218 passed; 0 failed; 1 ignored
cargo test -p redstone-shaders --offline                               27+12+8+1 passed; 0 failed
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline     compiles
cargo test -p redstone-native --lib --offline (TEMP=TMP=renderer/target/tmp-test)  88 passed; 0 failed; 22 ignored
java-mod\gradlew.bat -p java-mod build --offline --no-daemon           BUILD SUCCESSFUL (133 tests, 0 failures)
```

New Java tests (`LabPbrAtlasLoaderTest`, 3 tests): `uvBasisOriginIsThePaddedSpriteOriginNotTheRawStitchOrigin`
(padded `u0 = (x + padding)/W` → `x + padding`, zero padding → `getX()`, degenerate inputs),
`bakedUvBasisSamplesTheSidecarPaintedAtThePaddedOrigin` (64² atlas, 16×16 sprite at raw
`(0,0)` with 16 px padding, synthetic `_s=(120,128,0,100)` and `_n=(200,100,50,255)`: every
texel centre sampled through the baked-UV-basis mapping returns the synthetic paint in the
fixed atlas, while the old raw-origin atlas reproduces the neutral-fill failure for the same
UVs), and `loaderBlitsAtTheUvBasisOriginAndReportsPaddingInItsSummary` (source pin). No
existing test or assertion was removed or skipped.

### Expected runtime after rebuild (for the lead's probe)

* `rgb` + `DX12_PT_EMISSION_DEBUG=1`: wall meanRGB should move from the neutral
  `[52.28, 91.62, 0.52]` to the synthetic region — raw `u10 = _s.rgb / 255`, debug view
  `raw * 0.25 -> sRGB`, i.e. ≈ `[96, 99, 0]` for `(120,128,0)` (the same value the earlier
  synthetic expectation used).
* `alpha` + `DX12_PT_EMISSION_DEBUG=1`: wall mean should rise to the t14/`_s.a` value:
  A=100 → `0.392 * 0.25 = 0.098 -> sRGB ≈ 88` hex. `A=0` pack stays black; `metal` remains the
  positive control (G=128 → ≈ 99).
* Default non-debug path: LabPBR roughness/F0/emission now use the painted per-texel values;
  the no-sidecar fallback and vanilla packs are unchanged (flags clear/shader no-op unchanged;
  zero-padding builder placement unchanged).

### Residual risk

* Padding texels in the sidecar atlas stay at neutral fill (not extruded like the base atlas),
  so bilinear taps just outside the content rect could still blend toward neutral at sprite
  rims. **Closed by round 26 (§11): the padding ring is now edge-extruded.** Only the mip-0
  sidecar exists; animated sprites contribute their first frame.
* The fix assumes the GPU atlas texture width/height (`getWidth(0)/getHeight(0)`) equals the
  stitched dimensions used for `u0/v0` (true for the vanilla `minecraft:blocks` atlas).
* Not GPU/in-world verified by this unit: the lead must rebuild/deploy (Java + jar only; no
  native rebuild needed) and re-run the RGB/alpha probes + A/B.

## 10. Round 25 — block-average `LabPbrSidecar` decode aligned with LabPBR 1.3

The legacy block-average decode in `LabPbrSidecar.average()` (Java; consumed by
`BlockMaterialLibrary.load`/`pushToNative` and, when no per-texel sidecar atlas is bound or valid,
by the path-trace shader's `LoadMaterial`) still read the old, non-LabPBR channel contract. It now
matches LabPBR 1.3 and the per-texel `LabPbrAtlas` / shader decode within the scalar fields the
existing flags word can carry. No flag layout, ABI, native material struct, shader, Rust or config
was changed.

| channel | old block-average decode | new LabPBR 1.3 block-average decode |
|---|---|---|
| `_s`.R | `roughness = 1 - mean(R/255)` | per-texel `clamp((1 - R/255)^2, 0.04, 1)`, equal-weight mean, final clamp `[0.04, 0.97]` |
| `_s`.G | continuous `mean(G/255)` metalness | fraction of sampled texels with `G >= 230` (metal); `G < 230` is dielectric |
| `_s`.B | `mean(B/255)` emissive | ignored by the scalar decode (porosity 0..64 / subsurface scattering 65..255; never emissive) |
| `_s`.A | opacity weight (`a < 8` skipped), all-transparent frame returned null | `1..254` = linear emissive `A/255`; `255` = ignored/no emission; equal weight, never an opacity weight; an all-zero-alpha frame is valid neutral data |

* **Packing unchanged.** `packFlags` still writes bits 8..15 roughness, 16..19 metalness and
  20..27 emissive; low sidecar/glass/foliage/optical-class bits are untouched. The average is an
  unweighted mean over the same sampled first-frame grid (vertical animation strips use the first
  `width x width` frame).
* **Neutral fill.** `(42,128,0,0)` now decodes to roughness `(1 - 42/255)^2 = 0.6977` (8-bit code
  **178**), non-metal, zero emission, matching the per-texel neutral fill. A missing/unreadable
  `_s` sidecar still leaves the row at the default roughness 0.70, no metal, no emission.
* **F0 is not carried by the block-average flags.** Only the 4-bit metal fraction is stored.
  `LoadMaterial` keeps its existing dielectric F0 default/heuristic (0.04, raised to 0.055 for the
  specular bit / 0.07 for glass) and blends F0 toward the base albedo by the metal fraction
  (`albedo *= 1 - fraction`). The exact per-texel dielectric F0 (`G/255 * 0.08` for `G < 230`) and
  metal F0 = albedo (plus predefined-metal N/K tables) remain available only through the per-texel
  sidecar atlas; adding an F0 field would be a native/shader/ABI change outside this round.
* **Consumer note.** `BlockMaterialLibrary` now uses `LabPbrSidecar.DEFAULT_ROUGHNESS` for its
  no-sidecar default and its comment documents the LabPBR 1.3 decode; its packing/upload logic is
  unchanged. `pbrSmooth` in the material-table summary compares against code 178, which is exactly
  the neutral-fill code, and `pbrMetal`/`pbrEmissive` now count LabPBR 1.3 metal/emissive rows.

### Tests run (round 25)

```
JAVA_HOME=<temurin25> GRADLE_USER_HOME=<repo>/.gradle TEMP=TMP=<repo>/renderer/target/tmp-test
java-mod\gradlew.bat -p java-mod test --tests 'com.xgdt.dx12.dx12.LabPbrSidecarTest' --offline --no-daemon
  -> BUILD SUCCESSFUL; LabPbrSidecarTest: 13 tests, 0 failures, 0 errors, 0 skipped
java-mod\gradlew.bat -p java-mod build --offline --no-daemon
  -> BUILD SUCCESSFUL (24 suites, 139 tests, 0 failures, 0 errors, 0 skipped)
```

`LabPbrSidecarTest` was rewritten from the old B-emissive/alpha-opacity pins (7 tests) to 13
LabPBR 1.3 tests: known ARGB decode, committed PNG fixture (R=204 → roughness 0.04, 3/4 metal,
A=255 sentinel and B=128 → emission 0), A=0/100/254/255 emissive semantics and alpha not weighting
R/G, B=0/64/128/255 never emitting, G=229/230/255 metal threshold and 0.75 metal fraction,
neutral fill → roughness 0.6977 / code 178 / non-metal / no emission, flag packing/clamping/NaN,
zero-code fallback, invalid-input nulls, all-zero-alpha validity, equal texel weights with
first-frame-only animation strips, and a runtime PNG round trip with A=100 → emissive 100/255.
No test or assertion was removed or skipped; the old "fully transparent frame returns null"
assertion was replaced because alpha is emissive, not transparency, in LabPBR 1.3.

### Residual risk

* No GPU/in-world run by this unit; evidence is CPU/JUnit plus source inspection. The runtime
  effect needs a lead rebuild/deploy and a pack whose `_s` alpha carries emission with the atlas
  fallback active (no bound/valid `_s` atlas).
* Block-average dielectric F0 stays on the shader's old heuristic (not `G/255 * 0.08`), so a
  neutral-sidecar block can still have F0 0.055 (when the specular sidecar bit is set) instead of
  the per-texel 0.0402. Metal F0 blending is proportional to the averaged metal fraction, not a
  per-texel binary switch.
* Metalness is a 4-bit block average (15 levels); roughness an 8-bit average. Emissive is the
  spatial mean of alpha over the block, so a mostly-dark texture with a few bright emissive texels
  gets a proportionally smaller block-average glow than the per-texel atlas.
* Stale prose outside this round's write scope (`docs/PATH-TRACE-STAGE-C-2026-12-14.md`,
  `docs/STATUS.md`, `LabPbrAtlas`'s javadoc note about historical block-average packing) still
  describes the old B-emissive contract.

## 11. Round 26 — sidecar padding edge extrusion

**Problem.** Round 24 moved the sidecar content to the UV-basis origin, but the reserved padding
around every sprite remained neutral fill (`_s = (42,128,0,0)`, `_n = (128,128,255,255)`).
Bilinear taps near a sprite rim could therefore blend content with neutral, producing a
washed-out roughness/F0/normal/emissive fringe even when every content texel was correct.

### Mechanism (Java only; no shader, Rust, ABI, descriptor, config, bench or script change)

* **Padding geometry.** `LabPbrAtlasLoader.uvPadding(uvBasisOrigin, stitchOrigin)` returns
  `abs(uvBasisOrigin - stitchOrigin)` per axis. `uvBasisOrigin(round(u0 * atlasSize))` is the
  stitched content origin `getX() + padding`; Minecraft 26.4's `TextureAtlasSprite` computes
  `u0=(x+padding)/W`, `u1=(x+padding+contents.width())/W` (and the same for V), and `Stitcher`
  allocates `entry.width() + 2*padding` (and height) per sprite. The same P therefore extends
  the content rect `(ox,oy,dw,dh)` on all four sides:
  `[ox-padX, ox+dw+padX) x [oy-padY, oy+dh+padY)`, clipped to the atlas.
* **Deferred extrusion.** While the loader loop decodes/blits content it records an
  `ExtrudeRect(ox, oy, dw, dh, padX, padY)` for every successful `_s` and `_n` blit. Only after
  every sprite has been processed (after the loop's catch) does it call
  `out.extrudeSpecular(...)` for all `_s` rects, then `out.extrudeNormal(...)` for all `_n`
  rects. No ring texel is written before all content exists, so a padding write can never
  overwrite a later sprite's content.
* **Clamped edge sampling.** `LabPbrAtlas` keeps one `BitSet` of painted texels per sidecar
  atlas. Content blits mark their texels painted; each extrusion marks the ring texels it
  writes. For every texel in the padded rect outside the content rect, the source coordinate is
  clamped independently to `[contentLeft, contentRight-1]` and
  `[contentTop, contentBottom-1]`: each side replicates its nearest edge texel, and each corner
  replicates the nearest content corner. A ring texel is written only if it is **not painted**
  and **still equals the neutral fill**; otherwise it is skipped. This preserves neighbouring
  sprite content and earlier extrusion rings (first writer wins in the non-overlapping stitcher
  cells; also safe if a test or future layout overlaps padded rects). Non-neutral pre-existing
  ring texels are also left alone.
* **No fabricated edges / no-op cases.** An extrusion with no blitted content in the rect is a
  no-op and marks nothing (so it cannot bind flags or leak ownership); `padX == 0 && padY == 0`
  leaves both byte arrays unchanged; an animated sidecar strip contributes only its first frame,
  so its extruded rim is derived from that first frame too.
* **Counters and log.** `BuildResult` adds `uvPadExtrudedTexels`; `summary()` appends
  `uvPadExtruded=<n>` after `uvOriginPadMax=<n>px`. Expected runtime line:
  `... _s.emissiveTexels=<n> _s.alpha255=<n> uvOriginPadded=<n> uvOriginPadMax=16px uvPadExtruded=<n> (<ms> ms)`.
  `uvPadExtruded` is the total number of previously neutral/unpainted ring texels filled across
  both atlases (for sprites with both sidecars, roughly twice the summed ring area). A positive
  value proves extrusion ran; `0` with `labpbr_s/labpbr_n > 0` would mean the padding delta was
  zero or no blit succeeded.

### Tests run in this slice (CPU + compile; no GPU/client run by this unit)

```
JAVA_HOME=<temurin25 jre> GRADLE_USER_HOME=<repo>/.gradle TEMP=TMP=<repo>/renderer/target/tmp-test
java-mod\gradlew.bat -p java-mod test --tests 'com.xgdt.dx12.dx12.LabPbrAtlasTest'
  --tests 'com.xgdt.dx12.dx12.LabPbrAtlasLoaderTest' --offline --no-daemon
  -> BUILD SUCCESSFUL (LabPbrAtlasTest 13 + LabPbrAtlasLoaderTest 5; 18 tests, 0 failed)
java-mod\gradlew.bat -p java-mod build --offline --no-daemon
  -> BUILD SUCCESSFUL (first complete round-26 run: 24 suites, 148 tests, 0 failures,
     0 errors, 0 skipped; our two LabPbr classes contribute 18 tests)
```

The shared working tree was concurrently edited by another unit (`PathTraceEntityCaptureTest`
gained 4 unrelated tests after the first complete run); a later full build in that tree reported
24 suites, **152 tests, 0 failures, 0 errors, 0 skipped**, with `LabPbrAtlasTest=13` and
`LabPbrAtlasLoaderTest=5`.

Seven new `LabPbrAtlasTest` tests: `specularEdgeExtrusionReplicatesRimTexelsAndLeavesContentAndNeutralFillIntact`
(unique 4x4 source; all 48 ring texels equal clamped edge/corner; content unchanged; outside
stays neutral; `_n` unbound), `normalEdgeExtrusionUsesPerAxisPaddingAndLeavesSpecularUnbound`,
`zeroPaddingExtrusionIsANoOpForBothSidecars` (byte-identical arrays, zero count),
`extrusionPreservesNeighbourContentAndEarlierExtrudedRings` (two sprites with overlapping padded
rects and exact 60/36 writer counts; both content rects unchanged; earlier ring preserved),
`extrusionOnlyWritesRingTexelsThatAreStillNeutralAndUnpainted` (pre-existing raw non-neutral
ring pixel untouched, count 31/32), `animatedStripExtrusionUsesOnlyTheFirstFrameEdge`, and
`extrusionWithoutABlittedContentRectIsANoOpAndDoesNotLeakOwnership`.
Two new `LabPbrAtlasLoaderTest` tests: `uvPaddingIsTheUvBasisOriginMinusRawStitchOriginForEachSpriteAndMip`
(P=16/8/4/2/1 and a second sprite origin) and
`loaderDefersClampedEdgeExtrusionUntilAfterAllContentBlitsAndReportsItsCount` (source pin:
records both kinds, calls both extrusions only after both content blits and before
`BuildResult`, prints `uvPadExtruded`). The previous 139 tests remain unchanged and green; no
test or assertion was removed or skipped.

### Residual risk

* No GPU/in-world run by this unit: the effect still needs the lead to rebuild/deploy the jar
  and re-run the rim/rim-emission probes. Extrusion covers exactly P texels around content; any
  extra allocation-alignment gap in a stitcher cell beyond `dw + 2*padX` remains neutral, which
  is outside the bilinear footprint of the sprite's own UV range.
* Pad extension is clipped at atlas borders and never wraps: any part of the symmetric ring that
  falls outside `[0,W) x [0,H)` is simply not written, because the atlas has no texels there.
* `specularBytes()` / `normalBytes()` expose the raw arrays for upload; mutating content bytes
  directly after a blit bypasses the painted `BitSet`. Normal API users (blit then extrude) are
  covered; direct raw-byte edits are outside that contract.
* The two `BitSet` maps cost about 4 MB total at 4096x4096, and the one-time build performs an
  extra ring pass over both atlases (up to ~2x the painted content texel count for 16 px
  padding). This is a resource-reload cost only, not per frame; runtime `buildNanos` should be
  watched in the summary line.

## 12. Round note — reproducible synthetic LabPBR test packs (rounds 15–25)

Rounds 15–25 generated their synthetic LabPBR sidecar packs ad hoc; those zips were never
committed. `scripts/labpbr_test_pack.py` now reproduces them from the vanilla 26.4 client jar.
Full usage, safety rules, mode tables and the test inventory are in
`docs/LABPBR-TEST-PACK-TOOL.md`. This note records the tool and its CPU-level evidence only: no
Java, Rust, shader, ABI, descriptor, config, bench or instance file was changed, no live instance
was installed into, and no client was launched/stopped/deployed or GPU-tested by this unit.

### Mechanism (CPU-only standalone Python tool)

* `build --mode {mild,metallic,emissive,realistic} [--jar PATH] [--gradle-user-home DIR] [--output-dir DIR]`
  reads every top-level `assets/minecraft/textures/block/<name>.png` from the Fabric client jar
  (default discovery: newest `*.jar` under `$GRADLE_USER_HOME`, else `~/.gradle`, then
  `caches/fabric-loom/minecraftMaven/net/minecraft/minecraft-client-deobf/26.4/`; `--jar`
  overrides). The 26.4 jar has 1322 such PNGs. Base bytes are copied verbatim; every base gets
  same-sized `_s`/`_n` RGBA PNGs with the LabPBR channel meaning from round 25 (R smoothness,
  G dielectric-F0/metal code, B porosity, A emission; `_n` B/AO and A/height both 255).
* `pack.mcmeta` carries `pack_format:104` and `min_format`/`max_format:[104,0]`, the 26.4 metadata
  round 15 found necessary; entries are ordered and timestamp-fixed so rebuilds are
  byte-identical. Default output is `temp/test-packs/LabPBRTest.zip` (local scratch).
* Presets (all values uniform per texture except `realistic` smoothness):

  | mode | base textures | `_s` RGBA | `_n` R/G sine amplitude | rounds |
  |---|---|---|---|---|
  | `mild` | all 1322 | `(120,128,0,0)` | ±24 around 128 | A=0 non-emissive control (rounds 22–25 style) |
  | `metallic` | all 1322 | `(230,245,0,0)` | ±72 around 128 | round-15 smooth-metal + strong-bump style |
  | `emissive` | all 1322 | `(120,128,0,100)` | ±24 around 128 | round-22/25 A=100 emissive style |
  | `realistic` | selected 117 of 1322 | `(R_category,128,0,0)`, non-metal, non-emissive | ±12 around 128 | new look-dev subset; still synthetic |

  `_n` is a tileable sine normal with neutral origin `(128,128,255,255)`, no baked AO, no height
  and alpha 255. `_s` alpha is 0 in `mild`/`metallic`/`realistic` and 100 in `emissive`.
  `realistic` selects only grass-like (9, R=64), leaves (16, R=50), planks (13, R=150),
  log/wood/stem (54, R=100), water (2, R=240), stone-like (13, R=90) and dirt-like (10, R=80)
  names from the 26.4 jar (117 selected, 1205 skipped). Those roughness codes are hand-picked
  guesses, metal and emission are deliberately absent, and the preset must not be described as
  measured material data or a production PBR pack.
* `install (--instance-dir DIR | --minecraft-dir DIR) [--zip PATH] [--force]` validates the zip
  metadata first, creates `options.txt.pre-labpbr-test` once from the original bytes, copies the
  zip to `<game dir>/resourcepacks/LabPBRTest.zip`, and rewrites only the `options.txt`
  `resourcePacks:` line to include `"vanilla"` and `"file/LabPBRTest.zip"` (existing other packs
  are preserved and the entry is appended last; the normal `["vanilla"]` or `[]` input yields
  exactly `["vanilla","file/LabPBRTest.zip"]`). A pre-existing differing backup with our entry
  absent is refused (exit 2) unless `--force`, which replaces the backup with the current
  options. Reinstalling when the entry is listed is a no-op that never rewrites the backup.
* `uninstall` restores the backup if it exists, otherwise removes only the `file/LabPBRTest.zip`
  entry, then deletes the installed zip and backup. `status` is read-only and prints the current
  `resourcePacks` list plus backup and installed-zip presence. `--instance-dir` resolves
  `minecraft/options.txt`, `.minecraft/options.txt`, or `options.txt` under the instance;
  `--minecraft-dir` names the game directory directly. Only those three files are touched; no save
  directory is read or written. The tool never launches, stops or reloads the client.

### Tests and evidence run by this unit (CPU only)

```
python -m unittest discover -s scripts/tests -p "test_labpbr_test_pack.py" -v
  -> Ran 17 tests in 0.293s; OK (exit 0)
```

The 17 unittest cases cover metadata (104 / [104,0]), exact pack layout, verbatim base bytes,
deterministic rebuild, per-mode `_s` alpha/values (`0/0/100`), `_n` alpha/B=255 and sine amplitude,
the realistic subset and slight bump, jar discovery/`--jar` override/`GRADLE_USER_HOME`, both
target-directory layouts, `options.txt` edge cases (CRLF/BOM/missing/malformed/non-ASCII),
install→status→uninstall byte-exact roundtrip, empty and extra `resourcePacks` entries, backup
refusal/`--force`/preservation, uninstall without backup, and rejection of missing or wrong-format
zips before any options/backup write. No existing test or assertion was removed or skipped.

Real-jar builds (all to a scratch directory outside the repo, default jar discovery):

| mode | included / 1322 | sidecar images | zip entries | zip bytes |
|---|---|---|---|---|
| `mild` | 1322 | 2644 | 3967 | 1,368,870 |
| `metallic` | 1322 | 2644 | 3967 | 1,376,676 |
| `emissive` | 1322 | 2644 | 3967 | 1,374,147 |
| `realistic` | 117 | 234 | 352 | 115,760 |

All four zips passed `ZipFile.testzip()`, carried `pack_format=104` and
`min_format`/`max_format=[104,0]`, and the all-block modes contained 1322 base + 1322 `_s` + 1322
`_n` PNGs. A real `emissive` zip was installed, inspected with `status`, and uninstalled in a
disposable temp instance via the CLI: install exit 0 (backup created), status exit 0 with
`resourcePacks: ["vanilla","file/LabPBRTest.zip"]` and backup present, uninstall exit 0 with the
original `options.txt` SHA-256 restored and both backup and installed zip removed.

### Residual risk

* No live-instance verification by this unit: the lead must rebuild/reload or restart the client
  to exercise these packs; a running client can overwrite `options.txt` when it saves/exits.
  `realistic` has not been run in-world at all and is still a synthetic name-and-constant subset.
* Zip bytes/sizes depend on the Pillow/zlib build; the material RGBA values are pinned by tests,
  and rebuilds within one environment are byte-identical. `temp/test-packs/` is not gitignored.
* The backup guard deliberately refuses an existing differing backup when our entry is absent;
  the operator must resolve it with `--force` (after confirming the backup is not wanted) or
  `uninstall`. A client that rewrites `options.txt` while installed can leave a state where the
  entry is absent but the original backup remains, which triggers that refusal by design.
