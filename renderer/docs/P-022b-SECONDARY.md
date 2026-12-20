# P-022b — bounded secondary dielectric transport

Date: 2026-12-21. Scope: the P-022b slice of
`docs/audits-2026-12-20/materials-entities-plan.md`, building on
`renderer/docs/P-022a-OPTICS.md`. No client was launched, stopped, deployed, or GPU-tested for
this change; the live client and instance configuration were not touched.

## 1. What changed

P-022a made primary water/glass/ice hits use the explicit optical class, a real face normal,
exact dielectric Fresnel, a bounded same-medium exit/TIR loop and Beer-Lambert absorption. Its
secondary rays (the primary-reflection ray, the ray after the primary exit, and the opaque
path-tracer's continuation rays) still traced only the opaque `Scene` TLAS, so water/glass in a
mirror reflection or GI bounce was invisible.

`rt_path_trace.hlsl` now has three shared secondary helpers:

* `TraceSecondaryNearest` traces both `Scene` (SOLID/CUTOUT terrain, cutout AnyHit and P-021b
  proxy cubes) and `WaterScene` (layer-2 water/glass/ice family) from the same origin and
  direction. The nearer hit wins; a tie keeps the opaque hit (`water.t < opaque.t`), matching
  the primary selection rule. Both payloads receive the origin footprint for AnyHit LOD.
* `TraceOpaqueSecondaryRadiance` is the opaque/sky background used after a secondary dielectric
  event. It traces only `Scene`, resolves the shared material chain (atlas, per-face tint,
  LabPBR sidecars, proxy cube branch), runs the existing `AddDirect` sun + block-light NEE and
  returns `SkyRadiance(direction)` on a miss. It keeps the existing `TraceRay` flags, so CUTOUT
  AnyHit and the main-TLAS proxy instances remain intact.
* `ShadeDielectricSecondary` resolves one secondary `WaterScene` hit with the P-022a class optics
  (`SelectDielectricOptics`): real normal, IOR, roughness, absorption and maximum thickness.
  Entry uses exact `DielectricFresnel(1 / ior, cosI)`. The reflected branch applies the class
  GGX roughness perturbation and contributes `F * L_reflect`. The transmitted branch refracts
  with Snell, searches `WaterScene` for a same-medium exit with at most
  `RT_PATH_DIELECTRIC_MAX_EXIT` (4) probes, follows TIR faces, refuses a face of another medium
  family, accumulates the inside distance, applies `AbsorbThrough` and contributes
  `(1 - F) * (1 - F_exit) * L_transmit`. Both branches finish in
  `TraceOpaqueSecondaryRadiance`, so a secondary ray resolves at most one new dielectric
  interface and never recurses into another dielectric event.

The three secondary call sites now use `TraceSecondaryNearest`:

1. primary water/glass reflection;
2. primary water/glass transmission after its exit face;
3. the opaque-path GI/specular continuation loop.

On a nearer water-family hit, each calls `ShadeDielectricSecondary`. A GI continuation that hits
the water family adds the Fresnel-weighted radiance to the existing first-lobe indirect bucket
(`indirectDiffuse` or `indirectSpecular`), records the water `t` in the first-continuation
hit-distance alpha and terminates that path, because the helper already traced its opaque/sky
background. An opaque continuation keeps the previous material resolution and next-bounce loop.

## 2. Preserved contracts

* **Primary RR 1.2.1 signals and guides** — the primary opaque `AddDirectPrimary` split and
  guide packing are unchanged. The primary water branch still emits reflected radiance without
  entry `F` in `DirectSpecular.rgb` and transmitted radiance without entry `(1 - F)` in
  `DirectDiffuse.rgb`; the packed direct alphas still carry `(diffuseAlbedo = 1 - F,
  specularF0 = F)`. A secondary dielectric event returns full radiance (both entry factors
  included), so the primary guide is applied once after RR as before. Primary emission remains
  additive and outside the guide-reapplied signals.
* **Physical sky energy** — every secondary reflection, transmission and indirect miss still
  calls the one shared `SkyRadiance()` (including the new opaque-background helper). No sky
  approximation was added.
* **Material and geometry contracts** — atlas base colour, manual trilinear filtering, CUTOUT
  AnyHit/cutoff 0.5, per-face tints, LabPBR t12/t13 sidecars, main-TLAS proxy cubes, and the
  optical-class IOR/Fresnel/TIR math are reused unchanged. `Scene` still uses opaque geometry
  flags for SOLID and the cutout hit group for CUTOUT; the water TLAS keeps its existing opaque
  hit group and descriptors. No rtpso descriptor/flag change was needed.
* **Dry/primary behaviour** — primary opaque shading, primary water/glass shading, shadow rays,
  light-grid NEE and the RR composite layout were not changed. The only primary-branch change
  is that its reflected and post-exit transmitted rays now consult `WaterScene` as well as
  `Scene` and shade a nearer dielectric event.

## 3. Bounded ray budget

The secondary slice is deliberately non-recursive:

| Bound | Value | Where |
|---|---:|---|
| Dielectric interfaces resolved per secondary ray | 1 | `SECONDARY_DIELECTRIC_MAX_ENTRIES` / helper structure |
| Exit/TIR probes per secondary dielectric event | 4 | `RT_PATH_DIELECTRIC_MAX_EXIT` = `SECONDARY_DIELECTRIC_MAX_EXIT_ITERATIONS` |
| TLAS intersection calls in one secondary dielectric event | 8 | 2 dual-TLAS nearest probes + 1 reflected opaque probe + 4 exit/TIR probes + 1 transmitted opaque probe (`SECONDARY_DIELECTRIC_TRACE_CALLS`) |

The CPU `PathTraceBudget::rays_per_pixel_with_secondary_dielectrics()` accounts for the new
calls and the up-to-two opaque NEE vertices per secondary dielectric event. With 2 bounces and
8 block lights it bounds at 58 rays/pixel (vs the 31-ray opaque-only baseline); with 4 bounces
the opaque path bound becomes 67 rays/pixel. The existing `rays_per_pixel()` baseline remains
the opaque-only arithmetic.

## 4. Explicit remaining limits

This is a bounded secondary dielectric slice, not a full medium stack:

* A secondary outgoing ray resolves at most **one** new dielectric interface. After that event,
  its reflected and transmitted branches trace only `Scene`/sky. A reflection of a reflection of
  glass, or a water surface seen only beyond another secondary dielectric interface, is not
  resolved.
* There is no general medium stack across multiple entry/exit events and no stochastic
  transport through transmitted interfaces beyond the single event. Adjacent/overlapping media
  of another family stop the path at the same-family exit check, as in P-022a. A same-family exit
  is not preceded by a full air-gap/volume topology check.
* Non-TIR exit internal reflection is still omitted (the accepted exit multiplies by
  `1 - F_exit`); TIR faces are followed up to the 4-probe cap, and an exhausted loop contributes
  no transmission. There is no rough refraction, dispersion, caustics, scattering/volumetric
  medium, or per-colour stained-glass dye transmission.
* Opaque-background sunlight/block-light NEE does not account for shadowing by a secondary
  water/glass surface; the existing block-average/sidecar material resolution and fallback rules
  are unchanged.
* The blocked/absent medium-table fallback remains the legacy water class. Per-face optical
  class (rather than per-block material rows) and face-level alpha/optical IDs remain future work.
* The synthetic GPU probe was updated in source for the new semantics (GI continuations may now
  hit the water quad, so it requires both indirect hits and misses), but was only compiled, not
  run: this worktree had no GPU lease and the task forbids client/GPU execution. No GPU or live
  visual result is claimed for P-022b.

## 5. CPU coverage added

In `renderer/crates/rt/src/path_trace.rs`:

* `secondary_dielectric_trace_mode_tests_both_tlas_families_and_is_bounded` — nearest-hit
  selection for opaque only, water only, nearer water, nearer opaque, exact tie, non-finite water
  distance, and the hard entry/exit/trace-call bounds.
* `secondary_dielectric_exit_loop_handles_tir_media_and_max_depth` — immediate miss/slab bound,
  TIR followed by a refracted exit, same-family exit validation, Fresnel energy bound and
  Beer-Lambert absorption, blocked other-medium termination, and four-TIR cap exhaustion.
* `secondary_dielectric_source_contract_pins_dual_tlas_and_non_recursive_branches` — shader
  tokens for the three call sites, dual-TLAS nearest trace, opaque-only post-dielectric helper,
  no recursive helper calls, preserved primary guide/transmission tokens, and the bounded exit
  loop.
* `path_trace_budget_is_the_documented_worst_case` — added assertions for the bounded secondary
  budget at 2 bounces/8 lights, no lights, and 4 bounces.

Existing contract tests updated only where the new call sites deliberately changed their
inventory: TraceRay call count 7 → 8, SkyRadiance miss sites 4 → 5 (the new opaque-background
helper), and payload footprint assignments now live in the shared secondary helpers. The
source-contract assertions on every TraceRay call (no `RAY_FLAG_FORCE_OPAQUE`, first-hit
termination, shadow skips closest hit) still run over all 8 sites. The ignored
`path_trace_gpu.rs` probe now requires both positive indirect hit distances (downward GI rays
reaching the water quad) and miss sentinels (upward rays), replacing its primary-only
all-misses expectation.

## 6. Verification performed

Run from `renderer/` with `TEMP=TMP=renderer/target/tmp-test`:

```powershell
cargo fmt --all
cargo test -p redstone-rt --lib --offline
cargo test -p redstone-shaders --offline
cargo test -p redstone-rt --test path_trace_gpu --no-run --offline
cargo check -p redstone-native --offline
```

Results:

* `cargo test -p redstone-rt --lib --offline` — 202 passed, 0 failed, 1 ignored (the existing
  dxcompiler smoke test). The shader artifact build compiled `rt_path_trace.hlsl` as part of the
  dependency build.
* `cargo test -p redstone-shaders --offline` — 27 lib + 12 catalog + 8 parity + 1 doctest passed,
  0 failed.
* `cargo test -p redstone-rt --test path_trace_gpu --no-run --offline` — compiled the ignored
  GPU probe and the CPU analytic tests in that integration target. A default (non-ignored) run of
  that target also passed its 3 CPU analytic tests and left its 3 GPU probes ignored.
* `cargo check -p redstone-native --offline` — passed.

No GPU probe, client, benchmark, or visual evidence was produced.
