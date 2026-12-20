# P-020c — Minecraft block-atlas sampling in the opt-in path tracer

Scope: the `rt_path_trace=1` prototype only. Shipped defaults, config, the raster chain and the
RR/NRC contracts are unchanged. The slice binds the real stitched block atlas, samples it per
texel from the interpolated per-face UVs landed by P-020b, and keeps the block-average
material lookup as the explicit fallback when attributes or the atlas are unavailable.

## 1. Descriptor bridge (Java -> JNI -> native -> RT descriptor set)

1. **Java (`Dx12RtShadowDriver.tryPathTrace`)** calls `ensurePathTraceAtlasView(minecraft)`
   every path-trace frame. It resolves
   `minecraft.getAtlasManager().getAtlasOrThrow(AtlasIds.BLOCKS).getTexture().textureView()`,
   requires the result to be a live `Dx12GpuTextureView`, and returns
   `Dx12GpuTextureView.handle()`. That value is the native `Object::TextureView` registry handle
   created by `dx12CreateTextureView` — **not** a raw `D3D12_CPU_DESCRIPTOR_HANDLE` and not a
   GPU descriptor handle. `0` is passed while the atlas is loading, after a reload closed the
   view, when the view is not a D12 view, or on any lookup failure.
2. **JNI (`Dx12Native.dx12RtPathTraceSetAtlasSrv(long)` -> export `dx12RtPathTraceSetAtlasSrv` in
   `exports/w4.rs`)** stores the handle on the session (`path_trace_atlas_view`) and returns
   nothing. Invalid/non-SRV handles are not thrown; they are resolved at dispatch time.
3. **Native (`state.rs::rt_dispatch_path_trace`)** resolves the stored handle with
   `resolve_path_trace_atlas`: the registry entry must be `Object::TextureView` with
   `ViewKind::Srv` and a `copy_source()` (`CpuReadableDescriptor` from the session view heap's
   CPU mirror). The backing texture supplies the dimensions for the evidence line, and
   `view.format()` supplies the DXGI format. Any mismatch/closed/stale handle resolves to
   `None`; a non-zero unresolved handle logs one warning and keeps the fallback.
4. **RT (`path_trace::dispatch`)** receives `Option<PathTraceAtlasSrv>`, where
   `PathTraceAtlasSrv { descriptor: CpuReadableDescriptor, hardware_linear: bool }`. With an
   atlas it calls `DescriptorWriter::copy_from` into the pipeline's own descriptor set at slot
   `PATH_TRACE_ATLAS_SRV = 11` (`t11`); without one it writes a NULL SRV there. The copy source
   is the legal CPU-readable mirror, never the shader-visible heap (debug-layer ERROR 654).
   The atlas texture itself stays owned by Minecraft; no pixel copy is made, so subsequent
   in-place atlas animation uploads are visible immediately.
5. **Shader (`rt_path_trace.hlsl`)** reads `Texture2D<float4> BlockAtlas : register(t11)` only
   when the root-constant flag says an atlas is bound. The view's handle resolution happens
   every frame, so an atlas reload that replaces the view is picked up on the next frame.

Because the Java adapter passes `0` whenever the view is unavailable and the native resolver
drops handles that no longer resolve, a stale handle can never latch onto an old descriptor.

## 2. Format, sRGB and UV convention

* **Format:** RenderPearl's `GpuFormat` has no sRGB variants (`RGBA8_UNORM` sits next to the
  signed/integer/float formats only). The stitched block atlas is therefore
  `DXGI_FORMAT_R8G8B8A8_UNORM` (28) and its PNG texels remain sRGB-encoded. The shader applies
  the exact piecewise sRGB EOTF (`AtlasSrgbToLinear`, threshold 0.04045, /12.92 below,
  ((c+0.055)/1.055)^2.4 above) before using the sample as linear diffuse albedo.
* `PathTraceAtlasSrv::new` computes `hardware_linear` with `format_is_srgb` for
  `R8G8B8A8_UNORM_SRGB`, `B8G8R8A8_UNORM_SRGB` and the BC1/2/3/7 sRGB formats. It is `false`
  for the current UNORM atlas; if a future view is sRGB, the shader skips the manual decode.
  The flag travels in root-constant `b1.w`.
* **UV:** Minecraft baked-quad UVs are normalised to the stitched atlas with a **top-left
  origin and +v down the sprite**. D3D12 texture row 0 (and `Texture2D.Load`) is the top row,
  so the shader uses the interpolated UV **as-is with no V flip**. `AtlasTexelCoord` clamps
  the UV to `[0,1]`, multiplies by the atlas dimensions from
  `BlockAtlas.GetDimensions`, floors, and clamps to `width-1`/`height-1`; `Load(int3(texel, 0))`
  is a nearest lookup on **mip 0** only. There is no bilinear filtering, mip selection or
  animated-sprite frame selection in this slice.
* **Tint:** sampled linear RGB is multiplied by the per-face `HitAttributeRecord.rgb` tint and
  saturated. That product is the diffuse albedo.

## 3. Pipeline layout changes

| Constant | Before (P-020b) | After (P-020c) |
|---|---|---|
| `PATH_TRACE_SRV_COUNT` | 11 (`t0..t10`) | **12** (`t0..t11`) |
| `PATH_TRACE_ATLAS_SRV` | — | **11** (`t11`) |
| `PATH_TRACE_UAV_BASE` | 11 | **12** (`u0..u3` at slots 12..15) |
| `PATH_TRACE_DESCRIPTORS` | 15 | **16** per set (3 sets = 48 slots) |
| `PATH_TRACE_ATTRIBUTE_COUNT_DWORDS` | 2 (`uint2`) | **4** (`uint4`) |

Root parameter order is unchanged: `0` CBV `b0`; `1` SRV table `t0..t11`; `2` UAV table
`u0..u3`; `3` root constants `b1` (now 4 DWORDs, see below).

`b1` (`PathTraceHitAttributeCounts`) is now `uint4 HitAttributeInstanceCounts`:

| Component | Meaning |
|---|---|
| `.x` | main-TLAS hit-attribute instance count (0 = absent family, fallback) |
| `.y` | water-TLAS hit-attribute instance count (0 = absent family, fallback) |
| `.z` | 1 when a block-atlas SRV is bound at `t11`, 0 when it is a NULL SRV |
| `.w` | 1 when the SRV format linearizes sRGB on read, 0 when the shader must apply the EOTF |

`path_trace::dispatch` always writes a descriptor at slot 11 (copy or NULL SRV) and always
sets all four root constants, so neither the table nor `b1` carries a stale binding from a
previous frame.

## 4. Shading effect and preserved contracts

* Primary opaque path: `LoadMaterial` still derives roughness, F0, emission and metal handling
  from the block-average LabPBR lookup; `ResolveAtlasAlbedo(primaryAttributes, albedo)` then
  replaces the diffuse albedo with the atlas sample × tint when attributes are valid and the
  atlas is bound. `primaryDiffuseAlbedo = albedo` is assigned afterwards, so the first-bounce
  RR guide packs the sampled, tinted albedo and the four signals stay albedo-free.
* Reflection, transmission and later diffuse/specular bounce hits inside the water/glass path
  and the indirect loop call the same `ResolveAtlasAlbedo` on their hit attributes, so
  secondary shading also uses the atlas and only falls back to the block average when the
  attributes/atlas are absent.
* Water/glass **primary** shading is still the dielectric Fresnel split (`primaryDiffuseAlbedo
  = 1-F`, `primarySpecularF0 = F`) and does not use the atlas as a diffuse albedo; its
  reflection/transmission continuations do.
* Brightness/light-map attenuation, geometric normals, physical sky, the RR 1.2.1 albedo-free
  signals + guide payload, and the opt-in NRC bridge are untouched in meaning. Emission is
  still the block-average × LabPBR emissive code and is intentionally not in the RR signals.
* **Fallback identity:** atlas absent (handle 0/unresolved) sets `.z = 0`; for every hit site
  the shader executes the same `else if (attributes.valid) albedo = saturate(albedo *
  saturate(attributes.rgb));` as P-020b. With attributes absent the block-average/default
  material is used without tint. This is the exact previous behavior.

## 5. Alpha / cutout limitation

Atlas alpha is **not** honored in this slice. `HitAttributeRecord` has no CUTOUT/SOLID layer
or alpha-test classification, and the TLAS does not separate cutout geometry from opaque
geometry; applying an alpha cutoff to every primary hit would break opaque faces whose pack
texels carry alpha 0. Transparent texels therefore shade with their RGB like solid texels
(leaves/panes show square silhouettes in the path tracer). This is P-020d work (AnyHit/SBT
split or a layer sidecar). The sampler ignores `atlasTexel.a` entirely.

## 6. Tests and commands

CPU/source-contract additions:

* `rtpso::tests::path_trace_hit_attribute_descriptors_and_root_constants_are_pinned` — pins
  `12` SRVs, `t11` atlas, UAV base `12`, `16` descriptors and the 4-DWORD `b1`.
* `path_trace::tests::hit_attribute_srv_and_shading_contract_is_pinned` — pins the new shader
  tokens (`uint4`, `BlockAtlas`, `AtlasSrgbToLinear`, `AtlasTexelCoord`, `SampleAtlasAlbedo`,
  `ResolveAtlasAlbedo`, `GetDimensions`, mip-0 `Load`, tint/fallback wiring), plus dispatch
  tokens (`copy_from`, `write_null_srv`, `PATH_TRACE_ATLAS_SRV`, atlas flags).
* `path_trace::tests::block_atlas_uv_mapping_is_top_left_without_v_flip` — corner/centre texel
  mapping, clamping, empty/non-finite rejection, and that +v moves down a row (no flip).
* `path_trace::tests::block_atlas_srgb_decode_tint_and_format_flags_match_shader` — EOTF
  endpoints/0.5 value, UNORM manual decode vs hardware-linear skip, tint, sRGB format flags.
* `path_trace::tests::path_trace_atlas_bridge_tokens_are_pinned` — pins every Java/JNI/native
  link (`getAtlasOrThrow(AtlasIds.BLOCKS)`, `instanceof Dx12GpuTextureView`, the new native
  call, `copy_source()`, `PathTraceAtlasSrv::new`, the log lines, the w4 export symbol).
* `path_trace_gpu.rs` passes `None` for the atlas (the existing `#[ignore]` probe therefore
  keeps exercising the block-average fallback; it has not been run on a GPU here).

ABI snapshot/manifest/doc: 201 Java natives (**197 frozen + 4 v2 additions**), 199 frozen
`Java_*` exports, the new symbol is an addition, manifest method status `implemented`.
`python renderer/tools/abi/gen_abi.py --check` reports
`java=201 exports=199 manifest=203 orphans=2 implemented=144 stubs=59 unaccounted=0 signatures=201 ... additions=4 ... mode=v2 doc=fresh`.

## 7. Runtime evidence to expect (not yet observed in-world)

* Java `System.err` (reaches `latest.log`), once per new atlas handle:
  `[rt-shadow] path-trace block atlas SRV bound: <W>x<H> mips=<N> format=RGBA8_UNORM handle=0x<hex>`
* One-shot fallback warning if the atlas is not ready/types differ:
  `[rt-shadow] path-trace block atlas unavailable (block-average fallback kept): ...`
* Native diag/evidence file sink (`dll-diag.log`), once per new handle:
  `[dx12-native] path-trace atlas SRV bound: handle=0x<hex> size=<W>x<H> format=28 hardware_linear=false (copied from the view-heap CPU mirror into path-trace t11)`
* One-shot native warning for a non-zero handle that does not resolve:
  `[dx12-native] dx12RtDispatchPathTrace: atlas view handle 0x<hex> did not resolve to a texture SRV; keeping the block-average material fallback`

## 8. Residual limitations

* No GPU/validation/DRED or in-world image A/B run was performed in this slice (live client not
  launched or deployed, config untouched). HLSL was compiled with DXC (`lib_6_3`, exit 0) and
  all CPU tests pass; runtime atlas format/size logging and the visual per-texel effect remain
  to be confirmed under a leased GPU.
* Mip 0 nearest sampling only: no mip chain, no bilinear/minification filtering and no
  anisotropic filtering, so distant blocks shimmer and far detail aliases. A future slice can
  add manual bilinear or a static sampler + mip selection.
* No alpha cutoff / CUTOUT transparency (§5), no LabPBR `_n`/`_s` maps, no per-pixel
  roughness/metal/emission/normal yet.
* The atlas view must stay alive until the path-trace dispatch that uses it is recorded. The
  Java adapter resolves it in the same frame and holds the view through the atlas manager; if
  a reload closes the view between the setter and dispatch, the handle resolves to `None` and
  that frame falls back safely.
* UVs outside `[0,1]` are clamped, not wrapped (Minecraft sprites are inside the stitched
  atlas). Non-finite UVs are rejected by the CPU mirror; the shader clamps/saturates, and
  `SampleAtlasAlbedo` still needs `attributes.valid` and a bound atlas.
* The atlas is sampled in section/world UV space as authored; rotation/mirroring semantics of
  unusual block models beyond the baked-quad UVs are whatever Minecraft wrote into the
  packed stream.
