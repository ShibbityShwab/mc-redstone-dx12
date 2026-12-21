# RedstonePBR 1.1.0 PR pack tested as the canonical non-vanilla pack (2026-12-22)

Status: **RedstonePBR 1.1.0 is the right pack to test, but raw/full PR packaging is not
plug-and-play on current `main`.** Use the minimal relocated + 1/32-alpha-calibrated copy for
renderer testing now; full bundled pack exposes a separate black-banner regression.
No shipped default, loader code, or PR branch was merged/changed.

PR inspected: `feat/redstone-pbr-1.1` commit `57cdb7c`, artifact
`dist/RedstonePBR-1.1.0.zip` (8,165,862 B, SHA-256 `6af42862…`). Evidence:
`docs/evidence/pr110-pack-test-20261222/` (summary, minimal pack zip, JSONLs, key PNGs, six
same-session paired sheets).

## What is in the PR pack

- 1,322 base block PNGs + 2,644 `_s/_n` sidecars, all sidecars co-located under
  `assets/minecraft/textures/block/`; **zero** under `textures/labpbr/`.
- Full vanilla asset tree bundled (models/block 2,953, items 1,686, blockstates 1,313,
  shaders, environment, entity/gui textures, etc.) plus a custom
  `assets/minecraft/atlases/blocks.json` with a `minecraft:filter` for `^block/.*_[sn]$` and a
  pack.mcmeta atlas filter.
- `_s.A` emission is full-strength: non-sentinel texels max **235**, mean **124.84** (58,118
  changed under 1/32 calibration); previous calibrated 1.0 pack had max 7 / mean 4.16.
- PR code changes (`BlockMaterialLibrary.java`, tests/tools/docs) are not in `main` and were
  not merged for this asset test.

## Test results on current `main` (DLL `02877688…`, jar/build `5ae536f`, all-on cloud-pinned)

### 1. Relocated-only PR pack at default emission 1.0: too bright

`--factor 1.0 --relocate-sidecars` moves 2,644 sidecars without touching alpha.
Atrium hero: luma **126.67**, p99 **253.8**, all≥245 **1.156%**, dark<8 0.002%, fps 54.2;
capture OK, warnings[]. Visual: chandelier/glow overexposed, white-hot lamps.
Same-session no-pack control: luma 122.57, p99 234.1, all≥245 0.0025%.

### 2. Relocated + 1/32 calibrated PR pack: blocks clean

`--factor 0.03125 --relocate-sidecars`: 58,118 non-sentinel alpha texels changed, sentinel255
preserved, 2,644 sidecars relocated.
Atrium hero: luma **123.22**, p99 **234.1**, all≥245 **0.0001%**, dark<8 0.001%; MAE vs
same-session control **0.97** (hero not moving). Mechanism with minimal copy:
`sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048
_s.emissiveTexels=64075 _s.alpha255=0`.

Full 29-shot cloud-pinned run vs **same-session no-pack control** (`r20ctrl-20261222-*`):
both arms 29/29 capture OK, warnings[]. MAE mean **5.91** (min0.71/max26.48); static/settled
shots ~0.7–2.0, e.g. Atrium1.25/1.03/1.32/3.00, Forge hero0.78, Horde hero0.96, Foundry
hero0.99, Cavern1.35/1.05/0.72, Vista0.85/0.71. Moving/animated shots higher
(Atrium pan12.35, Forge crane9.96, Horde6.3–10.9, Foundry flyover16.4, Cavern5.65/24.88,
Vista glide8.2/pan26.48). Mean luma109.61→109.85, p99 220.50→220.49, all≥245 .0114→.0102%,
dark<8 .2689→.3769%. Normal-map relief + calibrated subtle emission are visible and palette
matches control on block surfaces.

### 3. Full PR zip regresses banners; minimal pack does not

- **Full PR zip (bundled vanilla assets/custom atlas):** colored standing banners in Foundry
  (`foundry-be-pan`) and Vista render **black** vs colored no-pack control. The v1 relocated
  pack showed the same black-banner behavior. Full PR log also reported `labpbr_s=1332`
  instead of 1322.
- **Full-minus-atlas variant** (deleted only `assets/minecraft/atlases/blocks.json`, removed
  pack.mcmeta filter, kept 14,432 entries): banners **still black**; log normalizes to
  `labpbr_s=1322`; Foundry luma `[140.0,112.0,121.6,144.5,83.5]`. So the custom atlas/filter
  is not the cause of the black banners (it only confused the sidecar count). Banner textures
  inside the pack are byte-identical to vanilla (`base.png` sha prefix `ee3c0b5e…`).
- **Elimination trials:** a full-minus-shaders variant (93 bundled shader files removed) and
  a full-minus-entity-textures variant (762 entity texture entries removed) both still render
  banners **black** on the single `foundry-be-pan` shot (luma 121.8 / 121.7, capture OK,
  warnings[]). `models/block` (2,953), `blockstates` (1,313), `models/item` (1,314), `items`
  (1,686), GUI textures (627), item textures (836), environment (14), and shaders (93) in
  the pack are all byte-identical to the vanilla client jar. The trigger is therefore the
  presence of the redundant full vanilla asset tree through our loader path, not a content
  mismatch; the exact code path is not yet located. Minimal payload avoids it.
- **Minimal pack:** created from the calibrated relocated PR zip keeping only
  `assets/minecraft/textures/block/`, `textures/labpbr/`, `redstone_pbr/`, `pack.png`, and a
  pack.mcmeta without the atlas filter (4,075 entries). Foundry re-run: banners colored
  correctly like control; `foundry-be-pan` visual match; hero MAE **0.73** vs same-session
  control; per-shot mean luma minimal `[140.1,111.7,122.4,144.5,83.4]` vs control
  `[139.8,111.5,122.4,144.6,83.1]`. Log `sprites=1332 labpbr_s=1322 labpbr_n=1322 flags=3
  size=2048x2048`.
- Minimal pack artifact:
  `docs/evidence/pr110-pack-test-20261222/RedstonePBR-1.1.0-em1_32-relocated-minimal.zip`.
- The black-banner regression is tied to the bundled vanilla asset tree, not the PBR sidecar
  data or sidecar relocation. Likely our loader/renderer mishandles pack-provided non-atlas/
  entity textures even when byte-identical to vanilla; those bundled entity assets are
  redundant for block PBR. Ship/use the minimal pack until the renderer's pack-texture path
  is fixed.

### 4. World-state drift affected cross-round comparison

Old `pinned-20261221` control vs new same-session control (`r20ctrl-20261222`) differs by
mean MAE **6.84** (max31.73; e.g. Horde hero3.55, Foundry hero2.42, Vista pan31.7) with no
pack loaded in either. Current factory world has drifted (e.g. shared beige cloud/terrain
shapes show in both current pack and current no-pack Horde hero; horizon hills in Foundry
hero). **Use same-session controls for pack A/B, and recapture the baseline candidate from a
clean/reset world before promotion.**

## Recommendation

1. Use RedstonePBR 1.1.0 as the canonical non-vanilla test vector, via the **minimal
   relocated + alpha1/32-calibrated** copy until the full-pack banner regression is fixed.
2. Treat relocation + emission calibration as required current-main preprocessing; push the
   relocation/minimal-emission contract into the PR pipeline so raw PR zip works natively.
3. Renderer follow-ups: investigate black banners from pack-provided non-atlas/entity
   textures (atlas removal did not fix it), decode new PR 1.1.0 `_s.B` porosity/SSS and
   `_n.A/B` height/AO fields (main shaders are still v1 contract; not yet validated).
   The calibration helper now has `--minimal` to produce the canonical pack and excludes
   the `particle/sga_s.png` suffix false positive; see
   `docs/LABPBR-PACK-CALIBRATION-20261221.md`.
