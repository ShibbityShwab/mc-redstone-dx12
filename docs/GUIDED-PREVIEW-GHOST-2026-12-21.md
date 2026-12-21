# Guided path-preview ghost overlay — corrected diagnosis and default-off mitigation (2026-12-21)

Status: **mitigated by default**: guided path modulation is off unless the user sets
`DX12_PT_GUIDED_MODULATION=1`; additive specular is independently opt-in via
`DX12_PT_GUIDED_SPECULAR` (default 0.0). Full-primary (`DX12_PT_FULL_PRIMARY=1`), debug views,
the four RR signals, NRC path bridge, RR denoising and emission add are unchanged. Fix commit
`54ab48d`; Java 166 tests pass; DXC `ps_6_2 -WX` passes for modulation 0/1 × specular 0.0/0.2.

## User report

- Moving/turning: a white cloudy overlay lagging by a couple of seconds; a “shadow/reflection
  map” seemed to project from the bottom of the screen and slide into place when still; repeated
  on movement.
- Later: holding left/right/forward/back for about a second and stopping left a white
  shadow/mask that did not keep up while moving and then spread back out from the bottom of the
  screen over seconds. Most visible on flat neutral surfaces.
- Coloured (green/blue) reflections/tint on the campsite tent; hard to notice on trees/grass.

## Controlled flat-colour lab

`bench/scenarios/flatbox-lab.json` builds (via server-thread `/fill` commands) a pattern-free
quartz floor and 13×10 wall at the safe arena, then views it at static yaw0/yaw28/pitch18 and
slow/fast rotation. `flatbox-loaded.json` views the same saved room with no commands.
`flatbox-strafe.json` adds strafe/forward translation and stop-at-capture rows.

Two setup errors were found and fixed:
1. Row commands originally ran directly on the render thread and never materialised; fixed by
   dispatching on `server.execute` with a completion latch.
2. The first lab files carried a top-level all-on `profile`, which **overrode the launch
   `-Overrides`** for every key it contained. Thus the early “NRC off / path trace off / FG off /
   raster only / HUD off” rows were actually all-on (only `lod_enabled`, absent from the scenario
   profile, applied). The JSONL `effectiveConfig` exposes this; the audit
   `renderer/docs/FLATBOX-GHOST-RASTER-AUDIT-2026-12-21.md` caught it. Those exclusions were
   retracted. The scenario profiles were removed; every result below was verified from
   `effectiveConfig` in its JSONL row.

## Corrected A/B on the saved quartz room (yaw0)

| Verified setting | Result | Evidence |
|---|---|---|
| All-on path preview, `amd_fg=0` | large translucent ghost panels + concentric moiré rings over correct quartz grid | `docs/evidence/flatbox-real-nofg-20261221.png` |
| `rt_nrc=0`, path preview on, FG off | ghost persists | `docs/evidence/flatbox-real-nonc-20261221.png` |
| `rt_path_trace=0` (hybrid, RR/RT on) | wall clean | `docs/evidence/flatbox-real-notrace-20261221.png` |
| `rt_denoise=0`, path preview on (RR denoise off, Stage-C history still on) | almost entirely clean; only faint raw GI colour at wall base | `docs/evidence/flatbox-real-norr-20261221.png` |
| `rt_path_trace=1 rt_denoise=1 rt_nrc=1`, guided modulation default off (new jar) | wall clean | `docs/evidence/flatbox-modulation-off-clean-20261221.png` |

Runtime logs confirm the ghost capture ran Stage-B guided preview and native AMD RR over four
signals; with RR off Stage-B still runs but no ghost. FG is independently excluded: the live
interactive guard engaged (`trans=0.367 blocks`, limit 0.010) while the user still saw the overlay,
and `amd_fg=0` in the flatbox still ghosts. The terrain improved-fog raster path has correct 9/10
entry bindings and its SkySampler branch is dead at 6–7 blocks; it is excluded analytically and by
`rt_path_trace=0`.

## Mechanism

`Dx12RtShadowDriver`/`rt_path_trace.hlsl` produces four albedo-free signals (direct diffuse,
direct specular, indirect diffuse, indirect specular); AMD RR denoises them with guides
(diffuse albedo, RGB specular F0, etc.). The Java guided composite then **adds** that denoised
radiance on top of the raster carrier (`sceneLinear`):

- diffuse gain `clamp(0.66 + 0.95*diffuseLum, 0.78, 1.55)` and bounded colour tint (0.30 lerp);
- sky/ambient fill `vec3(0.55,0.68,0.90)*(PT_AMBIENT_BASE + PT_AMBIENT_INDIRECT*saturate(indirectLum))`;
- optional additive specular `clamp(specColor,0,2)*(specTone*PT_SPECULAR_SCALE)` (was 0.20).

With RR-denoised path signals, this modulation produced a multi-block, view-dependent
environment-like layer on the flat quartz wall: brightest as translucent white/gray panels with
ripple patterns, plus coloured GI/specular at the bottom. RR's temporal accumulation on the path
signals explains the strafing lag and the slow bottom-up refill after stopping; the same additive
layer is the likely source of the green/blue tint on a neutral tent. (Whether the rendering of the
layer is amplified by guide mismatch/history reprojection rather than being the intended physical
bounce is still open; the raw non-RR result is small and clean, so the RR path is the amplifier.)

## Mitigation

- `Dx12PathTracePass.COMPOSITE_PS`: the diffuse gain/tint, ambient fill and additive specular are
  wrapped in `#if PT_GUIDED_MODULATION` … `#else float3 outColor = sceneLinear; #endif`. The
  default guided composite is a passthrough of the raster carrier (plus the additive emission
  channel, which stays outside the switch). Path trace, RR denoise, NRC bridge and Stage-C history
  still execute; the signal outputs remain available to NRC/full-primary/debug.
- `DX12_PT_GUIDED_MODULATION=1` restores the previous experimental modulation (with specular now
  default 0.0 unless `DX12_PT_GUIDED_SPECULAR` is set).
- `DX12_PT_GUIDED_SPECULAR` weight in [0,2], default 0.0 (was constant 0.20). Parsed once at class
  init; HLSL constant replaced at class init; PSO cache already keyed by preview mode.
- No ABI change. Tests updated for the intentional define-prefix; new regression checks defaults,
  range parsing, `#if/#else/#endif` placement and that emission stays outside the switch.
- Live `fleet-round50-live`: new jar, DLL `47cb41a3…`, garden pose, all-on incl.
  `rt_path_trace=1`, FG guard, RR, NRC, 30.0 fps, masks raw/resolved 1.0000. Guard log later shows
  user turns up to 18.61°/frame and a clean post-movement forest screenshot
  (`docs/evidence/live-round50-clean-forest-20261221.webp`). A close-up flat wood face capture was
  also clean. Scripted strafe/stop acceptance on the relocated quartz room (x=2400) is still
  pending a quiet client window; user visual confirmation is the final acceptance.

## Next slice: a stabilized opt-in guided preview

Re-enabling guided modulation safely needs the RR-denoised path layer not to ghost:

1. Measure the raw (`rt_denoise=0`, `DX12_PT_GUIDED_MODULATION=1`) mode on the quartz flatbox
   and translation rows; if clean, offer a documented “path tint without RR” mode while the
   default all-on keeps RR off the guided composite.
2. Investigate why RR history does not converge on the flat wall: guide validity (dedicated u6
   coverage, RGB F0 u9 scale for dielectric quartz ≈ sqrt(0.04)=0.2), motion vectors on pure
   translation, reset/reprojection of the four-signal route, and whether RR expects
   pre-exposed inputs. Instrument guide/signal readbacks on the synthetic wall.
3. Gate modulation by signal confidence/guide coverage and a bounded energy limit so untrained or
   stale RR output cannot add a visible layer; add a translation-motion reset pulse for the path
   RR route.
4. Re-enable only with flatbox static + strafe/stop + garden before/after evidence and live
   confirmation, then update this document and the timeline motion-overlay leaf.

## Latent crash/hang found along the way

`MaterialStore` section hash was a fixed 4096-slot open-addressed table; adding the 4097th unique
section loops forever in `rebuild_section_hash`. Live diagnostics ended at
`[rt-materials] section grids: 4096`. Fixed in `5cada08`: slot count grows to `max(4096,
next_pow2(2*nodes))`, published through the existing snapshot `section_hash_slots` used by GPU
buffers and shader masks. Regression inserts 4100 sections and verifies lookup/removal. The user's
session stop itself was internet loss, not this hang; the hazard is real but its trigger was not
proven in that session.
