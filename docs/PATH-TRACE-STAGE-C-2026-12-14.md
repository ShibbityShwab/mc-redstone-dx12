# Path tracing Stage-C — materials slice (honest partial)

Status: **Stage-C materials slice, opt-in `rt_path_trace=1`, default off.** Branch
`swarm/res-pathtrace`, based on main `dc26eab`. Lead's Stage-B capture already established:
stage-on luma **0.540** vs pt-off **0.489**, **105.7 fps** on vs **113.4 fps** hybrid at
2560×1440 (internal 1715×964), no black silhouettes, six stage rows complete, mechanical gates
pass. No client capture or full 27-row run was produced by this round; no visual-superiority
claim.

## 1. What this commit adds

The path-tracing shader previously used a neutral proxy albedo (`0.80 / 0.80 / 0.80`, roughness
0.70, f0 0.04) for every opaque hit. That meant no real coloured GI/bounce from the stage's red
and blue wool, quartz, ice or stone-brick materials. Stage-C adds **true per-hit LabPBR
block-albedo lookup for both primary and secondary hits**, using the existing material store
snapshot already maintained for the G-buffer:

| Layer | Change |
|---|---|
| Shader (`rt_path_trace.hlsl`) | New `t5 StructuredBuffer<uint> MaterialData`; `LookupLabPbrAlbedo(P)` maps the world block position through the section hash / 16³ grid / table hash to the existing `(blockId, r, g, b)` table row and returns its linear float RGB bits. `LoadMaterial(P, instancePlusOne)` now uses that block albedo when the lookup succeeds and falls back to proxy/default material otherwise. Hash rules mirror `rt_gbuffer.hlsl` (same section-node split, 8-probe linear probing, GRID_CELLS=4096). |
| Pipeline (`rtpso.rs`) | `PATH_TRACE_DESCRIPTORS` 9→10; SRV range `t0..t5`; new `material_data` packed UPLOAD buffer plus `upload_material_snapshot(device, MaterialView)`. The 12-word header records table/grid/hash counts and offsets; raw table, table-hash, flags, grids and section-hash words follow. The buffer is rebuilt only when the material revision changes and only after `device.wait_idle`, so a previous frame's `DispatchRays` cannot read a replaced buffer. Empty/unusable material stores reset to a zero header (shader default). |
| Dispatch (`path_trace.rs`) | Binds the packed material buffer at `t5`, shifts the four UAV descriptors to slots 6..9, and queries the UAV root table at slot 6. |
| Native bridge (`native/src/state.rs`) | `dx12RtDispatchPathTrace` passes `rt.material_view()` into `upload_material_snapshot` before each dispatch; failure logs a warning and keeps the default-albedo fallback. No new JNI/ABI surface and no Java change. |
| Tests | Shader contract asserts the `t5` binding; descriptor ring test pins `PATH_TRACE_DESCRIPTORS == 10`; `the_prototype_is_opt_in_and_explicit` now reflects Stage-A's wired opt-in pipeline and the new snapshot upload. |

**Effect:** path-traced diffuse/specular energy now carries real block-level colours for both
the primary hit and secondary bounce vertices. On the showroom stage, bounce light from red/blue
wool and quartz should colour nearby surfaces as GI tint and specular highlights; the
hybrid-guided preview still preserves the raster texture/entity/water carrier.

## 2. What is explicitly still not done

This is **not** the complete Stage-C and not full path-traced Remix parity:

- **No AMD RR consumption of the four new signals.** The preview still reads raw
  direct/indirect diffuse and specular for guided modulation. Existing RR/NRC continue to filter
  their old G-buffer inputs.
- **Materials are block-average albedo only, not full per-hit textures.** The LabPBR table has
  no per-pixel normal/roughness/metal/emissive maps in this path; the lookup supplies average
  block RGB only. Roughness remains default 0.70 and f0 0.04; texture/normal-map sampling and
  metal/emissive parameters are still future work.
- **Entities/particles/held items remain outside the TLAS.** They stay visible only through the
  hybrid carrier; no ray-traced secondary hits, shadows or reflections from them.
- **Water/glass:** primary water is still a Fresnel reflector in the ray path; no refraction,
  transmission, absorption/tint or glass material transport yet.
- **No per-signal temporal accumulation, NRC retraining or final linear-HDR ACES-style tone map.**
  The preview remains a calibrated display-space guided composite with a simple shoulder.
- **No full 27-row ultimate run.** Only the lead's 6-row Stage-B capture exists; the full
  courtyard/waterline/stage matrix must be captured after this change.

Manifest maturity is now **`stage-c-materials-slice`**, not completed Stage-C. Mechanical
`COMPLETE` remains only the diag + 1440p>=60 + capture/config gate.

## 3. Verification here (no client/GPU lease)

- `cargo check -p redstone-native --all-targets --offline` → clean (after fmt).
- `cargo test -p redstone-rt --lib path_trace --offline` → **9 passed, 0 failed**.
- `cargo test -p redstone-rt --test path_trace_gpu --offline` → **1 passed, 1 ignored**
  (analytic CPU model; GPU probe remains lease-gated).
- DXC build of `rt_path_trace.hlsl` succeeded through the shader build script (the new HLSL
  binding and lookup compile).
- Manifest/rubric JSON parse; `scripts/showroom.py plan --manifest ... --launches allon --poses
  stage` remains accepted.
- No client capture or GPU lease was used; the material-lookup correctness on the GPU (validation
  clean, no out-of-bounds descriptor access) must be confirmed by the lead's next run.

## 4. Lead commands

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace

# Existing 6-row stage smoke for quick A/B (uses current built DLL/jar)
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-ultimate.json `
  --run-id showroom-1440p-ultimate-stage-c `
  --instance-id DX12-26.4-factory --pid-scoped

python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-ultimate-stage-c
```

Check:

1. `[rt-path-trace] dispatch ok:` still present; no `[dx12-native] ... material lookup upload
   failed` warnings; no validation errors/device-removal.
2. Stage-on luma should remain around or above hybrid (`pt-off` 0.489, Stage-B on 0.540); colours
   on quartz/stone near the coloured walls should show path-traced GI tint/bounce; no black
   silhouettes.
3. `pt-off` vs `on` full-frame delta should stay above the A/A floor; the new blocks should not
   darken untouched surfaces.

For the full 27-row ultimate matrix once Stage-C is genuinely complete, run all poses (no
`--poses stage`):

```powershell
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-ultimate.json `
  --run-id showroom-1440p-ultimate-full `
  --instance-id DX12-26.4-factory --pid-scoped
python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-ultimate-full
```

Do not label the full suite "Stage-C complete" or use a Remix visual-superiority claim until RR
consumption, materials/entities/water and full matrix capture are actually present.

## 5. Follow-up slice: preview temporal history (still not RR)

After the materials slice was captured (lead evidence: `[rt-materials] table uploaded entries=738`,
stage-on 104.7 fps, luma .540 vs pt-off .486, zero validation/capture errors; coloured bounce
visible but subtle), `Dx12PathTracePass` gained a bounded preview-history path:

- a same-format history texture (`rt-path-trace history`) and `COMPOSITE_HISTORY_PS` variant;
- history is used only when size, target format, exact camera basis/position, and
  `frameIndex == previous + 1` are continuous; camera cuts, resize, missed frames or a failed
  history copy fall back to the non-history composite and re-seed;
- the history shader clamps the previous output to `current ± 0.06` per channel before mixing
  65 % history / 35 % current, limiting ghosting from animated clouds/water/entities;
- after the composite draw the helper copies the colour target into the history texture through
  `dx12CopyTextureToTexture`. If that copy ever fails, it logs once and continues without history;
- first active-history use logs `[rt-path-trace] Stage-C preview history active: ...`.

This is **display-space preview stabilization only**: it does not accumulate the four raw path
signals in linear HDR, does not provide per-pixel motion vectors or disocclusion masks, and does
not replace AMD RR. It should improve still-shot stability of the guided preview and is expected to
be visually subtle at the showroom’s fixed camera. No client capture has yet verified it; the
lead should check validation/DRED and A/A repeat after rebuild.

## 6. Follow-up slice: real four-signal AMD RR consumption (native, opt-in)

This slice finally routes the four raw path-trace signals through a **dedicated four-signal AMD FSR
Ray Regeneration context**, separate from (and coexisting with) the shipped single-signal RR
context:

- `renderer/crates/ffx/src/api.rs` adds `DispatchDescDenoiserDirectSpecular`,
  `DispatchDescDenoiserIndirectDiffuse` and `DispatchDescDenoiserIndirectSpecular` (same layout as
  the direct-diffuse descriptor with AMD's header types).
- `redstone_ffx::rayregen::RayRegenRuntime::dispatch_path_trace` creates/validates a context with
  `DIRECT_DIFFUSE | DIRECT_SPECULAR | INDIRECT_DIFFUSE | INDIRECT_SPECULAR`, packages the shared
  G-buffer guides (`linearDepth`, `motionVectors`, `normals` [normal+roughness+material],
  `sqrt`-encoded `diffuseAlbedo`/`specularAlbedo`), and chains the four signal descriptors into
  one `ffxDispatchDescDenoiser` dispatch. Indirect alpha currently carries the path shader's
  coverage (1.0) rather than a true mean hit distance — a known simplification.
- Rust native `rt_dispatch_path_trace` lazily creates native-owned RGBA16F RR outputs at the render
  size and, only when `rt_path_trace=1` and the shipped RR route has supplied a valid camera/jitter
  and the G-buffer guides match the size, dispatches the four-signal RR context after the raw
  path-trace dispatch. The denoised outputs are copied back over the caller's four signal targets
  so the existing Java composite consumes **RR-denoised** signals with **no new ABI surface**.
  Raw signals stay intact if guides/context/output creation fails.
- Success evidence: `[rt-denoise] path-trace 4-signal dispatch ok: <W>x<H>
  signals=direct_diffuse|direct_specular|indirect_diffuse|indirect_specular ...`. The ultimate
  manifest now has a second required diag (`path_trace_rr`) on the all-on launch.
- After every FFX call the native bridge calls `CommandContext::rebind_own_draw_state()` because
  FFX leaves its own root signature and descriptor heap bound.
- `rt_denoise_dispatch_common` records the last RR camera/jitter for the path-trace RR context;
  this is why `rr-off`/`rt_denoise=0` rows still keep the raw path-trace preview (no camera block,
  so the four-signal RR dispatch is intentionally skipped).

**Remaining gaps after this slice:** per-hit normals/roughness/metal/emissive maps are still not
sampled (albedo only); entities/particles/held items are not in the TLAS; water/glass transport
is still approximate; indirect RR alpha uses constant hit distance; preview history is still
display-space and post-RR; no final linear-HDR tone map/NRC retraining; and no full 27-row client
capture or GPU validation of the new RR route has been run yet. The RR dispatch is untested on GPU
here and must be verified by the lead with validation/DRED before claiming it works.

## 7. Follow-up slice: LabPBR sidecar-flag material detail heuristic (honest partial)

After the lead verified four-signal RR in client (`[rt-denoise] path-trace 4-signal dispatch ok`
at 1715×964, FSR RR 1.2.1, 0.06–0.12 ms, dispatches incrementing; stage-on 95.18 fps, luma .529 vs
pt-off .491; 0 validation errors), the material lookup now also returns the per-row LabPBR sidecar
flags already present in `MaterialStore`:

- `LookupLabPbrAlbedo(P, out albedo, out flags)` reads `MaterialFlags[row]` from the packed
  `MaterialData` buffer at `flagsOffset = MaterialData[8]`; `LoadMaterial` consumes them.
- Rows with `FLAG_SPECULAR` (bit 1) or `FLAG_GLASS` (bit 2/4-value) now get a bounded heuristic:
  roughness lowers to at most **0.38** (specular sidecar) or **0.14** (glass), and dielectric F0
  raises to at least **0.055** or **0.07** respectively. Rows with no sidecar keep default
  roughness 0.70 / F0 0.04; proxy fallback and block average albedo are unchanged.
- `PathTracePipeline::upload_material_snapshot` now emits
  `[rt-materials] path-trace lookup uploaded rows=... flagRows=... glassRows=... (block albedo +
  sidecar-flag roughness/F0; no texture maps)` when the material revision changes.

**This is a heuristic, not true per-hit maps.** The material store contains only block-average
RGB and three sidecar presence bits (`FLAG_NORMAL`, `FLAG_SPECULAR`, `FLAG_GLASS`); it has no
roughness scalar, metalness scalar, emissive value, or normal/roughness/metal/emissive texture
maps. Those require extending the Java/material capture + snapshot + GPU layout, which is not in
this slice. Normal maps (`FLAG_NORMAL`) are read but currently do not perturb normals; no
emissive or metal path exists yet. Manifest maturity is `stage-c4-material-flags-preview`.

## 8. Follow-up slice: captured per-block roughness / metalness / emissive values (still not maps)

After the lead verified the flags slice (`[rt-materials] path-trace lookup uploaded rows=738
tableHashSlots=2048 ... flagRows=738 glassRows=35`, four-signal RR dispatch ok, stage-on 92.71 fps,
no validation errors), Java now reads the real LabPBR `_s` sidecars that `BlockMaterialLibrary`
already discovers:

- `BlockMaterialLibrary.Material` gains `roughness`, `metalness`, `emissive`.
  `averageSpecular(Resource)` decodes the first frame of each block's `_s` sidecar:
  R → perceptual smoothness → `roughness = 1 - mean(R/255)` clamped to [0.04, 0.97];
  G → metalness/F0 mask → `metalness = mean(G/255)`;
  B → emissive mask → `emissive = mean(B/255)`. Missing/failed sidecars keep roughness 0.70,
  metalness 0, emissive 0 (no invented emission).
- The existing `flags` int upload carries these values in high bits without changing the ABI:
  bits 8..15 roughness, 16..19 metalness, 20..27 emissive. Low bits retain sidecar flags,
  glass and foliage meaning for all existing consumers. `pushToNative` logs captured counts:
  `[rt-materials] table: java=... native=... pbrSmooth=... pbrMetal=... pbrEmissive=...`.
- `rt_path_trace.hlsl::LoadMaterial` decodes those high bits per hit for both primary and
  secondary hits: roughness replaces the default when captured (value 0 = not captured);
  metalness blends F0 toward the block albedo and removes the metal fraction from diffuse albedo;
  emissive adds `albedo * (code/255) * 4.0` to direct diffuse on a primary hit and to the
  throughput-weighted radiance on bounce hits.

This is a **real captured material-value slice, not per-pixel maps**. There is still no atlas/UV
sampling for per-hit normal, roughness, metalness or emissive textures: the Java capture averages
each block texture's sidecar, so the ray scene gets one scalar triple per block. `FLAG_NORMAL`
still does not perturb normals. True map sampling would require carrying per-hit UVs (or an
atlas/material-id path) and texture arrays through the TLAS and shader; that, entities/particles
in the TLAS, water transport, linear-HDR accumulation/NRC retraining and the full 27-row matrix
remain future work. Manifest maturity is `stage-c5-pbr-values-preview`.

## 9. Deterministic LabPBR `_s` decode fixture/test (no visual change; addresses missing-pack caveat)

Lead’s Stage-C5 client capture showed the installed showroom pack/world has **no LabPBR `_s`
sidecars**: `textures=1322 labpbr_n=0 labpbr_s=0`, `pbrSmooth=738 pbrMetal=0 pbrEmissive=0`.
Therefore the nonzero R/G/B decode was not exercised in that client session. This follow-up adds a
hermetic contract test and fixture:

- New pure helper
  [`LabPbrSidecar.java`](../java-mod/src/main/java/com/xgdt/dx12/dx12/LabPbrSidecar.java) owns the
  decode and flag-pack contract (no Minecraft/AWT types). `BlockMaterialLibrary` now calls it for
  both the `_s` averaging and `packFlags`, so the test exercises production code.
- Deterministic fixture
  [`labpbr_s_known.png`](../java-mod/src/test/resources/com/xgdt/dx12/dx12/fixtures/labpbr_s_known.png):
  2×2 RGBA with R=204 on all four texels, G=255/255/255/0, B=128 everywhere, A=255. Expected:
  roughness = 1 − 0.8 = **0.20**, metalness = **0.75**, emissive = **128/255 ≈ 0.50196**.
- `LabPbrSidecarTest` (JUnit 5, 7 tests) covers: synthetic ARGB values, the committed PNG fixture
  through `ImageIO`, pack/unpack quantization and low-bit preservation, clamping/NaN bounds,
  zero-code default fallback, invalid/transparent inputs, alpha weighting and animated vertical
  strip first-frame selection. Local run: **7 tests found / 7 successful / 0 failed**.
- This proves the decode and bounds on known values; it does not create sidecars in the installed
  pack. A client visual PBR check still needs a test resource pack containing `_s` maps; no visual
  change is expected or claimed for the current no-sidecar showroom.

## 10. Follow-up slice: primary water/glass dielectric reflection + refraction/transmission + absorption

After the LabPBR fixture was integrated and passed the full strict offline Gradle build, the path
tracer now gives the translucent layer (water/glass in the existing water TLAS) real transport
instead of only a Fresnel/diffuse carrier:

- `rt_path_trace.hlsl` adds `DielectricF0`, `RefractDirection` (Snell, total internal reflection
  returns false) and bounded `AbsorbThrough` (Beer-Lambert `exp(-sigma * clamp(d, 0, max))`).
  Constants: water IOR **1.33**, glass IOR **1.50**; water absorption `(0.55, 0.22, 0.12)`,
  max thickness 6.0; glass absorption `(0.04, 0.035, 0.03)`, max thickness 1.0.
- On a primary water/glass hit, the shader now:
  1. identifies glass vs water from the existing LabPBR glass flag (`blockFlags & 4`);
  2. computes dielectric F0 and Fresnel reflectance, traces an **outward reflection ray** into the
     opaque `Scene`/sky, and adds its shaded radiance × F to `OutDirectSpecular`;
  3. computes the refracted direction (`eta = 1/ior` entering the denser medium), traces the ray
     from just inside the surface to the first opaque hit or sky, shades the opaque hit with the
     material/emission path, applies bounded Beer-Lambert absorption over the inside distance, and
     adds `(1 − F) × radiance` to `OutDirectDiffuse`;
  4. writes zero indirect signals for that primary translucent pixel and returns.
  Water uses a horizontal surface normal; glass uses the block face normal. TIR skips the
  refracted contribution.
- The opaque-material indirect loop still only sees opaque hits (the shared `Scene` excludes
  layer-2 water/glass), so translucent secondary transport is not yet in the path.
- CPU mirror in `path_trace.rs`: `dielectric_f0`, `refract_direction`, `absorb_through` with the
  same constants. Added deterministic tests for Fresnel F0 values, normal/oblique Snell angles,
  water→air TIR above vs refraction below the critical angle, per-channel Beer-Lambert ordering,
  zero/negative distance, and max-thickness clamping. `cargo test -p redstone-rt --lib path_trace`
  is **11 passed, 0 failed**; HLSL compiled through the shader build; clippy `-D warnings` clean.

**Honest limits:** this is single-interface primary transport. The refracted ray does not trace
the real water/glass exit interface (volume depth is estimated by the opaque hit distance clamped
to the medium maximum), there are no caustics, no secondary water/glass hits, no full glass-pane
thickness/exit separation, and the hybrid carrier still supplies the visible primary water/glass
texture/colour which the path signals modulate through the guided/denoised composite. No client
capture has verified the new transport; expected effect is refracted view through the pond/glass
plus attenuation tint and Fresnel reflection. Manifest maturity is
`stage-c6-water-glass-transport-preview`.

## 11. Follow-up slice: water/glass exit-interface refraction (two-interface slab)

After the lead captured Stage-C6 (glass refraction patterns visible, RR/history active, stage-on
63.37 fps noisy low row vs on-b 89.22; luma .542 vs pt-off .488; GPU probe hits=2324,
opaqueDirectDiffuse=48, translucent=1824, directSpecular=1660, indirect=82, validation clean;
DXIL 36952 B), the refracted ray now handles the medium's exit interface:

- After the entry refraction (`eta = 1/ior`), the shader traces `WaterScene` from just inside the
  entry along the inside direction to find the exit face.
- If an exit hit exists, it computes the geometric normal facing against the inside ray and:
  - refracts out with `eta = ior` and offsets the next origin to the outward side (`-Ne * bias`);
    for a parallel slab this restores the incident direction;
  - if the exit faces total internal reflection, it reflects once back inside (`+Ne * bias` with
    `reflect(T, Ne)`) — a single-bounce TIR fallback, not multi-bounce/caustic transport.
- The opaque/Sky trace then starts from the exit origin along the exited direction, shades the
  opaque hit, and applies bounded Beer-Lambert absorption over the inside distance to the exit
  (`min(exitDistance, medium max)`). With no exit hit, it falls back to the prior single-interface
  ray from the entry point with max-thickness absorption.
- CPU contract adds `parallel_slab_exit_restores_the_incident_direction_and_tir_is_reported`
  and shader assertions for the exit tokens. `cargo test -p redstone-rt --lib path_trace` is
  **12 passed, 0 failed**; DXC compiled the HLSL; clippy is clean.

**Remaining transport limits:** still no caustics, no secondary translucent scattering after an
exit reflection (single TIR bounce only), no spectral dispersion, no per-pixel thickness map (the
exit distance comes from the actual WaterScene exit hit when present, otherwise the clamped
fallback), and no client capture of this exit-interface change yet. Manifest maturity is
`stage-c7-exit-interface-preview`.

## 12. Follow-up slice: scoped dynamic entity/particle AABB proxies (primary ray only, not TLAS meshes)

After the fence/RR-output lifetime fixes restored captures and C8 was kept reverted/unverified (this
slice is based on the C7 exit-interface tree, not C8's two-bounce TIR loop), the path tracer gained
a **scoped entity-geometry proxy upload behind `rt_path_trace=1` only**:

- Java [`PathTraceEntityCapture`](../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceEntityCapture.java)
  runs on the render thread only inside the driver's `if (pathTraceOn)` block, every second frame:
  - enumerates nearby visible world entities through `ClientLevel.getEntities(null, camera±(48,
    32, 48), !invisible && !spectator)`, skipping the camera entity and boxes containing the
    camera; up to 24 entities (including dropped `ItemEntity`);
  - enumerates live client particles through the ParticleEngine's existing particle-group queues
    (reflection; bounded snapshot), up to the remaining slots of a **32-box total**;
  - uploads flat 16-float records via new ABI-v2 export `dx12RtPathTraceSetEntityBoxes(boxes,
    count)`: `(min,kind),(max,0),(rgb,emission),reserved`.
- Native `PathTracePipeline` owns per-ring-set `t6 EntityBoxes` buffers (header count + 32×16
  floats), the native export stores the latest list on the session, and `dx12RtDispatchPathTrace`
  uploads it into the current set before dispatch. Rust `PATH_TRACE_DESCRIPTORS` is now **11**
  (`t0..t6`, `u0..u3`), manifest/policy counts are updated and `renderer/docs/ABI.md` +
  `java-signatures.txt` regenerated (`java=200`, additions=3).
- `rt_path_trace.hlsl::IntersectEntityBoxes` performs analytic AABB slab tests for the primary ray
  over at most 32 boxes. The nearest proxy competes with opaque/water hits; a proxy hit is shaded
  with its uploaded flat RGB/emission, neutral roughness 0.62/F0 0.04, direct light and the existing
  opaque continuation loop. CPU mirror `ray_aabb_intersect` + deterministic front-hit/miss/behind-
  camera/zero-direction tests were added (`cargo test -p redstone-rt --lib path_trace` → **13
  passed** before this doc edit; shader compiled and clippy clean).
- Diagnostics: Java logs `[rt-path-trace] entity proxies: entities=X particles=Y boxes=Z (scoped
  AABB primary proxies; no mesh/TLAS, no held items)` periodically; capture failures log once and
  continue hybrid-carrier only.

**What is covered / what is NOT covered:**

- Covered: primary-ray visibility/occlusion and direct lighting/emission from nearby world
  entities, dropped item entities and live particles as axis-aligned proxy boxes.
- **Not actual TLAS geometry:** proxies are analytic AABB intersections, are **not** in any BLAS/
  TLAS, and are not traced by secondary GI/reflection/refraction rays. They do not cast
  ray-traced shadows/GI into other passes.
- **No skinned/model-accurate geometry or per-entity textures/UVs**: shapes are bounding boxes;
  real raster appearance still comes from the hybrid carrier, so the path-traced modulation is
  proxy-based and may not align with exact entity silhouettes.
- **First-person held items/hand are not captured** in this slice and remain hybrid-carrier only.
- Particle enumeration relies on Minecraft's current private particle-group queue names via
  reflection; if that fails, entities still upload and a single warning is logged.
- C8 remains reverted/unverified and is not included here. Existing exit-interface transport,
  four-signal RR, materials values, history and default-off behavior are unchanged.
- No client/GPU capture of this proxy slice yet; manifest maturity is
  `stage-c9-entity-proxy-preview`.

## 13. Deterministic offscreen t6 proxy-hit test (addresses zero-entity showroom caveat)

Lead’s client Stage-C9 capture showed the showroom pose has **zero entities and zero particles**
throughout (`entity proxies: entities=0 particles=0 boxes=0`), so the t6 proxy path was not
visually exercised there. This follow-up extends the existing ignored GPU probe
`renderer/crates/rt/tests/path_trace_gpu.rs` and adds a non-ignored CPU pin:

- After the baseline 64×64 synthetic scene assertions, the ignored GPU probe now uploads one
  proxy box `[6..7, 5..6, 8..9]` via `PathTracePipeline::upload_entity_boxes(set2, boxes)` with
  `rgb=(0.10,0.20,1.00), emission=4.0`, dispatches the path tracer a second time, reads back all
  four RGBA16F targets, and asserts the output is finite/non-negative for every pixel. It counts
  pixels where `OutDirectDiffuse` is covered and blue-dominant (`B > 2.0 && B > 2R`) — the
  emissive proxy signature — and asserts exactly **370** pixels.
- The CPU pin `analytic_cpu_model_pins_entity_proxy_hits` uses the same camera and GPU-test
  `ray_aabb_intersect` mirror to count rays where the box is nearer than the static opaque box
  and water quad: **370**, with the synthetic camera/up vector used by the probe. It runs in the
  normal `cargo test` lane; the GPU half runs under the factory GPU lease.
- Expected GPU output line: `path_trace: entityProxyPixels=370 (expected 370)` followed by the
  existing validation/DRED checks. If this probe does not run, proxy alignment remains
  unvalidated on GPU; a zero-entity showroom is not proxy evidence.
- No production shader behavior changed in this test-only follow-up; C8 remains reverted and not
  included. Maturity is `stage-c9-entity-proxy-tested`.

## 14. Follow-up slice: linear-light guided composite + ACES-fit final tone-map

After the lead's GPU proxy probe passed with `entityProxyPixels=370 (expected 370)`, baseline
counts unchanged (hits=2324, opaqueDD=48, translucent=1824), validation clean and DRED no fault,
the preview composite's final display-space mapping was replaced with a linear-light path:

- New pure helper [`PathTraceToneMap`](../java-mod/src/main/java/com/xgdt/dx12/dx12/PathTraceToneMap.java)
  pins the transfer contract: exact sRGB decode/encode, Narkowicz ACES fitted curve
  (`x*(2.51x+0.03)/(x*(2.43x+0.59)+0.14)`), and constants `EXPOSURE=0.65`,
  `AMBIENT_BASE=0.018`, `AMBIENT_INDIRECT=0.045`, `SPECULAR_SCALE=0.20`.
- `Dx12PathTracePass.COMPOSITE_PS` now:
  1. sRGB-decodes the hybrid carrier to linear light;
  2. applies the existing diffuse gain, bounded coloured-GI tint, linear sky fill
     (`(0.55,0.68,0.90) * (0.018 + 0.045*indirectLum)`) and specular highlight evidence
     (`specTone * 0.20`) in linear space;
  3. exposes once (`* 0.65`), applies `AcesFitted`, then exact `LinearToSrgb` for the RGBA8
     display target. The old display-space soft shoulder was removed.
  Uncovered sky pixels continue to use the hybrid scene colour directly.
- `PathTraceToneMapTest` (JUnit 5, **3 tests**) covers sRGB round-trip/endpoints, ACES
  monotonicity/bounds/reference value, and single-exposure finite/bounded output. Local run:
  **3 found / 3 successful / 0 failed**.

**Important honesty limits:**

- This is a **final linear-light tone-map slice**, not completed linear-HDR temporal
  accumulation or NRC retraining. Four-signal AMD RR remains the existing per-signal temporal
  denoiser. The preview history is still the prior **post-tonemap display-space** bounded stabilizer
  (±0.06 display clamp, 0.65 mix) and was not replaced by a second linear-HDR accumulation target;
  that would require an additional RGBA16F accumulation target/second composite pass and is still
  open.
- No NRC retraining was added.
- Exposure/ambient/specular constants are calibrated theoretically to preserve Stage-C midtone
  luma (~.54) but have **not been captured on the client**. `PT_EXPOSURE` / the ambient/specular
  constants in both `PathTraceToneMap.java` and `Dx12PathTracePass.COMPOSITE_PS` are the tune points
  if the lead capture is too dark/bright or flat.
- HLSL is embedded in Java and compiled at runtime through the shader-pack renderer; only the Java
  helper/tests were compiled locally here, not the client HLSL path. No client/GPU capture of this
  tone-map change yet.
- C8 remains reverted/unverified and is not included. Manifest maturity is
  `stage-c10-linear-light-aces-preview`.

## 15. Follow-up slice: two-pass linear-HDR accumulation target + final tone-map pass

After lead captured Stage-C10 on main (Java tone-map tests pass, embedded HLSL compiled, RR/history
active, stage-on 86.91 fps / on-b 86.75, luma .524 vs pt-off .488, contact bright, no validation
errors; full 27-row capture started), the display-space preview history was replaced by a
linear-HDR accumulation target:

- `Dx12PathTracePass` now owns an RGBA16F `rt-path-trace linear hdr` render target
  (`TEXTURE_BINDING | RENDER_ATTACHMENT`) and allocates the history texture as **RGBA16F**
  (`rt-path-trace linear history`) rather than same-format RGBA8 display colour.
- `COMPOSITE_PS` now returns linear HDR guided radiance: sRGB-decoded carrier modulated by the
  existing path-trace gain/tint/linear ambient/specular evidence, with **no tone map inside** this
  pass. RGBA16F alpha is 1.0 for covered/uncovered pixels.
- `COMPOSITE_HISTORY_PS` (camera/size/continuity gated as before) now clamps and mixes the previous
  history in **linear HDR** with a relative clamp window (`lo = current*0.75 - 0.02`,
  `hi = current*1.25 + 0.02`) and 0.65 history / 0.35 current. This is a linear-light temporal
  accumulation stabilizer over the RR-denoised signals, not the previous display-space ±0.06 clamp.
  It is copied back from the linear render target via `dx12CopyTextureToTexture` (RGBA16F→RGBA16F).
- A second full-screen pass, `TONEMAP_PS`, reads the linear target and performs the C10 final
  exposure (`× 0.65`) + Narkowicz ACES fit + exact sRGB encode into the caller's display colour
  target. `tonemapPipeline(format)` is cached/destroyed alongside the other helper pipelines.
- First-active history log now reads
  `[rt-path-trace] Stage-C linear-HDR preview history active: WxH (camera-continuous, relative HDR
  clamp, 0.65 history mix)`.
- `PathTraceToneMap`/its 3 JUnit tests still pin the final transfer constants; the helper and
  `Dx12PathTracePass` compile with standard javac, tests **3/3 pass**.

**Honest remaining limits:**

- **NRC retraining is NOT implemented.** Existing NRC remains on its old inputs; no new cache
  training/feedback for path-trace signals was added.
- Per-signal temporal filtering remains AMD’s four-signal RR context. This new history accumulates
  the **post-RR linear-light guided composite**, not four separate linear-HDR signal buffers with
  independent reprojection; there is no per-pixel motion vector disocclusion for the helper history
  (camera cuts/size/format/frame gaps reset; relative HDR clamp limits animation ghosting).
- This is an HDR-capable linear accumulation/tonemap path, but the carrier is still an sRGB
  8-bit hybrid scene copy decoded to linear (not a full scene-linear HDR G-buffer).
- HLSL is embedded in Java; only javac/JUnit were run locally. The two new pipeline passes and
  `RENDER_ATTACHMENT | TEXTURE_BINDING` RGBA16F target must be validated in client; no client/GPU
  capture of this change yet. If pipeline creation fails, the helper logs and leaves the hybrid
  image; if the linear history copy fails it logs and continues without history.
- No populated-entity visual proxy check was added; only the passing deterministic GPU probe
  (`entityProxyPixels=370`) exists. Full 27-row ultimate capture is running externally on C10.
- C8 remains reverted/unverified and is not included. Maturity is
  `stage-c11-linear-hdr-history-preview`.

## 16. C11 linear-HDR history contract tests (honest final slice; NRC/per-signal HDR still open)

Lead validated C11 in client (`Stage-C linear-HDR preview history active: 1715x964
(camera-continuous, relative HDR clamp, 0.65 history mix)`, RR active, no pipeline/copy/shader
errors, stage-on 90.71 fps / on-b 86.38, luma .518 vs pt-off .488; full C10 27-row run mechanically
COMPLETE with all-on median 85.59 fps). This follow-up adds pure tests for the exact C11 history
formula:

- `PathTraceToneMap.accumulateHistoryLinear(current, history)` now pins the linear-HDR relative
  clamp and 0.65 mix: `lo = max(0, current*0.75 - 0.02)`, `hi = current*1.25 + 0.02`,
  `lerp(current, clamp(history, lo, hi), 0.65)`, with finite/negative/NaN guards. Constants
  `HISTORY_MIX/LO_FACTOR/HI_FACTOR/WINDOW_BIAS` match `COMPOSITE_HISTORY_PS`.
- `PathTraceToneMapTest` now has **4 tests** covering the C10 transfer and C11 history clamp/mix
  (including out-of-window, low-current, NaN, negative and zero cases). Local run: **4 found / 4
  successful / 0 failed**; helper + test compile with javac exit 0.
- Manifest/rubric maturity clarified to `stage-c11-linear-hdr-history-tested`.

**No NRC retraining or true per-signal linear-HDR accumulation was implemented.** RR remains the
per-signal temporal filter; C11 accumulates the post-RR guided composite in linear HDR, not four
separately reprojected RGBA16F signal histories. Populated entity/particle visual validation is also
still missing (only the passing deterministic GPU proxy probe exists). C8 stays reverted. These
larger items remain open for a follow-up; no Remix parity or visual-superiority claim is made.

## 17. Procedural physical-ish sky: sun disk/halo + Rayleigh-like gradient + bounded clouds

After populated-proxy validation (`stage-props`: entities=4–8, boxes=4–8; proxy-off control ran
86.8/83.2 fps; particle enumeration is unavailable on 26.4 due `NoSuchFieldException: particles` —
left honest), the flat two-colour `SkyRadiance` lerp was replaced with a deterministic,
direction-based procedural sky in `rt_path_trace.hlsl`:

- **Rayleigh-like zenith/horizon gradient:** `lerp(zenith, horizon, pow(1−up, 3))` using the
  existing `SkyZenith`/`SkyHorizon` rgb×strength constants; downward directions fade toward 0.25×
  horizon.
- **Sun disk + halo:** angular disk from the existing `SunColor.w = cos(sun-cone half-angle)` with
  a narrow smoothstep, plus a tight `cos^300` halo and broad `cos^12` halo, scaled by
  `SunDirection.w` (sun strength) and `SunColor.rgb`; only active when the sun direction is above
  the horizon (`saturate(sunDir.y*4)`).
- **Bounded procedural clouds:** deterministic value-noise fBm (4 octaves) projected from
  direction onto a virtual cloud plane, horizon-faded, blended with a cloud coverage smoothstep.
  Strength is the previously reserved `Counts.z`; **0 = clear**, 1 = full. Java path-trace
  constants now send `Counts.z = 0.55f` (default cloud coverage); the Rust `PathTraceConstants`
  default and GPU-probe `set_counts` leave `Counts.z = 0` (clear) so probe baseline assertions are
  unchanged unless explicitly enabled.
- Final sky RGB is hard-bounded to `[0, 32]` — well below the firefly clamp — for indirect/
  reflection/refraction energy safety.
- CPU mirror `sky_radiance` + `sky_hash`/`sky_value_noise`/`sky_fbm` in `path_trace.rs` matches the
  shader. New deterministic tests cover zenith/horizon gradient ordering, finite/bounded values,
  cloud determinism/optional effect/below-horizon fade, sun-disk and halo energy vs sun-off,
  near/far halo ordering, below-horizon sun suppression. `cargo test -p redstone-rt --lib
  path_trace` → **15 passed**; `path_trace_gpu` CPU lane → **2 passed, 1 ignored**; DXC compiled the
  HLSL and clippy `-D warnings` is clean.

**Limits / follow-up:** this is a stylised procedural sky, not a measured atmospheric model; cloud
coverage is static (no time/wind animation), earth-shadow/night sky uses the existing strength
constants, and the sky is still bounded/energy-clamped rather than full spectral radiance. The
GPU probe's exact hit/direct-diffuse/translucent counts and opaque indirect coverage should remain
unchanged (the probe leaves clouds off); its indirect-energy magnitudes will change because the
sky gradient/halo now contribute more physically-shaped environment radiance. Lead must re-run the
GPU probe and stage/props captures; no client result is claimed here. C8 remains on main per lead
and default path trace remains off. Manifest maturity `stage-c12-procedural-sky-preview`.
