# RTX Remix for Minecraft 26.3 fork + AMD compatibility patch: boots and path-traces on RDNA4, but guide buffers and the present path are the blockers

## Summary

The `rtx-remix-minecraft-26-3` fork (v0.3.0) **does** initialise NVIDIA's RTX Remix runtime on an **AMD Radeon RX 9070 XT (RDNA4)** when combined with the AMD compatibility patch (`v0.1.1-amd.4`), despite both projects targeting different Minecraft versions. The bridge binds because the fork's JNI surface is a strict subset of the patch's exports.

The result is a working, path-traced Minecraft 26.3 at 2560x1440. It is not yet usable as a daily driver because of two remaining issues:

1. **Denoiser input (guide) data appears absent/invalid on AMD**, producing residual grain and smear that no denoiser mode clears.
2. **Horizontal scanline artifact** in the present path (bridge child-window copy), independent of any Remix graphics setting.

Both are bridge/runtime issues, not configuration.

## Environment

| Component | Version |
|---|---|
| GPU | AMD Radeon RX 9070 XT (RDNA4, gfx1201), 16 GB |
| Driver | AMD Software: Adrenalin Edition 26.11.2 (32.0.32029.2010) |
| OS | Windows 11 (10.0.26300) |
| Java | Eclipse Temurin 25.0.5.1 |
| Launcher | Prism Launcher 12.0.0 |
| Minecraft | 26.3, Fabric 0.19.5 |
| Fork | `kazumasa200/rtx-remix-minecraft-26-3` v0.3.0 (`rtx-remix-renderer-0.3.0-202610281319-8b21a07-win64`) |
| AMD patch | `TheAutomatic/rtx-remix-minecraft-amd-patch` `v0.1.1-amd.4` |
| OptiScaler | v0.9.5-final |
| OpenRR-ASI | v0.1.7.1plus3 |

## Why the patch binds to a 26.3 fork

JNI resolves by symbol name at call time, so a newer host works if it declares only methods the older bridge implements.

* Upstream 1.21.1 mod declares **74** Java `native` methods.
* 26.3 fork declares **66** — every one a strict subset; **no new natives**.
* Patch `remixbridge.dll` exports **74** `Java_com_nvidia_rtxremix_RemixBridge_*` symbols (verified by scanning the PE for the export names).
* Both fork and upstream use the identical class: `com.nvidia.rtxremix.RemixBridge`.

Methods removed in the fork (exported but unused, harmless): `faultInRemixCall`, `generateWaterNormals`, `processWorkingDirectory`, `setCrashDirectory`, `setCrashDumpDetail`, `setProcessEnvironmentVariable`, `setRemixFaultForwarding`, `waterNormalsTextureSize`.

## Boot sequence (working)

`remix-bridge-amd.log` on the successful run:

```
[RemixBridge-AMD] Pre-loaded OptiScaler: ...\remix-sdk\OptiScaler.dll (handle: ..., err: 0)
[RemixBridge-AMD] Vulkan Hook: patched d3d9.dll IAT vulkan-1.dll!vkGetInstanceProcAddr (..., sparseWave32=1, mipgenFix=1)
[RemixBridge-AMD] Sparse Wave32: physDev=... subgroupSize 64 -> 32 (min=32 max=64 ...)
[RemixBridge-AMD] g_remix.Startup returned 1 (targetHwnd=..., useRemixOwnedChildWindow=8)
[RemixBridge-AMD] Native child window Startup failed, retrying with s_cleanHwnd fallback...
[RemixBridge-AMD] Created WS_CHILD presentation HWND ... (2560x1440)
[RemixBridge-AMD] Sparse Wave32: vkCreateDevice ok (...)
[RemixBridge-AMD] Fallback g_remix.Startup returned 0
[RemixBridge-AMD] Sparse Wave32: matched compact compute shader module=... ballot=1 knownName=1
[RemixBridge-AMD] Mipgen Fix: added COLOR_ATTACHMENT_BIT (hit=1 ...)
```

Key point: the **first** `g_remix.Startup` returns 1; only the `s_cleanHwnd` fallback path succeeds. On this configuration the primary path never works.

## FSR 4 upscaling requires corrected DLL precedence

Initially OptiScaler resolved the driver's FFX DLL and FSR 4 never initialised:

```
[W] Config::CheckUpscalerFiles nvngx.dll not found!
[E] `anonymous-namespace'::HookCreateModel Couldn't find FSR 4 model selection in 7FFA45760000
[I] FfxApiProxy::InitFfxDx12_SR LoadResult: false
```

Placing the bundled `amd_fidelityfx_*.dll` **next to `OptiScaler.dll`** (not in a subfolder) fixes it, because the Windows loader resolves relative to the loading module:

```
[I] `anonymous-namespace'::HookCreateModel Hooked FSR 4 model selection ...
[I] FfxApiProxy::InitFfxVk_SR Loaded from ...\remix-sdk\amd_fidelityfx_upscaler_vk.dll
[I] FfxApiProxy::InitFfxVk_SR LoadResult: true
```

Also note `CheckForGPU Setting Dx12Upscaler to fsr31 because RDNA4 GPU is detected` — OptiScaler defaults to FSR 3.1 on RDNA4, which is backwards. `VulkanUpscaler=fsr4` / `Dx12Upscaler=fsr4` must be forced.

## OpenRR plugin does not load with `Plugins.Path=auto`

`LoadAsiPlugins=true` alone was insufficient; no plugin load line appeared. Setting an explicit absolute path fixed it:

```
[I] LoadAsiPlugins Loaded: ...\remix-sdk\OptiScaler\plugins\openrr-amd.asi
```

## Remaining artifacts and what was ruled out

All tests at 2560x1440 exclusive fullscreen, `rotrBLOCKS` 128x LabPBR materials.

| Test | Variants tried | Result |
|---|---|---|
| Screen-door / block pattern | `sparseRendering.quality` 0.3, 0.9, 1.0; `enableSparseRendering=false`; dither 0/1/2 | Pattern persists in shadowed smooth surfaces |
| Gradient banding | `srgbDither` 0 (off), 1 (spatial), 2 (spatial+temporal) | Temporal dither reads as TV static; spatial dither leaves a visible coloured grid; off leaves banding |
| Grain | `rtx.denoiser` 0/1/2 (none / NRD / RR-via-OpenRR) | NRD helps most; residual grain remains in all modes |
| Upscale blockiness | `rtx.dlss.enable` true (FSR 4 via OptiScaler) vs false (native) | Grit persists at native resolution, so not upscaling |
| Materials | vanilla 16x vs 128x LabPBR | Correctness improves; artifacts unchanged |
| Still-camera convergence | stand still 5-10 s | Noise does **not** settle |

The convergence test is the important one: a temporal denoiser must converge on a static camera. It does not. That suggests the denoiser is not receiving usable temporal guides.

**Hypothesis:** the fork feeds DLSS Ray Reconstruction through NVX (`m_dlssSupported`), and on AMD the spoof satisfies the capability check but the actual guide inputs (motion vectors, normals, depth) either are not produced or are not valid. NRD and OpenRR consume them too, so all three denoisers underperform. This would also explain coloured smear on thin geometry (grass, leaves) — failed reprojection.

## Horizontal scanline artifact — bisected to the tracer/interop layer

Faint horizontal lines across the whole image, visible on smooth surfaces, independent of material.

Bisection performed (each step verified with an in-game **F2 framebuffer capture**, so the artefact is confirmed to be **in the rendered image, not added at presentation**):

| Variant | Settings | Lines present? |
|---|---|---|
| Full stack | sparse 0.9, NRD, FSR 4, dither spatial | yes |
| Dither off | `srgbDither=0` | yes |
| Sparse off | `enableSparseRendering=false` | yes |
| Wave32 patch off | `REMIX_AMD_SPARSE_WAVE32=0` (verified `sparseWave32=0`) | yes |
| **All post off** | `denoiser=0`, `sparse=false`, `dlss.enable=false`, `dither=0` | **yes** |

Because the lines survive in raw tracer output at native 2560x1440, they are produced by the path tracer / render-target interop rather than by denoising, upscaling, dithering or sparse sampling.

Two additional data points:

* A **bridge source patch** was built and tested (MSVC 2022 BuildTools, patched `src/remixbridge.cpp` to retry `useRemixOwnedChildWindow = true` against a clean parent instead of dropping to direct present). The new path succeeds (`Clean-host owned-child Startup returned 0`) but the lines are unchanged — consistent with them being upstream of presentation.
* Borderless mode previously produced a **2561**-wide presentation surface on a 2560 display; exclusive fullscreen corrects this to 2560 and the lines persist.

**Most likely cause:** row-pitch/format handling in the render-target copy or the D3D9<->GL interop path (`dxvkCopyRenderingOutput` / `GlInterop` import), i.e. inside the runtime/`remix-sdk` interop rather than in anything a config value controls.

## Reproduction

1. Install the 26.3 fork via its `installer.ps1 -Mode Install -Unattended -Launcher Prism`.
2. Launch once so `remix-sdk/` extracts (expect `Failed to initialize RTX Remix: GENERAL_FAILURE` with the stock bridge).
3. Back up `remix-sdk/remixbridge.dll`; replace with the patch's `remixbridge.dll`.
4. Copy `OptiScaler.dll`, `OptiScaler.ini`, and all `amd_fidelityfx_*.dll` into `remix-sdk/` **root**.
5. Copy `openrr-amd.asi` to `remix-sdk/OptiScaler/plugins/`, and the whole `openrr-amd/` directory to `remix-sdk/openrr-amd/`.
6. In `OptiScaler.ini`: `[Spoofing] Vulkan=true`, `VulkanExtensionSpoofing=true`; `[Plugins] LoadAsiPlugins=true`, `Path=<absolute path to plugins>`; `[Upscalers] VulkanUpscaler=fsr4`, `Dx12Upscaler=fsr4`.
7. Launch; verify `Fallback g_remix.Startup returned 0` in `rtx-remix/logs/remix-bridge-amd.log`.

## Request

1. **Confirm/deny the JNI-subset reasoning**, and if correct, consider supporting 26.x in the patch rather than version-locking to 1.21.1.
2. **Document whether guide buffers (motion vectors/normals) are produced on the AMD path.** If they are not, no denoiser can work and this should be stated; if they are, please document how to enable them.
3. **Look at the fallback-only startup and the scanline/present path** — both appear to be bridge-side and affect image quality regardless of Remix settings.
4. **Note the FSR 4 DLL precedence and `fsr31` auto-selection issues** from section above; they silently disable FSR 4.

## Disclosure

This configuration is unsupported and untested by the patch author or the fork author. All findings above are from direct experimentation on one machine. No NVIDIA files were modified, and the original `remixbridge.dll` and `nvngx_dlssg.dll` were backed up.
