# Path tracing Stage-B — hybrid-guided preview fix (still not full RR/material parity)

Status: **Stage-B hybrid-guided preview**, opt-in `rt_path_trace=1`, default off. Branch
`swarm/res-pathtrace`, based on main `00a4b53`. No client capture was produced in this round; the
lead's Stage-A capture is the evidence that motivated this fix. No visual-superiority claim.

## 1. What Stage-A actually captured

Lead ran the ultimate suite on the RX 9070 XT at 2560×1440 (internal 1715×964), all-on 104.97 fps,
exact `[rt-path-trace] dispatch ok:` observed, six rows complete. The report's mechanical gates
passed, but the image was not showroom-ready (`bench/showroom/runs/ultimate-stage-a/contact-stage.png`):

| stage row | rendered fps | luma mean | HF rms | saturation | observation |
|---|---:|---:|---:|---:|---|
| `on` (Stage-A preview) | 105.0 | 0.412 | 0.0305 | 0.072 | grey near-black silhouettes / dark water pit vs hybrid |
| `rr-off` | 126.2 | 0.412 | 0.0302 | 0.072 | same preview image |
| `nrc-off` | 115.9 | 0.417 | 0.0265 | 0.058 | same preview image |
| `pt-off` (hybrid fallback) | 111.9 | 0.492 | 0.0105 | 0.127 | bright, colourful textured stage |
| `rt-off` | 206.0 | 0.550 | 0.0119 | 0.129 | unshadowed baseline |

`on` vs `pt-off`: **-8.0 pp luma, full MAE 0.1089, HF -65.4 %, gradient -78.1 %** — a huge visible
delta, but in the wrong direction for showroom quality.

**Root cause:** Stage-A's preview replaced every covered world pixel with the path tracer's
neutral-proxy radiance (`albedo 0.8 / roughness 0.7 / f0 0.04`) after Reinhard+gamma. The ray scene
has no per-hit textures, LabPBR normal/roughness maps, entities or proper water, so that replacement
discarded the hybrid renderer's texture/geometry/entity/water carrier and frequently produced low
radiance (especially water with albedo 0 and sun-opposite faces). This was a **composite/exposure
mismatch**, not a failure of the four-signal dispatch (which was live and diag-observed).

## 2. Stage-B change: preserve the carrier, modulate with path-traced lighting

Changed [Dx12PathTracePass.java](../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java)
composite shader (`COMPOSITE_PS`) and the constants sent by `Dx12RtShadowDriver`:

1. **Keep hybrid scene colour as the material/texture/geometry/water carrier.** The preview reads
   the existing raw world-colour copy (`SceneColor`, t0) and never overwrites it with neutral-proxy
   path radiance. Textures, coloured wool walls, glowstone/sea-lantern emission, water colour,
   clouds, particles and entities therefore remain present and as bright as the hybrid row, while
   the path-traced signals modulate lighting and add reflection evidence.
2. **Exposure-calibrated diffuse gain.** `diffuse = DirectDiffuse + IndirectDiffuse`;
   `gain = clamp(0.66 + 0.95 * luma(diffuse), 0.78, 1.55)` blended by a confidence term so a
   near-zero diffuse signal (water has albedo 0) leaves the hybrid base unchanged instead of
   darkening it. A neutral proxy under the updated sun strength 4.0 lands near 0.5-0.9 radiance,
   mapping to a modest above-1 gain on lit surfaces; shadowed surfaces stay near the 0.78 floor.
3. **Bounded coloured-GI tint.** Normalize the path-traced diffuse RGB by its luminance, clamp the
   tint to [0.55, 1.55], and blend 30 % into the hybrid carrier. This lets path-traced coloured
   bounce (red/blue walls, sky) influence the image without discarding texture detail or letting a
   noisy sample recolour the frame.
4. **Ambient/sky fill from indirect energy.** Add
   `(0.55, 0.68, 0.90) * (0.035 + 0.08 * saturate(luma(indirectDiffuse)))` to covered pixels. This
   lifts shadow/water pits; direct sun and local lights remain in the diffuse signal at primary and
   bounce vertices (the existing camera-centred block-light grid is uploaded with `rtx_lights=1`).
5. **Specular as highlights, not replacement.** `specular = DirectSpecular + IndirectSpecular`;
   add `clamp(specColor,0,2) * (specTone * 0.32)` where `specTone = luma/(1+luma)`. Water reflections
   and glossy sun highlights become visible over the water/floor carrier without turning the
   surface black when path specular is weak.
6. **Broader path lighting constants.** Sun strength 3.0→4.0; sun tint `(1.0,0.96,0.92)`; sky
   colour `(0.45,0.55,0.72)` and sky strength 0.35→0.60. Horizon remains derived from zenith in the
   constant writer. The shader's sun-cone NEE, sky continuation and block-light NEE are unchanged;
   the four outputs are still the RR-shaped signals (no raw-signal-only claim).
7. **Soft shoulder above 0.8** clamps extreme highlights after modulation; sky/uncovered pixels
   keep the original hybrid colour through `lerp(scene, outColor, coverage)`.

The composite now needs **no new bindings or ABI**; it remains an in-place fix in
`Dx12PathTracePass` plus the existing constants ring.

## 3. What is still not solved (do not overclaim)

- **AMD RR still does not consume these four new signals.** The Stage-B preview reads the raw
  four signals and uses them as lighting/reflection evidence. The existing RR route still filters
  the existing direct-diffuse/G-buffer path; a real four-signal RR integration (context +
  `DIRECT_SPECULAR` / `INDIRECT_DIFFUSE` / `INDIRECT_SPECULAR` dispatch descriptors + guides) is
  the top Stage-C item. Do not call this "RR-denoised path tracing" yet.
- **Hit materials are still neutral proxies in the ray scene.** The hybrid carrier supplies the
  visible textures for primary pixels, but secondary rays still use block-grid normals and the
  default albedo/roughness, not per-hit LabPBR data. Coloured-wall bounce is approximated.
- **Entities/particles are not in the TLAS.** They remain visible through the hybrid carrier but
  do not cast ray-traced GI/reflections or appear on secondary hits.
- **Water is not refracting/absorbing.** Hybrid water colour is preserved and path-traced specular
  evidence enhances it; glass/water transmission, caustics and thickness are Stage-C.
- **No temporal path accumulation/NRC retraining.** Existing RR/NRC still operate on their old
  inputs and run before this preview; the preview replaces the composited colour on covered
  pixels so their effect on the new path signals is indirect only.
- **Not a final tone mapper/HDR calibration.** The gain/tint/ambient/highlight blend is explicitly
  an intermediate guided preview, not a measured ACES/Remnant tone curve. It must be judged by
  the lead's next capture against the hybrid row (`luma`, saturation, HF/detail, black-pit check).

Mechanical showroom **COMPLETE** remains gated only by the exact diag tag + 1440p rendered fps +
capture/config checks; it certifies the capture gates, not Stage-C completeness or Remix parity.
Manifest maturity is now visibly **`stage-b-guided-preview`**.

## 4. Expected next capture / acceptance criteria

Lead should rebuild/deploy and run the ultimate suite again at 2560×1440:

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace

python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-ultimate.json `
  --run-id showroom-1440p-ultimate-stage-b `
  --instance-id DX12-26.4-factory --pid-scoped

python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-ultimate-stage-b
```

Inspect `contact-stage.png`, `diag/allon.log`, `report.md`, `run.json`:

1. `[rt-path-trace] dispatch ok:` present; all-on median rendered fps >= 60; no fatal diag.
2. `stage-on` vs `stage-pt-off`: textures, red/blue walls, glowstone, pond and quartz remain
   visible; no near-black silhouettes or black water pit. Expect luma roughly at or above hybrid
   (`pt-off` was 0.492), saturation/detail materially above Stage-A's 0.072 saturation, and
   non-trivial positive path-trace delta (path-traced GI/reflection modulation).
3. Check `rr-off`, `nrc-off` and `pt-off` rows remain sane; A/A repeat stays within its floor.
4. If the new `on` image is over-bright/washed out, reduce `EXPOSURE` (0.95), the `0.66` base gain,
   or `specTone` 0.32 in `Dx12PathTracePass.COMPOSITE_PS`; if shadows are too flat, lower the
   ambient `0.035 + 0.08*indirectLum` term. These are display-space preview knobs, not physically
   calibrated constants. Do not hide a failed black/grey result by raising `MaxFps` or ignoring the
   diag.

No capture/contact sheet was generated by this worktree (no client/GPU lease). The only evidence
from this round is the successful standard-`javac` 25.0.1 compile of the changed Java files and
the unchanged Rust/ABI contract from Stage-A; the visual acceptance is the lead's next capture.
