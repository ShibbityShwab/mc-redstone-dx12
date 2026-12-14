# AGENTS.md — handoff for automated work on this repository

This document exists so a fresh agent (or a swarm of them) can work here without repeating the mistakes
that cost this project the most time. Read it fully before editing anything.

---

## 1. What this project is (30 seconds)

**Redstone Renderer**: an AMD RDNA4-native D3D12 renderer for Minecraft Java 26.4, delivered as a Fabric
mod (`java-mod/`) plus a native renderer behind `dx12_mc.dll`. The mod is the **adapter**; the native
renderer is the product. Game logic stays vanilla Java.

**Rust-only native tree since the W7 cutover (2026-12-14).** The native renderer is Rust under
`renderer/`; the C++ tree `native/` was deleted from the working tree and exists only at tag
`cpp-reference-2026-12-13` as provenance/oracle. There is no C++ build lane and no second native
artifact: `renderer/out/dx12_mc.dll` is the only native output. The Rust DLL exports the same JNI ABI:
**197 Java natives / 199 DLL exports** (2 orphan exports; `renderer/docs/ABI.md` is authoritative).
Product, platform and non-goals live in `docs/PRODUCT.md`; per-subsystem porting contracts live in
`renderer/docs/PORTING-MANIFEST*.md` (their `native/...` paths are provenance into that tag).
The cutover record and rollback plan are in `docs/W7-CUTOVER-2026-12-14.md`.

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
4. **Native diagnostics never reach Minecraft's log.** They go to the file sink
   `<workspace>\dll-diag.log` via the Rust diag crate (`renderer/crates/diag`, which reproduces the
   frozen `dx12_diag_log` contract). `<workspace>` is `$DX12_WORKSPACE` if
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
9. **Research first; do not reinvent a solved subsystem.** Before implementing a generic D3D12, FFX,
   swapchain, descriptor, barrier, denoiser, or RenderPearl piece, search AMD's FidelityFX SDK/Cauldron
   samples, Microsoft's DirectX-Graphics-Samples, the Minecraft renderer ecosystem (Sodium, Iris,
   VulkanMod, LumenFX, NeoForge RenderPearl changes), and maintained Rust crates. Prefer adapting a
   proven implementation or framework; record the source URL/commit and license in
   `docs/PRIOR-ART.md`/the relevant porting doc. Translation from C++ to Rust is expected. Keep a custom
   implementation only when the oracle behavior or the JNI/Minecraft contract genuinely requires it, and
   say why. This is a private open-source project, but provenance still matters.

---

## 3. Repository map and file ownership

Use this to pick **disjoint** file sets when running several agents at once.

| Area | Files | Notes |
|---|---|---|
| Java backend core | `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassBackend.java`, `Dx12CommandEncoderBackend.java`, `Dx12GpuSurface.java`, `Dx12GpuTexture.java`, `Dx12GpuBuffer.java`, `Dx12Device.java` | one owner at a time |
| Rust renderer | `renderer/crates/**`, `renderer/docs/**`, `scripts/build-renderer.ps1`, `scripts/test-renderer.ps1` | the only native layer; C++ reference only at tag `cpp-reference-2026-12-13` |
| RT / denoise driver (Java) | `dx12/Dx12RtShadowDriver.java`, `Dx12RtScene.java`, `Dx12HudTarget.java`, `DlssFrameCapture.java` | one owner |
| Config / UI | `config/Dx12Config.java`, `gui/Dx12SettingsScreen.java`, `gui/Dx12VideoSettingsScreen.java`, `Dx12Mod.java`, `lang/*.json` | UI work groups here |
| Mixins | `mixin/*.java` + `resources/redstonerender.mixins.json` | 33 mixins; every target must be `javap`-verified |
| Device layer (Rust) | `renderer/crates/gpu/**` | device, heaps, PSOs, barriers, copies, swapchain |
| Passes (Rust) | `renderer/crates/passes/**` | raster, HUD, blit, LOD, shader-pack bridge |
| RT / denoise (Rust) | `renderer/crates/rt/**` | BLAS/TLAS, SBT, sun shadows, G-buffer, hand denoise, motion |
| AMD integrations (Rust) | `renderer/crates/ffx/**` | FSR4, FG, RR, NRC; the one C++ SEH shim lives here |
| Shaders | `renderer/crates/shaders/hlsl/*.hlsl` + `renderer/crates/shaders/build.rs` | build-time DXC; the `.hlsl` is the source of truth |
| JNI | `renderer/crates/native/src/exports/**` + `Dx12Native.java` | 197 natives / 199 exports; signatures must match both sides (`renderer/docs/ABI.md`) |

Nothing under `docs/` is executable; feel free to correct it.

---

## 4. Build / deploy / benchmark

```powershell
# Java
cd java-mod
$env:JAVA_HOME       = "<jdk-25>"
$env:GRADLE_USER_HOME= "<gradle-home>"
.\gradlew.bat build --no-daemon

# Rust renderer (the only native tree; output renderer/out/dx12_mc.dll)
.\scripts\build-renderer.ps1

# Rust CPU test suite (no GPU, no client; GPU probes are #[ignore]d in the source)
.\scripts\test-renderer.ps1
#   Everything machine-specific is a parameter or env var, resolved in this order:
#   parameter > env > repo-relative default > error. MSVC is resolved by scripts\common.ps1
#   (-VcVars / DX12_VCVARS); DXC is discovered by renderer/crates/shaders/build.rs
#   (DX12_DXC_EXE / DX12_DXC_DIR / tools/dxc).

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
`docs/STATUS.md` (or a new dated doc) with the evidence inline.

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

## 7. Backlog

The pre-Rust C++ backlog is archived at `docs/archive/AGENTS-BACKLOG-2026-12-09.md` (all items
closed; kept as evidence). The current backlog is the Rust rewrite waves in `docs/PRODUCT.md` and
`renderer/docs/PORTING-MANIFEST.md`. The W7 cutover deleted the C++ tree; no new C++ features are
accepted and there is no C++ build lane to revive. Open W7 follow-ups (Rust GPU sensor runner,
pending-shader ports) are listed in `docs/W7-CUTOVER-2026-12-14.md`.

---

## 8. Environment bootstrap

* JDK 25, MSVC 2022 BuildTools, Rust 1.100 (pinned by `renderer/rust-toolchain.toml`), DXC (x64)
  for build-time shader compilation. CMake/Ninja are no longer needed.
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
  the factory Prism instance, the built Rust DLL, the client kill-scope contract, the test toolchain
  (cargo, MSVC, DXC) and the Rust GPU-probe sensors are present.
- `python factory/cli.py tick --tier unit` is the fast inner loop (Rust CPU suite -> cases; warm runs are
  tens of seconds). Explicit runs:
  `run start --tier unit|shader|gpu|smoke|gfx|core|integration`, then `run wait --id <id>` and `run report --id <id> --json`.
  `gfx` runs the safe scene benchmark (`bench/scenes/*.json` via `scripts/gfx-suite.py`), gating
  `gfx.safety`/`gfx.masks` plus device-removal/DRED; scenes must be self-contained or the tier fails.
  `shader` runs static contracts + the Rust shader-catalog suite + the shader-set Rust `#[ignore]` GPU
  probes; `gpu` runs the complete 51-probe Rust suite offscreen (no client, lease held by the factory;
  per-probe validation/DRED evidence from `factory/gpu-probes.json`). The C++ `dx12host`/PIX/sun-cone
  sensors were deleted with `native/` at W7; `scripts/gpu-probes.ps1` is the GPU lane that replaced them.
  `integration` is the client-lane acceptance tier (refusal proofs + save guard + one PID-scoped smoke run).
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
