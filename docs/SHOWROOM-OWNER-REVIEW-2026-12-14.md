# Redstone Renderer — showroom owner review (2026-12-14)

Status: **awaiting owner visual review**. This document is an evidence index and candid gap
statement, not a claim of visual superiority.

## 1. What can be reviewed now

| Evidence | Build | Result |
|---|---|---|
| Hybrid fallback showroom `showroom-1440p-hybrid2` | W7 hybrid | 27 rows / 5 launches, mechanical COMPLETE, 0 gaps; all-on ~107–116 fps |
| Full ultimate C11 showroom `ultimate-full-c11` | C11 (`a6521af`) | 27 rows / 4 launches, mechanical COMPLETE, 0 gaps; all-on median **87.60 fps ≥60 MET**; 2560×1440 with HDR10 rows |
| Stage-props populated pose `showroom-1440p-stage-props` | C8+C11+props (`940eada`) | 9 rows / 4 launches, mechanical COMPLETE; armor stands + dropped items visible; `on` 87.1 / A/A 86.2 fps |
| Proxy-on vs proxy-off | `stage-props-census` / `stage-props-proxies-off` | entities=4–8 boxes=4–8; proxy MAE .0121 vs same-run A/A .0054–.0068; control logs disabled, 86.8/83.2 fps |

Open the contact sheets first (they are large; zoom the stage and pond/glass):

- `bench/showroom/runs/ultimate-full-c11/contact.png` — latest full ultimate matrix.
- `bench/showroom/runs/ultimate-full-c11/report.md` — target, mechanism, pairs, A/A floor, rubric.
- `bench/showroom/runs/showroom-1440p-hybrid2/contact.png` — hybrid fallback.
- `bench/showroom/runs/showroom-1440p-stage-props/contact-stage-props.png` — populated props.
- `bench/showroom/runs/ultimate-stage-c11-linear-hdr/contact-stage.png` — latest stage close read.

The report's verdict stays `NONE (awaiting_user_review)` until the user review block is completed.

## 2. What is actually running in the ultimate row

- Opt-in `rt_path_trace=1` (default **0**). DXR 1.1 path trace over existing terrain + water TLASes:
  sun/block-light NEE, GGX diffuse/specular continuations, four RGBA16F signals.
- Four-signal **AMD Ray Regeneration 1.2.1** consumes direct/indirect diffuse + direct/indirect
  specular together; RR outputs are the temporally denoised per-signal results.
- Coarse per-hit materials: block-average LabPBR albedo, captured per-block roughness/metal/emissive
  from `_s` sidecars when present (fixture-tested only; installed showroom pack has none), sidecar
  flag heuristic for specular/glass roughness/F0.
- Primary water/glass dielectric reflection + Snell entry/exit refraction + Beer–Lambert absorption
  + bounded two-bounce TIR; no caustics or multi-bounce internal transport.
- Primary-ray analytic AABB proxies for nearby entities/dropped items (not a TLAS, not secondary
  rays, no held items; particle enumeration fails on 26.4 with `NoSuchFieldException: particles`).
- C11 guided composite in linear light with one RGBA16F post-RR history (relative HDR clamp, 0.65
  mix), then a separate ACES-fit/sRGB tone-map pass.
- FSR4 (Quality 67%), Frame Generation, HDR10 auto path; Agility 1.621 retail opt-in gives SM 6.9
  (DXR still 1.1; enhanced barriers/work graphs 1.0/ExecuteIndirect 1.1 available).
- Stage performance has run-to-run noise; the full C11 run reported 87.60 fps median all-on.

## 3. What is not running / not implemented

- **Not a full-scene path tracer replacing the hybrid image.** The visible carrier remains the hybrid
  raster scene (textures, sky/clouds, entities); path energy is combined conservatively over it. It
  is a Stage-C research preview, not Remix-class replacement rendering.
- **NRC retraining on path-traced indirect is not implemented.** Existing `rt_nrc=1` still trains on
  its own emitted grid samples through the fixed FFX provider contract; it is not trained on the new
  path signals. See `docs/PATH-TRACE-NRC-PERSIGNAL-READINESS-2026-12-14.md`.
- C11 history accumulates the post-RR guided composite, not four separately reprojected linear-HDR
  signal histories. A naive second per-signal accumulator after RR would double-filter.
- No per-pixel/UV texture sampling or normal perturbation; materials are per-block averages. The
  installed pack has no `_s` sidecars (`labpbr_s=0`), so metal/emissive had no visible effect in the
  capture; only the deterministic PNG fixture proves decode.
- No particle capture, no skinned/mesh-accurate entity geometry, no first-person held items.
- No physical sky model in the path tracer (two-colour gradient only at C11); cloud/atmosphere work
  is being pursued separately.
- No caustics, dispersion, spectral transport or full multi-bounce glass/water interior.
- DXR 1.2/OMM/SER not exposed on this RDNA4 host/driver; DXR 1.1 is the working tier.
- Agility 1.722-preview DXR features (clustered geometry/partitioned TLAS/indirect AS builds) are
  not installed; they need a preview AMD driver, Developer Mode and preview DXC.
- FFX trust `DX12_FFX_TRUST=enforce` is still not usable (hung before evidence; reverted).

## 4. Honest comparison ceiling vs RTX Remix for Minecraft

Sources and checks are in `bench/showroom/references.json` and `docs/SHOWROOM-AMD-REDSTONE.md`.

- RTX Remix for Minecraft is an NVIDIA RTX 30+ beta for Java **1.21.1** (not 26.4, not this AMD
  machine). It is a full path-traced renderer: NVIDIA describes every block, mob and item lit by the
  path tracer, with reflections, bounced light, emissives, a PBR material pack with LabPBR normal/
  specular plus `_sss` maps, and DLSS. Its own materials/world packs and showcase world define a
  much higher content and fidelity bar.
- It cannot be run head-to-head in this FrozenAB2 / RX 9070 XT capture path. No same-hardware fps,
  pixel or screenshot comparison is valid. Our 87.6 fps at 1440p is evidence for this renderer on
  this machine, not a benchmark against Remix.
- Redstone currently has a real four-signal RR-connected DXR path, measured 1440p all-on fps above
  the 60 target, glass exit refraction, populated AABB proxy evidence, and an honest showroom
  harness. It does **not** yet match Remix's full-scene path-traced coverage, materials, particle/
  entity geometry, NRC integration or content.

**Therefore: no "better than RTX Remix" claim is made or supported.** Any scoped claim must follow
the user review block in the report and a fair, explicitly scoped comparison.

## 5. Decision/priority options for the owner

1. Review the C11 contact sheet and fill the report's User review section (visual quality is the
   authority; automated metrics are inputs only).
2. Choose the next substantive investment:
   - NRC training/consumption bridge for path-traced indirect (large provider/order-of-work change);
   - full per-pixel LabPBR maps + normal perturbation and a showroom resource pack with real sidecars;
   - populated particle/entity path-traced geometry (true TLAS, not AABB proxy);
   - physical sky/atmosphere inside the path tracer.
3. Decide whether to approve the Agility 1.722-preview experiment (preview AMD driver + Developer
   Mode + preview DXC) as a time-boxed, isolated lane.
4. Decide whether known residuals (FFX trust enforce, C8-style transport hardening, particles on
   26.4) are acceptable as documented limitations for this private build.

