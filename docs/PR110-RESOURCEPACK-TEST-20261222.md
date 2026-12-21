# RedstonePBR 1.1.0 PR pack tested as the canonical non-vanilla pack (2026-12-22)

Status: **RedstonePBR 1.1.0 is the canonical non-vanilla test pack; on current `main` use the
minimal OR full-minus-environment relocated + 1/32-alpha-calibrated copy.** The old helper corrupted
`particle/sga_s.png`, which caused black banners; fixed helper leaves it byte-identical and
banners render correctly. A clean-template world reveals the residual extra slabs/horizon
geometry are **pack-provided vanilla clouds.png rendering despite renderClouds:false**;
`--strip-environment` removes all14 environment textures and yields clean Horde/Foundry hero
captures (warnings[], pure sky). No shipped default, loader code, or PR branch was merged/changed.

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

### 3. Black banners were caused by the old helper corrupting `particle/sga_s.png`

- **Corrected root cause:** the old helper treated every PNG ending `_s.png` as a specular
  sidecar, including the ordinary `assets/minecraft/textures/particle/sga_s.png`. Scaling
  that particle's alpha by 1/32 made colored standing banners render black. Every earlier
  full-pack variant (`full`, no-atlas, no-shaders, no-entity, no-models) was built from that
  corrupted calibrated zip and therefore stayed black. Minimal worked only because it
  excluded the particle tree.
- **Fixed-helper full pack:** rebuilt from the raw PR zip with
  `--factor 0.03125 --relocate-sidecars` using fixed helper (`specularPngs=1322`,
  relocatedSidecars=2644, nonSentinelAlphaChanged=58118, alphaZeroPreserved=493818,
  sentinel255Preserved=0; `sga_s.png` SHA-256 prefix `9d70856a97d3` identical to original).
  Output `RedstonePBR-1.1.0-em1_32-relocated-v2full.zip`, 8,200,725 B, SHA-256
  `952c749475b6f89f1f6e7b1ae3837e2c4197553b3283fcde43f362cf062e1d3c` (ignored build artifact).
  Single `foundry-be-pan`: banners colored correctly, luma122.5, capture OK/warnings[].
  Full Foundry5: luma `[140.0,111.9,121.9,144.4,83.5]` vs control
  `[139.8,111.5,122.4,144.6,83.1]`, hero MAE **0.90**, be-pan MAE12.62 (moving pan timing),
  all capture OK/warnings[]; log `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0
  flags=3 size=2048x2048 _s.emissiveTexels=64075 _s.alpha255=0`.
- **Earlier elimination trials explained:** full-minus-atlas still had `labpbr_s=1322` but
  black banners; full-minus-shaders/noshader/no-entity/no-models also black; all bundled
  files were byte-identical to vanilla jar. That was because the corrupted `sga_s.png` is
  inside `assets/minecraft/textures/particle/`, which none of those exclusions removed
  (except the minimal pack). The bundled asset tree is not a blocker.
- **Minimal pack also works** (4,075 entries; archived at
  `docs/evidence/pr110-pack-test-20261222/RedstonePBR-1.1.0-em1_32-relocated-minimal.zip`);
  Foundry hero MAE0.73 vs control, luma `[140.1,111.7,122.4,144.5,83.4]`. It remains a
  convenient small test artifact but is no longer required.

### 4. World-state drift affected cross-round comparison

Old `pinned-20261221` control vs new same-session control (`r20ctrl-20261222`) differs by
mean MAE **6.84** (max31.73; e.g. Horde hero3.55, Foundry hero2.42, Vista pan31.7) with no
pack loaded in either. Current factory world has drifted (e.g. shared beige cloud/terrain
shapes show in both current pack and current no-pack Horde hero; horizon hills in Foundry
hero). **Use same-session controls for pack A/B, and recapture the baseline candidate from a
clean/reset world before promotion.**

### 5. Corrected full-pack 29-shot showcase (`pr110v2`, fixed helper)

Full `RedstonePBR-1.1.0-em1_32-relocated-v2full.zip` (`952c7494…`) cloud-pinned all-on vs
same-session no-pack control `r20ctrl-20261222`:

- **Both arms 29/29 captures OK, 29/29 warnings[]**; mechanism `sprites=1332
  labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=64075`.
- MAE mean **4.94** (min0.71 / max29.83); per-scene:
  - Atrium 1.18, 0.98, 8.78 (pan), 1.28, 3.28.
  - Forge 1.01, 2.98, 8.49, 9.89, 0.98.
  - Horde 1.23, 6.04, 10.15, 6.99, 2.21.
  - Foundry 0.78, 2.39, **0.76 (banners now match)**, 4.49, 7.65.
  - Cavern 1.19, 1.24, 0.90, 2.13, 19.31 (pan).
  - Vista 5.46, 0.71, 29.83 (pan), 0.83.
- Mean luma109.61→109.87, p99220.50→220.54, luma≥220 2.681→2.685%, all≥245
  .0114→.0146% (max shot .264%), dark<8 .2689→.2498%.
- Visual review all six paired sheets: Foundry banners colored correctly (be-pan MAE0.76),
  Vista banners/panels colored correctly, Horde/other scenes faithful with no black banners
  or wrong-texture/chroma artifacts. Shared world drift (Horde beige slabs, Foundry horizon)
  appears equally in both same-session arms. One-pass fps context: Atrium43.3, Forge40.6,
  Horde52.8, Foundry58.8, Cavern56.2, Vista65.6.

Evidence in `docs/evidence/pr110-pack-test-20261222/`: `pr110v2-full-<scene>.jsonl` six,
`pr110v2-paired-<scene>.png` six paired sheets, `pr110v2-paired-report.json`, updated summary.

## Recommendation

1. Use RedstonePBR 1.1.0 as the canonical non-vanilla test vector, via the **minimal
   block+labpbr payload**, or the full payload with `--strip-environment`, relocated
   +1/32-alpha-calibrated with the fixed helper. Full unmodified v2full still renders
   pack clouds and the Horde settle warning; stripped-environment full pack is clean on
   clean-world Horde/Foundry hero captures.
2. Treat relocation + emission calibration as required current-main preprocessing; push the
   relocation/minimal-emission contract into the PR pipeline so raw PR zip works natively.
3. Renderer follow-ups: decode new PR 1.1.0 `_s.B` porosity/SSS and `_n.A/B` height/AO
   fields (main shaders are still v1 contract; not yet validated). The fixed calibration
   helper excludes the `particle/sga_s.png` suffix false positive and has `--minimal` for a
   compact pack; see `docs/LABPBR-PACK-CALIBRATION-20261221.md`. No renderer banner fix is
   needed for the correctly built pack.
4. Renderer follow-up: honor `renderClouds:false` even when the active pack supplies
   `textures/environment/clouds.png` (currently pack clouds render as beige slabs/horizon
   hills and trigger a Horde TLAS settle warning). Until that renderer fix lands, strip
   environment textures in the pack or use minimal payload; raw/full v2full is not
   promotion-ready.

### 6. Clean-template world correction (round 26)

After resetting the factory benchmark save from the hash-verified FrozenAB2 template
(`docs/SHOWCASE-BASELINE-CLEAN-CANDIDATE-20261222.md`), no-pack control `cleanctrl-20261222`
is 29/29 clean with pure sky in Horde hero and no horizon hills in Foundry hero. Running
full `v2full` on that clean world:

- **Banners remain colored correctly** (the `sga_s` fix is real).
- **But full `v2full` still induces extra beige slabs in Horde hero and horizon hills in
  Foundry hero**, and Horde `crimson-hero` reports **`settle timeout (TLAS never stopped
  growing)`** (capture ok). Only28/29 warnings empty.
- MAE mean5.95 min0.69 max36.74: Horde hero3.56, Foundry hero1.86, Foundry be-pan10.81,
  Foundry flyover25.71, Vista pan36.74; other static blocks low (Atrium0.86–2.99, Cavern
  0.69–2.08, Vista1.17/0.73, Forge0.92/1.35/3.68).
- The earlier full29 `pr110v2` run (both arms showed shared slabs/hills) was on the drifted
  world and masked this residual effect; its clean-banner result stands but full-pack
  clean-world validation fails due to this artifact/warning.
- **Minimal pack on clean world:** Horde full5 `minclean-20261222` has all captures OK,
  **warnings[]**, pure sky/no slabs, hero luma142.6 vs control142.9, **hero MAE0.73**
  (moving MAE9.47/9.86/5.47/3.74, luma matching within0.3). Combined with earlier clean-world
  Foundry minimal run (warnings[], hero MAE0.73), minimal is the canonical current-main pack.

Artifacts: `pr110clean-full-*.jsonl`, `pr110clean-horde-hero-residual-slabs.png`,
`pr110clean-foundry-hero-residual-hills.png`, `minclean-horde.jsonl`,
`minclean-horde-hero-clean.png`, updated summary in `docs/evidence/pr110-pack-test-20261222/`.

### 7. Residual slabs/hills are pack-provided clouds.png (round 27)

- Removing **only** `assets/minecraft/textures/environment/clouds.png` from `v2full` and
  running single Horde hero on a freshly reset world gives luma142.9, `warnings=[]`, pure
  sky/no slabs — same as clean control/minimal. Removing all14 environment textures also
  gives clean Foundry hero (luma140.7, warnings[], no horizon hills, MAE1.67 vs control).
  So the residual full-pack artifact is the pack's bundled clouds texture being rendered
  even though the benchmark pins `renderClouds:false`; renderer cloud path likely ignores
  the option when a pack supplies a clouds texture.
- Helper now has `--strip-environment`: drops all14 `textures/environment/` entries, keeps
  the full payload. Output `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip`, 8,173,910 B,
  SHA-256 `c1d16df8534d0c4f5d7aca20687cd216d01791d9ab8fbd00440a87706616d4ac`, entries14419,
  skippedEnvironmentEntries14, specularPngs1322, relocatedSidecars2644,
  nonSentinelAlphaChanged58118; payload identical to the manual no-environment variant.
- **Recommended canonical command:**
  `python eval/labpbr_pack_calibrate.py <PR-zip> <out.zip> --factor 0.03125 --relocate-sidecars --strip-environment --json`.
  Minimal payload (`--minimal`) also works. Full unmodified `v2full` still carries clouds.png
  and is not clean-validated/promotion-ready.
- Evidence additions: `noenv-helper-foundry-hero{.jsonl,-clean.png}`,
  `noenv-manual-horde-hero{...}`, `noclouds-horde-hero{...}`, updated summary; helper test
  `test_strip_environment_removes_cloud_textures_but_keeps_full_payload`.

### 8. Canonical clean-world 29-shot validation of noenv-v3 (round 28)

Full `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip` (`c1d16df8…`) on a freshly reset
FrozenAB2 world vs clean-template no-pack control `cleanctrl-20261222`:

- **Both arms 29/29 captures OK, 29/29 `warnings=[]`.**
- **MAE mean 5.04, min 0.50, max 16.62** (previous unmodified full/drifted max 29.83;
  no Horde TLAS warning). Per scene: Atrium1.49/0.93/5.83/1.31/2.64;
  Forge1.11/4.38/6.15/13.08/1.73; Horde**0.50**/6.08/2.33/3.84/10.54;
  Foundry**0.95**/16.62/12.49/6.78/12.94; Cavern0.81/0.64/0.53/5.84/13.09;
  Vista8.17/**0.98**/3.69/**0.71**.
- Mean luma109.64→109.96, p99220.55→220.51, luma≥220 2.716→2.574%, all≥245
  .0085→.0114% (max shot .1476%), dark<8 .3888→.2472%. One-pass fps: Atrium45.8, Forge44.4,
  Horde49.3, Foundry55.7, Cavern56.2, Vista57.0.
- Pack arm visually clean: Horde pure sky/no slabs, Foundry pure sky/no horizon hills and no
  settle warning, colored banners, faithful normal relief/calibrated emission across all
  six scenes.
- **Control banner anomaly:** in this reset `cleanctrl` no-pack arm, Foundry be-pan and
  Vista banners rendered black, while the pack arm rendered them colored. Earlier `r20ctrl`
  no-pack on drifted world rendered them colored. That inflates moving Foundry be-pan
  MAE12.49 and Vista pan3.69; static heroes remain low (Foundry0.95, Horde0.50). Banner color
  state appears unstable/order-dependent independent of the pack, so the clean baseline
  candidate must be recaptured after a dedicated banner-stability fix before promotion.

Evidence: `pr110v3-full-<scene>.jsonl` six, `pr110v3-paired-<scene>.png` six,
`pr110v3-paired-report.json`, updated summary in `docs/evidence/pr110-pack-test-20261222/`.
Canonical current-main non-vanilla pack: full PR1.1.0 built with fixed helper
`--factor 0.03125 --relocate-sidecars --strip-environment` (or minimal payload).

### 9. Banner-rendering stability trials (round 29)

The no-pack banner anomaly is **non-deterministic across fresh runs**, not a stable
pack-vs-no-pack difference:

- Reset + Foundry-only `ctrlfoundry1`: be-pan banners **colored** (all5 warnings[]).
- Reset + full29 `clean2-20261223`: all29 captures OK/warnings[]; Foundry be-pan banners
  **black**, while Vista banners **colored**. Versus pack `pr110v3`: MAE mean5.03/min0.39/
  max24.87; Foundry be-pan2.20 (pack colored vs control black), Vista pan1.58; static
  Foundry hero1.15, Horde hero0.99. Versus cleanctrl (earlier full pass with Foundry+Vista
  black): mean4.47/min0.53/max27.04, mostly moving timing.
- Earlier `cleanctrl` full pass had Foundry **and** Vista black; adjacent `r20ctrl` drifted
  pass had them colored. Pack `pr110v3`/minimal/noenv arms have consistently rendered them
  colored in recent clean runs, but blackness has also appeared with corrupted `sga_s.png`.

Conclusion: banner color state depends on transient/order/cache-dependent texture state
independent of the pack; trigger not yet isolated. The machine-valid clean baseline
candidate contains black-banner frames and **must not be promoted**; recapture after a
dedicated banner-stability fix. Canonical noenv-v3 pack showcase remains 29/29 warnings[]
with faithful block/cloud/Banner visuals in its own arm.

Evidence additions: `bannerstability-clean2-foundry-bepan-black.png`,
`bannerstability-ctrlfoundry1-bepan-colored.png`,
`bannerstability-cleanctrl-vista-pan-black.png`,
`bannerstability-clean2-vista-pan-colored.png`, corresponding clean2/ctrlfoundry JSONLs,
updated summary.

### 10. Black-banner proxy/shadow mechanism test (round 30)

- **No-pack Foundry with `rt_shadows=0` (default proxies):** standing banners render
  **colored**; rows report diagnostic warnings (`settle timeout (TLAS never stopped
  growing)`, `no mask texture available for sampling (rt_shadows off?)`), so this is
  diagnostic only, not a clean gate setting.
- **No-pack Foundry with `rt_shadows=1` and `DX12_PT_PROXIES=0`:** all5 captures OK,
  **warnings[]**, banners **colored**; luma `[139.8,111.1,122.5,144.5,83.0]`.
- Strong evidence the black banners come from **path-trace block-entity proxy boxes
  self-shadowing banners** in the RT sun shadow pass: a banner's kind-3 proxy AABB
  coincides with its render cell, so shadow rays can hit the banner's own proxy. Disabling
  RT shadows OR path-trace proxy boxes colors them. Why `ctrlfoundry1` colored with
  defaults while `clean2`/`cleanctrl` were black is still state-dependent (proxy
  capture/TLAS timing); not fully isolated.
- Fix direction: exclude banners/block-entity proxies from shadow visibility, or bias
  shadow rays to avoid self-hits inside the inflated proxy AABB; keep default proxies and
  all shipped defaults unchanged until a measured fix lands. Evidence additions:
  `bannerstability-shadows0-foundry.jsonl`, `bannerstability-shadows0-bepan-colored.png`,
  `bannerstability-noproxy-foundry.jsonl`, `bannerstability-noproxy-bepan-colored.png`,
  updated summary.

### 11. Banner-only proxy exclusion experiment — insufficient, reverted (round 31)

- Uncommitted experiment in `PathTraceEntityCapture`: excluded `BannerBlockEntity` from
  kind-3 proxy capture by default (`DX12_PT_BANNER_PROXIES=1` rollback), added a test and a
  one-shot exclusion log. Isolated build passed (197 Java tests), jar `345670ca…`.
- Two runs colored: `bannerfix2` single be-pan and `bannerfix3` full Foundry5, all warnings[],
  log `banner proxy excluded: net.minecraft.world.level.block.entity.BannerBlockEntity`.
  But fresh full29 `clean3-20261223` with the same jar: **all29 captures OK/warnings[] and
  exclusion logged, yet Foundry be-pan banners still black** (image archived). `clean3` vs
  pack `pr110v3` MAE mean5.66/min0.65/max19.25; Foundry hero1.96, Horde0.84, Vista
  static0.65/0.73.
- So excluding only banner proxies is unreliable/insufficient; other proxy boxes (other
  block entities/particles/entities) or native shadow bias/state also matter. The clean
  colored control remains `rt_shadows=1` + `DX12_PT_PROXIES=0` (all5 warnings[]).
- **Experiment reverted; main clean at `fd58c18`, jar rebuilt/deployed back to
  `0f6c7468…` (3,033,254 B).** No code merged. Evidence:
  `bannerstability-clean3-bannerfix-foundry-black.png`,
  `bannerstability-bannerfix3-foundry-colored.png`,
  `bannerstability-clean3-foundry.jsonl`, updated summary. Next direction: native shadow-ray
  bias/self-proxy fix or broader proxy policy, not banner-only Java filter.

### 12. Broader block-entity proxy opt-in fix verified (round 32)

- `PathTraceEntityCapture` now skips **all** kind-3 block-entity proxy capture by default;
  `DX12_PT_BLOCK_ENTITY_PROXIES=1` is diagnostic rollback. Entity/particle/held-item
  proxies remain on. Java build **BUILD SUCCESSFUL**, **197 tests** (new
  `blockEntityProxiesAreOptInToAvoidBannerSelfShadowing`); deployed jar **3,033,353 B**
  SHA prefix `9f97ad9072f150a3`.
- `nobeproxy-foundry` (fresh reset Foundry5): all5 warnings[], banners **colored**, log
  `blockEntities=0`. `clean4-20261223` (fresh reset full29 no-pack): **29/29 captures OK,
  29/29 warnings[]**, Foundry/Vista banners **colored**, Horde pure sky; particles still
  proxied up to64. clean4 vs pack `pr110v3`: MAE mean6.03/min0.61/max17.04, mean luma
  109.75→109.96; moving timing remains. Detail in `docs/BANNER-PROXY-OPTIN-FIX-20261222.md`.
- Trade-off: kind-3 block-entity proxies (chests/signs/etc) removed from path-trace TLAS
  all-ray approximation; hybrid raster still renders real block entities. Native shadow-ray
  self-hit fix remains preferable long-term; this policy is measured/reversible. Evidence
  `clean4-proxyoff-*.jsonl` six, colored be-pan/Vista PNGs, updated summary. Baseline
  recapture is now unblocked (must still verify all banners colored in the baseline pass).

### 13. Canonical pack on proxy-fix jar — clean visuals, one transient settle warning (round 33)

- Canonical `noenv-v3` pack + jar `9f97ad90…` (block-entity proxies default off),
  fresh-reset clean-world full29 vs `clean4`: all 29 captures OK; **28/29 warnings empty**,
  one **`settle timeout (TLAS never stopped growing)`** on moving Horde `crimson-herd-pan`
  (capture ok). No black banners; Foundry/Vista banners colored; mechanism proxies log
  `entities=0 blockEntities=0 heldItems=0 particles=64 boxes=64`.
- MAE mean **4.84** / min 0.64 / max 21.21 vs clean4: Atrium1.15/0.68/8.57/1.31/2.08;
  Forge1.46/3.27/9.61/2.74/2.04; Horde0.64/9.84/15.17/3.85/6.65; Foundry
  0.94/1.06/1.51/6.87/1.76; Cavern1.02/1.23/0.71/7.89/21.21; Vista7.38/1.03/17.91/0.77.
  Mean luma109.75→109.75, p99220.52→220.56, all≥245 .0082→.0060% (max shot .0994%),
  dark<8 .3034→.3905% (max3.0748%). One-pass fps Atrium44.5/Forge44.4/Horde52.6/Foundry60.1/
  Cavern56.4/Vista57.9.
- The transient TLAS settle warning in moving Horde means this pack run cannot be called
  warnings[]-clean; earlier `pr110v3` run had warnings[] with the old jar. It does not
  invalidate the pack's clean visuals or the no-pack `clean4` baseline candidate (29/29
  warnings[]); note for owner review. Evidence `pr110fix-full-*.jsonl` six, updated summary.

**Round-34 retry:** canonical pack + fixed jar, fresh reset, focused Horde full5
(`pr110fix2-20261223-horde`): **all5 captures OK, warnings[]**, luma
`[142.6,92.8,107.3,121.8,59.9]` vs cleanctrl `[142.9,92.6,107.3,121.4,59.5]`, hero MAE0.91
(moving 4.6–16.1 timing). The Horde herd-pan settle warning did not reproduce and is
transient rather than a stable pack defect. Evidence `pr110fix-horde-retry.jsonl`, updated
summary.

### 14. Final hardened main — canonical pack full29 clean warnings[] (round 43)

Re-ran canonical `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip` on final hardened main
(jar `58698790…`, fresh reset FrozenAB2, full showcase): **all 29 captures OK, all 29
warnings[]** (no Horde settle warning this run); proxies log `entities=0 blockEntities=0
heldItems=0 particles=64 boxes=64`. Pair vs `clean4` no-pack control: MAE mean **5.17** /
min 0.59 / max 22.40 (moving Vista pan timing); per scene Atrium1.13/0.59/6.05/1.37/2.21;
Forge1.19/2.88/5.13/9.77/1.71; Horde0.69/11.78/13.60/5.42/3.31; Foundry1.11/2.37/9.84/
4.33/7.74; Cavern0.87/1.05/0.73/9.44/14.71; Vista7.07/0.68/22.40/0.78. Static heroes
≤1.19 except Vista avenue moving. Mean luma109.75→110.00; p99220.52→220.52; all≥245
**0.0082→0.0082%** (mean matches control; pack max shot0.1274%); dark<8 .3034→.2847%.
One-pass fps Atrium41.8/Forge43.7/Horde51.4/Foundry60.8/Cavern56.3/Vista62.4. Evidence
`pr110final-full-*.jsonl` six, updated summary. This is the strongest canonical-pack
evidence to date; still awaiting owner channel approval (brief section2).
