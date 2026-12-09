# RT shadow mask: the TLAS was built from packed terrain bytes

Date: 2026-12-09 (evening). Scope: `native/src/dx12_rt_scene.cpp`,
`native/shaders/rt_sun_cone_shadow.hlsl` (+ regenerated `rt_sun_cone_hlsl.h`).
Owner: rt-visibility. Status: **root cause proven; fix verified in-engine below.**

## The symptom

`rtMaskStats` at the fixed bench pose showed a mask that is *exactly* the sky:

```
rt-mask 857x482 min=0.000 mean=0.211 max=1.000
  shadowed(0)=78.9%  lit(1)=21.1%  penumbra=0.0%  (5 distinct byte values)
```

Binary 0/1, no penumbra, and the lit set is the sky. It does not move with
`rt_denoise` (0.211 raw in both legs), it does not move with the sun cone
(0.267 deg and 1.5 deg both work), and `tlasFail=0`, `built==sections`, and the
running shader hash all matched the tree. So the defect was upstream of the
denoiser and upstream of the shader.

## Root cause (five independent proofs)

Minecraft 26.4 replaced the terrain vertex buffer with a **packed** format that
`core/terrain.vsh` reads through a `usamplerBuffer`:

| face record (32 B) | content |
|---|---|
| w0 | `posPacked = x | y<<8 | z<<16`, each byte decoded as `(byte-7)/15` |
| w1 | packed RGBA8 colour |
| w2 | packed brightness |
| w3, w4 | light coords |
| w5 (offset 20) | `bakedQuadIndex` |

plus a baked region of 128 B per face (4 corners x 32 B) holding the float3
sub-quantum corner offset. `position(corner) = unpack(posPacked) + baked.xyz`.
Vanilla compiles `PER_FACE_INCREMENT = vertexFaceSize / blocksize` and its
`unpackPosition()` is **per face** - the 4 corners of a quad share one `posPacked`.

`Dx12RtScene.uploadSection` treated `layer.vertexBufferFaceSize()` (= 32, bytes
per **face**) as a per-**vertex** float3 stride and handed the raw bytes to
`D3D12_RAYTRACING_GEOMETRY_DESC` as `DXGI_FORMAT_R32G32B32_FLOAT`. Each BLAS
"vertex" therefore became `reinterpret(posPacked, colour, brightness)`:

```
OLD vertex0 = (1.307e-38, 8.100e+07, -5.965e+29)
```

The TLAS filled with astronomically large sliver triangles pinned to each
section's x-plane. Any *tilted* sun ray crosses one of those planes within a few
blocks, so every interior geometry pixel reported "occluded"; sky pixels still
reported lit because the raygen early-outs on `depth == 0`.

This also explains the harness sun sweep, which is a *shape* only a garbage TLAS
can produce:

| time | sun | raw mask | why |
|---|---|---|---|
| 15000 | 127.1 deg | 1.0000 | `S.y = cos(127) < 0` -> raygen's `S.y <= 0` early-out, intended |
| 6000 | 0.0 deg (zenith) | 0.9624 | ray is vertical, x constant, never crosses a garbage x-plane -> misses |
| 2000 | 311.9 deg | 0.281 | tilted ray crosses a plane -> hits a sliver |
| 9000 | 34.6 deg | 0.306 | same (deterministic repeat 0.306 / 0.305) |

A real TLAS cannot be ~3x darker for a 42 deg sun than for a 0 deg sun.

## Why the shader was never the problem

Hypotheses 1-4 in the brief (self-intersection bias, inverted normal, sun
convention, depth reconstruction) are all excluded:

* sun direction is **correct**: `SkyRenderer.renderSunMoonAndStars` is
  `YP(-90)` then `XP(sunAngle)` with the quad at local `(0,+100,0)`, i.e.
  `S = (-sin, cos, 0)`, exactly what the driver writes (55.4 deg at time 3000);
* the denoiser prepare pass reconstructs the same positions from the same
  `InvViewProj` and reports sane normals (`meanNdotL` 0.44, 81.5 % positive);
* `TMin=0` with a 0.05 normal offset cannot make an upward ray hit its own
  ground plane, and a bias of a few centimetres cannot explain 100 % of
  geometry including clouds at y~190.

## The fix

`native/src/dx12_rt_scene.cpp`:

1. `decodePackedTerrain()` decodes the packed stream into real float3 vertices
   and synthesises quad indices. Face count is recovered from the data
   (a packed position word never sets bits 24-31, a baked float always does),
   because the Java caller passes a byte-derived count (logged as `javaVerts`
   next to `faces` so that Java bug has evidence): `Dx12RtScene.java` still does
   `vertexCount = remaining() / stride`, which is 5x too large.
2. Decoded positions use base + baked corner when the result lands inside the
   section, otherwise the 1/15-block base grid alone, so one mis-guessed layout
   cannot poison the scene.
3. First section logs, **before any D3D call**, `faces / mode / verts / idx /
   inRange / decoded bounds` and the `OLD float3` bounds as the mechanism proof,
   and dumps its raw bytes to `rt-section-raw.bin` for off-box replay.
4. SBT records padded to 64 B (`kSbtRecordStride`), fixing the validation-layer
   error `DispatchRays: MissShaderTable.StartAddress must be 64-byte aligned`
   (id=1161, 5658 hits/session).

`native/shaders/rt_sun_cone_shadow.hlsl`: the mask's unused channels now carry a
guaranteed-miss probe (`.g`) and `N.L` (`.b`); all consumers read `.r` only, and
`rtMaskStats` reports them as `missProbe%`, `ndlLit`, `ndlDark`.

## Before / after (fixed pose 20.17, 68.62, -381.82, yaw 45; FrozenAB2)

`bench-v2.ps1 -Mode matrix -Scenarios bench/scenarios/sun-times.json`. The "before"
column is harness-v2's baseline on the same scenario file and pose; "after" is
`-Tag visfix` on this build, raw mask (mean of the 5-sample steady-state series).

| scenario | sun deg | raw BEFORE | raw AFTER | image mean before -> after |
|---|---|---|---|---|
| t-02000 | 311.9 | 0.281 | **0.836** | 0.3686 -> 0.4797 |
| t-04000 | 337.9 | 0.290 | **0.882** | -> 0.4899 |
| t-06000 | 0.0 | 0.962 | **0.933** | 0.5004 -> 0.5006 |
| t-09000 | 34.6 | 0.306 | **0.697** | 0.3792 -> 0.4647 |
| t-12000 | 77.6 | 0.305 | **0.404** | -> 0.3728 |
| t-15000 | 127.1 | 1.000 | **1.000** | 0.2028 -> 0.2032 |
| gbuffer-on | 34.6 | - | 0.700 | -> 0.4649 |
| **denoise-on** | 34.6 | - | raw 0.701 / **resolved 0.084** | -> 0.2771 |
| t-09000-after-ab | 34.6 | 0.305 | **0.692** | -> 0.4638 |

Shape is now physical: brightest near the zenith (0.88-0.93, only overhangs and
vertical faces shadowed), 0.70 at a 55 deg sun, 0.40 at 77 deg (long shadows),
1.000 with the sun below the horizon (the raygen's intended early-out).
`missProbe=100.0%` proves the miss path is delivered, and `ndlLit=0.52` vs
`ndlDark=0.18` shows lit pixels face the sun while shadowed ones are grazing -
i.e. the normals were never inverted.

`rtMaskStats` at t-09000, paired:

```
BEFORE: min=0.000 mean=0.211 max=1.000 shadowed(0)=78.9% lit(1)=21.1% penumbra=0.0%  (5 distinct values)
AFTER : min=0.000 mean=0.686 max=1.000 shadowed(0)=31.3% lit(1)=68.5% penumbra=0.2%
        | missProbe=100.0% ndlLit=0.524 ndlDark=0.181
```

The after mask has real spatial structure (zero-fraction by row
`0.00 0.00 0.15 0.28 0.38 0.43 0.69 0.70 0.45 0.33 0.23 0.14` - sky at the top,
shadow band at the horizon, lit foreground); the before mask was monotonic with
sky only and its bottom half was 100 % zero.

Mechanism proof, one line (first section, 1696 bytes):

```
rt-shadow geometry #1: section=(-1,5,-25) javaVerts=53 javaStride=32 faces=29 mode=0 verts=116 idx=174 inRange=1.00
rt-shadow geometry #1 bounds lo=(0.00,0.00,11.00) hi=(3.00,1.00,14.00)
  | OLD-float3-read verts=53 lo=(0,0,-1.07e+08) hi=(1,1,2.85e+35) nonFinite=5
```

Decoded geometry is a sane 3x1x3-block cluster; the same bytes read as float3
span `-1.07e8 .. 2.85e35` with 5 non-finite values. `decodeFail=0` over 1200
updates, `tlasFail=0`, `tris=1108832` (real) vs 415372 (garbage) before.

Artifacts: `investig/AFTER-mask-t09000-raw.pgm`, `AFTER-mask-overlay-t09000.png`,
`AFTER-frame-t09000.png`, `AFTER-matrix-visfix.jsonl`,
`section-raw-captured.bin` (replayed off-box: 29/29 quads unit area, `REPLAY PASS`).

## Caveats

* Strict same-session determinism is now **0.03** on the raw mean (it was 0.000
  when the mask was saturated sky-only). The mask now contains real shadow edges,
  and at 4 spp the per-frame cone rotation makes edge pixels flip, so individual
  samples move by +-0.03. The before/after effect (+0.39) is >10x that, but a
  narrow A/B of future mask tweaks needs more samples or a fixed sample seed.
* The `rt_denoise=1` leg is still broken and is **not** fixed by this change:
  raw 0.701 -> resolved 0.084, image 0.2771 vs 0.4647 with the denoiser off. The
  visibility field is now physically meaningful, so the earlier `rt_denoise=0`
  verdict **stands**; item 3 of the backlog should not re-open on this evidence.

## What ships

`rt_denoise=0`, hand denoiser on, everything else at the shipped profile. The
decoder has no base-only fallback: a section whose palette does not validate is
rejected and counted (`decodeFail`), so "brighter" can never silently mean
"BLAS-less".

