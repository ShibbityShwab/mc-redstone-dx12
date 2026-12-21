# Lumen Atrium exposure A/B — measured root cause (2026-12-21)

Status: **controlled serial runtime A/B complete. Root cause narrowed to the raster carrier
under the path-trace passthrough route.** No default was changed.

Evidence files: `docs/evidence/atrium-exposure-ab-20261221/` (contact sheet, five hero PNGs,
five JSONL rows, `summary.json`). All rows used the same DLL/jar except the final
`emission-scale-zero` arm, which used the integrated Java-only opt-in knob from `48c00d3`
(native DLL unchanged); all arms used the same 2560x1440 all-on config with
`amd_fg=1`, `rt_path_trace=1`, `rt_nrc=1`, `rt_denoise=1`, `hdr=1`, LOD on, geometry-settled
capture. Every arm reported `202 sections / 421 built / 321,732 tris / tlas=yes`,
`captureDelta` all zero, `warnings=[]`, and the same hero pose. The harness reported
`gpuTiming` drops/anomalies clean; fps is one-pass evidence, not a repeated performance claim.

## Arms and measurements

| Arm | What changed | fps | GPU frame mean ms | Image mean RGB | Luma mean | Luma p99 | MAE vs control (0–255) |
|---|---|---:|---:|---|---:|---:|---:|
| Control | all-on, default | 59.68 | 16.51 | 135.29, 140.75, 137.13 | 140.11 | 234.14 | 0 |
| No path trace | `rt_path_trace=0` (still `rtx_lights=1`, `rt_denoise=1`) | 52.35 | 17.97 | 108.54, 113.84, 119.01 | 114.16 | 224.65 | **27.53** (96.2% pixels differ >2) |
| No NRC | `rt_nrc=0` | **75.35** | **9.68** | 135.20, 140.68, 137.00 | 140.02 | 234.14 | 1.19 |
| No RTX lights | `rtx_lights=0` | 58.22 | 16.85 | 135.27, 140.76, 137.06 | 140.08 | 234.21 | 1.02 |
| Emission off | `DX12_PT_PRIMARY_EMISSION_SCALE=0` | 59.16 | 16.64 | 135.24, 140.74, 137.06 | 140.06 | 234.14 | 0.89 |

All four no-regression variants produced visually the same bright Atrium hero; the no-path-trace
arm is visibly different (darker, bluish, with large rectangular shading/hybrid artifacts). The
control and no-NRC/no-RTX-lights/emission-off differences are sub-1.2 MAE with identical global
luma/p99, consistent with dynamic campfire/water/path sampling plus local emissive removal.

Mechanism log for the final arm (factory `latest.log`):

```text
[rt-path-trace] primary emission=RGBA16F 2560x1440 native=u10 copy=dx12RtPathTraceEmissionCopy preview=t6 additive=linear-HDR; sky=0
[rt-path-trace] primary emission scale=0.0 env=DX12_PT_PRIMARY_EMISSION_SCALE (default 1.0; linear-HDR emission scaled before the ACES fit/add; 0 disables the additive term)
[rt-path-trace] path signal mode=nrc-only env=DX12_PT_SIGNAL_MODE request=auto (...)
```

## Root-cause verdict

1. **Additive primary emission is not the washout cause.** Disabling it entirely
   (`DX12_PT_PRIMARY_EMISSION_SCALE=0`, mechanism line present) leaves the hero statistically
   identical to control (luma 140.06 vs 140.11, p99 234.14 both, MAE 0.89). It changes only
   emissive/content pixels locally.
2. **NRC is not the washout cause.** `rt_nrc=0` leaves the image statistically identical
   (luma 140.02, p99 234.14) while cutting GPU frame mean from 16.51 to 9.68 ms and raising fps
   from 59.68 to 75.35 on this hero. The path-NRC correction is bounded and too small to
   produce the bright image; the cost is real and substantial on this pose.
3. **`rtx_lights` is not the washout cause.** `rtx_lights=0` leaves luma at 140.08 and p99 at
   234.21.
4. **The raster carrier route is the cause.** Turning the path trace off changes the image by
   27.53 MAE (luma 114.16), with the legacy hybrid composite darkening/replacing the carrier.
   With `rt_path_trace=1`, `Dx12RtShadowDriver` takes the path-trace early-return route
   (`Dx12RtShadowDriver.java:1130-1186`), skips the legacy hybrid composite, ignores the
   hybrid-only `rtx_sky` replacement (`:1077-1087`), and `Dx12PathTracePass.COMPOSITE_PS`
   returns the sRGB-decoded raster carrier unchanged when guided modulation is off (only a
   tiny/locally-visible emission add and bounded NRC correction differ). The path-trace
   preview is therefore a passthrough of the bright, low-contrast raster carrier.
5. **The "washout" is broad carrier brightness, not white clipping.** The worker audit
   measured hero luma ≥200 on 17.9%, ≥220 on 11.2%, ≥230 on 5.0%, ≥250 on 0.009%; all-channel
   ≥250 is 0.004%. The reflection closeup's 7.61% any-channel-≥250 is R-channel gold/warm
   texture saturation, not white emission. Baseline output is SDR because Windows HDR is off.

## Consequence / next bounded steps

- Do not "fix" Atrium by disabling NRC or emission: those are ruled out as global causes.
- The real look fix needs a carrier look/exposure/tone stage or path-traced primary radians
  (full-primary / guided modulation class), validated on the same paired pose and other showcase
  scenes; changing the visible default requires owner approval.
- The NRC-off result is a measured cost win with no global image change on this hero, but it is
  **not** a default recommendation: other scenes/emissives and the long NRC convergence run
  must be checked first. Defaults remain `rt_nrc=1`, exact-zero deadband, emission scale 1.0.
- Full-primary history validity knobs and `DX12_PT_PRIMARY_EMISSION_SCALE` are integrated as
  opt-in Java-only controls; unset behavior is byte-for-byte unchanged and covered by 187 Java
  tests.
