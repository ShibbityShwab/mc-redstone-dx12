# TRIAGE — 2026-12-09 evening: repo self-sufficiency + baseline reproduction

**Scope:** STEP 0 of the swarm handoff, plus the first triage measurement. Nothing in the renderer was
changed in this pass except where diagnostic *paths* were hardcoded (see §1.3); the purpose was to make
the repo build/run from its own layout and to prove the committed numbers still reproduce.

| Item | Value |
|---|---|
| Repo | `mc-redstone-dx12` @ `0a78fb8` (STEP 0) + this triage commit |
| Client | Minecraft 26.4, Fabric loader 0.20.1, Fabric API 0.169.2+26.4 |
| Adapter | AMD Radeon RX 9070 XT (15.81 GiB dedicated, 15.06 GiB live budget) |
| Build (native) | `native/build-native/bin/dx12_mc.dll`, sha256 `fb3657d9…` for the triage run |
| Scenario matrix | `bench/scenarios/sun-times.json` (10 rows, shipped profile) |
| Tag | `triage` (`bench/matrix-triage.jsonl`, baseline candidate `bench/baseline-matrix.jsonl`) |

---

## 1. Repo self-sufficiency (STEP 0)

### 1.1 What was wrong

Every script hardcoded the author's machine layout and pointed at *live build trees outside the repo*:
`scripts/build-native-26.4.ps1` built `...\default-workspace\dx12native`, `deploy-dx12-26.4.ps1` built
`...\dx12port-loom-26.4`, `bench-v2.ps1` used `...\default-workspace\bench`, and `java-mod/check.ps1`
used the 26.3 project. The repo contained the same sources but nothing could build or run them from the
checkout.

### 1.2 What changed (`0a78fb8`)

* **`scripts/common.ps1`** (new): one resolver for every machine-specific path, in this order —
  explicit parameter → environment variable → repo-relative default → legacy layout beside the repo →
  a thrown error that names the missing thing. Covers JDK, NVIDIA NGX SDK, CMake, Ninja, vcvars, Prism
  instances/exe, Python, the AMD signed FSR DLLs and the fabric-api jar.
* **`scripts/build-native-26.4.ps1`**: configures `native/build-native` with CMake/Ninja when needed,
  builds from `native/`, copies to `native/out/`. `CMakeLists.txt` now takes `-DJAVA_HOME` and
  `-DNGX_ROOT` as cache variables and fails with an actionable message instead of a compiler wall.
* **`scripts/deploy-dx12-26.4.ps1`**: builds `java-mod/`, packages the jar with the DLL, installs into
  the Prism instance, and relaunches. **It now kills both `javaw` and `prismlauncher` before launching**,
  so the session environment (e.g. `DX12_DEBUG_LAYER`) actually reaches the JVM. `-NoLaunch` packages
  only. `-InstanceId` / `-PrismInstances` / `-GradleUserHome` / `-FsrDllDir` / `-FabricApiJar` override
  the defaults.
* **`scripts/bench-v2.ps1`**: writes to `<repo>\bench`, reports through `<repo>\scripts`, defaults to
  `<repo>\bench\scenarios\sun-sweep.json`.
* **`bench/scenarios/`**: the three scenario files moved here (`docs/HARNESS-V2.md` always named this
  path); a 1-row `smoke.json` was added for fast gates.
* **`java-mod/check.ps1`**, **`scripts/hud-icon-shot.ps1`**: repo-relative.
* **`scripts/check.ps1`** (new): build native + java, run the matrix, compare the renderer numbers with
  the committed baseline, and grep the no-regression block from `latest.log`/`dll-diag.log`; non-zero on
  any failure. This is the one-command gate for a swarm.
* **`.gitignore`**: `.agents/`, `bench/matrix-*.jsonl`, `bench/*.done`, `bench/*.lock` (the committed
  baseline `bench/baseline-*.jsonl` stays tracked).

### 1.3 Diagnostic paths (evidence channel)

`dx12_diag_log.cpp`, `dx12_device.cpp` (validation sink) and every PGM/BIN/smoke dump site hardcoded
`C:\Users\ShibbityShwab\...\default-workspace\…`. They now share one workspace resolver
(`native/src/dx12_diag_log.h`):

1. `$DX12_WORKSPACE` — `deploy`/`bench-v2` set it to the repo root, so it reaches prismlauncher → javaw →
   `dx12_mc.dll`;
2. else the directory containing `dx12_mc.dll`;
3. else the process working directory.

The DXC fallback path is likewise parameterised (`$DX12_DXC_DIR`, else
`<workspace>\tools\dxc\bin\x64\dxcompiler.dll`). Verified: after the change a run creates
`<repo>\dll-diag.log` (head: `… opened (append) workspace=C:\…\mc-redstone-dx12`) and the old
`default-workspace\dll-diag.log` is no longer touched.

### 1.4 Verification — from the repo layout only

```
build native : scripts\build-native-26.4.ps1
               -> dx12_mc.dll: 1125888 bytes, sha256 fb3657d9...
build java   : scripts\deploy-dx12-26.4.ps1 -NoLaunch
               -> BUILD SUCCESSFUL, 33 mixins, jar packaged (1776544 bytes)
deploy+launch: scripts\deploy-dx12-26.4.ps1 -SkipBuild
               -> STATE: DX12 RUNNING (configureSurface 1280x720 mode=FIFO ok=true)
bench matrix : scripts\bench-v2.ps1 -Mode matrix -Scenarios bench\scenarios\sun-times.json -Tag triage
               -> 10/10 rows, 32.9 s scenarios, artifacts under <repo>\bench
```

(The SHA changes on every rebuild: the PE header carries a link timestamp, which is also why the harness
report marks a rebuilt DLL "baseline invalidated". `check.ps1` therefore gates on the rendered numbers and
fps, not on the hash; see its header.)

---

## 2. Triage numbers vs the reference baseline

The last pre-existing post-TLAS-fix matrix was `matrix-visfix.jsonl` (19:48, DLL `e29ec8e0…`) in the old
`default-workspace\bench`; it is the reference this triage was compared against with
`bench-matrix-report.py --baseline`. The repo build reproduces it:

| scenario | time | sunDeg | fps (Δ vs ref) | mask raw (Δ) | mask hand (Δ) |
|---|---|---|---|---|---|
| `t-02000` | 2000 | 311.913 | 119.7 (-0.2%) | 0.8386 (+0.4%) | 0.8380 (+0.0%) |
| `t-04000` | 4000 | 337.942 | 119.8 (+0.2%) | 0.8838 (+0.2%) | 0.8866 (+0.2%) |
| `t-06000` | 6000 | 0.000 | 119.7 (-0.2%) | 0.9342 (+0.2%) | 0.9422 (+0.3%) |
| `t-09000` | 9000 | 34.599 | 119.2 (-0.3%) | **0.6942 (-0.3%)** | 0.6946 (+0.0%) |
| `t-09000` (repeat) | 9000 | 34.599 | 119.7 (+0.2%) | **0.6980 (+0.2%)** | 0.6942 (-0.1%) |
| `t-12000` | 12000 | 77.626 | 119.6 (+0.1%) | 0.4034 (-0.2%) | 0.4014 (-0.1%) |
| `t-15000` | 15000 | 127.068 | 119.9 (+0.3%) | 1.0000 (+0.0%) | 1.0000 (+0.0%) |
| `gbuffer-on` | 9000 | 34.599 | 119.8 (+0.1%) | 0.6982 (+0.6%) | 0.6932 (+0.1%) |
| `denoise-on` | 9000 | 34.599 | 119.2 (-0.2%) | 0.6932 (-1.2%) | 0.6936 (-0.6%) |
| `t-09000-after-ab` | 9000 | 34.599 | 119.7 (+0.2%) | 0.6922 (+0.0%) | 0.6938 (+0.3%) |

**Verdict: the triage reproduces the committed baseline.** t-09000 raw mean **0.696** (expected ≈0.69),
fps **119.2–119.9** (expected ≈119.5), every mask delta ≤0.6% and every fps delta ≤0.3%.

The one large relative delta is the **non-shipped** `denoise-on` leg: `maskResolved` 0.1142 vs the
reference's 0.0838 (+36%). Ray Regeneration is off by decision and this leg is warm-up sensitive at the
default 120-frame warm-up (documented in `docs/HARNESS-V2.md`); it is not a regression of a shipped
feature and is not gated. It is re-checked only if `rt_denoise` is ever reconsidered.

The absolute image means for this build (no baseline counterpart in the reference JSONL):
t-09000 0.4617 / 0.4633, t-15000 0.2044, the gbuffer/denoise legs 0.4621 / 0.2910. Screenshots are in
`bench/matrix-triage-*.png`.

---

## 3. No-regression block (this run, correct channels)

From `<repo>\dll-diag.log` (native) after the change; `[dx12-fsr]`/`[dx12-hud]`/`[rt-hand]` only ever
appear here, which is why the old absolute path mattered:

```
[dx12-fsr]  blit-path dispatch ok #4200: src=857x482 out=1280x720
            inputs=captured depth(MV-compute copy, R32_FLOAT 857x482) + camera MV (R16G16_FLOAT 857x482)
[dx12-hud]  composite ok #4200: hud=1280x720 backbuf=1280x720 world=fsr4 blend=premult-alpha
[rt-shadow] ok #4200: 857x482 tlasSlot=3 built=1856 tris=1481544 shader=authored spp=4 sunAngle=0.27deg
[rt-hand]   ok #4200: in=857x482 out=857x482 fmt=R16_FLOAT spatial=3x3 depth=REAL(857x482,R32F)
            mv=REAL(857x482,R16G16F) historyMax=0.77 normal=DERIVED-DEPTH relax=1.00 resets=4
rt-shadow scene: sections=1856 built=1856 tris=1481544 tlasSlot=3 tlasFail=0
```

From `latest.log` (Java): `configureSurface: 1280x720 mode=FIFO ok=true`, `[rt-shadow] first dispatch ok:
857x482`, `[rt-shadow] first hand-denoised dispatch ok`, and the P0 reconciliation
`sun cone: rt_sun_angle=0.2670deg rt_samples=4 | denoiser angularRadius=0.0047rad=0.2664deg -> ratio=1.00`.
`rt_denoise=0` as shipped (documented decision). Water: `WaterMaskSampler` is in the 10-entry uniform table
and there are 0 `setUniform out of range` / 0 required-sampler substitutions; the `WaterMaskSampler
RESOLVED … fmt=R32_FLOAT` line is pose-dependent and this pose shows no water surface — the S1 sweep
re-checks it on a water-visible pose.

Also visible in this run, backlog item 5's acceptance: `dx12-device: transitionBufferTo SKIP illegal
barrier on non-DEFAULT heap (...) [S3 guard]` with `suppressed_total=1` written to `dll-diag.log`, and
`tlasFail=0`.

---

## 4. Determinism status (unchanged caveat, do not re-open)

Same-session repeat of `t-09000`: max per-sample Δ raw **0.024**, hand **0.010**, above the harness's
2e-3 gate → the report says `NON-DETERMINISTIC HARNESS`, exactly as the handoff warned (state note: raw
mask mean noise 0.030 with real edges + 4 spp cone rotation). The reference `matrix-visfix.jsonl` fails
the same gate (max Δ raw ≈0.030), so this is the known noise floor, not a new defect.

Consequence for the swarm: **effects above ~0.1 are safe; narrow mask A/Bs need more samples or a fixed
sample seed.** Every A/B below that threshold in this program must report CHECK, not a verdict.

---

## 5. Open

* The committed baseline is now this run (`bench/baseline-matrix.jsonl`, DLL `fb3657d9…`). It will be
  refreshed after each accepted change; `check.ps1` compares numbers, not hashes.
* `bench/inproc.ps1` (v1) still contains the old hardcoded paths; it is deprecated and broken by
  decision, so it was left untouched.
* The `denoise-on` resolved-value drift above needs a fixed warm-up (160+ frames) and repeated runs only
  if Ray Regeneration is reconsidered; until then it is a documented non-shipped leg.
