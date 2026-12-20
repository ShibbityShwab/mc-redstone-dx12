# P-022a — explicit optical classes and primary dielectric transport

Date: 2026-12-20. Scope: the P-022a slice of
`docs/audits-2026-12-20/materials-entities-plan.md` and the path-trace architect
PT-06/PT-07 findings. No client was launched, stopped, deployed, or GPU-tested for this
change; the live client and instance config were not touched.

## 1. Explicit optical class in the material table

`BlockMaterialLibrary` now classifies every material-table row instead of using
`blockKey.contains("glass")` as the only optical signal. The class is a pure,
unit-testable enum:

| Java enum | Code | Meaning | Legacy bit 2 (`FLAG_GLASS`) | Transport use |
|---|---:|---|---|---|
| `UNKNOWN` | 0 | non-vanilla/empty id, lava, or absent class bits | 0 | legacy water fallback in layer 2 |
| `OPAQUE` | 1 | ordinary vanilla blocks (stone, wood, torch, ...) | 0 | never dielectric; layer-2 fallback is water |
| `WATER` | 2 | source water | 0 | IOR 1.33, roughness 0.02 |
| `FLOWING_WATER` | 3 | non-source fluid state of the 26.4 water block / legacy `flowing_water` id | 0 | IOR 1.33, roughness 0.04 |
| `GLASS` | 4 | `glass`, `glass_pane` | 1 | IOR 1.50, roughness 0.06 |
| `STAINED_GLASS` | 5 | `*_stained_glass`, `*_stained_glass_pane`, `tinted_glass` | 1 | IOR 1.50, roughness 0.08 |
| `ICE` | 6 | `ice`, `packed_ice`, `blue_ice`, `frosted_ice`, brittle/packed ice variants | 0 | IOR 1.31, roughness 0.16 |
| `LEAVES_CUTOUT` | 7 | leaves and explicit vanilla CUTOUT/CUTOUT_MIPPED vegetation ids | 0 | cutout/opaque, never water |

`BlockMaterialLibrary.classifyKey(String)` is the pure key classifier;
`opticalClass(BlockState)` adds the fluid-state source/flowing distinction for water.
Leaves, flowers, saplings, crops, corals/fans, grasses, vines and similar plant ids are an
explicit set in Java rather than "anything translucent" (so stone and torch are opaque).

### Flag word layout (shared Java → native → shader)

| Bits | Meaning |
|---|---|
| 0 | LabPBR `_n` sidecar present |
| 1 | LabPBR `_s` sidecar present |
| 2 | legacy glass-like flag (glass, stained glass, tinted glass) |
| 3 | legacy foliage flag for the opt-in G-buffer (`DX12_RT_COMPOSITE`) |
| 4..7 | explicit `OpticalClass` code 0..7 |
| 8..15 | coarse roughness code |
| 16..19 | coarse metalness code |
| 20..27 | coarse emissive code |
| 28..31 | unused |

The existing glass and foliage bits are unchanged for old consumers: bit 2 is still set
for the glass family, and bit 3 is still the leaves-only `RtOptions.RT_COMPOSITE` flag
consumed by `rt_gbuffer.hlsl`. The class nibble is additive; an old native DLL ignores
it. Native `materials.rs` defines `FLAG_FOLIAGE`, `OPTICAL_CLASS_SHIFT`,
`OPTICAL_CLASS_MASK`, and `OpticalClass` with the same numeric codes. Legacy rows with
class bits zero and bit 2 set still decode as glass. The one-shot `[rt-materials]` log
now includes per-class row counts (`optical[water=..., flowing=..., glass=..., ...]`).

## 2. Primary dielectric transport in `rt_path_trace.hlsl`

The layer-2 primary-hit branch now consumes the explicit class:

* **Geometry** — every translucent hit resolves the real face normal from the water-family
  hit attributes (`ResolveHitNormal`) and falls back to `BlockFaceNormal(P, primary)`.
  The old water-only hardcoded `(0, +1, 0)` normal is gone; side, underside and flowing
  faces use their own geometric normal.
* **Class properties** — `SelectDielectricOptics` selects IOR, roughness, absorption
  (`sigma`) and maximum thickness per class. Constants are mirrored in `path_trace.rs`:

| Class | IOR | Roughness | Absorption (RGB) | Max thickness |
|---|---:|---:|---|---:|
| Water | 1.33 | 0.02 | (0.55, 0.22, 0.12) | 6.0 |
| Flowing water | 1.33 | 0.04 | (0.55, 0.22, 0.12) | 6.0 |
| Glass | 1.50 | 0.06 | (0.04, 0.035, 0.03) | 1.0 |
| Stained/tinted glass | 1.50 | 0.08 | (0.08, 0.07, 0.06) | 1.0 |
| Ice | 1.31 | 0.16 | (0.10, 0.05, 0.025) | 2.0 |

  Missing material data keeps the legacy water fallback; old bit-2-only rows select
  glass. Opaque/leaves rows are not dielectric and keep the legacy layer-2 fallback.
* **Fresnel and split** — `DielectricFresnel(eta, cosI)` is the exact unpolarised
  dielectric reflectance (normal incidence equals `((n-1)/(n+1))^2`; grazing and TIR return
  1). Entry uses `eta = 1 / ior`; exit uses `eta = ior`. The first-interface split remains
  the RR 1.2.1 albedo-free guide: `DirectSpecular.rgb` carries the reflection without `F`,
  `DirectDiffuse.rgb` carries the transmission without `1-F`, and the direct alphas encode
  `(diffuseAlbedo=(1-F), specularF0=F)`. The Java composite re-applies `F` and `1-F` once
  after RR, so the reflection/transmission split is energy-conserving at entry:
  `F * L_reflect + (1-F) * L_transmit`.
* **Rough interface lobe** — the reflected primary ray is perturbed with a GGX half-vector
  sampled at the class roughness (falling back to the mirror reflection if the sample
  leaves the hemisphere). Water is nearly a mirror; ice is visibly rougher. This is a
  primary reflection-lobe approximation, not a full rough-dielectric microfacet BTDF.
* **Bounded exit/TIR loop** — the refracted ray traverses the translucent TLAS for at
  most `RT_PATH_DIELECTRIC_MAX_EXIT` (4) exit-face iterations. A TIR exit face reflects
  internally and retries. An accepted exit face must belong to the same optical medium
  family as the entry row (source/flowing water; clear/stained/tinted glass; ice); the
  check samples the material just inside the exit face. An exit of another family is not
  treated as air, and an exhausted TIR loop abandons the ray inside the medium rather
  than leaking it into the exterior.
* **Exit Fresnel and absorption** — an accepted non-TIR exit applies `(1 - F_exit)`,
  accumulates the inside path length across TIR bounces, applies bounded Beer-Lambert
  absorption `exp(-sigma * clamp(distance, 0, maxThickness))`, then shades the first
  opaque hit (or sky) through the exited ray. The opaque background keeps the existing
  atlas trilinear sampling and per-face tint via `ResolveAtlasAlbedo`; the reflection hit
  does too. No atlas/tint behavior in the opaque branch was changed.
* **Unchanged contracts** — primary sky (`SkyRadiance`), cutout alpha (`CutoutAnyHit`
  and cutoff 0.5), atlas filtering (manual trilinear `Load`, top-left UV, per-tap sRGB
  EOTF), the opaque bounce loop, and NRC are untouched. Primary water/glass still emits
  zero indirect signals and no continuation ray (the RR guide alphas remain the packed
  first-bounce guide, not hit-distance alphas).

## 3. What remains (explicit limits)

This is **primary dielectric correctness plus an explicit class sidecar**, not full
medium tracking. P-022b (`renderer/docs/P-022b-SECONDARY.md`) adds a bounded one-event secondary
dielectric slice; the limits below that still apply after it are called out there. The P-022a
state was:

* The reflected primary ray, the transmitted opaque hit and all continuation rays still
  trace only the opaque `Scene` TLAS. Reflection/refraction of/through a second water or
  glass surface in secondary paths is not modelled.
* Non-TIR exit internal reflection is omitted (the transmitted path is multiplied by
  `1 - F_exit`; the reflected remainder stays inside and is not continued). TIR itself
  is followed up to 4 iterations.
* Layer overlap/adjacent-media tracking is limited to the exit medium-family check; a ray
  entering one translucent medium and meeting another family stops rather than tracking
  the second medium. Waterlogged or mixed glass/water stacks are not fully modelled.
* Stained/tinted glass uses a class-level absorption, not per-colour dye transmission;
  surface albedo/tint is not injected into the first-interface guide split. Per-face
  optical IDs and per-face optical class (vs per-block table rows) are not carried in
  hit attributes yet.
* Roughness affects only the reflected primary direction; there is no rough refraction,
  dispersion, caustics, or volumetric in-scattering.
* The ignored GPU probe (`path_trace_gpu.rs`) still uploads no material table, so its
  synthetic water pixels exercise the legacy water fallback and block-face normals. It
  was compiled but **not run** (no GPU lease; client/GPU runs were explicitly out of
  scope). A new pure CPU test pins that fallback.

## 4. Verification performed

Run from `renderer/` unless noted:

```powershell
cargo fmt --all
cargo test -p redstone-rt --lib --offline
cargo test -p redstone-shaders --offline
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline
cargo check -p redstone-native --offline
```

Java, from `java-mod/` with the usual JDK 25 `JAVA_HOME`, repo `.gradle`
`GRADLE_USER_HOME`, and `TEMP`/`TMP=renderer/target/tmp-test`:

```powershell
.\gradlew.bat cleanTest test --no-daemon --console=plain
```

CPU coverage added:

* Java `BlockOpticalClassTest` — classifier matrix (water, flowing water, glass, stained/
  tinted glass, ice, leaves/cutout, torch, stone, unknown/lava/modded), stable code mapping,
  flag-bit packing with sidecar/glass/foliage compatibility, and PBR high-bit survival.
* Rust `materials.rs` — native `OpticalClass` codes/flag helpers, legacy bit-2 fallback,
  per-row store decoding.
* Rust `path_trace.rs` — per-class optics matrix (IOR/roughness/absorption/thickness),
  exact Fresnel at normal incidence/grazing/TIR and entry/exit symmetry, energy-conserving
  guide split, exit medium-family validation, and source-contract pins across Java,
  Rust and HLSL (including absence of the old `+Y` water fallback).
* `path_trace_gpu.rs` — non-ignored CPU pin for the no-table water fallback used by the
  ignored synthetic GPU probe; the GPU probe itself was only compiled.

No live-client or GPU evidence is claimed for this change.
