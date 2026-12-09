# D3D12 debug-layer triage — first validation session

**Date:** 2026-12-09
**Agent:** `debug-layer-triage`
**Machine:** Windows 11 x64, AMD Radeon RX 9070 XT, D3D12 SDK layer `10.0.26100.9818`
(`d3d12SDKLayers.dll` installed this evening; no debug layer existed before that).
**Build under test:** `dx12_mc.dll` with the validation plumbing added in this task.

## 0. Coverage — read this before quoting any number

**This inventory covers process startup plus ~70 seconds of in-world rendering**
(FrozenAB2, 1280×720, shipped profile, 240 measured frames at 119.35 fps). The
benchmark leg completed normally; the validation log's last totals line is at
`t=70.0 s`, total 78,869 messages.

**It was taken against a scene whose RT geometry was garbage.** Unknown to this
task at capture time, `Dx12RtScene.uploadSection` was interpreting Minecraft
26.4's packed 32-byte terrain vertices as `R32G32B32_FLOAT` stride 32, so the
TLAS contained vertices with Y ≈ ±1e8 and NaNs (terrain fully shadowed, sky lit).
`rt-visibility` fixed the vertex interpretation after this run, and the
`DispatchRays` SBT-alignment finding below (F1) is what sent them into that file.
Consequences for reading the inventory:

* the **non-ray** findings (F2 PSO/root-signature, F3 RTV state, F4 ClearUAV,
  F7 clear-value warnings, F6 FFX barriers) are independent of BLAS contents and
  remain valid;
* message counts involving ray/dispatch behaviour are **pre-geometry-fix**;
  re-read them after the geometry fix (§9). A ray path fed garbage may emit
  different/noisier messages than a correct one, and may hide messages the
  correct scene would produce.

It does **not** cover:

* the GPU-based-validation in-world path — that leg **never reached frame 1**
  (see §6);
* `gbuffer=1`, so audit finding S1 was never exercised;
* window resize, alt-tab/device-lost, world unload, or long soak.

**A second, post-global-fix run is reported in §9** — same DLL that includes the
TLAS vertex-decoder fix (`rt-visibility`), real geometry, `rt_denoise=0`. Use
§9's inventory as the operational one; §2 is the original pre-geometry-fix
baseline kept for before/after.

The 60 s inventory snapshot below is quoted because it is the last *complete*
inventory; the 70 s totals are quoted where they differ. Counts are for one
session and scale with how long the client stays in-world — use the unique
message set and the classification, not the absolute counts, as the regression
signal.

## 1. How to enable the layer and find the messages

Both switches are **environment variables only and default off** for the
delivered build (`dx12_device.cpp:899-950`):

| Env var | Effect |
|---|---|
| `DX12_DEBUG_LAYER=1` | `D3D12GetDebugInterface` + `EnableDebugLayer()` before device creation. If `d3d12SDKLayers.dll` is absent, one line is logged and device creation continues without validation. |
| `DX12_DEBUG_GPU_VALIDATION=1` | additionally enables GPU-based validation (requires `DX12_DEBUG_LAYER=1`); falls back from `ID3D12Debug3` to `ID3D12Debug1`. |
| `DX12_DEBUG_LAYER_INFO=1` | additionally records INFO/MESSAGE severity (off by default; high volume, low action value). |

Validation messages do **not** go to `latest.log` (native stderr is not captured
by Minecraft) and are deliberately **not** mixed into `dll-diag.log`. They go to:

```
<workspace>\dll-diag-validation.log
```

The sink de-duplicates by `(severity, message ID, description)`: the first
occurrence is written once with `count=1`, repeat counts are written at powers
of two and at most every 10 s, a full inventory is written every 30 s, and a
per-severity total is written every 5 s. `destroyDevice()` writes a final
inventory. `dll-diag.log` gets exactly two summary lines per validation session
(`[dx12-val] D3D12 debug layer ENABLED ...`, `session begin ...`).

One-command reproduction (needs the client window per `AGENTS.md` rule 1):

```powershell
$ws = 'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace'
Copy-Item "$ws\mc-redstone-dx12\scripts\bench-inproc.ps1" "$ws\bench-dbg.ps1"
$env:DX12_DEBUG_LAYER = '1'
# $env:DX12_DEBUG_GPU_VALIDATION = '1'   # only when explicitly testing GPU validation
cd $ws
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\bench-dbg.ps1 `
    -Tag dbg -Frames 240 -Warmup 180 -KeepClient
# then read $ws\dll-diag-validation.log
```

Expected shape on this machine and profile: **10 unique messages** pre-fix,
**7** on the current build (see §9), roughly 8k total in 30 s (ERROR ≈ 9,
WARNING ≈ 8k, CORRUPTION 0), dominated by the two clear-value advisories and
the UAV-initial-state warning. If the unique count grows, the extra rows are the
new signal.

**Environment pitfall (cost a run):** `bench-v2.ps1` does not kill
`prismlauncher` before deploying. If Prism is already running, `--launch` is
handled by that existing process, which was started *without* your environment,
so `DX12_DEBUG_LAYER` never reaches the JVM and no validation log appears. Kill
both `javaw` **and** `prismlauncher` before a validation launch
(`Get-Process javaw,prismlauncher | Stop-Process -Force`), then launch.


**Delivered build:** the code paths are env-gated, so a normal launch with both
variables unset runs without the layer and writes no validation file. Do not
leave the variables set in a shell that launches Prism.

## 2. Unique-message inventory (60 s exact; totals at 70 s in brackets)

Session total: **65,702** [78,869] = **ERROR 5,666** [6,863], **WARNING 60,036**
[72,006], **CORRUPTION 0**. Unique messages: 10. No device removal, no
crash, no CORRUPTION in the in-world leg.

| # | Sev | ID | Count (60 s) | Message | Classification |
|---|---|---|---|---|---|
| 1 | ERROR | 1161 | 5,658 [~6,835] | `DispatchRays: pDesc->MissShaderTable.StartAddress must be aligned to 64 bytes ... StrideInBytes ... 32 bytes` | **Real bug** (owned by `rt-visibility`) |
| 2 | ERROR | 690 | 1 + 2 = 3 | `CreateGraphicsPipelineState: Root Signature doesn't match Pixel Shader: Shader SRV range (BaseShaderRegister=0/1) is not fully bound` | **Real bug**, startup only |
| 3 | ERROR | 538 | 3 | `DrawInstanced: resource state 0xC0 (NON_PIXEL|PIXEL_SR) is invalid for use as a render target, expected 0x4` | **Real bug**, first world frame only |
| 4 | ERROR | 646 | 2 | `ClearUnorderedAccessViewFloat: descriptor handle points to a descriptor heap type that is CPU write only` | **Real**, startup only; attribution ambiguous |
| 5 | WARNING | 1328 | 1,875 | `CreateCommittedResource: Ignoring InitialState D3D12_RESOURCE_STATE_UNORDERED_ACCESS. Buffers are effectively created in COMMON` | **Benign** (state ignored), real API misuse |
| 6 | WARNING | 1008 | 5,655 + 5,655 | `ResourceBarrier: same subresource of Resource('FFX_RESOURCE') in separate Barrier Descs ... inefficient` | **Benign**, FSR-provider barrier batching |
| 7 | WARNING | 820 | 23,260 | `ClearRenderTargetView: application did not pass any clear value to resource creation ... typically slower` | **Benign** perf advisory — fixed in this task (§4) |
| 8 | WARNING | 821 | 23,591 | `ClearDepthStencilView: application did not pass any clear value to resource creation ... typically slower` | **Benign** perf advisory — fixed in this task (§4) |

The count is stable: the same 10 unique messages were present from `t≈9.8 s` to
the end of the session; nothing new appeared during ~60 s of steady-state
in-world rendering.

## 3. Ranked findings

### F1 — ERROR 1161: miss shader-table start is not 64-byte aligned (real, high)

* **Where:** `dx12_rt_scene.cpp:1404-1413` (in-world RT-shadow dispatch). Same
  pattern in the dormant demo path `dx12_raytracing.cpp:472` and `:1114`.
* **Rule:** `D3D12_DISPATCH_RAYS_DESC::MissShaderTable.StartAddress` must be a
  multiple of `D3D12_RAYTRACING_SHADER_TABLE_BYTE_ALIGNMENT` (64);
  `StrideInBytes` must be a multiple of `D3D12_RAYTRACING_SHADER_RECORD_BYTE_ALIGNMENT`
  (32).
* **What the code does:** `record = D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES` (32),
  ray-gen table at `sbtAddr`, miss table at `sbtAddr + 32`, hit table at
  `sbtAddr + 64`. The ray-gen base is 64-aligned (allocated/aligned), so the miss
  table start is only 32-aligned. The stride itself (32) is legal.
* **Impact:** the miss shader is the *unoccluded* path. Every RT-shadow dispatch
  (60+ per second) hands the driver a misaligned table. On this AMD driver it is
  tolerated — which is exactly why it was silent — but a driver that enforces the
  rule can misread the miss record or fault. **Correctness** bug first,
  robustness second.
* **Fix (not applied here; `rt-visibility` owns the file):** pad each shader
  record to 64 bytes (`record = 64`, or `align(record,64)` with the unused bytes
  zero/SBT padding), so every table start is 64-aligned; keep stride at 32 or 64.
  Re-run and expect ERROR 1161 to disappear while the RT-shadow mask stays
  identical. **This finding was handed off; do not duplicate the fix.**

### F2 — ERROR 690: graphics PSO root signature doesn't cover shader SRVs (real, medium-high)

* **Where:** root signature construction `dx12_device.cpp:3577-3646`, PSO creation
  `dx12_device.cpp:4022`.
* **Rule:** a PSO's root signature must bind every descriptor the shader
  statically uses; an SRV the shader declares but the root signature does not
  cover is invalid, and sampling it is undefined.
* **What the code does:** the root signature SRV/UAV tables are built **only**
  from the Java-side `PipelineDesc::Binding` list. If the captured binding table
  omits an SRV that the compiled pixel shader declares (`t0` in one PSO, `t1` in
  another), the table has no range for it. Two PSOs at startup show this.
* **Impact:** if such a PSO is drawn and the shader samples the unbound register,
  the read is undefined — a correctness bug, not just a warning. It is
  startup-only because the affected PSOs are created once.
* **Not fixed:** a safe fix needs either (a) the missing Java binding entries, or
  (b) DXBC reflection to extend the root-signature ranges **and** the descriptor
  table in lockstep. Adding ranges alone would point at descriptors that are not
  filled — worse than the current warning. Report the PSO labels with
  `DX12_LOG_VERBOSE=1` before attempting it.

### F3 — ERROR 538: draw with an RTV-resource still in shader-resource state (real, medium)

* **Where:** draw path `dx12_device.cpp:4998`; the offending command list and
  resource are unnamed (`'Unnamed ID3D12GraphicsCommandList/Resource Object'`).
* **Rule:** a resource bound as a render target must be in
  `D3D12_RESOURCE_STATE_RENDER_TARGET` (0x4) at draw time; the resource here was
  in 0xC0 (`NON_PIXEL_SHADER_RESOURCE|PIXEL_SHADER_RESOURCE`).
* **Impact:** 3 draws on the first world frame only. That is a genuine state
  error (undefined render-target behavior) but bounded; it does not repeat in
  steady state, so it is a robustness issue rather than a per-frame correctness
  bug. Root cause was not isolated: `beginRenderPass` does transition color
  attachments, so either an attachment was re-transitioned to SRV while the RTV
  stayed bound, or the RTV was a stale binding. Needs resource naming /
  `DX12_LOG_VERBOSE=1` to pin down; a defensive state fix without the root cause
  would be speculative, so it was left reported.

### F4 — ERROR 646: ClearUnorderedAccessViewFloat with a CPU-write-only descriptor heap (real, low-medium)

* **Where:** two calls at startup (`t≈1.28 s`). The only in-tree
  `ClearUnorderedAccessViewFloat` calls are `fsr4_upscale.cpp:480-513` and
  `:1467-1483`; the aux-clear heap at `:486-492` is created with
  `D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE`, so it is not obviously the
  offender. The message likely comes from an FSR-provider-internal clear, or a
  second path not covered by the grep.
* **Rule:** the CPU descriptor handle passed to ClearUAV must be in a heap the
  runtime can read (a CPU-write-only heap cannot be read).
* **Impact:** two one-time calls; the driver tolerated them and the image stayed
  correct, so this is a robustness/latent-crash issue rather than a visual bug.
  Not fixed: attribution needs a debugger break on the message (or a name on the
  heap) and the affected file is outside this task's ownership.

### F5 — WARNING 1328: buffers created with an ignored UAV initial state (benign, real API misuse)

* **Where:** `dx12_rt_scene.cpp:984-986` (BLAS scratch) and `:1131-1133` (TLAS
  scratch) pass `D3D12_RESOURCE_STATE_UNORDERED_ACCESS` to `createRtBuffer` for
  buffers.
* **Rule:** buffer resources are effectively created in
  `D3D12_RESOURCE_STATE_COMMON`; for buffers the `InitialState` argument is
  ignored except for `RAYTRACING_ACCELERATION_STRUCTURE`. The layer says so and
  continues.
* **Impact:** none on behavior (the builds use explicit UAV barriers already).
  It is noise that hides real state errors; passing `COMMON` (or
  `RAYTRACING_ACCELERATION_STRUCTURE` for the AS itself, which is already done)
  removes ~1,900 warnings per minute. Not fixed here — `dx12_rt_scene.cpp` is
  owned by another agent.

### F6 — WARNING 1008: duplicate barrier descriptors for the same FFX subresource (benign)

* **Where:** FSR provider barrier batches for `FFX_RESOURCE` objects, twice per
  frame. Both messages report the same resource in separate `Barrier Desc`
  entries (`Desc[1]/Desc[7]`, `Desc[2]/Desc[8]`).
* **Rule:** not a failure — a batched barrier that mentions the same subresource
  twice is legal but inefficient and usually indicates the batch builder
  appended instead of merging.
* **Impact:** negligible; provider-owned (`amd_fidelityfx_*`). Report only.

### F7 — WARNING 820/821: clears on resources created without an optimized clear value (benign, fixed)

* **Where:** resource creation `dx12_device.cpp:1434` (was `:1415`) passed
  `pOptimizedClearValue = nullptr`; every `ClearRenderTargetView` /
  `ClearDepthStencilView` on such a resource triggers the advisory.
* **Rule:** not a violation. Passing a matching `D3D12_CLEAR_VALUE` at creation
  lets the runtime use the fast clear path; omitting it is legal but slower.
* **Impact:** performance hint only. Fixed in this task (§4) because it was
  cheap, local, and gives a clean zero-count regression signal.

## 4. What was fixed

### 4.1 Optimized clear values for render-target / depth-stencil textures (WARNING 820/821)

`createTexture()` (`dx12_device.cpp:1434`) now supplies a `D3D12_CLEAR_VALUE`
whose `Format` matches the resource when the texture has
`ALLOW_RENDER_TARGET` (colour 0,0,0,0) or `ALLOW_DEPTH_STENCIL` (depth 0.0 —
reverse-Z far plane, stencil 0). The field is only a creation-time hint; the
actual clear value at each `Clear*View` call is unchanged.

**Measured, on the real-geometry scene** (post TLAS-vertex-fix build
`e29ec8e027007d21`, `rt_denoise=0`, 30 s inventory):

| ID | before (60 s, pre-fix) | after (30 s, post-fix) | result |
|---|---|---|---|
| 821 `ClearDepthStencilView` | 23,591 | **0** | **fixed** — the depth optimized clear (0.0, reverse-Z far) matches every depth clear in this profile |
| 820 `ClearRenderTargetView` | 23,260 ("did not pass any clear value") | **6,568** ("clear values **do not match** those passed to resource creation") | **partial** — the advisory class changed and the per-second rate fell from ~388/s to ~219/s, but not to zero |

The residual 820 is expected and is not a regression: a single creation-time
clear value cannot match every colour a render target is actually cleared to
(the main scene target is cleared to a sky colour, not black). Eliminating it
completely needs the creation-time value to carry the *actual* first clear
colour — i.e. a `createTexture`/Java clear-colour contract change, which is
outside this task. Keeping the hint is still better than `nullptr` (fewer
advisories, and the depth half is fully silenced). Do not "fix" the residual by
removing the clear value: that restores the higher-count message.


## 5. Reported, not fixed

| Finding | Why not fixed |
|---|---|
| F1 DispatchRays SBT alignment | `dx12_rt_scene.cpp` is owned by `rt-visibility`; handed off. |
| F2 PSO/root-signature SRV mismatch | Needs the missing Java binding entries or shader reflection; adding ranges alone is unsafe. |
| F3 RTV 0xC0 at draw | Root cause not isolated; only 3 startup draws; a blind state patch would be speculative. |
| F4 ClearUAV CPU-only handle | Attribution ambiguous (provider/internal), file outside this task's ownership; one-time, no visible corruption. |
| F5 UAV initial state on buffers | `dx12_rt_scene.cpp` owned by another agent; benign. |
| F6 FFX duplicate barriers | Provider-owned; benign. |
| S5 compact readback footprint (audit) | Still spec-invalid in `copyTextureToBuffer`; requires a padded readback allocation contract on the Java side. See §7 — the layer **does not flag it**, so it cannot be used to validate a fix. |

## 6. GPU-based validation: the perf answer is "unusable on this workload"

One run with `DX12_DEBUG_LAYER=1` + `DX12_DEBUG_GPU_VALIDATION=1`, same bench
profile (`-Frames 60 -Warmup 30`):

* GPU validation was confirmed active
  (`[dx12-val] ... gpu_validation=1` in `dll-diag.log`);
* the process reached `[dx12-blit] enter #1` / "FSR output textures created
  1280x720" at `t=3841.7 ms` and then produced **no further log line for more
  than six minutes**;
* the bench artifact was never produced (480 s timeout); the client had to be
  killed when the window changed hands. No crash report, no `FATAL` line, no
  device-removal message: this was a **stall**, not a reported device removal.

Normal startup to the same point is ~3.8 s and the full bench completes in ~35 s.
So GPU-based validation costs **>100× wall-clock to get through the first FSR
dispatch** here and did not complete a single frame in 6+ minutes. It is not a
usable in-world validation mode for this renderer; use the GPU-less debug layer,
which is cheap enough that the 240-frame bench still ran at 119.35 fps (the
client is VSync-capped at ~120 fps, so that number does **not** mean the layer is
free — it means this metric cannot see the cost; the previous "~3 µs/draw" note
remains unverified).

If someone wants to pursue GPU validation later: try it on a tiny,
upscaler-free profile (`amd_fg=0`, FSR dispatch disabled if possible) and expect
minutes per frame; capture the last API call before the stall. Do not repeat the
full-profile attempt without a much larger timeout.

## 7. Cross-reference to `DX12-NATIVE-AUDIT.md`

| Audit item | Layer result |
|---|---|
| **S1** missing rebind in `rt_gbuffer.cpp` | **Not exercised** (`gbuffer=0` in the run). No conclusion either way; run `gbuffer=1` under the layer to test it. |
| **S3** real transitions on UPLOAD/READBACK | **No message.** The S3 guard fired at startup: `transitionBufferTo SKIP illegal barrier on non-DEFAULT heap ... suppressed_total=1`. Confirms the audit's finding was real and is now suppressed. |
| **S4** BC pitch | **No message and no BC texture in-engine** (`toDxgiFormat` has no BC case), so the layer could not exercise it; still offline-only. |
| **S5** compact readback footprint | **No message, although the path executed** (`copyTextureToBuffer compact per-row readback (8x8 ... rowBytes=32 dstOff=0) — NOT 256/512 aligned` at `t=1 ms`). This layer version does **not** validate that placed footprint. The code audit was right; the layer is blind here. Do not use "no layer message" as evidence S5 is fixed. |
| Viewport/scissor item | No message under the layer. |

Nothing the layer reported is a false positive: all 10 unique messages are
genuine D3D12 API/usage observations; three are benign advisories, seven are
real (F1–F4 plus F5 and F6, with F5/F6 benign in impact).

## 8. Limitations / follow-ups

* Counts are per ~70 s session and dominated by per-frame messages; compare
  unique sets and per-unique counts at the same duration, not raw totals.
* F1’s fix should be verified for both *silence* (ERROR 1161 → 0) and *pixels*
  (RT-shadow mask mean unchanged) — silencing a validation message by skipping
  the dispatch would be a regression, not a fix.
* F2 needs the PSO labels (`DX12_LOG_VERBOSE=1`) before anyone edits the binding
  table.
* F3 and F4 need resource/heap names to attribute reliably; naming the render
  targets and descriptor heaps in debug builds is the cheapest next step.
* The live `bench-inproc.ps1` is owned by `harness-v2`; always run a copy
  (`bench-dbg.ps1`) so a background edit cannot race the run.

## 9. Post-fix re-run on real geometry (and inventory delta)

**Run:** `bench-v2.ps1 -Mode matrix` single scenario `val-1` (pose
20.17,68.62,-381.82, yaw 45, time 9000), `-NoBuild`, DLL sha256 prefix
`e29ec8e027007d21` (contains the clear-value fix **and** `rt-visibility`'s TLAS
vertex decoder), `rt_denoise=0`, layer on, 30 s inventory.

**Scene now real:** `rt-shadow scene: sections=1342 built=1342 tris=1108832
tlasFail=0`; `mask raw ≈ 0.694-0.707` with real edges (not the old binary
sky/void split); fps 118.1; wall 3.48 s for the scenario.

**Inventory:** **7 unique** messages, total 8,059 at 30 s —
ERROR 9, WARNING 8,050, CORRUPTION 0. No new message class appeared on the real
scene; the set is a strict subset of the pre-fix 10 plus a *changed* 820.

| ID | pre-fix (60 s) | post-fix (30 s) | delta / reading |
|---|---|---|---|
| 1161 DispatchRays SBT | 5,658 | **1** | `rt-visibility`'s 64-byte SBT fix landed; only one residual dispatch remains (startup; not the per-frame sun-shadow dispatch). F1 is effectively fixed in this build — verify the one residual with the owner. |
| 1008 FFX barrier batching | 5,655 + 5,655 | **0** | Gone because the run has `rt_denoise=0` (the RR/FFX denoiser path is off), **not** because the provider changed. It will return whenever the denoiser path runs. |
| 821 ClearDSV advisory | 23,591 | **0** | fixed by the optimized depth clear value (§4.1). |
| 820 ClearRTV advisory | 23,260 | **6,568** | class changed to "clear values do not match"; rate ~388/s → ~219/s. Partial — see §4.1. |
| 1328 UAV initial state | 1,875 | **1,482** | still present; real geometry produces more BLAS builds, so this is not comparable by duration alone — the defect is unchanged and still owned by `dx12_rt_scene.cpp`. |
| 646 ClearUAV CPU-only heap | 2 | **2** | unchanged. |
| 690 PSO missing SRV t0/t1 | 1 + 2 | **1 + 2** | unchanged. |
| 538 RTV state 0xC0 at draw | 3 | **3** | unchanged (3 startup draws). |

**Conclusion:** on a scene with meaningful geometry the layer does not reveal a
new class of violation, but it does confirm that the SBT fix silenced the
dominant in-world error (5,658 → 1) and that the depth-clear advisory is fully
gone. The 820 residual is a creation-time-clear-value contract gap, documented
above rather than papered over. These are the counts to use as the regression
baseline: a future run at the same profile/duration should see ≤7 unique
messages, 1161 = 0 or 1, 821 = 0, and no new IDs.

