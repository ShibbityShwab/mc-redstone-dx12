# Relocated calibrated RedstonePBR pack — full 29-shot cloud-pinned showcase (2026-12-21)

Status: **relocation fix validated across all six scenes; calibrated relocated pack is now
a viable owner-review candidate (not promoted, no default change).** Every prior texture
mismatch is gone; both pack and control arms have clean captures and empty warnings.

Evidence: `docs/evidence/labpbr-relocated-multiscene-20261221/` (six relocated-pack JSONLs,
six paired contact sheets control-left / relocated-calibrated-pack-right, paired-report,
summary). Mechanism fix/evidence: `docs/LABPBR-RELOCATED-SIDECARS-FIX-20261221.md`,
`docs/evidence/labpbr-relocated-pack-fix-20261221/`.

## Setup

- Pack `RedstonePBR-1.0.0-em1_32-relocated.zip` (SHA-256 `6cff2716…`, 8,200,262 B): base
  textures unchanged, `_s/_n` sidecars relocated to `textures/labpbr/block/`, alpha calibrated
  1/32. Installed alone in factory instance; default renderer emission scale 1.0 (no env).
- Serial cloud-pinned showcase, all-on 2560×1440, current jar with relocated-sidecar loader
  (`5ae536f`), versus `pinned-20261221` no-pack cloud-pinned control.
- Mechanism log: `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3
  size=2048x2048 _s.emissiveTexels=60851 _s.alpha255=0 uvOriginPadded=1332
  uvOriginPadMax=16px uvPadExtruded=5517312` — vanilla sprite count/atlas size, all
  sidecars still loaded and bound.
- **Both arms: 29/29 captures OK, 29/29 `warnings=[]`.**

## Aggregate (29 shots)

| Metric | No-pack control | Relocated calibrated pack | Old mislocated calibrated pack |
|---|---:|---:|---:|
| MAE mean / min / max | — | **5.39 / 0.38 / 26.02** | 8.55 / 0.79 / 25.44 |
| Mean shot luma | 109.69 | 109.88 | 109.87 |
| Mean p99 | 220.48 | 220.61 | 221.20 |
| Mean luma≥220 | 2.627% | 2.664% | 2.782% |
| Mean all≥245 (max shot) | 0.0111% | 0.0123% (0.1321%) | 0.0075% (0.1012%) |
| Mean dark<8 (max shot) | 0.423% | 0.364% (3.010%) | 0.107% (1.401%) |

Per-scene one-pass fps context (not a controlled performance claim): Atrium 45.5, Forge 44.1,
Horde 58.2, Foundry 64.6, Cavern 55.6, Vista 60.4.

## Per-shot MAE (control vs relocated pack)

- **Atrium:** 1.55, 1.07, 1.36, 1.39, 3.02 — all shots near control; old pack had 12.08 on pan.
- **Forge:** 1.06, 3.21, 5.78, 12.77 (moving pan), 1.67.
- **Horde:** 0.38, 6.38, 10.10, 2.07, 9.78 — crowd pose/timing dominates moving shots.
- **Foundry:** 2.00, 26.02 (animated lava/pool closeup), 10.31, 4.44, 5.00 — visuals nearly
  identical; difference concentrated in animated/moving content.
- **Cavern:** 1.11, 0.92, 0.59, 10.61 (moving prism-glide), 22.96 (moving pan) — static shots
  now match control; old mislocated static MAE was 10–16.
- **Vista:** 7.11 (avenue-glide), 0.81, 2.01, 0.78.

Static/settled shots are ~0.4–3.2/255 MAE; higher values are in moving/animated shots where
pose/frame timing and streaming differ between launches. This is not a per-pixel identical
replacement proof, but the systematic wrong-texture/wrong-palette content is eliminated.

## Visual review (all six paired sheets)

- **Atrium:** faithful colours/glass panels; normal-map relief on columns/floor; no cyan tile
  patterns on windows, chandelier detail preserved, no white clipping surge.
- **Forge:** orange conduit/trim and dark bricks correct; previous cyan speckled conduit/window
  artifacts are gone; packed relief visible on brickwork/floor.
- **Horde:** close to control; normal detail subtle, no pattern artifacts.
- **Foundry:** colored blocks/wool/fixtures retain original palette (no purple/teal shifts);
  smelter arrays and glass look natural; normal relief visible on blocks.
- **Cavern:** dark green dark_prismarine floor, blue glass/ice dome, dark deepslate walls;
  no cyan prismarine-tile or purple glyph patterns.
- **Vista:** dark center path remains dark; teal/quartz avenue correct; no white path or
  wrong patterned surfaces.

## Recommendation / limits

- Keep shipped default unchanged (no pack, vanilla atlas, emission scale default 1.0).
- The relocated calibrated RedstonePBR pack is a **validated candidate for owner review**:
  full six-scene clean captures, restored palette fidelity, subtle packed relief/glow, and
  highlight statistics close to control (all≥245 0.0123% vs 0.0111%, max shot 0.1321%).
- Known open limits: missing emission on some pack textures (copper lanterns/amethyst/
  creaking hearts per branch review), custom UV rotation/mirrored faces, moving-shot
  pixel-nondeterminism, and no broad test of other arbitrary packs. Legacy co-located packs
  still use fallback loading and remain vulnerable to atlas contamination until relocated.
- Factory instance restored: test pack removed, `resourcePacks:[]`, clouds true/128.
