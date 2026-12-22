# RedstonePBR 1.1 + merged shading — candid status handoff (round 74)

## What is ready

- Pack branch `feat/redstone-pbr-1.1` (`64adcaf`) and final archive
  `RedstonePBR-1.1.0.zip` (8,202,794 B, sha256 `a466b0ea…`) load live on current main:
  `sprites=1332 labpbr_s=1322 labpbr_n=1322 decodeFail=0 flags=3`, all renders complete with
  no warnings.
- Integration worktree `.agents/worktrees/pbr11-merge`, branch `integration/pbr11-merge`,
  merge commit `67c5e79` (main `b0ff8b7` + branch), clean merge. Worker `pbr11` Java build
  passes 217 tests; Rust build DLL `51ffd7c4…` (3,880,960 B); `redstone-rt` 241 passed /
  0 failed / 15 ignored; `redstone-shaders` 48 passed / 0 failed. Worktree clean, not merged
  to main.
- Calibrating the **final archive itself** with `eval/labpbr_pack_calibrate.py --factor
  0.03125` produces `.eval/packs/RedstonePBR-1.1.0-final-em1_32.zip` (8,200,643 B, sha
  `7aeef1c9…`): 1,322 specular PNGs scaled, 58,118 non-sentinel alpha values changed,
  493,818 zero alpha preserved, relocation 0. On merged shading this fixes highlight
  clipping: Atrium hero luma123.2 p99 234.1 all≥245 0.0%, Foundry hero luma140.5 p99 219.5
  all≥245 0%; focused Atrium/Foundry 10/10 captures OK warnings[] on clean runs.
- Current main canonical runtime remains jar `58698790…` / DLL `02877688…`; factory gates
  from round47 unchanged (unit PASS23, smoke PASS10) because main only advanced docs/evidence
  since then.

## Release blockers (not fixed)

1. **Intermittent dark/black banners under the path-trace preview.**
   - Same merged build + calibrated final pack alternates coloured vs black banners across
     identical fresh-reset Foundry runs (e.g. mergedcal black, mergedcal2 coloured;
     refresh1 coloured, refresh2/3 black).
   - All path-trace proxies disabled (`DX12_PT_PROXIES=0`, confirmed in log) still black.
   - RT shadows off (`rt_shadows=0`) colours banners but disables the driver entirely/plain
     raster and emits diagnostic warnings; clean path-trace-off hybrid (`hybridclean`)
     colours banners but its stripped legacy profile produces severe shadow artifacts.
   - Late refresh of `colorCopy` immediately before path preview did not fix (1 coloured /
     2 black).
   - NRC path bridge off gave two coloured runs, but its correction is hard-bounded ±4% and
     zero on black, so that is unproven/timing only.
   - Guided modulation ON (`DX12_PT_GUIDED_MODULATION=1`) still shows dark banners (ambient
     lifts them above dark<8 so that metric reads 0.0%) and introduces pink ghost artifacts
     near lamp particles.
   - `dx12DumpTextureToFile` / `dx12ReadbackTexturePixels` are intentional native stubs, so
     carrier evidence cannot be read back without implementing a native readback/dump path.
2. **Guided-off parity gap.** Default guided preview has guided modulation OFF; the preview
   returns the raster carrier unchanged plus additive emission only. Merged branch LabPBR
   shading (porosity roughness, SSS wrap, height-weighted AO) feeds path-trace signals that
   do not visibly alter the shipped guided-off carrier. Even after banners stabilise, a
   validated guided-modulation/full-primary route is needed for visible material shading;
   guided-on was negative this round (ghosts/dark banners).

## Next engineering steps that would settle blockers

- Implement a real native texture readback (or texture→staging dump) for `color` and
  `colorCopy`; borrow the working back-buffer readback machinery in `state.rs`
  (`readback_surface_pixels` / `read_back_buffer_bytes`) or `gpu` copy helpers. Dump on a
  black-banner run before preview writeback to decide whether the live colour target is
  already black or the carrier copy is.
- Test preview tonemap writing to a separate target so writeback cannot self-sustain a
  black banner state across frames.
- Do not promote the calibrated final archive or merge the shading branch to main until a
  repeated fresh-reset run gives stable coloured banners and a visible measured material
  gain over the clean5 baseline.

## Live state at round 74 start

- Canonical factory running (PID 4676 from round73 verified): in-world live-forest all-on,
  canonical jar/DLL, no pack, options true/128 no cloudStatus, world template hash OK,
  launch62.2 fps masks .9990/.9910, steady FG1206/2123 uplift1.76× prepareOk1206/1206 guard
  released HUD failures0.
- Latest detailed experiment log lives in `docs/FINAL-PACK-LIVE-TEST-20261222.md` and
  `docs/RTX-PARITY-CAMPAIGN-2026-12-21.md`; evidence in
  `docs/evidence/redstone-pbr-1.1-final-zip-20261222/`.

## Addendum after rounds 75–78 — timing-sensitive preview defect (latest conclusion)

- Disabling the path-preview additive emission term exactly
  (`DX12_PT_PRIMARY_EMISSION_SCALE=0`) gave **3/3 coloured** fresh Foundry runs
  (dark<8 .540/.542/.541%, warnings[]). A visually negligible non-zero scale
  (`0.000001`, log-confirmed) brought the **black banners back** (dark<8 1.436%,
  warnings[]). The difference is most likely compiler constant-folding removing/retaining
  the emission load/add and changing workload/timing; a finite positive 1e-6 contribution
  cannot turn coloured cloth pure zero, and NaN would persist at either scale.
- Guided modulation ON (`DX12_PT_GUIDED_MODULATION=1`) was negative: be-pan banners still
  dark (ambient lifted them above dark<8 so the metric read 0.0%, visual inspection needed)
  and lamp flyover showed pink flame/smoke ghost artifacts.
- The native dump/readback APIs are intentional stubs (`exports/w3.rs` lines96–107,122–129),
  so carrier readback evidence needs a new native helper. A bounded synchronization/fence
  experiment between raster colour completion and the preview carrier copy is the next
  concrete test; no code/default was changed.
- Live factory canonical verified after rounds 75–77: PID12952, owned48, launch53.2 fps,
  masks1.0/1.0, FG1115/1954 uplift1.75, prepareOk1115/1115, guard released, HUD failures0.
