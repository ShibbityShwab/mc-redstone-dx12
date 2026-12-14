# Path tracing Stage-A wiring — opt-in `rt_path_trace=1` (partial readiness)

Status: **Stage-A partial, opt-in, default off.** Branch `swarm/res-pathtrace`; worktree based on
main `c326fd7` (2026-12-14). No client/GPU capture was produced by this task; the lead runs the
client. The ultimate showroom manifest is now mechanically runnable and its `COMPLETE` gate
requires the exact native path-trace diag tag plus all-on median rendered fps >= 60 at 1440p.

## 1. What is now wired

| Layer | Change |
|---|---|
| Config | `Dx12Config` adds `KEY_RT_PATH_TRACE = "rt_path_trace"`, field `rtPathTrace` default **0**, getter/setter, load/save round trip. |
| Bench override | `Dx12BenchEntrypoint` accepts live key `rt_path_trace` in both row-profile and config-override switches; `scripts/bench.ps1` pins it to `0` in `$profileKeys`, so a stale config cannot leak the key into default/fallback runs. |
| Java driver | `Dx12RtShadowDriver.execute` enables the existing water TLAS when `rtx_reflections==1 || rt_path_trace==1`; after the existing hybrid composite it calls `Dx12PathTracePass` only while `rt_path_trace==1`. The default-0 path does not allocate path-trace targets or call the new native method. |
| Constants | `Dx12PathTracePass` builds the exact 224-byte `PathTraceConstants` (14 float4, same field order as `redstone_rt::path_trace::PathTraceConstants`) in a 3-slot × 256-byte UPLOAD ring: camera basis/tan, frame salt, sun/sky, path params, proxy surface defaults, light counts/light grid geometry. |
| Outputs | Four caller-owned RGBA16F textures (direct diffuse, indirect diffuse, direct specular, indirect specular) at the render resolution, created lazily only when the key is on. |
| Native ABI | New ABI-v2 addition `Dx12Native.dx12RtDispatchPathTrace(long ctx, long dd, long id, long ds, long is, long uniformBuffer, int uniformOffset, int width, int height, float cameraX, float cameraY, float cameraZ)`. Rust export in `native/src/exports/w4.rs` → `bridge::rt_dispatch_path_trace` → `state` → `redstone_rt::path_trace::dispatch`. |
| Native state | `Session.rt_path_trace: Option<PathTracePipeline>` (initialized `None`); `ensure_path_trace_pipeline()` creates the RTPSO lazily on first call and logs `[rt-path-trace] RTPSO ready ...`. Each dispatch uploads the existing block-light grid centred on camera xyz into the path pipeline's own ring buffer and binds the existing main + water TLASes. |
| Diagnostics / mechanism | Native dispatch goes through `redstone_rt::path_trace::dispatch`, whose first success emits `[rt-path-trace] dispatch ok: WxH tlasSlot=... waterSlot=... outputs=4 ...`. The path-trace RTPSO creation emits `[rt-path-trace] RTPSO ready: ...`. Both go to the diag file sink (`dll-diag.log`), which the showroom reads. |
| Partial preview composite | A new fullscreen `Dx12PathTracePass.COMPOSITE_PS` reads the raw scene colour copy plus the four path signals by `Load`, sums them, Reinhard-tonemaps + gamma-encodes, and replaces covered pixels (`alpha=1`) at 0.92 mix while keeping the raw scene colour on sky/uncovered pixels. This is the visible `pt-off` vs `on` contribution in Stage A. |
| Showroom | `bench/showroom/showroom-1440p-ultimate.json`: `rt_path_trace` is now accepted; `maturity` is `stage-a-partial`; `required_diag` is tightened to the exact native regex `\[rt-path-trace\] dispatch ok:`. `bench/showroom/rubric.json` and `docs/SHOWROOM-AMD-REDSTONE.md` describe the partial-readiness limits. |

## 2. Honest limits — what COMPLETE does and does not mean

Stage A deliberately does **not** claim a finished Remix-class path tracer:

- **No AMD RR consumption of the four new signals yet.** They are produced and bound to the four
  textures, but the existing FSR Ray Regeneration route still filters the existing
  direct-diffuse/G-buffer path. The path-trace preview composite reads the raw four signals
  (un-denoised). `rt_denoise=0/1`, `rt_nrc=0/1`, `amd_fg=0/1` in the ultimate manifest remain
  mechanically live for the existing stack; only the image evidence for their interaction with
  the new signals is pending Stage B/C.
- **Proxy material only.** `counts.x=0`, so every opaque hit uses the shader's default neutral
  grey 0.80 albedo / 0.70 roughness / f0 0.04; no LabPBR base-colour/normal/roughness/metal/
  emissive map or atlas UV is sampled on a hit. Water is the primary-hit Fresnel reflector with
  albedo 0, roughness 0.05, f0 0.02; there is no refraction/transmission/absorption or secondary
  water.
- **Terrain TLASes only.** Main/water TLASes contain chunk sections; entities, block entities,
  particles and held items are not in the TLAS yet. Primary rays in the path tracer miss them;
  the preview replaces covered pixels, so those objects will not appear as path-traced pixels
  until Stage B adds geometry (the hybrid pass still drew them before the replacement).
- **Normals are inferred block-grid faces.** No triangle normal attribute is present in the
  existing 12-byte BLAS. Works for axis-aligned block faces; not for arbitrary meshes/slopes.
- **No path temporal accumulation.** One path per pixel per frame with a frame-salted PCG RNG;
  the preview is noisy. The existing RR/NRC passes are not filtering these new signals.
- **Preview composite is not a final tone mapper.** It uses a simple Reinhard+gamma mapping of
  summed path radiance; no exposure/HDR calibration against the hybrid or Remix look yet, no
  NEE/MIS polish, no glass/emissive/cloud model. The sky visible in the preview comes from the
  raw scene colour copy rather than the path-traced environment; only covered pixels are path
  traced.
- **Water TLAS requirement.** Dispatch requires an active water TLAS. The Java driver enables
  layer-2 upload when the key is on; a pose with no translucent sections yet would make native
  dispatch return `NoWaterTlas` and the driver keeps the hybrid image (and logs a failure).
  Showroom stage/courtyard/waterline poses are expected to have water; that is a run-time check
  for the lead's capture.

Therefore an ultimate run that reaches mechanical **COMPLETE** certifies: all rows/captures
completed, `effectiveConfig` accepted `rt_path_trace`, the exact `[rt-path-trace] dispatch ok:`
line was observed in the all-on diag, and all-on rendered FPS >= 60. It does **not** certify full
RR signal consumption, entity/material/water completeness, or visual superiority over RTX Remix.
The manifest maturity is visibly `stage-a-partial`; the hybrid fallback remains separate.

## 3. Verification performed here (no client/GPU lease)

- `python renderer/tools/abi/gen_abi.py --dump-signatures` → 199 Java descriptors pinned.
- `python renderer/tools/abi/gen_abi.py --doc-only` then `--check` →
  `OK java=199 exports=199 manifest=201 orphans=2 implemented=142 stubs=59 unaccounted=0 signatures=199 ... additions=2 names=dx12DrawIndexedBatch,dx12RtDispatchPathTrace mode=v2 ...`.
  `factory/policy.json` updated for the second v2 addition:
  `w6.abiExports 200→201`, `w6.abiJavaNatives 198→199`, `abiContract.javaNatives 198→199`,
  `additions` lists `dx12RtDispatchPathTrace`.
- Rust: `cargo check -p redstone-native --all-targets --offline` → clean.
  (`redstone-native --lib` has one pre-existing environment failure in
  `surface_dump::tests::the_write_is_atomic_and_replaces_an_existing_file` — temp dir Access
  denied in this sandbox; unrelated to these changes. All other 82 executed tests passed, 22
  ignored.)
- Java: changed files compiled with the standard JDK's `javac` 25.0.1 (PrismLauncher
  `java-runtime-epsilon`) against the main build classpath + cached jars → exit 0. This includes
  `Dx12Config`, `Dx12BenchEntrypoint`, `Dx12Native`, `Dx12RtShadowDriver` and the new
  `Dx12PathTracePass`. (The repo-local Gradle+Loom invocation could not be used in this worktree:
  the available patched JDK denies the Loom NIO write checks and Loom's shared client-jar cache
  is read-only under the copied Gradle home; this is an environment limitation, not a compile
  failure of the changed files.)
- Showroom preflight: loading the updated ultimate manifest and calling
  `showroom.unavailable_reasons()` returns `[]`; `manifest_live_keys` includes `rt_path_trace`;
  `required_diag[0].pattern` is `\[rt-path-trace\] dispatch ok:`. JSON load passes for both the
  ultimate manifest and the rubric.
- `python scripts/showroom.py selftest` currently fails at startup on the committed tree with
  `launch all-off: unsupported latched override rt_shadows` — reproduced before editing
  `showroom.py`; the lead has uncommitted showroom.py/manifest work in the main worktree that
  addresses the showroom scripts. This task does not change the selftest.

## 4. Lead commands

Build and deploy through the normal path (the first bench/showroom launch does this unless
`--no-build` is passed; use the client lease and PID-scoped factory instance):

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace

# optional direct A/B bench, one launch, 1440p window, rt_path_trace on vs off
python factory/cli.py lease acquire --kind client --owner lead-pathtrace --ttl 1800 --json
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
  -Mode matrix -Scenarios <path-to-materialized-ultimate-allon.json> -Instances 1 `
  -WinWidth 2560 -WinHeight 1440 -MaxFps 240 -Tag pt-stage-a-on `
  -Overrides "amd_fg=1;hdr=1;render_scale=67;rt_path_trace=1"
# (the materialized showroom scenario already pins rt_path_trace=1 and all other ultimate pins)
python factory/cli.py lease release --kind client --id <leaseId>
```

The normal showroom entrypoint materializes the per-launch scenarios itself:

```powershell
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-ultimate.json `
  --run-id showroom-1440p-ultimate `
  --instance-id DX12-26.4-factory --pid-scoped

python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-ultimate
```

Expected hard gates in the report:

- all-on/on-b/pt-off stages show `effectiveConfig rt_path_trace=1` (pt-off stage `0`);
- diag for `allon` contains `[rt-path-trace] RTPSO ready:` and
  `[rt-path-trace] dispatch ok: 2560x1440 ...` (or the actual render-res size; the pattern is the
  `dispatch ok:` tag) on the all-on rows;
- median all-on rendered fps >= 60 at 2560x1440 with `MaxFps=240` non-binding;
- `pt-off` vs `on` full-frame delta above the A/A floor (the preview replacement should make this
  large; if it does not, the pass/composite failed — inspect the diag before believing COMPLETE);
- no fatal diag markers/capture gaps. Mechanical **COMPLETE** is only the capture gate; retain the
  Stage-A partial label in any reporting.

Hybrid fallback stays unchanged:

```powershell
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p.json `
  --run-id showroom-1440p-hybrid `
  --instance-id DX12-26.4-factory --pid-scoped
```

## 5. Stage-B/C next (not in this commit)

1. Feed the four output textures through AMD RR 1.2.1 direct/indirect diffuse+specular signals
   (new RR context/dispatch wiring in `redstone-ffx` + Java `Dx12RtShadowDriver`), with real
   primary G-buffer guides (true normals/roughness/albedo/motion); remove the preview replacement
   only after a linear composite is verified.
2. Per-hit terrain attributes/UV/block material table + LabPBR textures, true triangle normals,
   alpha-tested foliage, emissive/lights.
3. Entity/block-entity/particle dynamic TLAS geometry and transforms.
4. Water/glass stochastic refraction/transmission/absorption; sky/cloud radiance function;
   temporal path accumulation and NRC training from path-traced samples.
5. Performance profiling at 1440p: rendered fps with FG off and presented with FG on; Stage-A
   preview replaces covered pixels but still *runs* the existing hybrid RR/NRC/shadow stack first,
   so its cost is not yet the trimmed final path-tracer budget.
