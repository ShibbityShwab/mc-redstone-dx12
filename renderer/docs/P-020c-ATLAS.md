# P-020c — Minecraft block-atlas sampling in the opt-in path tracer

Scope: the `rt_path_trace=1` prototype only. Shipped defaults, config, the raster chain and the
RR/NRC contracts are unchanged. The slice binds the real stitched block atlas, samples it per
hit from the interpolated per-face UVs landed by P-020b, filters it manually through the full
mip chain (manual bilinear + trilinear with per-tap sRGB decode), and keeps the block-average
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
   No sampler is bound to `t11` (root parameter 1 is an SRV table and there is no sampler root
   parameter), so the shader filters with `GetDimensions(0, width, height, mips)` + `Load`.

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
  so the shader uses the interpolated UV **as-is with no V flip**. `AtlasClampUv` clamps the
  UV to `[0,1]` (no wrap; any NaN component selects `(0,0)`, `+/-Inf` clamps to the edge).
  `AtlasMipDimensions` uses `max(1, floor(size / 2^mip))` per level.
* **Filtering (P-020c quality follow-up):** no sampler is bound, so every tap is an explicit
  `BlockAtlas.Load(int3(texel, mip))`:
  1. `AtlasSampleFiltered(uv, lod, width, height, mipCount)` sanitizes the LOD (NaN/negative
     -> 0, `+Inf` -> `mipCount - 1`), selects `mip0 = floor(lod)` and
     `mip1 = min(mip0 + 1, mipCount - 1)`, and blends them with `blend = lod - mip0` (zero-blend
     and single-mip cases early-out to one level).
  2. `AtlasBilinear` at each level computes `texelPos = uv * mipSize - 0.5` (texel centres at
     `(i + 0.5) / mipSize`), floors it, and takes the four taps `(x0,y0)`, `(x0+1,y0)`,
     `(x0,y0+1)`, `(x0+1,y0+1)`. Each tap index is independently clamped to that mip's extent
     (standard clamp addressing, never wrap), so edge texels are replicated rather than
     wrapped or darkened.
  3. `AtlasLoadLinear` clamps the tap RGB, applies the exact sRGB EOTF **per tap** when the
     SRV is UNORM (`b1.w == 0`; skipped for an sRGB view format where the hardware
     linearizes on read), and keeps alpha linear. The four decoded RGB taps and raw alpha
     taps are then bilinearly blended; the two mip samples are blended linearly. Decoding
     before blending gives correct linear light (black/white 50/50 = 0.5, not EOTF(0.5) =
     0.214).
* **Mip selection:** the shader implements the D3D Tex2D LOD formula
  `rho = max(length(duvDx * size), length(duvDy * size))`, `lod = log2(max(rho, 1))`,
  clamped to `[0, mipCount - 1]`, through `AtlasMipLodFromDerivatives` /
  `AtlasMipLodFromFootprint`. **DXR `lib_6_3` rejects hardware `ddx`/`ddy` in every
  ray-tracing shader stage** (verified with DXC: raygen, closest-hit, any-hit and miss all
  fail validation with "Opcode DerivCoarseX/Y not valid"), so the screen-space derivatives
  are estimated explicitly:
  * **Primary hits:** `AtlasPrimaryFootprint` takes the camera ray differentials across one
    pixel (`CameraRight * 2*tanHalfX/width`, `-CameraUp * 2*tanHalfY/height`) and projects
    them onto the surface tangent plane (`dP = t * (dD - D * (N.dD)/(N.D))`, denominator
    clamped 0.05 away from zero for grazing rays). The longer screen axis is the world-space
    footprint.
  * **Secondary hits:** raygen carries a scalar world footprint: the primary hit's
    `AtlasPrimaryFootprint`, then each bounce adds `hitDistance * cameraPixelAngle`
    (ray-cone growth). Specular water reflection/transmission rays use the same growth from
    the water-surface footprint.
  * **AnyHit cutout:** raygen passes its current vertex footprint in
    `PathPayload.atlas_footprint`; primary rays carry `-1` and use only
    `RayTCurrent() * cameraPixelAngle`. AnyHit adds `RayTCurrent() * pixelAngle` to the
    supplied origin footprint.
  * `AtlasMipLodFromFootprint` converts the world footprint to an estimated UV derivative
    using Minecraft's density of 16 mip-0 texels per world-unit block
    (`RT_PATH_ATLAS_TEXELS_PER_BLOCK`, mirrored as `ATLAS_TEXELS_PER_BLOCK` in Rust) and
    then applies the D3D formula. This is isotropic trilinear filtering (no anisotropic
    probe), and it assumes standard 16-texel block sprites.
  * Degenerate inputs are guarded end to end: zero or NaN derivatives/footprints select mip
    0, `+Inf` selects the last mip, NaN UV selects `(0,0)` and only finite clamped UVs reach
    the texel math.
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
  secondary shading also uses the same filtered atlas sample (with its ray-cone footprint)
  and only falls back to the block average when the attributes/atlas are absent.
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

## 5. Alpha / cutout (P-020d, using the same filtered sample)

`CutoutAnyHit` (the `CutoutHitGroup` AnyHit shader selected by cutout instance descriptors)
calls `CutoutAlphaPasses`, which now takes the **same filtered trilinear alpha** as the
base-colour path: `AtlasSampleFiltered(attributes.uv, lod, width, height, mips).a` with the
cutoff `RT_PATH_CUTOUT_ALPHA_CUTOFF = 0.5` (`alpha >= 0.5` is opaque, matching the inclusive
CUTOUT breakpoint). Alpha is never sRGB-decoded; it is filtered linearly. SOLID instances
keep the opaque BLAS flag and the closest-hit-only hit group and are never alpha-tested, so
their packed-alpha-zero texels are unaffected. A missing atlas (flag 0 or zero dimensions) or
missing hit-attribute sidecar returns `true` and keeps the previous opaque fallback.

The AnyHit shader cannot use `ddx`/`ddy` (see §2), so its LOD comes from the ray-cone
footprint described above: the ray-gen vertex footprint in `PathPayload.atlas_footprint`
(secondary/shadow rays) or the primary ray-cone term (`RayTCurrent() * pixelAngle`), plus
the same per-ray growth. This is an estimate, not a per-pixel UV derivative, for cutout
silhouettes; the closest-hit base-colour path uses the normal-aware primary differential.

## 6. Tests and commands

CPU/source-contract additions:

* `rtpso::tests::path_trace_hit_attribute_descriptors_and_root_constants_are_pinned` — pins
  `12` SRVs, `t11` atlas, UAV base `12`, `16` descriptors and the 4-DWORD `b1`.
* `path_trace::tests::hit_attribute_srv_and_shading_contract_is_pinned` — pins the filtering
  shader tokens (`AtlasClampUv`, `AtlasMipLodFromDerivatives`, `AtlasMipLodFromFootprint`,
  `AtlasCameraPixelAngle`, `AtlasTangentFootprint`, `AtlasPrimaryFootprint`,
  `AtlasLoadLinear`, `AtlasBilinear`, `AtlasSampleFiltered`, `AtlasSrgbToLinear`,
  `GetDimensions(0, ...)`, per-tap decode, linear blend, tint/fallback wiring, payload
  footprint propagation), plus dispatch tokens (`copy_from`, `write_null_srv`,
  `PATH_TRACE_ATLAS_SRV`, atlas flags).
* `path_trace::tests::block_atlas_uv_mapping_is_top_left_without_v_flip` — corner/centre texel
  mapping, clamping, empty/non-finite rejection, and that +v moves down a row (no flip).
* `path_trace::tests::block_atlas_bilinear_taps_use_texel_centres_edge_clamp_and_no_v_flip` —
  texel-centre and shared-edge bilinear weights/taps, clamp-addressing at all four borders,
  no-wrap clamping of out-of-range UVs, NaN UV, zero dimensions, mip-size shifts and 1x1 tail.
* `path_trace::tests::block_atlas_mip_lod_matches_d3d_tex2d_formula_and_handles_degenerate_inputs`
  — 1/2/3/4/32-texel footprints, anisotropic axis max, last-mip clamp, zero/NaN/+Inf
  derivatives, sub-texel clamp, empty dimensions, and the world-footprint (16 texels/block)
  form.
* `path_trace::tests::block_atlas_trilinear_weights_blend_adjacent_mips_with_degenerate_guards`
  — fractional mip pairs and blend weights, last-mip saturation, +Inf, negative/NaN LOD
  sanitization, single-mip atlas and empty mip count.
* `path_trace::tests::block_atlas_srgb_decode_happens_per_tap_before_the_linear_blend` —
  black/white 50/50 taps blend to 0.5 linear vs 0.214 if decoded after blending; alpha stays
  linear and 0.5 passes the inclusive cutoff.
* `path_trace::tests::block_atlas_footprint_math_matches_the_shader_ray_differentials` —
  head-on primary footprint == `t * pixelAngle`, grazing tangent-plane growth, denominator
  clamp, AnyHit primary/secondary footprint hint arithmetic, and source pins for the
  derivative formulas.
* `path_trace::tests::block_atlas_srgb_decode_tint_and_format_flags_match_shader` — EOTF
  endpoints/0.5 value, UNORM manual decode vs hardware-linear skip, tint, sRGB format flags.
* `path_trace::tests::cutout_alpha_cutoff_is_half_with_an_inclusive_boundary` and
  `cutout_hit_group_and_anyhit_alpha_contract_is_pinned` — 0.5 cutoff boundary, AnyHit hit
  group and filtered-alpha tokens, seven TraceRay sites without FORCE_OPAQUE.
* `path_trace::tests::path_trace_atlas_bridge_tokens_are_pinned` — pins every Java/JNI/native
  link (`getAtlasOrThrow(AtlasIds.BLOCKS)`, `instanceof Dx12GpuTextureView`, the new native
  call, `copy_source()`, `PathTraceAtlasSrv::new`, the log lines, the w4 export symbol).
* `path_trace_gpu.rs` uses a 2x2 **single-mip** atlas for the cutout card; its CPU oracle now
  computes the same manual bilinear mip-0 alpha (`atlas_bilinear_taps`) and applies the 0.5
  cutoff to the filtered value. The probe is still `#[ignore]`d and has not been run on a
  GPU here. The main 64x64 probe still passes `None` for the atlas and exercises the
  block-average fallback.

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
  all CPU tests pass; runtime atlas format/size logging and the visual filtered effect remain
  to be confirmed under a leased GPU.
* Filtering is isotropic trilinear over manually fetched mips; there is no anisotropic
  filtering, no hardware sampler, and the mip LOD uses explicit screen-footprint estimates
  because DXR forbids `ddx`/`ddy`. The primary path uses normal-aware camera ray
  differentials; secondary hits and AnyHit use the ray-cone approximation (origin footprint
  + `t * pixelAngle`) with the 16-texels-per-block density assumption. For arbitrary UV
  scales (models or sprites not mapped at 16 texels per block), or grazing/bent-normal
  geometry, the chosen mip can be slightly too sharp or too blurry. AnyHit cutout LOD is
  likewise approximate. A dedicated GPU comparison and a ray-differential propagation
  upgrade would tune these.
* The per-texel LabPBR `_s`/`_n` sidecar maps are covered by
  [`P-020c-LABPBR.md`](P-020c-LABPBR.md) (`t12`/`t13`, `b2` flags); that slice is CPU-verified
  only and not yet GPU/in-world verified. Its residual limits (predefined metals approximated,
  porosity/SSS/AO/height decoded but not shaded, bounded box-projected tangent frame) are listed
  there. Alpha cutout is a binary AnyHit test, not translucent blending.
* The atlas view must stay alive until the path-trace dispatch that uses it is recorded. The
  Java adapter resolves it in the same frame and holds the view through the atlas manager; if
  a reload closes the view between the setter and dispatch, the handle resolves to `None` and
  that frame falls back safely.
* UVs outside `[0,1]` are clamped, not wrapped (Minecraft sprites are inside the stitched
  atlas); NaN UV components select `(0,0)` in `AtlasClampUv`. Non-finite UVs are rejected by
  the CPU nearest mirror; the filtered shader clamps/sanitizes, and `SampleAtlasAlbedo` still
  needs `attributes.valid` and a bound atlas. Zero-dimension atlases keep the exact fallback.
* The atlas is sampled in section/world UV space as authored; rotation/mirroring semantics of
  unusual block models beyond the baked-quad UVs are whatever Minecraft wrote into the
  packed stream.
