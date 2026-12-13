# AGENTS.md — handoff for automated work on this repository

This document exists so a fresh agent (or a swarm of them) can work here without repeating the mistakes
that cost this project the most time. Read it fully before editing anything.

---

## 1. What this project is (30 seconds)

**Redstone Render**: an AMD RDNA4-native D3D12 renderer for Minecraft Java 26.4, delivered as a Fabric
mod (`java-mod/`) plus a native renderer behind `dx12_mc.dll`. The mod is the **adapter**; the native
renderer is the product. Game logic stays vanilla Java.

**Rewrite in progress (owner decision 2026-12-13).** The native renderer is being rewritten from scratch
in Rust under `renderer/` (big-bang; the C++ tree `native/` is frozen reference at tag
`cpp-reference-2026-12-13`, no new C++ features). The Rust DLL exports the same JNI ABI: **197 Java
natives / 199 DLL exports** (2 orphan exports; `renderer/docs/ABI.md` is authoritative). Product,
platform and non-goals live in `docs/PRODUCT.md`; per-subsystem porting contracts live in
`renderer/docs/PORTING-MANIFEST*.md`.

Do not port the Minecraft client itself: the game is Java. "All Rust" means the native layer.

---

## 2. Ground rules (each one is a scar)

1. **One agent owns the client at a time.** Two agents deploying to the same Prism instance produce
   "Unable to redirect command to already running instance", killed in-world runs, and mixed jars. Ask the
   coordinator for a window; do not launch, deploy, or kill `javaw` outside it.
2. **Never deploy or rebuild when you only need to read code.** Builds are cheap; a lost in-world session
   is not.
3. **Edit Java with a real editor tool, never a PowerShell round-trip.** `[System.IO.File]::WriteAllText`
   with a BOM has broken the Gradle build more than once.
4. **Native `fprintf(stderr)` / `dbgLog` never reach Minecraft's log.** They go to the file sink
   `<workspace>\dll-diag.log` via `native/src/dx12_diag_log.h`. `<workspace>` is `$DX12_WORKSPACE` if
   set (the deploy and bench scripts set it to the repo root), else the directory containing
   `dx12_mc.dll`, else the process working directory. Java `System.err` *does* reach `latest.log`.
   Choose the right channel or your evidence is invisible. The validation sink
   (`DX12_DEBUG_LAYER=1`) writes `dll-diag-validation.log` to the same workspace.
5. **Never modify the user's save.** Copy it (`FrozenAB2` is the harness copy). Verify the original's
   `level.dat` hash is unchanged when you finish.
6. **Verify with the harness, not with adjectives.** `scripts/bench.ps1` opens the world itself,
   freezes time/weather, waits for BLAS/TLAS settle, samples a steady-state series, and writes JSONL.
   Numbers or it didn't happen.
7. **Measure at steady state.** Sampling inside a denoiser's warm-up produced a wrong conclusion that
   survived two rounds of reporting. The harness arms a 5-sample series for exactly this reason.
8. **Automation cannot drive Minecraft's raw mouse input reliably.** SDL ignores posted input; the first
   action after a focus change is consumed by activation. Use in-process hooks (the bench entrypoint) or
   `bring_to_front` before interacting, and never conclude "the code is broken" from a failed synthetic
   click — check `guiScale` first (auto = 4 → 1 GUI px = 4 physical px).

---

## 3. Repository map and file ownership

Use this to pick **disjoint** file sets when running several agents at once.

| Area | Files | Notes |
|---|---|---|
| Java backend core | `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassBackend.java`, `Dx12CommandEncoderBackend.java`, `Dx12GpuSurface.java`, `Dx12GpuTexture.java`, `Dx12GpuBuffer.java`, `Dx12Device.java` | one owner at a time |
| Rust renderer | `renderer/crates/**`, `renderer/docs/**`, `scripts/build-renderer.ps1` | new native layer; C++ `native/` is frozen |
| RT / denoise driver (Java) | `dx12/Dx12RtShadowDriver.java`, `Dx12RtScene.java`, `Dx12HudTarget.java`, `DlssFrameCapture.java` | one owner |
| Config / UI | `config/Dx12Config.java`, `gui/Dx12SettingsScreen.java`, `gui/Dx12VideoSettingsScreen.java`, `Dx12Mod.java`, `lang/*.json` | UI work groups here |
| Mixins | `mixin/*.java` + `resources/gl4dx12.mixins.json` | 33 mixins; every target must be `javap`-verified |
| Native device layer | `native/src/dx12_device.{h,cpp}` | device, heaps, PSOs, barriers, copies |
| Native passes | `dx12_surface.cpp`, `dx12_renderpass.cpp` (if present), `dx12_rt_scene.cpp`, `rt_gbuffer.*`, `rt_hand_denoise.*` | one owner per pass family |
| AMD integrations | `fsr4_upscale.*`, `fsr_ray_regeneration.*`, `amd_fg.*`, `fsr_radiance_cache.*`, `nrc_gi.*`, `nrc_contract.*` | one owner per integration |
| Shaders | `native/shaders/*.hlsl` + generated `*_hlsl.h` (via `shaders/embed-hlsl.ps1`) | regenerate the header, never hand-edit it |
| JNI | `native/src/jni_bridge*.cpp` + `Dx12Native.java` | 197 natives / 199 exports; signatures must match both sides (`renderer/docs/ABI.md`) |

Nothing under `docs/` is executable; feel free to correct it.

---

## 4. Build / deploy / benchmark

```powershell
# Java
cd java-mod
$env:JAVA_HOME       = "<jdk-25>"
$env:GRADLE_USER_HOME= "<gradle-home>"
.\gradlew.bat build --no-daemon

# Native (configure-if-needed + build; output native/build-native/bin/dx12_mc.dll,
# also copied to native/out/dx12_mc.dll)
.\scripts\build-native-26.4.ps1
#   Everything machine-specific is a parameter or env var, resolved in this order:
#   parameter > env > repo-relative default > legacy layout beside the repo > error.
#   JDK:   -JdkHome / DX12_JDK_HOME / JAVA_HOME (JDK 25)
#   NGX:   -NgxRoot / DX12_NGX_ROOT  (NVIDIA DLSS SDK, not committed)
#   CMake/Ninja/MSVC: -CmakeExe/-NinjaExe/-VcVars or DX12_CMAKE/DX12_NINJA/DX12_VCVARS
#   `-Configure` forces a fresh CMake configure, `-Clean` runs `ninja -t clean`.

# Rust renderer (the rewrite target; output renderer/out/dx12_mc.dll)
.\scripts\build-renderer.ps1

# Deploy (packages jar + DLL into a Prism instance and relaunches)
.\scripts\deploy-dx12-26.4.ps1 -SkipBuild
#   -InstanceId / DX12_INSTANCE (default DX12-26.4), -PrismInstances / PRISM_INSTANCES,
#   -GradleUserHome / GRADLE_USER_HOME, -JdkHome / DX12_JDK_HOME,
#   -FsrDllDir / DX12_FSR_DLL_DIR (AMD signed DLLs), -FabricApiJar / DX12_FABRIC_API_JAR.
#   It kills BOTH javaw and prismlauncher before launching (otherwise an already-running
#   Prism handles --launch without this session's environment). -NoLaunch packages only.

# Benchmark (in-process, no computer-use). One entrypoint: scripts/bench.ps1.
.\scripts\bench.ps1 -Mode matrix -Scenarios bench/scenarios/sun-times.json -Tag mytag
.\scripts\bench.ps1 -Mode matrix -Determinism -Tag det
.\scripts\bench.ps1 -Mode parallel -Instances 2 -Tag ab
#   -RepoRoot / -BenchDir / -InstanceId / -Python override the repo-relative defaults;
#   artifacts go to bench/ (baseline: bench/baseline-matrix.jsonl, committed).

# On this machine the execution policy is Restricted. Run a script as:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\<script>.ps1
```

The deprecated single-pass wrapper was removed on 2026-12-13 (its spec is archived at
`docs/archive/HARNESS-26.4.md`). `scripts/bench.ps1` is the only benchmark entrypoint: its
scenario matrix is ~13× faster (3.3 s/scenario vs 40-55 s) with a 1e-3 determinism bound
across launches.

> **Status conflict (open, 2026-12-13).** The block below records the 2026-12-09 all-on owner decision; the
> owner-observed playable profile in `docs/archive/ARTIFACTS-2026-12-10.md` is `render_scale=100` + FG with
> RR/NRC off. Do not treat either as settled for the Rust rewrite; `docs/PRODUCT.md` §4/§9 tracks the
> resolution and a single canonical `docs/STATUS` is a W0/W1 deliverable.

**Shipped profile** (restore this when you finish; the harness expects it):

```
render_scale=67  hud_native=1  rt_shadows=1  rt_samples=4  rt_sun_angle=0.267
  # render_scale 100 % = FSR 4 Native AA (1:1); 67 % = Quality 1.5x; 50 % = Performance 2.0x.
rt_denoise=1     rt_hand_denoise=1  amd_fg=1  rt_nrc=1  dx12_bench=0
hdr=1            hdr_paper_white_nits=203   # HDR10 auto (SDR when Windows HDR is off); hdr=0 opts out
```

The old `gbuffer` switch was **removed** on 2026-12-09 (it had no shipped-profile consumer; measured
gbuffer=1 vs 0 delta: raw mask ≤0.0078, image 0.0006). The shared G-buffer is now generated
automatically inside `rt_denoise=1` only — the shipped profile builds no G-buffer at all, which is the
old `gbuffer=0` behaviour by construction. A stale `gbuffer=` line in an existing properties file is
tolerated on load and dropped on the next save.

**All AMD Redstone features are ON in the shipped profile** (owner decision, 2026-12-09 late; see
`docs/ALL-REDSTONE-ON-2026-12-09.md`): FSR 4 upscaling, Ray Regeneration (`rt_denoise=1`), Frame
Generation (`amd_fg=1`) and Radiance Caching (`rt_nrc=1`). Measured on the 9-row matrix: all-on is
~74.3 fps mean vs ~119.5 all-off; Ray Regeneration alone and Frame Generation alone are individually
free, the RR+FG pair costs ~31% (open performance item), and NRC adds ~10%. NRC's composite lifts
blacks additively (up to +14% image mean at low sun). The baseline is re-recorded on the all-on build,
and the harness now forces `inactivityFpsLimit:"minimized"` during runs (the vanilla AFK throttle
otherwise caps long runs at 30 rendered / 60 presented).

---

## 5. Verification protocol

A change is not done until you can show all three:

1. **Mechanism** — the log line that proves your code ran (file sink or `latest.log`, whichever sees it),
   with numbers.
2. **Effect** — harness JSON delta or a measured image difference (icon pixels, mask mean, brightness,
   fps). "Looks better" is not evidence.
3. **No regression** — at minimum:
   ```
   [dx12-fsr]  blit-path dispatch ok … src=857x482 out=1280x720
   [dx12-hud]  composite ok hud=1280x720 backbuf=1280x720
   [rt-shadow] ok … shader=authored spp=4 sunAngle=0.27deg   ratio=1.00
   [rt-hand]   ok … depth=REAL mv=REAL
   [rt-denoise] ok … (or a documented reason why it is off)
   [dx12-fg]   stats ... uplift=2.00x prepareFail=0; presentCallback copies==hudDraws==presents fails=0
   [dx12-nrc-gi] metric ... (all-on shipped profile; or a documented reason why it is off)
   water:      uniform table for terrain_translucent_improved_fog lists `WaterMaskSampler`
               (10 entries), 0 `setUniform … out of range`, 0 required-sampler substitutions.
               NOTE: the older "WaterMaskSampler RESOLVED … fmt=R32_FLOAT" line quoted in
               docs/STATUS-26.4 is from the pre-26.4 delivered build; it does not exist in the
               current tree. Do not demand it; demand the table + zero errors on a water-visible pose.
   fps:        ~74 in world with all Redstone features on (~119.5 with them off; 60 on the title screen is vanilla's cap)
   ```

Leave the client **running in-world**, config restored, and write your findings to
`docs/STATUS-26.4-d3d12.md` (or a new dated doc) with the evidence inline.

---

## 6. Hazards this renderer has actually hit

Read these before touching the corresponding area — they are all real, and several look impossible.

| Hazard | Symptom | Rule |
|---|---|---|
| `ffxDispatch` leaves *its* root signature + descriptor heap bound | `DEVICE_HUNG`, wild UAV writes | call `rebindOwnDrawState(ctx)` after every provider dispatch, success **or** failure |
| `setPipeline` PSO fast-path compares only the pointer | silent foreign root signature | never assume the fast path restores state |
| D3D12 buffers require `Height == 1`; `ffxApiGetResourceDX12` derives `stride` from it | buffers behave as stride 1 → nonsense + apparent non-determinism | set `description.stride`/`size` explicitly; there is a hardened contract helper |
| Reversed-Z depth: sky writes `0` | far-plane linear depth (1024) fed to a denoiser → output 0 → image 35% darker | sky must convert to `0`/sentinel, not a huge finite distance |
| Viewport vs scissor | sub-rect passes (only `GuiItemAtlas`) draw at the wrong scale — item icons tiny | viewport = **full attachment**, scissor = render area |
| Pipelines keyed by name, built twice with different binding tables (`CHECK_WATER_MASK`) | `setUniform(9)` out of range → water mask replaced by the block atlas | key pipeline capture by `CreateInfo` identity |
| `DeviceLimits` field order changed in 26.4 | `0` in `maxTexelBufferElements` → zero-size staging buffer | check the record against `javap` each migration |
| Root-constant budget is 64 DWORDs | `CreateRootSignature` → `E_INVALIDARG` (0x80070057) with no message | bisect; prefer a CBV over fat root constants |
| No D3D12 debug layer by default | spec violations are silent | enable the layer for validation runs; otherwise treat this file as the checklist |
| Discarded `HRESULT`/`bool` from a fallible call | stale TLAS, missing chunks, silent shadow loss | log + counter + honest return |
| **26.4 changed the terrain vertex format to packed 8-bit positions, 32 B per FACE** | `uploadSection` reads it as a per-vertex float3 stride → BLAS vertices are `reinterpret(pos, colour, brightness)` with Y ≈ ±1e8 → every shadow ray hits → terrain 100% shadowed, sky lit | decode the packed format (per-face base + baked float3 corner offsets, `(b-7)/15`) or the RT scene is meaningless. Check `vertexBufferFaceSize()` semantics on every MC bump |
| **SBT tables must be 64-byte aligned** | `DispatchRays: MissShaderTable.StartAddress must be 64-byte aligned` (once per dispatch, 5.6k/session) | pad each table start to 64 B; 32-byte record stride is fine, the *start* is not |
| Optimized clear values omitted | 23k `ClearRTV/ClearDSV` perf advisories under the validation layer | pass a matching `D3D12_CLEAR_VALUE` at resource creation |

---

## 7. Backlog (priority order, with acceptance)

Each item lists the file group it will touch so parallel agents stay disjoint. Status as of 2026-12-09 evening.

1. **TLAS built from garbage vertices** — `native/src/dx12_rt_scene.cpp` (owner: rt-visibility).
   ✅ **DONE and proven** (2026-12-09 evening, `docs/archive/TRIAGE-2026-12-09-EVENING.md`): the 26.4 packed vertex
   format is decoded; the repo build reproduces raw mask **0.696 mean at t-09000** (was 0.306 garbage /
   0.211 pre-decode) with real penumbra (`penumbra=0.2%`, `edge(>0.25)=10.3%`), `tris=1,481,544`,
   `tlasFail=0`, fps 119.2–119.9. Everything downstream of the RT mask can be re-opened (item 3).
2. **Item icons tiny** — `Dx12CommandEncoderBackend.java`, `Dx12RenderPassBackend.java`. ✅ **DONE and
   proven**: 48×48 px = 100% of `16 × guiScale`, was a 2–3 px speck (6.5%). Before/after in
   `hud-icon-before-after.png`. Keep as a regression check.
3. **Ray Regeneration darkening** — `fsr_ray_regeneration.*`, `rt_gbuffer.*`. ✅ **ROOT-CAUSED, now
   enabled.** Reversed-Z sky depth 0 → far-plane linear depth 1024 → denoiser returns 0 → frame 30.5%
   darker. Sky sentinel + normal-facing fix are in the tree. **Item-3 re-open answer (2026-12-09, S3):**
   after the P2 UAV-descriptor fix, the AMD DIRECT_DIFFUSE contract works — resolved 0.644 vs raw 0.689
   (93%), image 2.5% off the shipped look, radiance coverage 51%, "denoiser preserves radiance scale".
   The legacy dominant-light-visibility contract is the broken one (resolved 0.083–0.114 vs raw 0.689).
   **Enabled in the shipped profile** as of the 2026-12-09 late all-on owner decision
   (`docs/ALL-REDSTONE-ON-2026-12-09.md`); the direct-diffuse path is automatic for `rt_denoise=1`.
   Sky passthrough is a contract: the resolve kernel writes visibility 1 where the G-buffer linear depth
   is the 0 sky sentinel (`dll-diag`: `skyGuard=linearDepth0->v=1`); probe `bench/scenarios/sky-guard.json`.
   **26.4 sky depth is not always 0:** part of the no-material sky keeps a far-plane reversed-Z
   depth (~1.44e-4), so any sky test must use a far epsilon, not `d > 1e-6`. NRC uses 3e-4 (`IsSkyDepth`, measured: NRC-on sky is now identical to NRC-off, 0.7630; a 1.7e-4 threshold regressed to 0.689).
4. **SBT 64-byte alignment** — `dx12_rt_scene.cpp` (same owner as item 1). ✅ **DONE**: ERROR 1161 fell
   from 5,658/session to 1 (startup-only) in `docs/archive/DX12-DEBUG-LAYER-TRIAGE.md` §9.
5. **Spec fixes from the native audit** — `dx12_device.cpp` (illegal UPLOAD/READBACK barriers, BC pitch,
   footprint alignment), `dx12_rt_scene.cpp` (TLAS failure propagation). *Accept:* suppressed-barrier
   counter > 0 in `dll-diag.log`, `tlasFail=0`, atlas/font unchanged. ✅ **ACCEPTED (S1, 2026-12-09
   evening; `docs/archive/S1-VALIDATION-2026-12-09.md`):** `[S3 guard] … suppressed_total=1`, `tlasFail=0`,
   atlas/font/HUD unchanged in the no-regression run. Also closes the two remaining validation
   violations: **ERROR 690 → 0** (DXBC reflection extends the root signature's SRV/UAV ranges AND
   `pushDescriptors` writes the matching NULL descriptors at the table tail in lockstep) and
   **ERROR 538 → 0** (root cause: one global frame RTV/DSV slot heap + global counter reset by every
   `CommandContext::beginCommandList`; the game context interleaves with 20+ transient contexts, so a
   transient reset overwrote descriptors an open game list had cached → blur passes drew into a COMMON
   resource. Fix: per-context lazy RTV (16384) / DSV (4096) heaps). WARNING 1328: 1482 → 1, and the 1 is
   the pre-existing startup buffer created by a non-`createBuffer` path (identical first occurrence in the
   §9 reference; documented residual, not claimed fixed). 646=2 (provider-internal ClearUAV) and 1161=1
   (startup SBT residual) unchanged/documented. Debug-layer inventory: unique 7→4, ERROR 9→3,
   WARNING 8050→3432, CORRUPTION 0.
6. **Java audit findings** — `docs/DX12-JAVA-AUDIT.md`. ✅ **CLOSED (S2, 2026-12-09 evening).**
   Verified already-fixed (no re-fix): §2.1 pushDescriptors scratch arrays (line refs in the commit),
   §2.3 copyTextureToBuffer callbacks (26.4 has no Runnable param in `CommandEncoderBackend.copyTextureToBuffer`),
   §2.2 setUniform hot path uses cached `uniformNamesByBinding()`. Fixed with counters: RtScene
   packed-face contract (`vertexCount=remaining()/stride` time bomb → explicit packedBytes + shared
   placeholder index; 0 direct ByteBuffers/session, was ~1.5 k), staging-pool/-UBO-ring dead machinery
   deleted (clean negative: `avgBlocksPerSubmit=1.01`, one 512 KiB block per submit), diag clock 1/256
   (`clockReads=19593` of `diagCalls=5015808`), watchdog no per-5-s stack walk, §2.7 caches now match
   their comment, §2.8 present-path FSR fallback 0 calls (was every frame). Open (reported, not fixed):
   §2.9 async-timeout latch, §2.10 dead parallel-bundle subsystem + 8 threads, §2.17 P38 lightmap handle.
7. **Frame Generation** — `amd_fg.*`. ✅ **FIXED (S4, 2026-12-09 evening;
   `docs/FRAMEGEN-26.4-COLDSTART-FIX.md`).** The 26.4 cold-start freeze was **our own diagnostic**, not a
   26.4 driver regression: `logLiveSwapchainIndex()` (added after the 26.3 verification) called the FFX
   FrameInterpolationSwapchain's `GetBuffer()` from inside FFX's present callback; on a generated frame
   that call never returns (present thread 100% CPU, GPU idle, no TDR). Removed. Client-free probe:
   freeze → 3/3 PASS (180/180/360, uplift 2.00×, fails=0); 26.4 client `amd_fg=1+hud_native=1` ~140 s
   in-world: rendered=597 presented=1194 in 5.0 s (uplift 2.00×, prepareFail=0), presentCallback
   copies==hudDraws==presents, HUD hearts/hotbar 0.00% mismatch on generated frames, no freeze/TDR.
   **Enabled in the shipped profile** (2026-12-09 late all-on owner decision). The measured cost
   breakdown (RR-only/FG-only free, RR+FG pair ~31% slower, NRC +~10%) is in
   `docs/ALL-REDSTONE-ON-2026-12-09.md`.
   Cost is gated by the FSR4 upscaling stage: all-on at `render_scale=100` runs at 119 fps, at 85 %,
   **2026-12-10 - presentation artifacts (owner-observed, A/B isolated): NRC = translucent camera-parallaxed mask/glare; RR = pop-in. Playable clean profile is render_scale=100 (Native AA) + amd_fg=1 + rt_denoise=0 + rt_nrc=0. See `docs/archive/ARTIFACTS-2026-12-10.md`.**
   53.7 fps and at the shipped 67 %, 74-80 fps (non-monotonic) - see the all-on doc.
8. **G-buffer direct-diffuse** — `rt_gbuffer.*`, `fsr_ray_regeneration.*`. ✅ **CLOSED (S3, 2026-12-09
   evening): made real, dead switch deleted.** Root cause of the all-zero radiance was a descriptor bug:
   the P2 prepare/resolve wrote UAV views at descriptor-table offsets 0/1 while the range starts at
   `kGbUavBase=5` — clobbering the t0/t1 SRVs and leaving u0/u1 uninitialised (radiance meanRaw 0.0000,
   coverage 0.0%). Two-line fix → meanRaw 0.699/0.716, coverage 50.6%/52.2%, resolved 0.644 vs raw 0.689.
   Under the shipped profile `gbuffer=1` vs `0` was within noise, so the user switch was removed and the
   path is automatic inside `rt_denoise=1` (now enabled in the shipped profile). A falling-edge stale-guide leak
   (`rt_denoise` 1→0 left the guide pass enabled) was fixed in the same stream. Evidence:
   `docs/archive/G-BUFFER-2026-12-09.md`; scenario `bench/scenarios/s3-p2.json`.
9. **Soak / exposure / render-distance** — measurement only; no code ownership. **DONE (S5, 2026-12-09
   evening; `docs/archive/MEASURE-S5-2026-12-09.md`, scripts `scripts/s5-*.ps1|py`, scenarios
   `bench/scenarios/s5-*.json`).** Soak PASS with a stated duration shortfall: 80 rows / 419.8 s (7.0 min,
   not 10) at 119.50 fps mean (stdev 0.267); VRAM plateau (tail-120 s delta −77.9 MB, late slope
   +1.23 MB/min; working set +4.69 MB/min, no upward trend), TLAS census grows while four 300-block-apart
   poses generate then is stable at rest (`sections=2664 built=2664`), `tlasFail=0`, 0 DEVICE_REMOVED/HUNG,
   0 crash reports. Render-distance is a **clean negative**: the 26.4 client ignores `options.txt
   renderDistance` (probe: file 8, client logs "Changing view distance to 16"; all legs identical draws
   and RT census), so the four equal fps rows are NOT a curve — needs an in-process harness override or an
   in-game readback before re-running `scripts/s5-render-distance.ps1`. Exposure A/B was **attempted**
   (lead follow-up, `docs/archive/MEASURE-S5-2026-12-09.md` section 3): the 26.4 non-DX12 client selects Vulkan, not OpenGL;
   HUD composite identical (hotbar 1.001, all-HUD 0.988) and DX12 sky clipped higher (1.000 vs 0.981)
   -> no evidence of DX12 darkening; a full-frame pose-matched A/B remains blocked by the Vulkan
   client quick-play (title screen on relaunch). Environment facts worth propagating: vanilla 26.4 AFK
   throttle (`inactivityFpsLimit:"afk"` -> 30 fps after >1 min idle; long automated legs must set
   "minimized"), and Prism writes forward-slash command lines so javaw PID matching must normalise
   separators.
## 8. Environment bootstrap

* JDK 25, MSVC 2022 BuildTools, CMake, Ninja, DXC (x64).
* A Prism Launcher instance with Minecraft 26.4 + Fabric loader 0.20.1 + Fabric API 0.169.2+26.4.
* AMD FSR SDK 2.4.0 signed DLLs beside `dx12_mc.dll` (see README — not committed).
* D3D12 debug layer: install the Windows optional capability `Tools.Graphics.DirectX` for validation runs.
* Set `pauseOnLostFocus:false` and `guiScale` deliberately in `options.txt` when automating; remember the
  title screen is capped at 60 fps by vanilla.

---

## 9. Reporting format

When you finish, report:

```
Files changed: <paths>
Mechanism:     <log lines proving the code ran>
Effect:        <harness JSON delta / measured numbers>
Regression:    <the no-regression block above, verbatim>
Default:       <what ships, flag-gated or not, and why>
Open:          <what you could not settle, and what would settle it>
```

A clean negative with numbers is a valid and valuable outcome. Overstating a result is the only
unacceptable one — the project's worst regressions were shipped on the strength of "verified" claims that
had measured the wrong thing.

---

## 10. Local factory (repo-local control plane)

`factory/` is the machine interface for autonomous work. It wraps the existing scripts and harnesses; it is
not a second build system.

- `python factory/cli.py doctor --json` before a work session: it reports whether PIX, RDTS/RGP, PresentMon,
  the factory Prism instance, the built DLL, the client kill-scope contract and the GPU sensors are present.
- `python factory/cli.py tick --tier unit` is the fast inner loop (~10 s CPU sensors -> cases). Explicit runs:
  `run start --tier unit|shader|smoke|gfx|core|integration`, then `run wait --id <id>` and `run report --id <id> --json`.
  `gfx` runs the safe scene benchmark (`bench/scenes/*.json` via `scripts/gfx-suite.py`), gating
  `gfx.safety`/`gfx.masks` plus device-removal/DRED; scenes must be self-contained or the tier fails.
  `shader` runs offscreen `dx12host` GPU self-tests + the PIX capture sensor; `integration` is the client-lane
  acceptance tier (refusal proofs + save guard + one PID-scoped smoke run).
- **Agents must not compose PowerShell one-liners for factory work.** Call the CLI; it invokes existing
  scripts with `powershell.exe -File` and argument lists, so quoting and 5.1 pitfalls stay out of agent text.
- GPU/client work takes a lease stored in the shared git directory (`lease acquire --kind gpu|client`).
  Run `client hold` before playing; the factory refuses to launch while a client/launcher is running.
- **The client is PID-scoped.** `instance provision` creates the dedicated `DX12-26.4-factory` instance
  (excludes the user's `New World` save); `client launch/stop` go through `scripts/factory-client.ps1`, which
  stops only state-recorded PIDs after re-verifying their identity. Unowned javaw/PrismLauncher is never killed.
- `next --json` picks the highest-priority workable case. Dispatch with `dispatch --role fixer` (claims the
  case, prints the bounded packet) and `dispatch --role verifier --candidate <commit>`; mirror the case into
  one DSH team task. Close a case with `case accept --id CASE-... --run RUN-... --candidate <commit> --json`
  only: the report must be verdict pass, tied to the case, from a clean checkout, and every acceptance check
  must pass. `case close` only cancels.
- A scheduled DSH tick runs `tick --tier unit` daily (09:00 Asia/Bangkok); client/GPU tiers are deliberate.
- Client tiers run `scripts/client-watch.ps1` (`guard.client_watch`): it samples frame/log progress, hung-window
  state, DEVICE LOST and working set and takes PNG screenshots; a 45 s stall, device loss or runaway fails the
  run. Treat a hung tool call as a client freeze until the watcher artifacts say otherwise.
- Client tiers also reset the factory world first (`guard.world_install`): a hash-verified
  template beside the Prism instance is copied over the save every run, so benchmark runs
  cannot mutate the world the committed baseline depends on (manifest in `bench/worlds/`).
- **Offline lane (always):** factory client tiers replay a machine-local javaw template with dummy credentials through a restricted-handle `CreateProcess` (no sign-in/account changes). A missing template is a refusal, not a Prism fallback; clean checkouts set `DX12_OFFLINE_TEMPLATE`. The hash-verified benchmark world is installed before every client run, and startup UI is skipped (`onboardAccessibility:false`, `tutorialStep:none`, `narrator:0`, `skipMultiplayerWarning:true`). Details: docs/OFFLINE-CLIENT-2026-12-13.md.
- Quality before throughput: deterministic checks gate cases; LLM judges are advisory. `context --json`
  tracks the injected footprint. The factory is a byproduct; do not add dashboards, orchestrators or
  more prose until the loop is high-trust.
- Cases live in `factory/cases/` (committed); runs/evidence in `factory/runs/`, `factory/evidence/` (ignored).
  Machine toolchain paths live in the ignored `factory/env.local.json` (or `FACTORY_ENV_FILE`). The factory
  never merges to main. Owner gates: shipped defaults, visual quality, dependencies/SDKs, merge to main.
- Details: `factory/README.md`. DSH skill: `.dsh/skills/redstone-factory/SKILL.md`.

---

## 11. Authoritative references (verify, don't remember)

The reference layer is `docs/SPECS.md` + `docs/specs/sources.json` (pinned registry) +
`docs/specs/anchors.json` + `python scripts/specs.py` (`find`, `decl`, `oracles`, `verify`, `index`).
Authority: machine oracle > pinned machine data > canonical spec > community docs. Never cite an
older Java spec (repo targets Java 25). `static.spec_pins` (unit tier) fails if
`java-mod/gradle.properties` moves without re-pinning the registry.
