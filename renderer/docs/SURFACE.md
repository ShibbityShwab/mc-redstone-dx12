# SURFACE.md — W2 DXGI swapchain / surface layer

Status: **W2 deliverable** (swapchain creation, HDR/SDR format decision, acquire/present state
machine, resize and device-lost propagation). Implementation:
`renderer/crates/gpu/src/{swapchain,surface}.rs`; module wiring in
`renderer/crates/gpu/src/lib.rs`. Contract sources:
`renderer/docs/PORTING-MANIFEST-core.md` S1/S4/H1 and §2, `renderer/docs/PORTING-MANIFEST.md`
R1, `docs/STATUS.md`, and the frozen oracle
`native/src/dx12_surface.cpp` L48–977 / L1769–1879, `native/src/dx12_hdr.cpp/.h`,
`native/src/dx12_device.h` L832–940 (tag `cpp-reference-2026-12-13`).

This layer **creates the swapchain, its back buffers and their RTVs, and presents**. It records
no render passes, loads no shaders, and submits no command lists. The HUD/blit/present-hook
handoff is a documented contract (§8.1), not code in this layer.

## 0. Summary

| # | Rust item | Oracle | Invariant the type enforces | Acceptance test(s) |
|---|---|---|---|---|
| 1 | `PresentMode`, `PresentParams`, `supported_present_modes` | `surfacePresentModes` `:511-514`; `presentSurfaceInternal` `:1769-1824`; **26.4 contract override**: Mojang `D3D12GpuSurface` (see `docs/SURFACE-DXGI-26.4-2026-12-14.md`) | Java ordinals `{IMMEDIATE=0, MAILBOX=1, FIFO=2, FIFO_RELAXED=3}`; advertised `{0,1,2}` with `ALLOW_TEARING` and `{1,2}` without; `IMMEDIATE -> Present(0, ALLOW_TEARING iff created with it)`, `MAILBOX -> Present(1, DXGI_PRESENT_DO_NOT_WAIT)`, `FIFO -> Present(1,0)`, `FIFO_RELAXED` never advertised | `present_modes_match_the_26_4_dxgi_contract`, `present_params_match_the_26_4_dxgi_present_table`, `mailbox_still_drawing_is_a_skipped_frame_not_a_surface_failure` |
| 2 | `SwapChainTier`, `SWAP_CHAIN_TIERS` | tier table `:185-188` | order `FLIP_DISCARD+TEARING` → `FLIP_DISCARD` → `FLIP_SEQUENTIAL`; tearing is only present on tier 0 | `tier_table_matches_the_oracle_order_and_flags`, `swapchain_desc_matches_the_oracle_creation_rules` |
| 3 | `SwapChainFormat` | `kHdrSwapChainFormat`/colour-space constants `dx12_hdr.h:43-48` | R8G8B8A8_UNORM = 28 + colour space 0, or R10G10B10A2_UNORM = 24 + colour space 12; both 4 B/texel | `swapchain_formats_pin_the_oracle_dxgi_and_color_space_values` |
| 4 | `HdrConfig`, `HdrMode`, `choose_format`, `HdrFormatCache` | `hdrSetConfig` `:179-205`, `pickOutput` `:97-171`, `hdrChooseSwapChainFormat` `:222-285` | off/auto/force table; `hdr=0` never probes; auto + SDR output stays SDR; force uses HDR10 even on an SDR output; 2 s per-HWND cache; paper white clamped `80..=2000`; env overrides mimic `wcstol` | `hdr_config_resolves_the_oracle_environment_overrides`, `hdr_decision_*`, `hdr_format_cache_has_the_oracle_ttl_and_window_identity`, `paper_white_clamps_like_the_oracle` |
| 5 | `SwapChain::create` (+ `create_with_reuse`) | `createSwapChainForWindow` `:182-309`, `createSurface` `:314-509` | 3 tiers × 3 passes with a message pump between passes, then `CreateSwapChainForComposition` + DirectComposition; composition object reused across recreates | `composition_desc_matches_the_oracle_composition_rules` + the lease-gated probe (§9) |
| 6 | `apply_color_space` (private) | `hdrApplyColorSpace` `:287-320` | `CheckColorSpaceSupport` must have the `PRESENT` bit, then `SetColorSpace1`; rejected HDR → one SDR recreate; rejected SDR → continue | lease-gated probe + log contract (§7) |
| 7 | `SwapChainError` | `hrText` + failure returns | HRESULT preserved/no panic; `is_device_lost` classifies removed/hung/reset | `swapchain::tests::present_hr_classification_matches_the_oracle`, `surface_errors_classify_device_lost_through_every_wrapper` |
| 8 | `SurfaceState` | manifest §2 (`Idle \| Acquired(idx) \| Presented` instead of `currentImageIndex = -1`) | Created → Idle → Acquired(idx) → Presented; double acquire rejected; present without acquire is the oracle's legal empty flip; Lost/Closed reject acquire/present/resize | `acquire_present_cycle_*`, `double_acquire_*`, `present_without_acquire_is_a_legal_empty_flip`, `resize_from_acquired_*`, `lost_and_closed_states_*` |
| 9 | `BufferFences` | `surfaceFences` (`dx12_device.cpp:2813-2824`) and `surfacePresentFences` (`:7241-7246`, `dx12_surface.cpp:1843-1862`) | per-buffer submit/present values, 0 sentinel, out-of-range rejected, `max_present()` for teardown | `buffer_fences_rotate_submit_and_present_values_per_buffer`, `buffer_fences_reject_out_of_range_indices` |
| 10 | `Surface::configure`, `configure_action`, `release_back_buffers` | `configureSurface` `:516-885` | 0-size skipped; width-unchanged >2× height rejected; unchanged size no-op; **all old back-buffer resources released before `ResizeBuffers`** (else `0x887A0001` on every retry); ResizeBuffers retried 2/4/…/512 ms ×10; format change or exhaustion recreates; size updated only on success | `resize_guards_match_the_oracle`, `configure_action_uses_resizebuffers_for_the_normal_size_change`, `releasing_back_buffers_drops_every_resource_before_a_resize`, `format_change_forces_a_swapchain_recreate` + lease-gated probe (`resized=true, recreated=false`) |
| 11 | `Surface::acquire` / `present` / `note_submitted` / `note_presented` / `teardown` / `Drop` | `acquireSurfaceImpl` `:887-951`, `presentSurfaceInternal` `:1769-1824`, `destroySurface` `:1834-1872` | back-buffer fence wait only when the GPU is behind; `present` records a surface present fence; configure/teardown/`Drop` signal+wait the queue **before** releasing back buffers; `Occluded`/`ModeChanged` set `suboptimal`; device loss is `SurfaceError::DeviceLost` | `present_status_classification_carries_the_dxgi_status_codes`, `back_buffer_release_is_gated_on_a_completed_queue_drain`, `surface_errors_*` + lease-gated probe (no ERROR 921) |
| 12 | `Surface::back_buffer_handle`, `rtv_handle`, `acquired_back_buffer` | `getBackBufferHandle` `:962-968`, `allocRtvHandle` `dx12_device.cpp:1498` | handle is 0 unless a back buffer is acquired; RTVs are persistent per back buffer | lease-gated probe |

`cargo test -p redstone-gpu` → **159 passed, 3 ignored**. The 35 new CPU tests are the
`swapchain::tests::*` (19) and `surface::tests::*` (16) names above; the ignored tests are the two
pre-existing device/resource probes plus `surface_creation_present_and_resize_require_a_lease`.

> **26.4 contract update (2026-12-14, `swarm/mc-surface`).** The advertised list and present table
> were corrected against the 26.4 client jar. The C++ oracle's `{0,2,3}` list was a pre-contract
> reading: Mojang's DXGI surface advertises `IMMEDIATE` only with tearing, includes `MAILBOX`, and
> rejects `FIFO_RELAXED`. The Rust product now implements that contract end-to-end
> (`MAILBOX -> Present(1, DO_NOT_WAIT)` with `DXGI_ERROR_WAS_STILL_DRAWING` classified as
> `PresentStatus::Skipped`). The frozen C++ oracle still reports `{0,2,3}`; the Java adapter
> filters it to the contract at the boundary. See `docs/SURFACE-DXGI-26.4-2026-12-14.md`.

## 1. Module map

```text
swapchain ──▶ error, redstone-diag (evidence)
   │            pure policy: PresentMode/SwapChainFormat/HdrConfig/decision/cache
   │            GPU: CreateSwapChainForHwnd / ForComposition / SetColorSpace1 / ResizeBuffers
   ▼
surface   ──▶ swapchain, device (raw adapter/queue/fence, report_device_lost),
              heap (persistent RTV heap), fence (DEFAULT_WAIT_TIMEOUT), error
```

There is no cycle: `swapchain` is independent of the command/resource layer; `surface` owns the
HWND-bound state and the acquire/present machine. `lib.rs` re-exports the public surface. The
manifest's `gpu/swapchain.rs` (creation/tier table/DComp) and `gpu/surface.rs`
(configure/acquire/present/teardown) map exactly to these two modules.

## 2. API map

| Item | Module | Purpose |
|---|---|---|
| `PresentMode`, `PresentParams`, `PRESENT_ALLOW_TEARING` | `swapchain` | Java present-mode ordinals, advertise list, `Present` arguments |
| `SwapChainTier`, `SWAP_CHAIN_TIERS`, `SwapChainFormat` | `swapchain` | tier policy and the two format/colour-space pairs |
| `HdrMode`, `HdrConfig`, `HdrOutput`, `HdrDecision`, `HdrClock`, `HdrFormatCache` | `swapchain` | HDR config resolution, display probe data, format decision, 2 s cache |
| `choose_format`, `is_hdr_color_space`, `color_space_name`, `detect_output` | `swapchain` | pure decision table + the `IDXGIOutput6` probe |
| `SwapChainConfig`, `SwapChain`, `SwapChainError` | `swapchain` | swapchain creation/resize/present/composition |
| `SurfaceConfig`, `Surface`, `SurfaceError`, `SurfaceState` | `surface` | HWND-bound surface lifecycle |
| `Acquired`, `BufferFences`, `ConfigureOutcome`, `PresentStatus`, `PresentOutcome` | `surface` | acquire handle, fence tables, configure/present results |
| `Surface::capture_presented_index` | `surface` | queue+present-fence ordering and the presented back-buffer index for a capture (§5.2) |
| `ConfigureAction`, `configure_action`, `resize_decision`, `present_params`, `supported_present_modes` | `surface` | pure configure/resize/present policy exposed for the JNI boundary |

JNI mapping (the exports stay in `redstone-native`; this layer owns the behaviour):

| Java native | Rust |
|---|---|
| `dx12CreateSurface(hwnd)` | `Surface::create(&Device, SurfaceConfig)` |
| `dx12ConfigureSurface(handle, w, h, mode)` | `Surface::configure(&Device, w, h, PresentMode)` |
| `dx12AcquireSurface(handle)` | `Surface::acquire(&Device, timeout)` (drop the guard) |
| `dx12PresentSurface(handle)` | `Surface::present(&Device, surface.vsync())` |
| `dx12SurfacePresentModes()` | `supported_present_modes(allow_tearing)` → `[0,1,2]` / `[1,2]` (newest surface) |
| `dx12IsSurfaceSuboptimal(handle)` | `Surface::is_suboptimal()` |
| `dx12GetBackBufferHandle(handle)` | `Surface::back_buffer_handle()` |
| `dx12DumpSurfaceToPpm(handle, path)` | `Surface::capture_presented_index` + the native `surface_raw` copy and `surface_dump::write_ppm` (§5.2, `JNI-BRIDGE.md` §17) |
| `dx12SetHdrConfig(mode, nits)` | `HdrConfig::resolve(...)` + `Surface::set_hdr_config` (format applies on next `configure`) |
| `dx12DestroySurface(handle)` | `Surface::teardown(&Device, timeout)` then drop |
| `dx12AcquireSurfaceForFrameGen` (W5) | `Surface::acquire` (the fence wait is already only-on-reuse) |
| `dx12DestroySurfaceNoWaitIdle` (W6) | `teardown` with `Some(0 ms)` or a W6 wrapper; deferred |
| `dx12GetHdrStatus` (W2 integration) | not implemented here; the decision note is logged and `HdrDecision::output` carries the probe data (§10) |
| `dx12GetActiveColorTextureHandle` (W3) | pass-layer: first active colour attachment, not surface state |

## 3. Swapchain creation

### 3.1 Description

`swap_chain_desc(width, height, format, buffer_count, tier)` is the single place that builds
`DXGI_SWAP_CHAIN_DESC1` for the HWND path, so every tier shares the same rules:

| Field | Value | Why |
|---|---|---|
| `Width`/`Height` | `max(1, requested)` | a 0 dimension is invalid for the swapchain |
| `Format` | `SwapChainFormat::dxgi()` | 28 or 24 |
| `SampleDesc` | `Count = 1`, `Quality = 0` | flip model requires 1 sample |
| `BufferUsage` | `DXGI_USAGE_RENDER_TARGET_OUTPUT` | D3D12 back-buffer binding |
| `BufferCount` | `SURFACE_BUFFER_COUNT` = 4 | §3.2 |
| `Scaling` | `DXGI_SCALING_STRETCH` | oracle `:203` |
| `AlphaMode` | `UNSPECIFIED` (HWND), `PREMULTIPLIED` (composition) | composition rejects `UNSPECIFIED` |
| `SwapEffect`/`Flags` | tier pair | §3.3 |

The composition description (`composition_desc`) is `FLIP_SEQUENTIAL`, `PREMULTIPLIED`, no
tearing — the only combination DirectComposition accepts.

### 3.2 Back-buffer count

`SURFACE_BUFFER_COUNT = 4` reproduces `kSurfaceBufferCount` (`dx12_device.h:839`). The manifest
requires 4 because AMD Frame Generation presents up to four frames per rendered frame; a
smaller ring makes `Present` wait for a free buffer. The legal flip-model range is **2..=16**
(`MIN_FLIP_BUFFER_COUNT`/`MAX_FLIP_BUFFER_COUNT`); `SwapChainConfig::validate` rejects anything
else with `SwapChainError::BufferCount` before `CreateSwapChainForHwnd` sees it.

`SwapChain::buffer_count()` re-reads `GetDesc1` and clamps to 16, because a wrapper (W5 Frame
Generation) can report a different count than the creation request — the oracle does the same
(`:853-863`). `resize_buffers` still passes the creation count, matching the oracle's
`ResizeBuffers(kSurfaceBufferCount, …)`.

### 3.3 Tier fallback

```text
pass 0..3:  for tier in [FLIP_DISCARD+ALLOW_TEARING, FLIP_DISCARD, FLIP_SEQUENTIAL]
                CreateSwapChainForHwnd
            (between passes) log + pump the window message queue for pass*60 ms
all denied:  CreateSwapChainForComposition + DirectComposition
```

* `allow_tearing` is set only for the tier that carries `DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING`.
* `E_ACCESSDENIED` (`0x80004005`) is the known transient failure (oracle Issue #11); the
  message pump is what makes the retry succeed on the oracle. Retry passes log
  `createSwapChainForWindow: all HWND tiers failed …`.
* The composition fallback builds `IDCompositionDevice`/`IDCompositionTarget`/
  `IDCompositionVisual` and binds the swapchain with `SetContent` + `Commit`. The composition
  object is **reused** across recreates: a second `CreateTargetForHwnd` for the same HWND
  returns `DCOMPOSITION_ERROR_WINDOW_ALREADY_COMPOSED` (oracle `:246-255`). The unbind
  (`SetContent(nullptr)`) happens before `ResizeBuffers`, a recreate, or release.
* Composition never has tearing and never uses FIFO_RELAXED; `present` still works.

The swapchain is required to expose `IDXGISwapChain3` (`NotSwapChain3` otherwise), because
`GetCurrentBackBufferIndex`, `SetColorSpace1` and `ResizeBuffers` live there.

## 4. HDR/SDR contract

### 4.1 Formats and colour spaces

| Pair | DXGI format | Colour space | Transfer / primaries |
|---|---|---|---|
| `SwapChainFormat::Sdr` | `R8G8B8A8_UNORM` (28) | `DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709` = 0 | sRGB / Rec.709 |
| `SwapChainFormat::Hdr10` | `R10G10B10A2_UNORM` (24) | `DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020` = 12 | PQ (ST 2084) / Rec.2020 |

Both are 4 B/texel; the oracle's readback/pitch math relies on that (`:1914-1919`). The world
pipeline is still SDR-authored; HDR10 only changes the presentation transfer function, with
paper white as the absolute-luminance anchor (see `dx12_hdr.h` scope comment).

### 4.2 Decision table (`choose_format`)

| Input | Format | Note (logged verbatim after `[dx12-hdr] `) |
|---|---|---|
| `hdr=0` | SDR | `hdr=0 (SDR swapchain)` |
| no HWND | SDR | `no window: SDR swapchain` |
| `hdr=auto`, probe failed | SDR | `hdr=1 but display detection failed (<reason>); staying SDR` |
| `hdr=auto`, output SDR | SDR | `hdr=auto: output colourSpace=<n> (<name>) is SDR (Windows HDR off); staying SDR. peak=<n> nits -> enable HDR in Windows or set hdr=2` |
| `hdr=auto`, output HDR | HDR10 | `hdr=auto: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace=<n> <name>, peak=<n> nits, paperWhite=<n> nits)` |
| `hdr=force` (any output) | HDR10 | `hdr=force: HDR10 swapchain …` (same shape) |

`is_hdr_color_space` accepts the oracle's set `{1, 12, 13, 14, 16, 25}` (scRGB P709, HDR10,
YCbCr/RGB studio G2084, YCbCr studio top-left, scRGB P2020); everything else is SDR. The
output is chosen by `detect_output` with the oracle's scoring: window centre inside the output
rect wins, else the largest overlap area, else (no window) the primary attached output.

Config resolution (`HdrConfig::resolve`):
`DX12_HDR` overrides the Java mode (`1`/`2` keep their meaning, anything else is off, like
`wcstol` returning 0 for garbage); `DX12_HDR_PAPER_WHITE` overrides paper white only when > 0;
paper white is clamped to `80..=2000` (default 203).

### 4.3 Colour-space acceptance

`apply_color_space` runs `CheckColorSpaceSupport` and requires
`DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT`; then `SetColorSpace1`. On success it logs
`[dx12-hdr] swapchain colour space set to <n> (<name>), support=0x<hex>`.

* Requested HDR10 but the flag is missing or `SetColorSpace1` fails → log
  `[dx12-hdr] HDR colour space rejected (<error>); recreating SDR swapchain`, release the
  created swapchain (unbinding composition first), and create a fresh **SDR** swapchain. A
  10-bit buffer with an SDR transfer function looks darker than plain SDR, which is worse than
  falling back.
* Requested SDR and the colour space cannot be set → log
  `[dx12-hdr] SDR colour space not set (<error>); continuing (pre-HDR behaviour)` and continue
  with SDR (the oracle never set it before HDR existed).

### 4.4 Restart requirement

The format and colour space are **immutable per swapchain**. A change (user toggles Windows
HDR; `hdr=` changes between runs; a display moves to another output) cannot be applied in
place: `Surface::configure` re-runs the decision (2 s cache), sees
`want_format != self.format`, logs
`[dx12-hdr] surface format change <old> -> <new> (hdr=<0|1>): recreating swapchain`, and
recreates the swapchain. `Surface::set_hdr_config` invalidates the decision cache so a config
push is not masked by the TTL. In practice a format change costs a full swapchain recreate
(and, if the game held an acquired buffer, one release present first) — this is the documented
restart requirement, inherited verbatim from the oracle.

## 5. Acquire / present state machine

```text
              create
                │
                ▼
             Created ──configure──▶ Resizing ──ok──▶ Idle
                                    ▲                 │ acquire
                                    │                 ▼
                                 configure       Acquired(idx)
                                    │                 │ present
                                    │                 ▼
                                    └──────────── Presented
                                                     │ acquire
                                                     ▼
                                                  Acquired(idx)

any live state ──fatal resize / GetBuffer / present device loss──▶ Lost
any state except Closed ──teardown──▶ Closed
```

* `acquire` is legal from `Idle` and `Presented`; `Acquired → acquire` is
  `SurfaceError::WrongState` (the oracle would silently hand back the same buffer and two
  frames would write it).
* `present` is legal from `Acquired`, and also from `Idle`/`Presented` as the oracle's legal
  **empty flip** (Java presents even after a failed deferred acquire; `Present` releases the
  oldest buffer). `Created` is `NotConfigured`, `Resizing`/`Lost`/`Closed` are `WrongState`.
* `configure` while `Acquired` performs the oracle's release: `Present(0, 0)` with the index
  logged as `configureSurface: releasing acquired backbuffer idx=<n> before ResizeBuffers`,
  then `Resizing`.
* `acquire` returns `Acquired<'_>`, which borrows the `ID3D12Resource`; the borrow ends before
  `present(&mut self)`, so a frame cannot present a buffer it has not acquired and cannot
  acquire twice without presenting.
* The per-buffer submit fence is waited **only if** `fences.submit_value(idx) > completed`.
  Normal 3/4-deep flip-model operation never waits; the log line is
  `acquireSurface: wait fence idx=<n> needed=<v> cv=<v>`.

`present(vsync)` (the 26.4 DXGI table lives in `PresentMode::present_params`):

| `vsync` | configured mode | `sync_interval` | `flags` |
|---|---|---|---|
| `true` | `FIFO` | 1 | 0 |
| `true` | `MAILBOX` | 1 | `DXGI_PRESENT_DO_NOT_WAIT` |
| `true` | `FIFO_RELAXED` | 1 | 0 (never advertised; not part of the DXGI contract) |
| `false` | any (explicit immediate override) | 0 | `DXGI_PRESENT_ALLOW_TEARING` iff the swapchain has it, else 0 |

`Surface::vsync()` is `present_mode != IMMEDIATE`; W5 passes `false` for interpolated frames.
`Present` returns a raw HRESULT because `DXGI_STATUS_OCCLUDED`/`MODE_CHANGED` are **success**
codes: `Presented` clears `suboptimal`; `Occluded`/`ModeChanged` set it and log; a non-device-lost
failure sets it and reports `PresentStatus::Failed(hr)` (the oracle logged and continued);
`DXGI_ERROR_WAS_STILL_DRAWING` from `DO_NOT_WAIT` is `PresentStatus::Skipped` (mailbox dropped the
frame; not a failure, not suboptimal); device loss is `SurfaceError::DeviceLost` with the DRED
report.

### 5.1 Per-back-buffer fences

`BufferFences` replaces the oracle's `surfaceFences`/`surfacePresentFences` vectors:

| Method | Oracle | Contract |
|---|---|---|
| `record_submit(index, value)` | `submitCommandList` writes `surfaceFences[idx] = queueFenceValue` | called by W2 `cmd` after `ExecuteCommandLists` + `Signal` (`Surface::note_submitted`) |
| `submit_value(index)` | read in `acquireSurfaceImpl` | 0 means "nothing submitted yet"; never waits for 0 |
| `record_present(index, value)` | async presenter writes `surfacePresentFences` | `present` records one automatically; W6's async presenter can call `note_presented(&Device)` after an external Present |
| `max_present()` | `destroySurface` waits the max | `configure`/`teardown` wait it before releasing |
| `reset(count)` | `resize`/recreate resets the vectors | called when back buffers are rebuilt |

The present fence is **surface-owned** (`Surface::gpu_fence`, created on the device queue), not
the command layer's device fence: `present` signals it on the render queue after every
`Present` and records the value for the released index. This keeps the values waitable from
`teardown`/`Drop` without a `Device` reference and prevents mixing values from two different
fences. `teardown` first performs a real queue drain (signal a fresh surface-fence value and
wait it), then waits `max_present()`, matching `destroySurface`'s ordering.

### 5.2 Presented-frame capture (`capture_presented_index`)

The W5 capture (`dx12DumpSurfaceToPpm`, `JNI-BRIDGE.md` §17) must read the buffer the display
actually showed, at the swapchain size and top-down. `Surface::capture_presented_index` is the one
ordering/index helper the dump and `dx12ReadbackSurfacePixels` share:

| Step | What it guarantees |
|---|---|
| state check | `Closed`/`Lost` are `WrongState`; zero back buffers is `NotConfigured` |
| `drain_gpu` | signals a fresh surface-fence value on the render queue and waits it: ordered after every prior submit **and** `Present` (the oracle's `deviceWaitIdle`) |
| `wait_present_fences` | waits `max_present()`, the display-controller values `present` recorded for each released buffer |
| index | acquired (`currentImageIndex`) -> last presented -> last blit -> `GetCurrentBackBufferIndex`; an out-of-range index is `BackBufferIndex` |

Both waits use the surface-owned fence, never the command layer's device fence, so a capture cannot
perturb Java's `dx12GetFenceValue()+1` token stream. The native bridge then copies the whole back
buffer into a READBACK buffer with a one-shot list (5 s fence bound), folds that fence value into
`CommandSync` and maps it; the PPM writer in `crates/native/src/surface_dump.rs` emits row 0 = the
top row with no vertical flip.

Measured 2026-12-14 on a synthetic 1280x720 SDR surface:
`dumpSurfaceToPpm ok ... 1280x720 fmt=28 hdrDecoded=0 paperWhite=203 bytes=2764816 rowOrder=top-down`,
validation error/corruption 0; the probe asserts row 0 red / row 719 blue (a flip swaps them) and
TL red / BL blue from the 3x3 packed-int readback of the same presented buffer.
The forced-HDR10 probe (`the_present_dump_decodes_hdr10_pq_codes_back_to_sdr`) writes
`fmt=24 hdrDecoded=1 paperWhite=203` and asserts the PPM's centre is the source's 128 grey after the
PQ round trip, also with validation error/corruption 0.

```powershell
python factory/cli.py lease acquire --kind gpu --owner w5-capture --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path
$env:DX12_DEBUG_LAYER = "1"
cmd /d /c "call `"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && cd /d renderer && cargo test -p redstone-native --lib the_present_dump_round_trips -- --ignored --nocapture"
cmd /d /c "call `"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" && cd /d renderer && cargo test -p redstone-native --lib the_present_dump_decodes_hdr10 -- --ignored --nocapture"
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

Run one GPU probe per `cargo test` invocation: the bridge/session is process-global, so two probes
selected together run in parallel threads and fight over the HDR config (`--test-threads=1` also
works).

The pure formatting/orientation rules have GPU-free tests in
`crates/native/src/surface_dump.rs` (`cargo test -p redstone-native --lib -- surface_dump`), including
the HDR10 PQ→SDR reference decode and the atomic-write replacement.

## 6. Resize and device loss

### 6.1 `WM_SIZE` guards

`resize_decision(width, height, current_w, current_h)`:

| Input | Result | Oracle |
|---|---|---|
| width or height 0 | `ZeroSize` — keep old size, only update present mode | `:523-530` |
| width unchanged and height > 2 × old height | `InvalidHeight` — keep old size, log rejection | `:531-540` |
| otherwise | `Proceed` | |

`Proceed` with unchanged size and format logs `configureSurface: size unchanged <w>x<h>, skip
ResizeBuffers` and returns `ConfigureOutcome::Unchanged` without touching the swapchain.

### 6.2 Resize sequence

1. If a buffer is acquired, release it with `Present(0, 0)`.
2. Unbind the composition visual (DComp holds back-buffer references).
3. **Drain the queue**: `drain_gpu` signals a fresh value on the surface-owned fence on the
   render queue and waits it (1 s bound, `DEFAULT_WAIT_TIMEOUT`). This is the oracle's
   `deviceWaitIdle` shape. `Device::wait_idle` alone is not enough: it only waits values the
   command layer already handed out, so before the first submit it returns immediately and does
   not order against a Present.
4. Wait every recorded present fence (`wait_present_fences`), then **drop every old back-buffer
   reference** (`release_back_buffers`, which clears the `ID3D12Resource` COM references and
   resets the fence tables) before touching the swapchain. This is the oracle's
   `s->backBuffers.clear(); s->rtvHandles.clear()` (`dx12_surface.cpp:599-606`) plus its
   `surfacePresentFences` wait (`:1843-1862`).

   Two real leased-probe failures are pinned by this order: without the release, `ResizeBuffers`
   returned `DXGI_ERROR_INVALID_CALL` (`0x887A0001`) on all 10 retries; releasing before the
   queue drain then made the validation layer report **ERROR 921**
   (`ID3D12Resource3::<final-release>: CORRUPTION: … referenced by GPU operations in-flight on
   Command Queue`). The release helper takes a `DrainedQueue` token that only the drain produces,
   so the "release without drain" order is not expressible in the API.
5. `ResizeBuffers(count, w, h, actual_format, actual_flags)` — up to 10 attempts; waits
   `2, 4, 8, 16, 32, 64, 128, 256, 512 ms`; only `DXGI_ERROR_INVALID_CALL` and
   `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE` are retried.
6. On exhaustion, or immediately on a format change, recreate the swapchain: release the old
   one (so `CreateSwapChainForHwnd` does not return `E_ACCESSDENIED`), create a new one through
   the same three-tier + DirectComposition strategy, and rebind composition content.
7. Rebind the composition content.
8. Update `width`/`height` **only on success** (a failed resize keeps the old size so the next
   `WM_SIZE` is not compared against a wrong value).
9. Re-fetch every back buffer (`GetBuffer`) and re-create the persistent RTVs
   (`CreateRenderTargetView(bb, nullptr, rtv)`), reset the fence tables, bump `generation`, log
   `configureSurface: registered active surface=<ptr> bbCount=<n>`.

`ResizeBuffers` uses `ALLOW_TEARING` **only when the created swapchain has it**. The oracle
always passed the flag on the HWND path; a swapchain created by the non-tearing tier would then
fail `ResizeBuffers` and force an unnecessary recreate. This is the only intentional behavioural
difference in creation/resize.

### 6.3 Device loss

Every GPU entry point maps a removed/hung/reset HRESULT through `Device::report_device_lost`
(`DEVICE.md` §5) and returns `SurfaceError::DeviceLost { site, hr, report }`:

| Site | Trigger |
|---|---|
| `createSurface` | swapchain creation/factory failure with a device-lost HRESULT |
| `surface drain` | the surface fence signal/wait before a resize or teardown fails |
| `surface present fence` | a recorded present-fence wait fails |
| `configureSurface: ResizeBuffers` | `ResizeBuffers` device-lost HRESULT (not retried) |
| `configureSurface: GetBuffer` | `GetBuffer` device-lost HRESULT |
| `acquireSurface` | the per-buffer fence wait (`DeviceLost` is unwrapped from `GpuError`) |
| `presentSurface` | a device-lost `Present` HRESULT |

A lost surface marks `SurfaceState::Lost`; only `teardown` and `Drop` remain legal. A non-lost
`Present` failure does not lose the surface (the oracle only set `suboptimal`).

## 7. Log contract

The lines the harness greps, reproduced verbatim (through `redstone-diag`'s file sink — native
`fprintf(stderr)` never reaches Minecraft's log):

```text
[dx12-hdr] config: mode=1 (auto) paperWhite=203 nits
[dx12-hdr] hdr=auto: HDR10 swapchain R10G10B10A2 PQ/P2020 (colourSpace=12 RGB_FULL_G2084_NONE_P2020 (HDR10/PQ), peak=1000 nits, paperWhite=203 nits)
[dx12] swapchain OK (tier=FLIP_DISCARD+TEARING pass=0 fmt=24 hdr=1)
[dx12-hdr] swapchain colour space set to 12 (PQ/P2020 HDR10), support=0x1
[dx12-hdr] surface created: fmt=24 hdr=1 (R10G10B10A2 PQ/P2020) bbCount=4
[dx12-hdr] surface format change 24 -> 28 (hdr=0): recreating swapchain
[dx12-hdr] HDR colour space rejected (colour space 12 not presentable (support=0x0)); recreating SDR swapchain
[dx12-hdr] SDR colour space not set (SetColorSpace1(space=0) hr=0x...); continuing (pre-HDR behaviour)
configureSurface: rejecting invalid height 1048 (current 480), keeping old
configureSurface: size unchanged 1280x720, skip ResizeBuffers
configureSurface: idle ok, ResizeBuffers 1280x720 mode=2
configureSurface: releasing acquired backbuffer idx=2 before ResizeBuffers
configureSurface: ResizeBuffers ok (retry=0)
configureSurface: ResizeBuffers failed HRESULT 0x887A0022 (retry=0)
configureSurface: ResizeBuffers FAILED after 10 retries, falling back to recreate
configureSurface: recreated swapchain 1280x720 (composition=0 fmt=28 hdr=0)
configureSurface: registered active surface=0x… bbCount=4
acquireSurface: wait fence idx=1 needed=42 cv=39
presentSurface: OCCLUDED (window fully occluded) -> suboptimal
presentSurface: MODE_CHANGED -> suboptimal
presentSurface: FAILED HRESULT 0x887A0001
destroySurface: enter surface=0x…
destroySurface: done surface=0x…
[dx12-hud] overlay set tex=0x… size=1280x720 (native GUI target)
[dx12-hud] composite ok #1: hud=1280x720 backbuf=1280x720 world=direct blend=premult-alpha path=scaled
```

The oracle's `[dx12] swapchain tier <label> failed hr=… (pass=…)`,
`createSwapChainForWindow: all HWND tiers failed …`, and
`[dx12] composition swapchain OK (…x… fmt=… hdr=…)` lines are also emitted. The oracle's raw
`fprintf(stderr)` step-by-step diagnostics (`[dx12] createSurface: step=…`, `PreSwapInfoQueue`,
window-class dump, per-30-frame back-buffer format dump) are deliberately not ported; they were
debug scaffolding, not a log contract. The two `[dx12-hud]` lines are the present path's
`hud_native` contract (`JNI-BRIDGE.md` §6.7, `PORTING-MANIFEST-support.md` §5); they are emitted by
`blit.rs`/`state.rs` after the world blit, not by this layer.

## 8. Ownership, lifetime and consumers

* **COM refcounts own everything.** `Surface` owns the `SwapChain` (which owns
  `IDXGISwapChain3`), the back-buffer `ID3D12Resource`s, the persistent RTV heap, the optional
  DirectComposition chain, a second COM reference to the device's direct queue, and a
  surface-owned present/drain `Fence`. A **custom `Drop`** runs before the fields are released:
  if any back buffers are still live it signals the surface fence on the queue and waits it
  (bounded by `DEFAULT_WAIT_TIMEOUT`) before the `ID3D12Resource`s drop. This is the last-resort
  half of the ERROR 921 rule; a normal lifecycle calls `teardown`, which drains and clears the
  buffers first, so `Drop` is a no-op. If the bounded drain fails (lost device/timeout), `Drop`
  logs `destroySurface: drop drain failed …` and releases anyway: a lost device has no safe wait
  left, and a `Drop` that hangs forever is worse for the process.
* **Composition drop order.** `Composition` fields are declared `visual, target, device` so they
  drop before the swapchain (the oracle documented the same ordering requirement), and the
  `SwapChain` declares `composition` before `raw`.
* **Back buffers are invalidated by `configure`.** W3 must not cache
  `back_buffer()/rtv_handle()` across a configure; fetch them per frame from the acquired index.
  The RTVs live in a dedicated `PERSISTENT_RTV_HEAP_SLOTS` (2048) heap created lazily on the
  first configure. The oracle allocated them from one process-wide `rtvHeap`; this layer gives
  each surface its own heap of the contract size, so the surface that recreates the back buffers
  also owns their descriptors and no other module can exhaust the slots. `rtv_handle(index)` is
  the handoff for W3.
* **No deferred deletion here.** `teardown` guarantees the GPU and display controller are done;
  `flushPendingDeletes`/retire queues remain the W2 lifetime layer's job (`RESOURCES.md` §9).
* **Deferred W2 integration:** the handle (`uintptr_t`) that Java holds is a `Box<Surface>`
  pointer owned by `redstone-native`; `dx12CreateSurface` must return 0 on every `Err` path, and
  `dx12DestroySurface` must `teardown` then drop. The process-wide active-surface singleton and
  the async render thread are W6.
* **Thread affinity.** COM/DXGI objects are not `Send` in this crate; the surface belongs to the
  thread that created it (W6's async owner must move it explicitly through its own synchronization
  story, exactly like the oracle's single render thread).

### 8.1 W3 / W5 handoff contract (no passes in this task)

The frame contract this layer exposes to the next waves:

```text
W3 frame recorder:
  let acquired = surface.acquire(&device, Some(5 s))?;   // index + resource
  // blitSurface / hud_composite record into surface.rtv_handle(acquired.index())
  //   - blit source: main render target colour (S3 / C13)
  //   - HUD: composited after upscale into the same back buffer (S3/hud_native)
  drop(acquired);
submit -> ExecuteCommandLists -> Signal(queue fence) -> surface.note_submitted(value)
W5 present hook (FSR4/FG): runs between the submit/note and present, may read the main
  colour/depth and write the acquired back buffer; it must not call present.
surface.present(&device, surface.vsync())?;              // W5 interpolated frames pass false
// W6 async presenter only: if it presents outside Surface::present, call
surface.note_presented(&device)?;                        // surface-fence signal + record
```

`hud_native`/`blit` **log-string** contracts (`[dx12-hud] composite ok …`,
`[dx12-fsr] blit-path dispatch ok …`) belong to `PORTING-MANIFEST-support.md` and W3; this layer
only guarantees the destination resource, its size/format and that it stays valid until
`present`. `dx12GetActiveColorTextureHandle` is a pass-layer accessor and is not surface state.

### 8.2 W3 present path delivered (fullscreen scaled blit + HUD composite)

The W3 bridge now records the contract step 2's `blitSurface` for a non-null source through
`renderer/crates/native/src/blit.rs` (`JNI-BRIDGE.md` §6.6), and the `hud_native` overlay composite
that `Dx12HudTarget.pushOverlay` pushes through `dx12SetHudOverlay` (`JNI-BRIDGE.md` §6.7). This
layer's part is unchanged: the bridge fetches `back_buffer(index)`/`rtv_handle(index)` from the
acquired `Surface` and records into them. The state contract both rely on:

| Item | Contract |
|---|---|
| Destination | `Surface::back_buffer(acquired_index)` + `Surface::rtv_handle(acquired_index)`; both are invalidated by `configure` (§8), so they are fetched per frame, never cached |
| Back-buffer state | `COMMON -> RENDER_TARGET` before the draw, `RENDER_TARGET -> COMMON` after (`D3D12_RESOURCE_STATE_PRESENT == COMMON == 0`, the same bracket the clear/copy present paths use); `present` then releases the buffer. `COMMON` is not a decaying state, so the explicit restore is mandatory |
| Source state | a same-size/same-format source is copied (`COPY_SOURCE`); the scaled path samples it (`NON_PIXEL|PIXEL_SHADER_RESOURCE`, the oracle's `blitBindSourceTexture`) and restores `COMMON` so the next frame's GUI/world pass starts from the documented anchor |
| HUD overlay | the pushed GUI colour texture is sampled the same way (`PIXEL|NON_PIXEL_SHADER_RESOURCE` → `COMMON`) and composited **after** the world blit on the same open list, in its own `COMMON -> RENDER_TARGET -> COMMON` bracket — §8.1's "HUD: composited after upscale into the same back buffer". A null source skips it: the oracle's black-clear branch returns before the HUD block |
| Format | one blit PSO per swapchain format: SDR `R8G8B8A8_UNORM` and HDR10 `R10G10B10A2_UNORM` (`§4.1`). The PSO's RTV format must equal `surface.format().dxgi()`; a mismatch drops the draw |
| Present ordering | the blit is recorded before `dx12PresentSurface`; the queue-fence ticket Java waits on covers it, and `note_submitted` still records the per-back-buffer fence |

Measured (`JNI-BRIDGE.md` §6.6/§6.7, `BlitHarness` 83/83 and `HudHarness` 139/139 in both SDR and
HDR10 with a clean validation window): a 320x240 four-quadrant source presented into the 640x480
back buffer reads back the four quadrant colours at the corners in the correct (top-left)
orientation and a bilinear blend at the centre; the shipped `render_scale=67` shape (857x482 source
reconfigured into a 1280x720 back buffer) reads the same corner colours; and the exact-size
`CopyTextureRegion` path still matches bit-exactly. The overlay composite reads back
`(160,192,224)` for a premultiplied 50 % white GUI target over a `(64,128,192)` world — the
`ONE`/`INV_SRC_ALPHA` blend — with opaque/transparent/half-alpha quadrants proving full cover,
no cover and the destination scaling, and the same values on the 10-bit back buffer.

**Remaining W5 present-path work** (this layer already exposes everything needed):
FSR4/DLSS/XeSS SR handoff (`[dx12-fsr] blit-path dispatch ok …`), CAS sharpening
(`dx12SetUpscaleParams`), the HDR10 SDR→PQ transfer (which also buys the oracle's `psoHdrHud`
overlay variant; today both the world blit and the overlay write SDR values into the 10-bit back
buffer with no PQ, `JNI-BRIDGE.md` §7 #34) and the AMD-FG HUD routes (`uiResource` /
present-callback shadow copy). With `hud_native=1` the Java GUI renders into its own native-size
target and `dx12SetHudOverlay` now composites it over the upscaled world.

## 9. Verification

All commands from `renderer/` with the MSVC environment resolved the way
`scripts/build-renderer.ps1` resolves it (`vcvars64.bat`):

```text
cargo fmt --all                                            # no diff
cargo test --workspace                                     # all pass; GPU tests ignored
cargo clippy --workspace --all-targets -- -D warnings      # clean
cargo check --workspace                                    # clean
cargo build --workspace --release --locked                 # clean
```

Measured in this task:

```text
cargo test --workspace
  redstone-gpu:     159 passed, 0 failed, 3 ignored
  redstone-diag:    36 passed
  redstone-rt:      10 passed
  redstone-shaders: 16 + 9 passed
  dx12host:         2 passed
  doctests:         1 passed (shaders)
```

The 35 new CPU tests (no device, no window, no GPU):

* `swapchain::tests` (19): present-mode ordinals/params, tier table, buffer-count policy,
  format/colour-space constants, HDR colour-space table, paper-white clamp, env resolution,
  the five decision-table cases, cache TTL/identity, HWND/composition descriptions, present
  HRESULT classification, colour-space rejection messages, rectangle math, clock monotonicity.
* `surface::tests` (16 CPU): config defaults, acquire/present cycle, double acquire, empty flip,
  resize release, lost/closed rejection, resize guards, the `configure_action` decision
  (normal resize uses `ResizeBuffers`; format change recreates), the
  `release_back_buffers` drop-and-reset contract, the `DrainedQueue` release-ordering gate,
  fence rotation/out-of-range, present params, format change, status classification,
  device-lost error wrappers.

No GPU work, no Minecraft launch, no client tier, and no C++/Java edit was involved.

### Deferred GPU evidence (lease-gated)

`surface_creation_present_and_resize_require_a_lease` creates a real device, a hidden window, a
DXGI swapchain, configures/acquires/presents/resizes/tears down, and writes one
`[dx12-surface] surface probe ok: …` line. It was **not run** in this task (the lead's leased run
is the evidence that exposed the masked resize and ERROR 921 bugs); it needs the factory GPU
lease. The probe
uses `DeviceConfig::from_env()`, so `DX12_DEBUG_LAYER=1` / `DX12_DEBUG_GPU_VALIDATION=1` /
`DX12_DRED=1` are honoured; an earlier revision hardcoded `from_flags(false, false, false)` and
therefore silently produced no new `[dx12-val]` session under a validation run. The exact
command, from the repo root (`cargo test` relinks, so the MSVC environment must be resolved the
way `scripts/build-renderer.ps1` resolves it):

```powershell
python factory/cli.py lease acquire --kind gpu --owner w2-swapchain --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path
cmd /d /c "call `"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" ^
  && cd /d renderer ^
  && cargo test -p redstone-gpu -- --ignored surface_creation_present_and_resize_require_a_lease --nocapture"
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

Optional validation run (same command with the debug layer and GPU validation; no pass code is
recorded, so the expected messages are swapchain/RTV creation only). This must append a new
`=== dx12 validation log opened …` + `[val-session] begin pid=…`/`end` pair to
`dll-diag-validation.log`; if it does not, the probe is not honouring the environment. Run at
least `DX12_DEBUG_LAYER=1` when validating the ERROR-921 assertion — without it the probe
skips the validation-log check:

```powershell
$env:DX12_DEBUG_LAYER = "1"
$env:DX12_DEBUG_GPU_VALIDATION = "1"
# … same test command as above
```

Expected evidence in `dll-diag.log` (the workspace path above):

```text
[dx12-hdr] config: mode=0 (off) …
[dx12] swapchain OK (tier=FLIP_DISCARD+TEARING pass=0 fmt=28 hdr=0)
[dx12-hdr] swapchain colour space set to 0 (sRGB SDR), support=0x…
[dx12-hdr] surface created: fmt=28 hdr=0 (SDR R8G8B8A8); hdr=0 (SDR swapchain)
configureSurface: idle ok, ResizeBuffers 64x64 mode=2
configureSurface: registered active surface=0x… bbCount=4
presentSurface: ok (syncInterval=1)            # debug level
configureSurface: idle ok, ResizeBuffers 96x48 mode=2
configureSurface: ResizeBuffers ok (retry=0)
destroySurface: enter surface=0x…
destroySurface: done surface=0x…
[dx12-surface] surface probe ok: hwnd=0x… tier=FLIP_DISCARD+TEARING fmt=28 hdr=0 bbCount=4 validation=0 dred=0 state=closed gpu_work=swapchain-present
```

The probe asserts `ConfigureOutcome::Configured { resized: true, recreated: false, .. }` for the
96x48 configure, so the masked-fallback bug cannot return silently: exhausting the
`ResizeBuffers` retries makes the test fail instead of passing through `recreate`. It also
records the validation-log offset before device creation and, after teardown and releasing the
surface/window, asserts that the appended validation text contains **no `id=921`** — the exact ERROR the second leased run
caught (`ID3D12Resource3::<final-release>` while GPU work was in flight). For a
`DX12_DEBUG_LAYER=1` run the evidence also contains `[dx12-val] D3D12 debug layer ENABLED …`,
`[dx12-val] session begin …`, and `validation=1 dred=1` in the probe line; the same run must
append a new session to `dll-diag-validation.log`.

The hidden window may make `Present` return `DXGI_STATUS_OCCLUDED`; the probe accepts it (the
`PresentStatus` is logged), because an occluded hidden window is not a failure.

## 10. Deviations and open questions

| # | Oracle | Rust | Why |
|---|---|---|---|
| 1 | `ResizeBuffers` always passed `ALLOW_TEARING` on the HWND path | passes it only when the created swapchain has it | a non-tearing swapchain + tearing flag makes `ResizeBuffers` fail and forces a recreate |
| 2 | one process-wide `rtvHeap` (2048) allocated by `allocRtvHandle` | each `Surface` owns a dedicated 2048-slot RTV heap | the surface that recreates the back buffers owns their descriptors; one surface per process, so memory is identical |
| 3 | raw `fprintf(stderr)` creation diagnostics + the old debug P6 back-buffer dump | creation diagnostics not ported (`dbgLog`/`diagLogLine` cover them); the **presented-frame** P6 dump *is* ported as `dx12DumpSurfaceToPpm` (§5.2) | stderr never reaches the game log; the old dump was scaffolding, but the present capture is a C++/Rust parity input (W5) |
| 4 | `hdrChooseSwapChainFormat` caches the requested format, not the accepted one | same | on a display that rejects PQ, `hdr=force` recreates once per cache expiry; the oracle does exactly this. A future fix should cache the accepted format or disable the retry; recorded here as an open item |
| 5 | `presentMode` stored at configure and consulted at present | `present(vsync)` keeps the explicit override API; when `vsync=true` it uses the stored mode's 26.4 table (`FIFO`, `MAILBOX`, or the unadvertised `FIFO_RELAXED`), and `vsync=false` is the immediate override | W5 needs `false` for interpolated frames, and the 26.4 `MAILBOX` mapping cannot be expressed by a boolean alone |
| 6 | `getHdrStatus`/`hdrStatusText` live in `dx12_hdr.cpp` | not implemented; the decision note is logged and `HdrDecision::output` carries the probe data | W2 JNI integration; pure `HdrConfig`/`HdrOutput` are ready for it |
| 7 | `acquireSurfaceForFrameGen` skips `waitForPendingPresents` | `acquire` has no pending-present wait at all (there is no async presenter in W2) | W6 owns the async frame plumbing; the fence wait is only-on-reuse |
| 8 | `destroySurfaceNoWaitIdle` | `teardown` always waits idle | the no-wait variant is only safe after the async thread has already stopped (W6) |
| 9 | DComp fallback disables FG | documented, not enforced here | W5's `upscale::present` must check `Surface::tier() == Some("COMPOSITION")` and skip FG (the oracle's rule) |
| 10 | `compositionMode`/`fgWrapped` booleans | `SwapChain::is_composition()`; no FG wrapper yet | W5 owns the FFX swapchain wrapper |
| 11 | `currentImageIndex`/`lastBlitIndex` sentinels | `SurfaceState` + `Option<u32>` | manifest §2 |
| 12 | `createSurface(hwnd=0)` attempted the HWND tiers, failed, then the composition fallback also refused | `Surface::create` rejects an invalid HWND with `NoWindow` before any DXGI call | the oracle could never create a windowless surface either; failing early avoids three tier attempts whose only outcome is `E_INVALIDARG` |
| 13 | first `configure` after creation always reached `ResizeBuffers` (the oracle created at client size but still resized once) | skips the redundant `ResizeBuffers` when the creation size already matches, but still fetches the back buffers | same observable state, one fewer skip/fail cycle at startup |
| 14 | sync path did not signal a present fence; only the async presenter did (`signalQueueFence`) | `present` signals a surface-owned fence on the same queue after every Present and records it; `Drop` does the same before releasing | the ERROR 921 run proved the sync path's `deviceWaitIdle` was a no-op before the first submit, so a Present could still be in flight when the back buffers were released |
| 15 | present fence values came from the global queue fence | a surface-owned `Fence` (created on the device queue) | `Drop` has no `Device` reference; a dedicated fence keeps present/drain values waitable there and cannot collide with command-layer fence values |
| 16 | `surfacePresentModes` advertised `{IMMEDIATE, FIFO, FIFO_RELAXED}` | the 26.4 DXGI contract: `{IMMEDIATE, MAILBOX, FIFO}` with tearing, `{MAILBOX, FIFO}` without | the C++ list predates the 26.4 `GpuSurface` contract; Mojang's `D3D12GpuSurface` never advertises `FIFO_RELAXED` and maps `MAILBOX` to `Present(1, DO_NOT_WAIT)`. The Java adapter also filters the frozen C++ list at the boundary |
| 17 | `Present` failure of any kind set `suboptimal` | `DXGI_ERROR_WAS_STILL_DRAWING` from `DO_NOT_WAIT` is `PresentStatus::Skipped`, not `suboptimal` | a mailbox drop means the display is still consuming the previous frame; a reconfigure cannot help, and marking the surface invalid would tear it down every frame |
| 18 | `dx12SurfacePresentModes()` had no surface argument | answers for `Bridge::last_surface` (the surface Java just created) | the 26.4 JNI signature is fixed; the adapter needs the created swapchain's tearing capability to advertise `IMMEDIATE` truthfully |

Open evidence:

* The lease-gated probe (§9) exposed two bugs across two lead runs. Run 1: all ten
  `ResizeBuffers` attempts returned `DXGI_ERROR_INVALID_CALL` because the old `BackBuffer`
  resources were still alive; the fix drains then drops them before the call, and the probe
  asserts `resized=true, recreated=false`. Run 2: the resize succeeded but the process exited
  **2173** with validation **ERROR 921** (`ID3D12Resource3::<final-release>` while GPU work was
  in flight) and no `surface probe ok` line; the fix is the surface-fence drain/present-fence
  ordering above, and the probe asserts the appended validation log contains no `id=921`. A
  re-run is the acceptance evidence.
* The validation log check: that first leased run set `DX12_DEBUG_LAYER=1` but the probe used
  `DeviceConfig::from_flags(false, false, false)`, so the process logged
  `validation=0 dred=0`, produced no `[dx12-val]` session lines, and did not append to
  `dll-diag-validation.log` (the tail was the earlier device/resource probes). The probe now
  uses `DeviceConfig::from_env()`; a re-run under `DX12_DEBUG_LAYER=1` must show
  `validation=1` and a new `[val-session] begin/end` pair.
* A validation-layer run (§9) should show no `WARNING 820/821` (RTV without an optimized clear
  value is not applicable to swapchain back buffers) and no `ERROR 538/690`; those belong to
  other layers, but the probe is the first place a swapchain RTV is created.
* `hdrStatusText` and the `dx12GetHdrStatus` export are the next W2 integration item.
