# RT guide depth + true surface class — correction and pre-registered client A/B (2026-12-14)

Branch `swarm/rt-depth` (rebased on `redstone-render` `77d725b`, which carries the reverts of both
the first RT-depth integration and RT-composite). Scope: Rust renderer only — `renderer/crates/rt`, `renderer/crates/shaders`,
`renderer/crates/native`, `renderer/docs`. **No C++ change, no Java change, no client run by this
owner.** The client A/B below is **pre-registered**; the only client evidence is the lead's gate
run in §0.

Implements the depth/guide part of `docs/PRIOR-ART-RT-2026-12-14.md` §5.2, §5.4, §9.1, §9.4:
the G-buffer can stop deciding "no surface" from a reversed-Z depth epsilon (a 166.7-block
distance cutoff) and the guide's previous linear depth can use the true view-space depth. **Both
changes are opt-in and default OFF after the client gate regression in §0.**

---

## 0. 2026-12-14 client evidence — the all-on static wall gate regressed; both switches opt-in, default OFF

The lead integrated the first version of this branch on `redstone-render` (`96814ea`) and ran the
parity gate (`scripts/parity-gate.ps1 -Cases allon`): it **failed twice**; the same main without
the commit (`b0475cc` build) **passed**. Evidence in
`factory/evidence/parity/`: `parity-20261214-163201-06ba`, `parity-20261214-163446-39d1`
(failing, Rust DLL sha256 `43c0357d…`, 3,044,352 B) and `parity-20261214-163633-8118` (passing,
Rust DLL sha256 `130ff3de…`, 3,009,536 B; manifest git head still reads `96814ea` because the
checkout was there, but the built DLL is the pre-change one). `core-static` passed in the failing
run (`57.43 dB / 0.000347`).

| allon-static, wall ROI (C++ oracle vs Rust) | wall PSNR | wall MAE | whole PSNR | sky/water PSNR |
|---|---:|---:|---:|---:|
| with `96814ea` (surface class + PrevW change) run 1 | **47.93 dB** | **0.002132** | 50.40 dB | 54.38 dB |
| with `96814ea` run 2 | **47.39 dB** | **0.002132** | 49.99 dB | 53.20 dB |
| without (pre-change DLL) | **50.07 dB** | **0.001532** | 52.40 dB | 56.69 dB |
| gate | >= 50.00 dB | <= 0.002000 | — | — |

### 0.1 Attribution: the previous-depth / motion-z change, not the class mask

The failing gate case is `parity-wall-09000`: "face the nearby wall", pose `[20.17, 68.62,
-381.82, 90.0]`. The gated wall ROI (x > 0.47·w, y < 0.70·h) is a **close-up wall of near
geometry** — the reference capture contains no sky and the depth range is a few blocks to tens of
blocks. For every such texel `depth > 3e-4`, so `rt_surface_class.hlsl` takes its near-band
early-out and writes class 1 **without a ray** — the class is identical to the old
`depth > 3e-4` surface branch. The class mask cannot change these pixels. Three further pieces of
evidence point at the other half of the commit:

1. **Error shape.** Recomputing from the captures: flat (low-gradient) wall pixels' mean absolute
   error against the C++ capture rose from `0.001643` (passing build) to `0.002136` / `0.002064`
   (failing build), and edge pixels from `0.002856` to `0.003746` / `0.003241`. The error is
   spread over the whole near wall (all vertical bands, both halves), not concentrated at the
   far/sky top band one would expect from a far-band class change. The signed mean is unchanged
   (`−0.00136` vs `−0.00121` luma): it is an added variance, not a brightness shift.
2. **Guide readback (`motion meanZ`, 1280×720):** the failing build's guide lines report
   `motion meanZ=0.000`; the passing build reports `motion meanZ=-8.957` / `-18.726` on the same
   pose class. The legacy guide's `motionVectors.z` is `0.05·Pz − distance` — a large negative
   z-delta at every pixel (e.g. −10.5 at 10 blocks in front). The new guide writes the true
   `PreviousLinearDepth − CurrentLinearDepth` = 0 for a static camera. That is the one guide
   input that differs for near wall pixels.
3. **Contract reasoning.** FSR Ray Regeneration treats a large `motionVectors.z` delta as a depth
   discontinuity and rejects temporal history. The legacy Rust guide therefore ran the wall's
   visibility effectively spatially-only (per frame), which is what the C++ oracle's image is
   close to: the oracle's `linearDepth` is `0.05·Pz` (usually outside its own
   `linearDepthBounds`), so its RR passes the wall through (raw 4-spp mask). The correct view-space
   z-delta makes the Rust RR temporally accumulate, which is contract-correct but moves the image
   away from the raw-mask reference the parity gate compares against. This is a **gate/oracle
   conflict**, not an arithmetic bug in the new guide.

Mechanism lines from the failing run (`dll-diag.log`): `[rt-surface-class] RTPSO ready … DXIL=7944B`,
`rt-surface-class: class ring allocated 1280x720 slots=3 R32F`, `[rt-surface-class] first dispatch ok:
1280x720 class=0/1/2 band=3.0e-4 slack=0.05 water=absent tlasSlot=0`, `gbuffer: first frame built …
class=REAL depth=REAL motion=REAL … class=REAL(primary-coverage) no-surface=sky+cloud+water`, and
guide readbacks `linZ min=0.00 mean=7.59 max=1837.54 sky=23.9% | motion meanPx=0.00 maxPx=0.00
meanZ=0.000`. (Note `max=1837`: the class mask does retain far-surface depth — it is firing — but
those pixels are not in the gated near-wall ROI.) The readbacks are taken ~30–37 frames after
enable during scene load, so their `sky%` varies between runs; only `motion meanZ` (0.000 vs
−8.96/−18.73) is comparable.

### 0.2 What changed in this branch: two independent switches, both default OFF

`GuideDepthPolicy` (`renderer/crates/rt/src/gbuffer.rs`) is read once per session from two env
vars (inherited by the offline client, see `scripts/offline-launch.ps1` CreateProcess with a zero
environment block):

| env variable | default | effect when = `1` (also `on`/`true`/`yes`) |
|---|---|---|
| `DX12_RT_SURFACE_CLASS` | **off** | dispatch `rt_surface_class.hlsl`, pass its `t10` class to the G-buffer; provenance `class=REAL(primary-coverage)` |
| `DX12_RT_PREV_DEPTH` | **off** | `PrevW` = previous W row `{3,7,11,15}` + `Flags2.yzw` = prev−cur camera position; provenance `prev-depth=view-wrow` |

With both off (the default) the guide is **exactly the shipped oracle-parity behaviour**:
no classifier pipeline is built or dispatched (no extra `DispatchRays`), `t10` is the dummy
and `Flags2.x = 0` so the G-buffer takes the `(depth >= 0) && (depth <= 3e-4)` branch and the
depth-based neighbour test; `PrevW` is the legacy translation column `prevViewProj[12..15]` and
`Flags2.yzw = 0`, so the shader's `dot(PrevW, float4(P − Flags2.yzw, 1))` reduces to the shipped
`dot(PrevW, (P,1))`. Provenance reads `class=OFF(depth-rule) prev-depth=legacy(prevW+12)`; the
first-frame evidence line carries `policy=[surface-class=off prev-depth=off]`.
No shader source changed for the depth gating itself. The later RT-composite opt-in gating
(`docs/RT-COMPOSITE-2026-12-14.md`) does edit `rt_gbuffer.hlsl` and re-pins its source/artifact.

### 0.3 Isolation matrix for the lead's probe / gate (NOT yet run)

Run each row with `parity-gate.ps1 -Cases allon` (env set in the same shell; it propagates through
the factory client's inherited environment). Expected outcomes from the evidence above:

| row | `DX12_RT_SURFACE_CLASS` | `DX12_RT_PREV_DEPTH` | expectation | status |
|---|---|---|---|---|
| default | unset | unset | PASS ≈ 50.07 dB / 0.001532 (same as pre-change DLL) | **must be measured** |
| class only | `1` | unset | PASS ≈ 50.07 dB (class 1 on every near-wall texel; no ray) — the far-shadow benefit without the z-delta change | to measure |
| prev only | unset | `1` | FAIL ≈ 47.9 dB / 0.002132 (isolates the regression) | to measure |
| both | `1` | `1` | FAIL ≈ 47.9 dB (reproduces `96814ea`) | measured as `96814ea` |

Do **not** default either switch on, and do not claim the A/B gates (far shadow band / cloud /
water from §4) are satisfied, until the all-on static wall gate passes with that switch enabled.
If the "class only" row passes, the lead may choose to default the surface-class mask on
(a one-line default change in `GuideDepthPolicy`); the previous-depth fix needs a different
oracle-parity plan (the C++ oracle does not denoise the near wall because its guide depth is
`0.05·Pz`; matching it would mean not fixing the depth).

### 0.4 2026-12-14 re-analysis of the "class only" FAIL 43.04 dB: the paired C++ capture is the outlier

The lead's isolation run measured two `allon-static` gates at the same `redstone-render@120689b`
tree with the **same Rust DLL** (`d15f69302e5d88e3ac517f606245da2b22a7b4c6d55a54967615a7e20bff67a3`)
and the same C++ oracle DLL (`8036c52a…5b075ed`):

| run (factory/evidence/parity) | switch | wall ROI PSNR / MAE | whole PSNR | verdict |
|---|---|---:|---:|---|
| `parity-20261214-165309-9b50` | default off | 50.38 dB / 0.001354 | 52.51 dB | PASS |
| `parity-20261214-165424-1ac2` | `DX12_RT_SURFACE_CLASS=1` | 43.04 dB / 0.004360 | 43.85 dB | FAIL |

Recomputing the saved captures (the four PNGs are in each run's `captures/`, the manifest records
the exact DLLs) shows the failure is on the **reference** side, not the Rust class mask:

| capture pair (wall ROI, 1280×720) | PSNR | MAE |
|---|---:|---:|
| default-off Rust vs default-off C++ (the passing gate) | 50.38 dB | 0.001354 |
| class-on Rust vs default-off Rust | **55.94 dB** | **0.000627** |
| class-on Rust vs default-off C++ (cross-run reference) | **49.76 dB** | **0.001600** |
| class-on Rust vs its own paired C++ (the reported FAIL) | 43.04 dB | 0.004360 |
| **class-on C++ vs default-off C++** | **42.26 dB** | **0.004855** |

The class-on Rust frame moved by only 0.000627 MAE from the default-off Rust frame, while its
own paired C++ capture moved away from every other C++ capture (42.26 dB wall ROI; whole-frame
43.40 dB) and is the only outlier. The paired C++ frame differs from the default-off C++ frame
with a strongly **vertical-stripe** residual: mean |dx|/|dy| = **4.48** for
(class-on C++ − default-off C++), versus 1.44 for (class-on Rust − default-off Rust), 1.26 for
the normal (default-off Rust − default-off C++), and 3.41 for the reported
(class-on Rust − class-on C++). That is the same transient vertical capture artefact the RT-composite
hold note recorded (`docs/STATUS.md`), not an image-space effect of a near-band early-out that
writes the same class `1` as the old depth rule on every near-wall texel.

**Conclusion:** the 43.04 dB row cannot be used as evidence that `DX12_RT_SURFACE_CLASS=1`
regresses the wall. It is a confounded gate run (corrupt/outlier C++ reference). Both switches
stay **default off**: the class-only claim is unproven until a clean paired run against a normal
C++ capture (or a repeat of `parity-20261214-165424-1ac2` with a capture-integrity check) is
recorded; nothing here justifies changing the default or weakening the gate thresholds. The
existing opt-in code is unchanged.

---

## 1. The defect (what was actually wrong)

### 1.1 `depth <= 3e-4` is a 166.7-block cutoff

26.4 renders reversed-Z with `depth = near / z`, `near = 0.05`:
`z = 0.05 / 3e-4 = 166.667` blocks is exactly where `SkyDepth::FAR_EPSILON` sits. The G-buffer
(`rt_gbuffer.hlsl`, `isSky = depth <= 3e-4`) therefore wrote the `linearDepth = 0` sentinel,
neutral guides, zero motion and zero hit-count for **every** texel past 166.7 blocks — the
far-plane sky band, the cloud layer *and* far terrain. The RR resolve (`abs(linZ) <= 1e-6` ->
`v = 1`) then neutralised those texels and the composite `color *= 1 - s*(1-v)` removed the
direct sun shadow the sun-cone mask had traced up to 256 blocks (`Dx12RtShadowDriver.java:64`).
The cloud fix (docs/RR-CLOUD-DENOISE-2026-12-14.md) introduced that trade-off; the audit's
§5.2 called it out.

### 1.2 "linearDepth is `clip.w` = near · view-z" was a C++ probe artefact

The audit measured the **C++** guide dumps: cloud pixels at reversed-Z `1.569e-4` carried
guide `8–28`, and `guide / (0.05 / rawd) = 0.05`. That is true of the **C++** oracle's
`dot(gCurW, (P,1))` with `gCurW = viewProj + 12` — but `viewProj` is a JOML **column-major**
matrix, and floats `12..15` are its **translation column**, not its W row:

```
JOML column-major, index = column*4 + row        vanilla 26.4 projection (near/far swapped)
  projection[3, 7, 11, 15] = (0, 0, -1, 0)        W row  -> clip.w = -z_view  (view distance)
  projection[12, 13, 14, 15] = (0, 0, 0.05, 0)    translation column -> dot = near * Pz
```

Verified with JOML 1.10.9 `setPerspective(fov, aspect, zFar, zNear, zZeroToOne=true)` (the
call `net.minecraft.client.renderer.Projection.getMatrix` makes after swapping its zNear/zFar
fields, javap from the 26.4 client jar): a point 319 blocks in front gives `transform(...).w =
319`, `dot(floats 12..15, ...) = 15.95`. The far plane is infinite (`m22 = -1e-6`, `m32 =
near`), so the depth is exactly `near/z` — the measured `1.569e-4` at 319 blocks, `1.44e-4`
at ~347.

Consequences for the **Rust** feed:

| value | old Rust source | actual value |
|---|---|---|
| current `linearDepth` | `mul(CurVP, (P,1)).w` = `clip.w` | **already true view depth** (blocks) — the audit's `near·view-z` does not hold for this code |
| previous `linearDepth` | `dot(prev_view_proj[12..15], (P,1))` | `0.05 * Pz_world` — wrong column AND wrong space (no camera translation) |
| motion.z | `prev - cur` | `0.05·Pz − distance`: mixed units, useless as a z-delta |

So the real Rust bug was the previous-frame term (and the documentation that repeated the C++
measurement as if it described the Rust feed). The fix keeps `clip.w` as the current view-axis
depth — now **proven** by a CPU test that builds the 26.4 projection in the Java layout — and
replaces the previous term with the previous **W row** applied to the previous camera's
relative position.

### 1.3 What the previous-frame depth needs

Java writes `prevViewProj = projection * viewRotation` — **translation-free**. The previous
view depth of a world point is therefore `Wrow_prev · P_prev` with
`P_prev = P_cur − (cam_prev − cam_cur)`. The camera block has no previous position, so
`GbufferRuntime` caches the previous G-buffer frame's camera position (cleared on enable) and
passes `prev − cur` in `Flags2.yzw` (the 3 spare words of the new `Flags2`; no extra DWORDs).
`motionVectorScale` stays `{1,1,1}`; the guide now writes `PreviousLinearDepth −
CurrentLinearDepth` in the same units as the depth guide.

---

## 2. The fix

### 2.1 True surface-class mask (`rt_surface_class.hlsl`, `rt::surface_class`)

When `DX12_RT_SURFACE_CLASS=1` (opt-in, default off; §0) the no-surface decision is a 1-channel
class map produced by a **Rust-owned** `lib_6_3` DXR library dispatched inside
`dx12RtGbufferFrame` (same command list, before the guide):

| class | meaning | guide |
|---|---|---|
| `0` none | sky, cloud, or geometry the RT scene does not hold | `linearDepth = 0` sentinel, neutral guides (unchanged) |
| `1` opaque | a real opaque surface | real guides, real view depth |
| `2` water | the water TLAS has coverage in front of the depth sample | real guides, water roughness/material |

**Exact classifier inputs**

| input | binding | source | why |
|---|---|---|---|
| reversed-Z depth | `t0` (`Texture2D<float>`) | `Session::rt_depth` — the exact depth texture the sun-cone mask receives | the same surface the forward pass wrote |
| main TLAS | `t1` | `AccelScene::active_tlas()` | the **same** geometry the sun mask traces (the scene's opaque BLAS/TLAS) |
| water TLAS | `t2` | `AccelScene::active_water_tlas()`; main TLAS placeholder + `Params.z = 0` when absent | water is excluded from the main TLAS |
| camera | `b0` | `CameraBlock.inv_view_proj`, `CameraBlock.position`, render size | camera-relative depth reconstruction (mask convention) |
| band / slack / water flag | `b0.Params` | `SkyDepth::FAR_EPSILON` (3e-4), 0.05 blocks, `water.is_some()` | band selects which texels get a ray |

**Decision** (CPU-pinned by `surface_class::tests::the_ambiguous_band_is_the_shared_sky_depth_epsilon`):

1. depth `<= 0` or non-finite -> `0` (clear sky / invalid).
2. `depth > 3e-4` -> `1` **without a ray**. Identical to the old rule (nearer than 166.7 blocks
   was a surface before and is a surface now).
3. otherwise (the ambiguous band) reconstruct the camera-relative point, trace **one** ray from
   the camera against the water TLAS (if present), then the main TLAS, with
   `TMax = distance + 0.05` so nothing behind the depth sample can be hit:
   water hit -> `2`; main hit -> `1`; miss -> `0`.

Because the band is only an *ambiguity* selector, the pass can only upgrade an old no-surface
texel to surface when the RT scene proves geometry. Nothing that was a surface becomes
no-surface: a miss in the RT scene is bounded by the old behaviour. With the switch off (default)
no classifier pipeline is built or dispatched and the G-buffer uses the old depth rule verbatim
(`Flags2.x == 0`, provenance `class=OFF(depth-rule)`). With the switch on, if the pass skips (no
TLAS) or fails, the G-buffer also uses the old depth rule and the provenance line says
`class=MISSING(depth-fallback)`.

### 2.2 G-buffer changes

* `GbufSrv::SurfaceClass = 10`, `SRV_COUNT = 11`, `t10` bound every frame (dummy when absent),
  `Flags2.x` says whether the sample is meaningful.
* `isSky` = class is 0 when the mask is present, else the old depth rule. The 4 neighbour
  validity tests use the neighbour's class (far terrain now contributes to the derived normal
  again; the old `depth > 3e-4` test discarded it).
* `isWater = maskWater || class == 2` — the classifier's water class covers far water where
  the opportunistic frontend mask is absent.
* `linearDepth = clip.w` (view-axis distance, unchanged and now documented/proven); previous =
  `dot(PrevW, (P − Flags2.yzw, 1))` with `PrevW` = previous **W row** (floats `3/7/11/15` from
  `prevViewProj`); `Flags2.yzw` = `prev − cur` camera position from the CPU cache. This second
  half is **opt-in** via `DX12_RT_PREV_DEPTH=1` (`GuideDepthPolicy.prev_depth`); with the default
  off, `set_prev_w_legacy` writes the translation column `prevViewProj[12..15]` and
  `Flags2.yzw = 0`, so the same shader expression reduces exactly to the shipped
  `dot(prev[12..15], (P,1))` (provenance `prev-depth=legacy(prevW+12)` vs `prev-depth=view-wrow`).
* Constant block 56 -> **60 DWORDs** (`Flags2`); with the two tables that is 62 of the 64
  DWORDs D3D12 allows for a root signature (`AGENTS.md` §6 hazard).
* Provenance: `… class=REAL(primary-coverage) prev-depth=view-wrow no-surface=sky+cloud+water …`,
  or `class=OFF(depth-rule) prev-depth=legacy(prevW+12) no-surface=sky+cloud+water(depth rule 3.0e-4)`,
  or `class=MISSING(depth-fallback)` when the switch is on but the classifier has no output. The
  first-frame evidence line carries `policy=[surface-class=… prev-depth=…]`.

### 2.3 Files

| file | change |
|---|---|
| `renderer/crates/shaders/hlsl/rt_surface_class.hlsl` | new Rust-owned library: `RayGen`/`ClosestHit`/`Miss`, `b0`/`t0`/`t1`/`t2`/`u0` |
| `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl` | `t10` + `Flags2`, class-based no-surface, neighbour class, `PrevW` W row + camera delta; 60-DWORD block |
| `renderer/crates/shaders/src/catalog.rs`, `build.rs` | `ShaderId::RtSurfaceClass` (23 authored), build-time DXC spec `rt_surface_class.dxil`, entry/profiles pinned |
| `renderer/crates/rt/src/surface_class.rs` | new runtime: RTPSO, 3-slot R32F class ring + 3 UPLOAD constant buffers, `classify` decision, `SurfaceClass` enum, tests |
| `renderer/crates/rt/src/rtpso.rs` | `SurfaceClassPipeline`, `SURFACE_CLASS_*` root/descriptor/payload constants, root signature, SBT via shared `build_parts` |
| `renderer/crates/rt/src/gbuffer.rs` | `GbufferInputs.surface_class`, `GuideSurface::classify`, `GuideDepthPolicy` (two env switches, default off), `set_prev_w_legacy`, `Flags2`, `set_surface_class`, `set_prev_camera_delta`, previous W-row selection, camera-position cache, provenance, tests |
| `renderer/crates/rt/src/lib.rs` | `pub mod surface_class` |
| `renderer/crates/native/src/state.rs` | `Session::rt_surface_class`; session creation reads `GuideDepthPolicy::from_env()`; `gbuffer_frame` dispatches the classifier only when `DX12_RT_SURFACE_CLASS=1`, fail-open to `None` |
| `renderer/crates/rt/tests/gbuffer_gpu.rs` | `surface_class: None` in the four GPU-test inputs (files compile; probes still ignored) |
| `renderer/docs/CONTRACTS.md` | row 3 + new §3b contract |
| `renderer/docs/RT.md` | pipeline table row, 60-DWORD/t10 note |
| `renderer/docs/SHADER-PARITY-AUDIT-2026-12-14.md` | re-pinned `rt_gbuffer` source/artifact; `rt_surface_class` row; 20 artifacts |

No Java, C++, ABI or config change. The `dx12RtGbufferFrame` export signature is unchanged. The
only new inputs are the two opt-in environment variables (default off), documented in §0.2.

---

## 3. What is verified without a GPU/client

* **Rebased on `redstone-render` 77d725b** (current main: PSO cache, P33 bundle deletion, MDI
  ABI v2, plus the reverts of RT-composite and of the first RT-depth integration). The branch is
  main + this depth feature only: `rt_gbuffer.hlsl` keeps `t10` surface-class mask / `Flags2` /
  opt-in `PrevW` plus the pre-RT-composite material handling (raw water id `2.0`); the reverted
  RT-composite material-id/3 + foliage changes are NOT re-introduced here (they are re-applied
  later, gated behind `DX12_RT_COMPOSITE=1`, in `docs/RT-COMPOSITE-2026-12-14.md`).
* **Shader build (DXC 1.9.2602.17, build-time).** At this branch's tip `rt_gbuffer.dxil` was
  11,488 B (`f360da88…25c88`) and `rt_gbuffer` `472d3380…4595c` (18,583 B / 360 lines);
  the later RT-composite opt-in gating re-pinned it to `rt_gbuffer.dxil` 11,688 B
  (`14dcb44a…9c509`) / source `8a257c38…393b7` (20,057 B / 385 lines) — see
  `docs/RT-COMPOSITE-2026-12-14.md`. `rt_surface_class.dxil` is unchanged: 7,932 B
  (`812887f7…fe18`), source `82af58b6…d9a` (6,909 B / 156 lines).
* **Shader tests** (`cargo test -p redstone-shaders`): 26 + 12 + 8 + 1 pass. Catalog count 23,
  artifact table 20 rows over 14 sources, entry/profile pins updated.
* **CPU tests** (`cargo test -p redstone-rt --lib`, fresh TEMP): 111 pass, 1 ignored, and the one
  **pre-existing** failure `radiance::tests::the_dispatch_desc_uses_three_sixty_four_byte_records`
  (asserts a `\n` in the C++ `rt_lighting.hlsl`; documented in docs/RR-CLOUD-DENOISE-2026-12-14.md,
  untouched by this branch). New/updated tests:
  * `surface_class::the_ambiguous_band_is_the_shared_sky_depth_epsilon` — `0.05 / 3e-4 = 166.7`;
    0 / -1 / NaN are not band, 1.44e-4 / 1.569e-4 / 3e-4 are, 3.5e-4 and 0.5 are not.
  * `surface_class::the_class_values_round_trip`, `the_constants_block_matches_the_shader_layout`,
    `the_water_bound_flag_is_zero_without_a_water_tlas`,
    `the_hlsl_declares_the_class_values_and_the_ray_contract`.
  * `gbuffer::the_depth_rule_is_a_fallback_not_the_classification` — the fallback still turns
    every far-band depth into no-surface; with a class the same depth is `Opaque`; class 0 is
    `None`; class 2 and the frontend water mask are `Water`.
  * `gbuffer::the_guide_depth_is_the_view_axis_distance` — builds the 26.4 projection in the
    Java column-major layout: `W row (0,0,-1,0)`, `clip.w = d` at 0.5/4/200/319 blocks,
    translation column `= near·Pz` (`15.95` at 319), previous depth via `Wrow_prev · (P −
    delta)` and the error when the delta is dropped.
  * `gbuffer::the_constants_block_is_60_dwords_and_fits_the_root_signature_budget` (60 + 2
    tables = 62 ≤ 64), `the_constant_setters_land_on_the_shader_offsets`,
    `the_hlsl_declares_the_named_tables_and_all_six_outputs`, `the_hlsl_cbuffer_matches_the_rust_constant_order`.
  * `gbuffer::the_guide_depth_policy_is_opt_in_by_default` — both switches default off; env
    values `1/on/true/yes` enable each independently; `GbufferRuntime::new()` is always off/off
    (the session applies `from_env()` once).
  * `gbuffer::the_legacy_prev_w_contract_reduces_to_the_old_motion_z` — legacy `PrevW` =
    floats 12..15, zero delta: prev depth `0.05·Pz = −0.5` at 10 blocks vs current 10 →
    motion.z −10.5, exactly the old guide; W-row path gives 10.
* `cargo test -p redstone-native --lib`: 83 pass, 22 ignored (post-P33 counts; 0 fail with a
  fresh TEMP — the user `%TEMP%` has an ACL quirk on `surface_dump`'s temp dir). `redstone-ffx`:
  110 pass.
* `cargo test -p redstone-rt --test gbuffer_gpu --no-run`: compiles (the four GPU probes remain
  `#[ignore]`, no GPU used).
* `cargo clippy --workspace --all-targets --offline`: exit 0, 0 warnings. `cargo fmt --all
  --check`: exit 0. ABI (`gen_abi.py --check`): `OK java=198 exports=199 manifest=200 orphans=2
  implemented=141 stubs=59 unaccounted=0 signatures=198 … additions=1 names=dx12DrawIndexedBatch
  mode=v2 doc=fresh`, exit 0 (unchanged by this branch).

**Not verified:** the DXR pass was never executed (no GPU/client). The class target's
contents, the `TMax` slack at the far band, the water-TLAS-first order, and the pipeline/SBT
wiring are code + CPU/shader-test evidence only. That is what the A/B below settles.

---

## 4. Pre-registered client A/B (to run once a client/GPU window is granted)

**Prerequisite:** the §0.3 isolation matrix must run first. A feature switch must pass the
all-on static wall gate before any of the A/B below is meaningful; the comparisons below are for
the switch-enabled build (set `DX12_RT_SURFACE_CLASS=1` and/or `DX12_RT_PREV_DEPTH=1` in the
bench shell).

**Design rules** (AGENTS.md §2.6/§2.7, prior-art §10): same-build A/A floor is the gate; 3+3
rows per arm, same session, same fixed pose, steady state (`bench/scripts` warm-up), one
change per row. The only build delta is the Rust DLL of this branch vs `77d725b` (current main
without this depth/class change); the jar is unchanged. No
`rt_sun_angle`/`rt_samples`/`rt_nrc`/`rt_hand_denoise` change. Shipped profile
otherwise (`rt_shadows=1 rt_denoise=1 rt_nrc=1 amd_fg=1 render_scale=67`; for footprints use
the parity capture settings `render_scale=100 hud_native=0` where the existing probes expect
them).

**Mechanism lines to capture from `dll-diag.log`** (first frame, then every 600):

```
[rt-surface-class] RTPSO ready: shader=authored-hlsl DXIL=7932B payload=4B rootSig=b0/t0/t1/t2/u0 ...
rt-surface-class: class ring allocated 1280x720 slots=3 R32F constants=28 floats
[rt-surface-class] first dispatch ok: 1280x720 class=0/1/2 band=3.0e-4 slack=0.05 water=TLAS tlasSlot=N
gbuffer: first frame built ... class=REAL depth=REAL motion=REAL ...
MASK GBUFFER guides ... class=REAL(primary-coverage) depth=REAL motion=REAL ...
MASK GBUFFER ... linear_depth sky=<pct>%      (the one-shot readback)
```

If any of these says `class=MISSING(depth-fallback)` or `[rt-surface-class] dispatch skipped`,
the experiment is invalid (the old rule ran) — record it as a failed arm, not a result.

### A/B-1 — far shadow band (the primary gate)

* **Pose:** the parity pose (`camPose 20.17,70.24,-381.82`, yaw 45°, `worldTime 9000`) or any
  pose with visible terrain in the **167–256 block** band (the sun mask's ray length is 256).
  Build the band mask from the depth dump: reversed-Z `d ∈ [0.05/256, 0.05/167)` =
  `[1.953e-4, 2.994e-4)`; exclude the cloud footprint mask used by the cloud probe.
* **Arms:** (a) branch, `rt_denoise=1 rt_nrc=0`; (b) branch, `rt_denoise=0 rt_nrc=0`;
  (c) baseline `77d725b` (current main without this change), same two rows. 3 rows each, interleaved A/B, same session.
* **Metrics:** RR-on vs RR-off PSNR/RMSE inside the band mask (same build); the same for the
  cloud footprint and whole frame; `linear_depth_sky_pct` from the `MASK GBUFFER` readback;
  optionally the band's mean composite visibility.
* **Gate:** on the branch, the band's RR-on/off gap returns to the **same-build A/A floor**
  (+0.3 dB tolerance). Concretely: the old build's band gap is expected to be large (the
  composite's band visibility was 1); the branch's band gap should match an A/A pair (same
  build, two runs) while the cloud footprint's RR-on/off gap does **not** regress. The
  `linear_depth_sky_pct` should fall from the old ~45 % (cloud + far band) to the cloud-only
  share. If the band gap is unchanged, the classifier is not firing (check the mechanism
  lines) — that is a null result, not a win.
* **Falsifier:** if the band's RR-on/off gap stays large **and** `class=REAL` appears, the
  sun mask did not actually shadow the band (e.g. rays miss); the guide fix is then not the
  binding constraint and the audit's §5.2 mechanism needs re-examination.

### A/B-2 — cloud footprint (no regression)

* **Pose:** the parity pose cloud footprint from `tools/rr_cloud_probe.py`.
* **Arms:** branch vs baseline, `rt_denoise=1 rt_nrc=0` with the RR-off control; 3+3 rows.
* **Metrics:** cloud-footprint RR-on/off self-PSNR; cloud footprint temporal sd; the
  `MASK GBUFFER` readback's `sky_pct` on cloud rows; the guidance provenance.
* **Gate:** Rust cloud self-parity `>= 40 dB` (the audit's acceptance) and cloud temporal sd
  within the A/A floor; cloud pixels must remain class 0 (sentinel). The classifier traces the
  cloud's depth-reconstructed position to the cloud plane and misses (clouds are not in the
  TLAS); a hit would mean RT-scene geometry at the cloud distance (a bug to investigate).

### A/B-3 — water (class 2 + frontend mask)

* **Pose:** a water-visible pose with water both nearer and farther than 167 blocks; run with
  the frontend water mask present and on a frame where `safeWaterMaskHandle()` is 0.
* **Arms:** branch vs baseline; 3+3 rows; with/without the water mask bound.
* **Metrics:** water-footprint PSNR vs the A/A floor; far-water pixels' class (via a debug
  readback or the `linear_depth_sky_pct`/`material2_pct` readback); water material/roughness
  in the guide; cloud/sky footprint unchanged.
* **Gate:** far-water pixels (previously class 0 via the depth rule) are class 2 or keep the
  frontend water class; water footprint PSNR no worse than the floor; no new sky/cloud
  modulation. Known limit: the guide's *depth* for water is still the opaque/seabed depth
  (the water surface depth exists only in the frontend R32F mask); this A/B does not change
  that and should not be read as fixing seabed-depth denoising.

### What "pass" means for the branch

A/B-1 is the only correctness gate; A/B-2 and A/B-3 are non-regression gates. Until a client
window runs them, the branch is **pre-registered, not measured** — do not cite a visual win.

---

## 5. Risk register (exact, with what would settle each)

| # | risk | why it is bounded | what settles it |
|---|---|---|---|
| R1 | **RT-scene coverage**: a surface not in the TLAS (unloaded section, entity, block entity) is classified 0 and loses its guide surface. | Strictly better than the old rule (which classified *every* far texel 0); near texels (`depth > 3e-4`) never take a ray. Entities inside 167 blocks keep the old surface path. | A/B-1 band mask + an entity-visible row; count band pixels that are class 0 while the forward image shows terrain. |
| R2 | **Sky at `depth` in the band with RT geometry within `distance+0.05`** (e.g. scene geometry the forward pass did not draw beyond the sky dome) becomes class 1. | The RT scene is uploaded from the same rendered sections; the sun mask already assumes the same set. | A/B-1 sky-footprint PSNR; a sky-only pose (pitch +55°) with RT on/off. |
| R3 | **New pass cost**: one `DispatchRays` per frame with an early-out for near pixels and one ray for the band (plus one water ray). | Near pixels write a constant and return; the band is a small fraction. No new compute/descriptor churn beyond 4 descriptors × 3 sets. | GPU timestamp / frame-time rows at the parity pose vs baseline (A/B-1 runs can carry them). |
| R4 | **Prev-depth delta depends on the CPU cache being one G-Buffer frame old.** The first frame after enable uses delta 0 (prev == cur, correct: Java resets `havePrevViewProj` on reset). A frame where the G-buffer is skipped desynchronises the cache. | The G-buffer runs once per frame when `rt_denoise=1`; enable resets the cache. If skipped, the stale delta is one frame's motion, bounded by the same error class as the previous MV. | Compare against the FFX `cameraPositionDelta` already logged by the denoiser for the same frame. |
| R5 | **`PrevW` semantics**: the fix assumes `prevViewProj` is `projection * viewRotation` (translation-free), as `buildCameraBlock` writes. If Java ever starts writing the translated viewProj, the delta would be applied twice. | The Java source is in the tree (`Dx12RtShadowDriver.buildCameraBlock`) and the CPU test builds the same layout; the C++ oracle is untouched and still reads the translation column. | A Java unit/static test pinning the translation-free prev matrix + the guide readback. |
| R6 | **DXR runtime**: the new RTPSO/SBT/descriptor wiring was never executed. | It mirrors `ReflectionPipeline` (`b0`/`t0`/`t1`/`t2,u?`/`u0`, shared `build_parts`, same `SbtPlan`); shader compiled at build time; `get_root_signature` cost 6 DWORDs. | First client frame: `[rt-surface-class] RTPSO ready` then `first dispatch ok`; D3D12 debug layer validation. |
| R7 | **The audit's `near·view-z` claim does not describe Rust's current depth** (only the C++ oracle's). If a future reader "fixes" `clip.w` to `near*depth`, it would re-break the Rust guide. | `gbuffer::tests::the_guide_depth_is_the_view_axis_distance` pins `W row = (0,0,-1,0)`, `clip.w = d`, and the translation column `= near·Pz`. | Keep the test; the source pin in `tests/parity.rs`. |
| R8 | **C++ oracle unchanged**, so C++ vs Rust cloud/far shadow parity is now *informational* (the C++ still feeds `near·Pz` as depth and keeps the `1e-6` no-surface rule). | The task forbids C++ changes; the Rust branch's gate is same-build A/A, not cross-build PSNR. | Cross-build numbers are informational only; a C++ follow-up (out of scope) would align the translation-column read. |
| R9 | **NRC** still uses its own `IsSkyDepth` `3e-4` rule (`nrc_gi.hlsl`) for the GI grid/composite; far terrain is still dropped from NRC's grid. | NRC is additive GI and the audit calls that an accepted approximation; the direct sun shadow is the RR guide's job, fixed here. | Separate NRC A/B with the same class mask (the audit's §6.2 follow-up). |
| R10 | **Water depth** under a water pixel is still the opaque/seabed depth (the classifier only fixes the class). | Out of scope for this correction; the existing water behaviour is unchanged. | Water-depth guide readback / a water-surface-depth guide change. |

## 6. Open / not verified

1. No client/GPU run: every effect claim is pre-registered (A/B-1..3), not measured.
2. `rt_surface_class` is not exercised by the offscreen GPU test suite; the GPU probes were
   only compiled (the four `GbufferInputs` sites gained `surface_class: None`, so the old
   synthetic probe still runs the depth fallback and should print `class=MISSING`).
3. The C++ oracle's `gCurW`/`gPrevW` translation-column read is left untouched (no C++
   changes); see R7/R8.
4. NRC's `IsSkyDepth` and the sun-mask shader's `depth > 1e-6` guard are untouched.
