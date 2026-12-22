# RedstonePBR 1.1.0 — validated calibrated pack

## What this is

This is the clean validated material-pack candidate for the current canonical
renderer (`redstonerender-1.6-ourDLL.jar` sha256 `58698790…`, `dx12_mc.dll` sha256
`02877688…`). It is the earlier validated PR material build, calibrated and stripped
of its bundled environment textures so it behaves as a block-material pack.

It is **not** the newer branch-final archive that was tested later and parked as
experimental. The newer archive's highlight clipping was fixed by calibration, but it
had intermittent dark banners in focused Foundry tests and has not been promoted.

## File

- `RedstonePBR-1.1.0-calibrated-noenv-v3.zip`
- Size: **8,173,910 bytes**
- SHA-256: **`c1d16df8534d0c4f5d7aca20687cd216d01791d9ab8fbd00440a87706616d4ac`**
- 14,419 zip entries; zip integrity checked (`testzip` clean).
- 1,322 block specular (`_s.png`) + 1,322 block normal (`_n.png`) sidecars.
  The count of names ending `_s.png` is 1,323 because the ordinary particle texture
  `textures/particle/sga_s.png` also ends that way; it is untouched
  (SHA-256 prefix `9d70856a97d3`), not a block material sidecar.
- No environment textures bundled. Emission alpha is calibrated by 1/32 so lamps and
  emissive blocks glow without clipping to white.

## How to use

1. Close Minecraft if it is running.
2. Copy the zip into your Prism/Minecraft instance's `resourcepacks` folder.
3. Start the game and enable the pack in Options → Resource Packs.
4. Keep the canonical renderer build; no renderer code change or helper run is
   required for this pack. Cloud settings remain normal (`renderClouds:"true"` in the
   validated harness). The pack does not ship clouds/environment textures.

## What was measured

On current canonical main (DLL `02877688…`) with the corrected cloud pin, the
`pr110final` pack arm completed the full 29-shot showcase:

- **29/29 captures OK, warnings []**; banners coloured, clouds pure sky.
- MAE against the then-current clean baseline: mean **5.17**, min **0.59**, max
  **22.40**; static hero shots **0.69–1.19**.
- Mean luma **109.75 → 110.00**; fully-saturated pixels unchanged at **.0082%**;
  dark<8 pixels **.3034% → .2847%**.
- Loader log: `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3
  size=2048x2048 _s.emissiveTexels=... _s.alpha255=0`.

Honest caveat: those differential numbers were computed against the earlier
`clean4` no-pack control. A refreshed `clean5` candidate baseline exists and is the
source of the "before" images below; a direct `pr110final` vs `clean5` full-29
differential has not yet been recomputed. The five paired hero images below are for
visual orientation; the Vista pair was omitted because the two runs used different
hero poses.

## Before/after images (same scene, left = baseline no pack, right = calibrated pack)

- `before-after-atrium.png` — Atrium hero colonnade
- `before-after-forge.png` — Forge lava hero
- `before-after-horde.png` — Crimson Horde hero
- `before-after-foundry.png` — Redstone Foundry hero
- `before-after-cavern.png` — Crystalline Cavern hero bridge

The pack adds normal-map relief and calibrated emission on top of the existing
renderer; it is intentionally close in overall exposure to the baseline rather than
a dramatic relighting. Under the default guided-off path preview, only the emission
term visibly changes the final raster carrier — deeper LabPBR shading (porosity/SSS/AO)
is not yet applied in the shipped default look. That is the next renderer fidelity
project.

## Provenance

- Candidate source: `.eval/packs/RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip`
- Validated run evidence: `docs/evidence/pr110-pack-test-20261222/pr110final-full-*.jsonl`
- Baseline images: `docs/evidence/showcase-baseline-clean5-20261222-candidate/`
- Full findings: `docs/FINAL-PACK-LIVE-TEST-20261222.md`,
  `docs/PR110-RESOURCEPACK-TEST-20261222.md`, `docs/PBR-1.1-STATUS-HANDOFF-20261223.md`
