
# Strategy: play Java Edition Realms with friends + all AMD features + Remix-like look, reuse first

## Hard constraints (from the goal)

1. **Platform must stay the real Minecraft Java Edition client** (Fabric mod, client-only). Realms runs
   the official server: our mod cannot change server behaviour, so everything must be derived client-side
   from what Realms already sends (chunks, lights, entities, sky). Our Java adapter + `dx12_mc.dll` is the
   only way to get D3D12 + AMD Redstone features in real Java Edition; Horizon (Rust client) is not a path
   (no Realms/Fabric compatibility, different renderer) - it stays a design reference only.
2. **All AMD Redstone SDK 2.4 features stay on**: FSR 4 upscaling (already wired to render_scale presets),
   Frame Generation (already shipped), Ray Regeneration (fixed, gate green), Radiance Caching at gain=25
   (accepted). These are the AMD-side equivalents of DLSS/Reflex/RTX Remix's upscaler+denoiser, so the
   remaining Remix gap is the *look*: path-traced-style GI, local lights, PBR materials, sky, reflections.
3. **Realms is latency/vanilla-server bound**: keep client GPU cost within the existing envelope; every new
   feature stays flag-gated with the shipped default safe (`rtx_lights=0`, `rt_lighting=0`).

## Reuse-first principle: do not reinvent what already exists

| Piece | Reuse source (adopt, don't build) | Where it lands in our renderer |
|---|---|---|
| PBR materials | **LabPBR resource packs** (`_n` normal, `_s` specular/roughness, emissive) are a de-facto standard already used by Iris/PBR servers; the user can drop in any existing PBR pack | texture sampling in `rt_gbuffer`/radiance pass: albedo/normal/roughness/emissive from the block atlas + sidecar maps (Remix phase 2) |
| Sky/atmosphere | open physical sky implementations (Hillaire-style ray-marched atmosphere; used by many shader packs/papers) | replace vanilla sky in our shaders behind `rtx_sky` (phase 3) |
| GI algorithm | published **ReSTIR DI/GI** (renderer-agnostic research/implementations) and **voxel-GI** pack techniques (e.g. Rethinking Voxels-style voxel grid GI) | choose one behind `rt_lighting=1`: our existing NRC cache already covers multi-bounce indirect; for direct local lights use ReSTIR-style reservoir sampling over the light grid |
| Denoising | **AMD FSR Ray Regeneration** (already integrated) and NRC's own temporalisers | radiance-space denoise of the multi-light direct buffer, replacing the mask-multiply path |
| Upscaling/FG | **AMD FSR 4 + FSR Frame Generation** (already integrated) | already done |
| Local lights | our `rtx_lights` collector + native light buffer + NRC light list (already working, probe-verified) | extend to the radiance pass with the Horizon-style per-cell candidate grid |
| RT scene | our existing chunk TLAS (built for sun shadows) | reuse for all shadow/GI rays; add a translucent layer later for water reflections |

## Concrete sequence (each step flagged, committed, gate-verified)

1. **Radiance pass step 1** (`rt_lighting=1`): multi-light ray-traced direct radiance (sun cone + sky dome +
   light-grid block lights) into RGBA16F; legacy mask path remains default/fallback. (Spec exists:
   `docs/RTGI-RADIANCE-SPEC.md`.)
2. **Radiance denoise + linear composite**: FSR RR radiance mode + linear addition; A/B/A with its own noise
   floor; this is the architectural fix for the camera-locked light/streak artifact.
3. **LabPBR material model**: load `_n`/`_s` maps from the active resource pack (zero authoring by the user),
   feed the G-buffer guides and radiance pass; accept any existing PBR pack.
4. **Physical sky + clouds** behind `rtx_sky`, with sun/sky feeding the same lighting model.
5. **RT reflections** for water/glass at reduced resolution + the existing denoiser; optional.
6. Only when the look is verified: consider enabling defaults (owner decision), keep Realms-safe fallback.

## What we explicitly will NOT do

* No Horizon/Fabric JAR bridging, no Rust client rewrite (breaks Realms + existing mods).
* No NVIDIA Remix runtime (NVIDIA-only; documented in `docs/RTX-REMIX-FEASIBILITY-2026-12-10.md`).
* No custom PBR texture format: adopt LabPBR so existing packs work.
* No server-side changes: Realms compatibility requires client-only.