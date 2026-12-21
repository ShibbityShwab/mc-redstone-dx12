# Flatbox ghost audit — terrain `improved_fog` raster path (2026-12-21)

Scope: read-only audit of the 26.4 `terrain_solid/cutout/translucent_improved_fog` GLSL → HLSL
translation, its texture/sampler/uniform bindings, and the committed flatbox evidence. No client was
launched, stopped, deployed, GPU-tested, or reconfigured; no product source was changed. Branch
`redstone-render` @ `d37de80`.

## Result

**No raster terrain shader or resource-binding defect was found, and the committed evidence does not
support the premise that the flatbox ghost is a plain-raster artefact.** Every committed flatbox
JSONL row that is cited as an RT/FG/NRC/path-trace/HUD exclusion records the **all-on** configuration,
and the captures from those runs are pixel-close to the all-on capture. The "all RT off (plain
raster)" run never happened as described. The only genuinely applied ablation in the set is
`lod_enabled=0` (`fleet-flatbox-nolod`), and the ghost persists there — LOD is excluded, the RT stack
is not.

For the quartz run, the archived client log shows path tracing, the NRC path bridge and RR all
active while the ghost was captured. The most plausible producer of an environment-image overlay on
flat dielectric walls is therefore the **path-trace Stage-B guided preview**, which adds the
path-traced specular bucket on top of the raster carrier:

```hlsl
// Dx12PathTracePass.java COMPOSITE_PS (lines ~296-330)
float3 diffuse  = NonNeg(dd.rgb + id.rgb) * diffuseAlbedo;
float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;
...
float specTone  = specLum / (1.0 + specLum);
float3 specColor = specular / max(specLum, 0.01);
outColor += clamp(specColor, 0.0, 2.0) * (specTone * PT_SPECULAR_SCALE);   // 0.20
return float4(lerp(sceneLinear, NonNeg(outColor), coverage), 1.0);
```

This is an additive, view-dependent environment/reflection term over `sceneLinear` (the raster
carrier), gated by the path-trace coverage guide. It naturally produces: correct quartz under a
translucent environment image; wall/grid-shaped panels wherever the guide or specular bucket is
populated; content that changes with yaw and is deterministic for a fixed pose; and the user's
"SSR/shadow/light" look plus coloured tint on flat tent surfaces. Unlike temporal history, this
term is stateless, so it does not fade during the 180-frame warm-up; repeated yaw0 captures from
different runs correlate at 0.96 (luma high-pass, physical region x400–1800/y200–1100) while yaw0
vs yaw28 correlate at -0.01, i.e. the overlay is a deterministic function of the current view, not
residual history. The Stage-C history is additionally bounded to `current * [0.75, 1.25] ± 0.02`
per frame and so cannot carry a pre-wall frame past the settle. This file is outside this unit's
write scope (path trace / RT), so no change was made to it. A real A/B with the RT stack actually
disabled is required before any fix is chosen.

## Raster path: what is actually generated and bound (offline, CPU-only)

Probe: `renderer/target/tmp-test/ghost-probe/TerrainBindProbe.java` reuses the real
`Dx12ShaderCompiler.createIntermediary` (shaderc → SPIR-V) and `Dx12IntermediaryShaderModule.rebind`
+ `toHlsl`, with the live define set (`PER_FACE_INCREMENT 8`, `PER_BAKED_FACE_INCREMENT 32`,
`PER_BAKED_FACE_VERTEX_INCREMENT 8`, `IMPROVED_FOG`). Outputs: `terrain_probe_vert.hlsl`,
`terrain_probe_frag.hlsl` in the same directory.

Reflected resources in the order `addToBindGroup(vertex)` then `addToBindGroup(fragment)` assigns
(the same order `Dx12CompiledRenderPipeline.buildBindings()` passes to `dx12PushDescriptors`, and
the same order `Dx12Device` writes as `(type, register=i)`):

| index | binding | HLSL register |
|---|---|---|
| 0 | UBO `ChunkSection` | `b0` |
| 1 | UBO `Globals` | `b1` |
| 2 | UBO `Projection` | `b2` |
| 3 | UBO `TerrainUniform` | `b3` |
| 4 | UBO `Fog` | `b4` |
| 5 | texel buffer `TerrainVertexBuffer` | `t5` (no sampler) |
| 6 | sampled `Sampler2` (lightmap) | `t6` + static sampler `s6` |
| 7 | sampled `SkySampler` (improved fog) | `t7` + static sampler `s7` |
| 8 | sampled `Sampler0` (block atlas) | `t8` + static sampler `s8` |

Translucent + `CHECK_WATER_MASK` appends `WaterMaskSampler` at index 9 (`t9`/`s9`); the live log's
10-entry table matches. Exact generated references: `SkySampler.Load(int3(int2(gl_FragCoord.xy), 0))`
and `Sampler2.SampleLevel(_Sampler2_sampler, clamp(uv + 0.03125, 0.03125, 0.96875), 0)`; both are
valid HLSL for the declared resource types. `Sampler0` uses `SampleGrad`/`SampleLevel` with a real
`s8` static sampler.

Java side (live log 14:46:15, reload with the all-on flatbox-equivalent client):

```
uniform table .../terrain_solid_improved_fog (9 entries, CreateInfo binding max 8):
  [ChunkSection, Globals, Projection, TerrainUniform, Fog, TerrainVertexBuffer, Sampler2, SkySampler, Sampler0]
uniform table .../terrain_cutout_improved_fog (9 entries):
  [ChunkSection, Globals, Projection, TerrainUniform, Fog, TerrainVertexBuffer, Sampler2, SkySampler, Sampler0]
uniform table .../terrain_translucent_improved_fog (9 entries): (same)
uniform table .../terrain_translucent_improved_fog (10 entries):
  [... , Sampler0, WaterMaskSampler]
```

No `widened`, `CONFLICTING`, `unresolvable`, `REQUIRED sampler ... is not bound`, or `optional
sampler ... placeholder` line exists for any terrain pipeline. Vanilla binds `SkySampler` for
improved fog: `ChunkSectionsToRender.renderLayers` calls
`renderPass.setUniform("SkySampler", improvedFogTextures.skyView(), nearestSampler)` and
`LevelRenderer.getImprovedFogTextures()` passes `targets.sky.getColorTextureView()` (RGBA8_UNORM,
screen-sized) written by `addSkyPass` and read by the main pass. `Sampler2` is the 16×16 lightmap,
`Sampler0` the block atlas. Native `push_descriptors` preserves the Java binding order and maps
each sampled-image entry onto the SRV table in that order; the root signature uses each entry's
register (`t5..t8`), and `pipeline.rs` emits static samplers at the same register numbers.
`Dx12RenderPassBackend.pushDescriptors()` obtains all of these by name from `textures`/`uniforms`
and would skip (not substitute) a missing required sampler, with an ERROR line. None fired.

## Why the improved-fog background path cannot be the flatbox wall ghost

`terrain.fsh` only reads `SkySampler` inside
`if (backgroundFogValue > 0.0 || chunkVisibility < 1.0)`. For the lab pose camera
(2000.5, 102.24, 1999.0) the wall front is at z = 2005 and spans y = 98..107: every wall vertex is
6–7 blocks away. The vertex shader computes
`chunkVisibility = mix(1, ChunkSection.ChunkVisibility, clamp((length(pos) - 16) / 16, 0, 1))`, so
the mix weight is 0 and `chunkVisibility` is exactly 1 for all wall vertices. With normal render
distance fog starts far beyond 7 blocks, so `backgroundFogValue == 0.0` and `fogValue == 0`. The
HLSL branch is a faithful translation of the GLSL condition (`if (!_355) _362 = chunkVisibility <
1.0; else _362 = _355;`) and **cannot execute on the wall**. `fogValue == 0` also makes the
background blend weight zero even if the branch were taken. Thus `SkySampler`'s contents (even if
stale) cannot overlay this wall through the improved-fog path. No uniform value that would change
this (`Fog` UBO, `ChunkSection` CBV, `Globals`) is mis-resolved: the uniform table order equals the
frontend's CreateInfo binding order, all nine names resolve, and no warning was logged.

The only remaining terrain inputs are `vertexColor = vertexData.color * sample_lightmap(Sampler2,
UV2)` and the block-atlas sample. Both are per-face/per-vertex and produce the quartz grid
correctly; they cannot generate a multi-block, view-dependent aerial scene. The other GLSL
functions translated cleanly (`sampleNearest`, `sampleRGSS`, `sample_lightmap`, fog helpers).

## The ablation evidence is not real

`Dx12BenchEntrypoint.effectiveConfig()` reads the saved config after the scenario's `applyOverrides`
setters persisted it (each `Dx12Config.setX()` calls `save()` synchronously). Every row of every
committed flatbox run carries this record:

| run file | rows | recorded config (all rows) |
|---|---|---|
| `matrix-fleet-flatbox-rasteronly.jsonl` | 5 | `rt_shadows=1 rt_denoise=1 rt_path_trace=1 rt_nrc=1 rtx_lights=1 rtx_sky=1 rtx_reflections=1 amd_fg=1 lod_enabled=0 hud_native=1 upscale_mode=0` |
| `matrix-fleet-flatbox-notrace.jsonl` | 5 | same but `lod_enabled=1` |
| `matrix-fleet-flatbox-nofg.jsonl` | 5 | same, `lod_enabled=1` |
| `matrix-fleet-flatbox-nohud.jsonl` | 5 | same, `lod_enabled=1`, `hud_native=1` |
| `matrix-fleet-flatbox-nonc.jsonl` | 5 | same, `lod_enabled=1` |
| `matrix-fleet-flatbox-nolod.jsonl` | 5 | same, `lod_enabled=0` |
| `matrix-fleet-flatbox-quartz.jsonl` | 5 | all-on, `lod_enabled=1` |

The quoted fps in the STATUS/fleet notes match these files, so these are the runs cited. A search of
all `bench/*.jsonl` rows containing `flatbox` finds zero rows with `rt_shadows=0`,
`rt_denoise=0`, `rt_path_trace=0`, `rt_nrc=0`, `rtx_* = 0`, `amd_fg=0`, or `hud_native=0`. Only
`lod_enabled=0` was ever applied. The captures agree: comparing the yaw0 PNGs of `allon5`, `nolod`,
`nonc`, `rasteronly`, `notrace`, `nofg` gives mean absolute RGB differences of only **1.5–4.9 /
255** (p99 16–106), i.e. run-to-run noise/antialiasing; the HUD is still present in the "nohud"
capture. A genuine path-trace-off/hybrid capture is visually and numerically different in this
project; these are not.

The quartz run's archived log (`2026-12-21-5.log.gz`, 12:17) confirms the RT stack was live during
the ghost capture:

```
[rt-path-trace] Stage-B guided preview first dispatch ok: 2560x1440 signals=4 ...
[rt-shadow] NRC path-trace bridge active: inference/training ran on the path-traced frame and its
            bounded correction was composited additively over the path preview
[rt-path-trace] Stage-C linear-HDR preview history active: 2560x1440 (camera-continuous, relative HDR clamp, 0.65 history mix)
[rt-shadow] ok ... pathTrace=721/742 nrcPath=721/721 ... GI ratio=5.7980 ...
```

So the premise "ghost survives with ALL RT/RR/denoise/reflections off (plain raster only)" is
**not established by any committed artifact**. The one positive exclusion is LOD
(`lod_enabled=0`). The HUD-off claim is likewise unsupported (`hud_native=1` in every row).

## Ledger of exclusions (what is actually supported)

- **LOD renderer:** excluded (`fleet-flatbox-nolod`, `lod_enabled=0` recorded, ghost identical).
- **Quartz texture/mip:** quartz grid renders correctly, so not a missing/white texture.
- **HUD native composite:** *not* excluded by data (all rows `hud_native=1`).
- **FG / NRC / RR / path trace / RT reflections / RT sky / RT lights:** *not* excluded by data;
  all-on in every row.
- **Terrain improved-fog SkySampler fog path:** excluded analytically for this 6–7 block wall
  (branch cannot execute; exact HLSL above).
- **Terrain sampler/uniform misbinding:** no evidence; binding table, registers, Java mapping and
  native push order agree; no missing-sampler/unresolvable logs.

## Proposed experiments (need client owner; none run here)

1. **Make the ablation real and prove it in the row.** Run a single flatbox yaw0 pose with
   `rt_path_trace=0 rt_denoise=0 rt_hand_denoise=0 rt_nrc=0 rt_shadows=0 rtx_lights=0 rtx_sky=0
   rtx_reflections=0 amd_fg=0 lod_enabled=0`, then check the JSONL `effectiveConfig` actually reads
   0 for each and the log has no `[rt-path-trace]`/`[rt-shadow] ... active` lines. If the ghost
   disappears, it is in the RT composite stack (see 2–4), not in terrain raster.
2. **Path-trace specular A/B:** in guided preview, temporarily zero `PT_SPECULAR_SCALE` (0.20 → 0.0)
   or zero only the `IndirectSpecular` term while keeping the same `effectiveConfig`. If the wall
   ghost disappears, the additive specular bucket / F0 guide is the source. Then check
   `DecodeSpecularGuide` / `DecodeDedicatedGuide` values on quartz (expected dielectric F0 ≈ 0.04;
   sqrt-encoded guide should be ≈ 0.2, not 1.0) and the RR denoised `IndirectSpecular` magnitude on
   the wall.
3. **NRC A/B:** with path trace otherwise identical, set `rt_nrc=0` (and/or
   `DX12_NRC_PATH_BRIDGE=0`) and verify in the log that the NRC bridge is inactive. The current
   `GI ratio=5.798` and `roll=NaN` diagnostics make the NRC correction a second plausible additive
   overlay contributor.
4. **Raster isolation probe (only if 1 still shows a ghost):** build with `DX12_DIAG_DUMP_SHADER=1`
   (or the offline probe above) and force `SkySampler.Load` to return `(0,0,0)` in terrain.fsh
   (and separately force `sample_lightmap` to 1.0). If the ghost is unchanged, the terrain fragment
   shader is fully exonerated; if it vanishes, dump the sky-target contents for the same pose and
   compare with `docs/evidence/flatbox-quartz-static-yaw0-20261221.png`.

## Commands run (all offline, CPU-only)

- `javac -cp @ghost-probe/cp.txt -d ghost-probe TerrainBindProbe.java` — exit 0.
- `java TerrainBindProbe <mc264-shaders/assets/minecraft/shaders/core> ghost-probe "<defines>"` —
  exit 0; printed the reflection order/table above and wrote `terrain_probe_{vert,frag}.hlsl`.
- Vineflower 1.12.0 decompile of selected 26.4 client classes (LevelRenderer, SkyRenderer,
  ChunkSectionsToRender, RenderPipelines, FrameGraphBuilder, RenderTarget etc.) to
  `renderer/target/tmp-test/ghost-src` and `ghost-fg-src` — exit 0.
- GZip read of `DX12-26.4-factory\.minecraft\logs\2026-12-21-5.log.gz` (quartz run) and JSONL
  scans of `bench/matrix-fleet-flatbox-*.jsonl` — read-only, no errors.
- Image comparisons with Pillow/numpy across the yaw0 captures — mean abs diffs quoted above.
- `gradlew.bat test --rerun-tasks --offline --no-daemon` in `java-mod` with the prescribed JDK 25
  JRE, repo `.gradle` and `TMP/TEMP=renderer/target/tmp-test` — `BUILD SUCCESSFUL in 11s`, exit 0;
  `java-mod/build/test-results/test/TEST-*.xml` = **27 suites, 165 tests, 0 failures, 0 errors, 0
  skipped**. No product Java/Rust source changed.

## Files changed

- `renderer/docs/FLATBOX-GHOST-RASTER-AUDIT-2026-12-21.md` (this report).
- `docs/STATUS.md` — short correction note pointing here.
- Scratch only (ignored): `renderer/target/tmp-test/ghost-probe/`, `ghost-src/`, `ghost-fg-src/`,
  `ghost-textures/`, crops and diff PNGs.

## Residual risk

- No GPU/client experiment was allowed in this unit, so the path-trace/NRC alternative is derived
  from the all-on run log, the guided-preview shader source and the visual character of the ghost,
  not from a clean ablation. It must be confirmed by experiment 1–2.
- The JSONL `effectiveConfig` is the only committed runtime record for the notrace/rasteronly/nohud
  runs; their logs were overwritten. If those runs used a code-level override that bypassed
  `Dx12Config` (no source or log records it, and three distinct jar hashes exist), the ablation
  could still have been live; the near-identical captures and row config argue against it.
- `SkySampler` being stale/misbound in the RGBA8 sky target is not disproven as a general bug, only
  as an explanation for this 6–7 block flatbox wall via the improved-fog branch. The black-sky
  probe in experiment 4 settles it directly.
