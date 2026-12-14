# JNI ABI v1 — Redstone Render native renderer

**Generated file. Do not edit by hand.** `python renderer/tools/abi/gen_abi.py` regenerates
this document; add `--emit-rust` to regenerate the stub scaffold in
`renderer/crates/native/src/exports/` (the checked-in stubs contain real bodies, so that
step is opt-in).

## Summary

- Java class: `com.xgdt.dx12.dx12.Dx12Native`; every method is `public static native`.
- Java native declarations: **197**.
- Frozen C++ DLL `Java_*` exports: **199** (committed `dumpbin` snapshot `renderer/tools/abi/data/cpp-exports.txt`; source tree at tag `cpp-reference-2026-12-13`, deleted from the working copy at W7).
- Frozen C++ DLL total named exports: **208**; the other **9** are standalone (non-JNI) C test entry points outside ABI v1.
- Rust cdylib (`renderer/out/dx12_mc.dll`) must export the same **199** `Java_*` names; `gen_abi.py --check` gates the source-side contract.
- Orphan exports (native symbol, no Java declaration): **2**.
- Exports with no Java call site outside `Dx12Native.java`: **56** (declared and exported, never invoked by the adapter today).

The ABI is the drop-in replacement contract: same symbol names, same Java descriptors, same JNI
return/parameter categories. A generated Rust stub returns a safe default so the Java adapter
still loads; each wave replaces its stubs with real behaviour.

## Verification (W0 scaffold, recorded 2026-12-13)

- `scripts/build-renderer.ps1`: `cargo build --release` exit 0; produces `renderer/out/dx12_mc.dll`.
- `dumpbin /exports` on the Rust DLL vs the frozen snapshot: **199/199** `Java_*`
  names, `missing=0 extra=0` (`gen_abi.py --verify-dll renderer/out/dx12_mc.dll`).
- Temp-JVM smoke (`System.load` + reflective invoke of every declaration, no Minecraft):
  **197/197** Java natives resolved, 0 failures; `dx12CreateDevice` returned the probe
  string. The 2 orphan symbols are covered by the dumpbin diff only.
- `cargo check --workspace --manifest-path renderer/Cargo.toml`: exit 0.
- No Minecraft launch, GPU lease or factory client tier was used for any of the above.

## Counts

| Target crate | exports |
|---|---|
| `redstone-gpu` | 114 |
| `redstone-passes` | 6 |
| `redstone-rt` | 39 |
| `redstone-ffx` | 23 |
| `redstone-diag` | 4 |
| `redstone-abi` | 2 |
| `redstone-native` | 11 |

| Target wave | exports |
|---|---|
| W1 | 0 |
| W2 | 72 |
| W3 | 10 |
| W4 | 39 |
| W5 | 23 |
| W6 | 55 |

Waves follow `docs/PRODUCT.md` §7: W1 pure leaves, W2 device/heaps/command layer,
W3 raster/HUD/blit passes, W4 DXR/RT, W5 FFX, W6 integration/parity.

W1 owns no JNI export: its deliverables (math, 26.4 packed-vertex decode, stride/format and
descriptor contract types, diagnostics sink) are library code with no Java entry point. The
first exported behaviour lands in W2.

## Findings

### Orphan exports (no Java declaration)

| Export | C++ JNI signature | Current C++ semantics | Disposition |
|---|---|---|---|
| `dx12DrawIndexedIndirectCount` | `(jlong, jlong, jlong, jlong, jlong, jint) -> jboolean` | Records ExecuteIndirect(DrawIndexedInstanced) with a GPU-side count buffer. | ORPHAN: exported by the frozen DLL but has no Java declaration and no Java caller; ABI v1 keeps a false stub |
| `dx12RtGbufferWaterMask` | `(jlong) -> void` | Sets the water-mask texture used by the G-buffer. | ORPHAN: no Java declaration; superseded by the waterMask argument of dx12RtGbufferFrame; ABI v1 keeps a no-op stub |

### Stale declarations (Java declaration with no export)

None: every Java declaration has a matching `Java_*` export in the frozen DLL.

### Non-JNI exports in the frozen DLL

The oracle also defines **9** standalone C entry points (no JNIEnv, no Java
declaration) used by its offline self-test harness. They are outside ABI v1 and the Rust cdylib
does not reproduce them:

`dx12AmdFgProbeStandalone`, `dxrDemoStandalone`, `dxrSmokeTestStandalone`, `fsr4SmokeTestStandalone`, `nrcGiSelfTestStandalone`, `nrcSmokeTestStandalone`, `nrcStrideTestStandalone`, `rtDenoiseSmokeTestStandalone`, `rtHandDenoiseMeasureStandalone`

### Declared but never called (porting-priority evidence)

**56 of 199** exports have zero `Dx12Native.<method>` call sites outside the
declaration class. The frozen DLL still implements them, so ABI v1 keeps the symbols, but they are
not on the critical path for parity and most are listed with wave W6 (permanent stub) rather than
being ported. Counts below are a static grep of `java-mod/src/main/java` at this commit.

| Export | Java call sites | Target crate | Wave | Note |
|---|---|---|---|---|
| `dx12AmdFgReset` | 0 | `redstone-ffx` | W5 | also called from dx12DlssReset on the C++ side |
| `dx12AsyncBundleBegin` | 0 | `redstone-gpu` | W6 | dead parallel-bundle subsystem: 0 Java call sites (audit 2.10); ABI v1 keeps a no-op stub |
| `dx12AsyncBundleDraw` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleDrawIndexed` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleDrawIndexedIndirect` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleEnd` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleRecordPartition` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleRecordPartitionShared` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleSetDescriptorTable` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleSetIndexBuffer` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleSetPipelineState` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncBundleSetVertexBuffer` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncDescriptorAllocate` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncDescriptorGpuHandle` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncDescriptorRegionBase` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncDescriptorWriteCBV` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncDescriptorWriteSRV` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorAddBundle` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorAddTransition` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorCreate` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorDestroy` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorEndFrame` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorIsFrameInProgress` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorLastFenceValue` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorTryBeginFrame` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncExecutorWaitFrame` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncFenceCreate` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncFenceDestroy` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncFenceIsComplete` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncFenceRegisterCallback` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10); the only JNI global-ref callback path |
| `dx12AsyncFenceSignal` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncFenceWait` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncPrepareCBVBuffers` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncPrepareIndexBuffers` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncPrepareTextureViews` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12AsyncRenderIsRecordingReady` | 0 | `redstone-gpu` | W2 | — |
| `dx12BeginCommandListWithWait` | 0 | `redstone-gpu` | W2 | — |
| `dx12CreateHiddenWindow` | 0 | `redstone-gpu` | W2 | 0 Java call sites; kept for device probes |
| `dx12DestroyHiddenWindow` | 0 | `redstone-gpu` | W2 | — |
| `dx12DlssIsFgActive` | 0 | `redstone-native` | W6 | AMD-only product (PRODUCT 6): no NGX path; permanent false stub. 0 Java call sites |
| `dx12DlssIsFgAvailable` | 0 | `redstone-native` | W6 | AMD-only product: permanent false stub |
| `dx12DlssIsSrActive` | 0 | `redstone-native` | W6 | AMD-only product: permanent false stub. 0 Java call sites |
| `dx12DrawIndexedIndirectCount` | 0 | `redstone-abi` | W6 | ORPHAN: exported by the frozen DLL but has no Java declaration and no Java caller; ABI v1 keeps a false stub |
| `dx12ExecuteBundle` | 0 | `redstone-gpu` | W6 | dead: 0 Java call sites (audit 2.10) |
| `dx12GetActiveColorTexture` | 0 | `redstone-gpu` | W2 | 0 Java call sites |
| `dx12GetFsr4Status` | 0 | `redstone-ffx` | W5 | 0 Java call sites |
| `dx12GetNgxStatus` | 0 | `redstone-native` | W6 | AMD-only product: permanent unavailable text. Java UI still queries it until the W6 cleanup |
| `dx12GetXessStatus` | 0 | `redstone-native` | W6 | AMD-only product: permanent unavailable text |
| `dx12RtDenoiseSmokeTest` | 0 | `redstone-rt` | W4 | 0 Java call sites; offline acceptance probe |
| `dx12RtGbufferWaterMask` | 0 | `redstone-abi` | W6 | ORPHAN: no Java declaration; superseded by the waterMask argument of dx12RtGbufferFrame; ABI v1 keeps a no-op stub |
| `dx12RtHandDenoiseMeasure` | 0 | `redstone-rt` | W4 | 0 Java call sites; offline acceptance probe |
| `dx12SetDlssConfig` | 0 | `redstone-native` | W6 | AMD-only product: no NGX path; permanent false stub |
| `dx12SetNgxConfig` | 0 | `redstone-native` | W6 | AMD-only product: permanent no-op stub |
| `dx12SetXessConfig` | 0 | `redstone-native` | W6 | AMD-only product: no XeSS path; permanent false stub |
| `dx12XessIsActive` | 0 | `redstone-native` | W6 | AMD-only product: permanent false stub. 0 Java call sites |
| `dx12XessIsAvailable` | 0 | `redstone-native` | W6 | AMD-only product: permanent false stub. 0 Java call sites |

### Documentation drift

Pre-W2 docs claimed **173 exports**; `AGENTS.md`/`docs/PRODUCT.md` now state the measured 197/199
exports. Measured on the frozen tag: **197** Java declarations, **199**
`Java_*` exports, **2** orphans. The 173 figure is stale; the two orphan symbols are
the entire difference between the Java declaration count and the export count.

The orphan symbols have no Java caller in this tree. They are retained as no-op ABI v1 stubs
so the symbol set stays byte-identical to the oracle; W6 decides whether they stay permanent
no-ops or are dropped from the contract together with a Java-side change.

## Regeneration

```powershell
# refresh the raw DLL export snapshot from a tag check-out (MSVC/dumpbin required)
#   git worktree add ..\cpp-oracle cpp-reference-2026-12-13
#   python renderer/tools/abi/gen_abi.py --dump-exports --dll ..\cpp-oracle\native\out\dx12_mc.dll
# regenerate renderer/docs/ABI.md (add --emit-rust only to rebuild the stub scaffold)
python renderer/tools/abi/gen_abi.py
# contract check (Java declarations vs frozen export snapshot vs manifest)
python renderer/tools/abi/gen_abi.py --check
# build the cdylib and diff its exports against the frozen C++ DLL
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
```

The checked-in raw dump is `renderer/tools/abi/data/cpp-exports.txt`; the curated metadata
(one-line semantics, target crate, target wave) is `renderer/tools/abi/abi_manifest.json`.

## W7 provenance

The C++ tree (`native/`) and its build lane were deleted at W7 (2026-12-14). The
`--check` mode therefore reads the committed export snapshot and manifest only; it does
not need `native/src/`. A tag check-out can still be supplied with `--cpp-src` to parse
the frozen JNI bridges, and the two orphan signatures are stored in the manifest so
regeneration works without the tree.

## Java contract notes

- All declarations are `public static native`, so the second JNI argument is always the class
  (`JClass`), never `this` (`JObject`).
- `String` marshals as a JNI UTF-8 `jstring` (`NewStringUTF` on the C++ side). The C++ side almost
  never returns null; Java callers log these strings, so a null stub degrades to a log line
  rather than an exception. `dx12CreateDevice` is the exception and returns a probe string.
- `ByteBuffer` (`dx12MapBuffer`) is a direct buffer over mapped D3D12 memory
  (`NewDirectByteBuffer`); the buffer borrows the mapping, so `dx12UnmapBuffer` must stay paired.
- Array parameters (`float[] camera` = 86 floats, descriptor `int[]`/`long[]` parallel arrays) are
  borrowed for the call only. The callee must never infer a binding count from array length
  (`dx12PushDescriptors` passes `count` explicitly for exactly this reason).
- Handles (`long`) are raw COM / `Dx12Object*` pointers. `0` means absent; validity ends with the
  owning Java object or native resource. The Rust renderer keeps the same rule (`redstone-abi`).
- `dx12RtGbufferWaterMask(long)` is superseded by the `waterMask` parameter of
  `dx12RtGbufferFrame`; it stays an ABI v1 stub until W4 decides whether to wire it.
- Java `boolean` maps to JNI `jboolean` (unsigned 8-bit), so Rust stubs must return `JNI_FALSE`
  (0), not a Rust `bool`.

## Inventory

| # | Java symbol | Java declaration | JNI signature | C++ semantics (frozen) | Target crate | Wave | Java callers |
|---|---|---|---|---|---|---|---|
| 1 | `dx12AcquireSurface` | `public static native boolean dx12AcquireSurface(long surface)` | `(J)Z` | Acquires the next swapchain back buffer for the surface (waits on the buffer's fence). | `redstone-gpu` | W2 | 2 |
| 2 | `dx12AmdFgIsActive` | `public static native boolean dx12AmdFgIsActive()` | `()Z` | True when the AMD FG swapchain is attached, the context exists and this frame has inputs. | `redstone-ffx` | W5 | 1 |
| 3 | `dx12AmdFgReset` | `public static native void dx12AmdFgReset()` | `()V` | Asks AMD Frame Generation to reset its temporal history on the next frame. | `redstone-ffx` | W5 | 0 |
| 4 | `dx12AsyncBundleBegin` | `public static native boolean dx12AsyncBundleBegin(long pool, int worker, int frameSlot, long frameValue)` | `(JIIJ)Z` | Starts a worker bundle recording slot (D3D12 bundle allocator + list). | `redstone-gpu` | W6 | 0 |
| 5 | `dx12AsyncBundleDraw` | `public static native boolean dx12AsyncBundleDraw(long pool, int worker, int vertexCount, int instanceCount, int firstVertex, int firstInstance)` | `(JIIIII)Z` | Records DrawInstanced into a worker bundle. | `redstone-gpu` | W6 | 0 |
| 6 | `dx12AsyncBundleDrawIndexed` | `public static native boolean dx12AsyncBundleDrawIndexed(long pool, int worker, int indexCount, int instanceCount, int firstIndex, int baseVertex, int firstInstance)` | `(JIIIIII)Z` | Records DrawIndexedInstanced into a worker bundle. | `redstone-gpu` | W6 | 0 |
| 7 | `dx12AsyncBundleDrawIndexedIndirect` | `public static native boolean dx12AsyncBundleDrawIndexedIndirect(long pool, int worker, long commands, long offset, int drawCount)` | `(JIJJI)Z` | Records ExecuteIndirect(DrawIndexedInstanced) into a worker bundle. | `redstone-gpu` | W6 | 0 |
| 8 | `dx12AsyncBundleEnd` | `public static native long dx12AsyncBundleEnd(long pool, int worker)` | `(JI)J` | Closes the worker bundle and returns the ID3D12GraphicsCommandList* handle. | `redstone-gpu` | W6 | 0 |
| 9 | `dx12AsyncBundlePoolCreate` | `public static native long dx12AsyncBundlePoolCreate(int workerCount)` | `(I)J` | Creates a bundle recorder pool (one allocator + command list per worker). | `redstone-gpu` | W6 | 1 |
| 10 | `dx12AsyncBundlePoolDestroy` | `public static native void dx12AsyncBundlePoolDestroy(long pool)` | `(J)V` | Destroys a bundle recorder pool. | `redstone-gpu` | W6 | 1 |
| 11 | `dx12AsyncBundleRecordPartition` | `public static native boolean dx12AsyncBundleRecordPartition(long alloc, long pool, int worker, int baseSlot, int bc, int startDraw, int count, int[] bType, long[] bBuf, long[] bOff, long[] bLen, long[] bView, long[] idxBuf, int[] idxType, int[] idxCount, int[] firstIdx, int[] baseVert, int[] vbSlot, long[] vbBuf, long[] vbOff, int[] vbStride)` | `(JJIIIII[I[J[J[J[J[J[I[I[I[I[I[J[J[I)Z` | Batches per-draw descriptor writes, root table, index/vertex buffers and DrawIndexedInstanced(1) into one JNI call. | `redstone-gpu` | W6 | 0 |
| 12 | `dx12AsyncBundleRecordPartitionShared` | `public static native boolean dx12AsyncBundleRecordPartitionShared(long alloc, long pool, int worker, int baseSlot, int bc, int startDraw, int count, int[] bType, long[] bBuf, long[] bOff, long[] bLen, long[] bView, long[] idxBuf, int[] idxType, int[] idxCount, int[] firstIdx, int[] baseVert, int[] vbSlot, long[] vbBuf, long[] vbOff, int[] vbStride)` | `(JJIIIII[I[J[J[J[J[J[I[I[I[I[I[J[J[I)Z` | Same batch as RecordPartition but writes each shared descriptor block once per draw batch. | `redstone-gpu` | W6 | 0 |
| 13 | `dx12AsyncBundleSetDescriptorTable` | `public static native boolean dx12AsyncBundleSetDescriptorTable(long pool, int worker, int slot, long gpuHandle)` | `(JIIJ)Z` | Sets a root descriptor table by GPU handle inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 14 | `dx12AsyncBundleSetIndexBuffer` | `public static native boolean dx12AsyncBundleSetIndexBuffer(long pool, int worker, long buffer, int indexType)` | `(JIJI)Z` | Sets the index buffer view inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 15 | `dx12AsyncBundleSetPipelineState` | `public static native boolean dx12AsyncBundleSetPipelineState(long pool, int worker, long pipeline, boolean hasDepth)` | `(JIJZ)Z` | Binds a PSO and its root signature inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 16 | `dx12AsyncBundleSetVertexBuffer` | `public static native boolean dx12AsyncBundleSetVertexBuffer(long pool, int worker, int slot, long buffer, long offset, int stride)` | `(JIIJJI)Z` | Sets a vertex buffer view inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 17 | `dx12AsyncCurrentFrameSlot` | `public static native int dx12AsyncCurrentFrameSlot(long ctx)` | `(J)I` | Current draw-heap frame slot (fenceValue % 4) used to partition descriptors. | `redstone-gpu` | W6 | 1 |
| 18 | `dx12AsyncCurrentFrameValue` | `public static native long dx12AsyncCurrentFrameValue(long ctx)` | `(J)J` | Current context fence value used as the bundle allocator frame counter. | `redstone-gpu` | W6 | 1 |
| 19 | `dx12AsyncDescriptorAllocate` | `public static native int dx12AsyncDescriptorAllocate(long alloc, int frameSlot, int worker, int count)` | `(JIII)I` | Allocates count contiguous descriptor slots in a (frameSlot, worker) region; -1 when exhausted. | `redstone-gpu` | W6 | 0 |
| 20 | `dx12AsyncDescriptorCreate` | `public static native long dx12AsyncDescriptorCreate(int workerCount)` | `(I)J` | Partitions the draw heap into disjoint per-(frameSlot, worker) regions for concurrent descriptor writes. | `redstone-gpu` | W6 | 1 |
| 21 | `dx12AsyncDescriptorDestroy` | `public static native void dx12AsyncDescriptorDestroy(long alloc)` | `(J)V` | Destroys the partitioned allocator and restores the synchronous ring reserve. | `redstone-gpu` | W6 | 1 |
| 22 | `dx12AsyncDescriptorGpuHandle` | `public static native long dx12AsyncDescriptorGpuHandle(long alloc, int slot)` | `(JI)J` | GPU descriptor handle for an absolute draw-heap slot. | `redstone-gpu` | W6 | 0 |
| 23 | `dx12AsyncDescriptorRegionBase` | `public static native int dx12AsyncDescriptorRegionBase(long alloc, int frameSlot, int worker)` | `(JII)I` | Base slot of a (frameSlot, worker) descriptor region; -1 out of range. | `redstone-gpu` | W6 | 0 |
| 24 | `dx12AsyncDescriptorResetFrame` | `public static native void dx12AsyncDescriptorResetFrame(long alloc, int frameSlot)` | `(JI)V` | Resets the per-worker allocation cursors of one frame slot. | `redstone-gpu` | W6 | 1 |
| 25 | `dx12AsyncDescriptorWriteCBV` | `public static native boolean dx12AsyncDescriptorWriteCBV(long alloc, int slot, long buffer, long offset, long size)` | `(JIJJJ)Z` | Writes a constant-buffer view into a partitioned descriptor slot. | `redstone-gpu` | W6 | 0 |
| 26 | `dx12AsyncDescriptorWriteSRV` | `public static native boolean dx12AsyncDescriptorWriteSRV(long alloc, int slot, long view)` | `(JIJ)Z` | Copies an existing texture-view descriptor into a partitioned slot. | `redstone-gpu` | W6 | 0 |
| 27 | `dx12AsyncExecutorAddBundle` | `public static native boolean dx12AsyncExecutorAddBundle(long exec, long bundle)` | `(JJ)Z` | Queues a recorded bundle for ordered replay on the main command list. | `redstone-gpu` | W6 | 0 |
| 28 | `dx12AsyncExecutorAddTransition` | `public static native boolean dx12AsyncExecutorAddTransition(long exec, long object, int stateBefore, int stateAfter)` | `(JJII)Z` | Adds a resource transition to the main command list. | `redstone-gpu` | W6 | 0 |
| 29 | `dx12AsyncExecutorCreate` | `public static native long dx12AsyncExecutorCreate()` | `()J` | Creates the main command-list executor (kFramesInFlight allocators/lists + fence). | `redstone-gpu` | W6 | 0 |
| 30 | `dx12AsyncExecutorDestroy` | `public static native void dx12AsyncExecutorDestroy(long exec)` | `(J)V` | Destroys the main command-list executor. | `redstone-gpu` | W6 | 0 |
| 31 | `dx12AsyncExecutorEndFrame` | `public static native long dx12AsyncExecutorEndFrame(long exec)` | `(J)J` | Closes and submits the executor frame; returns the submit fence value. | `redstone-gpu` | W6 | 0 |
| 32 | `dx12AsyncExecutorIsFrameInProgress` | `public static native boolean dx12AsyncExecutorIsFrameInProgress(long exec)` | `(J)Z` | True while the executor has an open frame. | `redstone-gpu` | W6 | 0 |
| 33 | `dx12AsyncExecutorLastFenceValue` | `public static native long dx12AsyncExecutorLastFenceValue(long exec)` | `(J)J` | Fence value of the executor's last submit. | `redstone-gpu` | W6 | 0 |
| 34 | `dx12AsyncExecutorTryBeginFrame` | `public static native boolean dx12AsyncExecutorTryBeginFrame(long exec)` | `(J)Z` | Non-blocking begin of an executor frame; false when the previous frame is unfinished. | `redstone-gpu` | W6 | 0 |
| 35 | `dx12AsyncExecutorWaitFrame` | `public static native boolean dx12AsyncExecutorWaitFrame(long exec, long fenceValue, long timeoutMs)` | `(JJJ)Z` | Blocks until the executor fence reaches a value (timeoutMs 0 = infinite). | `redstone-gpu` | W6 | 0 |
| 36 | `dx12AsyncFenceCreate` | `public static native long dx12AsyncFenceCreate()` | `()J` | Creates a fence manager (ID3D12Fence + monitor thread). | `redstone-gpu` | W6 | 0 |
| 37 | `dx12AsyncFenceDestroy` | `public static native void dx12AsyncFenceDestroy(long mgr)` | `(J)V` | Destroys a fence manager. | `redstone-gpu` | W6 | 0 |
| 38 | `dx12AsyncFenceIsComplete` | `public static native boolean dx12AsyncFenceIsComplete(long mgr, long value)` | `(JJ)Z` | True when the manager fence has reached the value. | `redstone-gpu` | W6 | 0 |
| 39 | `dx12AsyncFenceRegisterCallback` | `public static native boolean dx12AsyncFenceRegisterCallback(long mgr, long value, Dx12FenceCallback callback, long timeoutMs)` | `(JJLcom/xgdt/dx12/dx12/Dx12FenceCallback;J)Z` | Registers a Java Dx12FenceCallback invoked off-thread when the fence value completes. | `redstone-gpu` | W6 | 0 |
| 40 | `dx12AsyncFenceSignal` | `public static native boolean dx12AsyncFenceSignal(long mgr, long value)` | `(JJ)Z` | Signals the manager fence with a value. | `redstone-gpu` | W6 | 0 |
| 41 | `dx12AsyncFenceWait` | `public static native boolean dx12AsyncFenceWait(long mgr, long value, long timeoutMs)` | `(JJJ)Z` | Blocks until the manager fence reaches a value. | `redstone-gpu` | W6 | 0 |
| 42 | `dx12AsyncPrepareCBVBuffers` | `public static native boolean dx12AsyncPrepareCBVBuffers(long ctx, long[] buffers)` | `(J[J)Z` | Transitions a batch of buffers to VERTEX_AND_CONSTANT_BUFFER on the main list before bundle replay. | `redstone-gpu` | W6 | 0 |
| 43 | `dx12AsyncPrepareIndexBuffers` | `public static native boolean dx12AsyncPrepareIndexBuffers(long ctx, long[] buffers)` | `(J[J)Z` | Transitions a batch of buffers to INDEX_BUFFER on the main list before bundle replay. | `redstone-gpu` | W6 | 0 |
| 44 | `dx12AsyncPrepareTextureViews` | `public static native boolean dx12AsyncPrepareTextureViews(long ctx, long[] views)` | `(J[J)Z` | Transitions a batch of texture views to SHADER_RESOURCE on the main list before bundle replay. | `redstone-gpu` | W6 | 0 |
| 45 | `dx12AsyncRenderBeginFrame` | `public static native boolean dx12AsyncRenderBeginFrame(long ctx)` | `(J)Z` | Asks the async render thread to acquire the surface and start a frame; false when the previous frame is unfinished. | `redstone-gpu` | W2 | 1 |
| 46 | `dx12AsyncRenderIsRecordingReady` | `public static native boolean dx12AsyncRenderIsRecordingReady(long ctx)` | `(J)Z` | True once the async render thread reached the recording-ready barrier. | `redstone-gpu` | W2 | 0 |
| 47 | `dx12AsyncRenderWaitComplete` | `public static native boolean dx12AsyncRenderWaitComplete(long ctx, long timeoutMs)` | `(JJ)Z` | Blocks until the async render frame is submitted and presented (or times out). | `redstone-gpu` | W2 | 1 |
| 48 | `dx12AsyncRenderWaitRecordingReady` | `public static native boolean dx12AsyncRenderWaitRecordingReady(long ctx, long timeoutMs)` | `(JJ)Z` | Blocks until the async render thread reaches the recording-ready barrier. | `redstone-gpu` | W2 | 1 |
| 49 | `dx12AsyncSendCommandsReady` | `public static native boolean dx12AsyncSendCommandsReady(long ctx)` | `(J)Z` | Signals the async render thread that command recording is complete. | `redstone-gpu` | W2 | 1 |
| 50 | `dx12BeginCommandList` | `public static native void dx12BeginCommandList(long ctx)` | `(J)V` | Resets the context allocator and opens its command list. | `redstone-gpu` | W2 | 4 |
| 51 | `dx12BeginCommandListWithWait` | `public static native void dx12BeginCommandListWithWait(long ctx, long waitForValue)` | `(JJ)V` | Opens a command list after blocking on the queue fence value (0 = no wait). | `redstone-gpu` | W2 | 0 |
| 52 | `dx12BeginRenderPass` | `public static native void dx12BeginRenderPass(long ctx, long[] colorTextures, int[] colorMips, byte[] colorClearFlags, float[] clearColors, long depthTexture, int depthMip, byte depthClearFlag, double depthClearValue, int x, int y, int w, int h)` | `(J[J[I[B[FJIBDIIII)V` | Creates RTV/DSV descriptors, transitions attachments, sets targets/viewport/scissor and optional clears. | `redstone-gpu` | W2 | 9 |
| 53 | `dx12BlitSurface` | `public static native void dx12BlitSurface(long ctx, long surface, long texture)` | `(JJJ)V` | Copies a texture into the acquired back buffer on the context's open command list. | `redstone-passes` | W3 | 2 |
| 54 | `dx12ClearAsyncRenderCtx` | `public static native void dx12ClearAsyncRenderCtx()` | `()V` | Clears the global async render context handle (Java-side timeout recovery). | `redstone-gpu` | W2 | 1 |
| 55 | `dx12ClearColorTexture` | `public static native void dx12ClearColorTexture(long ctx, long texture, float r, float g, float b, float a)` | `(JJFFFF)V` | Records a full-texture colour clear. | `redstone-gpu` | W2 | 4 |
| 56 | `dx12ClearColorTextureRegion` | `public static native void dx12ClearColorTextureRegion(long ctx, long texture, float r, float g, float b, float a, int x, int y, int w, int h)` | `(JJFFFFIIII)V` | Records a rectangular colour clear (GUI item-atlas stale-slot path). | `redstone-gpu` | W2 | 1 |
| 57 | `dx12ClearDepthTexture` | `public static native void dx12ClearDepthTexture(long ctx, long texture, double depth)` | `(JJD)V` | Records a full-texture depth clear. | `redstone-gpu` | W2 | 2 |
| 58 | `dx12ClearDepthTextureRegion` | `public static native void dx12ClearDepthTextureRegion(long ctx, long texture, double depth, int x, int y, int w, int h)` | `(JJDIIII)V` | Records a rectangular depth clear. | `redstone-gpu` | W2 | 1 |
| 59 | `dx12ConfigureSurface` | `public static native boolean dx12ConfigureSurface(long surface, int width, int height, int presentMode)` | `(JIII)Z` | ResizeBuffers to width x height with the given present mode. | `redstone-gpu` | W2 | 2 |
| 60 | `dx12CopyBuffer` | `public static native void dx12CopyBuffer(long ctx, long src, long srcOffset, long dst, long dstOffset, long size)` | `(JJJJJJ)V` | Records CopyBufferRegion. | `redstone-gpu` | W2 | 4 |
| 61 | `dx12CopyBufferToTexture` | `public static native void dx12CopyBufferToTexture(long ctx, long srcBuf, long srcOffset, int srcWidth, int srcHeight, long dstTex, int mip, int layer, int dstX, int dstY, int w, int h)` | `(JJJIIJIIIIII)V` | Copies a (possibly padded) source buffer sub-rect into a texture. | `redstone-gpu` | W2 | 1 |
| 62 | `dx12CopyTextureToBuffer` | `public static native void dx12CopyTextureToBuffer(long ctx, long srcTex, int mip, int layer, int srcX, int srcY, int w, int h, long dstBuf, long dstOffset)` | `(JJIIIIIIJJ)V` | Copies a texture sub-rect into a 256-byte-row-pitch readback buffer. | `redstone-gpu` | W2 | 1 |
| 63 | `dx12CopyTextureToTexture` | `public static native void dx12CopyTextureToTexture(long ctx, long srcTex, long dstTex, int mip, int layer, int srcX, int srcY, int dstX, int dstY, int w, int h)` | `(JJJIIIIIIII)V` | Copies a texture sub-rect into another texture. | `redstone-gpu` | W2 | 2 |
| 64 | `dx12CreateBuffer` | `public static native long dx12CreateBuffer(int usage, long size)` | `(IJ)J` | Creates a buffer and returns a Dx12Object* handle (0 + Java exception on failure). | `redstone-gpu` | W2 | 1 |
| 65 | `dx12CreateCommandEncoder` | `public static native long dx12CreateCommandEncoder()` | `()J` | Creates a CommandContext* (allocator, command list, fence). | `redstone-gpu` | W2 | 2 |
| 66 | `dx12CreateComputePipeline` | `public static native long dx12CreateComputePipeline(byte[] cs, int srvCount, int uavCount, int constCount)` | `([BIII)J` | Compiles an HLSL cs_5_1 entry and builds its root signature + PSO (b0 constants, t/u table). | `redstone-passes` | W3 | 2 |
| 67 | `dx12CreateDevice` | `public static native String dx12CreateDevice()` | `()Ljava/lang/String;` | Creates the D3D12 device/queue/heaps, runs the resource self-test and returns adapter + feature level + result. | `redstone-gpu` | W2 | 3 |
| 68 | `dx12CreateGraphicsPipeline` | `public static native long dx12CreateGraphicsPipeline(ByteBuffer desc)` | `(Ljava/nio/ByteBuffer;)J` | Parses the packed descriptor buffer, compiles VS/PS and builds the root signature + with/without-depth PSO pair. | `redstone-gpu` | W2 | 4 |
| 69 | `dx12CreateHiddenWindow` | `public static native long dx12CreateHiddenWindow(int width, int height)` | `(II)J` | Creates a hidden Win32 window and returns its HWND. | `redstone-gpu` | W2 | 0 |
| 70 | `dx12CreateQueryPool` | `public static native long dx12CreateQueryPool(int size)` | `(I)J` | Creates a timestamp query pool. | `redstone-gpu` | W2 | 1 |
| 71 | `dx12CreateSampler` | `public static native long dx12CreateSampler(int addressU, int addressV, int minFilter, int magFilter, int maxAnisotropy, float maxLod)` | `(IIIIIF)J` | Creates a static sampler object handle. | `redstone-gpu` | W2 | 1 |
| 72 | `dx12CreateSurface` | `public static native long dx12CreateSurface(long hwnd)` | `(J)J` | Creates a DXGI flip swapchain for an HWND and returns Dx12Surface*. | `redstone-gpu` | W2 | 2 |
| 73 | `dx12CreateTexture` | `public static native long dx12CreateTexture(int usage, int format, int width, int height, int depthOrLayers, int mipLevels)` | `(IIIIII)J` | Creates a texture (usage, format, dimensions, layers, mips) and returns Dx12Object*. | `redstone-gpu` | W2 | 1 |
| 74 | `dx12CreateTextureView` | `public static native long dx12CreateTextureView(long textureHandle, int baseMipLevel, int mipLevels)` | `(JII)J` | Creates a mip-sliced texture view Dx12Object*. | `redstone-gpu` | W2 | 1 |
| 75 | `dx12DestroyAsyncRenderer` | `public static native void dx12DestroyAsyncRenderer()` | `()V` | Destroys the async render thread and its events. | `redstone-gpu` | W2 | 1 |
| 76 | `dx12DestroyCommandEncoder` | `public static native void dx12DestroyCommandEncoder(long ctx)` | `(J)V` | Destroys a CommandContext. | `redstone-gpu` | W2 | 2 |
| 77 | `dx12DestroyComputePipeline` | `public static native void dx12DestroyComputePipeline(long pipeline)` | `(J)V` | Destroys a compute pipeline. | `redstone-passes` | W3 | 1 |
| 78 | `dx12DestroyHiddenWindow` | `public static native void dx12DestroyHiddenWindow(long hwnd)` | `(J)V` | Destroys a hidden window. | `redstone-gpu` | W2 | 0 |
| 79 | `dx12DestroyPipeline` | `public static native void dx12DestroyPipeline(long pipeline)` | `(J)V` | Destroys a graphics pipeline (root signature + PSOs). | `redstone-gpu` | W2 | 20 |
| 80 | `dx12DestroyQueryPool` | `public static native void dx12DestroyQueryPool(long pool)` | `(J)V` | Destroys a query pool. | `redstone-gpu` | W2 | 1 |
| 81 | `dx12DestroyResource` | `public static native void dx12DestroyResource(long handle)` | `(J)V` | Destroys any Dx12Object* created by the create* methods. | `redstone-gpu` | W2 | 5 |
| 82 | `dx12DestroySurface` | `public static native void dx12DestroySurface(long surface)` | `(J)V` | Destroys a swapchain surface. | `redstone-gpu` | W2 | 2 |
| 83 | `dx12DispatchCompute` | `public static native String dx12DispatchCompute(long ctx, long pipeline, int[] constants, long[] srvBuffers, int[] srvOffsets, int[] srvCounts, int[] srvStrides, long[] uavBuffers, int[] uavOffsets, int[] uavCounts, int[] uavStrides, int groupX, int groupY, int groupZ)` | `(JJ[I[J[I[I[I[J[I[I[IIII)Ljava/lang/String;` | Binds packed SRV/UAV structured-buffer views and records one compute Dispatch. | `redstone-passes` | W3 | 2 |
| 84 | `dx12DlssBeginFrame` | `public static native void dx12DlssBeginFrame(boolean active, boolean notRenderingGameFrames)` | `(ZZ)V` | Starts the per-frame depth/camera capture that feeds DLSS and the AMD temporal paths. | `redstone-ffx` | W5 | 2 |
| 85 | `dx12DlssCaptureFrame` | `public static native boolean dx12DlssCaptureFrame(long ctx, long surface, long depthTex, float[] data)` | `(JJJ[F)Z` | Captures depth + a 98-float camera block and generates motion vectors in the shared capture path. | `redstone-ffx` | W5 | 1 |
| 86 | `dx12DlssIsFgActive` | `public static native boolean dx12DlssIsFgActive()` | `()Z` | True when NGX DLSS frame generation is active. | `redstone-native` | W6 | 0 |
| 87 | `dx12DlssIsFgAvailable` | `public static native boolean dx12DlssIsFgAvailable()` | `()Z` | True when NGX DLSS frame generation is available. | `redstone-native` | W6 | 0 |
| 88 | `dx12DlssIsSrActive` | `public static native boolean dx12DlssIsSrActive()` | `()Z` | True when NGX DLSS super resolution is active. | `redstone-native` | W6 | 0 |
| 89 | `dx12DlssIsSrAvailable` | `public static native boolean dx12DlssIsSrAvailable()` | `()Z` | True when NGX DLSS super resolution is available. | `redstone-native` | W6 | 1 |
| 90 | `dx12DlssReset` | `public static native void dx12DlssReset()` | `()V` | Resets DLSS temporal history and the AMD FG history on scene/size/config changes. | `redstone-ffx` | W5 | 1 |
| 91 | `dx12Draw` | `public static native boolean dx12Draw(long ctx, int vertexCount, int instanceCount, int firstVertex, int firstInstance)` | `(JIIII)Z` | Records DrawInstanced on the open pass. | `redstone-gpu` | W2 | 8 |
| 92 | `dx12DrawIndexed` | `public static native boolean dx12DrawIndexed(long ctx, int indexCount, int instanceCount, int firstIndex, int baseVertex, int firstInstance)` | `(JIIIII)Z` | Records DrawIndexedInstanced on the open pass. | `redstone-gpu` | W2 | 3 |
| 93 | `dx12DrawIndexedIndirect` | `public static native boolean dx12DrawIndexedIndirect(long ctx, long commands, long offset, int drawCount)` | `(JJJI)Z` | Records ExecuteIndirect(DrawIndexedInstanced). | `redstone-gpu` | W2 | 2 |
| 94 | `dx12DrawIndexedIndirectCount` | — (no Java declaration) | `(jlong, jlong, jlong, jlong, jlong, jint) -> jboolean` | Records ExecuteIndirect(DrawIndexedInstanced) with a GPU-side count buffer. | `redstone-abi` | W6 | 0 |
| 95 | `dx12DrawIndirect` | `public static native boolean dx12DrawIndirect(long ctx, long commands, long offset, int drawCount)` | `(JJJI)Z` | Records ExecuteIndirect(DrawInstanced). | `redstone-gpu` | W2 | 1 |
| 96 | `dx12DumpSurfaceToPpm` | `public static native boolean dx12DumpSurfaceToPpm(long surface, String path)` | `(JLjava/lang/String;)Z` | Waits idle and writes the presented swapchain back buffer to a P6 PPM file. | `redstone-diag` | W3 | 2 |
| 97 | `dx12DumpTextureToFile` | `public static native void dx12DumpTextureToFile(long texHandle, String tag)` | `(JLjava/lang/String;)V` | Dumps a texture to dx12_dump_<tag>.bmp and logs an ASCII thumbnail. | `redstone-diag` | W3 | 3 |
| 98 | `dx12EndCommandList` | `public static native void dx12EndCommandList(long ctx)` | `(J)V` | Closes the open command list. | `redstone-gpu` | W2 | 1 |
| 99 | `dx12EndRenderPass` | `public static native void dx12EndRenderPass(long ctx)` | `(J)V` | Ends the current render pass. | `redstone-gpu` | W2 | 10 |
| 100 | `dx12EnumerateAdapters` | `public static native String dx12EnumerateAdapters()` | `()Ljava/lang/String;` | Returns a JSON array describing the DXGI adapters. | `redstone-gpu` | W2 | 1 |
| 101 | `dx12ExecuteBundle` | `public static native boolean dx12ExecuteBundle(long ctx, long bundle)` | `(JJ)Z` | Replays a recorded bundle on the main command list and invalidates the PSO cache. | `redstone-gpu` | W6 | 0 |
| 102 | `dx12Fsr4IsActive` | `public static native boolean dx12Fsr4IsActive()` | `()Z` | True when the FSR4 context exists and its config is enabled. | `redstone-ffx` | W5 | 1 |
| 103 | `dx12Fsr4IsAvailable` | `public static native boolean dx12Fsr4IsAvailable()` | `()Z` | True when the AMD FSR4 DLL is loaded and the device can create a context. | `redstone-ffx` | W5 | 1 |
| 104 | `dx12Fsr4Present` | `public static native boolean dx12Fsr4Present(long ctx, long surface, long colorTex, long depthTex, long mvTex, int renderW, int renderH)` | `(JJJJJII)Z` | Upscales the render-resolution colour into the acquired back buffer before present; false leaves normal present in charge. | `redstone-ffx` | W5 | 1 |
| 105 | `dx12Fsr4SetConfig` | `public static native void dx12Fsr4SetConfig(boolean enabled, int quality)` | `(ZI)V` | Pushes FSR4 enabled + quality preset (0 NativeAA .. 4 UltraPerformance). | `redstone-ffx` | W5 | 1 |
| 106 | `dx12Fsr4SetPresentInputs` | `public static native void dx12Fsr4SetPresentInputs(long depthTex, long mvTex, int renderW, int renderH)` | `(JJII)V` | Pushes the present-path depth/motion-vector handles and render resolution. | `redstone-ffx` | W5 | 1 |
| 107 | `dx12GetActiveColorTexture` | `public static native long dx12GetActiveColorTexture(long ctx)` | `(J)J` | Returns the first live colour attachment of the current pass, or 0 outside a pass. | `redstone-gpu` | W2 | 0 |
| 108 | `dx12GetActiveSurfaceHandle` | `public static native long dx12GetActiveSurfaceHandle()` | `()J` | Returns the currently active surface handle. | `redstone-gpu` | W2 | 4 |
| 109 | `dx12GetAmdFgStatus` | `public static native String dx12GetAmdFgStatus()` | `()Ljava/lang/String;` | One-line AMD FG status plus rendered/presented frame counters. | `redstone-ffx` | W5 | 1 |
| 110 | `dx12GetBackBufferHandle` | `public static native long dx12GetBackBufferHandle(long surface)` | `(J)J` | Returns the native resource pointer of the acquired back buffer. | `redstone-gpu` | W2 | 1 |
| 111 | `dx12GetCapabilities` | `public static native String dx12GetCapabilities()` | `()Ljava/lang/String;` | Returns the DX12 Ultimate capability summary (feature level, DXR, mesh shaders, VRS, sampler feedback). | `redstone-gpu` | W2 | 2 |
| 112 | `dx12GetDeviceHandle` | `public static native long dx12GetDeviceHandle()` | `()J` | Returns the global ID3D12Device* pointer (0 = uninitialised). | `redstone-gpu` | W2 | 1 |
| 113 | `dx12GetFenceValue` | `public static native long dx12GetFenceValue(long ctx)` | `(J)J` | Current global queue fence value. | `redstone-gpu` | W2 | 2 |
| 114 | `dx12GetFsr4Status` | `public static native String dx12GetFsr4Status()` | `()Ljava/lang/String;` | One-line FSR4 status text. | `redstone-ffx` | W5 | 0 |
| 115 | `dx12GetHdrStatus` | `public static native String dx12GetHdrStatus()` | `()Ljava/lang/String;` | One-line HDR status: mode, display colour space, peak luminance, paper white. | `redstone-gpu` | W2 | 1 |
| 116 | `dx12GetNgxStatus` | `public static native String dx12GetNgxStatus()` | `()Ljava/lang/String;` | NGX/DLSS status text. | `redstone-native` | W6 | 0 |
| 117 | `dx12GetQueueHandle` | `public static native long dx12GetQueueHandle()` | `()J` | Returns the global ID3D12CommandQueue* pointer (0 = uninitialised). | `redstone-gpu` | W2 | 1 |
| 118 | `dx12GetTimestampFrequency` | `public static native long dx12GetTimestampFrequency()` | `()J` | GPU timestamp frequency in ticks per second. | `redstone-gpu` | W2 | 2 |
| 119 | `dx12GetTimestampNow` | `public static native long dx12GetTimestampNow(long ctx)` | `(J)J` | Reads the GPU timestamp now (blocking). | `redstone-gpu` | W2 | 1 |
| 120 | `dx12GetXessStatus` | `public static native String dx12GetXessStatus()` | `()Ljava/lang/String;` | XeSS status text. | `redstone-native` | W6 | 0 |
| 121 | `dx12InitAsyncRenderer` | `public static native void dx12InitAsyncRenderer(int workerCount)` | `(I)V` | Starts the dedicated render thread (workerCount is currently ignored). | `redstone-gpu` | W2 | 1 |
| 122 | `dx12IsListOpen` | `public static native boolean dx12IsListOpen(long ctx)` | `(J)Z` | True when the context's command list is open for recording. | `redstone-gpu` | W2 | 1 |
| 123 | `dx12IsSurfaceSuboptimal` | `public static native boolean dx12IsSurfaceSuboptimal(long surface)` | `(J)Z` | Whether the last present reported a suboptimal/occluded status. | `redstone-gpu` | W2 | 1 |
| 124 | `dx12MapBuffer` | `public static native ByteBuffer dx12MapBuffer(long bufferHandle, long offset, long length, boolean read, boolean write)` | `(JJJZZ)Ljava/nio/ByteBuffer;` | Maps a buffer region and returns a direct ByteBuffer over the mapped memory. | `redstone-gpu` | W2 | 1 |
| 125 | `dx12NrcConfigure` | `public static native void dx12NrcConfigure(int enabled, int resDiv, int trainSamples, int trainEvery, int holdout, int debugView, float gain, float albedo, float roughness, float learningRate, int lrHalfLife, float lrFloor, float bboxSnap, float resetBbox, float resetCamera, float resetSun, int resetCooldown, float giFraction, float giMaskDepth, float giMaskNormal, float displayGamma, float albedoPrior)` | `(IIIIIIFFFFIFFFFFIFFFFF)V` | Pushes the NRC tuning block (grid, training schedule, learning rate, composite terms). | `redstone-ffx` | W5 | 1 |
| 126 | `dx12NrcDiag` | `public static native float[] dx12NrcDiag()` | `()[F` | Non-blocking float[33] NRC diagnostics (counters, error, GI composite accounting). | `redstone-ffx` | W5 | 1 |
| 127 | `dx12NrcEnsure` | `public static native boolean dx12NrcEnsure(int width, int height)` | `(II)Z` | Allocates NRC buffers and compiles its kernels for a render size. | `redstone-ffx` | W5 | 1 |
| 128 | `dx12NrcFrame` | `public static native boolean dx12NrcFrame(long ctx, long depthView, long predTex, long giTex, long sceneColor, float[] camera, int width, int height)` | `(JJJJJ[FII)Z` | Records one whole NRC frame: inputs, traced targets, inference/training, predicted radiance and GI composite terms. | `redstone-ffx` | W5 | 1 |
| 129 | `dx12NrcIndirectGain` | `public static native float dx12NrcIndirectGain()` | `()F` | Current NRC indirect-gain blend knob. | `redstone-ffx` | W5 | 1 |
| 130 | `dx12NrcPrewarm` | `public static native boolean dx12NrcPrewarm(int width, int height)` | `(II)Z` | Starts creating the NRC ffx context on a worker thread (first context costs ~20 s of driver compile). | `redstone-ffx` | W5 | 1 |
| 131 | `dx12NrcShutdown` | `public static native void dx12NrcShutdown()` | `()V` | Shuts NRC down and releases its context. | `redstone-ffx` | W5 | 1 |
| 132 | `dx12NrcStatus` | `public static native String dx12NrcStatus()` | `()Ljava/lang/String;` | One-line NRC status text. | `redstone-ffx` | W5 | 2 |
| 133 | `dx12PresentSurface` | `public static native void dx12PresentSurface(long surface)` | `(J)V` | Presents the acquired back buffer (skipped while the async render thread owns present). | `redstone-gpu` | W2 | 2 |
| 134 | `dx12PushDescriptors` | `public static native boolean dx12PushDescriptors(long ctx, int count, int[] types, long[] buffers, long[] offsets, long[] lengths, int[] texelFormats, long[] views)` | `(JI[I[J[J[J[I[J)Z` | Writes count descriptors into the transient per-frame heap and binds root table 0. | `redstone-gpu` | W2 | 5 |
| 135 | `dx12ReadbackSurfacePixels` | `public static native int[] dx12ReadbackSurfacePixels(long surface)` | `(J)[I` | Waits idle and reads a 3x3 RGBA sample from the current back buffer (int[36]). | `redstone-diag` | W3 | 1 |
| 136 | `dx12ReadbackTexturePixels` | `public static native int[] dx12ReadbackTexturePixels(long texHandle)` | `(J)[I` | Waits idle and reads a 3x3 RGBA sample from a texture (int[36]). | `redstone-diag` | W3 | 1 |
| 137 | `dx12ReadQueryValue` | `public static native long dx12ReadQueryValue(long pool, int index)` | `(JI)J` | Reads one timestamp value (blocking). | `redstone-gpu` | W2 | 1 |
| 138 | `dx12ReadQueryValues` | `public static native void dx12ReadQueryValues(long pool, int start, int count, long[] out)` | `(JII[J)V` | Reads count timestamps into a long[] (blocking). | `redstone-gpu` | W2 | 1 |
| 139 | `dx12RtBuildScene` | `public static native boolean dx12RtBuildScene(long ctx)` | `(J)Z` | Builds BLAS for dirty sections and rebuilds the TLAS for the frame on the open command list. | `redstone-rt` | W4 | 2 |
| 140 | `dx12RtClearScene` | `public static native void dx12RtClearScene()` | `()V` | Clears the whole RT scene (dimension change / world exit). | `redstone-rt` | W4 | 1 |
| 141 | `dx12RtDenoiseConfigure` | `public static native void dx12RtDenoiseConfigure(boolean enabled, int signal, int penumbraTenths)` | `(ZII)V` | Pushes the Ray Regeneration config (enabled, signal contract, penumbra radius in tenths of a pixel). | `redstone-rt` | W4 | 1 |
| 142 | `dx12RtDenoiseDispatch` | `public static native boolean dx12RtDenoiseDispatch(long ctx, long visibility, long outDenoised, float[] camera, int width, int height)` | `(JJJ[FII)Z` | Runs the FSR Ray Regeneration denoiser on the visibility mask and writes R16_FLOAT resolved visibility. | `redstone-rt` | W4 | 1 |
| 143 | `dx12RtDenoiseRadianceDispatch` | `public static native boolean dx12RtDenoiseRadianceDispatch(long ctx, long visibility, long radiance, long reference, long outDenoised, float[] camera, int width, int height)` | `(JJJJJ[FII)Z` | Runs the denoiser in radiance mode (shadowed radiance + unshadowed reference) and writes resolved visibility. | `redstone-rt` | W4 | 1 |
| 144 | `dx12RtDenoiseRadianceStats` | `public static native String dx12RtDenoiseRadianceStats()` | `()Ljava/lang/String;` | Reads back the radiance ring means and the per-pixel transfer ratio (blocking one-shot). | `redstone-rt` | W4 | 3 |
| 145 | `dx12RtDenoiseSmokeTest` | `public static native String dx12RtDenoiseSmokeTest()` | `()Ljava/lang/String;` | Offscreen denoiser self-test that writes raw/denoised evidence images. | `redstone-rt` | W4 | 0 |
| 146 | `dx12RtDenoiseStatus` | `public static native String dx12RtDenoiseStatus()` | `()Ljava/lang/String;` | Denoiser status text plus the last dispatch summary. | `redstone-rt` | W4 | 1 |
| 147 | `dx12RtDispatch` | `public static native boolean dx12RtDispatch(long ctx, long depthView, long outTexture, long uniformBuffer, int uniformOffset, int width, int height)` | `(JJJJIII)Z` | Dispatches the RT sun-visibility mask from scene depth into an RGBA16F UAV. | `redstone-rt` | W4 | 2 |
| 148 | `dx12RtDispatchRadiance` | `public static native boolean dx12RtDispatchRadiance(long ctx, long depthView, long radianceTex, long referenceTex, long uniformBuffer, int uniformOffset, int width, int height, float cameraX, float cameraY, float cameraZ)` | `(JJJJJIIIFFF)Z` | Dispatches multi-light RTGI radiance (shadowed + unshadowed reference) from scene depth. | `redstone-rt` | W4 | 1 |
| 149 | `dx12RtDispatchReflections` | `public static native boolean dx12RtDispatchReflections(long ctx, long depthView, long outTex, long sceneColorView, long uniformBuffer, int uniformOffset, int width, int height, float cameraX, float cameraY, float cameraZ)` | `(JJJJJIIIFFF)Z` | Dispatches water reflections (one ray per water pixel) into an RGBA16F UAV. | `redstone-rt` | W4 | 1 |
| 150 | `dx12RtEnsurePipeline` | `public static native boolean dx12RtEnsurePipeline()` | `()Z` | Creates the RT shadow RTPSO without recording any command. | `redstone-rt` | W4 | 1 |
| 151 | `dx12RtGbufferConfigure` | `public static native void dx12RtGbufferConfigure(boolean enabled)` | `(Z)V` | Enables/disables the shared G-buffer guide pass (driver-managed, not a user switch). | `redstone-rt` | W4 | 2 |
| 152 | `dx12RtGbufferFrame` | `public static native boolean dx12RtGbufferFrame(long ctx, long colour, long visibility, long waterMask, float[] camera, int width, int height)` | `(JJJJ[FII)Z` | Records the shared G-buffer guides from colour, visibility, the per-frame water mask and the 86-float camera block. | `redstone-rt` | W4 | 1 |
| 153 | `dx12RtGbufferStatus` | `public static native String dx12RtGbufferStatus()` | `()Ljava/lang/String;` | G-buffer status + guide provenance + a one-shot guide readback. | `redstone-rt` | W4 | 4 |
| 154 | `dx12RtGbufferWaterMask` | — (no Java declaration) | `(jlong) -> void` | Sets the water-mask texture used by the G-buffer. | `redstone-abi` | W6 | 0 |
| 155 | `dx12RtGlassMask` | `public static native int dx12RtGlassMask(float[] camera, int width, int height)` | `([FII)I` | CPU-rasterises collected glass triangles and returns the covered pixel count (-1 = bad input). | `redstone-rt` | W4 | 1 |
| 156 | `dx12RtHandDenoiseConfigure` | `public static native void dx12RtHandDenoiseConfigure(boolean enabled, int strengthPercent)` | `(ZI)V` | Pushes the hand-denoiser config (enabled, strength 0..100 mapped to 0..1). | `redstone-rt` | W4 | 1 |
| 157 | `dx12RtHandDenoiseDispatch` | `public static native boolean dx12RtHandDenoiseDispatch(long ctx, long visibility, long outHand, float[] camera, int width, int height)` | `(JJJ[FII)Z` | Runs the hand spatio-temporal filter on the mask and writes an R16_FLOAT output. | `redstone-rt` | W4 | 1 |
| 158 | `dx12RtHandDenoiseMeasure` | `public static native String dx12RtHandDenoiseMeasure()` | `()Ljava/lang/String;` | Offscreen hand-denoiser measurement with the real shaders and the real AMD denoiser. | `redstone-rt` | W4 | 0 |
| 159 | `dx12RtHandDenoiseStatus` | `public static native String dx12RtHandDenoiseStatus()` | `()Ljava/lang/String;` | Hand-denoiser status text (enabled, last size, reset count). | `redstone-rt` | W4 | 1 |
| 160 | `dx12RtMaskStats` | `public static native String dx12RtMaskStats(long texHandle, String tag, String label)` | `(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;` | One-shot five-band readback of the sun mask (min/mean/max plus shadowed/penumbra/lit fractions) and a PGM dump. | `redstone-rt` | W4 | 4 |
| 161 | `dx12RtMaterialAt` | `public static native int dx12RtMaterialAt(int x, int y, int z)` | `(III)I` | Material id at a world block position (0 = air/unknown). | `redstone-rt` | W4 | 2 |
| 162 | `dx12RtMaterialSections` | `public static native int dx12RtMaterialSections()` | `()I` | Number of section material grids stored natively. | `redstone-rt` | W4 | 2 |
| 163 | `dx12RtRadianceStats` | `public static native String dx12RtRadianceStats(long texHandle, String tag, String label)` | `(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;` | One-shot five-band readback of an RGBA16F radiance target (per-band luminance/RGB and lit fraction). | `redstone-rt` | W4 | 1 |
| 164 | `dx12RtReflectionStats` | `public static native String dx12RtReflectionStats(long texHandle, String tag, String label)` | `(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;` | One-shot five-band readback of the reflection target. | `redstone-rt` | W4 | 1 |
| 165 | `dx12RtRemoveSection` | `public static native boolean dx12RtRemoveSection(long key)` | `(J)Z` | Removes a section's BLAS from the RT scene. | `redstone-rt` | W4 | 1 |
| 166 | `dx12RtSectionMaterials` | `public static native void dx12RtSectionMaterials(long node, int[] ids)` | `(J[I)V` | Uploads one section's 16x16x16 block-material id grid. | `redstone-rt` | W4 | 1 |
| 167 | `dx12RtSetBuiltinMode` | `public static native void dx12RtSetBuiltinMode(boolean enabled)` | `(Z)V` | Enables the built-in RT shadow mode (log-only) used by the rt_shadows driver. | `redstone-rt` | W4 | 2 |
| 168 | `dx12RtSetSunCone` | `public static native void dx12RtSetSunCone(float angleDeg, int samples)` | `(FI)V` | Pushes the sun cone angle (degrees) and the per-pixel ray count (1..8, clamped). | `redstone-rt` | W4 | 5 |
| 169 | `dx12RtStats` | `public static native String dx12RtStats()` | `()Ljava/lang/String;` | Returns sections/built/triangles/TLAS-ready statistics. | `redstone-rt` | W4 | 7 |
| 170 | `dx12RtUpdateSection` | `public static native boolean dx12RtUpdateSection(long key, int layer, int cx, int cy, int cz, ByteBuffer vertexBuffer, int vertexStride, int vertexCount, ByteBuffer indexBuffer, int indexCount, boolean index32)` | `(JIIIILjava/nio/ByteBuffer;IILjava/nio/ByteBuffer;IZ)Z` | Uploads one section mesh (direct ByteBuffers, vertex stride/count, 16/32-bit indices) for BLAS build. | `redstone-rt` | W4 | 2 |
| 171 | `dx12RtxLightingConfigure` | `public static native void dx12RtxLightingConfigure(int mode)` | `(I)V` | Selects the lighting pipeline: 0 = legacy sun mask, 1 = RTGI radiance mode. | `redstone-rt` | W4 | 2 |
| 172 | `dx12RtxLightsConfigure` | `public static native void dx12RtxLightsConfigure(boolean enabled, int maxLights)` | `(ZI)V` | Pushes the Remix-style block-light switch and cap (clears stored lights when disabled). | `redstone-rt` | W4 | 2 |
| 173 | `dx12RtxLightsCount` | `public static native int dx12RtxLightsCount()` | `()I` | Number of stored block lights (0 when the feature is disabled). | `redstone-rt` | W4 | 2 |
| 174 | `dx12RtxLightsSet` | `public static native void dx12RtxLightsSet(int count, float[] lights)` | `(I[F)V` | Uploads packed block lights (8 floats per light: world xyz, linear rgb, intensity, range). | `redstone-rt` | W4 | 1 |
| 175 | `dx12RtxMaterialAlbedoAt` | `public static native float[] dx12RtxMaterialAlbedoAt(int x, int y, int z)` | `(III)[F` | Returns {r,g,b,found} linear albedo for the block at a world position. | `redstone-rt` | W4 | 1 |
| 176 | `dx12RtxMaterialsCount` | `public static native int dx12RtxMaterialsCount()` | `()I` | Number of block material rows stored. | `redstone-rt` | W4 | 1 |
| 177 | `dx12RtxMaterialsSet` | `public static native void dx12RtxMaterialsSet(int count, int[] blockIds, float[] rgb, int[] flags)` | `(I[I[F[I)V` | Uploads the compact LabPBR block material table (block ids, linear rgb, sidecar flags). | `redstone-rt` | W4 | 1 |
| 178 | `dx12RunDxrSmokeTest` | `public static native String dx12RunDxrSmokeTest()` | `()Ljava/lang/String;` | DXR smoke test: single-triangle BLAS/TLAS, RTPSO, DispatchRays 64x64 and GPU readback. | `redstone-rt` | W4 | 1 |
| 179 | `dx12SetAmdFgConfig` | `public static native void dx12SetAmdFgConfig(boolean enabled)` | `(Z)V` | Enables the AMD FG swapchain wrapper; must be pushed before the surface is created. | `redstone-ffx` | W5 | 1 |
| 180 | `dx12SetAmdFgInterpGatePx` | `public static native void dx12SetAmdFgInterpGatePx(int px)` | `(I)V` | Sets the camera-motion gate in pixels above which no interpolated frame is generated. | `redstone-ffx` | W5 | 2 |
| 181 | `dx12SetDlssConfig` | `public static native boolean dx12SetDlssConfig(boolean sr, int quality, int preset, boolean fg, int frames)` | `(ZIIZI)Z` | Pushes the NGX DLSS super-resolution/frame-generation config. | `redstone-native` | W6 | 0 |
| 182 | `dx12SetFrameGenParams` | `public static native void dx12SetFrameGenParams(int mode, float weight)` | `(IF)V` | Legacy CPU-free frame-interpolation knobs (mode, weight); superseded by AMD FG. | `redstone-ffx` | W5 | 1 |
| 183 | `dx12SetHdrConfig` | `public static native void dx12SetHdrConfig(int mode, int paperWhiteNits)` | `(II)V` | Pushes HDR10 mode and paper-white nits; must precede surface creation because it fixes the swapchain format/colour space. | `redstone-gpu` | W2 | 1 |
| 184 | `dx12SetHudOverlay` | `public static native void dx12SetHudOverlay(long texture, int width, int height)` | `(JII)V` | Pushes the GUI colour texture blitted over the back buffer after upscaling (0 = off). | `redstone-passes` | W3 | 2 |
| 185 | `dx12SetIndexBuffer` | `public static native boolean dx12SetIndexBuffer(long ctx, long buffer, int indexType)` | `(JJI)Z` | Binds an index buffer (indexType 0 = R16_UINT, 1 = R32_UINT). | `redstone-gpu` | W2 | 4 |
| 186 | `dx12SetNgxConfig` | `public static native void dx12SetNgxConfig(String appId, String projectId, String appDataPath)` | `(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V` | Pushes NGX application/project IDs and data path (log only, no render effect). | `redstone-native` | W6 | 0 |
| 187 | `dx12SetPipeline` | `public static native boolean dx12SetPipeline(long ctx, long pipeline, boolean hasDepth)` | `(JJZ)Z` | Binds a graphics pipeline, selecting the with-depth or without-depth PSO variant. | `redstone-gpu` | W2 | 12 |
| 188 | `dx12SetScissor` | `public static native boolean dx12SetScissor(long ctx, int x, int y, int width, int height)` | `(JIIII)Z` | Sets the scissor rect of the open pass. | `redstone-gpu` | W2 | 2 |
| 189 | `dx12SetUpscaleParams` | `public static native void dx12SetUpscaleParams(int mode, float sharpness)` | `(IF)V` | Pushes the blit upscale mode (0 = bilinear, 1 = CAS) and sharpness. | `redstone-passes` | W3 | 1 |
| 190 | `dx12SetVertexBuffer` | `public static native boolean dx12SetVertexBuffer(long ctx, int slot, long buffer, long offset, int stride)` | `(JIJJI)Z` | Binds a vertex buffer view to a slot with an explicit per-vertex stride. | `redstone-gpu` | W2 | 3 |
| 191 | `dx12SetXessConfig` | `public static native boolean dx12SetXessConfig(boolean enabled, int quality)` | `(ZI)Z` | Pushes the XeSS super-resolution config. | `redstone-native` | W6 | 0 |
| 192 | `dx12Submit` | `public static native long dx12Submit(long ctx)` | `(J)J` | Executes the recorded list, signals the queue fence and returns the new fence value. | `redstone-gpu` | W2 | 2 |
| 193 | `dx12SurfacePresentModes` | `public static native int[] dx12SurfacePresentModes()` | `()[I` | Returns the supported present-mode ordinals for the swapchain. | `redstone-gpu` | W2 | 1 |
| 194 | `dx12UnmapBuffer` | `public static native void dx12UnmapBuffer(long bufferHandle)` | `(J)V` | Unmaps a buffer previously mapped by dx12MapBuffer. | `redstone-gpu` | W2 | 1 |
| 195 | `dx12WaitForFence` | `public static native boolean dx12WaitForFence(long ctx, long value, long timeoutNs)` | `(JJJ)Z` | Waits until the queue fence reaches a value; false on timeout. | `redstone-gpu` | W2 | 1 |
| 196 | `dx12WriteTimestamp` | `public static native void dx12WriteTimestamp(long ctx, long pool, int index)` | `(JJI)V` | Records EndQuery(TIMESTAMP) at a pool index. | `redstone-gpu` | W2 | 2 |
| 197 | `dx12WriteToTexture` | `public static native void dx12WriteToTexture(long ctx, long stagingBuf, long stagingOffset, int width, int height, long dstTex, int mip, int layer, int dstX, int dstY)` | `(JJJIIJIIII)V` | Uploads tightly-packed texels from a staging buffer into a texture sub-region. | `redstone-gpu` | W2 | 1 |
| 198 | `dx12XessIsActive` | `public static native boolean dx12XessIsActive()` | `()Z` | True when XeSS is active. | `redstone-native` | W6 | 0 |
| 199 | `dx12XessIsAvailable` | `public static native boolean dx12XessIsAvailable()` | `()Z` | True when XeSS is available. | `redstone-native` | W6 | 0 |
