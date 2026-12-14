# Rust GPU probe runner — 2026-12-14

Status: **code and CPU-contract verified; not executed in this session** (no GPU probe, no
Minecraft client, no client lease). This document is the design + evidence contract for the
factory lane that closes the W7 review blocker:

> "factory shader tier is CPU-only; Rust GPU probes are `#[ignore]`"

The blocker was introduced by the W7 dry-run, whose cutover record correctly says the shader
tier is CPU-only "until a Rust GPU-lease sensor runner exists". The runner now exists:
`factory/gpu-probes.json` is the authoritative probe inventory and `scripts/gpu-probes.ps1`
is the cargo wrapper the factory drives.

> **Later change (2026-12-14, `swarm/bundle-cleanup`):** the two P33 probes
> `gpu-parallel-bundle` and `native-p33-parallel` were removed with the idle bundle subsystem
> (`docs/P33-BUNDLE-DELETE-2026-12-14.md`), so the current inventory is **49** probes. The
> 51-probe results below remain the record of this run.

## 1. Command

```powershell
python factory/cli.py run start --tier gpu    --json
python factory/cli.py run wait   --id RUN-... --json
python factory/cli.py run report --id RUN-... --json
```

The `shader` tier keeps every C++ oracle step it had, and additionally runs the
representative Rust subset:

```powershell
python factory/cli.py run start --tier shader --json
```

`gpu` is offscreen only: no Minecraft launch, no Prism instance, no deploy, no client
lease. `run start` acquires the shared GPU lease, the detached runner renews it on every
heartbeat and releases it in `finally`. A direct probe invocation refuses unless the GPU
lease is held and its owner PID is alive:

```powershell
# diagnostic only; the factory owns the lease
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\gpu-probes.ps1 `
  -Action probe -Package redstone-rt -TestTarget dxr_smoke_gpu `
  -TestName dxr_smoke_probe_requires_a_lease
```

## 2. What the runner does

1. **Lease.** `run_exec` treats `gpu` (and `shader`) as GPU tiers: user-hold and
   running-`javaw`/`prismlauncher` preconditions, then `acquire_lease(kind=gpu)`. The
   heartbeat now also calls `renew_lease`, so a long probe suite cannot leave a stale
   heartbeat while still owning the GPU. Release happens in `finally`.
2. **Build once.** `gpu.build` resolves cargo/MSVC/DXC/signed-DLL paths, writes
   `factory/runs/<id>/gpu-probes/environment.json`, then runs
   `cargo test --workspace --no-run` through `scripts/gpu-probes.ps1 -Action build`.
   MSVC's `vcvars64.bat` is resolved by `scripts/common.ps1`; `TMP`/`TEMP` are moved to
   `renderer/.tmp` (the known DSH sandbox TEMP denial).
3. **One probe per process.** Each `gpu.probe.<id>` step invokes one `cargo test` with
   `-- --ignored --exact <test> --nocapture --test-threads=1`. This is required: the D3D12
   bridge/session state is process-global (`renderer/docs/SURFACE.md`), so two probes in
   one process are not isolated. Each probe gets:
   - `DX12_DEBUG_LAYER=1`, `DX12_DRED=1`;
   - its own `DX12_WORKSPACE=factory/runs/<id>/gpu-probes/<probe>/`, so
     `dll-diag.log` and `dll-diag-validation.log` cannot mix between probes;
   - `DX12_DXC_EXE`/`DX12_DXC_DIR` and `DX12_FSR4_DLL_DIR` when resolved.
4. **Per-probe timeout.** `run_process` kills the whole wrapper/cargo/test tree with a
   PID-scoped `taskkill /PID <pid> /T /F` on expiry; the report distinguishes `error`
   (timeout) from `fail` (cargo/test failure) and `skipped` (missing environment
   dependency). No name/wildcard kill is used anywhere.
5. **Classification.** A probe passes only when all of these hold:
   - cargo prints `test result: ok. 1 passed; 0 failed` and exits 0;
   - the probe's `dll-diag-validation.log` passes the committed W6 policy via
     `renderer/tools/validation/audit_log.py` (`0` ERROR/CORRUPTION, only documented
     warning 820, complete sessions);
   - `dll-diag.log` contains `[dx12-dred] DRED enabled` and no `[dx12-device] DEVICE LOST`
     line.
6. **Coverage gate.** `gpu.evidence` reads the run ledger and fails when an expected probe
   step is missing, any probe failed, or no probe actually executed. Skips are retained with
   their reason (`debug layer unavailable`, missing signed AMD DLLs, missing DXC); they never
   count as a pass. The `gpu` tier's verdict is therefore "the whole suite ran and passed",
   not "all probes that could run passed".

## 3. Probe inventory

`factory/gpu-probes.json` classifies **every** `#[ignore]` test under `renderer/crates`:
51 probes plus 4 documented non-GPU exclusions. `static.gpu_probes` fails on any added,
removed or renamed ignored test, so a new probe cannot silently escape the runner.

- `shader` set: **21** probes (device/resource/command/swapchain, DXR/RT scene/sun mask/
  gbuffer/denoise/radiance, one FSR4/RR/FG/NRC probe each, native session/blit/FG/P33).
- `gpu` set: **all 51** probes.

### redstone-ffx

| id | test | requires | sets | timeout |
|---|---|---|---|---|
| `ffx-capture` | `capture_writes_depth_and_nonzero_finite_motion_vectors` | - | shader, gpu | 120s |
| `ffx-framegen` | `framegen_for_hwnd_swapchain_context_and_prepare` | fsr4 | shader, gpu | 300s |
| `ffx-framegen-hdr10` | `framegen_hdr10_for_hwnd_swapchain_context_and_prepare` | fsr4 | gpu | 300s |
| `ffx-fsr4` | `fsr4_context_and_synthetic_dispatch` | fsr4 | shader, gpu | 240s |
| `ffx-radiance-cache` | `radiance_cache_synthetic_context_contract_inference_readback` | fsr4 | shader, gpu | 300s |
| `ffx-radiance-cache-live` | `nrc_live_stages_a_to_d_and_provider_on_synthetic_scene` | fsr4 | gpu | 300s |
| `ffx-rayregen` | `ray_regeneration_synthetic_prepare_dispatch_readback` | fsr4 | shader, gpu | 240s |
| `ffx-rayregen-live` | `live_ray_regeneration_gbuffer_chain` | fsr4 | gpu | 300s |

### redstone-gpu

| id | test | requires | sets | timeout |
|---|---|---|---|---|
| `gpu-command-smoke` | `cmd::tests::command_smoke_probe_requires_a_lease` | - | shader, gpu | 120s |
| `gpu-resource-layer` | `descriptor::tests::resource_layer_probe_requires_a_lease` | - | shader, gpu | 120s |
| `gpu-device-fence` | `device::tests::device_creation_and_fence_probe_require_a_lease` | - | shader, gpu | 120s |
| `gpu-root-signature` | `pipeline::tests::root_signature_creation_requires_a_lease` | - | shader, gpu | 120s |
| `gpu-acceleration-structure` | `resource::tests::acceleration_structure_buffer_and_srv_probe_require_a_lease` | - | shader, gpu | 120s |
| `gpu-surface-swapchain` | `surface::tests::surface_creation_present_and_resize_require_a_lease` | - | shader, gpu | 180s |
| `gpu-draw-path-perf` | `lod_draw_shape_cpu_profile_and_image_are_clean` | - | gpu | 180s |
| `gpu-indirect-draw` | `indirect_draws_reach_the_offscreen_target` | - | gpu | 120s |
| `gpu-mip-attachment` | `mip_level_attachment_uses_the_level_viewport` | - | gpu | 120s |
| `gpu-parallel-bundle` | `parallel_descriptor_fence_executor_and_bundle_are_validation_clean` | - | gpu | 180s |
| `gpu-self-test-token` | `command_self_test_token_survives_an_out_of_band_submit` | - | gpu | 120s |

### redstone-native

| id | test | requires | sets | timeout |
|---|---|---|---|---|
| `native-session-dxr` | `state::tests::the_session_dxr_smoke_export_path_returns_a_pass_line` | dxc | shader, gpu | 120s |
| `native-rt-scene` | `state::tests::the_rt_scene_export_path_uploads_builds_and_clears` | dxc | gpu | 120s |
| `native-mask-pipeline` | `state::tests::the_mask_export_path_builds_the_authored_pipeline` | dxc | gpu | 120s |
| `native-radiance-pipelines` | `state::tests::the_radiance_and_reflection_export_path_creates_pipelines_and_stats` | dxc | gpu | 120s |
| `native-gbuffer-hand` | `state::tests::the_gbuffer_and_hand_export_paths_record_the_compute_passes` | dxc | gpu | 120s |
| `native-rayregen-smoke` | `state::tests::ray_regen_smoke_test_runs_on_the_session_device_and_releases_its_context` | fsr4 | gpu | 180s |
| `native-nrc-prewarm` | `state::tests::nrc_prewarm_ensure_bind_contract_and_shutdown_on_the_session_device` | fsr4 | gpu | 300s |
| `native-compute-dispatch` | `state::tests::the_compute_dispatch_writes_a_uav_and_reads_it_back` | - | gpu | 120s |
| `native-hdr-clear-present` | `state::tests::the_forced_hdr_null_source_clear_and_present_is_validation_clean` | - | gpu | 180s |
| `native-async-submit` | `state::tests::the_async_submitter_stress_offscreen_is_validation_clean` | - | gpu | 180s |
| `native-world-pass-blit` | `state::tests::a_world_pass_open_across_the_shared_capture_and_blit_is_validation_clean` | fsr4 | gpu | 240s |
| `native-hdr10-hud` | `state::tests::the_hdr10_present_callback_hud_arms_and_composes_in_pq` | fsr4 | gpu | 180s |
| `native-cas-sharpening` | `state::tests::cas_sharpening_increases_high_frequency_energy_on_the_sdr_present` | - | gpu | 180s |
| `native-hdr10-pq-cas` | `state::tests::the_hdr10_present_writes_the_pq_curve_and_cas_energy` | - | gpu | 180s |
| `native-fsr4-hdr10` | `state::tests::the_fsr4_world_output_is_pq_encoded_on_the_hdr10_swapchain` | fsr4 | gpu | 240s |
| `native-blit` | `state::tests::the_native_blit_path_upscales_a_synthetic_frame` | fsr4 | shader, gpu | 240s |
| `native-present-dump` | `state::tests::the_present_dump_round_trips_a_known_top_and_bottom_row` | - | gpu | 120s |
| `native-present-dump-hdr10` | `state::tests::the_present_dump_decodes_hdr10_pq_codes_back_to_sdr` | - | gpu | 120s |
| `native-framegen-live` | `state::tests::the_native_framegen_live_path_prepares_and_interpolates` | fsr4 | shader, gpu | 300s |
| `native-surface-restore` | `state::tests::the_surface_restores_its_own_swapchain_after_a_released_fi_attach` | fsr4 | gpu | 180s |
| `native-rayregen-live` | `state::tests::ray_regen_live_bridge_dispatches_and_reads_back_the_radiance_ring` | fsr4 | gpu | 240s |
| `native-p33-parallel` | `state::tests::the_p33_parallel_subsystem_initializes_and_replays_a_bundle` | - | shader, gpu | 180s |

### redstone-rt

| id | test | requires | sets | timeout |
|---|---|---|---|---|
| `rt-dxr-smoke` | `dxr_smoke_probe_requires_a_lease` | dxc | shader, gpu | 180s |
| `rt-gbuffer` | `gbuffer_guides_match_the_synthetic_depth_plane` | dxc | shader, gpu | 180s |
| `rt-gbuffer-material-table` | `the_material_table_overrides_the_estimated_albedo` | dxc | gpu | 180s |
| `rt-gbuffer-camera-independent` | `the_guides_do_not_depend_on_the_camera_world_position` | dxc | gpu | 180s |
| `rt-gbuffer-world-grid` | `the_material_grid_is_looked_up_in_world_coordinates` | dxc | gpu | 180s |
| `rt-hand-denoise` | `hand_denoise_reduces_penumbra_variance_and_resets` | dxc | shader, gpu | 180s |
| `rt-radiance-reflections` | `radiance_and_reflections_match_the_synthetic_scene` | dxc | shader, gpu | 240s |
| `rt-scene` | `rt_scene_build_probe_requires_a_lease` | dxc | shader, gpu | 120s |
| `rt-sun-mask` | `authored_mask_dispatch_matches_the_scene` | dxc | shader, gpu | 180s |
| `rt-sun-mask-probe` | `sun_mask_dispatch_probe_requires_a_lease` | dxc | gpu | 180s |

### Documented exclusions

| test | reason |
|---|---|
| `gpu::warning_820_is_a_creation_time_pairing_contract` | WARP/software-device debug-layer test; not the hardware lane |
| `gpu::the_command_context_clear_path_is_warning_free_and_pixel_identical` | Microsoft Basic Render Driver (software) test; not the hardware lane |
| `native::bridge_lock_and_handle_lookup_profile` | CPU-only profiling helper; a GPU lease would measure the wrong thing |
| `rt::dxc_compiles_the_smoke_library_to_a_dxil_container` | CPU-only DXC packaging check; creates no device |

## 4. Evidence

Per probe, under `factory/runs/<id>/`:

```text
gpu-probes/environment.json                 resolved cargo/DXC/FFX/debug-layer + expected ids
gpu-probes/<probe>/dll-diag.log             device/DRED evidence (file sink)
gpu-probes/<probe>/dll-diag-validation.log  validation sink for this probe only
logs/gpu_build.{stdout,stderr}.log
logs/gpu_probe_<probe>.{stdout,stderr}.log  cargo/libtest output
```

The report checks are `gpu.build`, `gpu.probe.<id>` (one per probe), `gpu.evidence`. A pass
detail carries the validation session/error/warning counts and the DRED state; a failure
carries the first policy violation, the panic/assertion line, or the timeout. `gpu.evidence`
aggregates `sessions`, `errors`, `corruption`, `warnings` and `dredArmed` across the suite.

## 5. Verification performed here (CPU only)

| Check | Result |
|---|---|
| `scripts/gpu-probes.ps1` parse | PowerShell parser: **PARSE OK** |
| `-Action env` path resolution | cargo 1.x, `vcvars64.bat`, `dxc.exe` (`default-workspace/tools/dxc/bin/x64`), signed AMD DLL dir (`DX12-26.4-factory/.minecraft/dx12mod`) all resolved |
| `-Action build` (`cargo test --workspace --no-run`) | **exit 0**, `GPU-PROBES BUILD: PASS`, 30 test executables built |
| `-Action list` (`cargo test --workspace -- --ignored --list`) | **exit 0**; all **51/51** manifest test paths present in cargo's listing (58 listed names total) |
| `python -m unittest discover -s factory/tests` | **31 tests OK** (4 new: manifest drift, tier wiring, runner classifier/evidence, end-to-end tier dry run with a fake cargo process) |
| `python factory/cli.py check-static --json` | **19/19 pass**, `static.gpu_probes` reports 51 probes / 21 shader / 4 exclusions / 0 unclassified |
| GPU probe execution | **not run** (instruction: no GPU) |
| Minecraft client | **not launched** (0 client work) |

The classifier tests use a synthetic cargo result plus synthetic `dll-diag*.log` files, so
they exercise the real timeout/fail/pass/skip/validation/DRED branches without touching a
device. They do **not** prove a real probe passes on this host.

## 6. Remaining gaps

1. **No real GPU execution in this session.** The first `--tier gpu` run on the RX 9070 XT
   is the execution evidence; until it lands, this lane is contract-verified only.
2. **Debug layer is required.** Without `d3d12sdklayers.dll` the `gpu.build` step fails with
   an explicit capability error instead of silently producing a "CPU-only" pass. The
   Windows optional capability `Tools.Graphics.DirectX` is the fix.
3. **DXC and signed DLLs are dependencies.** RT probes need `dxc.exe`/`dxcompiler.dll`;
   FSR4/RR/FG/NRC probes need the five signed AMD DLLs. Missing dependencies are reported
   as skips with the exact missing file list, and `gpu.evidence` still fails if nothing
   executed — but the report will show skips, not a green FFX lane.
4. **No PIX/RGP capture of the Rust probes.** PIX capture remains the C++ `shader` sensor
   (and is report-only there). The Rust lane captures sinks and cargo output only.
5. **DRED evidence is the armed line + no `DEVICE LOST`, not a breadcrumb dump.** The probes
   themselves assert `breadcrumbs.is_empty()`/`page_fault=None`; the factory gate trusts the
   probe result plus the sink lines. A full DRED breadcrumb artifact would need a probe
   format change.
6. **Off-band runner death.** If the detached factory runner is killed between acquiring the
   lease and the probe timeout, the cargo/test child can outlive it until its own timeout.
   The lease goes stale after 30 s, so a new run may start while a dead runner's child is
   still finishing. A Windows job object per probe is the robust fix; not implemented here.
7. **`shader` still carries the C++ oracle lane on this line.** That is deliberate: this
   branch is pre-W7, so `shader.dx12host`/`pix_capture`/`sun_cone` remain. At the W7 merge,
   those steps are deleted by W7 and the Rust steps are the surviving GPU lane; do not
   resolve the `factory/cli.py` conflict by dropping them.
8. **The `gpu` tier is not a client/visual gate.** It exercises the synthetic offscreen
   probes; it does not replace `gfx`/`core` scene, mask, save-guard or in-world evidence.

## 7. Merge note (W7)

This branch (`swarm/gpu-sensor`, based on `b9d4f76`) adds:

- `factory/gpu-probes.json` (new)
- `scripts/gpu-probes.ps1` (new)
- `factory/cli.py` (additive GPU tier/runner; conflicts with W7's `factory/cli.py` rewrite)
- `factory/policy.json`, `factory/README.md`, `factory/tests/test_cli.py`,
  `.dsh/skills/redstone-factory/SKILL.md`, `AGENTS.md` (tier docs)
- this document

The W7 resolution must keep W7's `factory/cli.py` C++-removal edits **and** these additive
GPU-runner functions, plus `scripts/gpu-probes.ps1` and `factory/gpu-probes.json`. After the
merge, `run start --tier shader` is no longer CPU-only: it runs the 21-probe Rust subset,
and `run start --tier gpu` runs all 51.
