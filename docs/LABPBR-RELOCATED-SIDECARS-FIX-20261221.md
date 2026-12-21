# LabPBR sidecar atlas contamination — relocated sidecar tree fix (2026-12-21)

Status: **fix implemented in Java loader + calibrated pack relocated; runtime verified on
Cavern/Vista.** Sidecar PNGs under `textures/block/` were stitched as block sprites and could
be drawn as base albedo. Moving sidecars to `textures/labpbr/block/` keeps them out of the
block atlas while the loader still loads them as per-texel PBR data. No shipped defaults
changed; pack remains a candidate, not promoted.

## Root cause / fix

- Vanilla no-pack block atlas: `sprites=1332`. With sidecar PNGs co-located under
  `textures/block/`: `sprites=3976` (1332 base + 2644 `_s/_n`), and green `_s` / purple `_n`
  textures appeared as block surface albedo even at emission0, `rtx_lights=0`,
  `rt_path_trace=0`, and `lod_enabled=0`.
- **Java change (`java-mod/.../LabPbrAtlasLoader.java`):** added `sidecarResource(...)`,
  which first resolves relocated sidecars at
  `assets/<ns>/textures/labpbr/<sprite-path>_s.png|_n.png`, then falls back to the legacy
  co-located `textures/<sprite-path>_s.png|_n.png` path for backward compatibility.
  Legacy packs still load but must be relocated to avoid atlas contamination.
- **Pack relocation:** `eval/labpbr_pack_calibrate.py --relocate-sidecars` (also used for the
  calibrated artifact) moves only `_s/_n` PNGs from `/textures/block/` to
  `/textures/labpbr/block/`; base textures and other entries are unchanged. New unit test
  `test_relocate_moves_only_sidecars_to_safe_tree`; Java test
  `LabPbrAtlasLoaderTest.relocatedSidecarTreeIsPreferredAndLegacyPathStillFallsBack`.
- Relocated full calibrated candidate:
  `RedstonePBR-1.0.0-em1_32-relocated.zip`, 8,200,262 B, SHA-256
  `6cff27163e6e35155f3a32da4c2bd94fb59e74cd30de3e2f76d4a6e192bbbc9f` (2,644 sidecars moved;
  base PNGs unchanged; alpha calibrated 1/32 as before).

## Runtime verification (new jar, factory instance)

Mechanism log with relocated full pack:
`sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048
_s.emissiveTexels=60851 _s.alpha255=0 uvOriginPadded=1332 uvOriginPadMax=16px uvPadExtruded=5517312`.
`sprites` is back to the vanilla **1332** (not 3976) while all 1322 `_s` + 1322 `_n` sidecars
still load and bind; **2048²** atlas follows the base block atlas.

### Sidecar-only relocated pack (Cavern hero, emission0)

luma 97.4, p99 207.4, **MAE 0.86/255 vs no-pack control** (control luma97.4/p99207.4);
no patterns, palette correct.

### Full relocated calibrated pack, default emission scale 1.0 (cloud-pinned all-on)

| Scene / shot | Control luma | Relocated pack luma | MAE vs control | Old mislocated pack MAE |
|---|---:|---:|---:|---:|
| Cavern hero | 97.4 | 97.4 | **1.06** | 10.06 |
| Cavern reflection-low | 85.9 | 86.0 | **0.70** | 15.58 |
| Cavern tunnel-exposure | 78.9 | 79.0 | **0.77** | 15.19 |
| Cavern prism-glide | 96.5 | 96.5 | 7.95 (moving) | 9.57 |
| Cavern pan-moving | 84.0 | 84.4 | 3.10 (moving) | 16.17 |
| Vista avenue-glide | 178.4 | 178.7 | 5.66 (moving) | 8.98 |
| Vista colossal-rings static | 185.6 | 185.8 | **1.06** | 2.26 |
| Vista moving-pan-fg | 171.9 | 174.1 | 26.17 (moving timing confound) | 25.44 |
| Vista wing-waterfall | 162.1 | 162.1 | **0.65** | 0.78 |

All runs: capture OK, `warnings=[]`. Static shots now agree with control within
0.65–1.06/255 MAE; moving pan shots differ mainly from pose/crowd/frame timing (Vista pan
MAE is high in both old and new pack runs and is not a clean texture-difference sample).
Visual review of relocated Cavern hero: dark green dark_prismarine floor, blue glass/ice
dome, dark deepslate walls, clean palette and normal-map relief; no cyan tiles or purple
glyph patterns.

Evidence: `docs/evidence/labpbr-relocated-pack-fix-20261221/` (relocated zip, relocated
sidecar-only/full JSONLs + PNGs, summary). Test pack removed from factory instance and
options restored `resourcePacks:[]`. Calibrated/relocated pack remains a candidate for full
six-scene review and owner decision; shipped default unchanged.

## Build / gates

- Isolated Java build worker `lead-r15`: **BUILD SUCCESSFUL** (196 tests including new
  relocated/legacy sidecar lookup test); eval suite **124 tests, 1 skipped, PASS**.
- Factory unit `RUN-20261222-003809-5402e8` **PASS** (23 steps); smoke
  `RUN-20261222-003900-1bc109` **PASS** (10 checks; 209.9 fps −1.5%, masks .305/.301).
