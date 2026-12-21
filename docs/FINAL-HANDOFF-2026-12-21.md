# Redstone renderer — verified state and handoff (2026-12-21, round 90)

> **Later campaign checkpoint (2026-12-21 evening):** see
> [`docs/RTX-PARITY-CAMPAIGN-2026-12-21.md`](RTX-PARITY-CAMPAIGN-2026-12-21.md) for the
> RTX-parity round-1 closeout: integrated opt-in look-dev knobs, 29-shot regression gate,
> NRC deadband protocol, Foundry hero v2, measured Atrium exposure root cause/A-B, the
> two-client quality-pass capture defect report, final factory unit/smoke PASS runs, and live
> all-on tracked client hand-back. Defaults and ABI pins remain unchanged (208 natives / 11
> additions). 

## Later performance update (rounds 108–107; `main` = `9babd82` + this note)

- **World subpass GPU labels** (`c97d3e0`): seven appended labels ordinals16–22 (`world_sky`,
  `world_clouds`, `world_water_mask`, `world_outline`, `world_see_through`,
  `world_always_on_top`, `world_always_on_top_depth`). `world_sky` observed0.033–0.036ms,
  anomalies0/drops0; other six absent at the forest pose.
- **Default path-RR skip** (`7a0e6c4`): guided passthrough has no consumer of RR-denoised four
  buckets, so the 4-signal RR dispatch is skipped unless `DX12_PT_FULL_PRIMARY=1` or
  `DX12_PT_RR_ALLOW=1`. Forest profile GPU frame **25.12→18.56ms (−26%)**, fps **36.64→41.84**.
- **NRC training cadence and grid A/Bs** (`3bc96cf`, `9cc5789`): no fps gain adopted; training
  cadence changes saved only ~0.47ms; lower NRC grid cut nrc_update but rendered fps stayed ~40.
  Max-quality `nrc_train_every=1`, `nrc_res_div=1` kept. Remaining measured cost is NRC full-grid
  inference + path trace; possible next engineering is NRC-only path-signal mode.
- **LOD is the hidden live fps bottleneck** (`9babd82`): forest profile LOD on41.84 vs LOD off
  **51.37fps (+22.8%)** with app GPU frame unchanged18.56→18.18ms; live long-session rendered fps
  was ~18 with LOD on (continuous LOD rebuild queues hundreds, 400k+ samples, 5.7GB working set)
  and became **~55–57 rendered fps / ~110–114 presented fps** with FG uplift1.85–1.91 on the
  **LOD-off live trial**. Current live `fleet-round57-live-perf-nolod`: DLL `ea778169…` + jar,
  max-quality all-on incl. rt_path_trace=1/FG guard/path-RR skip/NRC full grid/HDR/100%, **LOD off**;
  garden launch39.2fps, masks1.0/1.0, config aligned. LOD off is the factory shipped default;
  no product default changed by the trial. New leaf `lod-rebuild-overhead` tracks fixing LOD
  worker cost so distant LOD can return.
- Evidence: `docs/evidence/fleet-forest-perf-profile-before-after-20261221.json`,
  `fleet-forest-nrc-cadence-20261221.json`, `fleet-forest-nrc-resdiv-valid-20261221.json`,
  `fleet-forest-lod-ab-20261221.json`.

**Final delivery status:** the verified branch was fast-forward merged to `main` and pushed to
`origin/main` at **`b2e1a6f`** (code/factory tree `683642a` plus docs record). Both owner-approved
factory gates now pass:

- unit tier `RUN-20261221-162438-c3c95f`: **PASS** (45.97 s; only advisory context-budget warning);
- smoke tier `RUN-20261221-163037-2679b9`: **PASS** (142.85 s, gateFailures[]; attempt1 launches
  219.1/164.3/182.6 fps, median182.6 spread30.0%, −14.3% vs same-protocol baseline213.0 within15%;
  maskRaw0.315 +2.5%, maskResolved0.307 +1.4%; guards/watcher28 samples max stall0s, save unchanged).
- Factory ABI pins are 210 total exports (199 frozen + 11 v2), 208 Java natives, 11 additions.
- `bench/baseline-smoke-fps.json` records the owner-approved same-protocol robust baseline213.0fps
  (median of six final-build launches); `check.ps1 -Fast` uses it for fps while masks stay on the
  matrix baseline. The signed `bench/baseline-matrix.jsonl` was left untouched because its standard
  short-window protocol measures ~119fps on the same build and its recorder refuses rows with the
  intentionally skipped RR `maskHand`.
- Latest live after merge: `fleet-round53-live-main` on DLL
  `de0fb5f03dc167802aeb394df59b435bea088ff24736a585a55865593500d9dd` + jar, garden pose,
  max-quality all-on incl. rt_path_trace=1, FG guard, RR/NRC: 26.9 fps launch row, masks
  raw/resolved1.0000/1.0000, capture ok, config aligned all-on.

This is a point-in-time handoff, not a claim that the full long-term objective is complete.
Git branch `redstone-render`; latest source commits in this span: `54ab48d` (guided modulation
default off), `5cada08` (material section hash growth), `5846ebd` (RR input contract fixes +
raw-guided opt-in bypass), `b6d6b05` (runtime evidence), `9c973cb` (NRC fixed-gate tail closure).

## Live client

- Latest tag `fleet-round52-live` (after final factory smoke); native DLL rebuilt by the smoke run:
  `de0fb5f03dc167802aeb394df59b435bea088ff24736a585a55865593500d9dd` + new jar
  (`redstonerender-1.6.jar`, 167 Java tests green). Earlier validated build
  `0885eb99e8ab1e3e733bb06a668b8eef5c3b15c8db7a5bcc6cf35a844e7ca601` has the same source; only
  build identity differs. Fresh launch row 24.9 fps masks1.0/1.0 capture ok.
- Garden pose, max-quality all-on: `rt_path_trace=1`, `amd_fg=1` + FG interactive guard, RR
  (`rt_denoise=1`), NRC (`rt_nrc=1`), RT shadows, reflections/sky/lights, HDR, LOD 1024 quality2,
  HUD native, render_scale100. Row: 29.9 fps, masks raw/resolved 1.0000/1.0000, capture ok.
- Guided path modulation is OFF by default (`DX12_PT_GUIDED_MODULATION` unset); additive specular
  scale 0.0. Path tracer, RR, NRC bridge, emission add and full-primary still run.
- Background live captures after user movement were clean on this and the preceding fix build:
  `docs/evidence/live-round50-clean-forest-20261221.webp`,
  `docs/evidence/live-round51-clean-birch-20261221.webp`.

## User-visible bug: white lagging mask / coloured tent tint

Corrected diagnosis in `docs/GUIDED-PREVIEW-GHOST-2026-12-21.md` and
`docs/RR-PATH-GHOST-AUDIT-2026-12-21.md`:
- Earlier flatbox ablations were invalid because scenario-level profiles overrode launch
  `-Overrides`; only `lod_enabled` applied. Retracted all conclusions from those rows.
- Corrected `effectiveConfig`-verified A/B (quartz flatbox): `amd_fg=0` still ghosts (FG guard also
  engaged on user strafing `trans=0.367 blocks` while overlay persisted); `rt_nrc=0` still ghosts;
  `rt_path_trace=0` clean; `rt_denoise=0` (RR off) almost clean.
- Ghost = additive diffuse-gain/tint/ambient/specular modulation of RR-denoised four path signals
  over the raster carrier. RR's non-mean-preserving block-scale structure in the diffuse bucket is
  imprinted on flat walls; temporal accumulation explains the lag/refill. Root cause inside the
  signed RR provider remains unproven (learned filter response to out-of-distribution raw input
  is the leading hypothesis).
- Fix: default guided modulation passthrough (emission only); `DX12_PT_GUIDED_MODULATION=1` now
  uses raw path signals (native four-signal RR bypassed for that preview); `DX12_PT_RR_ALLOW=1`
  re-enables RR-guided preview experimentally. Runtime: default clean; raw opt-in clean
  (`flatbox2400-modraw-clean-20261221.png`, 55.1/60.9 fps, masks1.0); RR-allowed still ghosts
  (`flatbox2400-modrrfix-ghost-20261221.png`).
- Scripted translation/stop regression on relocated quartz room (`x=2400.5,z=2399`, >=564 blocks
  from gfx arena poses), default build, amd_fg=0 for rendered frames, rt_path_trace/denoise/nrc on:
  strafe-stop clean wall 38.3 fps masks1.0 (cam x2400.93, 125 motion frames); forward-stop 34.7 fps
  masks1.0; strafe-while-moving clean 40.3 fps masks1.0; warnings[]. Evidence
  `docs/evidence/flatbox2400-strafe-stop-clean-20261221.png`,
  `flatbox2400-strafe-moving-clean-20261221.png`, `flatbox2400-default-clean-20261221.png`.
- RR input-contract corrections (not the ghost cure, retained): indirect alpha miss distance is
  65504 sentinel (not 0); bounce-0 diffuse has `1/(1-pSpec)` weight. Shader crate compiles, rt223
  tests, ffx160 tests, Java167 tests green; DXC guided variants green.

## Other completed slices in this span

- **Coloured-metal F0 (`a1545b9`)**: RR u9 specular guide now `sqrt(F0.rgb)`; new ABI
  `dx12RtPathTraceSpecularGuideCopy` copies u9 to preview t8; guided/full-primary/denoise/debug
  use float3 F0 (scalar fallback). Metallic LabPBR pack material-debug `f0` showed true per-material
  colour F0 (`flatbox/fleet-coloured-f0-debug-20261221.png`). ABI verified
  `java=208 exports=199 manifest=210 implemented=151 stubs=59 additions=11`.
- **Proxy geometry live acceptance (`ed34893`)**: garden logs `blockEntities=3 particles=61 boxes=64`
  empty hand; forest logs with glow berries `heldItems=1 particles=21..38 boxes=22..39 cap=64`.
  Timeline `block-entity-proxies` closed. Real skinned entity meshes remain future work.
- **Material section hash hang fix (`5cada08`)**: fixed 4096-slot hash spun forever on 4097th
  unique section; live diag ended at `section grids: 4096`. Now grows to `max(4096,
  next_pow2(2*nodes))`, published via `sectionHashSlots`; 4100-section regression passes. User's
  session stop was internet loss, not proven caused by this, but the hazard was real.
- **NRC fixed-gate tail closed (`9c973cb`)**: RESET#4 at frame4174/4180 is the route-exit init
  reset after leaving the path-trace bridge, not an in-lock reset; 63 periodic lines gateLock=fixed
  through4140; new simulated-session test covers reset conditions and re-entry.
- **Flatbox lab bug fixes**: row commands now run on server thread with latch (render-thread calls
  never materialised); scenario profiles removed so launch overrides apply; scenarios relocated to
  x2400; `factory/gpu-probes.json` classifies three manual DXR probes. `99a41c6`, `9b19d74`.
- **Factory unit tier**: after fixes, only owner-gated ABI pins fail (`static.abi_contract`,
  `static.abi_stub_audit` expect 10 additions/200 natives; tree is 11/208).

## Open items / owner decisions

**Pre-approval factory smoke run `RUN-20261221-155125-3932df` (historical; superseded by the passing run above):** verdict
`fail`, sole gate `smoke.check` fps versus stale baseline; attempt1 median213.9 fps spread13.0%,
masks.323/.316 PASS; attempt2 median212.1 fps spread3.5%, masks.307/.302 PASS; guards and
no-regression log checks all pass (world reset/save unchanged, 58 watcher samples no stall/device
loss, DRED6 creations0 removals). Summary `docs/evidence/factory-smoke-final-20261221.json`,
logs `factory-smoke-final-a1-20261221.log` / `-a2-20261221.log`.

1. **Owner approval requested:** refresh factory ABI pins to 11 additions/208 natives and smoke
   fps baseline to robust three-launch median 212.6 fps (spread 8.4%; stale baseline 118.8 fps,
   +79%). Baseline was invalidated by changed build hashes; do not silently edit owner gates.
2. **Final factory smoke/integration run on current DLL/jar** not yet performed; requires taking the
   live client and factory world reset. Unit tier should be rerun on quiet client after pin approval.
3. **Full-primary** (`DX12_PT_FULL_PRIMARY=1`, opt-in) still experimental: auto exposure + guide-edge
   3x3 denoise + ACES/Reinhard landed earlier; noisy/ragged/no carrier, costs +~3.9 ms denoise and
   ~0.8 ms auto-exposure vs manual; not default-look-dev complete.
4. **RR-guided path modulation** remains experimental/ghost-prone; raw-signal opt-in is the safe
   path. Root cause inside signed RR provider unproven; possible future work: guide-confidence/energy
   gating, motion reset pulse for path RR, or provider config experiments.
5. **Real skinned entity/block-entity meshes**: proxies only (boxes) for now; held-item and
   block-entity proxies observed live; true meshes not implemented.
6. **Realistic LabPBR coloured-metal look-dev** still synthetic-pack validation only; no production
   material tuning claim.
7. **Extra world-subpass GPU timing labels** (water mask, sky/clouds, OIT, LOD, HUD) still
   unlabeled; solid/main world_raster scope exists.
8. **Factory ABI/GPU probe/context budget** items; main unit failures are owner pins only.

## Commands and references

- Facts and round-by-round evidence: `docs/FLEET-WAVE-2026-12-20.md`, `docs/STATUS.md`,
  `docs/RR-PATH-GHOST-AUDIT-2026-12-21.md`, `docs/GUIDED-PREVIEW-GHOST-2026-12-21.md`,
  `docs/NRC-FIXED-GATE-TAIL-2026-12-21.md`, `renderer/docs/FLATBOX-GHOST-RASTER-AUDIT-2026-12-21.md`.
- Scenarios: `bench/scenarios/flatbox-lab.json`, `flatbox-loaded.json`, `flatbox-strafe.json`
  (all at x=2400.5,z=2399, no scenario profile; launch overrides apply).
- Tests: Java 167; redstone-rt 223 (+1 ignored GPU probe); redstone-ffx 160; native 88 (+22
  ignored); shaders 27+12+8+1; fmt/ABI check OK.
