# Garden splotch diagnosis — raster cutout path (2026-12-21, investigation only)

Scope: 26.4 terrain `ALPHA_CUTOUT` pipeline, Java D3D12 raster pipeline creation/translation,
and the 26.4 block-atlas mip path. No client was launched, stopped, deployed or GPU-tested and
no instance file was touched. Branch `redstone-render` @ `4731144`.

## Result

**The terrain cutout alpha test is present and correct in the generated HLSL. There is no
evidence that `discard` is dropped or that the cutout pass is compiled as solid.** The static
garden splotches are alpha-eroded leaf/wheat texels letting the white quartz structure behind
them show through; the visible white is the background, not an opaque white cutout colour.

Two things are unverified and must be checked by a runtime owner before changing shader or PSO
code:

1. **No pure-raster run exists.** Every `bench/matrix-fleet-garden-*.jsonl` row (all 9, including
   `garden-notrace` and `garden-noparticles`) has `rt_shadows=1 rt_denoise=1 rt_nrc=1` and
   (`rt_denoise` composite is still active). "Raster only" has not been established.
2. **The block-atlas mips are the remaining raster suspect.** 26.4 generates them on the GPU
   (`TextureAtlas.uploadInitialContents` draws every sprite into `mipViews[level]` with
   `ANIMATE_SPRITE_BLIT`); a wrong source LOD/mip alignment produces exactly this erosion.

## Evidence

### Alpha test is intact (source pin: minecraft-26.4-client.jar)

- `assets/minecraft/shaders/core/terrain.fsh` has
  `#ifdef ALPHA_CUTOUT  if (color.a < ALPHA_CUTOUT) discard;  #endif`.
- `net.minecraft.client.renderer.pipeline.RenderPipelines` adds the define at build time:
  `withShaderDefine("ALPHA_CUTOUT", variant.alphaCutoutThreshold())`;
  `TerrainRenderPipelineVariant.CUTOUT` has `hasAlphaCutout=true`, threshold `0.5f`
  (`SOLID` false; `TRANSLUCENT` threshold `0.1f`). `ShaderDefines.asSourceDirectives()` emits
  `#define ALPHA_CUTOUT 0.5` and `Dx12ShaderCompiler.injectDefines` inserts it after `#version`.
- Offline CPU-only probe through the **real** `Dx12ShaderCompiler` (`shaderc` → SPIR-V →
  SPIRV-Cross HLSL) using the extracted 26.4 `terrain.fsh`, the cutout define set
  (`PER_FACE_INCREMENT 8`, `PER_BAKED_FACE_INCREMENT 32`, `PER_BAKED_FACE_VERTEX_INCREMENT 8`,
  `ALPHA_CUTOUT 0.5`, `IMPROVED_FOG`) produced:
  ```hlsl
  float4 color = _432 * vertexColor;
  if (color.w < 0.5f)
  {
      discard;
  }
  ```
  Output: `HLSL bytes=8040 discard=true`. So the threshold, the alpha channel and `discard` all
  survive translation; no `alpha-to-coverage`/blend/PSO change can be justified from this.
- Live log (`…\DX12-26.4-factory\.minecraft\logs\latest.log`, 11:21:44) shows
  `minecraft:pipeline/terrain_cutout_improved_fog COMPILE OK (handle=4294967316)` and `…317`,
  `terrain_translucent_improved_fog` 318/320 and `terrain_solid_improved_fog` 314/315 — the
  cutout pipeline is compiled and its uniform table is `[ChunkSection, Globals, Projection,
  TerrainUniform, Fog, TerrainVertexBuffer, Sampler2, SkySampler, Sampler0]`. Neither
  `blit_depth_bounds`, `oit_depth_bounds_cull` nor `oit_composite` compiles; OIT is refused
  (`Dx12OitSupport`), so the 26.4 OIT alpha path is not involved.

### Why this looks like mip-alpha erosion

- `terrain.fsh` samples with `sampleRGSS` when `UseRgss == 1`, else `sampleNearest`, both using
  explicit gradients / LODs on the **block atlas**, then `ALPHA_CUTOUT` discards.
- Live options: `mipmapLevels:4`, `maxAnisotropyBit:2`. Log: block atlas `2048x2048`, mips 5
  (`[rt-shadow] path-trace block atlas SRV bound: 2048x2048 mips=5 format=RGBA8_UNORM`).
- Vanilla CPU mip probe (`MipmapGenerator.generateMipLevels(..., DARK_CUTOUT, ...)` on the
  extracted 16x16 textures) preserves cutout coverage while naive nearest decimation (what a
  blit that always reads sprite mip 0 would do) erodes it:

  | sprite | mip | vanilla `alpha>=128` | naive decimate from mip0 |
  |---|---|---|---|
  | oak_leaves | 0 | 172/256 | 172/256 |
  | oak_leaves | 1 | 39/64 | 42/64 |
  | oak_leaves | 2 | 11/16 | 11/16 |
  | oak_leaves | 3 | 4/4 | 3/4 |
  | wheat_stage7 | 1 | 47/64 | 35/64 |
  | wheat_stage7 | 2 | 11/16 | 6/16 |
  | wheat_stage7 | 3 | 3/4 | 1/4 |
  | wheat_stage7 | 4 | 1/1 | 0/1 |

  The splotches are visible on grazing/oblique leaf faces and on the always-oblique wheat
  crossed quads — i.e. where mips > 0 are selected. Vanilla mip values are not binary
  (`full=0, mid=N`), so the shader's 0.5 test deliberately uses the coverage-scaled alpha.

- 26.4's atlas mip path is GPU blits, not direct uploads: `TextureAtlas.uploadInitialContents`
  loops `level = 0..mipLevelCount-1`, creates a `COLOR_ONLY` pass on `mipViews[level]`, sets
  pipeline `ANIMATE_SPRITE_BLIT`, and for every sprite binds `Sprite` (view of the sprite's
  scratch texture) and a `SpriteAnimationInfo` UBO slice at
  `spriteIndex*stride + level*stride`; `animate_sprite_blit.fsh` samples
  `textureLod(Sprite, texCoord0, MipMapLevel)`.
- Translation of that blit is also correct in isolation:
  `Sprite.SampleLevel(_Sprite_sampler, texCoord0, float(_24_MipMapLevel))` (probe, 944 bytes).
  `ANIMATE_SPRITE_BLIT` is opaque (`ColorTargetState.DEFAULT`), triangle topology, no depth;
  the backend forces `cull=false` and injects `gl_Position.y = -gl_Position.y` for
  `animate_sprite*` (`Dx12ShaderCompiler` `isAtlasBake`), matching the 26.4 atlas pass.
- The Java/native render-pass size code is correct on inspection: `Dx12GpuTextureView.baseMip`
  → `dx12BeginRenderPass(colorMips/depthMip)`, native `RtvViewDescription` carries `MipSlice`,
  `FrameViewKey` includes the mip, and viewport is `AttachmentSize::for_mip_level(base,mip)`.
  So a wrong mip in the *data* (per-sprite scratch mip upload or the per-sprite UBO slice /
  MipMapLevel value, or the SRV cache across per-sprite draws) is more likely than a wrong
  viewport. The `ANIMATE_SPRITE_BLIT` descriptor path worth reading is
  `Dx12RenderPassBackend.pushDescriptors` (UBO slice offset/length → root CBV address;
  `draw.srv_cache.matches` across 1332 per-sprite draws in `gpu::cmd::push_descriptors`).

## Cheapest decisive runtime experiments (need client owner; none done here)

1. **Pure raster first:** `rt_shadows=0 rt_denoise=0 rt_nrc=1?→0 rt_path_trace=0 amd_fg=0`,
   plus `rtx_lights=0 rtx_reflections=0 rtx_sky=0`, at the garden pose. No existing matrix row
   covers this; if the splotches vanish, the raster cutout code is exonerated.
2. **Mip hypothesis:** same profile with `options.txt mipmapLevels:0` (restore afterwards) or a
   video-settings mipmap 0 A/B. Vanilla's dark-cutout mip alpha cannot be the cause at level 0.
   - If level 0 removes the splotches → atlas mip generation/upload bug (`ANIMATE_SPRITE_BLIT`
     UBO slice/source LOD), not terrain cutout PSO/shader.
   - If it persists → look at texture upload path / `Sampler0` SRV, then pure-raster RT.
3. To distinguish "wrong sprite mip sampled" from "wrong texel": a temporary debug in
   `TextureAtlas.uploadInitialContents`-equivalent is not possible without touching vanilla;
   instead read back atlas `mipViews[1..4]` (or `dx12CopyTextureToBuffer` on the atlas mips)
   and compare to the CPU `MipmapGenerator` output. A correct mip 1 leaves 39/64 leaf texels
   pass `alpha>=128`; a mip-0 decimation pattern differs.

## Files / artifacts

- No product source changed. This report only:
  `renderer/docs/GARDEN-SPLOTCH-DIAGNOSIS-2026-12-21.md`.
- Scratch, ignored probes under `renderer/target/tmp-test/`:
  `hlslprobe/CutoutHlslProbe.java`, `hlslprobe/GenericHlslProbe.java`, `hlslprobe/MipProbe.java`,
  the generated `terrain_cutout_improved_fog_frag.hlsl` and `animate_sprite_*` HLSL, extracted
  26.4 shader/texture sources and `TextureAtlas.javap.txt` / `TextureAtlasSprite.javap.txt` /
  `MipmapGenerator.javap.txt`.
- Commands that passed (JDK 25 = `…\PrismLauncher\java\java-runtime-epsilon\bin`, lwjgl native
  jars from Prism libraries): `javac` probe build exit 0; `CutoutHlslProbe` exit 0
  (`HLSL bytes=8040 discard=true`); `GenericHlslProbe` on `animate_sprite_blit.fsh` exit 0;
  `MipProbe oak_leaves/wheat_stage7` exit 0. No Gradle/Rust test run was needed because no
  source changed.

## Residual risk

- The erosion mechanism is inferred from pixels + vanilla mip probes, not yet from an atlas
  readback; no GPU evidence was collected in this unit.
- All nine garden captures still include RT shadow/denoise/NRC; attribution to raster remains
  provisional until experiment 1.
- If experiment 1 is clean and mip 0 removes it, the fix belongs in the atlas-mip path (likely
  per-sprite UBO slice / `MipMapLevel` or scratch-mip upload), not in
  `Dx12ShaderCompiler`/`Dx12Device` cutout PSO state.
