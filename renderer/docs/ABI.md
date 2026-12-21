# JNI ABI v1 — Redstone Render native renderer

**Generated file. Do not edit by hand.** `python renderer/tools/abi/gen_abi.py --doc-only`
regenerates this document. `python renderer/tools/abi/gen_abi.py` also regenerates
`renderer/crates/native/src/exports/`, preserving every implemented body byte-for-byte.

## Summary

- Java class: `com.xgdt.dx12.dx12.Dx12Native`; every method is `public static native`.
- Java native declarations: **208**.
- Frozen C++ DLL (`native/out/dx12_mc.dll`, tag `cpp-reference-2026-12-13`) `Java_*` exports: **199**.
- Frozen C++ DLL total named exports: **208**; the other **9** are standalone (non-JNI) C test entry points outside ABI v1.
- Rust cdylib (`renderer/out/dx12_mc.dll`) must export the same **199** `Java_*` names; `gen_abi.py --check` gates the source-side contract.
- Orphan exports (native symbol, no Java declaration): **2**.
- ABI contract mode: **v2** — **11** declared v2 addition(s) on top of the frozen **199** `Java_*` exports.
- **Implementation status (audited from the Rust source): 151 implemented, 59 intentional stubs, 0 unaccounted.**
- Java descriptor snapshot: **208** signatures pinned in `renderer/tools/abi/data/java-signatures.txt`.
- Exports with no Java call site outside `Dx12Native.java`: **64** (7 implemented, 57 intentional stubs).

The ABI is the drop-in replacement contract: same symbol names, same Java descriptors, same JNI
return/parameter categories. A generated stub returns a safe default so the Java adapter still
loads. `status` is a source-level audit, not a parity or acceptance claim: an implemented export
is wired to Rust code, but may still be unused by the adapter or unverified on the GPU.

## Additions (v2 slot)

`renderer/tools/abi/abi_manifest.json` carries an `additions` list of `{ "name": ..., "reason": ... }` records. An addition is a symbol that is **not** in the
frozen export snapshot. `gen_abi.py --check` requires every addition to be:

- a new `public static native` method name in the frozen declaration class (a new name, never
  an overload: the JVM resolves the short JNI name first);
- present in the descriptor snapshot `renderer/tools/abi/data/java-signatures.txt` (`--dump-signatures` in the
  same reviewed change). The snapshot is the descriptor anchor, so a later descriptor change to
  an addition is still caught; an unsnapshotted addition fails the gate today;
- absent from the frozen DLL export snapshot (a frozen name is adopted through `orphans`, not
  `additions`);
- `status: implemented` in the manifest, never a stub and never in `intentional_stubs.txt`.

| Addition | Reason |
|---|---|
| `dx12DrawIndexedBatch` | 26.4's terrain DrawSeparate path issues 1188 per-draw JNI dx12PushDescriptors+dx12DrawIndexed calls and changes one root CBV (ChunkSection) per draw. A single ExecuteIndirect cannot vary a root CBV between records, so this additive entry replays the per-draw CBV and draw arguments in one native call while preserving PSO/VB/IB/descriptor state; Java falls back to the serial pair on a v1 DLL. |
| `dx12RtDispatchPathTrace` | Stage-A opt-in DXR path-tracing prototype (rt_path_trace=1): the existing two-texture RTGI radiance export cannot carry the four direct/indirect diffuse/specular RGBA16F signals or read a caller-owned PathTraceConstants block. This additive entry dispatches the path-trace pipeline into those four textures and is called only while the default-off opt-in key is enabled. |
| `dx12RtPathTraceSetEntityBoxes` | Stage-C scoped dynamic entity/particle AABB proxy upload for the opt-in path tracer only (rt_path_trace=1). The existing material/light exports cannot carry per-frame dynamic proxy boxes; this additive entry stores up to 32 boxes consumed as analytic primary-ray proxies, not TLAS meshes, and is called only while the default-off opt-in key is enabled. |
| `dx12RtPathTraceSetAtlasSrv` | P-020c Minecraft block-atlas sampling for the opt-in path tracer (rt_path_trace=1): the existing exports carry no texture SRV for the path-trace descriptor set. This additive entry passes the Java Dx12GpuTextureView handle of the stitched minecraft:blocks atlas (0 = unavailable); the native bridge resolves the persistent SRV and copies it into the path-trace set at t11, keeping the block-average material fallback when absent. Called only while the default-off opt-in key is enabled. |
| `dx12RtPathTraceSetLabPbrAtlases` | P-020c per-texel LabPBR `_s`/`_n` sidecar maps for the opt-in path tracer (rt_path_trace=1): the existing exports carry no per-texel material texture data. This additive entry passes two tightly packed RGBA8 atlases laid out exactly like the stitched minecraft:blocks atlas (2048x2048, 16 MiB each; empty = absent); the native bridge uploads them once per generation into pipeline-owned RGBA8_UNORM textures bound at t12/t13 and clears the binding to keep the exact block-average fallback when a pack has no sidecars. Called only while the default-off opt-in key is enabled and only on atlas/resource-reload rebuilds. |
| `dx12FfxSetProviderTuning` | F-010/F-011/F-014 Java-configurable FFX provider tuning: the frozen v1 ABI has no entry that carries an upscaler or Ray Regeneration key/value override from the settings screen. This additive entry stores one override per call (effect 0 = FSR4, 1 = RayRegen; key ordinal in SDK order; Float.NaN clears) and applies it with ffxConfigure when the provider context is next created, so defaults make no provider call. |
| `dx12GpuTimingPoll` | X-033 / INF-01 opt-in asynchronous GPU pass timing: the frozen v1 ABI has no export that returns completed per-pass GPU timestamp summaries. This additive entry drains only captures whose submission fence already completed from the redstone-gpu timestamp ring and returns the self-describing `gpuTiming v1` text (microseconds per instrumented pass plus the whole-capture span). It is active only when the device session was created with DX12_GPU_TIMING=1; the default-off session and DLL return the `enabled=0` marker without creating a query heap or readback buffer. |
| `dx12GpuTimingScope` | X-033 follow-up world/raster GPU timing coverage: the frozen ABI has no call that tells the native timestamp ring where a Java-emitted render pass begins or ends, so the main world raster pass recorded through generic dx12Draw*/dx12SetPipeline exports has no per-pass label. This additive void export records one opt-in timestamp at the open/close boundary (scope 1 = world_raster, pinned to the 26.4 main world render pass labels Main/Solid) on the caller's already-open command list through the existing timestamp ring and exactly the same ring rules as native pass spans. Java calls it only when DX12_GPU_TIMING=1 (default off: no JNI call and no command-list change); a disabled session, unknown scope id, missing/closed encoder or timing-off native session is a silent no-op. It never submits, waits or throws. |
| `dx12RtPathTraceGuideCopy` | R-002/F-011-A round 17 dedicated primary-guide hand-off for the opt-in path tracer (rt_path_trace=1): the existing exports carry no way for the Java preview to read a native pipeline-owned texture, and round 16 showed the RR provider does not preserve the guide packed in the direct-signal alphas. This additive entry copies the pipeline-owned RGBA8_UNORM dedicated guide (u6: rgb diffuse albedo, alpha 128|F0_7 on covered, zero=sky) into the caller's own same-size RGBA8_UNORM preview target on the same command list; false keeps Java's legacy in-band alpha decoding. Called only while the default-off opt-in key is enabled. |
| `dx12RtPathTraceEmissionCopy` | PT-08/P-020d additive full-resolution linear-HDR primary-emission hand-off for the opt-in path tracer (rt_path_trace=1): the four albedo-free RR signals cannot carry additive primary emission and RR must not modulate it. This additive entry copies the pipeline-owned RGBA16F emission channel (u10: terrain LoadMaterial/LabPBR or proxy emission clamped to [0,64], alpha covered, zero=sky) into the caller's own same-size RGBA16F preview target on the same command list; false disables the emission addition for that frame without changing non-emissive pixels. Called only while the default-off opt-in key is enabled. |
| `dx12RtPathTraceSpecularGuideCopy` | Coloured-metal F0 slice for the opt-in path tracer (rt_path_trace=1): the preview's dedicated u6 guide and legacy alpha payload have room for only a 7-bit scalar F0, so LabPBR metal albedo-tinted F0 loses its colour in the full-primary/guided preview and in the debug view. This additive entry copies the pipeline-owned RGBA16F path-primary RR specular-albedo guide (u9: rgb = sqrt(saturate(F0.rgb)) full RGB, alpha 1; RR only reads it) into the caller's own same-size RGBA16F preview target on the same command list; false keeps the scalar u6/legacy F0 replicated across RGB for that frame. The four RR signals and u6 stay unchanged. Called only while the default-off opt-in key is enabled. |

At this revision: **11** additions — **mode v2**.

## Status audit

`stub_audit.py` classifies each export body: **implemented** means the body calls crate code
(`crate::…`); **stub** means a bare default return with no real call. Every stub must be listed
with a reason in `renderer/tools/abi/intentional_stubs.txt`; a stub absent from that file is
*unaccounted* and fails the audit.

The manifest carries the same status per export. `gen_abi.py --check` fails if the manifest,
the Rust source and the allowlist disagree, or if this document is stale.

## Signature gate (T2)

A symbol-name diff cannot see a re-signature: `int` → `long` keeps the same `Java_*` name but
changes the JNI descriptor and the Rust parameter type. The gate therefore compares
**descriptors**, not just names:

- `renderer/tools/abi/data/java-signatures.txt` pins all 197 Java declarations as a
  `javap -s`-style dump (`method(...)` + `descriptor: (args)ret`).
- `gen_abi.py --check` rebuilds the descriptors from `Dx12Native.java`, compares them to the
  snapshot, and also re-parses every Rust export to prove its signature shape matches the
  Java/manifest contract (`--check-regen` shares the same parser).
- `--check` also compares the frozen C++ bridge parameter/return types to the Java
  descriptors. A known Java-vs-C++ divergence must be recorded with a reason in
  `renderer/tools/abi/data/cpp-java-signature-exceptions.txt`; unlisted or stale entries fail.
  A second accepted divergence is a contract decision (owner sign-off), not a routine tweak.
  W7 deleted `native/`, so on a normal checkout `--check` reports `cpp_sources=0` and skips
  this one comparison (the export snapshot, the manifest and the pinned
  `orphan_signatures` still gate every symbol); point `--repo-root` at a
  `cpp-reference-2026-12-13` worktree to run it.
- `gen_abi.py --verify-javap PATH` accepts a real `javap -p -s` dump of the compiled
  `Dx12Native.class` and compares it to the source-derived descriptors.

`--verify-dll` remains a name/symbol-set check because `dumpbin /exports` has no descriptors;
the descriptor chain is Java snapshot ↔ frozen C++ bridge types (tag checkout) → Rust export
signature shape → compiled DLL.

A descriptor change is an ABI v1 break. Regenerate the snapshot only for a reviewed ABI
change; the review sees the descriptor diff in git.

## Verification gates

```powershell
# contract + Java/C++/Rust signatures + status + allowlist + ABI.md (no writes)
python renderer/tools/abi/gen_abi.py --check
# same gate as a machine-readable report (what static.abi_contract consumes)
python renderer/tools/abi/gen_abi.py --check --json
# prove regeneration preserves every implemented body (no writes)
python renderer/tools/abi/gen_abi.py --check-regen
# source audit (exit 1 on an unaccounted stub)
python renderer/tools/abi/stub_audit.py --json
# optional real-class proof against a compiled Dx12Native (JDK 25)
javap -p -s -classpath java-mod/build/classes/java/main com.xgdt.dx12.dx12.Dx12Native > renderer/tools/abi/data/java-signatures.javap.txt
python renderer/tools/abi/gen_abi.py --verify-javap renderer/tools/abi/data/java-signatures.javap.txt
```

At generation time: **208** Java declarations (**197** frozen), **199** frozen `Java_*` exports, **2** orphans,
**151 implemented / 59 intentional stubs / 0 unaccounted**, and
**0** descriptor differences. The old W0
scaffold smoke record is historical; re-run the commands above (and `--verify-dll` against a
freshly built DLL) for current evidence. No build script invokes this generator: regeneration is
a manual maintenance step, never part of `cargo build` or `scripts/build-renderer.ps1`.

The factory unit tier re-runs this gate as `static.abi_contract` (`python factory/cli.py
check-static`): it pins the frozen count, the reviewed exception list, zero unlisted/stale
entries, the descriptor chain and `additions=11 mode=v2`.

## Counts

| Target crate | exports | implemented | intentional stubs |
|---|---|---|---|
| `redstone-gpu` | 115 | 71 | 44 |
| `redstone-passes` | 6 | 6 | 0 |
| `redstone-rt` | 40 | 39 | 1 |
| `redstone-ffx` | 23 | 23 | 0 |
| `redstone-diag` | 4 | 2 | 2 |
| `redstone-abi` | 2 | 1 | 1 |
| `redstone-native` | 20 | 9 | 11 |

| Target wave | exports | implemented | intentional stubs |
|---|---|---|---|
| W1 | 0 | 0 | 0 |
| W2 | 73 | 71 | 2 |
| W3 | 10 | 8 | 2 |
| W4 | 46 | 45 | 1 |
| W5 | 24 | 24 | 0 |
| W6 | 57 | 3 | 54 |

Waves follow `docs/PRODUCT.md` §7: W1 pure leaves, W2 device/heaps/command layer,
W3 raster/HUD/blit passes, W4 DXR/RT, W5 FFX, W6 integration/parity. The wave is the generated
file assignment, **not** a stub marker: implemented exports live in `w2.rs` through `w6.rs`.

W1 owns no JNI export: its deliverables (math, 26.4 packed-vertex decode, stride/format and
descriptor contract types, diagnostics sink) are library code with no Java entry point. The
first exported behaviour lands in W2.

## Findings

### Orphan exports (no Java declaration)

| Export | C++ JNI signature | Status | Current C++ semantics | Disposition |
|---|---|---|---|---|
| `dx12DrawIndexedIndirectCount` | `(jlong, jlong, jlong, jlong, jlong, jint) -> jboolean` | implemented | Records ExecuteIndirect(DrawIndexedInstanced) with a GPU-side count buffer. | IMPLEMENTED (orphan): the Rust body is wired; it has no Java declaration or caller, so the adapter cannot reach it. |
| `dx12RtGbufferWaterMask` | `(jlong) -> void` | stub (intentional) | Sets the water-mask texture used by the G-buffer. | STUB (intentional orphan): no Java declaration; superseded by dx12RtGbufferFrame waterMask |

### Stale declarations (Java declaration with no export)

None: every Java declaration has a matching `Java_*` export in the frozen DLL.

### Non-JNI exports in the frozen DLL

The oracle also defines **9** standalone C entry points (no JNIEnv, no Java
declaration) used by its offline self-test harness. They are outside ABI v1 and the Rust cdylib
does not reproduce them:

`dx12AmdFgProbeStandalone`, `dxrDemoStandalone`, `dxrSmokeTestStandalone`, `fsr4SmokeTestStandalone`, `nrcGiSelfTestStandalone`, `nrcSmokeTestStandalone`, `nrcStrideTestStandalone`, `rtDenoiseSmokeTestStandalone`, `rtHandDenoiseMeasureStandalone`

### Intentional stubs

**59** exports are deliberate ABI v1 stubs. Each has a reason in
`renderer/tools/abi/intentional_stubs.txt`; `--check` fails if this table and the allowlist drift.

| Export | Reason | Target crate | Wave | Java callers |
|---|---|---|---|---|
| `dx12AsyncBundleBegin` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleDraw` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleDrawIndexed` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleDrawIndexedIndirect` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleEnd` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundlePoolCreate` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundlePoolDestroy` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleRecordPartition` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleRecordPartitionShared` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleSetDescriptorTable` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleSetIndexBuffer` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleSetPipelineState` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncBundleSetVertexBuffer` | P33 bundle recorder pool deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncCurrentFrameSlot` | bundle frame counter deleted 2026-12-14; typed-failure stub (-1); 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncCurrentFrameValue` | bundle frame counter deleted 2026-12-14; typed-failure stub (-1); 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorAllocate` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorCreate` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorDestroy` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorGpuHandle` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorRegionBase` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorResetFrame` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorWriteCBV` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncDescriptorWriteSRV` | P33 descriptor partition deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorAddBundle` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorAddTransition` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorCreate` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorDestroy` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorEndFrame` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorIsFrameInProgress` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorLastFenceValue` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorTryBeginFrame` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncExecutorWaitFrame` | P33 executor deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncFenceCreate` | P33 fence manager deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncFenceDestroy` | P33 fence manager deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncFenceIsComplete` | P33 fence manager deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncFenceRegisterCallback` | P33 fence manager deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncFenceSignal` | P33 fence manager deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncFenceWait` | P33 fence manager deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncPrepareCBVBuffers` | bundle replay path deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncPrepareIndexBuffers` | bundle replay path deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12AsyncPrepareTextureViews` | bundle replay path deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12CreateHiddenWindow` | probe-only hidden HWND; 0 Java call sites | `redstone-gpu` | W2 | 0 |
| `dx12DestroyHiddenWindow` | probe-only hidden HWND; 0 Java call sites | `redstone-gpu` | W2 | 0 |
| `dx12DlssIsFgActive` | AMD-only product: NGX/DLSS frame generation removed; no product path | `redstone-native` | W6 | 0 |
| `dx12DlssIsFgAvailable` | AMD-only product: NGX/DLSS frame generation removed; no product path | `redstone-native` | W6 | 0 |
| `dx12DlssIsSrActive` | AMD-only product: NGX/DLSS super resolution removed; no product path | `redstone-native` | W6 | 0 |
| `dx12DlssIsSrAvailable` | AMD-only product: NGX/DLSS super resolution removed; Java status UI still queries it | `redstone-native` | W6 | 0 |
| `dx12DumpTextureToFile` | diagnostic texture dump; DEBUG/verbose only | `redstone-diag` | W3 | 3 |
| `dx12ExecuteBundle` | bundle replay path deleted 2026-12-14; typed-failure stub; 0 Java call sites | `redstone-gpu` | W6 | 0 |
| `dx12GetNgxStatus` | AMD-only product: NGX/DLSS removed; returns null status text | `redstone-native` | W6 | 0 |
| `dx12GetXessStatus` | AMD-only product: XeSS removed; returns null status text | `redstone-native` | W6 | 0 |
| `dx12ReadbackTexturePixels` | diagnostic 3x3 readback; LOG_VERBOSE only | `redstone-diag` | W3 | 1 |
| `dx12RtGbufferWaterMask` | no Java declaration; superseded by dx12RtGbufferFrame waterMask | `redstone-abi` | W6 | 0 |
| `dx12RtHandDenoiseMeasure` | diagnostic A/B measurement string; no product path | `redstone-rt` | W4 | 0 |
| `dx12SetDlssConfig` | AMD-only product: no NGX/DLSS path | `redstone-native` | W6 | 0 |
| `dx12SetNgxConfig` | AMD-only product: no NGX/DLSS path | `redstone-native` | W6 | 0 |
| `dx12SetXessConfig` | AMD-only product: no XeSS path | `redstone-native` | W6 | 0 |
| `dx12XessIsActive` | AMD-only product: XeSS removed; no product path | `redstone-native` | W6 | 0 |
| `dx12XessIsAvailable` | AMD-only product: XeSS removed; no product path | `redstone-native` | W6 | 0 |

### Declared but never called (adapter reachability, not status)

**64 of 210** exports have zero `Dx12Native.<method>` call sites outside
the declaration class. That is an adapter/product-path fact, not a stub classification:
7 of these are implemented in Rust and 57 are
intentional stubs. Counts below are a static grep of `java-mod/src/main/java` at this commit.

| Export | Status | Java call sites | Target crate | Wave | Note |
|---|---|---|---|---|---|
| `dx12AmdFgReset` | implemented | 0 | `redstone-ffx` | W5 | also called from dx12DlssReset on the C++ side |
| `dx12AsyncBundleBegin` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleDraw` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleDrawIndexed` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleDrawIndexedIndirect` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleEnd` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundlePoolCreate` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundlePoolDestroy` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleRecordPartition` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleRecordPartitionShared` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleSetDescriptorTable` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleSetIndexBuffer` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleSetPipelineState` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncBundleSetVertexBuffer` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 bundle recorder pool deleted; typed-failure stub |
| `dx12AsyncCurrentFrameSlot` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: bundle frame counter deleted; typed-failure stub (-1) |
| `dx12AsyncCurrentFrameValue` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: bundle frame counter deleted; typed-failure stub (-1) |
| `dx12AsyncDescriptorAllocate` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorCreate` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorDestroy` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorGpuHandle` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorRegionBase` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorResetFrame` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorWriteCBV` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncDescriptorWriteSRV` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 descriptor partition deleted; typed-failure stub |
| `dx12AsyncExecutorAddBundle` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorAddTransition` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorCreate` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorDestroy` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorEndFrame` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorIsFrameInProgress` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorLastFenceValue` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorTryBeginFrame` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncExecutorWaitFrame` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 executor deleted; typed-failure stub |
| `dx12AsyncFenceCreate` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 fence manager deleted; typed-failure stub |
| `dx12AsyncFenceDestroy` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 fence manager deleted; typed-failure stub |
| `dx12AsyncFenceIsComplete` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 fence manager deleted; typed-failure stub |
| `dx12AsyncFenceRegisterCallback` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 fence manager deleted; typed-failure stub |
| `dx12AsyncFenceSignal` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 fence manager deleted; typed-failure stub |
| `dx12AsyncFenceWait` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: idle P33 fence manager deleted; typed-failure stub |
| `dx12AsyncPrepareCBVBuffers` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: bundle replay path deleted; typed-failure stub |
| `dx12AsyncPrepareIndexBuffers` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: bundle replay path deleted; typed-failure stub |
| `dx12AsyncPrepareTextureViews` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: bundle replay path deleted; typed-failure stub |
| `dx12AsyncRenderIsRecordingReady` | implemented | 0 | `redstone-gpu` | W2 | — |
| `dx12BeginCommandListWithWait` | implemented | 0 | `redstone-gpu` | W2 | — |
| `dx12CreateHiddenWindow` | stub (intentional) | 0 | `redstone-gpu` | W2 | INTENTIONAL STUB: probe-only hidden HWND; 0 Java call sites |
| `dx12DestroyHiddenWindow` | stub (intentional) | 0 | `redstone-gpu` | W2 | INTENTIONAL STUB: probe-only hidden HWND; 0 Java call sites |
| `dx12DlssIsFgActive` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; NGX/DLSS frame generation removed; returns false |
| `dx12DlssIsFgAvailable` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; NGX/DLSS frame generation removed; returns false |
| `dx12DlssIsSrActive` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; NGX/DLSS super resolution removed; returns false |
| `dx12DlssIsSrAvailable` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; NGX/DLSS super resolution removed; Java status UI still queries it |
| `dx12DrawIndexedIndirectCount` | implemented | 0 | `redstone-abi` | W6 | ORPHAN: no Java declaration or caller; implemented in Rust (`bridge::draw_indexed_indirect_count`) and records the real ExecuteIndirect call |
| `dx12ExecuteBundle` | stub (intentional) | 0 | `redstone-gpu` | W6 | removed 2026-12-14: bundle replay path deleted; typed-failure stub |
| `dx12GetActiveColorTexture` | implemented | 0 | `redstone-gpu` | W2 | 0 Java call sites |
| `dx12GetFsr4Status` | implemented | 0 | `redstone-ffx` | W5 | 0 Java call sites |
| `dx12GetNgxStatus` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; NGX/DLSS removed; returns null status text |
| `dx12GetXessStatus` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; XeSS removed; returns null status text |
| `dx12RtDenoiseSmokeTest` | implemented | 0 | `redstone-rt` | W4 | 0 Java call sites; offline acceptance probe |
| `dx12RtGbufferWaterMask` | stub (intentional) | 0 | `redstone-abi` | W6 | INTENTIONAL STUB (orphan): no Java declaration; superseded by the waterMask argument of dx12RtGbufferFrame |
| `dx12RtHandDenoiseMeasure` | stub (intentional) | 0 | `redstone-rt` | W4 | INTENTIONAL STUB: diagnostic A/B measurement string; no product path |
| `dx12SetDlssConfig` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; no NGX/DLSS path |
| `dx12SetNgxConfig` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; no NGX/DLSS path |
| `dx12SetXessConfig` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; no XeSS path |
| `dx12XessIsActive` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; XeSS removed; returns false |
| `dx12XessIsAvailable` | stub (intentional) | 0 | `redstone-native` | W6 | INTENTIONAL STUB: AMD-only product; XeSS removed; returns false |

### Contract invariants

**208** Java declarations (**197** frozen + **11** v2 additions) + **2** orphan exports = **199** frozen `Java_*` exports, in **mode v2**. `--check` fails if the
Java list, the frozen export snapshot and the manifest disagree. Older revisions claimed 173
exports; that figure is stale. `AGENTS.md` and `docs/PRODUCT.md` both state the current
197 / 199 contract.

The orphan symbols have no Java caller in this tree. They are retained for symbol parity with
the oracle: one is implemented (`dx12DrawIndexedIndirectCount`) and one is an intentional stub
(`dx12RtGbufferWaterMask`). Changing either requires a Java-side contract change.

## Regeneration

The generator is merge-safe by design. It parses every existing export body and:

1. **preserves** an implemented body (and its comment block) byte-for-byte;
2. **refreshes** only canonical generated stubs;
3. **fails** if a manifest `status: stub` entry has a wired body, if a signature no longer
   matches the Java/C++ contract, if an implemented body is missing, or if an export would
   have to move between wave files.

```powershell
# refresh the raw DLL export snapshot (MSVC build tools / dumpbin required)
python renderer/tools/abi/gen_abi.py --dump-exports
# refresh the Java descriptor snapshot (reviewed ABI changes only)
python renderer/tools/abi/gen_abi.py --dump-signatures
# regenerate docs only (never touches Rust)
python renderer/tools/abi/gen_abi.py --doc-only
# regenerate docs + exports; implemented bodies are preserved
python renderer/tools/abi/gen_abi.py
# contract/status/doc gate (no writes; fails on drift)
python renderer/tools/abi/gen_abi.py --check
# prove the next regeneration would not clobber wired code (no writes)
python renderer/tools/abi/gen_abi.py --check-regen
# build the cdylib and diff its exports against the frozen C++ DLL
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/build-renderer.ps1
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
```

The checked-in raw dump is `renderer/tools/abi/data/cpp-exports.txt`; the curated metadata
(semantics, target crate, target wave, status) is `renderer/tools/abi/abi_manifest.json`.
A status change is a reviewed change: update the manifest, the allowlist (if the status is
`stub`) and this document together; `--check` enforces all three.

## Java contract notes

- All declarations are `public static native`, so the second JNI argument is always the class
  (`JClass`), never `this` (`JObject`).
- `String` marshals as a JNI UTF-8 `jstring` (`NewStringUTF` on the C++ side). Java callers log
  these strings, so a null stub degrades to a log line rather than an exception.
- `ByteBuffer` (`dx12MapBuffer`) is a direct buffer over mapped D3D12 memory
  (`NewDirectByteBuffer`); the buffer borrows the mapping, so `dx12UnmapBuffer` must stay paired.
- Array parameters (`float[] camera` = 86 floats, descriptor `int[]`/`long[]` parallel arrays) are
  borrowed for the call only. The callee must never infer a binding count from array length
  (`dx12PushDescriptors` passes `count` explicitly for exactly this reason).
- Handles (`long`) are raw COM / `Dx12Object*` pointers. `0` means absent; validity ends with the
  owning Java object or native resource. The Rust renderer keeps the same rule (`redstone-abi`).
- `dx12RtGbufferWaterMask(long)` is an intentional orphan stub, superseded by the `waterMask`
  parameter of `dx12RtGbufferFrame`.
- Java `boolean` maps to JNI `jboolean` (unsigned 8-bit), so Rust code must return `JNI_FALSE`
  (0) or `JNI_TRUE`, not a Rust `bool`.

## Inventory

| # | Java symbol | Status | Java declaration | JNI signature | C++ semantics (frozen) | Target crate | Wave | Java callers |
|---|---|---|---|---|---|---|---|---|
| 1 | `dx12AcquireSurface` | implemented | `public static native boolean dx12AcquireSurface(long surface)` | `(J)Z` | Acquires the next swapchain back buffer for the surface (waits on the buffer's fence). | `redstone-gpu` | W2 | 2 |
| 2 | `dx12AmdFgIsActive` | implemented | `public static native boolean dx12AmdFgIsActive()` | `()Z` | True when the AMD FG swapchain is attached, the context exists and this frame has inputs. | `redstone-ffx` | W5 | 1 |
| 3 | `dx12AmdFgReset` | implemented | `public static native void dx12AmdFgReset()` | `()V` | Asks AMD Frame Generation to reset its temporal history on the next frame. | `redstone-ffx` | W5 | 0 |
| 4 | `dx12AsyncBundleBegin` | stub (intentional) | `public static native boolean dx12AsyncBundleBegin(long pool, int worker, int frameSlot, long frameValue)` | `(JIIJ)Z` | Starts a worker bundle recording slot (D3D12 bundle allocator + list). | `redstone-gpu` | W6 | 0 |
| 5 | `dx12AsyncBundleDraw` | stub (intentional) | `public static native boolean dx12AsyncBundleDraw(long pool, int worker, int vertexCount, int instanceCount, int firstVertex, int firstInstance)` | `(JIIIII)Z` | Records DrawInstanced into a worker bundle. | `redstone-gpu` | W6 | 0 |
| 6 | `dx12AsyncBundleDrawIndexed` | stub (intentional) | `public static native boolean dx12AsyncBundleDrawIndexed(long pool, int worker, int indexCount, int instanceCount, int firstIndex, int baseVertex, int firstInstance)` | `(JIIIIII)Z` | Records DrawIndexedInstanced into a worker bundle. | `redstone-gpu` | W6 | 0 |
| 7 | `dx12AsyncBundleDrawIndexedIndirect` | stub (intentional) | `public static native boolean dx12AsyncBundleDrawIndexedIndirect(long pool, int worker, long commands, long offset, int drawCount)` | `(JIJJI)Z` | Records ExecuteIndirect(DrawIndexedInstanced) into a worker bundle. | `redstone-gpu` | W6 | 0 |
| 8 | `dx12AsyncBundleEnd` | stub (intentional) | `public static native long dx12AsyncBundleEnd(long pool, int worker)` | `(JI)J` | Closes the worker bundle and returns the ID3D12GraphicsCommandList* handle. | `redstone-gpu` | W6 | 0 |
| 9 | `dx12AsyncBundlePoolCreate` | stub (intentional) | `public static native long dx12AsyncBundlePoolCreate(int workerCount)` | `(I)J` | Creates a bundle recorder pool (one allocator + command list per worker). | `redstone-gpu` | W6 | 0 |
| 10 | `dx12AsyncBundlePoolDestroy` | stub (intentional) | `public static native void dx12AsyncBundlePoolDestroy(long pool)` | `(J)V` | Destroys a bundle recorder pool. | `redstone-gpu` | W6 | 0 |
| 11 | `dx12AsyncBundleRecordPartition` | stub (intentional) | `public static native boolean dx12AsyncBundleRecordPartition(long alloc, long pool, int worker, int baseSlot, int bc, int startDraw, int count, int[] bType, long[] bBuf, long[] bOff, long[] bLen, long[] bView, long[] idxBuf, int[] idxType, int[] idxCount, int[] firstIdx, int[] baseVert, int[] vbSlot, long[] vbBuf, long[] vbOff, int[] vbStride)` | `(JJIIIII[I[J[J[J[J[J[I[I[I[I[I[J[J[I)Z` | Batches per-draw descriptor writes, root table, index/vertex buffers and DrawIndexedInstanced(1) into one JNI call. | `redstone-gpu` | W6 | 0 |
| 12 | `dx12AsyncBundleRecordPartitionShared` | stub (intentional) | `public static native boolean dx12AsyncBundleRecordPartitionShared(long alloc, long pool, int worker, int baseSlot, int bc, int startDraw, int count, int[] bType, long[] bBuf, long[] bOff, long[] bLen, long[] bView, long[] idxBuf, int[] idxType, int[] idxCount, int[] firstIdx, int[] baseVert, int[] vbSlot, long[] vbBuf, long[] vbOff, int[] vbStride)` | `(JJIIIII[I[J[J[J[J[J[I[I[I[I[I[J[J[I)Z` | Same batch as RecordPartition but writes each shared descriptor block once per draw batch. | `redstone-gpu` | W6 | 0 |
| 13 | `dx12AsyncBundleSetDescriptorTable` | stub (intentional) | `public static native boolean dx12AsyncBundleSetDescriptorTable(long pool, int worker, int slot, long gpuHandle)` | `(JIIJ)Z` | Sets a root descriptor table by GPU handle inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 14 | `dx12AsyncBundleSetIndexBuffer` | stub (intentional) | `public static native boolean dx12AsyncBundleSetIndexBuffer(long pool, int worker, long buffer, int indexType)` | `(JIJI)Z` | Sets the index buffer view inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 15 | `dx12AsyncBundleSetPipelineState` | stub (intentional) | `public static native boolean dx12AsyncBundleSetPipelineState(long pool, int worker, long pipeline, boolean hasDepth)` | `(JIJZ)Z` | Binds a PSO and its root signature inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 16 | `dx12AsyncBundleSetVertexBuffer` | stub (intentional) | `public static native boolean dx12AsyncBundleSetVertexBuffer(long pool, int worker, int slot, long buffer, long offset, int stride)` | `(JIIJJI)Z` | Sets a vertex buffer view inside a worker bundle. | `redstone-gpu` | W6 | 0 |
| 17 | `dx12AsyncCurrentFrameSlot` | stub (intentional) | `public static native int dx12AsyncCurrentFrameSlot(long ctx)` | `(J)I` | Current draw-heap frame slot (fenceValue % 4) used to partition descriptors. | `redstone-gpu` | W6 | 0 |
| 18 | `dx12AsyncCurrentFrameValue` | stub (intentional) | `public static native long dx12AsyncCurrentFrameValue(long ctx)` | `(J)J` | Current context fence value used as the bundle allocator frame counter. | `redstone-gpu` | W6 | 0 |
| 19 | `dx12AsyncDescriptorAllocate` | stub (intentional) | `public static native int dx12AsyncDescriptorAllocate(long alloc, int frameSlot, int worker, int count)` | `(JIII)I` | Allocates count contiguous descriptor slots in a (frameSlot, worker) region; -1 when exhausted. | `redstone-gpu` | W6 | 0 |
| 20 | `dx12AsyncDescriptorCreate` | stub (intentional) | `public static native long dx12AsyncDescriptorCreate(int workerCount)` | `(I)J` | Partitions the draw heap into disjoint per-(frameSlot, worker) regions for concurrent descriptor writes. | `redstone-gpu` | W6 | 0 |
| 21 | `dx12AsyncDescriptorDestroy` | stub (intentional) | `public static native void dx12AsyncDescriptorDestroy(long alloc)` | `(J)V` | Destroys the partitioned allocator and restores the synchronous ring reserve. | `redstone-gpu` | W6 | 0 |
| 22 | `dx12AsyncDescriptorGpuHandle` | stub (intentional) | `public static native long dx12AsyncDescriptorGpuHandle(long alloc, int slot)` | `(JI)J` | GPU descriptor handle for an absolute draw-heap slot. | `redstone-gpu` | W6 | 0 |
| 23 | `dx12AsyncDescriptorRegionBase` | stub (intentional) | `public static native int dx12AsyncDescriptorRegionBase(long alloc, int frameSlot, int worker)` | `(JII)I` | Base slot of a (frameSlot, worker) descriptor region; -1 out of range. | `redstone-gpu` | W6 | 0 |
| 24 | `dx12AsyncDescriptorResetFrame` | stub (intentional) | `public static native void dx12AsyncDescriptorResetFrame(long alloc, int frameSlot)` | `(JI)V` | Resets the per-worker allocation cursors of one frame slot. | `redstone-gpu` | W6 | 0 |
| 25 | `dx12AsyncDescriptorWriteCBV` | stub (intentional) | `public static native boolean dx12AsyncDescriptorWriteCBV(long alloc, int slot, long buffer, long offset, long size)` | `(JIJJJ)Z` | Writes a constant-buffer view into a partitioned descriptor slot. | `redstone-gpu` | W6 | 0 |
| 26 | `dx12AsyncDescriptorWriteSRV` | stub (intentional) | `public static native boolean dx12AsyncDescriptorWriteSRV(long alloc, int slot, long view)` | `(JIJ)Z` | Copies an existing texture-view descriptor into a partitioned slot. | `redstone-gpu` | W6 | 0 |
| 27 | `dx12AsyncExecutorAddBundle` | stub (intentional) | `public static native boolean dx12AsyncExecutorAddBundle(long exec, long bundle)` | `(JJ)Z` | Queues a recorded bundle for ordered replay on the main command list. | `redstone-gpu` | W6 | 0 |
| 28 | `dx12AsyncExecutorAddTransition` | stub (intentional) | `public static native boolean dx12AsyncExecutorAddTransition(long exec, long object, int stateBefore, int stateAfter)` | `(JJII)Z` | Adds a resource transition to the main command list. | `redstone-gpu` | W6 | 0 |
| 29 | `dx12AsyncExecutorCreate` | stub (intentional) | `public static native long dx12AsyncExecutorCreate()` | `()J` | Creates the main command-list executor (kFramesInFlight allocators/lists + fence). | `redstone-gpu` | W6 | 0 |
| 30 | `dx12AsyncExecutorDestroy` | stub (intentional) | `public static native void dx12AsyncExecutorDestroy(long exec)` | `(J)V` | Destroys the main command-list executor. | `redstone-gpu` | W6 | 0 |
| 31 | `dx12AsyncExecutorEndFrame` | stub (intentional) | `public static native long dx12AsyncExecutorEndFrame(long exec)` | `(J)J` | Closes and submits the executor frame; returns the submit fence value. | `redstone-gpu` | W6 | 0 |
| 32 | `dx12AsyncExecutorIsFrameInProgress` | stub (intentional) | `public static native boolean dx12AsyncExecutorIsFrameInProgress(long exec)` | `(J)Z` | True while the executor has an open frame. | `redstone-gpu` | W6 | 0 |
| 33 | `dx12AsyncExecutorLastFenceValue` | stub (intentional) | `public static native long dx12AsyncExecutorLastFenceValue(long exec)` | `(J)J` | Fence value of the executor's last submit. | `redstone-gpu` | W6 | 0 |
| 34 | `dx12AsyncExecutorTryBeginFrame` | stub (intentional) | `public static native boolean dx12AsyncExecutorTryBeginFrame(long exec)` | `(J)Z` | Non-blocking begin of an executor frame; false when the previous frame is unfinished. | `redstone-gpu` | W6 | 0 |
| 35 | `dx12AsyncExecutorWaitFrame` | stub (intentional) | `public static native boolean dx12AsyncExecutorWaitFrame(long exec, long fenceValue, long timeoutMs)` | `(JJJ)Z` | Blocks until the executor fence reaches a value (timeoutMs 0 = infinite). | `redstone-gpu` | W6 | 0 |
| 36 | `dx12AsyncFenceCreate` | stub (intentional) | `public static native long dx12AsyncFenceCreate()` | `()J` | Creates a fence manager (ID3D12Fence + monitor thread). | `redstone-gpu` | W6 | 0 |
| 37 | `dx12AsyncFenceDestroy` | stub (intentional) | `public static native void dx12AsyncFenceDestroy(long mgr)` | `(J)V` | Destroys a fence manager. | `redstone-gpu` | W6 | 0 |
| 38 | `dx12AsyncFenceIsComplete` | stub (intentional) | `public static native boolean dx12AsyncFenceIsComplete(long mgr, long value)` | `(JJ)Z` | True when the manager fence has reached the value. | `redstone-gpu` | W6 | 0 |
| 39 | `dx12AsyncFenceRegisterCallback` | stub (intentional) | `public static native boolean dx12AsyncFenceRegisterCallback(long mgr, long value, Dx12FenceCallback callback, long timeoutMs)` | `(JJLcom/xgdt/dx12/dx12/Dx12FenceCallback;J)Z` | Registers a Java Dx12FenceCallback invoked off-thread when the fence value completes. | `redstone-gpu` | W6 | 0 |
| 40 | `dx12AsyncFenceSignal` | stub (intentional) | `public static native boolean dx12AsyncFenceSignal(long mgr, long value)` | `(JJ)Z` | Signals the manager fence with a value. | `redstone-gpu` | W6 | 0 |
| 41 | `dx12AsyncFenceWait` | stub (intentional) | `public static native boolean dx12AsyncFenceWait(long mgr, long value, long timeoutMs)` | `(JJJ)Z` | Blocks until the manager fence reaches a value. | `redstone-gpu` | W6 | 0 |
| 42 | `dx12AsyncPrepareCBVBuffers` | stub (intentional) | `public static native boolean dx12AsyncPrepareCBVBuffers(long ctx, long[] buffers)` | `(J[J)Z` | Transitions a batch of buffers to VERTEX_AND_CONSTANT_BUFFER on the main list before bundle replay. | `redstone-gpu` | W6 | 0 |
| 43 | `dx12AsyncPrepareIndexBuffers` | stub (intentional) | `public static native boolean dx12AsyncPrepareIndexBuffers(long ctx, long[] buffers)` | `(J[J)Z` | Transitions a batch of buffers to INDEX_BUFFER on the main list before bundle replay. | `redstone-gpu` | W6 | 0 |
| 44 | `dx12AsyncPrepareTextureViews` | stub (intentional) | `public static native boolean dx12AsyncPrepareTextureViews(long ctx, long[] views)` | `(J[J)Z` | Transitions a batch of texture views to SHADER_RESOURCE on the main list before bundle replay. | `redstone-gpu` | W6 | 0 |
| 45 | `dx12AsyncRenderBeginFrame` | implemented | `public static native boolean dx12AsyncRenderBeginFrame(long ctx)` | `(J)Z` | Asks the async render thread to acquire the surface and start a frame; false when the previous frame is unfinished. | `redstone-gpu` | W2 | 1 |
| 46 | `dx12AsyncRenderIsRecordingReady` | implemented | `public static native boolean dx12AsyncRenderIsRecordingReady(long ctx)` | `(J)Z` | True once the async render thread reached the recording-ready barrier. | `redstone-gpu` | W2 | 0 |
| 47 | `dx12AsyncRenderWaitComplete` | implemented | `public static native boolean dx12AsyncRenderWaitComplete(long ctx, long timeoutMs)` | `(JJ)Z` | Blocks until the async render frame is submitted and presented (or times out). | `redstone-gpu` | W2 | 1 |
| 48 | `dx12AsyncRenderWaitRecordingReady` | implemented | `public static native boolean dx12AsyncRenderWaitRecordingReady(long ctx, long timeoutMs)` | `(JJ)Z` | Blocks until the async render thread reaches the recording-ready barrier. | `redstone-gpu` | W2 | 1 |
| 49 | `dx12AsyncSendCommandsReady` | implemented | `public static native boolean dx12AsyncSendCommandsReady(long ctx)` | `(J)Z` | Signals the async render thread that command recording is complete. | `redstone-gpu` | W2 | 1 |
| 50 | `dx12BeginCommandList` | implemented | `public static native void dx12BeginCommandList(long ctx)` | `(J)V` | Resets the context allocator and opens its command list. | `redstone-gpu` | W2 | 4 |
| 51 | `dx12BeginCommandListWithWait` | implemented | `public static native void dx12BeginCommandListWithWait(long ctx, long waitForValue)` | `(JJ)V` | Opens a command list after blocking on the queue fence value (0 = no wait). | `redstone-gpu` | W2 | 0 |
| 52 | `dx12BeginRenderPass` | implemented | `public static native void dx12BeginRenderPass(long ctx, long[] colorTextures, int[] colorMips, byte[] colorClearFlags, float[] clearColors, long depthTexture, int depthMip, byte depthClearFlag, double depthClearValue, int x, int y, int w, int h)` | `(J[J[I[B[FJIBDIIII)V` | Creates RTV/DSV descriptors, transitions attachments, sets targets/viewport/scissor and optional clears. | `redstone-gpu` | W2 | 12 |
| 53 | `dx12BlitSurface` | implemented | `public static native void dx12BlitSurface(long ctx, long surface, long texture)` | `(JJJ)V` | Copies a texture into the acquired back buffer on the context's open command list. | `redstone-passes` | W3 | 2 |
| 54 | `dx12ClearAsyncRenderCtx` | implemented | `public static native void dx12ClearAsyncRenderCtx()` | `()V` | Clears the global async render context handle (Java-side timeout recovery). | `redstone-gpu` | W2 | 1 |
| 55 | `dx12ClearColorTexture` | implemented | `public static native void dx12ClearColorTexture(long ctx, long texture, float r, float g, float b, float a)` | `(JJFFFF)V` | Records a full-texture colour clear. | `redstone-gpu` | W2 | 4 |
| 56 | `dx12ClearColorTextureRegion` | implemented | `public static native void dx12ClearColorTextureRegion(long ctx, long texture, float r, float g, float b, float a, int x, int y, int w, int h)` | `(JJFFFFIIII)V` | Records a rectangular colour clear (GUI item-atlas stale-slot path). | `redstone-gpu` | W2 | 1 |
| 57 | `dx12ClearDepthTexture` | implemented | `public static native void dx12ClearDepthTexture(long ctx, long texture, double depth)` | `(JJD)V` | Records a full-texture depth clear. | `redstone-gpu` | W2 | 2 |
| 58 | `dx12ClearDepthTextureRegion` | implemented | `public static native void dx12ClearDepthTextureRegion(long ctx, long texture, double depth, int x, int y, int w, int h)` | `(JJDIIII)V` | Records a rectangular depth clear. | `redstone-gpu` | W2 | 1 |
| 59 | `dx12ConfigureSurface` | implemented | `public static native boolean dx12ConfigureSurface(long surface, int width, int height, int presentMode)` | `(JIII)Z` | ResizeBuffers to width x height with the given present mode. | `redstone-gpu` | W2 | 2 |
| 60 | `dx12CopyBuffer` | implemented | `public static native void dx12CopyBuffer(long ctx, long src, long srcOffset, long dst, long dstOffset, long size)` | `(JJJJJJ)V` | Records CopyBufferRegion. | `redstone-gpu` | W2 | 4 |
| 61 | `dx12CopyBufferToTexture` | implemented | `public static native void dx12CopyBufferToTexture(long ctx, long srcBuf, long srcOffset, int srcWidth, int srcHeight, long dstTex, int mip, int layer, int dstX, int dstY, int w, int h)` | `(JJJIIJIIIIII)V` | Copies a (possibly padded) source buffer sub-rect into a texture. | `redstone-gpu` | W2 | 1 |
| 62 | `dx12CopyTextureToBuffer` | implemented | `public static native void dx12CopyTextureToBuffer(long ctx, long srcTex, int mip, int layer, int srcX, int srcY, int w, int h, long dstBuf, long dstOffset)` | `(JJIIIIIIJJ)V` | Copies a texture sub-rect into a 256-byte-row-pitch readback buffer. | `redstone-gpu` | W2 | 1 |
| 63 | `dx12CopyTextureToTexture` | implemented | `public static native void dx12CopyTextureToTexture(long ctx, long srcTex, long dstTex, int mip, int layer, int srcX, int srcY, int dstX, int dstY, int w, int h)` | `(JJJIIIIIIII)V` | Copies a texture sub-rect into another texture. | `redstone-gpu` | W2 | 3 |
| 64 | `dx12CreateBuffer` | implemented | `public static native long dx12CreateBuffer(int usage, long size)` | `(IJ)J` | Creates a buffer and returns a Dx12Object* handle (0 + Java exception on failure). | `redstone-gpu` | W2 | 1 |
| 65 | `dx12CreateCommandEncoder` | implemented | `public static native long dx12CreateCommandEncoder()` | `()J` | Creates a CommandContext* (allocator, command list, fence). | `redstone-gpu` | W2 | 2 |
| 66 | `dx12CreateComputePipeline` | implemented | `public static native long dx12CreateComputePipeline(byte[] cs, int srvCount, int uavCount, int constCount)` | `([BIII)J` | Compiles an HLSL cs_5_1 entry and builds its root signature + PSO (b0 constants, t/u table). | `redstone-passes` | W3 | 2 |
| 67 | `dx12CreateDevice` | implemented | `public static native String dx12CreateDevice()` | `()Ljava/lang/String;` | Creates the D3D12 device/queue/heaps, runs the resource self-test and returns adapter + feature level + result. | `redstone-gpu` | W2 | 3 |
| 68 | `dx12CreateGraphicsPipeline` | implemented | `public static native long dx12CreateGraphicsPipeline(ByteBuffer desc)` | `(Ljava/nio/ByteBuffer;)J` | Parses the packed descriptor buffer, compiles VS/PS and builds the root signature + with/without-depth PSO pair. | `redstone-gpu` | W2 | 4 |
| 69 | `dx12CreateHiddenWindow` | stub (intentional) | `public static native long dx12CreateHiddenWindow(int width, int height)` | `(II)J` | Creates a hidden Win32 window and returns its HWND. | `redstone-gpu` | W2 | 0 |
| 70 | `dx12CreateQueryPool` | implemented | `public static native long dx12CreateQueryPool(int size)` | `(I)J` | Creates a timestamp query pool. | `redstone-gpu` | W2 | 1 |
| 71 | `dx12CreateSampler` | implemented | `public static native long dx12CreateSampler(int addressU, int addressV, int minFilter, int magFilter, int maxAnisotropy, float maxLod)` | `(IIIIIF)J` | Creates a static sampler object handle. | `redstone-gpu` | W2 | 1 |
| 72 | `dx12CreateSurface` | implemented | `public static native long dx12CreateSurface(long hwnd)` | `(J)J` | Creates a DXGI flip swapchain for an HWND and returns Dx12Surface*. | `redstone-gpu` | W2 | 2 |
| 73 | `dx12CreateTexture` | implemented | `public static native long dx12CreateTexture(int usage, int format, int width, int height, int depthOrLayers, int mipLevels)` | `(IIIIII)J` | Creates a texture (usage, format, dimensions, layers, mips) and returns Dx12Object*. | `redstone-gpu` | W2 | 1 |
| 74 | `dx12CreateTextureView` | implemented | `public static native long dx12CreateTextureView(long textureHandle, int baseMipLevel, int mipLevels)` | `(JII)J` | Creates a mip-sliced texture view Dx12Object*. | `redstone-gpu` | W2 | 1 |
| 75 | `dx12DestroyAsyncRenderer` | implemented | `public static native void dx12DestroyAsyncRenderer()` | `()V` | Destroys the async render thread and its events. | `redstone-gpu` | W2 | 1 |
| 76 | `dx12DestroyCommandEncoder` | implemented | `public static native void dx12DestroyCommandEncoder(long ctx)` | `(J)V` | Destroys a CommandContext. | `redstone-gpu` | W2 | 2 |
| 77 | `dx12DestroyComputePipeline` | implemented | `public static native void dx12DestroyComputePipeline(long pipeline)` | `(J)V` | Destroys a compute pipeline. | `redstone-passes` | W3 | 1 |
| 78 | `dx12DestroyHiddenWindow` | stub (intentional) | `public static native void dx12DestroyHiddenWindow(long hwnd)` | `(J)V` | Destroys a hidden window. | `redstone-gpu` | W2 | 0 |
| 79 | `dx12DestroyPipeline` | implemented | `public static native void dx12DestroyPipeline(long pipeline)` | `(J)V` | Destroys a graphics pipeline (root signature + PSOs). | `redstone-gpu` | W2 | 28 |
| 80 | `dx12DestroyQueryPool` | implemented | `public static native void dx12DestroyQueryPool(long pool)` | `(J)V` | Destroys a query pool. | `redstone-gpu` | W2 | 1 |
| 81 | `dx12DestroyResource` | implemented | `public static native void dx12DestroyResource(long handle)` | `(J)V` | Destroys any Dx12Object* created by the create* methods. | `redstone-gpu` | W2 | 5 |
| 82 | `dx12DestroySurface` | implemented | `public static native void dx12DestroySurface(long surface)` | `(J)V` | Destroys a swapchain surface. | `redstone-gpu` | W2 | 2 |
| 83 | `dx12DispatchCompute` | implemented | `public static native String dx12DispatchCompute(long ctx, long pipeline, int[] constants, long[] srvBuffers, int[] srvOffsets, int[] srvCounts, int[] srvStrides, long[] uavBuffers, int[] uavOffsets, int[] uavCounts, int[] uavStrides, int groupX, int groupY, int groupZ)` | `(JJ[I[J[I[I[I[J[I[I[IIII)Ljava/lang/String;` | Binds packed SRV/UAV structured-buffer views and records one compute Dispatch. | `redstone-passes` | W3 | 2 |
| 84 | `dx12DlssBeginFrame` | implemented | `public static native void dx12DlssBeginFrame(boolean active, boolean notRenderingGameFrames)` | `(ZZ)V` | Starts the per-frame depth/camera capture that feeds DLSS and the AMD temporal paths. | `redstone-ffx` | W5 | 2 |
| 85 | `dx12DlssCaptureFrame` | implemented | `public static native boolean dx12DlssCaptureFrame(long ctx, long surface, long depthTex, float[] data)` | `(JJJ[F)Z` | Captures depth + a 98-float camera block and generates motion vectors in the shared capture path. | `redstone-ffx` | W5 | 1 |
| 86 | `dx12DlssIsFgActive` | stub (intentional) | `public static native boolean dx12DlssIsFgActive()` | `()Z` | True when NGX DLSS frame generation is active. | `redstone-native` | W6 | 0 |
| 87 | `dx12DlssIsFgAvailable` | stub (intentional) | `public static native boolean dx12DlssIsFgAvailable()` | `()Z` | True when NGX DLSS frame generation is available. | `redstone-native` | W6 | 0 |
| 88 | `dx12DlssIsSrActive` | stub (intentional) | `public static native boolean dx12DlssIsSrActive()` | `()Z` | True when NGX DLSS super resolution is active. | `redstone-native` | W6 | 0 |
| 89 | `dx12DlssIsSrAvailable` | stub (intentional) | `public static native boolean dx12DlssIsSrAvailable()` | `()Z` | True when NGX DLSS super resolution is available. | `redstone-native` | W6 | 0 |
| 90 | `dx12DlssReset` | implemented | `public static native void dx12DlssReset()` | `()V` | Resets DLSS temporal history and the AMD FG history on scene/size/config changes. | `redstone-ffx` | W5 | 1 |
| 91 | `dx12Draw` | implemented | `public static native boolean dx12Draw(long ctx, int vertexCount, int instanceCount, int firstVertex, int firstInstance)` | `(JIIII)Z` | Records DrawInstanced on the open pass. | `redstone-gpu` | W2 | 11 |
| 92 | `dx12DrawIndexed` | implemented | `public static native boolean dx12DrawIndexed(long ctx, int indexCount, int instanceCount, int firstIndex, int baseVertex, int firstInstance)` | `(JIIIII)Z` | Records DrawIndexedInstanced on the open pass. | `redstone-gpu` | W2 | 5 |
| 93 | `dx12DrawIndexedBatch` | implemented | `public static native boolean dx12DrawIndexedBatch(long ctx, int count, int cbvIndex, long[] cbvBuffers, long[] cbvOffsets, int[] indexCounts, int[] firstIndices, int[] baseVertices, int instanceCount, int firstInstance)` | `(JII[J[J[I[I[III)Z` | ABI v2: records N DrawIndexedInstanced calls in one native call, optionally setting one root CBV per record (the terrain ChunkSection); the caller keeps PSO/vertex/index/descriptor state. | `redstone-gpu` | W2 | 2 |
| 94 | `dx12DrawIndexedIndirect` | implemented | `public static native boolean dx12DrawIndexedIndirect(long ctx, long commands, long offset, int drawCount)` | `(JJJI)Z` | Records ExecuteIndirect(DrawIndexedInstanced). | `redstone-gpu` | W2 | 2 |
| 95 | `dx12DrawIndexedIndirectCount` | implemented | — (no Java declaration) | `(jlong, jlong, jlong, jlong, jlong, jint) -> jboolean` | Records ExecuteIndirect(DrawIndexedInstanced) with a GPU-side count buffer. | `redstone-abi` | W6 | 0 |
| 96 | `dx12DrawIndirect` | implemented | `public static native boolean dx12DrawIndirect(long ctx, long commands, long offset, int drawCount)` | `(JJJI)Z` | Records ExecuteIndirect(DrawInstanced). | `redstone-gpu` | W2 | 1 |
| 97 | `dx12DumpSurfaceToPpm` | implemented | `public static native boolean dx12DumpSurfaceToPpm(long surface, String path)` | `(JLjava/lang/String;)Z` | Waits idle and writes the presented swapchain back buffer to a P6 PPM file. | `redstone-diag` | W3 | 2 |
| 98 | `dx12DumpTextureToFile` | stub (intentional) | `public static native void dx12DumpTextureToFile(long texHandle, String tag)` | `(JLjava/lang/String;)V` | Dumps a texture to dx12_dump_<tag>.bmp and logs an ASCII thumbnail. | `redstone-diag` | W3 | 3 |
| 99 | `dx12EndCommandList` | implemented | `public static native void dx12EndCommandList(long ctx)` | `(J)V` | Closes the open command list. | `redstone-gpu` | W2 | 1 |
| 100 | `dx12EndRenderPass` | implemented | `public static native void dx12EndRenderPass(long ctx)` | `(J)V` | Ends the current render pass. | `redstone-gpu` | W2 | 14 |
| 101 | `dx12EnumerateAdapters` | implemented | `public static native String dx12EnumerateAdapters()` | `()Ljava/lang/String;` | Returns a JSON array describing the DXGI adapters. | `redstone-gpu` | W2 | 1 |
| 102 | `dx12ExecuteBundle` | stub (intentional) | `public static native boolean dx12ExecuteBundle(long ctx, long bundle)` | `(JJ)Z` | Replays a recorded bundle on the main command list and invalidates the PSO cache. | `redstone-gpu` | W6 | 0 |
| 103 | `dx12Fsr4IsActive` | implemented | `public static native boolean dx12Fsr4IsActive()` | `()Z` | True when the FSR4 context exists and its config is enabled. | `redstone-ffx` | W5 | 1 |
| 104 | `dx12Fsr4IsAvailable` | implemented | `public static native boolean dx12Fsr4IsAvailable()` | `()Z` | True when the AMD FSR4 DLL is loaded and the device can create a context. | `redstone-ffx` | W5 | 1 |
| 105 | `dx12Fsr4Present` | implemented | `public static native boolean dx12Fsr4Present(long ctx, long surface, long colorTex, long depthTex, long mvTex, int renderW, int renderH)` | `(JJJJJII)Z` | Upscales the render-resolution colour into the acquired back buffer before present; false leaves normal present in charge. | `redstone-ffx` | W5 | 1 |
| 106 | `dx12Fsr4SetConfig` | implemented | `public static native void dx12Fsr4SetConfig(boolean enabled, int quality)` | `(ZI)V` | Pushes FSR4 enabled + quality preset (0 NativeAA .. 4 UltraPerformance). | `redstone-ffx` | W5 | 1 |
| 107 | `dx12Fsr4SetPresentInputs` | implemented | `public static native void dx12Fsr4SetPresentInputs(long depthTex, long mvTex, int renderW, int renderH)` | `(JJII)V` | Pushes the present-path depth/motion-vector handles and render resolution. | `redstone-ffx` | W5 | 1 |
| 108 | `dx12GetActiveColorTexture` | implemented | `public static native long dx12GetActiveColorTexture(long ctx)` | `(J)J` | Returns the first live colour attachment of the current pass, or 0 outside a pass. | `redstone-gpu` | W2 | 0 |
| 109 | `dx12GetActiveSurfaceHandle` | implemented | `public static native long dx12GetActiveSurfaceHandle()` | `()J` | Returns the currently active surface handle. | `redstone-gpu` | W2 | 4 |
| 110 | `dx12GetAmdFgStatus` | implemented | `public static native String dx12GetAmdFgStatus()` | `()Ljava/lang/String;` | One-line AMD FG status plus rendered/presented frame counters. | `redstone-ffx` | W5 | 1 |
| 111 | `dx12GetBackBufferHandle` | implemented | `public static native long dx12GetBackBufferHandle(long surface)` | `(J)J` | Returns the native resource pointer of the acquired back buffer. | `redstone-gpu` | W2 | 1 |
| 112 | `dx12GetCapabilities` | implemented | `public static native String dx12GetCapabilities()` | `()Ljava/lang/String;` | Returns the DX12 Ultimate capability summary (feature level, DXR, mesh shaders, VRS, sampler feedback). | `redstone-gpu` | W2 | 1 |
| 113 | `dx12GetDeviceHandle` | implemented | `public static native long dx12GetDeviceHandle()` | `()J` | Returns the global ID3D12Device* pointer (0 = uninitialised). | `redstone-gpu` | W2 | 1 |
| 114 | `dx12GetFenceValue` | implemented | `public static native long dx12GetFenceValue(long ctx)` | `(J)J` | Current global queue fence value. | `redstone-gpu` | W2 | 2 |
| 115 | `dx12GetFsr4Status` | implemented | `public static native String dx12GetFsr4Status()` | `()Ljava/lang/String;` | One-line FSR4 status text. | `redstone-ffx` | W5 | 0 |
| 116 | `dx12GetHdrStatus` | implemented | `public static native String dx12GetHdrStatus()` | `()Ljava/lang/String;` | One-line HDR status: mode, display colour space, peak luminance, paper white. | `redstone-gpu` | W2 | 1 |
| 117 | `dx12GetNgxStatus` | stub (intentional) | `public static native String dx12GetNgxStatus()` | `()Ljava/lang/String;` | NGX/DLSS status text. | `redstone-native` | W6 | 0 |
| 118 | `dx12GetQueueHandle` | implemented | `public static native long dx12GetQueueHandle()` | `()J` | Returns the global ID3D12CommandQueue* pointer (0 = uninitialised). | `redstone-gpu` | W2 | 1 |
| 119 | `dx12GetTimestampFrequency` | implemented | `public static native long dx12GetTimestampFrequency()` | `()J` | GPU timestamp frequency in ticks per second. | `redstone-gpu` | W2 | 2 |
| 120 | `dx12GetTimestampNow` | implemented | `public static native long dx12GetTimestampNow(long ctx)` | `(J)J` | Reads the GPU timestamp now (blocking). | `redstone-gpu` | W2 | 1 |
| 121 | `dx12GetXessStatus` | stub (intentional) | `public static native String dx12GetXessStatus()` | `()Ljava/lang/String;` | XeSS status text. | `redstone-native` | W6 | 0 |
| 122 | `dx12InitAsyncRenderer` | implemented | `public static native void dx12InitAsyncRenderer(int workerCount)` | `(I)V` | Starts the dedicated render thread (workerCount is currently ignored). | `redstone-gpu` | W2 | 1 |
| 123 | `dx12IsListOpen` | implemented | `public static native boolean dx12IsListOpen(long ctx)` | `(J)Z` | True when the context's command list is open for recording. | `redstone-gpu` | W2 | 1 |
| 124 | `dx12IsSurfaceSuboptimal` | implemented | `public static native boolean dx12IsSurfaceSuboptimal(long surface)` | `(J)Z` | Whether the last present reported a suboptimal/occluded status. | `redstone-gpu` | W2 | 1 |
| 125 | `dx12MapBuffer` | implemented | `public static native ByteBuffer dx12MapBuffer(long bufferHandle, long offset, long length, boolean read, boolean write)` | `(JJJZZ)Ljava/nio/ByteBuffer;` | Maps a buffer region and returns a direct ByteBuffer over the mapped memory. | `redstone-gpu` | W2 | 1 |
| 126 | `dx12NrcConfigure` | implemented | `public static native void dx12NrcConfigure(int enabled, int resDiv, int trainSamples, int trainEvery, int holdout, int debugView, float gain, float albedo, float roughness, float learningRate, int lrHalfLife, float lrFloor, float bboxSnap, float resetBbox, float resetCamera, float resetSun, int resetCooldown, float giFraction, float giMaskDepth, float giMaskNormal, float displayGamma, float albedoPrior)` | `(IIIIIIFFFFIFFFFFIFFFFF)V` | Pushes the NRC tuning block (grid, training schedule, learning rate, composite terms). | `redstone-ffx` | W5 | 1 |
| 127 | `dx12NrcDiag` | implemented | `public static native float[] dx12NrcDiag()` | `()[F` | Non-blocking float[33] NRC diagnostics (counters, error, GI composite accounting). | `redstone-ffx` | W5 | 1 |
| 128 | `dx12NrcEnsure` | implemented | `public static native boolean dx12NrcEnsure(int width, int height)` | `(II)Z` | Allocates NRC buffers and compiles its kernels for a render size. | `redstone-ffx` | W5 | 1 |
| 129 | `dx12NrcFrame` | implemented | `public static native boolean dx12NrcFrame(long ctx, long depthView, long predTex, long giTex, long sceneColor, float[] camera, int width, int height)` | `(JJJJJ[FII)Z` | Records one whole NRC frame: inputs, traced targets, inference/training, predicted radiance and GI composite terms. | `redstone-ffx` | W5 | 1 |
| 130 | `dx12NrcIndirectGain` | implemented | `public static native float dx12NrcIndirectGain()` | `()F` | Current NRC indirect-gain blend knob. | `redstone-ffx` | W5 | 1 |
| 131 | `dx12NrcPrewarm` | implemented | `public static native boolean dx12NrcPrewarm(int width, int height)` | `(II)Z` | Starts creating the NRC ffx context on a worker thread (first context costs ~20 s of driver compile). | `redstone-ffx` | W5 | 1 |
| 132 | `dx12NrcShutdown` | implemented | `public static native void dx12NrcShutdown()` | `()V` | Shuts NRC down and releases its context. | `redstone-ffx` | W5 | 1 |
| 133 | `dx12NrcStatus` | implemented | `public static native String dx12NrcStatus()` | `()Ljava/lang/String;` | One-line NRC status text. | `redstone-ffx` | W5 | 3 |
| 134 | `dx12PresentSurface` | implemented | `public static native void dx12PresentSurface(long surface)` | `(J)V` | Presents the acquired back buffer with the 26.4 DXGI table (FIFO=(1,0), MAILBOX=(1,DO_NOT_WAIT), immediate override for interpolated frames; skipped while the async render thread owns present). | `redstone-gpu` | W2 | 2 |
| 135 | `dx12PushDescriptors` | implemented | `public static native boolean dx12PushDescriptors(long ctx, int count, int[] types, long[] buffers, long[] offsets, long[] lengths, int[] texelFormats, long[] views)` | `(JI[I[J[J[J[I[J)Z` | Writes count descriptors into the transient per-frame heap and binds root table 0. | `redstone-gpu` | W2 | 5 |
| 136 | `dx12ReadbackSurfacePixels` | implemented | `public static native int[] dx12ReadbackSurfacePixels(long surface)` | `(J)[I` | Waits idle and reads a 3x3 RGBA sample from the current back buffer (int[36]). | `redstone-diag` | W3 | 1 |
| 137 | `dx12ReadbackTexturePixels` | stub (intentional) | `public static native int[] dx12ReadbackTexturePixels(long texHandle)` | `(J)[I` | Waits idle and reads a 3x3 RGBA sample from a texture (int[36]). | `redstone-diag` | W3 | 1 |
| 138 | `dx12ReadQueryValue` | implemented | `public static native long dx12ReadQueryValue(long pool, int index)` | `(JI)J` | Reads one timestamp value (blocking). | `redstone-gpu` | W2 | 1 |
| 139 | `dx12ReadQueryValues` | implemented | `public static native void dx12ReadQueryValues(long pool, int start, int count, long[] out)` | `(JII[J)V` | Reads count timestamps into a long[] (blocking). | `redstone-gpu` | W2 | 1 |
| 140 | `dx12RtBuildScene` | implemented | `public static native boolean dx12RtBuildScene(long ctx)` | `(J)Z` | Builds BLAS for dirty sections and rebuilds the TLAS for the frame on the open command list. | `redstone-rt` | W4 | 2 |
| 141 | `dx12RtClearScene` | implemented | `public static native void dx12RtClearScene()` | `()V` | Clears the whole RT scene (dimension change / world exit). | `redstone-rt` | W4 | 1 |
| 142 | `dx12RtDenoiseConfigure` | implemented | `public static native void dx12RtDenoiseConfigure(boolean enabled, int signal, int penumbraTenths)` | `(ZII)V` | Pushes the Ray Regeneration config (enabled, signal contract, penumbra radius in tenths of a pixel). | `redstone-rt` | W4 | 1 |
| 143 | `dx12RtDenoiseDispatch` | implemented | `public static native boolean dx12RtDenoiseDispatch(long ctx, long visibility, long outDenoised, float[] camera, int width, int height)` | `(JJJ[FII)Z` | Runs the FSR Ray Regeneration denoiser on the visibility mask and writes R16_FLOAT resolved visibility. | `redstone-rt` | W4 | 1 |
| 144 | `dx12RtDenoiseRadianceDispatch` | implemented | `public static native boolean dx12RtDenoiseRadianceDispatch(long ctx, long visibility, long radiance, long reference, long outDenoised, float[] camera, int width, int height)` | `(JJJJJ[FII)Z` | Runs the denoiser in radiance mode (shadowed radiance + unshadowed reference) and writes resolved visibility. | `redstone-rt` | W4 | 1 |
| 145 | `dx12RtDenoiseRadianceStats` | implemented | `public static native String dx12RtDenoiseRadianceStats()` | `()Ljava/lang/String;` | Reads back the radiance ring means and the per-pixel transfer ratio (blocking one-shot). | `redstone-rt` | W4 | 3 |
| 146 | `dx12RtDenoiseSmokeTest` | implemented | `public static native String dx12RtDenoiseSmokeTest()` | `()Ljava/lang/String;` | Offscreen denoiser self-test that writes raw/denoised evidence images. | `redstone-rt` | W4 | 0 |
| 147 | `dx12RtDenoiseStatus` | implemented | `public static native String dx12RtDenoiseStatus()` | `()Ljava/lang/String;` | Denoiser status text plus the last dispatch summary. | `redstone-rt` | W4 | 1 |
| 148 | `dx12RtDispatch` | implemented | `public static native boolean dx12RtDispatch(long ctx, long depthView, long outTexture, long uniformBuffer, int uniformOffset, int width, int height)` | `(JJJJIII)Z` | Dispatches the RT sun-visibility mask from scene depth into an RGBA16F UAV. | `redstone-rt` | W4 | 2 |
| 149 | `dx12RtDispatchRadiance` | implemented | `public static native boolean dx12RtDispatchRadiance(long ctx, long depthView, long radianceTex, long referenceTex, long uniformBuffer, int uniformOffset, int width, int height, float cameraX, float cameraY, float cameraZ)` | `(JJJJJIIIFFF)Z` | Dispatches multi-light RTGI radiance (shadowed + unshadowed reference) from scene depth. | `redstone-rt` | W4 | 1 |
| 150 | `dx12RtDispatchPathTrace` | implemented | `public static native boolean dx12RtDispatchPathTrace(long ctx, long directDiffuseTex, long indirectDiffuseTex, long directSpecularTex, long indirectSpecularTex, long uniformBuffer, int uniformOffset, int width, int height, float cameraX, float cameraY, float cameraZ)` | `(JJJJJJIIIFFF)Z` | ABI v2: dispatches the opt-in DXR path-tracing prototype into four caller-owned RGBA16F direct/indirect diffuse+specular signal targets using a caller-owned PathTraceConstants block (rt_path_trace=1 only). | `redstone-rt` | W4 | 1 |
| 151 | `dx12RtDispatchReflections` | implemented | `public static native boolean dx12RtDispatchReflections(long ctx, long depthView, long outTex, long sceneColorView, long uniformBuffer, int uniformOffset, int width, int height, float cameraX, float cameraY, float cameraZ)` | `(JJJJJIIIFFF)Z` | Dispatches water reflections (one ray per water pixel) into an RGBA16F UAV. | `redstone-rt` | W4 | 1 |
| 152 | `dx12RtEnsurePipeline` | implemented | `public static native boolean dx12RtEnsurePipeline()` | `()Z` | Creates the RT shadow RTPSO without recording any command. | `redstone-rt` | W4 | 1 |
| 153 | `dx12RtGbufferConfigure` | implemented | `public static native void dx12RtGbufferConfigure(boolean enabled)` | `(Z)V` | Enables/disables the shared G-buffer guide pass (driver-managed, not a user switch). | `redstone-rt` | W4 | 2 |
| 154 | `dx12RtGbufferFrame` | implemented | `public static native boolean dx12RtGbufferFrame(long ctx, long colour, long visibility, long waterMask, float[] camera, int width, int height)` | `(JJJJ[FII)Z` | Records the shared G-buffer guides from colour, visibility, the per-frame water mask and the 86-float camera block. | `redstone-rt` | W4 | 1 |
| 155 | `dx12RtGbufferStatus` | implemented | `public static native String dx12RtGbufferStatus()` | `()Ljava/lang/String;` | G-buffer status + guide provenance + a one-shot guide readback. | `redstone-rt` | W4 | 4 |
| 156 | `dx12RtGbufferWaterMask` | stub (intentional) | — (no Java declaration) | `(jlong) -> void` | Sets the water-mask texture used by the G-buffer. | `redstone-abi` | W6 | 0 |
| 157 | `dx12RtGlassMask` | implemented | `public static native int dx12RtGlassMask(float[] camera, int width, int height)` | `([FII)I` | CPU-rasterises collected glass triangles and returns the covered pixel count (-1 = bad input). | `redstone-rt` | W4 | 1 |
| 158 | `dx12RtHandDenoiseConfigure` | implemented | `public static native void dx12RtHandDenoiseConfigure(boolean enabled, int strengthPercent)` | `(ZI)V` | Pushes the hand-denoiser config (enabled, strength 0..100 mapped to 0..1). | `redstone-rt` | W4 | 1 |
| 159 | `dx12RtHandDenoiseDispatch` | implemented | `public static native boolean dx12RtHandDenoiseDispatch(long ctx, long visibility, long outHand, float[] camera, int width, int height)` | `(JJJ[FII)Z` | Runs the hand spatio-temporal filter on the mask and writes an R16_FLOAT output. | `redstone-rt` | W4 | 1 |
| 160 | `dx12RtHandDenoiseMeasure` | stub (intentional) | `public static native String dx12RtHandDenoiseMeasure()` | `()Ljava/lang/String;` | Offscreen hand-denoiser measurement with the real shaders and the real AMD denoiser. | `redstone-rt` | W4 | 0 |
| 161 | `dx12RtHandDenoiseStatus` | implemented | `public static native String dx12RtHandDenoiseStatus()` | `()Ljava/lang/String;` | Hand-denoiser status text (enabled, last size, reset count). | `redstone-rt` | W4 | 1 |
| 162 | `dx12RtMaskStats` | implemented | `public static native String dx12RtMaskStats(long texHandle, String tag, String label)` | `(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;` | One-shot five-band readback of the sun mask (min/mean/max plus shadowed/penumbra/lit fractions) and a PGM dump. | `redstone-rt` | W4 | 4 |
| 163 | `dx12RtMaterialAt` | implemented | `public static native int dx12RtMaterialAt(int x, int y, int z)` | `(III)I` | Material id at a world block position (0 = air/unknown). | `redstone-rt` | W4 | 2 |
| 164 | `dx12RtMaterialSections` | implemented | `public static native int dx12RtMaterialSections()` | `()I` | Number of section material grids stored natively. | `redstone-rt` | W4 | 2 |
| 165 | `dx12RtRadianceStats` | implemented | `public static native String dx12RtRadianceStats(long texHandle, String tag, String label)` | `(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;` | One-shot five-band readback of an RGBA16F radiance target (per-band luminance/RGB and lit fraction). | `redstone-rt` | W4 | 1 |
| 166 | `dx12RtReflectionStats` | implemented | `public static native String dx12RtReflectionStats(long texHandle, String tag, String label)` | `(JLjava/lang/String;Ljava/lang/String;)Ljava/lang/String;` | One-shot five-band readback of the reflection target. | `redstone-rt` | W4 | 1 |
| 167 | `dx12RtRemoveSection` | implemented | `public static native boolean dx12RtRemoveSection(long key)` | `(J)Z` | Removes a section's BLAS from the RT scene. | `redstone-rt` | W4 | 1 |
| 168 | `dx12RtSectionMaterials` | implemented | `public static native void dx12RtSectionMaterials(long node, int[] ids)` | `(J[I)V` | Uploads one section's 16x16x16 block-material id grid. | `redstone-rt` | W4 | 1 |
| 169 | `dx12RtSetBuiltinMode` | implemented | `public static native void dx12RtSetBuiltinMode(boolean enabled)` | `(Z)V` | Enables the built-in RT shadow mode (log-only) used by the rt_shadows driver. | `redstone-rt` | W4 | 2 |
| 170 | `dx12RtSetSunCone` | implemented | `public static native void dx12RtSetSunCone(float angleDeg, int samples)` | `(FI)V` | Pushes the sun cone angle (degrees) and the per-pixel ray count (1..8, clamped). | `redstone-rt` | W4 | 5 |
| 171 | `dx12RtStats` | implemented | `public static native String dx12RtStats()` | `()Ljava/lang/String;` | Returns sections/built/triangles/TLAS-ready statistics. | `redstone-rt` | W4 | 8 |
| 172 | `dx12RtUpdateSection` | implemented | `public static native boolean dx12RtUpdateSection(long key, int layer, int cx, int cy, int cz, ByteBuffer vertexBuffer, int vertexStride, int vertexCount, ByteBuffer indexBuffer, int indexCount, boolean index32)` | `(JIIIILjava/nio/ByteBuffer;IILjava/nio/ByteBuffer;IZ)Z` | Uploads one section mesh (direct ByteBuffers, vertex stride/count, 16/32-bit indices) for BLAS build. | `redstone-rt` | W4 | 2 |
| 173 | `dx12RtxLightingConfigure` | implemented | `public static native void dx12RtxLightingConfigure(int mode)` | `(I)V` | Selects the lighting pipeline: 0 = legacy sun mask, 1 = RTGI radiance mode. | `redstone-rt` | W4 | 2 |
| 174 | `dx12RtxLightsConfigure` | implemented | `public static native void dx12RtxLightsConfigure(boolean enabled, int maxLights)` | `(ZI)V` | Pushes the Remix-style block-light switch and cap (clears stored lights when disabled). | `redstone-rt` | W4 | 2 |
| 175 | `dx12RtxLightsCount` | implemented | `public static native int dx12RtxLightsCount()` | `()I` | Number of stored block lights (0 when the feature is disabled). | `redstone-rt` | W4 | 3 |
| 176 | `dx12RtxLightsSet` | implemented | `public static native void dx12RtxLightsSet(int count, float[] lights)` | `(I[F)V` | Uploads packed block lights (8 floats per light: world xyz, linear rgb, intensity, range). | `redstone-rt` | W4 | 1 |
| 177 | `dx12RtxMaterialAlbedoAt` | implemented | `public static native float[] dx12RtxMaterialAlbedoAt(int x, int y, int z)` | `(III)[F` | Returns {r,g,b,found} linear albedo for the block at a world position. | `redstone-rt` | W4 | 1 |
| 178 | `dx12RtxMaterialsCount` | implemented | `public static native int dx12RtxMaterialsCount()` | `()I` | Number of block material rows stored. | `redstone-rt` | W4 | 1 |
| 179 | `dx12RtxMaterialsSet` | implemented | `public static native void dx12RtxMaterialsSet(int count, int[] blockIds, float[] rgb, int[] flags)` | `(I[I[F[I)V` | Uploads the compact LabPBR block material table (block ids, linear rgb, sidecar flags). | `redstone-rt` | W4 | 1 |
| 180 | `dx12RunDxrSmokeTest` | implemented | `public static native String dx12RunDxrSmokeTest()` | `()Ljava/lang/String;` | DXR smoke test: single-triangle BLAS/TLAS, RTPSO, DispatchRays 64x64 and GPU readback. | `redstone-rt` | W4 | 1 |
| 181 | `dx12SetAmdFgConfig` | implemented | `public static native void dx12SetAmdFgConfig(boolean enabled)` | `(Z)V` | Enables the AMD FG swapchain wrapper; must be pushed before the surface is created. | `redstone-ffx` | W5 | 1 |
| 182 | `dx12SetAmdFgInterpGatePx` | implemented | `public static native void dx12SetAmdFgInterpGatePx(int px)` | `(I)V` | Sets the camera-motion gate in pixels above which no interpolated frame is generated. | `redstone-ffx` | W5 | 3 |
| 183 | `dx12SetDlssConfig` | stub (intentional) | `public static native boolean dx12SetDlssConfig(boolean sr, int quality, int preset, boolean fg, int frames)` | `(ZIIZI)Z` | Pushes the NGX DLSS super-resolution/frame-generation config. | `redstone-native` | W6 | 0 |
| 184 | `dx12SetFrameGenParams` | implemented | `public static native void dx12SetFrameGenParams(int mode, float weight)` | `(IF)V` | Legacy CPU-free frame-interpolation knobs (mode, weight); superseded by AMD FG. | `redstone-ffx` | W5 | 1 |
| 185 | `dx12SetHdrConfig` | implemented | `public static native void dx12SetHdrConfig(int mode, int paperWhiteNits)` | `(II)V` | Pushes HDR10 mode and paper-white nits; must precede surface creation because it fixes the swapchain format/colour space. | `redstone-gpu` | W2 | 1 |
| 186 | `dx12SetHudOverlay` | implemented | `public static native void dx12SetHudOverlay(long texture, int width, int height)` | `(JII)V` | Pushes the GUI colour texture blitted over the back buffer after upscaling (0 = off). | `redstone-passes` | W3 | 2 |
| 187 | `dx12SetIndexBuffer` | implemented | `public static native boolean dx12SetIndexBuffer(long ctx, long buffer, int indexType)` | `(JJI)Z` | Binds an index buffer (indexType 0 = R16_UINT, 1 = R32_UINT). | `redstone-gpu` | W2 | 4 |
| 188 | `dx12SetNgxConfig` | stub (intentional) | `public static native void dx12SetNgxConfig(String appId, String projectId, String appDataPath)` | `(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V` | Pushes NGX application/project IDs and data path (log only, no render effect). | `redstone-native` | W6 | 0 |
| 189 | `dx12SetPipeline` | implemented | `public static native boolean dx12SetPipeline(long ctx, long pipeline, boolean hasDepth)` | `(JJZ)Z` | Binds a graphics pipeline, selecting the with-depth or without-depth PSO variant. | `redstone-gpu` | W2 | 15 |
| 190 | `dx12SetScissor` | implemented | `public static native boolean dx12SetScissor(long ctx, int x, int y, int width, int height)` | `(JIIII)Z` | Sets the scissor rect of the open pass. | `redstone-gpu` | W2 | 3 |
| 191 | `dx12SetUpscaleParams` | implemented | `public static native void dx12SetUpscaleParams(int mode, float sharpness)` | `(IF)V` | Pushes the blit upscale mode (0 = bilinear, 1 = CAS) and sharpness. | `redstone-passes` | W3 | 1 |
| 192 | `dx12SetVertexBuffer` | implemented | `public static native boolean dx12SetVertexBuffer(long ctx, int slot, long buffer, long offset, int stride)` | `(JIJJI)Z` | Binds a vertex buffer view to a slot with an explicit per-vertex stride. | `redstone-gpu` | W2 | 3 |
| 193 | `dx12SetXessConfig` | stub (intentional) | `public static native boolean dx12SetXessConfig(boolean enabled, int quality)` | `(ZI)Z` | Pushes the XeSS super-resolution config. | `redstone-native` | W6 | 0 |
| 194 | `dx12Submit` | implemented | `public static native long dx12Submit(long ctx)` | `(J)J` | Executes the recorded list, signals the queue fence and returns the new fence value. | `redstone-gpu` | W2 | 2 |
| 195 | `dx12SurfacePresentModes` | implemented | `public static native int[] dx12SurfacePresentModes()` | `()[I` | Returns the 26.4 DXGI present-mode ordinals for the newest surface: {IMMEDIATE,MAILBOX,FIFO} with ALLOW_TEARING, else {MAILBOX,FIFO}. | `redstone-gpu` | W2 | 1 |
| 196 | `dx12UnmapBuffer` | implemented | `public static native void dx12UnmapBuffer(long bufferHandle)` | `(J)V` | Unmaps a buffer previously mapped by dx12MapBuffer. | `redstone-gpu` | W2 | 1 |
| 197 | `dx12WaitForFence` | implemented | `public static native boolean dx12WaitForFence(long ctx, long value, long timeoutNs)` | `(JJJ)Z` | Waits until the queue fence reaches a value; false on timeout. | `redstone-gpu` | W2 | 1 |
| 198 | `dx12WriteTimestamp` | implemented | `public static native void dx12WriteTimestamp(long ctx, long pool, int index)` | `(JJI)V` | Records EndQuery(TIMESTAMP) at a pool index. | `redstone-gpu` | W2 | 2 |
| 199 | `dx12WriteToTexture` | implemented | `public static native void dx12WriteToTexture(long ctx, long stagingBuf, long stagingOffset, int width, int height, long dstTex, int mip, int layer, int dstX, int dstY)` | `(JJJIIJIIII)V` | Uploads tightly-packed texels from a staging buffer into a texture sub-region. | `redstone-gpu` | W2 | 1 |
| 200 | `dx12XessIsActive` | stub (intentional) | `public static native boolean dx12XessIsActive()` | `()Z` | True when XeSS is active. | `redstone-native` | W6 | 0 |
| 201 | `dx12XessIsAvailable` | stub (intentional) | `public static native boolean dx12XessIsAvailable()` | `()Z` | True when XeSS is available. | `redstone-native` | W6 | 0 |
| 202 | `dx12RtPathTraceSetEntityBoxes` | implemented | `public static native void dx12RtPathTraceSetEntityBoxes(float[] boxes, int count)` | `([FI)V` | ABI v2: scoped dynamic entity/particle AABB proxy upload for the opt-in path tracer only (rt_path_trace=1); up to 32 proxy boxes consumed by analytic primary-ray intersection, not TLAS meshes. | `redstone-native` | W4 | 1 |
| 203 | `dx12RtPathTraceSetAtlasSrv` | implemented | `public static native void dx12RtPathTraceSetAtlasSrv(long atlasViewHandle)` | `(J)V` | ABI v2 (P-020c): block-atlas Dx12GpuTextureView handle for the opt-in path tracer; 0 = unavailable. The native bridge resolves the view's persistent SRV (copy source) into the path-trace set at t11 for per-texel atlas albedo, keeping the block-average fallback when absent. | `redstone-native` | W4 | 1 |
| 204 | `dx12RtPathTraceSetLabPbrAtlases` | implemented | `public static native void dx12RtPathTraceSetLabPbrAtlases(int width, int height, byte[] specular, byte[] normal)` | `(II[B[B)V` | ABI v2 (P-020c): per-texel LabPBR `_s`/`_n` sidecar atlases for the opt-in path tracer; two RGBA8 atlases (2048x2048, tightly packed, empty = absent). Uploaded once per generation to pipeline-owned RGBA8_UNORM textures at t12/t13 (root constants b2 x bit0/bit1 gate reads); both empty clears the binding and keeps the exact block-average material fallback. | `redstone-native` | W4 | 2 |
| 205 | `dx12RtPathTraceGuideCopy` | implemented | `public static native boolean dx12RtPathTraceGuideCopy(long ctx, long guideTexHandle)` | `(JJ)Z` | ABI v2 (R-002/F-011-A): copies the path-trace pipeline's dedicated RGBA8_UNORM first-bounce guide (u6, written by the raygen, never touched by RR) into the caller's own same-size RGBA8_UNORM preview target on the same open command list. Returns true only when the guide exists and the copy was recorded; false keeps the Java preview's legacy in-band alpha decoding for that frame. | `redstone-native` | W4 | 1 |
| 206 | `dx12RtPathTraceEmissionCopy` | implemented | `public static native boolean dx12RtPathTraceEmissionCopy(long ctx, long emissionTexHandle)` | `(JJ)Z` | ABI v2 (PT-08/P-020d): copies the path-trace pipeline's dedicated RGBA16F linear-HDR primary-emission channel (u10, written by the raygen, never touched by RR) into the caller's own same-size RGBA16F preview target on the same open command list. Returns true only when the channel exists and the copy was recorded; false disables the Java preview's additive emission contribution for that frame while keeping non-emissive pixels unchanged. | `redstone-native` | W4 | 1 |
| 207 | `dx12RtPathTraceSpecularGuideCopy` | implemented | `public static native boolean dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle)` | `(JJ)Z` | ABI v2 (coloured-metal F0 slice): copies the path-trace pipeline's path-primary RR specular-albedo guide (u9, RGBA16F, rgb = sqrt(saturate(F0.rgb)) full RGB, alpha 1, written by the raygen; RR only reads it) into the caller's own same-size RGBA16F preview target on the same open command list. Returns true only when the guide exists and the copy was recorded; false keeps the Java preview's scalar 7-bit F0 from u6 / the legacy alphas replicated across RGB for that frame. | `redstone-native` | W4 | 1 |
| 208 | `dx12FfxSetProviderTuning` | implemented | `public static native void dx12FfxSetProviderTuning(int effect, int key, float value)` | `(IIF)V` | ABI v2: stores or clears one FidelityFX provider tuning override (effect 0 = FSR4 upscaler, 1 = Ray Regeneration; key ordinal in SDK order; Float.NaN clears). Clamped and applied with ffxConfigure when that provider's context is next created; no override and unchanged repeats make no provider call. | `redstone-native` | W5 | 1 |
| 209 | `dx12GpuTimingPoll` | implemented | `public static native String dx12GpuTimingPoll()` | `()Ljava/lang/String;` | ABI v2 (X-033 / INF-01): non-blocking drain of completed opt-in GPU pass timing captures (DX12_GPU_TIMING=1 at session creation). Returns 'gpuTiming v1 enabled=0' when timing is off, otherwise a header line plus one 'f seq=... full_us=... <pass>_us=...' line per newly completed app-queue capture; never waits, submits or idles. | `redstone-native` | W6 | 1 |
| 210 | `dx12GpuTimingScope` | implemented | `public static native void dx12GpuTimingScope(long ctx, int scope, boolean begin)` | `(JIZ)V` | ABI v2 (X-033 follow-up): opt-in GPU timestamp scope marker for a Java-emitted render pass. scope 1 = world_raster (the 26.4 main world render pass); begin=true/false records the opening/closing timestamp on the encoder's already-open command list through the redstone-gpu timestamp ring. Void and infallible: timing off, unknown scope id, missing/closed encoder are no-ops; never submits, waits or throws. | `redstone-native` | W6 | 2 |
