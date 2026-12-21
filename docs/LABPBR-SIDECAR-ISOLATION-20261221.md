# LabPBR sidecar isolation — `_s/_n` maps displayed as base albedo (2026-12-21)

Status: **root cause narrowed sharply with sidecar-only diagnostics; not yet fixed.** Base
texture overrides, additive emission, and `rtx_lights` are ruled out. The artifacts occur
with a pack containing only `_s.png` / `_n.png` sidecars and zero base PNGs, at emission
scale 0 — sidecar textures themselves are being sampled/displayed as block surface colour.

Evidence: `docs/evidence/labpbr-sidecar-isolation-20261221/` (four JSONLs, three Cavern hero
PNGs, sidecar texture preview, summary). Related negative full-pack review:
`docs/LABPBR-CALIBRATED-MULTISCENE-REVIEW-20261221.md`.

## Sidecar-only pack

Created `.eval/packs/RedstonePBR-1.0.0-sidecars.zip` (`27af7d2c97ba63f5…`, 2,388,542 B):
`pack.mcmeta` + **2,644 sidecar PNGs** (1,322 `_s.png` + 1,322 `_n.png`), **zero base
textures**. Installed alone in the factory instance; Atrium/Cavern/Vista control remains
`pinned-20261221` no-pack cloud-pinned all-on.

Startup mechanism log with sidecar-only pack:
`path-trace LabPBR sidecar atlases: sprites=3976 labpbr_s=1322 labpbr_n=1322 decodeFail=0
flags=3 size=4096x4096 _s.emissiveTexels=60851 _s.alpha255=0 ...`.
Vanilla/no-pack is `sprites=1332`. Note **3976 = 1332 vanilla + 2644 sidecars**: the
stitched `TextureAtlas.sprites` list includes every sidecar PNG as if it were a sprite.

## Experiments on Cavern hero (control luma 97.4, p99 207.4)

| Arm | Pack contents | Env / flags | Hero luma / p99 | MAE vs control | Result |
|---|---|---|---:|---:|---|
| Control | none | all-on | 97.4 / 207.4 | — | vanilla palette, no glyph patterns |
| Full calibrated pack | base + sidecars | emission1.0 | 93.5 / 206.4 | 10.06 | severe cyan/purple patterns |
| Sidecar-only | **sidecars only** | emission1.0 | 93.5 / 206.4 | 10.32 | **same patterns; MAE vs full pack 0.94** |
| Sidecar-only | sidecars only | **emission0** | 93.4 / 206.4 | **9.95** (>10% channels 20.39%) | **patterns persist** |
| Sidecar-only | sidecars only | emission0 + **rtx_lights=0** | 102.8 / 207.4 | 11.64 | **patterns persist** (lighting hue changes) |
| Sidecar-only | sidecars only | **rt_path_trace=0** (legacy chain) | 92.2 / 207.4 | 15.33 | **patterns persist**; no path-trace LabPBR atlas log |

- Sidecar-only Cavern/Vista at default emission produces images nearly identical to the full
  calibrated pack (hero MAE 0.94; other static shots 0.75–1.13). Therefore pack base texture
  overrides are **not** the cause. (Earlier speculation that pack base PNGs were wrong is
  retracted.)
- Disabling additive primary emission does **not** remove the patterns; disabling
  `rtx_lights` changes lighting colour/brightness but the patterned maps remain. It is a
  texture-sampling/albedo-path problem, not emission or local-light colour.
- Disabling the path-trace pass entirely (`rt_path_trace=0`, legacy hybrid chain) also leaves
  the cyan/purple patterns in the rendered carrier, with no path-trace LabPBR atlas log. The
  path-trace composite/sidecar-atlas pass is therefore **not the sole cause**; the defect is
  in the base raster/carrier texture sampling or D3D12 backend atlas handling once sidecar
  PNGs are present in the resource pack/atlas.
- Sidecar texel colours explain the visuals: e.g. `dark_prismarine_s.png` mean RGB
  `[71.0,128.0,9.0]` green, `dark_prismarine_n.png` `[128.0,127.9,236.0]` purple/blue,
  `amethyst_block_s.png` `[146,175,113]`, `amethyst_block_n.png` `[128.0,128.0,246.3]`.
  The rendered Cavern floor/wall patterns are cyan/green specular-looking tiles and
  purple/blue normal-map-looking glyphs — i.e. `_s/_n` texels shown as surface albedo.

## Interpretation / fix direction

- The block albedo path is drawing from the combined sprite set / sidecar atlases even when
  path trace is off. Since vanilla (no sidecars) is correct, introducing `_s/_n` PNGs into
  the stitched block atlas (1332→3976 sprites) shifts or contaminates the base
  block-face → sprite/UV mapping in the D3D12 backend/raster path.
- The sidecars are consumed by `LabPbrAtlasLoader` via the `TextureAtlas.sprites` list; that
  list already includes sidecar entries. Candidate defects to inspect next:
  1. native/D3D12 terrain/raster texturing using the combined sprite ordinal or atlas image while
     Minecraft's baked quad UVs / base-only sprite indices refer to the base set;
  2. sidecar atlas texture binding / SRV slot aliasing the base albedo atlas at 4096² with
     sidecars present;
  3. Java material/atlas handoff selecting a sidecar resource for blocks whose names end in
     `_n`/`_s` in the combined list.
- Concrete regression test to add after fix: sidecar-only pack at emission0 on Cavern must
  match no-pack control in base palette (allowing only PBR shading differences if enabled),
  with atlas `sprites` count / base-sprite mapping logged separately for base vs sidecar;
  test both `rt_path_trace=1` and `rt_path_trace=0`.
- Until fixed, **do not enable pack base+sidecar textures for evaluation or promotion**;
  vanilla default remains unaffected (no sidecars → flags0, sprites1332).

Factory test pack removed; `options.txt` restored `resourcePacks:[]`, clouds true/128.
