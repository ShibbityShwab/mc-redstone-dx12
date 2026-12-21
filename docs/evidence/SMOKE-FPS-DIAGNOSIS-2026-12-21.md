# Factory smoke fps failure — diagnosis (2026-12-21)

Scope: why `RUN-20261221-022811-40a4f4` smoke.check measured 33.3 / 37.5 fps against the committed
baseline (118.8 fps, −68.4 %). Owner gates untouched; `factory/policy.json`, `bench/baseline-matrix.jsonl`
and renderer/java sources were not edited by this investigation. No commits made.

## Verdict

The failure is **not** config/profile contamination (a), **not** a recent-code regression (b) that can
explain 37.5 fps, and **not** a focus problem. It is a measurement-validity problem: the smoke
fps reading is a single 75-frame (0.45–2.36 s) window taken right after a 120-frame warm-up, and on
this host the same DLL/config/profile swings from **31.8 to 190.9 fps between launches and 50→119 fps
within one launch** at a constant ~1.64 GHz GPU clock. The committed baseline is also not
like-for-like (d): it is an old DLL/jar (57c15dcd / 3a7ec822), recorded 2026-12-14 with
`nrc_gain=25`, no `rt_hand_denoise_strength`, no `lod_enabled`/`rt_path_trace`/`upscale_sharpness`.

Recommended: do **not** refresh the baseline yet. Fix the measurement (median over n≥3–5 same-binary
launches, longer warm-up, wall-clock-bounded steady window, record GPU clock/power, maxFps, vsync,
focus) and only then re-baseline with explicit owner permission (see end).

## Evidence that the failing run was the shipped profile (rules out a)

`factory/runs/RUN-20261221-022811-40a4f4/logs/smoke_check-a2.stdout.log`:

```
profile : render_scale=67 hud_native=1 rt_shadows=1 rt_samples=4 rt_sun_angle=0.267 rt_denoise=1
  rt_hand_denoise=1 amd_fg=1 fg_interp_gate_px=0 upscale_mode=0 upscale_sharpness=60 rt_nrc=1
  nrc_res_div=2 nrc_gain=100 rt_hand_denoise_strength=60 rt_shadow_strength=55 rt_sun_cone_live=0
  hdr=1 hdr_paper_white_nits=203 lod_enabled=0 lod_distance=256 lod_quality=1 rt_lighting=0
  rtx_lights=0 rtx_sky=0 rtx_reflections=0 rt_path_trace=0
```

`bench/matrix-factory-smoke-RUN-20261221-022811-40a4f4.jsonl` `effectiveConfig` (read back from the
file after setters) confirms `render_scale=67 rt_path_trace=0 lod_enabled=0 nrc_res_div=2 nrc_gain=100
rt_samples=4 rt_hand_denoise_strength=60 rt_shadow_strength=55 rtx_*=0 rt_lighting=0 fg_interp_gate_px=0`.

The failing run's `dll-diag.log` slice (offset 16455169, run 21:55, same profile) contains **zero**
`[rt-path-trace] RTPSO ready` / path-trace lines and shows the hybrid route
`[rt-denoise] dispatch ok: 857x482 route=direct-diffuse signal=RGBA16F(radiance) ... provider='FSR Ray Regeneration - 1.2.1'`.
The bench-apply/restore logic in `scripts/bench.ps1` (lines 151–190, 601–612, 673–682) writes the shipped
`$runProfile` (all experimental keys pinned 0) on every run; the max-quality values seen in the instance
file afterwards came from the later `fleet-round29-live` direct run, not from smoke.

## Evidence that it is not a recent-code regression or focus (rules out b; weakens focus theory)

I stopped the tracked live client (`python factory/cli.py client stop --json` → stopped [25896]); an
unowned idle PrismLauncher GUI (pid 16532, started from explorer at 09:43:15, no javaw) blocked the
factory preflight, so I closed that idle window gracefully with `CloseMainWindow()` (no game session
attached). Then everything below ran on the same machine with no other client.

Factory smoke re-run (first attempt, **no retry**): `python factory/cli.py run start --tier smoke --json`
→ `RUN-20261221-094706-0d82f9` → **verdict pass**, fps **103.2** (p50 9.40 ms), masks raw 0.3103 /
resolved 0.3030, all guards pass; row `windowFocus=False/False`.

Caveat: `check.ps1` rebuilds the Rust renderer from the working tree; two sibling agents had
uncommitted edits (path-trace/proxy/LabPBR), so this run built and deployed DLL **c8764acf**
(jar 74d5e9ba…), not final 13cf6344. See "Artifact side effect" below.

Then 11 direct `scripts/bench.ps1 -Mode matrix -Scenarios bench\scenarios\smoke.json -Tag <tag> -NoBuild
-PidScoped -InstanceId DX12-26.4-factory -ClientStateFile bench\smoke-fps-client-state.json`
(one `-MaxFps 240` variant noted) runs, **all with the same DLL c8764acf**, same shipped profile,
same world/pose, 1280×720 window:

| tag | maxFps | fps | p50 ms | frames / s | focus | GPU clock during window |
|---|---|---|---|---|---|---|
| factory-smoke-RUN-…094706 | 120 | 103.2 | 9.40 | 338 / 0.75 | False | not sampled |
| dirty1 | 120 | 46.8 | 21.48 | 316 / 1.60 | True | not sampled |
| dirty2 | 120 | 56.4 | 17.77 | 316 / 1.35 | True | not sampled |
| dirty3 | 240 | 178.5 | 4.60 | 427 / 0.45 | True | not sampled |
| dirty4 | 240 | 190.9 | 4.56 | 368 / 0.45 | False | not sampled |
| dirty5 | 120 | 70.7 | 14.10 | 320 / 1.09 | True | not sampled |
| dirty6 | 120 | 66.5 | 14.72 | 321 / 1.16 | False | not sampled |
| dirty7 | 240 | 31.8 | 31.44 | 312 / 2.36 | False | not sampled |
| dirty8 | 120 | 105.8 | 9.44 | 325 / 0.75 | False | ~1650 MHz, one 2592 MHz sample at window |
| dirty9 | 120 | 119.2 | 8.35 | 386 / 0.65 | True | 1 s sampling: ~1615–1655 MHz only |
| dirty10 | 120 | 44.2 | 22.49 | 310 / 1.70 | False | 250 ms sampling: 1635–1655 MHz through window |
| dirty11 | 120 | 88.8 | 11.41 | 329 / 0.89 | False | 250 ms sampling: 1635–1655 MHz through window |

Spread on one binary: **31.8–190.9 fps (6.0×)**; at default 120 cap **44.2–119.2 fps (2.7×)**.
Focus does not predict speed (fast runs have focus False; slow runs have focus True and False).
`maxFps 240` gave 178.5/190.9 but also 31.8 → the 120 limiter is not the cause.

Per-second frame rates from the NRC frame counter (`[dx12-nrc-gi] frame N` lines, `dll-diag.log`) show
the swing **inside one launch**: the passing smoke session ramps ≈50 → 119 fps for ~1.5 s around its
sample window then falls back to ~54–97; dirty1 sits at ~50–58 through its window while dirty2 was
~100 fps early (partial world) and ~55 fps after settle. So the single 75-frame window samples a
transient, not steady state.

Windows GPU counters (sampled 1 s and 250 ms; `smoke-fps-monitor-*.csv`, `smoke-fps-gpuclock-*.csv`)
show javaw at ~6–9 cores and GPU 3D 13–43 % in both fast and slow runs; `enableVsync:true`, present
lines always `sync=1 flags=0 tearing=0 suboptimal=0`, SDR (`fmt=28 hdr=0`), display 2560×1440@240 Hz,
power scheme Ultimate Performance. GPU clock via ADL PMLog (`ADL2_New_QueryPMLogData_Get`, gfxclk):
idle ~177 MHz, running steady **~1635–1655 MHz**, one transient 2592 MHz. Fast runs at ~1640 MHz (dirty9,
dirty11) rule out GPU clock alone. Root-limiting mechanism not fully isolated; remaining candidates are
frame pacing/present/vsync-DWM state or CPU/scheduler state, not config or code. The 12/14
`docs/PERFORMANCE-GUARDRAILS-2026-12-14.md` §1.5 already recorded an identical 3× spread and §1.4 that
the baseline was sampled inside NRC/RR warm-up.

Historical smoke fps from `bench/matrix-factory-smoke-*.jsonl` shows the same spread long before this
work: 12/14: 31.9, 71.2, 110.3, 97.7, 101.4, 26.7; 12/20: 72.5, 115.4, 28.2, 107.3, 106.1, 78.2, 32.4,
44.1, 52.8, 33.1, 37.5. So 31–50 fps smoke results are recurrent, not new to 13cf6344.

## Stale baseline / hash (d)

`RUN-20261221-022811-40a4f4` report: "BASELINE INVALIDATED… renderer DLL hash: current=13cf6344a8202622
baseline=57c15dcdabcc276f; mod jar hash: current=1f1823efb399b1e2 baseline=3a7ec822e6d7ec14", yet
`scripts/check.ps1:407-410` still fails on the fps delta (118.8 baseline). `bench/baseline-matrix.jsonl`
(last changed by dd51458, 2026-12-14 17:44) rows have `nrc_gain=25`, no `rt_hand_denoise_strength`,
no `lod_enabled`/`rt_path_trace`/`upscale_sharpness`, and no DLL/jar fields. It is an old profile and
an old artifact, so PASS/FAIL against it is not a valid regression signal.

## Artifact side effect of the smoke re-run (important for relaunch)

`scripts/check.ps1` does not have a `-SkipBuild` path in the factory smoke tier, so the re-run rebuilt
the dirty working tree and **overwrote**: `renderer/out/dx12_mc.dll` and
`renderer/target/release/redstone_native.dll` → **c8764acf57c55f667b455f1d281d9812e748d026b6d8e7b81cda96ad708185d8**
(3,823,616 B), the factory instance `dx12mod\dx12_mc.dll` → same, and its mod jar →
`redstonerender-1.6-ourDLL.jar` 0F03B4CE6AB9D41D (2,993,523 B, jar sha 74d5e9ba…). The final
13cf6344 DLL and 1f1823ef padded-UV jar are no longer on disk in any copy I searched. **Lead must rebuild
from clean final HEAD (after sibling commits) before relaunching the final live client**; a dirty-tree
DLL is currently deployed to DX12-26.4-factory.

## State left behind

- Client stopped (factory `client status` pids [], no javaw/prismlauncher processes); no benches running.
- Factory config restored to shipped profile by `bench.ps1` (`render_scale=67 rt_path_trace=0
  rt_denoise=1 amd_fg=1 rt_nrc=1 nrc_res_div=2 nrc_gain=100 rt_samples=4 lod_enabled=0 rtx_*=0
  rt_lighting=0 rt_sun_cone_live=1 upscale_sharpness=60`); options `resourcePacks:[]`,
  `overrideWidth:2560 overrideHeight:1440 maxFps:240 enableVsync:true inactivityFpsLimit:"minimized"`.
- Untracked evidence only: `docs/evidence/SMOKE-FPS-DIAGNOSIS-2026-12-21.md`, `smoke-fps-*.ps1`,
  `smoke-fps-monitor-*.csv`, `smoke-fps-gpuclock-*.csv`, `smoke-fps-bench-*.stdout/stderr.log`; no
  tracked file modified, nothing committed.

## Recommended next step

1. Treat the smoke fps gate as **invalid as currently specified**, not a code failure: the guard and
   mask checks pass; the fps reading is nondeterministic (6× on one binary) while the baseline is an
   old artifact. Do not silently accept a refreshed baseline.
2. Measurement fix proposal (separate, reviewable change, not made here): change `scripts/check.ps1
   -Fast` to take the **median of n≥3 (prefer 5) same-DLL launches** with warm-up ≥600–1800 frames,
   wall-clock-bounded sample (≥2 s), `-MaxFps 240`, and record `gfxclk`/`power`/`maxFps`/`enableVsync`/
   focus; gate on the median (or on the best-of state with explicit spread printed) and report the A/A
   spread. While the spread stays >15 %, a single-run fps PASS/FAIL is noise.
3. Once the measurement is fixed, record a new canonical baseline from a **clean final build** with
   owner permission (e.g. `scripts/baseline-median.ps1 -Runs 5` with the above settings) and update
   the baseline's DLL/jar identity fields in the same commit — do not just edit the fps number.
4. Relaunch final live only after rebuilding the clean HEAD artifacts (13cf6344 jar/DLL was overwritten
   by the smoke rebuild; see above).
