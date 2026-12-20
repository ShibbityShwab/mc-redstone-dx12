# Final snapshot 2026-12-21 — mc-redstone-dx12 Redstone/path-tracing backlog

Status: **incomplete / goal left active at round 30 of 30.** This is the verified state at the end
of the 30-round goal run, not a claim that every original objective item is finished.

## Build and live state

- Branch `redstone-render`; last code commit **`3010e51`** (this snapshot is a docs commit on top).
- Final release DLL **`renderer/out/dx12_mc.dll`** sha256
  **`13cf6344a82026226ee052c8fc79541432c3cd83a43f3972ecb08be6126a1ea4`**.
- Java mod jar built from HEAD with padded-UV LabPBR atlas origin fix, t14/emission preview support,
  emission debug views and LabPBR 1.3 block-average decode; Java suite **139 tests, 0 failures**.
- Live client `fleet-round29-live`: vanilla factory instance `DX12-26.4-factory`, max-quality all-on
  (path trace, NRC, RR, FSR4 sharpness 100, FG gate 32, RT shadows 8 spp, HDR, LOD 1024/2),
  timing off, **32.5 rendered fps**, masks raw/resolved **1.0000**, clean screenshot
  [evidence/fleet-round29-live-20261221.webp](evidence/fleet-round29-live-20261221.webp).
  Config aligned; options `resourcePacks:[]`; synthetic LabPBR packs removed.

## Verified deliverables in rounds 17–29

### R-002 / R-002-F011 — guides and RR

- Round 17 (`a3df8ba`): found FFX RR drops in-band direct-alpha guides; added dedicated
  RR-independent primary guide **u6** RGBA8_UNORM (`rgb` diffuse albedo 8-bit, `a` coverage bit +
  scalar F0) copied by **`dx12RtPathTraceGuideCopy`** into Java preview `t5`; material debug broad;
  full-primary mechanical.
- Round 18 (`64d6e39`): PT-01 path-primary RR guides **u7** octa normal/roughness B/material type A,
  **u8** sqrt diffuse albedo, **u9** sqrt scalar F0; raster G-buffer fallback size-checked;
  `guides=path-primary` runtime diag; 30.24 fps, `path_trace_rr` 6.581 ms.
- Round 19 (`a1db5fc`): `DX12_RR_PATH_GUIDES=0` A/B control; raster vs path captures differ
  modestly (mean abs 0.9365/255, p99 7, 17.2% pixels >2) with no brightness shift; no perceptual
  quality win claimed. Vanilla full-primary assessed dark/noisy/ragged → experimental only.
- Earlier FSR4 sharpness 0→100 edge A/B and provider overrides stay verified; NRC bridge reaches
  gate 1.0 in sustained live frames (paired short captures vary; fixed-frame A/B still open).

### P-020c/d — atlas/LabPBR, primary emission

- Round 20 (`91bbe2f`): additive **primary-emission u10** RGBA16F channel, new ABI
  **`dx12RtPathTraceEmissionCopy`**, Java `t6`; full-primary adds before ACES, guided adds
  `AcesFitted(emission)` to display-linear output; debug ignores emission.
- Round 21 (`f919484`): `DX12_PT_EMISSION_DEBUG=1|2` and `MATERIAL_DEBUG=emission`; Java
  `_s.emissiveTexels`/native alpha-count breadcrumbs; localized near-zero emission.
- Rounds 23–24 (`aaa1852`, `22dbfdd`): sampled sidecar probe `DX12_PT_LABPBR_DEBUG=rgb|alpha|metal`
  sharing the shading sample; dedicated **t14** RGBA8_UNORM emissive atlas replicated from alpha
  (flag bit 2; SRV 15/UAV base 15/26 descriptors). RGB probe exposed that terrain sampled neutral
  fill, not the synthetic sidecars.
- Round 25 (`783fa94`): **root cause fixed** in Java `LabPbrAtlasLoader`: sidecars were blitted at
  raw `getX()/getY()`, 16 px (mip 4 stitcher padding) off the padded UV basis used by baked quads;
  now origin = `round(sprite.getU0()*atlasSize)`. Runtime `uvOriginPadded=3976 uvOriginPadMax=16px`.
  - RGB probe wall meanRGB **[83.27, 87.37, 0.51]** (was neutral [52.28, 91.62, 0.52]); expected
    synthetic R>G now present.
  - Alpha probe wall mean **75.79/255**, max 100, p99 91, nonzero 92.5% (was 0.46/max 48).
  - Default guided A=0 vs A=100 emissive pack: full mean abs **56.915/255**, p99 155, max 200,
    **77.8% pixels >2**; wall mean **65.63 → 138.41 (+111%)**, grass 94.66 → 113.26; sky unchanged.
    Evidence [off](evidence/fleet-emission-fixed-off-20261221.png) /
    [on](evidence/fleet-emission-fixed-on-20261221.png) (extreme all-emissive palette, not art).
- Round 28 (`363d064`): valid non-emissive mild pack (`_s=(120,128,0,0)` + `_n` bump) vs vanilla:
  full mean abs **1.193/255**, p99 11, max 130, **22.8% pixels >2**; wall 1.024 (means 65.63 vs
  65.83); grass 2.331 (p99 13; 94.66 vs 94.31); sky 0.72 (means 209.60 vs 209.55) — real local
  roughness/normal modulation with no global brightness shift. Evidence
  [mild pack](evidence/fleet-labpbr-mild-20261221.png) /
  [vanilla baseline](evidence/fleet-labpbr-mild-vanilla-baseline-20261221.png).
- Round 29 (`3010e51`): legacy `LabPbrSidecar.average` aligned with LabPBR 1.3: R→roughness,
  G≥230→metal fraction, B carried only, A 1..254→emissive/255 ignored; neutral → 0.6977/178.
  `LabPbrSidecarTest` 13 tests; Java total 139. Block-average F0 heuristic remains (no F0 field).

### Tests, timing, motion, factory

- Final integrated pass (round 27, code unchanged since except Java LabPbrSidecar in round 29):
  `cargo fmt --check` OK; full Rust workspace green — redstone-rt **218**, redstone-ffx **147**,
  redstone-native **88** (+22 ignored), shaders 27+12+8+1; Java **139** after round 29; ABI
  `gen_abi.py --check` **OK**: `java=206 exports=199 manifest=208 orphans=2 implemented=149
  stubs=59 unaccounted=0 additions=9 mode=v2`.
- GPU timing round 26 (`fleet-round26-timing`, `-GpuTiming`, max-quality all-on): **30.3 fps**,
  masks 1.0, zero anomalies/drops; `gpuFrame` mean **30.013 ms** (p95 34.390, max 38.337);
  `path_trace` **14.118 ms** (p95 16.619), `path_trace_rr` **6.622**, `nrc_update` **7.559**
  (p95 8.787), `fsr_upscale` 0.688, `gbuffer` 0.176, `rr_copy` 0.155, `rt_build` 0.107,
  `present_blit` 0.016, `fg_prepare` 0.098. Within noise of round 18 → no measured regression.
- Motion round 27 (`fleet-round27-motion`, `-GpuTiming`, captures during motion):
  moderate 2°/frame **24.4 fps**, 13.88 s, masks 1.0, `gpuFrame` 34.62 ms, **0 anomalies**;
  fast 4°/frame **24.0 fps**, 11.97 s, masks 1.0, `gpuFrame` 35.438 ms, **0 anomalies**;
  BENCH **PASS**; captures reviewed clean, no obvious ghost trails/sky seams. Evidence
  [moderate](evidence/fleet-round27-motion-moderate-20261221.png),
  [fast](evidence/fleet-round27-motion-fast-20261221.png),
  [jsonl](evidence/fleet-round27-motion-20261221.jsonl). No motion-baseline comparison.
- Factory smoke round 26 (`RUN-20261221-022811-40a4f4`): **verdict fail** on fps gate only.
  All guards pass: world reset from template (36 files, sha `eafb3de89ac8`), watcher max stall 0 s,
  no device loss, DRED armed 2 creations/0 removals with breadcrumbs, user save unchanged
  (59 files, 51,480,937 bytes, sha `8cf76fb2107f567c62a472b788b6b0f2203664328268ad8ca83ad1fe0067d91f`).
  `smoke.check` attempt 1 −72%, attempt 2 **37.5 fps (−68.4%)**; masks raw 0.3127 / resolved 0.3057
  coverage ok; baseline invalidated (DLL `13cf6344a8202622` vs `57c15dcdabcc276f`, jar
  `1f1823efb399b1e2` vs `3a7ec822e6d7ec14`). Report copied
  [evidence/factory-smoke-round26-20261221.json](evidence/factory-smoke-round26-20261221.json).

## Open items (why the goal is not complete)

1. **Factory smoke pass:** fps gate still fails vs old/invalidated baseline; guards pass. Needs
   refreshed baseline or funded fps investigation. `factory/policy.json` ABI additions pins are
   stale/owner-gated; ignored GPU probes in `path_trace_gpu.rs` were compiled/enumerated, not run.
2. **LabPBR production look-dev:** only synthetic extreme uniform packs tested; no realistic
   LabPBR resource pack run. Coloured-metal F0 not carried by guides (scalar F0 replicated);
   sidecar padding texels are neutral (not edge-extruded); exact block-average dielectric F0
   remains the old heuristic; `_s/_n` mip-0/first-frame only.
3. **Full-primary preview** is an experimental debug route: dark, noisy/ragged silhouettes,
   primary emission now present but no texture/entity carrier; default remains guided raster.
4. **NRC F-013-A:** default ON bridge reaches gate 1.0 on sustained live frames; short benchmark
   capture gate fluctuates with resets; paired fixed-frame on/off attribution still incomplete.
5. **Secondary dielectric** bounded to one secondary dielectric event per ray; no recursive
   media stacks/rough refraction/dispersion/caustics/secondary NEE; cost reduction modest.
6. **P-021 geometry:** TLAS entities/particles are tagged AABB proxy cubes (shared 12-tri BLAS),
   not skinned/block-entity/held-item/textured-particle meshes; block entities/held items absent.
7. **Timing coverage:** world/raster generic draws lack per-pass GPU labels; no validation-layer
   overhead A/B; client frame pacing/factory fps issue unresolved.
8. Owner gates untouched: shipped defaults, `upscale_sharpness` fallback 60, merge to main.

Primary evidence and narrative: [FLEET-WAVE-2026-12-20.md](FLEET-WAVE-2026-12-20.md),
[STATUS.md](STATUS.md), [PATH-TRACE-PREVIEW-MODES.md](PATH-TRACE-PREVIEW-MODES.md),
[PT-08-PRIMARY-EMISSION.md](PT-08-PRIMARY-EMISSION.md), [PT-01-RR-PATH-GUIDES.md](PT-01-RR-PATH-GUIDES.md),
[renderer/docs/P-020c-LABPBR.md](../renderer/docs/P-020c-LABPBR.md), `docs/evidence/`.
