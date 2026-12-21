# HARNESS — scenario matrix and parallel instances (DX12-26.4)

Status: implemented and measured in-world (§10). Windows x64.
Supersedes the deprecated "one launch, one scenario" workflow; its spec is
archived at `docs/archive/HARNESS-26.4.md` and the single-pass wrapper was
removed on 2026-12-13. `scripts/bench.ps1` is the only benchmark entrypoint.

---

## 1. Why this exists

A single in-process pass costs **40–55 s**, of which roughly **85 % is fixed cost**:
JVM start, resource load, world open and chunk/TLAS settle. A scenario is only the
last ~4 s of that. Comparing six sun angles therefore used to cost six launches
≈ 5 minutes, and each launch re-paid for the same world.

The harness opens the world **once** and runs N scenarios in that session:

| | legacy pass | matrix scenario |
|---|---|---|
| client start + world load | 25–40 s | once per run |
| settle + warm-up + 5-sample series + fps + capture | ~4 s | ~2.5–3 s |
| cost of a 6-scenario sweep | 6 × ~50 s ≈ 5 min | ~45 s launch + 6 × ~2.8 s ≈ 62 s |

The second change is **parallel instances** for build-variant image comparison —
with hard rules, because two clients on one GPU cannot produce a timing result.

---

## 2. Files

| File | Role |
|---|---|
| `bench.ps1` | entry point: `-Mode matrix\|parallel`, VRAM guard, instance setup, launch, report |
| `bench-matrix-report.py` | JSONL → markdown table, deltas vs baseline, determinism gate |
| `Dx12BenchEntrypoint.java` | the scenario runner itself (in-process, tick+framecallback driven) |
| `bench/scenarios/*.json` | scenario files |
| `bench/matrix-<tag>.jsonl` | one row per scenario (the artifact) |
| `bench/matrix-<tag>.done` | completion/error marker per instance |
| `bench/matrix-<tag>-<id>.png` | per-scenario capture |

`bench.ps1` is the single benchmark entrypoint: the legacy single-pass wrapper
was removed on 2026-12-13 and its spec is archived at
`docs/archive/HARNESS-26.4.md`. The in-process mod entrypoint is shared;
`bench_matrix=1` is what drives this matrix path.

---

## 3. Scenario schema

JSON, read once at session start from `bench_scenarios`.

```json
{
  "pose": [20.17, 68.62, -381.82, 45.0],
  "sun": 325.401,
  "profile": { "rt_denoise": 0, "rt_hand_denoise": 1 },
  "scenarios": [
    { "id": "sun-280", "sun": 280.0 },
    { "id": "denoise-on", "profile": { "rt_denoise": 1 }, "warmup": 160 },
    { "id": "sun-325", "sun": 325.401, "capture": false }
  ]
}
```

Top-level `pose`, `sun` and `profile` are defaults; a scenario overrides them.
Unknown keys are ignored; unknown **profile** keys are reported as warnings on the
row instead of being silently dropped.

| Field | Type | Meaning |
|---|---|---|
| `id` | string | row key. Repeating an id on purpose is how in-session determinism is measured |
| `pose` | `[x,y,z]` or `[x,y,z,yaw]` or `[x,y,z,yaw,pitch]` | player **feet** position; yaw/pitch in degrees |
| `time` | int ticks 0–23999 | exact world time; the precise way to set a sky state |
| `sun` | number | **sky** sun angle in degrees (0–360), i.e. the number the harness records as `sunDeg`. Best-effort: the angle↔time mapping is not linear, so this is approximate and the row says so. Prefer `time` |
| `profile` | object | config overrides, keys below |
| `samples` | int 1–8 (default 5) | steady-state samples per scenario |
| `warmup` | int frames (default 120) | frames after settle before sampling; raise it for scenarios that recreate the denoiser context |
| `capture` | bool (default true) | write a PNG for this scenario |

Allowed `profile` keys (the only ones applied in-session):

```
render_scale hud_native rt_shadows rt_samples rt_sun_angle rt_denoise
rt_hand_denoise rt_shadow_strength amd_fg rt_nrc rt_lighting rtx_lights rtx_sky
rtx_reflections
```

`rt_lighting` (0 = legacy sun-cone mask, 1 = RTGI radiance pass), `rtx_lights`
(block-light collector), `rtx_sky` (physical atmosphere replacement) and
`rtx_reflections` (RT water reflections, probe phase) are live-tunable as of
2026-12-10/11: the RT driver re-reads them every frame, so an A/B row can switch
them without a relaunch. The run profile pins all four to **0** (the shipped
profile) before launch, and a scenario row overrides them live; this prevents a
leftover value from a previous probe from changing what the gate measures (it
did exactly that once on 2026-12-10).

`gbuffer` was removed from the allowed keys on 2026-12-09 together with its dead switch: the shared
G-buffer/direct-diffuse path is automatic inside `rt_denoise=1` (see `docs/archive/G-BUFFER-2026-12-09.md`). A
stale scenario file that still carries `"gbuffer"` runs unchanged (the key is an inert no-op).

`sun` vs `time` vs `rt_sun_angle`: `time` sets world time exactly (a sky state);
`sun` asks for a **sky sun angle** in degrees and solves for the time, which is
**approximate** because `sky.sunAngle` is not linear in ticks (measured:
0.0096 deg/tick near noon, ~0.016 deg/tick in the afternoon — the mapping is a
circular function, not `ticks × 360/24000`). A `sun` scenario therefore carries a
warning and the achieved `sunDeg` is what counts. Use `time` when the exact sky
state matters, as the committed example matrix does. `rt_sun_angle` is unrelated:
it is the **penumbra half-angle** of the ray traced cone (shipped 0.267°).

The sun mapping is not hard-coded. At session start the runner sets the world time
to 6000 and 6100, reads `sky.sunAngle` at each, and derives deg/tick — so a
mapping change in a future Minecraft version cannot silently invalidate a sweep.
A scenario's achieved angle is verified after sampling; a mismatch > 0.15° is a
warning on the row.

---

## 4. Mode `matrix` — the measurement mode

`.\bench.ps1 -Mode matrix -Scenarios bench\scenarios\sun-sweep.json -Tag sun1`

Per scenario the runner: applies the profile overrides through `Dx12Config`
(so the file and the in-memory config agree) → pushes the sun cone only if it
changed → teleports and **locks the camera to the pose every tick** → sets the
world time for `sun` → waits for the TLAS `built` count to stop growing
(3 stable checks) → warms up → takes the same 5-sample steady-state series the
single-pass harness uses → measures fps from its own frame counter → captures →
appends one JSONL row. At the end it restores the pre-run config, teleports the
player back and saves.

**Valid to compare between rows:** mask series (raw / hand / resolved), image
brightness and content, fps.

**Caveats stated up front:**

* fps defaults to 75 frames (~0.63 s at 120 fps) after a 10-frame gap; it is
  a steady-state number, not a benchmark of launch behaviour. `bench.ps1` exposes
  `-WarmupFrames`, `-FpsFrames`, `-Samples` and `-SampleStride`; per-row
  `warmup`/`samples` values in the scenario take precedence over the profile knobs.
  Since 2026-12-21 `check.ps1 -Fast` (used by the factory smoke tier) runs three
  same-build launches of `bench/scenarios/smoke-fps.json` with a 600-frame warm-up,
  a 600-frame window and maxFps=240, records every sample plus spread/focus, and
  gates the median against the unchanged committed baseline (see
  `docs/SMOKE-FPS-MEDIAN-2026-12-21.md`).
* Row 1 runs after a **preamble** that waits for the driver's own session-start
  mask series (frames 120–360) to finish. That series does a blocking readback per
  sample; starting earlier would put five `deviceWaitIdle` stalls inside row 1's
  fps window. The preamble is one-time and not counted in per-scenario time.
* A scenario that toggles `rt_denoise` recreates the ffx denoiser context. Its warm-up
  must be long enough (160 frames is the value used in the examples); a 120-frame
  warm-up may still show denoiser convergence in `maskResolved`.
* `rt_denoise=0` is the shipped default. `rt_denoise=1` is measurable but is not a
  regression target; it darkens the frame (see the Ray Regeneration report).

---

## 5. Mode `parallel` — image comparison only

`.\bench.ps1 -Mode parallel -Instances 2 -Scenarios bench\scenarios\s3-p2.json`

Two (max three) clients run at once. Each gets:

* its **own game directory** — a full Prism instance copy `DX12-26.4-pN`
  (created on first use under `%APPDATA%\PrismLauncher\instances\`),
* its **own copy of the test save** — `<instance>\.minecraft\saves\FrozenAB2`;
  two clients cannot share one world, Minecraft takes `session.lock`,
* its **own `config\redstonerender.properties`** — two processes must never race on one
  config file,
* small windows (640×360, `guiScale=2`, `render_scale=50`), audio off,
  `pauseOnLostFocus:false`.

Captures are staggered by a lock file (`bench/.capture.lock`, 90 s stale timeout):
only one instance writes a PNG at a time. A crashed instance cannot wedge the
others.

### What is valid in parallel mode

* **Valid:** image and mask comparison — this is the build-variant case. Give each
  instance a different jar/DLL if you are comparing builds (each copy is a real
  Prism instance, drop the payload in its `mods\` / `dx12mod\`).
* **NOT valid: fps, frame time, or wall time, within or between instances.**
  The clients share one GPU. Every extra instance steals bandwidth, cache and
  scheduling slots, so a timing delta measures contention, not the build. The
  runner does not even measure fps in this mode (`fps: null`, `fpsValid: false`),
  the wrapper prints the reason, and the report omits the fps column.

This is enforced in three places on purpose: the row, the wrapper banner, and the
report. A number that cannot be interpreted must not be emitted.

---

## 6. VRAM guard and instance guidance

Before launching, the wrapper queries the adapter through DXGI
(`IDXGIAdapter3::QueryVideoMemoryInfo`, LOCAL segment) and prints:

```
adapter   : AMD Radeon RX 9070 XT
vram      : dedicated=16.97 GiB  live budget=16.17 GiB  in use=0.00 GiB  available=16.17 GiB
vram plan : 2 instance(s) x 1800 MB = 3.52 GiB ; 8 instance(s) would fit at 90% of available
```

It refuses to start more instances than fit at **90 % of the live budget**:

```
REFUSED: 3 instance(s) x 6000 MB (17.58 GiB) does not fit in 16.17 GiB of
available adapter budget. Reduce -Instances to 2 or lower -PerInstanceVramMb only
if you have measured the real per-instance peak. Starting anyway is how a run earns
DEVICE_REMOVED and gets blamed on the renderer.
```

The default is `-PerInstanceVramMb 1800`, a deliberate over-estimate for the
640×360 / `render_scale=50` profile: the TLAS is world-sized, not resolution-sized,
so shrinking the window does not shrink the RT scene. **Measure the real peak** with
GPUView / Task Manager per-process dedicated memory before lowering it. The guard
is the reason a parallel run fails fast with a number instead of collecting
`DEVICE_REMOVED` and blaming the renderer.

Instance cap is 3 (`-Instances 4` is capped, with a note): the capture lock
serialises captures, so more instances mostly add contention, not throughput.

---

## 7. Provenance, determinism, baseline validity

### Every row records what was actually running

* `effectiveConfig` — the config **read back from the properties file after the
  setters ran**, not the requested profile name. This exists because a harness
  profile rewrite once left `rt_denoise=1` in the instance file while an agent
  reported setting it to 0.
* `build.dllSha256`, `build.jarName`, `build.jarSha256`, `build.adapter`,
  `build.java`.
* `poseRequested` / `camPose` (measured camera), `sunRequested` / `sunDeg`
  (measured), `built` (TLAS sections at finish), `warnings[]`.

### Determinism contract

Frozen time/weather, fixed pose re-locked every tick, TLAS settle before sampling,
warm-up before the series. The same scenario id must produce identical mask
statistics:

* **in-session** — put the same `id` twice in the scenario file;
* **across launches** — run the same file twice and pass the first JSONL as
  `--baseline`.

The report compares every sample position and fails loudly (exit code 3,
"NON-DETERMINISTIC HARNESS") if any raw/hand/resolved delta exceeds
**2e-3 absolute** on a 0–1 mask. The tolerance is not zero because the RT
dispatch jitters the ray origin per frame: two identical scenarios in the same
session differ by ~1e-3 on the 5-sample mean even with time and pose frozen.
2e-3 sits above that noise floor and far below a real result — the denoiser A/B
moves the mask by ~0.16, two orders of magnitude more. A non-deterministic
harness silently invalidates every A/B it produced, so this is a hard gate, not
a warning.

### Baseline invalidation

If the DLL hash, jar hash, adapter or any of the compared config keys differs from
the baseline row, the report marks **every** verdict `CHECK` and prints the
mismatching fields. It also refuses cross-launch determinism in that case
(agreement is not expected across a config change).

---

## 8. Artifacts

Per scenario row (JSONL, one line):

```
schema mode runTag instance index id timestamp wallSec frames fps fpsValid seconds
poseRequested camPose yaw pitch sunRequested sunDeg warmupFrames sampleCount
sampleStride maskRaw maskHand maskResolved radiance rt built effectiveConfig build
capture warnings
```

`maskRaw/hand/resolved` use the same `frame=mean` format as `inproc-<tag>.json`,
so existing readers still work. Mask readbacks also write
`rt-shadow-mask-<id>-{raw,hand,resolved}-f<NNNN>.pgm` for pixel-level evidence.

---

## 9. Deliberately out of scope

* **No renderer changes.** The only driver edit is an inert read-only façade
  (three texture handles + a G-buffer apply that mirrors the existing live poller);
  nothing calls it unless `bench_matrix=1`.
* **No new `Dx12Config` semantics.** The runner only calls existing setters.
* **No fps comparison in parallel mode** — by design, see §5.
* **No automatic build-variant deployment.** Parallel instances are real Prism
  instances; putting a different jar/DLL in each is a manual (documented) step.
* **No save modification.** The user's `New World` is never touched; every
  instance uses its own copy of `FrozenAB2`.
* **One entrypoint.** The legacy single-pass wrapper was removed on 2026-12-13;
  its specification is archived at `docs/archive/HARNESS-26.4.md`. There is no
  second benchmark script to keep in sync.

---

## 10. Measured evidence (2026-12-09, AMD Radeon RX 9070 XT, DX12-26.4)

**Per-scenario cost, 10-scenario matrix, two consecutive passes:**

| pass | rows | mean | min | max | total scenarios | end-to-end |
|---|---|---|---|---|---|---|
| `sun-v2-e` | 10/10 | 3.32 s | 3.15 s | 3.76 s | 33.2 s | 57 s |
| `sun-v2-f` | 10/10 | 3.32 s | 3.15 s | 3.76 s | 33.2 s | 57 s |

End-to-end = deploy/launch + world open (~24 s) + preamble (~3 s) + scenarios.
The legacy path spends 40–55 s **per scenario**, so this 10-point sweep costs
~57 s instead of ~8 minutes (~8.8× overall, ~15× per scenario after the launch).

Where a scenario's 3.3 s goes: settle ~0.4–0.6 s, warm-up 1.0 s (120 frames),
5-sample series ~0.6 s, 75-frame fps window ~0.6 s, capture ~0.15 s.

**Example table** (run F, pose `20.17,68.62,-381.82` yaw 45; shipped profile
`rt_denoise=0` unless a scenario says otherwise):

| scenario | time | sunDeg | wall s | fps | img mean | mask raw | mask hand | mask res | verdict |
|---|---|---|---|---|---|---|---|---|---|
| `t-02000` | 2000 | 311.913 | 3.42 | 119.5 | 0.3686 | 0.2816 | 0.2810 | – | PASS |
| `t-04000` | 4000 | 337.942 | 3.21 | 119.8 | 0.3719 | 0.2894 | 0.2890 | – | PASS |
| `t-06000` | 6000 | 0.000 | 3.76 | 103.4 | 0.5004 | 0.9624 | 0.9624 | – | PASS |
| `t-09000` | 9000 | 34.599 | 3.20 | 119.4 | 0.3792 | 0.3056 | 0.3058 | – | PASS |
| `t-09000` | 9000 | 34.599 | 3.15 | 119.4 | 0.3792 | 0.3056 | 0.3050 | – | PASS |
| `t-12000` | 12000 | 77.626 | 3.20 | 119.9 | 0.3395 | 0.3056 | 0.3050 | – | PASS |
| `t-15000` | 15000 | 127.068 | 3.20 | 119.7 | 0.2028 | 1.0000 | 1.0000 | – | PASS |
| `gbuffer-on` | 9000 | 34.599 | 3.56 | 119.6 | 0.3789 | 0.3050 | 0.3040 | – | PASS |
| `denoise-on` | 9000 | 34.599 | 3.35 | 119.4 | 0.2958 | 0.3050 | 0.3050 | 0.1230 | PASS |
| `t-09000-after-ab` | 9000 | 34.599 | 3.20 | 119.6 | 0.3788 | 0.3048 | 0.3050 | – | PASS |

Two observations that are measurement facts, not renderer verdicts:
`rt_denoise=1` leaves resolved visibility at **0.123** against raw **0.305**
(the shipped `rt_denoise=0` decision), and `gbuffer=1` at this pose moves the raw
mask by ~0.0006 — the visibility mask is not where the G-buffer path differs.

**Determinism** (tolerance 2e-3 absolute):

* same session, duplicate id `t-09000`: max Δ raw **0.001**, hand **0.001** — PASS;
* across launches (E vs F, all 10 ids): max Δ ≤ **0.001** on raw/hand/resolved — PASS
  for every row. This is the four-row proof: two rows in one session, two more in a
  second launch, all agreeing.

**The gate can fail.** `bench/_det-negative.jsonl` is run F with one repeated row's
raw mask shifted by +0.01 on purpose. The report prints `max d raw 0.011000`,
marks the row **FAIL**, emits "NON-DETERMINISTIC HARNESS" and exits **3**. It is kept
in the tree as the negative control.

**Baseline invalidation fired for real.** The first C-vs-D comparison was marked
"BASELINE INVALIDATED — mod jar hash differs" even though both launches ran the
same build. Cause: `deploy-dx12-26.4.ps1` re-zips the jar on every launch, so a
file hash changes without any code change. Fixed by hashing the jar's **contents**
(sorted `name:crc:size`), which E/F then compared cleanly. Had the row carried
only a profile name, that false alarm would have been invisible and a real drift
would have been the next surprise.

**Per-row effective config is real, not a profile label.** In run F the
`denoise-on` row records `rt_denoise=1` while the other nine record `rt_denoise=0`,
read back from the properties file after the setters ran.

**Sun-angle vs time.** `sky.sunAngle` is not linear in world ticks (0.0096 deg/tick
near noon, ~0.016 deg/tick in the afternoon), so the `sun` field is approximate and
every row it produces says so. The committed matrix drives the sky by exact `time`.
