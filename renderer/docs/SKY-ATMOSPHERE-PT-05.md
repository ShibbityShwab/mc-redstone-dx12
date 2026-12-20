# PT-05 — shared sky/atmosphere radiance in the path tracer (2026-12-20)

Status: **implemented and CPU-verified; GPU probe and client run NOT executed** (the live client
PID 26724 was left untouched and no GPU lease was taken). Branch `redstone-render`, base HEAD
`3cc0603`.

## What changed

| File | Change |
|---|---|
| `renderer/crates/shaders/hlsl/rt_path_trace.hlsl` | Replaced the two-colour `SkyRadiance()` with the shared Rayleigh/Mie atmosphere. Added `SkyAtmosphere`, `SkySunDiskRadiance`, `SunIrradiance`, `SkyHash13`. Primary sky misses now write the same `SkyRadiance()` into `OutDirectDiffuse.rgb` with alpha 0. |
| `renderer/crates/rt/src/path_trace.rs` | CPU oracle `sky_radiance` / `sky_atmosphere` / `sky_sun_disk_radiance` / `sky_sun_irradiance` / `sky_sun_cone_solid_angle`, model constants, and unit + source-contract tests. |
| `renderer/crates/rt/tests/path_trace_gpu.rs` | Ignored GPU probe updated: sky pixels are now "alpha 0 in all four signals, indirect/specular zero, `DirectDiffuse.rgb` equals the CPU oracle clamped to the firefly clamp", instead of "all four signals exactly zero". |
| `renderer/docs/SKY-ATMOSPHERE-PT-05.md` | This note. |

No Java, native state, accel/scene, rtpso, other shader or `Cargo.lock` edits. The
`PathTraceConstants` cbuffer layout is unchanged (18 float4 rows, 288 bytes); no new uniforms.

## Model

Ported from `SKY_REPLACE_PS` in `Dx12RtShadowDriver.java` (read-only reference):

* spherical exponential atmosphere: `Rg = 6360 km`, `Ra = 6420 km`, `Hr = 8 km`, `Hm = 1.2 km`;
* Rayleigh phase `3/(16π)(1+μ²)` with per-channel `βR = (5.802, 13.558, 33.1)e-6 * 0.06`;
* Mie Henyey-Greenstein `g = 0.76` phase with `βM = 21e-6 * 0.05`;
* 12 view samples × 4 sun-path samples, planet-shadowed sun samples skipped, Beer-Lambert
  transmittance on both legs (`exp(-(βR·sR + βM·sM))`);
* constant multiple-scattering fill `MS = 0.06` added to both phase terms;
* `SUN_E = 20.0` calibrated to `SunDirection.w = 4.0` (the Java path-trace value);
* art-directed day gradient, warm twilight band, forward glow `(1, 0.55, 0.25)·μ^400·0.8`,
  and night fade to `(0.004, 0.008, 0.018)` plus a `hash13(floor(dir·420))^90 · 1.2` star field
  (`night = saturate((-sunY - 0.06) / 0.10)`, matching `SKY_REPLACE_PS`).

### Cbuffer mapping (no offset changes)

| Field | Use |
|---|---|
| `SkyZenith.rgb`, `SkyZenith.w` | zenith linear colour and strength of the art-directed day gradient |
| `SkyHorizon.rgb`, `SkyHorizon.w` | horizon linear colour and strength of the art-directed day gradient |
| `SunDirection.xyz` | unit vector toward the sun (elevation drives day/twilight/night) |
| `SunDirection.w` | relative sun strength; `saturate(w / 4.0)` scales the physical atmosphere and art terms |
| `SunColor.rgb` | sun colour for NEE and the visible disk |
| `SunColor.w` | `cos(cone half-angle)`; also the angular radius of the visible disk |
| `CameraPos.y` | camera altitude added to `Rg` as the ray origin |

The day gradient is `lerp(SkyHorizon.rgb·w, SkyZenith.rgb·w, saturate(dir.y)) ·
(0.55 + 0.45·dir.y²) · saturate(sunY·3 + 0.20) · relativeSun`; it replaces the old
`up = dir.y·0.5+0.5; w = up²; lerp(horizon·w, zenith·w, w)` two-colour lerp. With the Java
defaults (`sky = (0.45, 0.55, 0.72)·0.60`, horizon `≈ (0.5375, 0.625, 0.7544)·0.45`) the zenith
term is `≈ (0.27, 0.33, 0.43)`, the same order as the old zenith colour, so the secondary-lighting
energy does not jump by an order of magnitude.

### Physical assumptions and what is NOT radiometry

Inherited from `SKY_REPLACE_PS` and deliberately art-directed:

1. **Scaled extinction.** Rayleigh and Mie coefficients are scaled to 0.06× and 0.05× of their
   physical values. The comment in `SKY_REPLACE_PS` is explicit: unscaled coefficients turn the
   whole daytime horizon orange because full multiple scattering is missing. The model is
   therefore a *look-calibrated* atmosphere, not a radiometric one.
2. **Constant multiple-scattering fill.** `MS = 0.06` is a flat additive fraction of each
   scattering coefficient, not a second-order transport solve (no MS chroma/altitude dependence).
3. **No clouds, ozone, airglow, ground albedo or weather.** Clouds/moon/weather need new uniforms
   and Java world-state plumbing (outside this write scope; see "Remaining work").
4. **Twilight, glow and stars are look terms.** They are not derived from the atmosphere
   integral; the star hash is evaluated per ray direction and is deterministic for a fixed view.
5. **Sun disk energy is anchored to NEE.** `AddDirect()` samples the sun cone uniformly in solid
   angle with `SunColor.rgb · max(SunDirection.w, 0)` as the perpendicular irradiance `E`.
   The visible disk uses `L_disk = E / (π · sin²A)`, where `A = acos(SunColor.w)` is the cone
   half-angle. The projected solid angle of the cone is `∫_cone cosθ dω = π sin²A`, so the disk
   carries exactly the NEE irradiance. The disk edge is a hard step at the cone boundary, so
   its solid angle equals the NEE cone's. Primary sky pixels see the disk; secondary
   BSDF-sampled rays that land on the disk add the same radiance. NEE and BSDF sampling are two
   independent Monte-Carlo estimators of the same sun integral, so summing them is unbiased,
   not a double count; the NEE term carries the low-variance energy and the BSDF hit is bounded
   by the existing firefly clamp. The glow `(1, 0.55, 0.25)·μ^400·0.8` is sky radiance only:
   NEE never samples it.
6. **Disk clamp.** `L_disk` is clamped per channel to `SKY_SUN_DISK_MAX = 60000` (below the
   RGBA16F finite ceiling). The shipped 0.267° cone at sun strength 4.0 yields ≈ 58.6k, just
   under the clamp. For user-configured sub-0.1° cones `E/(π sin²A)` exceeds the clamp, so the
   disk's energy is below the NEE cone's — a deliberate finiteness guard, not a claim of exact
   consistency at those settings. The disk also fades with `saturate(sunY·20 + 0.5)` at the
   horizon (art-directed, from `SKY_REPLACE_PS`), so the energy identity is exact only while
   the sun is well above the horizon.
7. **Scattering phase and Mie asymmetry** are those of `SKY_REPLACE_PS`; no polarization, no
   wavelength-dependent Mie.

## One radiance field for every miss

`SkyRadiance(dir)` is called at four sites (covering primary and every secondary lookup) and
nowhere else:

1. **Primary sky** (`PathTraceRayGen`, no opaque/water/entity hit): the value is clamped to the
   firefly clamp and written to `OutDirectDiffuse.rgb`; all four alphas stay 0 and the other
   three signals stay zero.
2. **Dielectric reflection miss**: `float3 radiance = SkyRadiance(R);`
3. **Dielectric transmission/exit miss**: `radiance = SkyRadiance(exitDirection);`
4. **Indirect continuation escape** (indirect diffuse and indirect specular, chosen by the first
   scattering lobe): `throughput * SkyRadiance(L)`.

NEE (item 5 above) is the radiometric definition of the disk; it does not add a separate sky
sample, so there is no hidden sixth lookup.

### Primary-background output contract and integration caveat

Primary sky pixels use `OutDirectDiffuse.rgb` as the background slot with **alpha 0** and the
indirect/specular signals zero:

```
OutDirectDiffuse[pix]  = float4(min(max(SkyRadiance(primary), 0), firefly), 0.0);
OutIndirectDiffuse[pix]  = 0;
OutDirectSpecular[pix]   = 0;
OutIndirectSpecular[pix] = 0;
```

* The current Java preview composite computes `coverage = saturate(DirectDiffuse.a)`, so sky
  pixels remain uncovered: `lerp(sceneLinear, outColor, 0)` keeps the carrier sky on screen and
  the three other signals do not affect the gain/tint.  **No visible-sky change is delivered by
  this patch alone**; the primary value is now available in the signal for a background consumer
  (PT-08) instead of being zero.
* Any background consumer must add `DirectDiffuse.rgb` **without** an albedo/first-bounce
  reapply (it is environment radiance, not a surface signal). RR should treat alpha 0 as
  uncovered, but that has not been GPU-verified here: the RR dispatch consumes these four
  targets, and whether its four-signal input path ignores the non-zero `DirectDiffuse.rgb` of
  an alpha-0 pixel is the main thing to check when the ignored GPU probe is next run.
* The GPU probe (`path_trace_gpu.rs::path_trace_signals_cover_the_synthetic_scene`, `#[ignore]`)
  was updated to compare every primary sky pixel against `path_trace::sky_radiance(&constants,
  primary)` (firefly-clamped, 5e-3 relative + 1e-3 absolute tolerance for HLSL vs Rust
  transcendental differences). It was **not run** in this task.

## CPU oracle

`renderer/crates/rt/src/path_trace.rs`:

* `SKY_RG`, `SKY_RA`, `SKY_HR`, `SKY_HM`, `SKY_BETA_R`, `SKY_BETA_M`, `SKY_SUN_E`,
  `SKY_MULTIPLE_SCATTERING`, `SKY_MIE_G`, `SKY_VIEW_SAMPLES`, `SKY_SUN_SAMPLES`,
  `SKY_SUN_DISK_MAX`, `SKY_RELATIVE_SUN_STRENGTH` — the constants mirrored from the HLSL;
* `sky_atmosphere(origin, dir, sun)` — 1:1 mirror of `SkyAtmosphere`;
* `sky_radiance(&PathTraceConstants, dir)` — mirror of the whole `SkyRadiance`, including the
  art gradient, disk, glow, twilight and night terms;
* `sky_sun_irradiance`, `sky_sun_disk_radiance`, `sky_sun_cone_solid_angle` — analytic helpers
  used by the energy test and by the GPU probe.

Unit tests (`cargo test -p redstone-rt --lib --offline`):

* `sky_model_source_contract_is_shared_by_primary_and_every_secondary_lookup` — shader tokens,
  constants, all four call sites; rejects the old two-colour lerp; counts exactly four
  `SkyRadiance(` call sites outside the definition.
* `sky_day_zenith_and_horizon_are_finite_positive_and_daylight_blue` — day zenith/horizon/lower
  directions finite positive, zenith blue-dominant and not dark, horizon lit, 384-block altitude
  change bounded.
* `sky_sun_disk_matches_the_nee_cone_energy_and_stays_bounded` — cone solid angle
  `2π(1-cosA) ≈ π sin²A`; disk × projected solid angle equals NEE irradiance per channel within
  1e-4; sun-direction pixel adds the disk; default strength under the clamp; extreme cosines
  (`-1, 0, 1e-9, 0.5, 0.999999, 1`) finite, non-negative and bounded; zero sun strength leaves
  no day sky.
* `sky_night_is_dark_with_bounded_star_peaks` — hemisphere irradiance quadrature (exact in
  `d(cosθ)dφ`): day energy finite, positive, bounded; night energy finite and >10× darker; night
  mean luminance < 0.05; star peaks ≤ 1.3; below-horizon directions finite and dark.

## Remaining work (outside this write scope)

* Java `Dx12PathTracePass` → linear-HDR background buffer path so sky pixels use the new
  `DirectDiffuse.rgb` and bypass the carrier/`diffuseGain`/`tint` (PT-08).
* Feed world time/weather into `SunDirection`/`SunColor`/sky strength instead of the current
  hardcoded `(0.45, 0.55, 0.72)·0.60`, `(1, 0.96, 0.92)·4.0`, `sun_angle` (PT-05 uniform
  plumbing; no new cbuffer slots were added here).
* Cloud layer (procedural slab/noise, sun transmittance, visible in primary/reflection/secondary)
  and moon: not implemented. `SkyZenith`/`SkyHorizon` are still tuned for a cloudless look.
* MIS between sun NEE and BSDF-sampled disk hits: not added; the two are independent unbiased
  estimators while unclamped, with the firefly clamp bounded.
* Run the ignored GPU probe and a fixed-pose client capture to confirm (a) shader-vs-oracle
  agreement, (b) RR handling of non-zero `DirectDiffuse.rgb` at alpha 0, and (c) the expected
  brightness/settlement shift in indirect lighting from the new environment.
