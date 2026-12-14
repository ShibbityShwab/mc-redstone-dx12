# Minecraft AMD "Redstone" — a native Direct3D 12 renderer for Minecraft Java 26.4

A **D3D12 renderer for Minecraft Java 26.4**, with AMD's FSR "Redstone" stack integrated into the native layer:
FSR 4 upscaling, FSR Ray Regeneration, FSR Frame Generation and FSR Radiance Caching, plus our own
hardware ray-traced sun shadows.

It is distributed as a Fabric mod **plus** a native `dx12_mc.dll` — because Minecraft Java is a Java game
whose renderer is swappable. See [Architecture](#architecture) for why that is not a shortcut.

> **W7 cutover dry-run (2026-12-14):** the native renderer is Rust under `renderer/`; the C++ tree
> `native/` was deleted from this branch and remains only at tag `cpp-reference-2026-12-13` as
> provenance/oracle. `renderer/out/dx12_mc.dll` is the only native artifact. The feature table below
> records the frozen reference renderer's measured baseline, which is the Rust parity target. The
> authoritative product definition is `docs/PRODUCT.md`; current state and open issues are in
> `docs/STATUS.md`; the cutover record and rollback plan are in `docs/W7-CUTOVER-2026-12-14.md`.

> **Status: experimental.** It runs, renders and is usable, but several defects are open (see
> [Known issues](#known-issues)). Not affiliated with Mojang, Microsoft, NVIDIA or AMD.

---

## Architecture

```
Minecraft 26.4 (Java) — world, entities, physics, UI, networking
        │  calls the GPU-abstraction API: com.mojang.renderpearl.*
        ▼
java-mod/ (Fabric mod)        ← implements that API as a D3D12 backend
        │  every pipeline / command / resource → JNI
        ▼
renderer/ (dx12_mc.dll, Rust) ← the actual renderer (the only native tree)
        device · queues · swapchain · PSOs · heaps · barriers   (crates/gpu)
        + FSR 4 upscaling        (crates/ffx)
        + FSR Ray Regeneration   (crates/ffx)
        + FSR Frame Generation   (crates/ffx)
        + FSR Radiance Caching   (crates/ffx)
        + DXR sun-cone shadows   (crates/rt + crates/shaders/hlsl/rt_sun_cone_shadow.hlsl)
        + hand denoiser          (crates/rt)
        + G-buffer               (crates/rt; automatic inside rt_denoise=1)
```

**Why a mod and not a standalone client:** 26.x introduced `renderpearl`, an abstraction layer whose backend
is replaceable. That seam is what makes a native renderer possible without reimplementing the game. A
standalone C++ client would mean rewriting world generation, chunk meshing, entity rendering, UI and the
network protocol — and it could not ship Mojang's assets.

**Why 26.4:** Realms are on 26.4. The port from 26.3 required API changes in `renderpearl`, pipeline
creation (`PipelineBuilder.generateBackendCreateInfo`), `DeviceLimits` field reordering (a silent
zero-size staging buffer otherwise), and 33 mixin retargets. See `docs/PORTING-NOTES-26.4.md`.

---

## What works

| Feature | State | Evidence |
|---|---|---|
| D3D12 backend for 26.4 | ✅ | 199 JNI exports (197 Java natives), in-world at ~120 fps |
| FSR 4 upscaling (4.1.2) | ✅ | `src=857x482 out=1280x720` (67% render scale) |
| DXR sun shadows | ✅ | authored HLSL, sun cone 0.267° (physical), `ratio=1.00` vs denoiser `angularRadius` |
| Hand denoiser | ✅ | 0.1658 → 0.0376 noise with Ray Regeneration |
| Native-resolution HUD after upscale | ✅ | `[dx12-hud] composite ok hud=1280x720` |
| In-game settings screen | ✅ | F9 or Video Settings → "DirectXmod Settings…", 27 wired controls |
| Water mask | ✅ | real `R32_FLOAT` mask from `LevelTargetBundle.waterMask` |
| In-process benchmark harness | ✅ | `scripts/bench.ps1` (scenario matrix, steady-state series, committed baseline) |
| FSR Frame Generation (4.0.2) | ✅ enabled (all-on profile) | 2.00× present rate in-world, no freeze; the old cold-start freeze was our own diagnostic re-entering the FI swapchain from inside its present callback (`docs/FRAMEGEN-26.4-COLDSTART-FIX.md`); known latency/UI-at-render-rate/shadow-shimmer caveats |
| FSR Radiance Caching (0.9.0) | ✅ enabled (all-on profile) | trains in-engine; composite lifts blacks (up to +14% image mean at low sun) rather than adding light — accepted in the all-on decision (`docs/ALL-REDSTONE-ON-2026-12-09.md`) |
| G-buffer + direct-diffuse denoise | ✅ internal (Ray Regeneration) | P2 UAV-descriptor fix made the radiance ring real (mean 0.70, coverage 51%, resolved 0.644 vs raw 0.689); the dead `gbuffer` switch is gone — the path is automatic inside `rt_denoise=1`, now enabled |

## Known issues

1. **All AMD Redstone features are enabled** in the shipped profile as of 2026-12-09 late (owner
   decision): FSR 4 upscaling, Ray Regeneration (`rt_denoise=1`), Frame Generation (`amd_fg=1`),
   Radiance Caching (`rt_nrc=1`). Cost and caveats are measured in
   `docs/ALL-REDSTONE-ON-2026-12-09.md`: all-on is ~74 fps mean vs ~119.5 all-off; Ray Regeneration
   alone and Frame Generation alone are free, the RR+FG pair costs ~31% (open item), NRC adds ~10%.
   NRC also darkens the no-material sky by 2.9% (09:00) to 7-8% (12:00) - an open defect; the visible
   sky speckle is in cloud pixels, not the no-material sky (deep-sky passthrough measured, 1e-5).
2. ~~Item icons in the hotbar render tiny.~~ Fixed: viewport = full attachment, 48x48 px item icons.
3. ~~Frame Generation freezes on the first generated frame's present.~~ **Fixed 2026-12-09** (our
   `logLiveSwapchainIndex` diagnostic called the FI swapchain's `GetBuffer()` from inside FFX's present
   callback) and **enabled** in the all-on profile; 2.00x verified in-world, with the documented
   latency/UI/shimmer caveats.
4. **Radiance Caching** is enabled (all-on profile) but still needs a real material G-buffer for a
   physically correct composite: it lifts blacks additively (up to +14% image mean at low sun), accepted
   in the all-on owner decision.
5. **No per-object motion vectors**, no path tracer, no authored materials - this is the structural gap
   versus RTX Remix. See `docs/REMIX-ARCHITECTURE-PORT.md`.

---

## Requirements

| Component | Version used |
|---|---|
| Minecraft | 26.4 (Fabric loader 0.20.1, Fabric API 0.169.2+26.4) |
| JDK | 25 (Temurin 25.0.5.1) |
| Native toolchain | Rust 1.100 (`renderer/rust-toolchain.toml`), MSVC 2022 BuildTools, DXC (x64) |
| GPU | AMD RDNA4 tested (RX 9070 XT). DXR 1.1 required for shadows; RDNA4 for the ML features |
| Driver | Adrenalin 26.11.2 (RT + FSR 4 + FG) |
| OS | Windows 11 |

AMD binaries are **not** committed. Fetch them from the FSR SDK 2.4.0 release
(`Kits/FidelityFX/signedbin/`): `amd_fidelityfx_dx12.dll` (loader), `amd_fidelityfx_upscaler_dx12.dll`,
`amd_fidelityfx_denoiser_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`,
`amd_fidelityfx_radiancecache_dx12.dll`. Place them next to `dx12_mc.dll`.

## Build

```powershell
# Java mod (produces java-mod/build/libs/redstonerender-<version>.jar)
cd java-mod
$env:JAVA_HOME = "<path-to-jdk-25>"
$env:GRADLE_USER_HOME = "<path-to-gradle-home>"
.\gradlew.bat build --no-daemon

# Native renderer (produces renderer/out/dx12_mc.dll; the only native artifact)
.\scripts\build-renderer.ps1

# CPU test suite (no GPU, no client; GPU probes are #[ignore]d in the source)
.\scripts\test-renderer.ps1
```

The scripts are **repo-relative**: they derive every path from this checkout and take the
machine-specific ones as parameters or environment variables (resolved in the order
parameter → env → repo default → legacy layout → clear error):

| What | Parameter | Environment | Default |
|---|---|---|---|
| JDK 25 | `-JdkHome` | `DX12_JDK_HOME` / `JAVA_HOME` | auto-detect |
| MSVC / vcvars | `-VcVars` | `DX12_VCVARS` | auto-detect |
| DXC (build-time shaders) | — | `DX12_DXC_EXE` / `DX12_DXC_DIR` | `tools/dxc` / PATH |
| Prism instances | `-PrismInstances` | `PRISM_INSTANCES` | `%APPDATA%\PrismLauncher\instances` |
| Prism instance | `-InstanceId` | `DX12_INSTANCE` | `DX12-26.4` |
| AMD signed FSR DLLs | `-FsrDllDir` | `DX12_FSR_DLL_DIR` | SDK/legacy locations |
| fabric-api jar | `-FabricApiJar` | `DX12_FABRIC_API_JAR` | instance mods |

`scripts/deploy-dx12-26.4.ps1` packages the jar with the DLL, installs it into a Prism
instance and relaunches. It kills both `javaw` and `prismlauncher` first, because an
already-running Prism handles `--launch` without the caller's environment. `-NoLaunch`
packages/installs only.

On a machine whose PowerShell execution policy is Restricted, run a script as
`powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\<script>.ps1`.

## Benchmarking

```powershell
# canonical: scenario-matrix harness (one launch, N scenarios, fps + mask + image)
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\sun-times.json -Tag mytag
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\sun-times.json -Tag mytag -UpdateBaseline
.\scripts\bench.ps1 -Mode matrix -Determinism -Tag det
.\scripts\bench.ps1 -Mode parallel -Instances 2 -Scenarios bench\scenarios\s3-p2.json
```

The harness runs entirely in-process: it opens a **copy** of a test world, freezes time and weather, waits
for the BLAS/TLAS to settle, samples a steady-state series, reads back the RT masks, measures fps, writes
one JSONL row per scenario plus a PNG, and compares against the committed baseline
(`bench/baseline-matrix.jsonl`) with per-metric tolerances. No mouse, no keystrokes, no focus
requirements — which matters, because automation cannot reliably drive Minecraft's raw-input SDL window.
See `docs/HARNESS.md`.

The deprecated single-pass harness was removed on 2026-12-13; its spec is archived at
`docs/archive/HARNESS-26.4.md`. `scripts/bench.ps1` is the only benchmark entrypoint and is ~13× faster
per scenario.

## Repository layout

```
java-mod/     Fabric mod: renderpearl backend, mixins, settings UI, bench entrypoint
renderer/     Rust renderer: crates/ (gpu, passes, rt, ffx, shaders, native), tools/, docs/; out/dx12_mc.dll
bench/        bench scenarios (scenarios/) and artifacts (matrix-*.jsonl, baseline-matrix.jsonl)
docs/         status, audits, harness, porting notes, Remix gap analysis, NRC research
scripts/      build / deploy / benchmark helpers (paths are parameters/env, see Build)
```

## Contributing / agent workflows

`AGENTS.md` is the handoff document for automated work: file-ownership map, verification protocol, and
the ground rules that keep parallel agents from corrupting each other's runs. Read it before dispatching
or doing work here.

## Credits

* [DirectXmod](https://github.com/366862732/DirectXmod) — the original Java mod this is ported from.
* AMD GPUOpen — FidelityFX SDK 2.4.0 (FSR Upscaling 4.1.2, Ray Regeneration 1.2.1, Frame Generation 4.0.2,
  Radiance Caching 0.9.0).
* Fabric / Loom, and the Minecraft modding ecosystem that makes the backend seam usable.
