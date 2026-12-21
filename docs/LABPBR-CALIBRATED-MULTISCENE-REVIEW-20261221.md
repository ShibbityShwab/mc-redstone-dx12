# Calibrated RedstonePBR pack — full 29-shot cloud-pinned showcase review (2026-12-21)

Status: **NOT promotable. Severe texture/pattern mismatches appear across sky-build scenes
and persist with additive emission fully disabled.** The 1/32 alpha calibration fixed the
Atrium hero clipping spike, but multi-scene review uncovered a deeper material/atlas
problem. Pack removed, options restored; no defaults changed.

Evidence: `docs/evidence/labpbr-calibrated-multiscene-20261221/` (six calibrated-pack JSONLs,
six paired contact sheets control-left / calibrated-pack-right, three packzero diagnostic
JSONLs, two packzero PNGs, `summary.json`); calibrated artifact
`docs/evidence/labpbr-pack-calibration-20261221/RedstonePBR-1.0.0-em1_32.zip` (`fb20e6c4…`).

## Setup and aggregate metrics

Calibrated pack installed alone in the factory instance (`resourcePacks:["file/RedstonePBR-
1.0.0-em1_32.zip"]`), serial cloud-pinned showcase, all-on 2560×1440, **default emission scale
1.0** (no env). Compared against `pinned-20261221-*` no-pack control (same cloud-pinned
harness, current build).

- **Both arms: 29/29 captures OK, 29/29 `warnings=[]`.**
- MAE mean **8.55/255** across 29 shots (min 0.79 on a near-identical static shot, max 25.44
  on moving shots; static Atrium hero 1.81).
- Mean shot luma 109.69 → 109.87; p99 220.48 → 221.20; luma≥220 2.627% → 2.782%.
- Mean all≥245 **0.0111% → 0.0075%** (max pack shot 0.1012%); dark<8 mean 0.423% → 0.107%
  (max pack shot 1.4006%). No global white-clipping explosion, so aggregate numbers look
  benign — the failure is local/wrong content.
- Per-scene mean fps (one-pass context only, not controlled perf): Atrium 45.4, Forge 43.3,
  Horde 51.0, Foundry 58.2, Cavern 56.2, Vista 52.9; GPU-frame mean 14.9–21.7 ms.

## Visual findings from all six paired sheets

- **Atrium:** mostly plausible packed normal-map relief and glow at hero; extra cyan tile
  patterns appear on stained glass/window panes and rose-window surfaces, magenta/teal
  patterns on side glass; reflection closeup shows the same. Less acceptable than the
  single hero suggested.
- **Forge:** cyan speckled tile strips appear on floors/conduits and side windows where
  control shows plain/dark material; some floor trim around the soul-anvil area changes.
- **Horde:** closest to control; no large new pattern artifacts noticed at contact-sheet scale.
- **Foundry:** colored blocks/wall fixtures on right side and in test rows change to purple/
  teal patterned materials not present in control; pan/closeup views show altered palette.
- **Cavern (severe):** dark_prismarine floor renders as a bright cyan prismarine-bricks tile
  pattern; prismarine-bricks surfaces/bands and ceiling sections display a purple
  glyph-like (amethyst-like) pattern; overall palette/geometry understanding is wrong.
- **Vista (severe):** the dark center path renders bright white; nearby blocks show raised
  normal patterns; scene palette no longer faithful.

## Emission-zero diagnostic

Re-ran **Forge, Cavern, Vista** with the same calibrated pack and
`DX12_PT_PRIMARY_EMISSION_SCALE=0` (additive emission fully disabled):

- All captures OK, warnings empty; mechanism log still shows calibrated pack loaded
  (`sprites=3976 labpbr_s=1322/n=1322 flags=3 size=4096² _s.emissiveTexels=60851`) and
  `primary emission scale=0.0`.
- **Cavern and Vista artifacts persist unchanged in kind:** Cavern floor is still bright cyan
  tiles, purple glyph-like patterns still cover surfaces; Vista center path is still white.
  Therefore these are **not additive emission** and cannot be fixed by alpha calibration.
- Packzero vs no-pack control MAE is large on static/moving Cavern (10.1–20.5) and Vista
  shots (up to 20.1); packzero vs pack differs mainly where emission added patterns
  (e.g. Cavern pan 14.8, Vista pan 17.1), so emission adds further distortion on top.

## Interpretation / next slice

- Inspecting zip base textures directly shows plausible vanilla-style files: e.g.
  `dark_prismarine.png` mean RGB `[51.9,91.6,75.9]` dark green, `prismarine_bricks.png`
  `[99.2,171.6,158.4]` cyan, `amethyst_block`-like purple, `black_concrete.png` `[8.4,10.4,15.4]`
  dark. Yet at runtime dark_prismarine appears with the cyan prismarine-bricks pattern and
  other surfaces pick up purple patterns. This strongly suggests a **texture/sprite mapping
  mismatch in the native renderer's resource-pack terrain atlas** (block face → sprite UV
  lookup changes when atlas layout/dimensions change with a resource pack), or the pack's
  base assets do not actually match their declared vanilla names. It must be isolated before
  any pack/emission work continues.
- Suggested isolation: inspect block face → atlas sprite/UV mapping with a tiny resource pack
  that overrides only one block texture (or make the pack sidecars-only with no base PNG
  overrides); compare vanilla vs packed atlas dimensions/layout and native terrain sample
  coordinates. A pack containing only `_s`/`_n` sidecars would separate base-texture mapping
  from PBR sidecar mapping.
- **Do not promote or broadly test the calibrated pack as-is.** The round-11 Atrium hero win
  stands only for that hero/pose; multi-scene fidelity is currently unacceptable. Original
  pack remains in ignored `.eval/packs/`; calibrated copy archived as evidence, removed from
  the factory instance; `resourcePacks:[]` restored.
