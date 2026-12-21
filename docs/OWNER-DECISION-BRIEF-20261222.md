# Owner decision brief — open approvals and measured candidates (2026-12-22)

Campaign goal remains **active**; nothing in this brief is promoted automatically. This is
the concise approval queue after rounds 1–39, with evidence locations for each choice.

## 1. Proxy-fix clean showcase baseline (approve promotion)

**Candidate (round48, corrected cloudStatus pin):**
`docs/evidence/showcase-baseline-clean5-20261222-candidate/`

- Fresh-reset FrozenAB2, no pack, cloud-pinned all-on 2560×1440 under real MC26.4
  `cloudStatus:"false"` pin: `clean5-20261223-*` **29/29 captures OK, 29/29 warnings[]**;
  Foundry/Vista banners colored; Horde pure sky/no slabs; log `blockEntities=0`, particles
  proxied up to64. One-pass fps means Atrium43.8/Forge45.0/Horde53.8/Foundry59.5/Cavern56.6/
  Vista63.5. Vs clean4 MAE mean6.01/min0.40/max26.02 (moving timing); static heroes0.57–1.04.
- Contents: six baseline rows, six hero PNGs, image envelope **14,694 B** (29 shots).
- Gate self-check: `--tag-prefix clean5-20261223 --image-health` → exit0 **PASS**,
  expected/checked/unique29/29/29, **245 checks, 0 failures**.
- Supersedes `showcase-baseline-proxyfix-20261222-candidate` (clean4, captured under broken
  legacy cloud pin; envelope14,682B) and older candidates. Doc
  `docs/SHOWCASE-BASELINE-CLEAN5-CANDIDATE-20261222.md`.
- Shipped baseline/gate defaults and original v1 untouched. Older
  `showcase-baseline-clean-20261222-candidate` is superseded (black-banner frames).
- Fix behind it: `8f7c1be` block-entity kind-3 proxies opt-in default off; rollback
  `DX12_PT_BLOCK_ENTITY_PROXIES=1`. Trade-off: removes flat block-entity AABB proxies from
  path-trace TLAS all-ray approximation; hybrid raster still renders real entities. Native
  shadow self-hit fix remains preferable long-term.
- Doc: `docs/BANNER-PROXY-OPTIN-FIX-20261222.md`,
  `docs/SHOWCASE-BASELINE-PROXYFIX-CANDIDATE-20261222.md`.

**Decision requested:** approve promoting this candidate (rows/envelope/hero PNGs) or keep
v1 until a native shadow-bias fix restores block-entity proxies.

## 2. Canonical RedstonePBR 1.1.0 non-vanilla pack (approve canonical vector/promotion)

**Artifact:** `.eval/packs/RedstonePBR-1.1.0-em1_32-relocated-noenv-v3.zip` (scratch,
ignored; reproducible from PR source artifact via fixed helper):

```
python eval/labpbr_pack_calibrate.py .eval/packs/RedstonePBR-1.1.0-pr.zip <out.zip> \
  --factor 0.03125 --relocate-sidecars --strip-environment --json
```

- Source PR artifact 8,165,862 B sha256 `6af42862…`; helper relocates `_s/_n` sidecars
  under `textures/labpbr/block/`, scales only block/LabPBR specular alpha to1/32 (zero/255
  sentinels preserved; particle `sga_s.png` untouched), and strips14 environment textures
  because the renderer currently renders pack `clouds.png` even with `renderClouds:false`.
- **Final hardened main full29 (`pr110final`, jar58698790): all29 captures OK, all29
  warnings[]** — no Horde settle warning; vs clean4 control MAE mean5.17/min0.59/max22.40,
  static heroes Atrium1.13/Forge1.19/Horde0.69/Foundry1.11/Cavern0.87/Vista0.68-0.78;
  mean luma109.75→110.00, p99 unchanged220.52, all≥245 mean **0.0082→0.0082%**, dark<8
  .3034→.2847%. Earlier `pr110fix` run had one transient Horde settle warning which did not
  reproduce in focused Horde5 retry (all5 warnings[], hero MAE0.91).
- Visual/compare final hardened main vs clean4 control: MAE mean5.17/min0.59/max22.40
  (max is moving Vista pan); Horde hero0.69, Foundry hero1.11, Vista static0.68/0.78;
  mean luma109.75→110.00, p99220.52→220.52, all≥245 mean0.0082→0.0082% (pack max shot
  0.1274%), dark<8 .3034→.2847%; banners colored, no pack clouds/slabs/hills. One-pass fps
  Atrium41.8/Forge43.7/Horde51.4/Foundry60.8/Cavern56.3/Vista62.4.
- Full unmodified PR artifact is **not** clean/promotion-ready: renders pack clouds/horizon
  slabs and has1/32-alpha emission clipping issue; raw/full variants remain historical.
- **Cloud pin fixed round47 (`scripts/bench.ps1`):** MC26.4 reads `cloudStatus`, not legacy
  `renderClouds`; benchmark now pins/restores `cloudStatus:"false"` too. Full calibrated
  v2full pack retaining environment textures renders pure sky/no slabs in Horde hero
  (Horde showed intermittent legacy built-count TLAS settle-timeout warnings; v2full vs noenv differ only14 environment textures, so not payload loading). `--strip-environment` is no
  longer required for benchmark cleanliness; noenv-v3 remains validated recommended vector.
  Doc `docs/CLOUD-OPTION-PIN-FIX-20261222.md`.
- Open material work: audit `docs/LABPBR-CHANNEL-DECODE-GAP-20261222.md` — roughness/F0/metal/emission/normal
  relief consumed, but `_s.B` porosity is decoded-only (SSS>64 dropped), `_n.B` AO is
  decoded-only, height/parallax `_n.A` undecoded. New shading terms + GPU A/B + raw channel
  probe sweep still required.
- Docs: `docs/PR110-RESOURCEPACK-TEST-20261222.md`,
  `docs/LABPBR-PACK-CALIBRATION-20261221.md`; evidence
  `docs/evidence/pr110-pack-test-20261222/` (canonical/pr110fix-full-* JSONLs, retry,
  summary).

**Decision requested:** approve `--strip-environment` relocated+1/32 calibrated payload as
canonical shipped channel, or require renderer cloud-option fix first.

## 3. Exposure 0.8 carrier review candidate (approve or reject; default stays1.0)

- Clean cloud-pinned29 paired review: both arms29/29 capture OK/warnings[]. Luma down in
  29/29, mean109.69→99.32 (−9.45%); luma≥220 2.627→0.774%; all≥245 .0111→.0033%;
  dark<8 .423→.417 no crush; fps noise. Default unchanged at1.0.
- Doc/evidence: `docs/CARRIER-EXPOSURE08-PINNED-20261221.md` and corresponding evidence
  folder referenced there.

**Decision requested:** owner look approval; not a correctness blocker.

## 4. Rigid block-entity mesh branch (ABI decision required before any merge)

- Branch `rigid-mesh-perf`, commits ahead5 / behind main90 from merge-base `00743e4`:
  `0b042bc` opt-in P-021d rigid block-entity triangle meshes in TLAS with box fallback
  (new export), `3dcada6` per-owner tessellation cache/canonical order/hash-upload throttle/
  BLAS stats, plus docs `9fb616c` and NRC/LOD commits. Default main behavior remains proxy
  cubes; branch is opt-in (`DX12_PT_RIGID_MESHES=1`, path trace only).
- Diff ~34 files / +4,465 lines including new ABI export
  **`dx12RtPathTraceSetRigidMeshes`** (24-float triangle records, max4096 triangles, merged
  opaque BLAS, flat dynamic shading only/no textures/alpha) and `dx12RtPathTraceSetEntityBoxes`
  semantics/box records; this changes the pinned ABI surface and requires owner approval.
- Branch is stale vs main (90 commits behind) and has **not** been rebased, merged, or
  independently verified under current proxy-fix/capture-settle main. Existing proxy-cube
  default stays unchanged.

**Decision requested:** approve ABI addition and a fresh rebase/verification slice, or defer
rigid meshes and keep proxy cubes. Do not merge the branch as-is.

## 5. Still-open engineering priorities (no approval needed to investigate)

- Native shadow-ray bias/self-proxy fix to potentially restore block-entity proxies without
  banner blackening.
- Renderer cloud-option handling with pack-supplied `textures/environment/clouds.png`.
- LabPBR PR1.1.0 porosity/SSS/height/AO decode and channel validation beyond emission and
  normal/relief already exercised.
- NRC deadband cost validation: long-warmup blockers (target mismatch, training nan/tail,
  streaming warnings, flicker) remain; default NRC unchanged.
- Full-primary history validity: validate knob changes frames but dark coverage holes/HDR
  clipping remain (MAE60.7–69.1 vs guided); opt-in non-candidate.
- Parallel two-client capture defects (present-dump blur/icon garbage, stale wrong
  palettes) are fixed; one hardened full58-row run was clean (`q-settle6`) but a second
  `q-settle7` was not (5 Horde TLAS settle warnings; Cavern i2 darker reflection/tunnel).
  Lane remains diagnostic/quality-only, serial matrix trusted.

## Current stable handoff (end round49)

- Main **`a0e4942`** (pushed; docs tip, code/bench unchanged through round52). Canonical known-good artifacts: jar **`58698790…`** (Java198
  tests), DLL **`02877688…`**; restored to factory, default DX12-26.4 instance and both
  deploy pick paths (`renderer/out/dx12_mc.dll`, `renderer/target/release/redstone_native.dll`).
- Latest gates on fixed bench (round47; bench fix `78e1c3b`): unit
  `RUN-20261222-053507-8dc617` PASS23; smoke retry `RUN-20261222-053840-7d192f` PASS10 —
  217.9 fps (+2.3%), maskRaw.303 (−1.5%), maskResolved.300 (−0.8%), packaged jar metadata
  hash `2de6fab2…` embedding the same canonical DLL; `CHECK RESULT: PASS`.
- Clean5 baseline candidate under real `cloudStatus` pin: `clean5` fresh-reset no-pack
  full29 **29/29 captures OK, 29/29 warnings[]**, envelope14,694B, gate self-check PASS
  29/29, 245 checks/0 failures (rechecked round53 PASS). Offline eval tests on round53:
  **130 tests OK, 1 skipped** (3 new cloudStatus-pin contract tests added round54). Canonical `noenv-v3` pack full29 `pr110final`: 29/29 OK,
  all warnings[], MAE mean5.17, static heroes0.69–1.19.
- Factory world reset from FrozenAB2 template hash OK, no test pack, `resourcePacks:[]`,
  clouds true/128, no residual cloudStatus, playable profile aligned. Tracked live client
  **PID11172** (owned48) in-world live-forest all-on with canonical jar/DLL: launch row
  56.7 fps, masks1.0000/0.9990, capture yes; FG rendered1278/presented2279 uplift1.78×,
  prepareOk1278/1278, guard released, HUD failures0; vanilla atlas sprites1332 flags0.
