# Minecraft AMD "Redstone" — a native Direct3D 12 renderer for Minecraft Java 26.4

A **D3D12 renderer for Minecraft Java 26.4**, with AMD's FSR "Redstone" stack integrated into the native layer:
FSR 4 upscaling, FSR Ray Regeneration, FSR Frame Generation and FSR Radiance Caching, plus our own
hardware ray-traced sun shadows.

It is distributed as a Fabric mod **plus** a native `dx12_mc.dll` — because Minecraft Java is a Java game
whose renderer is swappable. See [Architecture](#architecture) for why that is not a shortcut.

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
native/ (dx12_mc.dll, C++)    ← the actual renderer
        device · queues · swapchain · PSOs · heaps · barriers
        + FSR 4 upscaling        (fsr4_upscale.cpp)
        + FSR Ray Regeneration   (fsr_ray_regeneration.cpp)
        + FSR Frame Generation   (amd_fg.cpp)
        + FSR Radiance Caching   (fsr_radiance_cache.cpp, nrc_gi.cpp)
        + DXR sun-cone shadows   (dx12_rt_scene.cpp + shaders/rt_sun_cone_shadow.hlsl)
        + hand denoiser          (rt_hand_denoise.cpp)
        + G-buffer               (rt_gbuffer.cpp)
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
| D3D12 backend for 26.4 | ✅ | 173 JNI natives, in-world at ~120 fps |
| FSR 4 upscaling (4.1.2) | ✅ | `src=857x482 out=1280x720` (67% render scale) |
| DXR sun shadows | ✅ | authored HLSL, sun cone 0.267° (physical), `ratio=1.00` vs denoiser `angularRadius` |
| Hand denoiser | ✅ | 0.1658 → 0.0376 noise with Ray Regeneration |
| Native-resolution HUD after upscale | ✅ | `[dx12-hud] composite ok hud=1280x720` |
| In-game settings screen | ✅ | F9 or Video Settings → "DirectXmod Settings…", 27 wired controls |
| Water mask | ✅ | real `R32_FLOAT` mask from `LevelTargetBundle.waterMask` |
| In-process benchmark harness | ✅ | `scripts/bench-inproc.ps1`, steady-state series, JSON baselines |
| FSR Frame Generation (4.0.2) | ⛔ off | freezes on the first generated frame's present (AMD FI swapchain) |
| FSR Radiance Caching (0.9.0) | ⛔ off | converges in-engine, but its composite lifts blacks instead of adding light |
| G-buffer + direct-diffuse denoise | ⛔ off | implemented end-to-end but the radiance ring reads zero; `gbuffer=0` |

## Known issues

1. **AMD Ray Regeneration darkens the image (~35%).** Root-caused to reversed-Z sky depth (`0`) being
   converted to a far-plane linear depth (1024), so the denoiser treats sky as a surface 1 km away and
   emits ~0. Fix under verification.
2. **Item icons in the hotbar render tiny.** Root-caused to `beginRenderPass` setting the raster viewport
   to the render-area rect instead of the full attachment; only `GuiItemAtlas` uses a sub-rect area.
3. **Frame Generation freezes** on the first generated frame's present inside AMD's FI swapchain.
4. **Radiance Caching** cannot be shipped without a real material G-buffer (its input record needs albedo
   the renderer does not produce).
5. **No per-object motion vectors**, no path tracer, no authored materials — this is the structural gap
   versus RTX Remix. See `docs/REMIX-ARCHITECTURE-PORT.md`.

---

## Requirements

| Component | Version used |
|---|---|
| Minecraft | 26.4 (Fabric loader 0.20.1, Fabric API 0.169.2+26.4) |
| JDK | 25 (Temurin 25.0.5.1) |
| Native toolchain | MSVC 2022 BuildTools, CMake ≥ 3.2x, Ninja, DXC (x64) |
| GPU | AMD RDNA4 tested (RX 9070 XT). DXR 1.1 required for shadows; RDNA4 for the ML features |
| Driver | Adrenalin 26.11.2 (RT + FSR 4 + FG) |
| OS | Windows 11 |

AMD binaries are **not** committed. Fetch them from the FSR SDK 2.4.0 release
(`Kits/FidelityFX/signedbin/`): `amd_fidelityfx_dx12.dll` (loader), `amd_fidelityfx_upscaler_dx12.dll`,
`amd_fidelityfx_denoiser_dx12.dll`, `amd_fidelityfx_framegeneration_dx12.dll`,
`amd_fidelityfx_radiancecache_dx12.dll`. Place them next to `dx12_mc.dll`.

## Build

```powershell
# Java mod (produces java-mod/build/libs/DirectXmod-26.4.jar)
cd java-mod
$env:JAVA_HOME = "<path-to-jdk-25>"
$env:GRADLE_USER_HOME = "<path-to-gradle-home>"
.\gradlew.bat build --no-daemon

# Native renderer (produces native/build-native/bin/dx12_mc.dll)
.\scripts\build-native-26.4.ps1      # wraps vcvarsall + cmake --build
```

`scripts/deploy-dx12-26.4.ps1` packages the jar with the DLL, installs it into a Prism instance and
relaunches. Paths at the top of that script are machine-specific — set them for your install.

## Benchmarking

```powershell
.\scripts\bench-inproc.ps1 -Tag baseline -UpdateBaseline
.\scripts\bench-inproc.ps1 -Tag gbuffer1 -Profile gbuffer1
.\scripts\bench-inproc.ps1 -Tag final -KeepClient
```

The harness runs entirely in-process: it opens a **copy** of a test world, freezes time and weather, waits
for the BLAS/TLAS to settle, samples a steady-state mask series, reads back denoiser radiance, writes
`bench/inproc-<tag>.json` and a PNG, and compares against a baseline. No mouse, no keystrokes, no focus
requirements — which matters, because automation cannot reliably drive Minecraft's raw-input SDL window.

## Repository layout

```
java-mod/     Fabric mod: renderpearl backend, mixins, settings UI, bench entrypoint
native/       D3D12 renderer: src/, shaders/ (.hlsl), third_party/ (vendored FSR headers), tests/
docs/         status, audits, harness, porting notes, Remix gap analysis, NRC research
scripts/      deploy / build / benchmark helpers
```

## Contributing / agent workflows

`AGENTS.md` is the handoff document for automated work: file-ownership map, verification protocol, and
the ground rules that keep parallel agents from corrupting each other's runs. Read it before dispatching
or doing work here.

## Credits

* [DirectXmod](https://github.com/quantumaidasan/DirectXmod) — the original Java mod this is ported from.
* AMD GPUOpen — FidelityFX SDK 2.4.0 (FSR Upscaling 4.1.2, Ray Regeneration 1.2.1, Frame Generation 4.0.2,
  Radiance Caching 0.9.0).
* Fabric / Loom, and the Minecraft modding ecosystem that makes the backend seam usable.
