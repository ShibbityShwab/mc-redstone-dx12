# ALL-REDSTONE-ON — 2026-12-09 late: every AMD FSR "Redstone" feature enabled

**Owner decision:** turn all AMD Redstone SDK features on in the shipped profile. Previous state shipped
`rt_denoise=0`, `amd_fg=0`, `rt_nrc=0` by decision; this note records the new shipped profile, the
activation evidence for each feature, and the measured cost.

## 1. Shipped profile (new)

```
render_scale=67  hud_native=1  rt_shadows=1  rt_samples=4  rt_sun_angle=0.267
rt_denoise=1     rt_hand_denoise=1  amd_fg=1  rt_nrc=1
rt_shadow_strength=55  dx12_bench=0
```

The four AMD features and their enabling keys:

| Feature | Key | State |
|---|---|---|
| FSR 4 upscaling (4.1.2) | `render_scale=67` (+ FSR4 blit path) | on (unchanged) |
| FSR Ray Regeneration (1.2.1) | `rt_denoise=1` — direct-diffuse contract, automatic G-buffer guides | **on** |
| FSR Frame Generation (4.0.2) | `amd_fg=1` — FI swapchain created at startup | **on** |
| FSR Radiance Caching (0.9.0) | `rt_nrc=1` — NRC GI training + composite | **on** |

Shipped via `scripts/bench.ps1` (`$profileKeys`), the live instance `gl4dx12.properties` (now `redstonerender.properties`), and the
committed baseline. Scenario files inherit the profile (their top-level `rt_denoise` pin was removed).

## 2. Activation evidence (mechanism, per feature, from `dll-diag.log`)

```
[dx12-fsr]  FSR4: available upscaler versions (3): 4.1.2[id=0xf5a5ca1e01001002], ...
[dx12-fsr]  blit-path dispatch ok #N: src=857x482 out=1280x720 inputs=captured depth(MV-compute copy,
            R32_FLOAT 857x482) + camera MV (R16G16_FLOAT 857x482)
rt-denoise ok #N: in=857x482 out=857x482 signal=direct-diffuse depth=REAL(R32F shared)
            mv=REAL(camera-only) normal=REAL* albedo=REAL*sqrt roughness=REAL material=REAL
[dx12-fg]   stats: rendered=... presented=... in 5.0s (... uplift=2.00x) prepareFail=0
            hudRoute=callback hudCbPresents=N hudCbCopies=N hudCbHudDraws=N
[dx12-fg]   presentCallback stats: calls=... rendered=... generated=... copies=...
            hudDraws=... sameBuffer=0 fails=0 armed=1
[dx12-nrc-gi] metric f=... held=... train=... meanT=... lr=0.002000 steps=... resets=... epoch=...
[dx12-nrc-gi] gi f=... gain=1.00 frac=0.35 mode=0 | ratio=... kAmb=... kSun=...
[dx12-hud]  composite ok #1: hud=1280x720 backbuf=1280x720 world=fsr4 blend=premult-alpha
[dx12-hud]  composite skipped in blit: HUD is composited after FG interpolation (route=callback ...)
```

No freeze, no TDR, no crash report, no DEVICE_HUNG across the 9-row matrix (~45 s in world) and an
earlier ~75 s run. FG presents rendered+generated frames with `copies == hudDraws == presents` and
`fails=0`; Ray Regeneration resolves the direct-diffuse contract (resolved ~0.64 vs raw ~0.69 at the
09:00 pose); NRC trains continuously (lr=0.002, steps/epoch advancing).

## 3. Measured cost (one 9-row matrix each, same pose/scenario, AFK throttle controlled)

`scripts/bench.ps1` now forces `inactivityFpsLimit:"minimized"` for the duration of a run (26.4's
vanilla AFK throttle otherwise caps long runs at 30 rendered / 60 presented and corrupts the numbers),
restoring the player's value afterwards.

| configuration | 9-row fps | mean |
|---|---|---|
| all off (previous shipped baseline, `matrix-finalgate`) | 118.8–119.7 | ~119.5 |
| Ray Regeneration only (`matrix-rronly`) | 119.1–119.8 | ~119.5 |
| Frame Generation only (`matrix-fgonly`; rows 1–7 before a live RR toggle) | 119.2–119.9 | ~119.4 |
| RR + FG (`matrix-allon2`) | 76.2–87.6 | ~82.7 |
| **all on: RR + FG + NRC (`matrix-allon3`)** | **69.0–80.4** | **~74.3** |

Row detail for the committed all-on baseline (`bench/matrix-allon3.jsonl` -> `baseline-matrix.jsonl`):

| row | fps | raw mask | resolved mask |
|---|---|---|---|
| t-02000 | 71.94 | 0.834 | 0.761 |
| t-04000 | 70.87 | 0.883 | 0.793 |
| t-06000 | 75.15 | 0.938 | 0.878 |
| t-09000 | 68.99 | 0.700 | 0.646 |
| t-09000 (rep) | 74.60 | 0.692 | 0.639 |
| t-12000 | 80.44 | 0.400 | 0.390 |
| t-15000 | 78.47 | 1.000 | 0.983 |
| denoise-on | 74.67 | 0.697 | 0.649 |
| t-09000-after-ab | 73.24 | 0.691 | 0.640 |

Run-to-run variance: the all-on baseline was reproduced across three independent matrix runs
(`matrix-allon3`, `allon-gate`, `allon-gate2`): t-09000 69.0-75.2 fps, t-02000 68.2-77.7 fps, masks within
1.6%. The FG present path is the variance source, so `scripts/check.ps1` uses a 10% fps tolerance for this
profile (masks stay at 10%). The pre-all-on profile's fps spread was <1%.
**Reading:** every feature is free on its own (RR-only and FG-only both ≈119.5), but **RR + FG together
cost ~31 %** (≈82.7), and **NRC adds ~10 % more** (≈74.3). The RR+FG interaction is an open performance
item: candidate causes are FFX denoiser-context vs FI-swapchain queue serialization in the present path
(the present callback runs on FFX's present queue and waits for the render queue's RR dispatch), or GPU
cost not visible at the rendered-fps counter. It is documented, not fixed.

## 4. Image effect (corrected measurements, 2026-12-09 late follow-up)

**Ray Regeneration does NOT touch the no-material sky (corrected; the earlier "RR sky grain" claim was a
cross-run cloud confound).** In a single session with clouds identical between rows (`bench/scenarios/sky-guard.json`),
the cloud-free deep-sky corner (image rows 96.5-99.5%, cols 1-9% of the vertically-flipped capture) measures:

| row | deep-sky mean | std | mean abs diff vs RR-off |
|---|---|---|---|
| RR off | 0.76300 | 0.00092 | 0 |
| RR on (sky guard) | 0.76299 | 0.00091 | 1.1e-5 |
| RR on + composite identity (`rt_shadow_strength=0`) | 0.76296 | 0.00089 | 3.8e-5 |

A guard was added anyway to make that a contract: the resolve kernel reads the G-buffer linear depth
(`t5`) and writes visibility 1 where the depth is the 0 sky sentinel, instead of dividing by an
estimated-albedo way of constructing `expected`. Mechanism line in `dll-diag.log`:
`rt-denoise: gb-resolve first dispatch slot=N gain=1.000 (v = ...; skyGuard=linearDepth0->v=1)`.
The visible speckle that motivated this item is in **cloud pixels** (clouds DO have depth, so RR denoises
them as geometry; HF metric on cloud regions: 0.0094 all-off -> 0.019 RR-on). The no-material sky between
clouds is clean, exactly as the guard now guarantees.

**NRC darkens the sky (real, open).** In the same session, deep-sky mean is 0.8059 with NRC off and
0.7822 with NRC on at 09:00 (**-2.9%**); across the t-12000 rows it is 0.684 with NRC off and 0.626-0.640
with NRC on (**-7 to -8%**). The NRC composite shader is supposed to be neutral on sky (`NrcGiModulate`
writes `GiTex=(0,0,0,1)` when `SurfaceAtPixel` reports sky), so this is a defect: the likely cause is the
depth input / sky detection of `NrcGiModulate`, not the composite math. Next probe: `nrc_debug_view=3`
(masking weight) measured on the deep-sky patch; if the mask is non-zero on sky, the depth fed to
`dx12NrcFrame` is not the reversed-Z buffer the shader assumes.

**NRC composite also lifts low-sun frames** (it "lifts blacks" additively): capture means vs the all-off
baseline: t-09000 +4.3%, t-12000 +14.0%, t-09000-after-ab +5.0%, denoise-on +7.9%, remaining rows within
+-1.1%. Ray Regeneration itself stays within 2.5% of the shipped look (image 0.4525 vs 0.4642 in the S3
A/B).
## 5. Harness / repo changes

* `scripts/bench.ps1`: shipped profile is all-on; AFK throttle forced to `minimized` during runs and
  restored afterwards.
* `bench/scenarios/sun-times.json`, `sun-sweep.json`, `smoke.json`, `water-pose.json`: top-level
  `rt_denoise=0` pins removed so scenarios inherit the shipped profile; the sun sweep gained an explicit
  `denoise-off` control row.
* `bench/scenarios/sky-guard.json` (new): in-session RR-off vs RR-on deep-sky passthrough regression probe.
* `scripts/check.ps1`: full gate now also asserts liveness lines for Ray Regeneration
  (`signal=direct-diffuse`), Frame Generation (`uplift=2.00x`, `presentCallback … fails=0`) and Radiance
  Caching (`[dx12-nrc-gi] metric`).
* `bench/baseline-matrix.jsonl` re-recorded on the all-on build (9 rows above); the numeric fps gate now
  allows 10% for this profile because the FG present path widens the run-to-run spread to ~9%.
* Evidence artifacts: `bench/matrix-allon3.jsonl` (all-on), `matrix-allon2.jsonl` (RR+FG),
  `matrix-fgonly.jsonl`, `matrix-rronly.jsonl`, `matrix-allon.jsonl` (first all-on run, before the AFK
  control was added), captures `bench/matrix-allon3-*.png`.

## 6. Environment note

The live instance's `options.txt` keeps the player's `inactivityFpsLimit` value normally; for the
all-on demo it was set to `"minimized"` (original was `"afk"`) so idle FPS is not capped to
30 rendered / 60 presented by vanilla. Revert to `"afk"` if the power-saving behaviour is preferred.

## 7. Open

* **NRC sky darkening - FIXED (root cause: the sky is not at the 0 depth sentinel).** Measured with the new
  `nrc_debug_view=8` probe (r=IsSkyDepth, a=raw depth): the no-material sky keeps a far-plane reversed-Z
  depth of **~1.44e-4**, not the exact 0 the shader's `d > 1e-6` test assumed, so D2b classified the sky
  as a surface and attenuated it. Fix: far-epsilon sky test (`d <= 3e-4` counts as no-surface) in
  `IsSkyDepth`. Same-session A/B (NRC on/off/on): deep-sky **0.7630 / 0.7630 / 0.7630** - NRC-on is now
  identical to NRC-off (was 0.710, -7%). A tighter 1.7e-4 threshold was tested and **regressed** (0.689),
  showing part of the sky/cloud pixels sit above 1.7e-4; 3e-4 is the measured working value (it also takes
  real surfaces beyond ~167 blocks as no-surface, i.e. beyond the fog/horizon of the shipped render
  distance). The `nrc_gain=0` neutral-GiTex evidence remains the proof that the darkening came through the
  D2b composite terms.
* **RR+FG interaction - CLOSED with a measured root cause: it is gated by the FSR4 upscaling stage.**
  Fresh-launch rows on the shipped all-on profile (FG+RR+NRC all active; one launch per scale because the
  harness only honours the first per-session render_scale override; both verified in `dll-diag`: RR
  direct-diffuse lines + `[dx12-nrc-gi]` metrics present, FG 2.00x, blit source dimensions match):
  render_scale **100 -> 119.19 fps** (blit 1280x720 -> 1280x720), **85 -> 53.69 fps**
  (1088x612 -> 1280x720), **67 -> 74-80 fps** (857x482 -> 1280x720). At 100 % there is no upscale factor
  and the full all-on stack runs at the 120 fps cap; with an upscale factor the pair collapses, and it is
  **non-monotonic** (85 % worse than 67 %), which points at the FSR4-upscale/FG present-path interaction,
  not at raw workload. Supporting eliminations, all measured with the new timers: CPU staging negligible
  (`prepare=0.03-0.04ms/call`, `presentCb=0.01-0.02ms/call`), FG `PrepareV2` GPU **0.05 ms**, present/blit
  draw GPU **~0.00 ms**, RR chain GPU **0.99 ms** @857x482 / 0.77 ms @640x360 (opt-in
  `DX12_RR_GPU_TIMING=1`). RR-only and FG-only at 67 % both sit at the cap, so the old "~31 % interaction"
  figure is partly a cap artifact; the interaction needs *both* features plus upscaling. Practical
  consequence for shipping: all-on at `render_scale=100` (upscaler effectively 1:1) runs at 119 fps, and
  the all-on+upscaling combination is the one with the performance cost.
* **NRC composite brightness lift** (+14 % at low sun): expected implementation gap (no real material
  albedo), documented; a future real G-buffer/albedo path would change it. The sky darkening above is a
  separate, fixable defect.
* FG's known limits from `docs/FRAMEGEN-26.4-COLDSTART-FIX.md` still apply (added latency, UI at render
  rate, shadow shimmer under motion).
* Ray Regeneration remains 2.5 % darker than no-denoise on the same pose (direct-diffuse contract); it is
  now enabled as requested rather than gated on parity.

## 8. Round-1 follow-up measurements (2026-12-09 late)

Instrumentation added while chasing the open items above (all in `dll-diag.log`):

* `[dx12-fg] cpu: prepare=...ms/call(n=... -> % of window) presentCb=...ms/call(...) cbInterval=...ms` -
  per-stage CPU time every 5 s (`native/src/amd_fg.cpp`).
* `rt-denoise gpu: rrChain last=...ms avg=...ms n=... (prepare+ffxDispatch+resolve, sampled 1/120 frames)` -
  D3D12 timestamp pair around the whole Ray Regeneration chain (`native/src/fsr_ray_regeneration.cpp`).
* `nrc_debug_view=8` - sky-classification probe in `NrcGiModulate`: r=IsSkyDepth(raw depth),
  g=surface, b=raw depth (clamps widened to 0..8 in `Dx12Config.java` and `nrc_gi.cpp`). NOTE: the NRC
  debug-view path currently renders only part of the screen (left half debug content, right half black in
  the view-8 capture), so screenshots from it are not trustworthy until that debug path is fixed.

Measured values that constrain the open items:

| probe | result |
|---|---|
| RR+FG CPU staging | `prepare=0.03-0.04 ms/call`, `presentCb=0.01-0.02 ms/call`, `cbInterval` tracks fps -> **CPU is not the cost** |
| RR chain GPU (with FG on) | **0.99 ms** at 857x482, **0.77 ms** at 640x360 (opt-in `DX12_RR_GPU_TIMING=1`) |
| render-scale scaling (FG+RR, one earlier run) | 67% -> **80.6 fps**, 50% -> **112.7 fps** -> cost scales with render pixels when the upscaler is active |
| `hud_native=0` | **80.3 fps** (no change) -> FG present-callback HUD route is not the cost |
| `rt_samples=1` | **83.2 fps** (no change) -> RT sample count is not the cost |
| FG `PrepareV2` GPU | **0.05 ms**, flat -> not the cost |
| present/blit chain GPU | **~0.00 ms** (bracket covers the blit draw only) -> not the cost |
| in-session RR cost with FG on | 80.3 fps (RR on) vs 92.7 fps (RR off) -> RR adds ~1.9 ms, consistent with the ~1 ms RR chain GPU |
| FG-only cap artifact | FG-only benchmark sits at the 120 fps cap (119.5), hiding FG's own GPU cost; a 2x2 above-cap run was cancelled mid-way |
| harness quirk | only the FIRST per-session `render_scale` scenario override is honoured; a scale sweep needs one launch per scale |
| RR on vs off (same session, FG on) | **82.8 vs 94.3 fps** (1.5 ms difference, consistent with the ~1 ms RR GPU chain) |
| FG-only fresh launch vs after an RR toggle | 119.5 fps fresh vs 94.3 fps after an RR-on row -> suspected lingering reset/state effect |
| **all-on @ render_scale=100** | **119.19 fps**, blit 1280x720 -> 1280x720, RR direct-diffuse + NRC + FG 2.00x all confirmed active -> no upscale factor, no RR+FG cost |
| **all-on @ render_scale=85** | **53.69 fps**, blit 1088x612 -> 1280x720, FG 2.00x, RR/NRC active -> cost appears and is non-monotonic vs 67% |
| **all-on @ render_scale=67** | 74-80 fps, blit 857x482 -> 1280x720 -> the shipped configuration with the measured RR+FG+upscale cost |
| NRC sky A/B (`nrc_gain=0`) | deep sky 0.76298 (NRC on, neutral GiTex) vs 0.76299 (NRC off) -> **GiTex composite term is the darkener**, not NRC's presence |
| NRC sky depth (debug view 8) | no-material sky depth **~1.44e-4** (far-plane reversed-Z), not 0 -> the old `d > 1e-6` sky test misclassified it as a surface |
| NRC sky fix (far epsilon 3e-4) | deep-sky NRC-on **0.7630** == NRC-off **0.7630** (was 0.710, -7%); full image NRC-on 0.479 vs off 0.458 (geometry black-lift unchanged) |
| NRC sky fix threshold sweep | 1.7e-4 regressed to 0.689 (some sky/cloud pixels above it) -> 3e-4 chosen from measurement |
| NRC sky fix threshold sweep | 1.7e-4 regressed to 0.689 (some sky/cloud pixels are above it) -> 3e-4 chosen from measurement, trade-off for surfaces beyond ~167 blocks documented |
