# LabPBR pack-side emission calibration at 1/32 — calibrated pack candidate (2026-12-21)

Status: **working pack-side calibration proven at runtime with default renderer emission
scale 1.0.** A calibrated copy of RedstonePBR-1.0.0 removes the white clipping/streaks while
retaining subtle additive glow and all packed RGB/normal data. Pack is **not promoted as a
default**; original artifact and options remain untouched/restored.

## Change

- New offline helper `eval/labpbr_pack_calibrate.py` rewrites a **copy** of a LabPBR pack:
  for every `*_s.png`, non-sentinel emission alpha bytes `1..254` are scaled by a factor
  (default **1/32 = 0.03125**) with rounding; alpha `0` and sentinel `255` are preserved
  exactly. RGB and all other zip entries are copied unchanged; input zip is never modified.
- Regression tests `eval/tests/test_labpbr_pack_calibrate.py` (3 tests): lookup rounding and
  sentinels, only `_s` alpha changed in a copy, refuse overwrite/invalid factor.
- Calibrated artifact: `RedstonePBR-1.0.0-em1_32.zip`, 8,163,246 bytes, SHA-256
  `fb20e6c49164a45dd9d4b1c5fb4dae95bcaa8b38e7f6c7af48afe6b3af5eda00`; original
  `RedstonePBR-1.0.0.zip` SHA-256 `7d3f56e2dc5a4b68461af368cda296bea3ed270a534c990070209143baac7b26`.
- Calibration stats: 14,433 entries, 1,323 specular PNGs, **57,970** non-sentinel alpha texels
  changed, **494,022** alpha-zero texels preserved, **8** sentinel-255 texels preserved.

## Runtime verification (default emission scale 1.0)

Calibrated pack installed alone in the factory instance (`resourcePacks:["file/RedstonePBR-
1.0.0-em1_32.zip"]`), Atrium hero-colonnade all-on 2560×1440 cloud-pinned, **no
`DX12_PT_PRIMARY_EMISSION_SCALE` env** (renderer default 1.0), capture OK, `warnings=[]`,
geometry `202 sections / 421 built / 324,738 tris` (identical to control/global-scale arms).

Mechanism log: `sprites=3976 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3 size=4096x4096
_s.emissiveTexels=60851 _s.alpha255=0` (original pack logged 65,426 emissive texels).

| Arm | Luma mean | p99 | Luma≥220 | all≥245 | dark<8 |
|---|---:|---:|---:|---:|---:|
| Original pack, emission 1.0 (prior) | 130.40 | 254.00 | 14.23% | 1.343% | 0.000% |
| **Calibrated pack 1/32, default 1.0** | **123.23** | **234.21** | **10.88%** | **0.0002%** | 0.000% |
| Original pack + global scale 0.03125 | 122.82 | 234.14 | 11.97% | 0.0001% | 0.015% |
| Original pack + global scale 0 | 122.56 | 234.14 | 11.88% | 0.0000% | 0.000% |
| No-pack pinned control | 122.60 | 234.14 | 11.95% | 0.0161% | 0.046% |

- Fully saturated pixel band drops from **1.343% → 0.0002%** (no-pack control 0.0161%);
  p99 254→234.21 matches control 234.14; mean luma 123.23 is within 0.63 of control and
  0.41 of the global 1/32 workaround.
- Visual review: chandelier texture/detail preserved, packed normal-map relief on columns/
  floor visible, no large white streaks or emission smears; subtle warm glow remains.
  Compared with global scale 0.03125: MAE 1.42/255 (p99 diff 27); vs pack emission-zero:
  MAE 1.21 (p99 21); vs no-pack control: MAE 1.94 (p99 32).
- Calibrated arm is a single hero capture; fps 47.6 vs other runs 50–57 (one-pass noise; not
  a performance claim). No renderer code/default/ABI change.

## Evidence / follow-up

- `docs/evidence/labpbr-pack-calibration-20261221/`: calibrated pack zip, calibration.json,
  summary.json, runtime JSONL, captured PNG.
- Original pack remains in ignored `.eval/packs/` for future tests; calibrated copy was
  removed from the factory instance and `options.txt` restored to `resourcePacks:[]`.
- Candidate is pack-side only: arbitrary packs still need renderer-side per-texel emission
  calibration or pack authors to author lower `_s.A`. Known pack gaps (missing emission on
  some textures, custom UV rotation/mirrored models) remain open; broad multi-scene review
  and owner decision precede any promotion.

## Helper updates after RedstonePBR 1.1.0 testing (2026-12-22)

- **False-positive fix:** only `_s.png` files under `textures/block/` or `textures/labpbr/`
  are treated as specular sidecars and alpha-calibrated. The PR pack's
  `assets/minecraft/textures/particle/sga_s.png` is a normal particle texture whose name
  merely ends in `_s.png`; it is now copied byte-identical. On the 1.1.0 full pack the old
  helper reported `specularPngs=1323`/`sentinel255Preserved=8`; corrected stats are
  `specularPngs=1322`/`sentinel255Preserved=0`, with 58,118 non-sentinel alpha texels changed
  at factor 1/32.
- **New `--minimal` option:** keeps only `assets/minecraft/textures/block/`,
  `assets/minecraft/textures/labpbr/`, `redstone_pbr/`, `pack.png`, and `pack.mcmeta` with
  the atlas `filter` block removed. This reproduces the canonical minimal PR1.1.0 pack that
  renders banners correctly under current main (`4075` entries kept, `10358` bundled vanilla
  assets skipped). Command:
  `python eval/labpbr_pack_calibrate.py <PR-zip> <out.zip> --factor 0.03125 --relocate-sidecars --minimal --json`.
  The generated archive is payload/meta identical to the archived minimal pack in
  `docs/evidence/pr110-pack-test-20261222/` (SHA-256 `45bd6dce81b669ba…`, 3,396,090 B);
  only ZIP container metadata differs from the earlier manual archive.
- New tests: `test_particle_suffix_is_not_treated_as_a_specular_sidecar`,
  `test_minimal_strips_bundled_assets_and_filter_but_keeps_pbr_payload`. Pack-helper suite
  **6 tests PASS**; full eval suite **126 tests, 1 skipped, PASS**. No renderer/Java/default
  change.

### Correction: the particle false positive was the black-banner bug (2026-12-22)

- The old helper's alpha scaling of `particle/sga_s.png` was not harmless: under this
  renderer it turned colored standing banners **black** (Foundry/Vista). That corrupted
  particle was present in every earlier full-pack build, including the no-atlas/no-shader/
  no-entity/no-models variants, which produced the temporary incorrect attribution to the
  bundled vanilla asset tree.
- Rebuilding the **full** PR1.1.0 pack with the fixed helper
  (`--factor 0.03125 --relocate-sidecars`, no `--minimal`) leaves `sga_s.png` byte-identical
  (`sha256` prefix `9d70856a97d3`) and renders banners colored correctly. Artifact
  `RedstonePBR-1.1.0-em1_32-relocated-v2full.zip`, 8,200,725 B, SHA-256
  `952c749475b6f89f1f6e7b1ae3837e2c4197553b3283fcde43f362cf062e1d3c`, entries14,433,
  specularPngs1,322, relocatedSidecars2,644, nonSentinelAlphaChanged58,118. Foundry full5:
  luma `[140.0,111.9,121.9,144.4,83.5]` vs control `[139.8,111.5,122.4,144.6,83.1]`, hero
  MAE0.90, all capture OK/warnings[]; log `sprites=1332 labpbr_s=1322 labpbr_n=1322
  decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=64075`.
- `--minimal` remains a compact alternative (banners also correct), but is no longer required
  for banner correctness. Use the full fixed-helper or minimal relocated+calibrated pack.
- **Clean-template caveat (round 26):** after resetting the factory world from FrozenAB2, the
  full fixed-helper pack still induces extra beige slabs in Horde hero, horizon hills in
  Foundry hero and a Horde `settle timeout (TLAS never stopped growing)` warning, while the
  **minimal** relocated+calibrated pack is clean (Horde full5 warnings[], pure sky, hero142.6
  vs control142.9 MAE0.73; clean-world Foundry warnings[] heroMAE0.73). Therefore minimal
  payload is the canonical current-main non-vanilla test vector; the full pack's residual
  bundled-asset environment artifact is not yet fixed/promotion-ready. Details in
  `docs/PR110-RESOURCEPACK-TEST-20261222.md` section6.

### Cloud asset root cause and `--strip-environment` (round 27)

- The residual extra slabs/horizon hills are **vanilla clouds supplied by the full pack**.
  Removing only `assets/minecraft/textures/environment/clouds.png` from `v2full` gives Horde
  hero on the reset world luma142.9, `warnings=[]`, pure sky. A pack-provided clouds texture
  renders even though the benchmark pins `renderClouds:false`; the renderer cloud path should
  honor the option regardless of resource-pack presence (renderer fix still open).
- **New helper option `--strip-environment`:** drops all14 files under
  `assets/minecraft/textures/environment/` (clouds/sun/moon/rain/snow/end sky) while keeping
  the full payload. Stats add `skippedEnvironmentEntries=14`; entries14419, specularPngs1322,
  relocatedSidecars2644, nonSentinelAlphaChanged58118. Output
  `RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip`, 8,173,910 B, SHA-256
  `c1d16df8534d0c4f5d7aca20687cd216d01791d9ab8fbd00440a87706616d4ac`, payload identical to
  the manual no-environment variant. Clean-world single Foundry hero: luma140.7,
  **warnings[]**, no horizon hills, **MAE1.67** vs clean control; Horde hero:
  luma142.9, warnings[], pure sky.
- Canonical full-pack command on current main:
  `python eval/labpbr_pack_calibrate.py <PR-zip> <out.zip> --factor 0.03125 --relocate-sidecars --strip-environment --json`.
  Minimal payload (`--minimal`) also excludes environment and is equivalent for clean-world
  testing. New test `test_strip_environment_removes_cloud_textures_but_keeps_full_payload`.
