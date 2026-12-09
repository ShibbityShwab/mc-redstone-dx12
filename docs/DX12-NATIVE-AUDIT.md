# D3D12 Native Backend — Senior Graphics Engineering Audit

**Scope:** `dx12native/native/src/` (all 37 `.cpp` files — every one on disk is in `add_library(dx12_mc)`,
so every test harness and demo below ships in the release DLL)
**Method:** static audit against the D3D12/DXR rules. **No runs, no builds, no deploy** — the client was
mid-measurement on another agent's session for the whole audit.
**Audit date:** 2026-12-09
**Auditor:** `native-audit-report` (completing a run abandoned by the previous auditor on quota)

## Method, and the one caveat that matters

The D3D12 debug layer is **not installed** on this machine, so there are no validation messages, no
InfoQueue dumps and no `Close()` failures to read. Everything below is derived by reading the code
against the D3D12 specification. Where a conclusion depends on runtime behaviour that cannot be settled
statically (driver tolerance, whether a given Java path is reached), I say so explicitly rather than
asserting it. That caveat is load-bearing for three findings (**S3**, **S5**, **S7**), which are
spec-violations that almost certainly *work today* on this driver and are therefore invisible.

**Concurrency note:** `fsr_ray_regeneration.cpp` was being edited by the RR agent *while I audited it*
(line count grew 2228 → 3048 → 3459 during the session; the second rebind moved 2034 → 2071). Line
numbers for that file are a snapshot, not a fixed reference. Every other file was stable. No file under
`dx12native/**` was modified by me — this report is the only artefact I produced.

**Premise check:** the brief lists audit targets `dx12_renderpass`, `dx12_command`,
`dx12_transient_memory`, `dx12_gpu_buffer`, `dx12_gpu_texture`. **Those files do not exist.**
Render-pass, command-context, transient-memory and GPU buffer/texture code all live in
`dx12_device.{h,cpp}` (6,057 lines). I audited the real tree, not the brief's file list.

---

## Verdict in one paragraph

The `rebindOwnDrawState` centralisation is **correct and complete for the five originally-named sites**,
and it is correctly placed on both the success and failure path at each of them. It is *not* complete
overall: it has **six** call sites today (the new inverse-model resolve in `fsr_ray_regeneration.cpp`
added one, correctly), but **two code paths that bind their own compute state never call it at all** —
the new G-buffer pass (**S1**, critical) and the `DX12_RT_DENOISE_NOFFX` early-out inside Ray
Regeneration (**S2**). Separately, the backend has a class of defects that are invisible precisely
because the debug layer is not installed: illegal transitions on UPLOAD/READBACK heap resources
(**S3**) and spec-invalid `CopyTextureRegion` placed footprints (**S5**). The most serious *image-quality*
problems are not bugs at all — they are the guide-data model (S14): the "G-buffer" contains no real
normals or albedo, only estimates, and motion vectors are degenerate.

---

## Findings by severity

| # | Severity | Finding | Location |
|---|---|---|---|
| S1 | **Critical** | New G-buffer pass never restores draw heap / PSO cache → invalid root tables for every later draw | `rt_gbuffer.cpp:785-793`, return `:827` |
| S2 | **High** | `DX12_RT_DENOISE_NOFFX` returns success after binding provider state, without rebind | `fsr_ray_regeneration.cpp:1736-1747` |
| S3 | **High** | Real transitions emitted on UPLOAD/READBACK heap resources (illegal in D3D12) | `dx12_device.cpp:1434`, `:3732`, `:3844`, `:3879` |
| S4 | **High** | `blockSizeFor` returns BC *block* size but is multiplied by *texel* width | `dx12_device.cpp:2364`, `:2439` |
| S5 | **High** | Packed-copy path emits placed footprints with illegal RowPitch/Offset alignment | `dx12_device.cpp:2404-2423`, `:2472-2487` |
| S6 | **Medium** | `rebuildTlas` failure is discarded; scene build returns success on a stale TLAS | `dx12_rt_scene.cpp:1206-1208`, `:1235` |
| S7 | **Medium** | 3-channel GpuFormats silently widen to 4-channel → upload pitch/BPP mismatch | `dx12_device.cpp:965,973,981,989,997,1003` |
| S8 | **Medium** | Frame-count lifetime heuristic (no fence) for RT geometry, BLAS and RTPSO | `dx12_rt_scene.cpp:49-51`, `:1256` |
| S9 | **Medium** | 62 env-gated switches + deleted-code corpses shipped in the release DLL | tree-wide |
| S10 | **Medium** | PSO fast-path is a convention-only invariant with 6 unguarded mutation sites | `dx12_device.cpp:3808` + callers |
| S11 | **Medium** | Two independent radiance-cache implementations, one of which never restores state | `nrc_gi.cpp`, `fsr_radiance_cache.cpp` |
| S12 | **Low** | Transient draw-heap exhaustion is a hard failure, not a flush | `dx12_device.cpp:270-283` |
| S13 | **Low** | G-buffer ring metadata read outside its mutex; 3-slot vs 4-slot ring inconsistency | `rt_gbuffer.cpp:830-853`, `:53` |
| S14 | — | *(Not a bug)* The guide-data model, not the code, limits image quality | see final section |

---

## S1 — Critical: the new G-buffer pass never restores our draw state

**Location:** `rt_gbuffer.cpp:785-793` (bind + dispatch), `:804-808` (transitions), `:827` (`return true`)

```cpp
// rt_gbuffer.cpp:785
ID3D12DescriptorHeap* heaps[] = { gHeap.Get() };
ctx->commandList->SetDescriptorHeaps(1, heaps);          // <-- our private 10-slot heap
ctx->commandList->SetComputeRootSignature(gRootSig.Get());
ctx->commandList->SetPipelineState(gPipeline.Get());
...
ctx->commandList->Dispatch((w + 7) / 8, (h + 7) / 8, 1);
...
transitionTo(...);                                       // 804-808
return true;                                             // 827  <-- no rebindOwnDrawState
```

**Why it is wrong.** This is the exact failure the previous auditor centralised, reintroduced by new
code. `gbufFrame` leaves all three foreign-state artefacts behind:

1. `gHeap` — a private, 10-descriptor heap — is the **currently bound** CBV/SRV/UAV heap.
2. A foreign (compute) root signature is bound.
3. `ctx->cachedPso` still holds the last *graphics* PSO from before this call, so the fast path in
   `setPipeline` (`dx12_device.cpp:3808`) is primed to skip `SetGraphicsRootSignature` for that PSO.

Point 1 is the immediately dangerous one, and it does not need a PSO collision to bite.
`blitBindRawTextureSRV` writes an SRV into the **frame drawHeap** and binds a GPU handle from it, and
its own comment records this precise failure having already happened in this codebase
(`dx12_device.cpp`, P24 note):

> *"SRV 必须写入命令列表当前设置的堆 … 每帧验证错误 'descriptor heap containing handle is different
> from currently set descriptor heap' … 根表绑定无效"*

Neither `pushDescriptors` nor `blitBindRawTextureSRV` calls `SetDescriptorHeaps`; both rely on the
invariant *"drawHeap is the bound heap"*. `beginCommandList` (`dx12_device.cpp:1848`) establishes that
invariant once per list, and `rebindOwnDrawState` (`:3787`) is the only thing that restores it. After
`gbufFrame` the invariant is false for the rest of the frame.

**Is it live today?** Conditionally, and the condition is a normal configuration. The call site
(`jni_bridge_gbuffer.cpp:90`) runs once per frame *"after the RT sun-visibility dispatch and the
world-colour copy, and before the hand denoiser / Ray Regeneration"* — i.e. **mid-list, with the world
blit still to come**. The blit always runs afterwards. It is saved only if some *later* provider happens
to call `rebindOwnDrawState`: the hand denoiser (`rt_hand_denoise.cpp:782`) or Ray Regeneration
(`fsr_ray_regeneration.cpp:1974/2071`). With `gbuffer=1` and both denoisers inactive — the ordinary
"RT shadows on, denoisers off" configuration — nothing repairs the heap, and the blit binds a drawHeap
handle while `gHeap` is bound. That is an invalid root descriptor table: undefined sampling at best,
GPU fault at worst.

The `cachedPso` staleness is additionally latent but currently unreachable, because nothing between
`gbufFrame` and the next `beginCommandList` consults the fast path (the blit and HUD set their PSOs
directly). It is one refactor away from being live, and it is the same hazard the header documents.

**Fix** (reported, not applied — the RR measurement agent owns these files):

```cpp
    ctx->commandList->Dispatch((w + 7) / 8, (h + 7) / 8, 1);
    ...UAV barriers...
    ...transitions to NON_PIXEL_SHADER_RESOURCE...
    rebindOwnDrawState(ctx);      // <-- add, before the bookkeeping block
    return true;
```

There is no early return after the first state mutation (785) — every failure path above it returns
before touching state — so a single call on the success path is sufficient here.

**Risk rating: Critical.** Silent cross-heap descriptor-table corruption in a shipped configuration,
on the frame path, in code added after the fix that was supposed to prevent this class.

---

## S2 — High: `DX12_RT_DENOISE_NOFFX` returns success with provider state bound

**Location:** `fsr_ray_regeneration.cpp:1736-1747` (re-verified at end of audit; the block moved from
`:1697-1708` while the file was being edited — the *absence of a rebind* was stable across all
observations)

```cpp
static const bool sNoFfx = []() { ... DX12_RT_DENOISE_NOFFX ... }();
if (sNoFfx) {
    if (outSignal) *outSignal = slot.signal.tex.Get();
    if (outLinearDepth) *outLinearDepth = slot.linearDepth.tex.Get();
    diagLogLine("rt-denoise: NOFFX mode - prepare pass only ...");
    return true;                    // <-- returns true, no rebindOwnDrawState
}
```

**Why it is wrong.** Three defects in five lines:

1. The early return happens **after** the prepare pass bound `gHeap`/`gHeapGb` and a compute root
   signature (`:1593-1596` or `:1656-1659`), and **before** the rebind at `:1974`. Any draw recorded
   after this call inherits a foreign heap and root signature — S1's mechanism exactly.
2. It returns `true`, so every caller believes the denoiser ran. It did not; only the guide-prepare
   pass ran. Nothing downstream can tell the difference.
3. In G-buffer mode (`ffxSignalIn = slot.signalRad`, `:1616`) the prepare output is written to
   `signalRad`, but this path reports `slot.signal` — **a different, untouched texture**. The
   diagnostic therefore shows stale or uninitialised data and will mislead whoever uses it to
   investigate the "Ray Regeneration returns ~zero" bug.

**Fix:** `rebindOwnDrawState(ctx);` before the `return`; return `false` (or a distinct
"prepare-only" status) so success is not faked; and report `ffxSignalIn` rather than `slot.signal`.

**Risk rating: High** impact, **Medium** likelihood (requires `DX12_RT_DENOISE_NOFFX=1`). It is a
diagnostic switch that silently lies, which is worse than one that fails.

---

## S3 — High: real transitions on UPLOAD/READBACK heap resources

**Location:** `dx12_device.cpp:1434-1437` (`needTransition`), consumed at `:1618`; offending call sites
`:3732` (`dispatchCompute` UAV), `:3844` (`setVertexBuffer`), `:3879` (`setIndexBuffer`)

```cpp
bool needTransition(D3D12_RESOURCE_STATES from, D3D12_RESOURCE_STATES to) {
    if (from == to) return false;
    return true;                                  // 1436: no promotion awareness at all
}
```

**Why it is wrong.** D3D12 forbids `ResourceBarrier` transitions on UPLOAD and READBACK heap resources
entirely; they must stay in `GENERIC_READ` / `COPY_DEST` respectively. `needTransition` returns `true`
for *every* unequal pair, so `transitionTo` emits a real barrier. Consequences:

* `setVertexBuffer` on a `MAP_WRITE` (usage `& 2`) buffer → `GENERIC_READ → VERTEX_AND_CONSTANT_BUFFER`
  barrier. Illegal. Then `endCommandList`'s sweep (`:1879-1891`) barriers it back to `COMMON` —
  illegal twice, and it leaves the *tracked* state (`COMMON`) disagreeing with the resource's legal
  state (`GENERIC_READ`).
* `dispatchCompute`'s UAV loop transitions every UAV buffer unconditionally (`:3732`), while its SRV
  loop one page earlier **correctly guards on `heapType == D3D12_HEAP_TYPE_DEFAULT`** (`:3712`). The
  guard exists; it just was not applied to the UAV half. That asymmetry is the bug signature.

**Why nobody noticed.** Barriers on non-DEFAULT resources are ignored by current AMD/NVIDIA drivers, and
there is no debug layer to say otherwise. It costs two redundant barriers per vertex/index buffer bind
per frame and is a latent device-removal on any driver that starts enforcing the rule.

**Reachability:** not established statically. `pickBufferHeapType` (`:1042`) maps `MAP_WRITE → UPLOAD`,
and the P60 buffer pool exists specifically for staged vertex buffers, so the configuration is clearly
intended; I could not confirm from the shipping logs that a Java `StagedVertexBuffer` lands on UPLOAD
heap, because the relevant `setVertexBuffer … heap=` line is `DBG_LOG_DEBUG` and the available logs are
at WARN. **This one needs a run with `DX12_LOG_VERBOSE=1` to confirm** — but the guard asymmetry is a
defect regardless of which heap the current callers use.

**Fix** — one place, kills the whole class:

```cpp
void transitionBufferTo(CommandContext* ctx, Dx12Object* buf, D3D12_RESOURCE_STATES to) {
    if (!buf || !buf->resource) return;
    if (buf->heapType != D3D12_HEAP_TYPE_DEFAULT) return;   // UPLOAD/READBACK cannot transition
    transitionTo(ctx, buf->resource.Get(), initialStateFor(buf->heapType), to);
    ...
}
```

(The `stagingCopySourceResources` bookkeeping must move with it.)

**Risk rating: High** (spec violation on a hot path; probability of impact depends on driver).

---

## S4 — High: `blockSizeFor` returns a *block* size and callers treat it as *per texel*

**Location:** `dx12_device.cpp:1485-1567` (`blockSizeFor`), `:2364-2366` (`copyBufferToTexture`),
`:2439-2440` (`copyTextureToBuffer`)

```cpp
// doc comment: "仅非压缩格式；压缩格式返回 16 = 4x4 块"
case DXGI_FORMAT_BC7_UNORM: return 16;      // 1564
...
UINT block = blockSizeFor(dstTex->dxgiFormat);
UINT rowBytes = (UINT)w * block;             // 2365  <-- w is in TEXELS
UINT srcRowBytes = (UINT)srcWidth * block;   // 2366
```

**Why it is wrong.** For a BC1/BC7 texture the correct row pitch is `ceil(w/4) * blockBytes`
(= `w * 4` for BC7, `w * 2` for BC1), not `w * 16`. The code over-computes the pitch by 4×. Effects:

* `aligned` (2371) is decided from a pitch that does not describe the data.
* In the packed path, `RowPitch`/`Offset` advance by 4× the true row, so rows are read from far outside
  the intended region and the destination texture is garbage laid out at a 4× stride.
* The bounds check in `copyTextureToBuffer` (`:2451`) uses the same inflated `rowBytes`, so it can
  reject a legal copy or accept one that over-reads.

**Reachability:** any `copyBufferToTexture`/`copyTextureToBuffer` on a BC-compressed texture. I did not
confirm that the Java upload path ever uses block-compressed textures for the block atlas; if it does
not today, this is dormant — but it is dormant in the same way S5 is dormant, and it will produce a
fully garbled texture (not a subtle one) the first time it is used.

**Fix:** `block = ceil(width/4) * blockSizeFor(fmt)` for BC formats, and keep texel width separate from
block width in the footprint. Better: get the real pitch from
`GetCopyableFootprints`, which exists for exactly this and removes the whole class.

**Risk rating: High** if BC textures are ever uploaded; **Low** otherwise. Cannot be settled without running.

---

## S5 — High: the packed-copy path emits spec-invalid placed footprints

**Location:** `dx12_device.cpp:2404-2423` (upload), `:2472-2487` (readback)

```cpp
// "每行 1 像素高，footprint 行距 = 源行距（可能未 256 对齐，部分驱动允许）"
src.PlacedFootprint.Offset = (UINT64)srcOffset + (UINT64)row * srcRowBytes;  // 2411
src.PlacedFootprint.Footprint.RowPitch = rowBytes;                          // 2416
```

**Why it is wrong.** Two hard requirements are violated per row:

* `RowPitch` must be a multiple of `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT` (256).
* `Offset` must be a multiple of `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` (512).

The comment says the quiet part out loud — *"可能未 256 对齐，部分驱动允许"* ("may not be 256-aligned;
some drivers allow it"). That is not a design, it is a bet. The bet pays off because with
`Height == 1` most drivers ignore `RowPitch`, and the offset happens to land correctly on a linear
UPLOAD buffer — but neither is guaranteed, and the debug layer would reject it outright.

**Consequence if it stops holding:** exactly the packed texture rows (width × bpp not a multiple of 256
— i.e. most small/mid textures and the block atlas) come out skewed or trigger a device removal. That
is a *silent* corruption of the most visible asset class in the game.

**Fix:** stage through a 256-aligned scratch buffer and issue **one** `CopyTextureRegion` with
`RowPitch = align256(rowBytes)`, or simply allocate the upload buffer 256-aligned and let the client
write with padding. The per-row loop should be deleted, not repaired.

**Risk rating: High** — documented-UB that is load-bearing for texture correctness.

---

## S6 — Medium: `rebuildTlas` failure is discarded, so the scene build always reports success

**Location:** `dx12_rt_scene.cpp:1206-1208` and the unconditional `return true` at `:1235`

```cpp
if (gTlasDirty) {
    rebuildTlas(list4.Get(), err);      // returns bool, fills err — both discarded
}
...
return true;                            // 1235
```

**Why it is wrong.** `rebuildTlas` fails on empty prebuild info (`:1111-1113`), on instance-buffer
creation failure (`:1057-1060`), on `Map` failure (`:1074-1077`), and on TLAS/scratch creation failure
(`:1120-1133`). In every one of those cases `gTlasActive` keeps pointing at the **previous** TLAS and
`gTlasDirty` stays true. `rtBuildAccelerationStructures` still returns `true`, `err` is silently
overwritten by later code, and `rtActiveTlas()` (`:888`) hands the caller a TLAS that does not contain
the newly loaded geometry. RT shadows and NRC GI then silently lose whole chunks — no failure counter,
no log line, no status text.

This is the textbook "error path that swallows failure and leaves the device/state inconsistent" the
brief asked me to hunt: the device is fine, but the *scene* is silently wrong and undiagnosable.

**Fix:** `if (!rebuildTlas(list4.Get(), err)) { ++gTlasFailures; diagLogLine(...); return false; }`
(or at minimum propagate the error and log once per distinct cause). Keep `gTlasDirty = true`.

**Risk rating: Medium** (silent image-quality loss, not instability).

---

## S7 — Medium: 3-channel GpuFormats silently widen to 4-channel

**Location:** `dx12_device.cpp:965, 973, 981, 989, 997, 1003` — e.g.
`case 4: return DXGI_FORMAT_R8G8B8A8_UNORM; // RGB8_UNORM (近似)`

**Why it is wrong.** The mapping is deliberate and commented as an approximation, but it is not
propagated to the copy path. `copyBufferToTexture` derives `rowBytes`/`srcRowBytes` from the **DXGI**
format (`:2364-2366`), so an RGB8 texture (3 bytes/texel on the Java side) is read as RGBA8
(4 bytes/texel): every row steps 4 bytes per texel over 3-byte-packed data, so the image shears
progressively across its width. The vertex-format path already solved the analogous problem correctly
and deliberately (`toDxgiVertexFormat`, `:1027-1035`, with the P25 black-screen post-mortem in the
comment); the texture path did not get the same treatment.

**Fix:** either reject the 3-channel ordinals at the copy boundary with a clear error, or do the
3→4 conversion on the CPU at upload. Silently misreading is the worst of the three options.

**Risk rating: Medium** (garbled texture, loud if it happens — not subtle).

---

## S8 — Medium: RT lifetime is a frame-count heuristic in a fence-gated codebase

**Location:** `dx12_rt_scene.cpp:49-51` (`kGeomFreeDelayFrames = 8`), `:54` (`kTlasSlotCount = 4`),
`:1256` (`kRetireDepth = 8`), `:1196-1203` (the decrement loop)

**What is right.** The design is defensible and better than most: 4 TLAS slots (`>` in-flight frames),
per-slot instance buffers, per-slot descriptor tables, BLAS build throttled to 24/frame, and a
documented 8-frame deferral. The comments show the author reasoned explicitly about in-flight frames.

**Why it is still wrong.** Everything else in this backend defers destruction with a **queue fence**
(`gPendingDeletes` + `requiredFence`, `dx12_device.cpp:40-63`). The RT scene instead counts *frames*.
Two lifetime disciplines for the same GPU means one of them is wrong when the frame model changes — and
it did change: `flushPendingDeletes` was hardened twice (`P46`, `P47`) precisely because a frame count
is not a fence. Also note the free step runs **before** the rebuild step in the same function
(`:1196` then `:1207`), so a BLAS freed on the 8th frame is released on a frame whose TLAS rebuild has
not yet happened.

**The concrete hazard the brief asked about** — *can a freed section's buffers still be referenced by
an in-flight TLAS?* — is **not** present today: a removed section's BLAS/vb/ib get 8 frames of deferral
while only ~3 frames are in flight. It becomes present the moment the pipeline deepens (frame
generation, async submission) or the constant is lowered. That is a footgun, not a live bug.

**Fix:** move `PendingFree` onto the existing fence-gated delete path (record `requiredFence` at retire
time), so there is one lifetime rule in the backend. Failing that, document `kGeomFreeDelayFrames` as
"must exceed max frames in flight" and add a static assertion or comment at the FG integration point.

**Risk rating: Medium** (no current defect; a design inconsistency that fails silently under change).

---

## S9 — Medium: env-gated clutter and deleted-code corpses in the shipping DLL

Inventory (full list in the appendix): **62 distinct `DX12_*` environment switches**, of which
**26 are `DX12_FG_*`** alone, 13 `DX12_RT_*`, 7 `DX12_FSR4_*`, 3 `DX12_NRC_*`.

**Delete now — these enable known-broken, known-crashing paths:**

| Item | Location | Why delete |
|---|---|---|
| `DX12_FG_TRY_WRAP` (5 refs) | `amd_fg.cpp` | The comment above it states the path *crashes the process*: *"crashes the process when it fails … the process dies at teardown"*. A switch that re-enables a known process-kill is not a diagnostic, it is a liability. |
| `DX12_FG_PROBE_BUFFERS/FMT/EFFECT/FLAGS/SCALING` (5) | `amd_fg.cpp` | Hand-fabricated FFX descriptor probing (`probeSurface`, `probeCreateTex`, `:2338-2540`). Writes through internally-assumed descriptor layouts; only useful to the person who wrote it, and they are done. |
| `DX12_FG_ONLY_GENERATED`, `DX12_FG_NO_SC_VERSION_DESC` | `amd_fg.cpp` | Single-use bring-up experiments. |
| `fsr_radiance_cache.cpp` (1,904 lines) | tree | Offline harness (`runNrcSmokeTest`/`runNrcStrideTest`) compiled into the release DLL; duplicates `nrc_gi.cpp`'s job and (see S11) does not restore command-list state. |
| `nrc_gi_selftest.cpp` (1,069 lines), `rt_hand_denoise_measure.cpp` (920 lines) | tree | Measurement harnesses in the shipping binary. Keep the *source* if you like, drop them from `CMakeLists.txt`. |
| `dx12_raytracing.cpp` (1,168 lines) | tree | The "DXR demo" behind `DX12_RT_DEMO` — a debug overlay that renders a spinning cube in the corner. Real rendering, wrong place: entire RT architecture, for a demo. |
| `*.bak-*` (6 files) | `native/src/` | `amd_fg.cpp.bak-precallback-fix`, `amd_fg.h.bak-…`, `dx12_surface.cpp.bak-…`, `dx12_rt_scene.{cpp,h}.bak-20261209-water-shadow`, `jni_bridge_p68.cpp.bak-…`. Not compiled (wrong extension) — pure noise sitting next to the sources. Delete or move to a `history/` folder. |
| `rt_motion_policy.obj`, `rt_motion_harness.obj` (198 KB) | `native/src/` | Committed build artefacts inside the source directory. |

**Delete on sight — dead code inside live functions:**

* `#if 0` blocks: 3 (one is the entire `DIAG_READBACK_COLOR_TEX` readback in `setVertexBuffer`,
  `dx12_device.cpp:3858-3870`, which also carries a second `#ifdef` inside it).
* `dx12_surface.cpp:30` `#define DIAG_CLEAR_BACKBUFFER_TO_GREEN 0` — a debug switch that, if flipped,
  replaces the whole present path with a green clear.
* Commented-out `//#include "amd_fg.h"` immediately above the real include (`amd_fg.cpp`).

**Keep — they earn their place:** `DX12_LOG_VERBOSE`, `DX12_NATIVE_LOG_FILE`, `DX12_UPSCALER`,
`DX12_FSR4`, `DX12_RT_HAND_DENOISE`, `DX12_RT_DENOISE_SIGNAL`, `DX12_GBUF_*` (4, genuine tuning),
`DX12_DEBUG_LAYER`, `DX12_PROF`, `DX12_CMD_RING`. These are per-user switches for shipped features.

**Risk rating: Medium.** Not a crash source by itself, but ~55 switches means no configuration is
tested, and every one of them is a branch that can drift out of sync with the code it gates.

---

## S10 — Medium: the PSO fast path is a convention-only invariant

**Location:** `dx12_device.cpp:3805-3811` (fast path), and **six** sites that mutate PSO/root signature
without touching `ctx->cachedPso`:

`dx12_surface.cpp:942` (blit), `:1421-1422` (CAS blit), `:1540` (HUD), `dx12_device.cpp:5521-5523`
(framegen kernel), `dx12_raytracing.cpp:462-463` (DXR demo), `amd_fg.cpp:1102-1104` (FG HUD composite —
different list, benign), plus `rt_gbuffer.cpp:786-788` (S1).

**Why it is wrong.** `setPipeline`'s fast path returns early when `pso == ctx->cachedPso`, skipping
`SetGraphicsRootSignature` (`:3815-3816`). That is only sound if *every* mutation of the bound root
signature or PSO either goes through `setPipeline` or clears `cachedPso`. Seven sites do not.
`rebindOwnDrawState` and `dispatchCompute` are patch-ups for individual callers rather than a property
of the API, so each new pass must remember to opt in — and the newest pass (S1) did not.

**Fix (structural, not another patch):** make the cache a *state* rather than a *guess* — clear
`cachedPso` inside `SetPipelineState`-touching helpers, or better, give the context a monotonically
incrementing `stateEpoch` bumped by every direct mutation, and have `setPipeline` compare
`(pso, epoch)`. Failing that, delete the fast path: it exists to save three driver calls per repeated
draw, which is worth far less than the debug-layer-clean invariant.

**Risk rating: Medium** now, **Critical** as a class — it is the bug that already caused a
`DEVICE_HUNG` once in this codebase.

---

## S11 — Medium: two radiance-cache implementations, one of which breaks the state contract

**Location:** `nrc_gi.cpp` (1,951 lines, live) vs `fsr_radiance_cache.cpp` (1,904 lines, harness)

`nrc_gi.cpp` handles the hazard correctly, with a *local copy* of the fix (`bindOurs`, `:1777-1796`,
re-issued at `:1900`). `fsr_radiance_cache.cpp` calls `ffxDispatch` (`:390`, `:1112`, `:1357`) and
**never restores the descriptor heap or root signature at all** — no `SetDescriptorHeaps`, no
`SetComputeRootSignature`, no `rebindOwnDrawState` anywhere in the file. It is safe only because it
builds its own device and queue for offline tests.

Two copies of one feature is the reason the contract drifted. **Fix:** delete `fsr_radiance_cache.cpp`
from the build (S9); refactor `nrc_gi.cpp`'s `bindOurs` to call `rebindOwnDrawState(ctx)` first and then
bind its compute root signature, so the documented rule lives in exactly one place.

**Risk rating: Medium** (dead code today; one bad include away from being live).

---

## S12 — Low: transient draw-heap exhaustion is a hard failure

**Location:** `dx12_device.cpp:263-283` (`allocSrvSlot`), `:270-273` (the flush-and-retry fallback)

When the frame's draw descriptor ring is exhausted, `pushDescriptors` returns a hard error
(`:270` error string with a slot profile) and the draw is dropped. `allocSrvSlot` has a
`flushPendingDeletes()` fallback when the *persistent* heap fills, but the transient ring has none: the
first `dll-diag` comment in the file records the ring being raised 32k → 65k → `×4` under big modpacks,
i.e. this has already been hit twice. Dropping a draw is a visible artifact, and the error is a string
in a log nobody reads at WARN.

**Fix:** treat exhaustion as a `submit + wait` checkpoint and continue, or fail the frame loudly
(status text + one log line per incident count) rather than dropping individual draws.

**Risk rating: Low** (already mitigated by ring size; failure mode is a missing draw, not corruption).

---

## S13 — Low: G-buffer ring metadata and ring-depth inconsistency

**Location:** `rt_gbuffer.cpp:53` (`kSlots = 3`), `:830-853` (accessors), `:71-74` (`gCurrentSlot`)

* The accessors `gbufNormals()` … `gbufMotion()` read `gSlots[gCurrentSlot]` with **no lock**, while
  `gCurrentSlot` is written under `gMtx` (`:814`). Every other piece of slot metadata in this file is
  mutex-protected (`gbufIsReady`, `gbufStatusText`, …), so this is an inconsistency, not a considered
  exception. Benign today because only the render thread touches it — but the whole point of `gMtx`
  here is that the JNI status path runs on another thread.
* `kSlots = 3` here vs `kDrawHeapSections = 4` for the draw heap (`dx12_device.cpp:224`, used at
  `:1834`: `fenceValue % kDrawHeapSections`, "ring x4 for three frames in flight") and
  `kTlasSlotCount = 4` (`dx12_rt_scene.cpp:54`). Ring depths should agree; 3 is the minimum
  and 4 is the safe minimum-plus-one. A `static_assert`-style note or a shared constant would stop the
  next pass from inventing a fifth convention.

**Fix:** take `gMtx` in the accessors (cheap, uncontended); align `kSlots` to 4 or document why not.
**Risk rating: Low.**

---

## Verification of the fix (deliverable 2)

**Definition:** `dx12_device.cpp:3787-3797`, declared at `dx12_device.h:644`. It does exactly two
things: re-binds `gCtx.drawHeap` and clears `cachedPso`/`currentPipeline`. It deliberately does **not**
restore the root signature — that is deferred to the next `setPipeline` — and the header documents that
compute modules must rebind their own root signature afterwards. Correct as designed.

**All `ffxDispatch` call sites and their coverage:**

| # | Provider | Dispatch site | Rebind | Covers failure path? |
|---|---|---|---|---|
| 1 | AMD FG (PrepareV2) | `amd_fg.cpp:2116` | `:2124` | ✅ rebind is *before* the `prepRc != OK` return at `:2141` |
| 2 | FSR 4 upscale | `fsr4_upscale.cpp:1190` | `:1198` | ✅ before `if (!ok) return false` at `:1200`; the SEH-crash path returns through `fsr4Dispatch` and still reaches `:1198` |
| 3 | Ray Regen (denoiser) | `fsr_ray_regeneration.cpp:1968` | `:1974` | ✅ before both `crashed` and `rc != OK` returns |
| 4 | Ray Regen (inverse-model resolve — **new**) | `:2062` | `:2071` | ✅ same-block, no early return between |
| 5 | NGX DLSS MV capture | `ngx_dlss_render.cpp:894` | `:895` via `restoreDrawHeap` (`:463-465`) | ✅ unconditional, immediately after |
| 6 | Hand denoiser (own compute, not ffx) | `rt_hand_denoise.cpp:741`, `:773` | `:782` | ✅ both dispatches precede it; no early return between |
| 7 | NRC GI | `nrc_gi.cpp:1845` | `bindOurs()` `:1900` (local duplicate) | ✅ but see S11 — not the central helper |
| 8 | Radiance cache harness | `fsr_radiance_cache.cpp:1112/1357` | ❌ **none** | Safe only because it owns its own device/queue (S11) |
| 9 | **G-buffer compute** | `rt_gbuffer.cpp:793` | ❌ **none** | **S1 — missing, on the success path** |
| 10 | **Ray Regen NOFFX early-out** | `fsr_ray_regeneration.cpp:1594-1601` | ❌ **none** | **S2 — missing** |

**Conclusions:**

1. **The five originally-named sites are complete and correctly placed** — success *and* failure, in the
   right order relative to their error returns. The brief's "five" is now **six** in the tree
   (`fsr_ray_regeneration.cpp` has two: denoiser + the new resolve, and the new one is correct).
2. **Two real gaps**, both in code newer than the fix: `rt_gbuffer.cpp` (S1) and the NOFFX early-out
   (S2). Reported with exact lines, not edited.
3. **Nothing assumes the fast-path PSO state survives** by *construction* — but six sites assume it does
   not need invalidating (S10). The assumption is the defect.
4. The rule is stated correctly in `dx12_device.h:632-643` and violated in three places
   (`rt_gbuffer`, the NOFFX path, `fsr_radiance_cache`). A comment cannot enforce this; see S10's fix.

---

## What actually limits our image quality

The code is not the bottleneck. These four measured facts are, in order of how much each one costs:

**1. There is no authored material system, so there is no albedo — only an estimate.**
`rt_gbuffer.cpp` derives "diffuse albedo" by dividing the rendered world colour by a forward illuminant
model (`albedo = c / (sun·N·L·vis + ambient)`, `:333-364`). At an estimated normal, from a tonemapped
image, with a hand-tuned ambient constant. That is a *deconvolution of a guess*. It has the right chroma
structure and it is a genuinely clever fallback, but it cannot recover a block's actual reflectance, and
every denoiser and upscaler fed by it inherits the error. The provenance string the code emits
(`:856-868`) is admirably honest: `albedo=ESTIMATED(...)`, `roughness=TABLE(...)`, `material=TABLE(...)`.
Fixing the denoiser will not fix this. **Nothing in the renderer can substitute for data the game never
provides.**

**2. The "G-buffer" is not a G-buffer.** The terrain pass has a single colour attachment — no normal,
no albedo, no material ID — so `rt_gbuffer.cpp` *reconstructs* what a deferred renderer would have
written natively:
* **normals** are derived from depth gradients with a silhouette guard (`:280-305`) — flat-ish surfaces
  are fine, everything else is a plausible lie;
* **roughness** comes from a lookup table (`defaultRoughness`, water = 0.05) with exactly two material
  classes, one of which is water sniffed out of an `R32_FLOAT` mask;
* **specular albedo** is a dielectric constant, `0.04 * (1 - 0.5·roughness)` (`:366-373`), because
  *"there is no metallic/ORM signal in this renderer"* — the comment says it plainly.

So the shading normal used by the denoiser disagrees with the normal used by the rasteriser, and the
specular response is a fiction. Expect edge leaks and smeared highlights; that is the input, not the
denoiser.

**3. Motion vectors are degenerate, not merely camera-only.** The brief says "no per-object motion
vectors". The shipping log goes further: across a 26,000-frame session the motion snapshot is
`maxPx=0.0 p99Px=0.0` with `src=capture` (`dll-diag.log`, last lines) — the capture is reporting *zero
motion*, with 83 forced history resets tracked separately. Camera-only motion already breaks the
temporal assumption for any moving entity; a capture that reads zero while the camera moves breaks it
for the *world*. The code knows: `fsr_ray_regeneration.cpp:1737-1755` contains an explicit
"synthesised zero MV" path that forces a throttled history drop, because *"temporal history cannot be
trusted"*. Every temporal technique here is therefore operating with one working eye.

**4. There is no path tracer, and Ray Regeneration returns ~zero.** The RT pipeline
(`dx12_rt_scene.cpp`) traces *one* thing: sun visibility — a single-ray-per-pixel shadow mask, with
`TRIANGLE_CULL_DISABLE` on every instance (`:1097`) and a cone angle faked per-material. There is no
multi-bounce GI, no path integration, no specular ray. NRC GI (`nrc_gi.cpp`) is the only thing
approaching real light transport and, per the brief, AMD Ray Regeneration currently outputs ~zero —
separately under investigation. Until that returns, the RT pipeline's contribution to the image is one
denoise-able shadow mask.

**What would move the needle, in order:** (a) authored per-block albedo/roughness from the resource pack
— this is the whole ballgame and none of it is GPU code; (b) real per-object motion vectors, which the
client can only get if the render path starts passing per-draw transforms; (c) a real material/GBuffer
attachment from the terrain pass, replacing the estimate; (d) fix the Ray Regeneration zero-output bug;
(e) *then* tune denoisers. Everything currently in the "image quality" backlog is (e).

---

## Appendix A — audit coverage

| File | Lines | Read | Focus |
|---|---|---|---|
| `dx12_device.cpp` | 6,057 | key regions | setPipeline/rebind, transition model, copy paths, deferred deletes, format maps, endCommandList |
| `dx12_device.h` | 905 | 315-730 | state-tracking contract, rebind contract, CommandContext |
| `dx12_surface.cpp` | 1,857 | 1,370-1,580 | swapchain format, blit, HUD, FG/DLSS-G integration |
| `dx12_rt_scene.cpp` | 1,687 | 44-60, 1,019-1,236 | BLAS/TLAS slots, deferred free, rebuildTlas |
| `rt_gbuffer.cpp` | 895 | 1-120, 300-895 | new pass: state, dispatch, slot ring |
| `fsr_ray_regeneration.cpp` | 3,459* | 1,560-2,084 | prepare/denoise/resolve, NOFFX, motion policy |
| `amd_fg.cpp` | 2,641 | 780-960, 1,760-2,144 | HUD shadow ring, PrepareV2, rebind |
| `fsr4_upscale.cpp` | 1,703 | 1,145-1,219 | dispatch + rebind, colour-space flags |
| `rt_hand_denoise.cpp` | 1,001 | 725-809 | dual dispatch + rebind |
| `ngx_dlss_render.cpp` | 1,639 | 400-490, 860-940 | MV compute dispatch + restoreDrawHeap |
| `nrc_gi.cpp`, `fsr_radiance_cache.cpp` | 3,855 | dispatch/bindOurs regions | state restore contract |
| `dx12_raytracing.cpp`, `jni_bridge_gbuffer.cpp`, `dx12_rt_scene.h`, `rt_gbuffer.h` | — | targeted | call-site ordering, contracts |

\* moving target — edited by another agent during the audit.

Not examined in depth (no findings claimed): `dx12_async_*` (bundle/executor/descriptor/fence),
`jni_bridge_p3/p4/p33/p5/p6/p68/p69/p70`, `xess_render.cpp`, `dx12_descriptor_allocator.cpp`,
`nrc_contract.cpp`, `rt_motion_policy.cpp`. The async bundle path (`dx12_async_executor.cpp:58-62`) does
assert the same "parent list owns the heap" rule the rest of this report depends on, which is
consistent with S10.

## Appendix B — full `DX12_*` switch inventory (62 unique)

`DX12_AMD_FG`, `DX12_CMD_RING`, `DX12_DBG_DISABLE_DEPTH`, `DX12_DEBUG_LAYER`, `DX12_DEBUG_VERBOSE`,
`DX12_FG_ASYNC`, `DX12_FG_DEBUG`, `DX12_FG_DEBUG_FLAGS`, `DX12_FG_DEPTH_INFINITE`, `DX12_FG_DLL_DIR`,
`DX12_FG_FLAGS`, `DX12_FG_HUD`, `DX12_FG_INTERP_GATE_PX`, `DX12_FG_JITTER_MODE`, `DX12_FG_JITTER_SIGN`,
`DX12_FG_MV_DISPLAY_RES`, `DX12_FG_MV_JITTER_CANCEL`, `DX12_FG_MV_SCALE`, `DX12_FG_NO_SC_VERSION_DESC`,
`DX12_FG_ONLY_GENERATED`, `DX12_FG_PROBE_BUFFERS`, `DX12_FG_PROBE_EFFECT`, `DX12_FG_PROBE_FLAGS`,
`DX12_FG_PROBE_FMT`, `DX12_FG_PROBE_SCALING`, `DX12_FG_RESET_COUPLING`, `DX12_FG_RESET_HOLD`,
`DX12_FG_TRACE`, `DX12_FG_TRY_WRAP`, `DX12_FG_UI_NO_DOUBLE_BUFFER`, `DX12_FG_UI_STRAIGHT_ALPHA`,
`DX12_FSR4`, `DX12_FSR4_DEBUG`, `DX12_FSR4_DLL_DIR`, `DX12_FSR4_FLAGS`, `DX12_FSR4_HDR`,
`DX12_FSR4_JITTER_SIGN`, `DX12_FSR4_SMOKE_SWEEP`, `DX12_GBUF_AMBIENT`, `DX12_GBUF_DEFAULT_ROUGHNESS`,
`DX12_GBUF_GAMMA`, `DX12_GBUF_SUN`, `DX12_LOG_VERBOSE`, `DX12_NATIVE_LOG_FILE`, `DX12_NRC_DEBUG_LAYER`,
`DX12_NRC_DLL_DIR`, `DX12_NRC_LIVE`, `DX12_PROF`, `DX12_RT_DEMO`, `DX12_RT_DENOISE_ANGULAR_RADIUS`,
`DX12_RT_DENOISE_MOTION_COOLDOWN`, `DX12_RT_DENOISE_MOTION_RESET`, `DX12_RT_DENOISE_MOTION_SOFT`,
`DX12_RT_DENOISE_MOTION_TUNE`, `DX12_RT_DENOISE_NOFFX`, `DX12_RT_DENOISE_PENUMBRA`,
`DX12_RT_DENOISE_SIGNAL`, `DX12_RT_DENOISE_VALIDATE`, `DX12_RT_GBUF_RESOLVE_GAIN`,
`DX12_RT_HAND_DENOISE`, `DX12_RT_HAND_STRENGTH`, `DX12_UPSCALER`.

(62 unique `DX12_*` names. Excluded from the count: the `dx12_dx12_Dx12Native_*` JNI symbol strings and
the `dx12_mc` namespace, which the raw grep also matches.)
