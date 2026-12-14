# Ray Regeneration on the cloud footprint: root cause, fix, evidence (2026-12-14)

Branch `swarm/rr-cloud`. Scope: Rust renderer (`renderer/crates/**`) + tools/docs. No client, no GPU,
no C++/oracle edit, no ABI/default change. The frozen C++ tree (`native/`) is read-only reference.

The lead's E4 attribution — with `rt_nrc=0`, `rt_denoise=1` the parity pose's cloud footprint reads
**19.79 dB** C++×Rust, with `rt_denoise=0` **41.42 dB** — is reproduced exactly by the committed probe
(**20.12 / 43.44 dB** today; the 0.3 dB drift is the two builds' scene-noise floor). This document
identifies *why*, fixes the Rust path, and states what gates the rerun.

---

## 1. Root cause

The Ray Regeneration chain is fed a **surface contract on transparent/no-surface pixels**. Four
contract violations contribute; the first is the cloud-specific one, the other three are the history
and guide inputs the denoiser needs to reproject them.

1. **No cloud/far "no-surface" classification in the guide producer.**
   `rt_gbuffer.hlsl` classified a texel as sky only when the reversed-Z depth was `~0`
   (`GBUF_SKY_EPS 1e-6`). But 26.4 keeps part of the sky at a far-plane depth of `1.44e-4`, and the
   parity pose's clouds sit at reversed-Z **1.569e-4** (view depth ≈ 319 blocks at near 0.05). All of
   those texels therefore received an *opaque surface* guide: a depth-derived normal, an albedo
   estimated from the alpha-blended cloud colour, and a real linear depth. AMD's DIRECT_DIFFUSE
   contract then denoised a signal (`albedo · N·L · mask · sun`) that is not diffuse radiance: the
   cloud is not in the RT scene, so its sun mask is trivially 1, and its colour is not a lit diffuse
   surface. The resolve divides the denoised radiance by the same forward model; where the cloud
   normal happens to face the sun the division amplifies the denoiser's residual, and where the model
   is not invertible it falls back to the hand-denoised mask. The composite's
   `color *= 1 - 0.55·(1 - v)` then paints that field onto the cloud colour.
   *Evidence.* The C++ `rt-probe` dumps from the RR-on attribution run (same pose, 1280×720) show that
   **93.4 %** of the cloud-footprint pixels carried a non-zero guide linear depth; those pixels
   resolved to `v = 0.955 ± 0.165`, 8.6 % of them below 0.95 with p05 = 0.506, while their radiance
   input averaged 0.0001 (almost nothing to denoise). The same defect exists in the frozen C++ host
   (`rt_gbuffer.cpp` uses the same `1e-6` test), which is why C++'s own RR-on ÷ RR-off cloud
   difference is only **19.87 dB** — the frozen oracle is not a stable reference on this footprint.
   The project's own oracle for "no surface" is the shared `SkyDepth::FAR_EPSILON = 3e-4` rule the NRC
   composite uses (`nrc_gi.hlsl` `IsSkyDepth`, `renderer/crates/gpu/src/contracts.rs`), and it
   classifies exactly these cloud/far-plane texels as no-surface.

2. **Temporal history is reprojected with a false jitter.**
   `rayregen.rs::live_common_desc` hardcoded `ffxDispatchDescDenoiser.jitterOffsets = (0,0)` while the
   frame is rendered with the FSR4 Halton subpixel jitter (`DlssFrameCapture.applyProjectionJitter`).
   `ffx_denoiser.h:259` defines the field as *"the subpixel jitter offset applied to the camera
   projection (screen pixels)"*; the frozen host passes the capture's `jitterPx/Py` (the C++ probe
   logged `jitter=(0.11,-0.50)` for the same run). Passing zero misstates the projection by up to
   half a pixel every frame, so the temporal filter merges neighbouring cloud texels each frame
   instead of reprojecting to the same point — per-frame instability on exactly the high-frequency,
   animated content the cloud footprint is.

3. **The in-game motion guide is missing.**
   `state.rs::gbuffer_frame` bound `motion: None`, so the shared G-buffer wrote an all-zero motion
   texture (`provenance … motion=MISSING`) even though the session's FSR4 capture holds the same MV
   texture the frozen C++ G-buffer consumes (`ngxDlssGetCapturedInputs(ctx).mv`). The C++ G-buffer
   refuses the frame without it.

4. **The motion guide's Z channel ignored the linear-depth delta.**
   `rt_gbuffer.hlsl` wrote `float4(motionUv, 0.0, 0.0)`. `ffx_denoiser.h` defines the guide's B
   channel as the signed linear-depth delta (`PreviousLinearDepth − CurrentLinearDepth`, ×
   `motionVectorScale.z = 1`); the C++ G-buffer writes it from `gPrevW`. A constant 0 tells the
   denoiser that no reprojected pixel ever changed depth.

A latent fifth item, **not changed here** because it is shared with the frozen host and global to the
denoiser: the guide's linear depth is `near · view-z` (measured: cloud pixels at reversed-Z 1.569e-4
carry guide 8–28; `guide / (0.05/rawd) = 0.05` exactly), not view-space z in world units. AMD's
`linearDepthBounds = {0.05, 2048}` therefore behaves as `{1, 40960}` blocks on both sides. The
relative comparisons and our new motion-z stay self-consistent, so this is not the cloud cause; a
global units change needs its own client A/B (open item).

## 2. Fix

All changes are Rust-side; the ABI, Java adapter, shipped defaults and the C++ oracle are untouched.

| File | Change |
|---|---|
| `renderer/crates/shaders/hlsl/rt_gbuffer.hlsl` | `GBUF_SKY_EPS` is now the shared `3e-4` (mirroring `SkyDepth::is_sky`, including non-finite handling); the sky/no-surface branch writes the existing `linearDepth = 0` sentinel and neutral guides; neighbour validity uses the same epsilon; the cbuffer grows by `float4 PrevW` (56 DWORDs); the motion output is `float4(motionUv, prevLinearDepth − linearDepth, 0)`. Header/provenance comments updated. |
| `renderer/crates/rt/src/gbuffer.rs` | Exposes `NO_SURFACE_DEPTH_EPSILON = SkyDepth::FAR_EPSILON` and `is_no_surface_depth()` as the CPU mirror; `CONSTANT_DWORDS = 56`; `GbufConstants::set_matrices` also writes `PrevW` from the camera block's `prev_view_proj[12..16]`; the provenance line reports `no-surface=sky+cloud+far(reversed-Z<=3.0e-4)` and `motion=REAL` when the capture exists. |
| `renderer/crates/ffx/src/rayregen.rs` | `LiveDispatchInputs.jitter` (render-pixel subpixel jitter) is threaded into `ffxDispatchDescDenoiser.jitterOffsets` through a new CPU-testable `live_denoiser_desc`; the dispatch evidence line prints `jitter=(x,y)`; the live probe passes `(0,0)`. |
| `renderer/crates/native/src/state.rs` | `rt_denoise_dispatch_common` passes the capture's `camera.jitter`; `gbuffer_frame` binds the capture's MV texture as the G-buffer motion guide when its size matches (provenance becomes `motion=REAL`). |
| `tools/rr_cloud_probe.py` | New reproducible, GPU-free probe: E4-A/B/C cloud PSNRs, the C++ guide attribution, and the fixed-build acceptance (self-parity + sentinel coverage). |
| `renderer/docs/SHADER-PARITY-AUDIT-2026-12-14.md`, `renderer/crates/shaders/tests/parity.rs` | Updated the `rt_gbuffer` source SHA-256 pin (the rewrite is deliberate; the pin exists so a silent drift fails). |

**Effect of the classification.** `linearDepth = 0` is outside `linearDepthBounds`, so AMD's documented
passthrough applies to the no-surface texels and the resolve's *existing* `abs(linZ) > 1e-6` sky guard
writes `v = 1.0` there. The composite's `1 − 0.55·(1−v)` term is then exactly 1: clouds/sky are left
untouched. No brightness constant, strength or blend is changed.

## 3. Evidence (all produced without a client or GPU)

**3.1 Reproduced attribution and the C++ guide attribution** — `python tools/rr_cloud_probe.py
--bench <main checkout>/bench --repo <main checkout>` (exit 0):

```
cloud footprint: 40399 px (4.38% of frame)
E4-A RR off  C++ x Rust cloud PSNR :  43.44 dB
E4-B RR on   C++ x Rust cloud PSNR :  20.12 dB
E4-C C++  RR off x on (self)        :  19.87 dB
E4-C Rust RR off x on (self)        :  25.46 dB

C++ RR-on guide at this pose (rt-probe maps, 40399 cloud px)
  cloud px with a SURFACE guide (linearDepth != 0): 93.4%
  resolved visibility there: mean=0.9546 sd=0.1645 p05=0.506 exact1=91.3% <0.95=8.6%
  radiance input there: mean=0.0001 (the signal the denoiser filtered)
  cloud px on the SENTINEL path: 6.6% (out mean=0.9899)
```

The E4-B gap is therefore *not* a Rust-only regression: both builds modulate the cloud footprint, and
the cross-build number is the difference of two independent noisy fields. The fix makes the **Rust**
footprint stable; the frozen C++ keeps its `1e-6` guide by design and will keep modulating its own
clouds.

**3.2 Shader compile + pin (targeted shader probe, no GPU).** DXC `1.9.2602.17` compiles the edited
`rt_gbuffer.hlsl` at `cs_6_0` during the normal `cargo` build; the generated artifact records
`source_fnv1a64=0x765db79a6f682240`, which equals the FNV-1a of the final newline-normalised source
(independent recomputation), and the source SHA-256 pin is `864a7706…abe8`. `cargo test -p
redstone-shaders` → 47/47 tests pass (catalog + artifact/source parity).

**3.3 CPU tests (GPU-free contract probes).** `cargo test --workspace --lib --offline`:

| crate | result |
|---|---|
| `redstone-abi` | 0 |
| `redstone-diag` | 36 passed |
| `redstone-ffx` | 92 passed (incl. `the_live_desc_carries_the_frame_jitter_and_the_reset_contract`, `the_resolve_sky_guard_is_the_passthrough_the_guide_relies_on`) |
| `redstone-gpu` | 235 passed, 6 ignored (GPU lease) |
| `redstone-native` | 84 passed, 23 ignored (GPU lease) |
| `redstone-pass` | 0 |
| `redstone-rt` | 103 passed, 1 ignored; **1 pre-existing failure** `radiance::tests::the_dispatch_desc_uses_three_sixty_four_byte_records` (asserts a `"\n"` in the RT lighting source; fails identically on the untouched branch — verified with `git stash`) |
| `redstone-shaders` | 47 passed |

New/extended `redstone-rt` tests: `the_no_surface_classification_is_the_shared_sky_depth_rule`
(0, 1.44e-4, 1.569e-4, exactly 3e-4 are no-surface; 2.5e-3/0.5/NaN/−1/∞ are not),
`the_hlsl_uses_the_shared_no_surface_epsilon` (the HLSL declares `GBUF_SKY_EPS 3e-4`, the
`(depth >= 0.0) && (depth <= GBUF_SKY_EPS)` mirror, the 0 sentinel and the `PrevW` motion-z),
`the_constants_block_is_56_dwords` / `the_constant_setters_land_on_the_shader_offsets`
(`PrevW` = `prev_view_proj[12..15]`) and the updated HLSL order test.

## 4. The in-client E4 rerun (exact commands)

Build the fixed Rust DLL (then deploy/bench exactly as usual; no C++ rebuild):

```powershell
.\scripts\build-renderer.ps1
```

1) **State check (no render).** In a session with `rt_denoise=1` and the G-buffer ready, grep
`dll-diag.log` for the mechanism lines (they are new/changed by this fix):

```text
gbuffer: first frame built ... | guides ... depth=REAL motion=REAL no-surface=sky+cloud+far(reversed-Z<=3.0e-4) signal=direct-diffuse
[rt-denoise] dispatch ok: 1280x720 route=direct-diffuse signal=RGBA16F(radiance) frame=0 reset=1 jitter=(<x>,<y>) slot=0 ...
gbuffer ok #600: 1280x720 slot=<n> depth=REAL motion=REAL water=...
gbuffer guides slot=<n> 1280x720 frames=30 | ... linZ ... sky=<x>% | motion meanPx=0.00 maxPx=0.00 meanZ=...
```

Expect `motion=REAL`, a non-zero `jitter` pair, and `sky=` ≈ 2× the old value at the parity pose
(~22 % vs ~13 %: it now counts the cloud/far-plane band). The RR-context line must still be
`signal=direct-diffuse(0x2)`.

2) **E4 A/B on the fixed Rust DLL** (lead's pose, 3 rows per side; `bench/scenarios/parity-dynamic.json`):

```powershell
# RR off control
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json -Tag attr-rr-rust \
  -PidScoped -InstanceId DX12-26.4-factory -NoBuild -DllPath renderer\out\dx12_mc.dll `
  -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_hand_denoise=1;rt_nrc=0;rt_denoise=0" -StableSettle
# RR on
.\scripts\bench.ps1 -Mode matrix -Scenarios bench\scenarios\parity-dynamic.json -Tag attr-nrc-rust \
  -PidScoped -InstanceId DX12-26.4-factory -NoBuild -DllPath renderer\out\dx12_mc.dll `
  -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=1;rt_hand_denoise=1;rt_nrc=0;rt_denoise=1" -StableSettle
```

3) **Grade it** (fixed build only; the C++ reference keeps its own `1e-6` guide):

```powershell
python tools\rr_cloud_probe.py --bench bench --repo .
```

Acceptance (write down both numbers):
* **Rust self-parity**: `E4-C Rust RR off x on` over the cloud footprint must return to the same-build
  scene floor — **expect ≥ 40 dB**, up from 25.46 dB (this is the gate; RR-on must be indistinguishable
  from RR-off on clouds).
* **Cross-build `E4-B`** is informational only: the frozen C++ still resolves its clouds through the
  surface path (its own RR-on/off self difference is 19.87 dB), so `E4-B` cannot reach `E4-A`; if it
  barely moves, that is consistent with this root cause, not a failed fix.
* `gbuffer ok` lines must report `motion=REAL` and the guide readback `sky≈22 %` at the parity pose;
  the `[rt-denoise] dispatch ok` line must carry a non-zero `jitter=(x,y)`.

## 5. Report block (AGENTS.md §9)

```
Files changed: renderer/crates/shaders/hlsl/rt_gbuffer.hlsl
               renderer/crates/rt/src/gbuffer.rs
               renderer/crates/ffx/src/rayregen.rs
               renderer/crates/native/src/state.rs
               renderer/crates/shaders/tests/parity.rs
               renderer/docs/SHADER-PARITY-AUDIT-2026-12-14.md
               tools/rr_cloud_probe.py
               docs/RR-CLOUD-DENOISE-2026-12-14.md
Mechanism:     `gbuffer: first frame built ... motion=REAL no-surface=sky+cloud+far(reversed-Z<=3.0e-4)`;
               `[rt-denoise] dispatch ok: ... jitter=(<x>,<y>) ...`; guide readback `sky≈22%` at the
               parity pose (was ~13%). DXC compiled the edited HLSL (artifact source FNV
               0x765db79a6f682240 = independent recomputation; sha256 pin 864a7706…abe8).
Effect:        E4 cloud footprint (committed probe, before fix): RR off C++xRust 43.44 dB, RR on
               20.12 dB; C++ own RR-on/off 19.87 dB, Rust own RR-on/off 25.46 dB; 93.4% of cloud px
               carried a surface guide and resolved to 0.955+/-0.165 (8.6% < 0.95, p05 0.506).
               Predicted after fix (client E4 above): Rust RR-on/off cloud self-parity ~45 dB (the
               same-build floor), cloud pixels on the 0 sentinel -> resolve v=1.
Regression:    `cargo test --workspace --lib --offline`: abi 0, diag 36, ffx 92, gpu 235 (6 GPU
               ignored), native 84 (23 GPU ignored), passes 0, rt 103 (1 pre-existing radiance shader-
               string failure, fails on the untouched branch too), shaders 47. No ABI/default/Java/C++
               change. In-client no-regression block still required from the lead's rerun:
               [dx12-fsr] blit-path dispatch ok, [dx12-hud] composite ok, [rt-shadow] ok,
               [rt-hand] ok, [rt-denoise] ok (route=direct-diffuse), [dx12-fg] stats, water table +
               0 `setUniform … out of range`, fps ~74.
Default:       Not flag-gated: the no-surface rule is the guide contract (same 3e-4 the NRC sky guard
               already ships), the motion guide uses the already-existing capture, and the jitter is
               the frame's real projection jitter. Shipped config values are unchanged.
Open:          (1) The frozen C++ G-buffer still uses 1e-6, so cross-build cloud parity cannot gate
               this fix; its cloud modulation is measured (19.87 dB self) and documented. (2) The
               guide's linear depth is near*z, not view-z (measured), shared by both sides; fixing it
               moves the denoiser's bounds from {1,40960} to {0.05,2048} blocks and needs its own
               client A/B. (3) The Rust hand denoiser also lacks the C++ motion-reset pulse
               (`MotionStage` has no RayRegen stage); the RR jitter/motion wiring here is the
               denoiser-side half. (4) The in-client E4 rerun numbers are pre-registered above and not
               yet measured (no client/GPU in this task).
```

Two scope limits of the shared rule, both inherited from `SkyDepth` and stated so they are not read
as fixed: clouds **closer than ~167 blocks** (reversed-Z above `3e-4`) keep the surface path, exactly
like the NRC composite's accepted limitation; and a *transparent* pixel that is not in the far band
(e.g. a water surface at 20 blocks) is still a surface pixel — the classifier is depth-band based,
not an alpha/transparency signal. A per-pixel transparency signal would need a new guide input (ABI
change) and is out of scope.
