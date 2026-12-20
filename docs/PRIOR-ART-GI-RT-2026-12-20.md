# Global illumination, ray-traced shadows, and path tracing — prior art and design decision (2026-12-20)

Status: **research record + first implementation slice**. Sources were read on 2026-12-20
(primary vendor/project docs and source). This document does not change the shipped default:
`rt_path_trace` remains opt-in (`0` by default) pending owner visual review.

## 1. Bottom line

The project's custom **sun-cone visibility mask** was the wrong abstraction for the default
lighting model. Sampling directions inside the sun's angular cone is valid; the mistake was to
turn it into a standalone binary visibility mask, then bolt that mask onto display-space
colouring through a separate denoiser and NRC path. Modern renderers instead sample a light
direction, evaluate the material/BRDF at that sampled direction, and denoise the **radiance**
(or split diffuse/specular radiance) with guides that describe the actual primary surface.

We are keeping a sampled angular sun only as an **importance-sampling PDF inside next-event
estimation (NEE)**. The path-trace mode (`rt_path_trace=1`) now owns the frame instead of being
an additive preview over the legacy cone/hand/RR/NRC stack. On the default hybrid path we
stopped paying for the hand denoiser when Ray Regeneration actually consumes the raw stochastic
mask, and made the diagnostic probe ray sparse.

Measured on this machine on 2026-12-20 (RX 9070 XT, 2560×1440 window, internal 1715×964 at
render_scale 67, fixed smoke/courtyard pose):

| Path | Settings | fps (rendered) |
|---|---|---:|
| Hybrid (legacy cone), final build | shipped all-on (`amd_fg=1;hdr=1`) | 123.6 |
| Path-trace-owned, **maskless**, final build | shipped all-on + `rt_path_trace=1;rtx_lights=1` | 125.5 |
| Hybrid, earlier pre-maskless build | `amd_fg=0;hdr=0` | 103.3 |
| Path trace still using cone for G-buffer guides, earlier build | `amd_fg=0;hdr=0;rt_path_trace=1;rtx_lights=1` | 132.7 |
| Path trace with guides mask, earlier build | shipped all-on + path trace | 112.6 |
| Previous Stage-C11 all-on path trace (additive preview) | committed `ultimate-full-c11` report, courtyard `on` | 80.7 |

The two final-build rows are same pose/resolution/internal scale and same-second measurement
conditions; path trace also builds the water TLAS (1.456 M vs 1.304 M tris), so at minimum it no
longer pays a measurable fps penalty for owning lighting. The old-C11 comparison is across commits.
These are single-run smoke rows, not a new baseline; see §5 for exact runs and caveats. No
visual-superiority claim is made.

## 2. What was wrong with the custom sun-cone path

From the code audit (`rt_sun_cone_shadow.hlsl`, `Dx12RtShadowDriver`, `rt_lighting.hlsl`,
`rt_path_trace.hlsl`):

1. **Visibility is not radiance.** The legacy shader averages binary rays over the cone and writes
   only the mean (at the shipped 4 spp: `{0, .25, .5, .75, 1}`). The composite then attenuates the
   entire display-encoded pixel by `1 - strength·(1 - visibility)`, independent of `N·L`, albedo
   or the BSDF. Back-facing/grazing pixels can be darkened as if sun-shadowed. That is an
   artistic mask multiply, not a light-transport estimator.
2. **The surface is invented from depth.** World position/normal come from one-pixel central
   differences of reversed-Z depth; normals face the camera, not the sun. Silhouette pixels with
   any non-geometry neighbour are treated as fully lit. The bias is a fixed `0.05 + 0.05(1-N·L)`
   block offset. There is no real hit material or UV.
3. **The estimator was incomplete.** It never rejected per-sample directions below the receiver
   horizon and does not transmit through water/glass (`RAY_FLAG_FORCE_OPAQUE` over the opaque
   TLAS). The built-in diagnostic miss ray was another full-resolution DXR ray per pixel.
4. **The same shortcut existed inside the path tracer.** `SunVisibility()` sampled a direction
   `L` inside the cone, but `AddDirect()` evaluated diffuse `N·S` and the GGX specular lobe at the
   *centre* `S`, not at `L`. That is a visibility fraction times a centre-direction BRDF, which is
   biased near the terminator and for glossy highlights.
5. **The denoising contract was disconnected from the signal.** The hybrid route runs RR on a
   direct-diffuse radiance formed from the mask; the hand denoiser is bypassed when guides are
   ready but was still executing two full-resolution passes every frame. The path-trace preview
   also ran the whole hybrid stack first and then overwrote its image, paying for both systems.
6. **The old cone is not needed by the new path.** As of this change, the path-trace-owned frame
   does not dispatch the legacy sun-cone pass at all. Its RR guides come from capture depth/motion,
   colour and the G-buffer; the path tracer supplies its own direct and indirect signals. The
   legacy mask is now only the hybrid carrier / fallback.

## 3. How established implementations do it

| Approach | Published contract / algorithm | Fit for Redstone Renderer |
|---|---|---|
| **AMD FSR Ray Regeneration 1.2.1** | A decoupled ML denoiser for noisy ray-traced radiance/visibility signals. Supports direct/indirect diffuse + direct/indirect specular together. Its docs require first-bounce **albedo absent** from all four radiance signals, passed separately as `diffuseAlbedo`/`specularAlbedo`, and multiplied back after denoising. It expects low-correlation/white noise, good normal/linear-depth/motion guides, and recommends radiance caching for deeper paths. ([denoising.md v2.4.0](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v2.4.0/Kits/FidelityFX/docs/techniques/denoising.md)) | Already integrated and runs on this RDNA4 host. The four-signal seam is the right foundation. **Current gap:** our path-trace shader still bakes primary diffuse albedo/F0 into its signals, so RR filters an albedo-modulated input; fix this before judging visual quality. |
| **SVGF / NVIDIA NRD (REBLUR, RELAX, SIGMA)** | Spatiotemporal reconstruction driven by G-buffer guides (normal, roughness, view-Z, motion). NRD targets 1 path/pixel and reports 0.40 ms for `SIGMA_SHADOW` at 1440p on RTX 4080. `SIGMA` is the shadow-only denoiser; NRD explicitly notes its weighted `Σ(L_i·S_i)` formulation is biased when shadows overlap, and recommends separating very bright sources such as the sun. ([SVGF, HPG 2017](https://research.nvidia.com/publication/2017-07_spatiotemporal-variance-guided-filtering-real-time-reconstruction-path-traced); [NRD README v4.17.1](https://github.com/NVIDIA-RTX/NRD/blob/v4.17.1/README.md)) | Useful as a non-AMD reference/fallback; NRD is NVIDIA-oriented and not the native AMD stack. Do not stack it on RR. Its lesson is direct: shadow denoising should receive a radiance-like signal and real guides, and the sun is best sampled separately. |
| **ReSTIR DI / GI / PT** | Spatiotemporal reservoir resampling reuses light/path candidates. DI (Bitterli et al., TOG 2020) targets many-light direct lighting; GI (Ouyang et al., CGF 2021) reuses indirect paths; PT (RTXDI) adds hybrid shift mapping for glossy/low-roughness transport. RTXDI PT docs stress decorrelation before DLSS Ray Reconstruction because temporal reuse creates cross-sample correlation that neural denoisers may treat as signal. ([ReSTIR DI DOI](https://doi.org/10.1145/3386569.3392481); [ReSTIR GI DOI](https://doi.org/10.1111/cgf.14378); [RTXDI ReSTIR PT guide](https://github.com/NVIDIA-RTX/RTXDI/blob/main/Doc/RestirPT.md)) | Strong follow-on once the base signal and guides are contract-correct. With <=8 deterministic local lights per cell, DI may not pay yet; GI/PT is where the real indirect-noise win is. Reuse needs extra reservoir buffers, validation/history logic, and decorrelation before RR. |
| **NVIDIA RTX Remix for Minecraft** | Full path-traced renderer for Minecraft Java 1.21.1 on RTX 30-series+; every block, mob and item is lit by the path tracer; LabPBR materials, glass transmission/refraction, emissive torches. RTX Remix documentation names RTXDI/ReSTIR GI as core runtime lighting algorithms. It is NVIDIA-only and cannot be run on this RX 9070 XT. ([project README](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft); [runtime user guide](https://raw.githubusercontent.com/wiki/NVIDIAGameWorks/rtx-remix/Runtime-User-Guide.md)) | The right quality yardstick for completeness: path-traced primary visibility and materials, not a mask over raster colour. The gap is content/material/guide completeness, not DXR API version. |
| **Other Minecraft RT projects** | Radiance (hardware RT world/entities/transparency, NRD + upscaler, 26.x port in progress), Raydium (VulkanMod fork with RT shadows/reflections/entities and DLSS RR), Vulkanite (RT interop for shader authors), SEUS PTGI (software ray tracer inside shaderpacks). ([Radiance](https://github.com/Minecraft-Radiance/Radiance); [Raydium](https://github.com/chimxpt/raydium); [Vulkanite](https://github.com/sjrsjz/vulkanite-modified); [SEUS PTGI](https://www.sonicether.com/SEUS/)) | Ecosystem practice is consistent: real ray-traced transport for lighting/reflections/emissives, temporal/spatial reconstruction, and eventually entity/geometry completeness. No mature project uses a standalone binary sun-cone mask as its GI solution. |
| **FidelityFX Brixelizer GI 1.0.1 / DDGI probes** | Compute-based GI using sparse SDF cascades, 8×8 octahedral screen probes, brick SH irradiance cache, previous-lit radiance cache and quarter-res specular pre-trace. Requires CS 6.6 and an SDK v1.1.4 host/runtime; distance field carries no material textures. DDGI gives low-frequency diffuse irradiance with distance-based leakage rejection. ([Brixelizer GI docs](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/techniques/brixelizer-gi.md); [RTXGI-DDGI algorithm](https://github.com/NVIDIAGameWorks/RTXGI-DDGI/blob/main/docs/Algorithms.md)) | Legit fallback for no-RT/weak GPUs or low-frequency diffuse fill. Adding a second FidelityFX runtime and voxel SDF builder is larger than fixing the path tracer we already have; not the primary route for RX 9070 XT. |
| **AMD Hybrid Shadows / Hybrid Stochastic Reflections** | Tile classification plus shadow maps to bound ray ranges, ray tracing only selected tiles, and 1-spp denoising. Exists in FidelityFX v1.1.4 samples but not the 2.4 API. ([Hybrid Shadows](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/samples/hybrid-shadows.md); [Hybrid Reflections](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/samples/hybrid-reflections.md)) | Useful hybrid fallback ideas (tile selection/ray intervals), not a full GI or off-screen occlusion solution. Keep for low-end fallback, not the path-traced route. |
| **DirectX-Graphics-Samples / MiniEngine DXR** | Reference DXR service setup, SBT/root-signature patterns, 1-spp diffuse hit shading and accumulation. ([DXR samples](https://github.com/microsoft/DirectX-Graphics-Samples/tree/master/Samples/Desktop/D3D12Raytracing)) | Reference for DXR plumbing only; our PSO/SBT code already follows it. |

## 4. Algorithm choice for this repository

Use **1-spp path tracing with NEE/MIS + guides + AMD FSR Ray Regeneration**, not a standalone
shadow mask:

- Sample the sun angle in NEE; evaluate `N·L`, Lambert and GGX at that sampled L. Keep the cone
  only as the light PDF. Evaluate local block lights as radiance with shadow rays. Longer term,
  add MIS between light sampling and emissive-hit/BSDF sampling.
- Emit the four radiance signals RR is built for (direct/indirect diffuse/specular). Correct the
  RR contract (first-bounce albedo/first-bounce specular albedo absent, reapplied after denoise)
  and make primary-hit guides (normal, roughness, albedo, depth, motion) come from the same hit.
- Denoise with RR, then compose in linear HDR before FSR4/FG/HDR10. Do not resurrect the cone
  mask or stack a second denoiser.
- Add radiance caching only after the base contract is clean. Existing NRC 0.9.0 still trains on
  its own grid samples and is not fed by path-traced indirects; do not re-enable it as an additive
  display-space term over the path-traced signals.
- Only then consider ReSTIR DI (if many lights are added), ReSTIR GI/PT (for indirect noise
  reduction), or Brixelizer-style probe GI for a low-end fallback. Those are measured follow-ons,
  not prerequisites for a correct first path-traced frame.

## 5. First implementation slice (2026-12-20)

### 5.1 Default hybrid performance and bring-up

- **Hand denoise is deferred** when the shared G-buffer is ready and RR consumes the raw stochastic
  mask (`Dx12RtShadowDriver`). The two full-resolution compute passes were previously executed
  every frame while their output was unused. It remains available as the guideless/legacy or
  RR-failure fallback. Log: `[rt-shadow] hand denoise deferred: shared G-buffer + Ray Regeneration
  own the filter chain (two redundant full-resolution passes skipped)`.
- **Diagnostic probe ray is sparse**: `rt_sun_cone_shadow.hlsl` now traces the guaranteed-miss
  probe on a 1-in-16 lattice (non-probed pixels carry nominal 1.0), removing ~0.94 of the 5 DXR
  rays/pixel in the mask pass. `.r` visibility is unchanged; a broken miss path still drops
  `missProbe` from 100% to ~93.75%. The shader pin/snapshot in `catalog.rs`/`tests/catalog.rs`
  was updated with an explanatory comment.
- **Bring-up fixes**: factory now strips PowerShell 7 module roots from `PSModulePath` before
  invoking Windows PowerShell 5.1 (otherwise `Get-FileHash` fails inside build/bench scripts);
  `check.ps1` reads only the latest 40k diag lines instead of materialising the 1 GB append-only
  `dll-diag.log` into a 14 GB PowerShell array (which had hung runs after CHECK output and left
  stale client leases). The stale lease was released and the oversized log rotated.

### 5.2 Opt-in path-trace-owned frame

With `rt_path_trace=1`:

- **No legacy sun-cone dispatch**, no hand denoise, no single-signal legacy RR, no NRC, no legacy
  hybrid composite. The path tracer emits the four linear signals; a dedicated native AMD RR
  1.2.1 context consumes all four; the Java linear-HDR preview composite writes the final colour.
- The shared G-buffer still supplies RR guides, but is built **maskless** from capture depth +
  motion + colour (the native G-buffer now falls back to capture depth when the mask pass did not
  run). Native `rt_gbuffer_frame` owns `last_denoise_camera`/jitter for path-trace RR instead of
  relying on the legacy RR dispatch.
- On path-trace failure, the Java driver restores the legacy mask, rebuilds guides with real
  visibility, and falls through to the hybrid chain (fail-open).
- **Sun NEE corrected**: `SampleSunDirection()` samples uniformly in solid angle; `AddDirect()`
  checks `N·L` and evaluates diffuse + GGX at the sampled `L`; `rt_sun_angle` is wired into the
  path-trace constants instead of the old hard-coded 0.6° cone.
- In-process bench / mask-stat plumbing marks the mask series bypassed for path-trace frames, so
  the benchmark does not wait on a mask that is intentionally not dispatched.

### 5.3 Evidence captured today

- Factory smoke after the default-path changes: `RUN-20261220-192923-526aca` passed 10/10 steps at
  **115.4 fps** (`-2.9%` vs committed baseline; masks raw/resolved within 0.7%/0.2%, hand series
  intentionally skipped and verified by the new deferred-hand log gate). A later focused run
  `keep-live2` also passed at 111.1 fps (-6.4%). `check.ps1 -SelfTest`: 43/43 after updating the
  pattern table for deferred hand denoise. The final smoke build (`RUN-20261220-194555-5f797e`)
  passed 10/10 at **107.3 fps** on its retry (the first attempt hit the occluded-window throttle;
  see caveat below). Full Rust workspace tests and Java JUnit tests pass.
- 1440p smoke pose (`WinWidth=2560, WinHeight=1440`, render_scale=67 => 1715×964), final build:
  - hybrid shipped all-on: **123.6 fps** (`bench/matrix-hybrid-allon-1440.jsonl`, 1.304 M tris);
  - path-trace-owned, maskless, shipped all-on + `rtx_lights=1`: **125.5 fps**
    (`bench/matrix-pt-maskless-launch-1440.jsonl`, 1.456 M tris incl. water TLAS).
  - Earlier build before removing the cone from guides: hybrid fg-off/hdr-off **103.3 fps**
    (`matrix-hybrid-1440.jsonl`); path trace **112.6 fps** all-on (`matrix-pt-capture-allon.jsonl`)
    and **132.7 fps** fg/hdr off (`matrix-ptfast-1440.jsonl`).
  - Reference: previous committed Stage-C11 all-on courtyard **80.7 fps** (additive preview).
- Path-trace mechanism lines (dll-diag): `[rt-path-trace] dispatch ok: ... outputs=4 ...`,
  `[rt-denoise] path-trace 4-signal dispatch ok: 1715x964 signals=direct_diffuse|direct_specular|indirect_diffuse|indirect_specular ... dispatches=600`, and
  the absence of any `rt-shadow first dispatch` line for the maskless launch session. A 2560×1440
  capture from `bench/matrix-pt-maskless-launch-1440-path-trace-smoke.png` shows textured
  sky/terrain/water intact, with no black-screen or validator error. The previous maskless
  G-buffer run confirms RR works from capture depth/motion/colour guides.
- **Important measurement caveat**: fps rows move by tens of percent depending on whether the
  FIFO swapchain window is foreground/occluded on this desktop (observed 28–115 fps at the same
  720p smoke settings). Treat single rows as directional; use foreground paired runs or timestamps.
  The 1440p rows above are single runs and are not a substitute for a full paired matrix.
- `rtx_lights=1` was set on path-trace rows, but the smoke-pose logs still report `lights=0`
  (no local-light candidates in that cell). Local-light NEE is therefore not visually exercised
  by this capture; the sunny outdoor smoke pose tests sun NEE and sky fill.

## 6. Open issues / next slices (priority order)

1. **RR albedo contract** — current path-trace signals still include first-bounce albedo/F0.
   Produce unmodulated signals for the four RR inputs and multiply denoised output by the same
   primary-hit diffuse/specular albedo guides. Move guides to primary path-trace hit attributes
   (normal, roughness, albedo, linear depth, motion) in the same pass or a shared G-buffer fill.
2. **Owner visual review + default decision** — `rt_path_trace` is still opt-in. The measured
   speed now favors the path-traced frame at 1440p in this test, but material completeness and RR
   contract correctness should be reviewed before changing the shipped default. Removing the
   legacy cone from default hybrid (or routing hybrid through radiance NEE) is the follow-on once
   the owner chooses the visual target.
3. **Full-scene coverage** — per-pixel atlas UV/texture sampling and LabPBR normal/roughness/
   emission maps; true entity/particle/held-item TLAS instances; sky/cloud model in secondary
   rays; secondary water/glass transport and caustics; opacity/cutout support.
4. **Reuse/caching after contract fixes** — ReSTIR GI/PT for indirect noise (with decorrelation
   before RR), or an NRC bridge trained on path-traced indirect samples. Do not add either as an
   additive display-space heuristic.
5. **Instrumentation** — per-pass GPU timestamp queries, foreground-status/vsync recording in
   benchmark rows, and validation-layer runs for the new maskless G-buffer path. Remove the
   remaining first-frame legacy fallback overhead if it proves visible in a full showroom matrix.

## 7. Sources (accessed 2026-12-20)

- AMD FSR Ray Regeneration 1.2.1 technical docs: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v2.4.0/Kits/FidelityFX/docs/techniques/denoising.md>
- NVIDIA NRD README v4.17.1: <https://github.com/NVIDIA-RTX/NRD/blob/v4.17.1/README.md>
- NVIDIA SVGF paper: <https://research.nvidia.com/publication/2017-07_spatiotemporal-variance-guided-filtering-real-time-reconstruction-path-traced>
- RTXDI ReSTIR PT guide: <https://github.com/NVIDIA-RTX/RTXDI/blob/main/Doc/RestirPT.md>
- ReSTIR DI: Bitterli et al., ACM TOG 2020, <https://doi.org/10.1145/3386569.3392481>
- ReSTIR GI: Ouyang et al., CGF 2021, <https://doi.org/10.1111/cgf.14378>
- RTX Remix for Minecraft README: <https://github.com/NVIDIAGameWorks/rtx-remix-minecraft>
- RTX Remix Runtime User Guide: <https://raw.githubusercontent.com/wiki/NVIDIAGameWorks/rtx-remix/Runtime-User-Guide.md>
- Radiance Minecraft: <https://github.com/Minecraft-Radiance/Radiance>
- Raydium: <https://github.com/chimxpt/raydium>
- Vulkanite: <https://github.com/sjrsjz/vulkanite-modified>
- SEUS PTGI: <https://www.sonicether.com/SEUS/>
- FidelityFX Brixelizer GI: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/techniques/brixelizer-gi.md>
- RTXGI-DDGI algorithms: <https://github.com/NVIDIAGameWorks/RTXGI-DDGI/blob/main/docs/Algorithms.md>
- AMD Hybrid Shadows: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/samples/hybrid-shadows.md>
- AMD Hybrid Stochastic Reflections: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/v1.1.4/docs/samples/hybrid-reflections.md>
- Microsoft DirectX-Graphics-Samples DXR: <https://github.com/microsoft/DirectX-Graphics-Samples/tree/master/Samples/Desktop/D3D12Raytracing>
