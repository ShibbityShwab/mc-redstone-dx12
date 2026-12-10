# RTX Remix port - feasibility and porting plan (2026-12-10)

Status: research complete, no code changed. This document exists so the next session can start the
port without repeating the SDK research.

## Sources

* Remix SDK documentation (NVIDIAGameWorks/dxvk-remix):
  https://github.com/NVIDIAGameWorks/dxvk-remix/blob/main/documentation/RemixSDK.md
* Remix C header / C++ wrapper:
  https://github.com/NVIDIAGameWorks/dxvk-remix/blob/main/public/include/remix/remix_c.h and remix.h
* Prior art: a Fabric/Java "RTX Remix for Minecraft" mod (Java facade + mixins + native Remix
  runtime) is described in a third-party article (AIGC-generated, paywalled, treat as a pointer only):
  https://blog.gitcode.com/6104e6b846d5a3106936795cc44872bc.html

## What the Remix SDK actually is

* A plain C API (`remix_c.h`, optional C++ wrapper `remix.h`) whose implementation lives inside
  dxvk-remix's **64-bit `d3d9.dll`**. It is loaded explicitly (`remixapi_lib_loadRemixDllAndInitialize`,
  then `remixapi_Interface::Startup`).
* It is a **renderer, not an injectable pass**: Remix owns its presentation (its own swapchain /
  present call) and renders the frame itself. Version compatibility is bound at compile time
  (`REMIXAPI_VERSION_*`; an app built for 0.a.b only works with 0.a.d binaries).
* Resources: textures (`CreateTextureFromFile`, file-path based only at present), meshes
  (`CreateMesh`, fixed `remixapi_HardcodedVertex` layout, surfaces with per-surface material),
  materials (`CreateMaterial` + opaque/translucent `pNext` extension structs), lights
  (`CreateLight` + sphere/rect/disk/cylinder/distant/dome extension structs).
* Per frame: `SetupCamera`, `DrawInstance` (mesh + transform, instancing allowed),
  `DrawLightInstance`, `Present`; `SetConfigVariable("rtx.*")` for runtime options.
* Lighting model: distant light (sun), dome light (sky), local lights; materials with albedo/
  roughness/etc; path tracing + NVIDIA denoising (DLSS ray reconstruction) internally.

## Critical constraint for this project: GPU vendor

Remix is NVIDIA's path-tracing runtime: it is distributed as NVIDIA RTX Remix and documented for RTX
GPUs; its image pipeline relies on NVIDIA tech (DLSS / ray reconstruction, NGX). This project's target
machine is an **AMD RX 9070 XT**. We have no evidence Remix runs on AMD, and its documented
dependencies make that unlikely.

Consequence: "port the RTX Remix runtime into the mod" is not viable on this hardware. What IS viable,
and is the recommended reading of the request, is to **port the Remix feature set** into our own
D3D12/AMD renderer:

| Remix feature | Our existing counterpart | Gap |
|---|---|---|
| Path-traced direct lighting | DXR sun-cone RT shadows (`rt_shadows`) | only sun, no local lights |
| Denoised radiance (ray reconstruction) | FSR Ray Regeneration ("RR") | already shipped; pop-in fixed 2026-12-10 |
| Global illumination cache | FSR Radiance Caching (NRC, `rt_nrc`) | sun/ambient only, no block lights |
| Sky / atmosphere / clouds | vanilla sky + cloud mixin | no physical sky model, no layers |
| PBR-ish materials | G-buffer guides: estimated albedo/roughness | texture-based material graph missing |
| Upscaling + frame generation | FSR 4 Native AA/Quality, AMD FG | already shipped |

So the port becomes a series of feature upgrades on the existing AMD path, not an integration of the
NVIDIA runtime. A Remix-API bridge module remains possible as a separate, flag-gated NVIDIA-only
extra (feed meshes/lights to a second Remix window) but cannot ship to this machine.

## Recommended phased plan

Phase 0 (done): SDK research + vendor constraint (this document).

Phase 1 - local block lights (best value/effort): collect emissive/light-emitting blocks near the
player (torch, lantern, glowstone, lava, campfire) in Java, upload as a light buffer to native, and
inject them into (a) the NRC GI sampling as extra radiance sources and (b) the RT shadow pass as
extra shadow casters. Config key `rtx_lights` (default 0). Acceptance: night scene with torches shows
colored local light and shadows, NRC GI sees the light, gate green (feature off by default).

Phase 2 - material model: extend the G-buffer guides from estimated albedo/roughness to per-block
texture-sampled albedo + roughness + emissive, using the existing block atlas; consume them in
NRC/RR. Acceptance: albedo-driven GI changes (colored wool/carpet bleed) with measured image deltas.

Phase 3 - sky/atmosphere: replace vanilla sky with a physical sky model (Rayleigh/Mie + sun disc +
cloud layers) behind `rtx_sky_atmosphere`, feeding the same sun direction into RT shadows/NRC.
Acceptance: sunrise/noon/sunset screenshots + harness brightness table.

Phase 4 - RT reflections for water/glass (DXR secondary rays at half resolution + existing denoiser),
behind `rtx_reflections`.

Phase 5 (optional, NVIDIA-only): a `remix_bridge` executable that consumes the same exported scene
(meshes/lights/camera) through the Remix API for machines with RTX GPUs, build instructions and a
documented rollback. Not shippable to the AMD target.

## Rollback and safety

Every phase is behind its own config key (default 0) and does not touch the shipped profile;
`scripts/check.ps1` stays green with features off, and each accepted phase commits with
mechanism/effect/no-regression evidence. No user save changes are needed (light/material data is
derived at runtime).

## First implementation step (next session)

Implement Phase 1: `rtx_lights`. Java side: a per-frame light collector over the loaded chunks
(radius ~48 blocks, cap ~256 lights, packed world position + color + intensity), pushed to a new
native light buffer with a debug log line; native side: extend the NRC GI input to sample the light
buffer (simple inverse-square point lights with visibility from the existing RT scene) and log the
number of active lights. Acceptance: `[dx12-nrc-gi] lights=N` in dll-diag, night-scene screenshot
delta, gate PASS with the feature off.