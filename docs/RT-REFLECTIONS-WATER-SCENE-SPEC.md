# RT water reflections: water-scene (water BLAS) spec — 2026-12-11

Status: **format verified, implementation next.** `rtx_reflections` currently has a complete trace pass but
skips because vanilla 26.4 never binds a global water mask (its `water_mask` target is fed only by the
boat/feature water-mask phase). This document is the plan to replace the mask with our own water geometry,
now that the translucent packed stream is decoded.

## Verified format facts (measured, round 82)

The section hook receives TRANSLUCENT sections (`skip(layer)=1009`/30 s). One-shot probe:

```
RT translucent probe: faceRecordBytes=32 bakedFaceBytes=128 packedBytes=16640
  draw=true indexCount=3072 indexType=SHORT customIndex=true
  records=520 decoded=256 bbox=[-0.47..16.53, -0.47..16.53, -0.47..16.53] inRange=256
  idxFirst=0 1 2 2 3 0 4 5 6 6 7 4 128 129 130 130 131 128 132 133 134 134 135 132
RT solid probe (layout reference): layer=CUTOUT records=52 decoded=52
  bbox=[-0.47..16.53, -0.47..16.53, -0.47..16.53] inRange=52 idxFirst=
```

Interpretation:

* TRANSLUCENT is a **per-vertex** stream: 32 B per vertex, real sorted SHORT indices, **no baked-quad
  palette** (the buffer ends exactly at `records*32`). The position word decodes exactly like the SOLID
  base position: `x = (byte0-7)/15`, `y = (byte1-7)/15`, `z = (byte2-7)/15`, giving a section-local bbox.
* The index stream is triangle pairs per quad (`0 1 2 / 2 3 0`) and re-bases every 128 vertices
  (`128 129 130 …`) — a vertex-chunked index layout, not a quad list.
* Therefore a water BLAS needs **no new position decoder**: reuse the byte decode, take triangles from the
  index buffer. The earlier "needs a new decoder" concern is resolved.

## Design

Java (`Dx12RtScene`):

* `uploadSection(node, layer, mesh, vb, ib)`: when `layer == TRANSLUCENT` **and** `waterSceneEnabled`
  (set by the driver when `rtx_reflections=1`), call a new
  `dx12RtUpdateWaterSection(node, layer.ordinal(), SectionPos.x/y/z(node), vb, faceRecordBytes,
  vertexCount, ib, indexCount, indexType)` instead of skipping; otherwise keep skipping (shipped path
  unchanged).
* `removeSection`/`clear` already exist and must clear the water scene too.
* Keep the one-shot probes behind `DX12_LOG_VERBOSE` or drop them once the scene lands.

Native (`dx12_rt_scene.cpp`):

* `struct WaterSection { int32 sx,sy,sz; uint32 vertexCount, recordBytes; std::vector<uint8_t> vertices;
  std::vector<uint16_t> indices; int64 lastUsed; }`, map keyed by the section node.
* Per-slot water BLAS cache (dirty on upload/remove), built with `buildBlas` from decoded positions:
  world position = sectionOrigin + sectionLocal; the instance transform is identity (positions are already
  world-space after the origin add), or keep the main scene's convention (check `createBlas`/instance
  transform in the main scene and mirror it).
* Per-slot water **TLAS** rebuilt when dirty; expose `GpuVirtualAddress rtWaterTlasAddress(int slot)`.
* Stats: `[rt-water] sections=%d tris=%d built=%d fail=%d`; a full-scene change count so a rebuild only
  happens when something changed.
* Cost guard: the build loop is CPU-side; cap builds/frame like `kBlasBuildsPerFrame` and log when it backs
  up.

Reflection pass (`rt_reflections.hlsl` + dispatch):

* Root parameter `t4` = water TLAS SRV; heap grows to 6 descriptors/slot.
* RayGen:
  1. `depth <= 3e-4` → write 0 (sky).
  2. Primary ray from the camera through the pixel; trace against `WaterScene`.
     * miss → write 0.
     * hit → `P = origin + dir*t`, `N = (0,1,0)` (phase 1: still water; ripples later).
  3. Fresnel from `-dir·N`; reflection ray from `P + N*0.02` against the main `Scene`.
  4. Keep the existing hit shading (screen-space probe of the world-colour copy) and sky fallback.
  5. Output `(reflected colour * F, F)`; `a` doubles as water coverage for the probe.
* The frontend water mask, when it *is* bound, takes precedence (it is exact for the pixels it covers);
  otherwise the primary-ray test is used. One flag, two sources, same output.
* Dispatch: copy the water TLAS descriptor into the heap slot; if the water scene has no geometry, fall
  back to the mask-only path.

## Acceptance

1. Mechanism: `[rt-reflection] first dispatch ok` at the water pose, `[rt-water] sections=N tris=M`, band
   stats show coverage in the expected half of the frame.
2. Effect: two-frame capture / band stats vs the previous "skipped" runs; coverage should track the water
   area, not the whole frame.
3. No regression: gate PASS with `rtx_reflections=0` (water scene not built at all when the flag is off);
   the shipped path must stay byte-identical.

## Known limitations for phase 1

* All translucent geometry (water, glass, ice) is traced as water. Refinement: classify by the atlas UV
  (water/water_flowing sprites) once the vertex layout's UV fields are identified; the record words after
  the position word are the candidates.
* Flat water normal; no ripple normal map (`_n` LabPBR later).
* Water geometry is not in the shadow/radiance TLAS (correct: water must not occlude sun/radiance).
