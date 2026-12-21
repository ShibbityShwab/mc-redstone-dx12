# LabPBR channel decode — measured status and remaining gaps (round 44)

Scope: canonical RedstonePBR 1.1.0 `noenv-v3` pack on final hardened main (jar
`58698790…`). This is a code-level audit of what the path tracer actually consumes, not a
claim of full LabPBR 1.3 compliance.

## Consumed (verified in code and exercised by clean visuals)

- `_s.R` perceptual smoothness → roughness `clamp((1-R)^2, 0.04, 1)` per texel
  (`rt_path_trace.hlsl` `SampleLabPbrSidecars` ~L1049–L1051), with roughness floor from
  `SurfaceParams.y`.
- `_s.G` dielectric F0 scaled 0..8%; bytes ≥230 treated as LabPBR metal id / custom-metal
  path with albedo-tinted F0 and diffuse removal (~L1052–L1064, L1154–L1165).
- `_s.A` emissive 1..254 → linear albedo * alpha * 4.0; 255 ignored sentinel; derived t14
  emissive atlas preferred when bound (~L1065–L1077, L1166–L1168). Canonical calibration
  scales alpha by 1/32 for block/LabPBR sidecars; `particle/sga_s.png` untouched.
- `_n.RG` normal XY with reconstructed Z; blue is material AO, not a normal component;
  normal perturbation blended up to35% and only accepted in the geometric hemisphere
  (~L1084–L1103, L1170–L1182). Cube-face tangent basis sign-corrected for Minecraft UVs.
- Block-atlas per-texel albedo/UV and per-block fallback roughness/metal/emission remain in
  the chain (`LoadMaterial` → `ResolveAtlasAlbedo` → `ApplyLabPbrTextures`).

## Decoded but NOT shaded (unused fields)

- `_s.B` porosity/subsurface: `LabPbrTexel.porosity` is filled only for `B ≤ 64/255`
  (`saturate(B*255/64)`); values `>64/255` (declared subsurface scattering) are dropped to
  zero (~L1078–L1079). Grep of `rt_path_trace.hlsl` shows `.porosity` appears only in the
  struct declaration, initialization and that assignment — **no shading term consumes it**.
  No porosity darkening, no SSS transmission/diffusion approximation is applied.
- `_n.B` material AO: `LabPbrTexel.ao = saturate(n.b)` is filled (~L1100), but `.ao`
  appears only in struct declaration/init/assignment — **no lighting term consumes it**.
  Sun visibility/RT occlusion are unaffected by authored material AO.
- **Height/parallax:** `_n.A` is not decoded into a height field; there is no parallax
  offset mapping. Only normal-map XY relief is applied (35% blend).
- **Emissive validation:** per-texel emission is visually exercised through clean pack
  renders and control comparisons (all≥245 mean matches control), but no dedicated LabPBR
  probe sweep of raw R/G/B/A channels was run in rounds 32–43; probe mode
  (`DX12_PT_LABPBR_DEBUG`) exists but remains diagnostic-only.
- **Sidecar coverage:** helper reported specularPngs1322, relocatedSidecars2644; canonical
  full29 logs `sprites=1332 labpbr_s=0 labpbr_n=0` on vanilla live profile (expected with no
  pack). Pack-arm evidence confirms emission normalization/visuals; per-channel decode
  correctness beyond normal/relief/emission remains unproven by isolation test.

## Implication for parity

RedstonePBR visuals are clean and faithful versus control on the full showcase (MAE mean5.17,
static heroes0.69–1.19, all≥245 mean0.0082→0.0082%), but the pack is currently shaded as a
normal/roughness/metal/emission material set. Porosity/SSS and authored AO require new
path-tracer shading terms and GPU A/B validation; height mapping requires texture-space
offset/shadow support. Those remain **open material-completeness gaps**, not regressions.

## Round 45 — pack channel distribution (offline measurement)

Measured all canonical `noenv-v3` sidecars with Pillow/numpy (0 decode failures; ZIP
preserved): **1323 `_n` and 1323 `_s` sidecars**, 552,000 pixels each. Full stats saved in
`docs/evidence/pr110-pack-test-20261222/summary.json` key
`labpbr_channel_distribution_round45`.

### Normal-map B material AO (decoded, currently unused)

| Metric | Value |
|---|---|
| pixel AO mean | 0.9594 |
| min / p1 / p10 / p50 | 0.0 / 0.6549 / 0.8471 / 1.0 |
| pixels <0.99 | 34.08% |
| pixels <0.80 | 6.37% |
| pixels ≤0.50 | 0.01% |
| per-block sidecar mean min / median / max | 0.141 / 0.955 / 1.0 |
| block sidecars with mean <0.90 / <0.75 | 76 / 1 of 1323 |

Darkest sidecars: `sga_n.png` 0.141 (particle; must not be mapped onto terrain),
`bee_nest_top_n` 0.834, `bee_nest_bottom_n` 0.835, `chiseled_nether_bricks_n` 0.846,
`chiseled_stone_bricks_n` 0.848, `resin_bricks_n` 0.856, `red_nether_bricks_n` 0.857,
`chiseled_tuff_bricks_n` 0.865. A straightforward diffuse-AO multiply would be modest on
average (~4% mean attenuation) but visible in crevices and on 76/1323 block sidecars; it
needs GPU A/B and must exclude the particle sidecar from terrain lookup.

### Specular B porosity / subsurface

| Metric | Value |
|---|---|
| pixels with B≤64 (porosity domain) | 82.49% |
| pixels with B>64 (SSS domain, currently dropped) | **17.51%** (96,661 px) |
| B byte mean / p50 / p90 | 28.65 / 6 / 113 |

Porosity/SSS is not a niche slice of this pack: over one sixth of specular texels carry an
SSS code that the current decode turns into `porosity=0`. Any future SSS approximation must
bring a shading term and separate validation; simply remapping B to porosity would
misclassify those texels.
