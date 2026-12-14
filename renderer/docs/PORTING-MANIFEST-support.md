# Porting manifest — support systems

Scope: diagnostics, descriptor allocation, JNI boundary, shader pipeline, Java adapter seams, blit/HUD/present
support. Branch `redstone-render`; C++ oracle frozen at `cpp-reference-2026-12-13` (`native/`), Rust target
`renderer/crates/*`. Sibling manifests own other slices; this file is authoritative for descriptor support detail (overlaps `PORTING-MANIFEST-core.md` §3). C++ cites `native/src/…`, Java `java-mod/…/dx12/…`.

## 0. Inventory and wave assignment

| Frozen source | Size | Rust home | Wave |
|---|---|---|---|
| `native/src/dx12_diag_log.{h,cpp}` | 36+119 LOC | `redstone-diag::sink` | W1 |
| validation + DRED in `dx12_device.cpp` | L389-627, 648-837 | `redstone-diag::{validation,dred}` | W1 |
| `native/src/dx12_descriptor_allocator.{h,cpp}` | 143+145 LOC | **do not port** — zero call sites (lead ruling in `PORTING-MANIFEST.md`); use the per-context heaps + `pushDescriptors` descriptor-slot machinery instead | — |
| heaps + `pushDescriptors` in `dx12_device.{h,cpp}` | h82-140, 253-382; cpp 247-360, 3085-3160, 5250-5500 | `redstone-gpu::{heaps,push}` | W2 |
| `native/src/jni_bridge*.cpp` (12 TUs) | 4,213 LOC / 199 exports | records `redstone-abi`, exports `redstone-native` | W0 |
| `native/shaders/{embed-hlsl,embed-nrc}.ps1`, `*.hlsl`, `native/src/*_hlsl.h`, `*_bytes.h`, `third_party/dxc/dxcapi.h` | 4 HLSL, 7 generated headers | `redstone-shaders` | W0/W1 |
| `native/src/dx12_blit_shaders.h` + `D3DCompile` sites | 215 LOC + `dx12_device.cpp:3923-3939` | `redstone-shaders` (compile), `redstone-passes` (use) | W3 |
| `native/src/dx12_surface.cpp` support slice (shader literals/log contracts only; structure/pass order is core's) | L979-1760 | `redstone-passes` (strings only; see `PORTING-MANIFEST.md` ruling R1) | W3 |
| Java adapter (§5) | ~40 classes | **stays Java** | W0+ |

ABI ground truth: **197** natives vs **199** exports; 2 orphans — `dx12DrawIndexedIndirectCount`
(`jni_bridge_p6.cpp:175`), `dx12RtGbufferWaterMask` (`jni_bridge_gbuffer.cpp:50`); none declared-but-unexported.
Authoritative inventory `renderer/docs/ABI.md` (generated; 208 named = 199 JNI + 9 non-JNI test entries;
56/199 uncalled — 42 implemented, 14 intentional stubs; 182 implemented / 17 intentional stubs overall).
Gate with `gen_abi.py --check` (names + JNI descriptors + status + doc freshness) + `--check-regen`
(implemented-body preservation); `--verify-javap` cross-checks a real javap `-s` dump. Do not gate by hand.

## 1. Diagnostics (`redstone-diag`, W1)

**File sink.** Workspace order: `$DX12_WORKSPACE` → directory of `dx12_mc.dll` (`GetModuleHandleExW … FROM_ADDRESS`)
→ process CWD (`dx12_diag_log.cpp:34-58`); all artifacts via `diagArtifactPath` (`:93-95`). Main log opens
append with `=== dx12_mc.dll diag log opened (append) workspace=%s ===`; each line `[t=%9.1fms]`, 2048-byte
vsnprintf, mutex, `fflush` (`:18-22, 74-85, 102-117`). No rotation/size cap today — repo already carries a 368 MB
`dll-diag.log` (PRODUCT §8.7); Rust keeps the format but adds an env-gated cap. Validation sink is separate on
purpose (msgs/s would drown the main log): append + `=== dx12 validation log opened (append) pid=… gpu_validation=N ===`
(`dx12_device.cpp:389-409, 494-526`). `dbgLog*` go to stderr (+ optional `$DX12_NATIVE_LOG_FILE` mirror) and
**never** reach `latest.log` (`dx12_device.cpp:963-1025`); anything an operator must see uses `diagLogLine`.

**Levels.** 0=ERR 1=WARN 2=INFO 3=DEBUG, default **1**, clamp 0..3 (`dx12_device.cpp:963-964, 1027-1029`);
`DX12_LOG_VERBOSE=1` sets 3 once at device create (`jni_bridge.cpp:43-47`); `DBG_LOG_DEBUG` compiles out unless
`DX12_DEBUG_VERBOSE` (`dx12_device.h:67-72`). Per-frame lines must be DEBUG, not WARN.

**Counters.** Validation totals per severity + unique + overflow (`dx12_device.cpp:424-433`); `gFsrBlitPathSuccesses`
(`dx12_surface.cpp:1013`), `gFsrPresentAttempts/Successes` (`:1035-1036`), `gHudCompositeOk/Fail` (`:1027-1028`).
Emission convention: first 3 then every 600 (`dx12_surface.cpp:1455-1462, 1697-1705`) or first + `#N % 300`
(`:1210-1220`); failures "first always, then only on message change" (`:1197-1207, 1666-1670`). Never rename
prefixes (`[dx12-fsr]`, `[dx12-hud]`, `[rt-shadow]`, `[dx12-val]`, `[dx12-dred]`) — the harness greps them.

**Rate limiting (reproduce, don't approximate).** Unique message: one `[val] first …`; counts at powers of two and
≤1/10 s (`dx12_device.cpp:547-577`). Totals ≤1/5 s and only after 64 (`:587-592`); full inventory every 30 s
(`:593-595`); caps 512 unique / 16 recent (`:410-411`); inventory at session end (`:612-627`). INFO/MESSAGE dropped
unless `DX12_DEBUG_LAYER_INFO=1` (`:397-398, 512-513, 533`).

**Validation.** Off by default; layer ≈3 µs/draw (`dx12_device.cpp:1131-1135`). `DX12_DEBUG_LAYER=1` enables,
`DX12_DEBUG_GPU_VALIDATION=1` only stacks and is ignored without the layer (`:1136-1188`, `ID3D12Debug3` then
`ID3D12Debug1`). `ID3D12InfoQueue1` sync callback, poll fallback (`:838-846, 1314-1321`); session begins after device
(`:1239`), ends at destroy (`:1437`). CORRUPTION can RaiseException — the callback must exist before any draw.

**Device-removed / DRED.** Settings armed **before** `D3D12CreateDevice`; `DX12_DRED=1` or any validation run;
breadcrumbs+page-fault `FORCED_ON` (`dx12_device.cpp:648-687, 1197-1199`). One greppable line:
`[dx12-device] DEVICE LOST at <site>: hr=… | GetDeviceRemovedReason=… | dred[i] cmdlist=… queue=… ops=… done=… nextOp=OP(n) | dred-pagefault=0x… pf-existing/pf-freed`
with last 24 InfoQueue messages, ≤12 command lists, 6+6 allocation nodes (`:750-829`; example `:1972-1981`).
Only channel that survives a TDR; must also be appended to any string error returned across JNI.

## 2. Descriptor allocation and heaps (`redstone-gpu`, W2)

**Heaps (sizes are contract).** SRV/CBV/UAV shader-visible 262,144 (raised from 4096/65536 after resource-pack load
and atlas upload exhausted it) (`dx12_device.cpp:253-265`); CPU-only `srvCpuHeap` mirror for `CopyDescriptorsSimple`
(`dx12_device.h:85-89`); persistent RTV 2,048 (`dx12_device.cpp:266`); per-context lazy RTV **16,384** / DSV **4,096**
(`dx12_device.h:357-375`, 512 KiB/ctx); sampler 2,048 = D3D12 hard max (4096 caused half-init + null-deref AV,
`dx12_device.cpp:271-274`); `drawHeap` = (131,072 sync ring + 24,576 worker) × 4 sections
(`dx12_async_descriptor.h:57-62`; `dx12_device.cpp:276-288`).

**Segmented allocator.** `sections = inFlightFrames × workers`; `sectionFor(f,w) = (f % inFlightFrames)*workers + w`;
per-section atomic bump + mutex free-list; `resetSection` only at a fence-proven frame boundary
(`dx12_descriptor_allocator.cpp:54-143`). Per-frame push slots bump from `drawHeapSlotBase + nextDrawSlot`; capacity
check returns a hard error with a slot profile (`dx12_device.cpp:5277-5286`). SRV/sampler bump+free-list retries after
a pending-delete flush; error text carries `next/free/pending/openLists` (`:247-359`).

**Descriptor identity — the two costliest bugs.**
1. Transient RTV/DSV identity is `(resource pointer, mip)` (`RtvDsvKey`, `dx12_device.h:252-265`), cached per context
   (`:351-356`), heap owned per `CommandContext` (`:357-377`), slots+cache reset at `beginCommandList`
   (`dx12_device.cpp:2685-2689, 3085-3149`). One shared heap + global counter let a transient context overwrite
   descriptors an open game list had cached → ERROR 538 (blur passes drawing into a COMMON resource).
2. Pipeline identity is `CreateInfo` identity, not `getLocation()`: two variants share a name
   (`terrain_translucent_improved_fog` ± `CHECK_WATER_MASK`) (`Dx12PipelineSources.java:36-99`;
   `PipelineBuilderCaptureMixin.java:26-49`). Cache key = `(RenderPipeline identity, binding-indexed uniform table)`
   (`Dx12Device.java:305-329, 470-491`); the uniform table is a union per compiled object
   (`Dx12CompiledRenderPipeline.java:41-130`).
Resource slot identity: `Dx12Object::descSlot` (`-1`=none), returned to the free list on destroy
(`dx12_device.h:157-159`). Rust: `DescriptorRange{ty,base_reg,count}`, `Slot{section,index}`, `Handle<'ctx>`,
non-`Clone` write token; no CPU handle may outlive a list.

**`pushDescriptors`.** Order == `PipelineDesc::bindings` == shader declaration order; types
`0=CBV,1=SRV+static sampler,2=texel SRV,3=SRV linear/CLAMP,4=SRV point/mip-linear,5=UAV,6=structured SRV,7=SRV linear/WRAP`
(`dx12_device.h:638-643`; `jni_bridge_p6.cpp:112-119`). CBV → root descriptor, no heap slot; SRV/UAV → contiguous
draw-heap slots (`dx12_device.cpp:5250-5351`). ERROR-690 pair: DXBC reflection appends a 1-descriptor range for each
SRV/UAV register Java's table omits (`:3942-3956`), and `pushDescriptors` must write matching NULL descriptors at the
table tail in lockstep (`:5266-5276`) — "range without descriptors" is worse than the warning. Failure is hard:
`IllegalStateException` with the native reason (`jni_bridge_p6.cpp:120-136`), never a silent skip. Count comes from
Java (`count`), not `GetArrayLength` (`:80-109`).

## 3. JNI boundary (`redstone-abi` / `redstone-native`, W0)

**Naming/inventory.** `Java_com_xgdt_dx12_dx12_Dx12Native_<method>`; class/package must stay
`com.xgdt.dx12.dx12.Dx12Native` (`jni_bridge.cpp:1-2`). No `_1` escaping exists (no native method name has `_`);
keep it that way or export names change. 197 natives / 199 exports / 2 orphans (§0) — CI diff both ways.
The audit prefix is not hardcoded: `stub_audit.py` reads `abi_manifest.json` `declaration_classes` (plus
`--class`), so a second declaration class is counted, and a `Java_*` export under no registered prefix fails
as `UNREGISTERED` instead of disappearing. A v2 addition must be listed in the manifest `additions` slot
(`{name, reason}`), anchored in `data/java-signatures.txt`, and implemented, never a stub
(`gen_abi.py --check` prints `additions=N mode=v2`; `static.abi_contract` re-checks the live report).

**Handles.** `jlong` = `reinterpret_cast` of a raw pointer (`jni_bridge.cpp:13-20`; `jni_bridge_p6.cpp:18-28`;
`jni_bridge_p33.cpp:82-85`); no registry/generation/kind check — a stale handle is arbitrary memory.
`dx12GetDeviceHandle/dx12GetQueueHandle` return raw COM pointers for FFX/FG (`jni_bridge.cpp:135-143`). Rust:
`Handle<T>` newtype + slot registry + generation, validated per export, `0`=null; numeric contract unchanged.

**ByteBuffer.** Outbound only `dx12MapBuffer` → `NewDirectByteBuffer(ptr,len)` (`jni_bridge.cpp:116-123`); native-owned,
valid until unmap/destroy — Java must not retain it. Inbound must be direct: `GetDirectBufferCapacity` +
`GetDirectBufferAddress`, bounded parse, malformed → `0`/false, no throw (`jni_bridge_p4.cpp:15-172`;
`jni_bridge_p68.cpp:39-42`). 26.4 packed terrain passes `faceRecordBytes` (32 B SOLID/CUTOUT) and explicit
`packedBytes`, never `remaining()/vertexStride` (`Dx12RtScene.java:215-289`).

**Arrays/Strings.** Explicit `count` + parallel arrays (`jni_bridge_p6.cpp:78-139`); RAII
`JIntArrayRO/JLongArrayRO` with `JNI_ABORT` (`jni_bridge_p33.cpp:91-105`); `GetArrayLength` only for whole-payload
arrays, followed by `ExceptionCheck` (`:885`). Returned strings `NewStringUTF` (ASCII; bench parses them), args
`GetStringUTFChars`/`Release` (`jni_bridge_p5.cpp:148-151`; `jni_bridge_p68.cpp:134-140`).

**Exceptions.** `IllegalStateException` for unrecoverable call errors only (`jni_bridge.cpp:26-29`;
`jni_bridge_p6.cpp:93-95`; `jni_bridge_p69.cpp:82`); most failures log stderr + return 0/false (invisible in-game —
known evidence gap). Never throw with an open command list unless the caller is guaranteed to close it.

**Threading.** Recording is render-thread-only; C++ async renderer is a 4-phase event state machine
(`dx12_device.h:406-418`; `jni_bridge_p3.cpp:352-414`); fence callbacks attach/detach and clear pending exceptions
(`jni_bridge_p33.cpp:107-153`, `NewGlobalRef` `:823`). Rust: `Send` boundary types, `catch_unwind` per export, no
unattached `Env` off-thread.

## 4. Shader pipeline (`redstone-shaders` W0/W1, `redstone-passes` W3)

Five paths; do not collapse them.

| # | Path | Compiler | Target |
|---|---|---|---|
| A | Vanilla `RenderPipeline` | Java shaderc→SPIR-V→spvc rebind→HLSL (`Dx12ShaderCompiler.java:21-26, 239-264, 271-455`), native `D3DCompile` (`dx12_device.cpp:3923-3939, 4097-4100`) | `vs_5_1`/`ps_5_1`, entry `main`, runtime |
| B | Shader-pack HLSL | native `D3DCompile` on authored text; `b0` uniform header injected Java-side (`Dx12ShaderPackRenderer.java:41-63, 107-126, 1238-1291`) | `vs_5_1`/`ps_5_1`/`cs_5_1`, runtime |
| C | Blit/HUD/HDR10 | C++ literals (`dx12_blit_shaders.h:15-215`) → `D3DCompile` at lazy init, 3 SDR + 3 HDR (`dx12_device.cpp:6286-6312`) | `vs_5_1`/`ps_5_1`, once |
| D | RT lighting/shadows/reflections/NRC | HLSL embedded with SHA-256 (`embed-hlsl.ps1:13-45`; `embed-nrc.ps1:11-51`) → runtime **DXC** (`dx12_rt_scene.cpp:517-565, 2454-2500, 3230-3252`; `nrc_gi.cpp:201-280`) | `lib_6_3`, `-O3`, `-HV 2018` |
| E | Fallback DXIL | checked-in bytes (`rt_shadow_bytes.h`, `dxr_shader_bytes.h`, `dxr_demo_bytes.h`) | `lib_6_3` blob when DXC absent (`dx12_rt_scene.cpp:706-720`) |

DXC is never linked: `LoadLibraryExW`+`DxcCreateInstance`; search = DLL dir → system → highest Windows Kits
`bin\<ver>\x64\dxcompiler.dll` → `$DX12_DXC_DIR`/`<workspace>\tools\dxc\bin\x64` (`dx12_rt_scene.cpp:334-505`).
Entry points: `RayGen`/`ClosestHit`/`Miss`/`HitGroup` (`:722-746`), `RadianceRayGen` (`:2650-2670`),
`ReflectionRayGen` (`:3361-3381`); NRC 7 compute entries with fixed `numthreads` (`nrc_gi.hlsl:568,599,638,742,842,949,1111`).
Embedding/hash rule: header stores `source sha256 = <64 hex>` + `constexpr <Sym>Sha256`; the pass logs the first 16
hex once (`rt-shadow shader: authored HLSL compiled by DXC … sha256=…` `dx12_rt_scene.cpp:701-705`; lighting
`:2639-2645, 2745`; reflection `:3352, 3454`; NRC `nrc_gi.cpp:1280`). That log line proves which HLSL ran.
Debug/validation flags today: `D3DCompile(…,0,0)` no debug/no skip-validation (`dx12_device.cpp:3926-3927`), DXC no
`-Zi` (`dx12_rt_scene.cpp:559-560`) — keep identical for parity until differential capture passes.
**No build step runs the embed scripts** (`native/CMakeLists.txt:58-97`) — checked-in headers can silently diverge
from the `.hlsl`; Rust `build.rs` + `rerun-if-changed` + compile-time hash assert replaces this. `nrc_gi_hlsl.h` is
chunked into 60-line literals (MSVC >16 KB literal limit, `embed-nrc.ps1:35-47`); Rust uses `include_str!`.

## 5. Java adapter responsibilities (stays Java)

| Class(es) | Owns | Boundary |
|---|---|---|
| `Dx12Backend` | DLL extract/load, `createDevice`/`createSurface`, config push (`Dx12Backend.java:49-109, 171-404`) | JNI only |
| `Dx12Device` | resources, pipeline cache/compile, shared encoder, `DeviceInfo` (`Dx12Device.java:64, 151-247, 284, 380-403, 439-492`) | JNI only |
| `Dx12CommandEncoderBackend`, `Dx12RenderPassBackend` | draw recording; **viewport = full attachment, scissor = render area** (`Dx12CommandEncoderBackend.java:277-347`; `Dx12RenderPassBackend.java:187-203`) | draw exports |
| `Dx12GpuSurface` | deferred acquire, blit, present-path FSR hook (`Dx12GpuSurface.java:88-137, 154, 217, 267-308, 358`) | `dx12BlitSurface`, `dx12PresentSurface`, `dx12Fsr4Present` |
| `Dx12HudTarget` + `GuiRendererHudTargetMixin` | native-res GUI target, `dx12SetHudOverlay` (`Dx12HudTarget.java:100-171`) | HUD overlay export |
| `PipelineBuilderCaptureMixin`+`Dx12PipelineSources`+`Dx12CompiledRenderPipeline` | CreateInfo identity, uniform table, bindings (`Dx12PipelineSources.java:18-99`; `Dx12CompiledRenderPipeline.java:1-226`) | pipeline desc blob |
| `Dx12ShaderCompiler`+`Dx12IntermediaryShaderModule` | GLSL→SPIR-V→HLSL, Y-flip/lightmap injections | HLSL text |
| `shaderpack/*`+`Dx12ShaderPackRenderer` | zip/dir load, `pipeline.json` chain, uniform ring (`ShaderPack.java:21-78`; Renderer `:38-126`) | HLSL text + draws |
| `Dx12LodRenderer`+`lod/*` | CPU heightfield/voxel meshing, optional GPU meshing (`Dx12LodRenderer.java:70-90, 2084-2092, 2752-2954`) | compute/graphics exports |
| `Dx12Config`, settings screens, `lang/*` | 60+ keys, `config/redstonerender.properties` (one-time migration from `gl4dx12.properties`; `Dx12Config.java:16-19`) | JNI setters |
| `bench/Dx12BenchEntrypoint` | harness/1 matrix/parallel JSONL (`:41-100`) | 6 readback exports (§6) |

Rule: no new renderer logic in Java. If a Rust change needs a Java edit, it is an ABI change and needs the ABI gate.

## 6. Contracts and acceptance tests

- **Sink**: header line + `[t=…ms]` on every evidence line (`dx12_diag_log.cpp:78, 115`).
- **Validation**: session header, periodic `[val-totals] … corruption=/error=/warning=`, 30 s `[val-inventory]`;
  no ERROR 538/690 on a validation run.
- **HUD**: `[dx12-hud] overlay set tex=… size=WxH` on change (`dx12_surface.cpp:1278`) and
  `[dx12-hud] composite ok #N: hud=WxH backbuf=WxH world=fsr4|dlss|xess|direct blend=premult-alpha`
  (`:1699-1705`); no-regression form `[dx12-hud] composite ok hud=1280x720 backbuf=1280x720`.
- **Upscale**: `[dx12-fsr] blit-path dispatch ok #N: src=WxH out=WxH inputs=…` (`dx12_surface.cpp:1457-1462`);
  present fallback `… present-path dispatch ok …` or `skipped: <reason>` (`:1210-1220`).
- **RT shadow**: first dispatch `rt-shadow first dispatch: …` then
  `rt-shadow ok #N: WxH tlasSlot=N built=… tris=… shader=authored|embedded spp=N sunAngle=…deg`
  every 600 (`dx12_rt_scene.cpp:2086-2095`); mask line `penumbra=…% gradMean=… edge(>0.25)=…% | missProbe=…% |
  HARD EDGES ONLY|penumbra present` (`:2306-2320`).
- **Build hash**: `sha256=` 16-hex prefix on the authored-shader ready line (§4).
- **Item icon 48×48** = 16 × `guiScale`, 100 % fill; fix is viewport/scissor separation
  (`Dx12CommandEncoderBackend.java:277-347`), keep a golden-PNG pixel check at `guiScale=3`.
- **Bench ABI**: `dx12RtStats` text exactly `sections=%d built=%d tris=%d tlas=%s`
  (`jni_bridge_p68.cpp:94-101`); JSONL `harness/1` + 1e-3 cross-launch determinism
  (`Dx12BenchEntrypoint.java:62-72`). Readbacks: `dx12RtMaskStats`, `dx12RtDenoiseRadianceStats`, `dx12RtStats`,
  `dx12RtSetSunCone`, `dx12DumpSurfaceToPpm`, `dx12GetActiveSurfaceHandle`.
- **No-regression block** (AGENTS §5): every prefix/number format above is produced by this layer.
- **Device removal**: 10-min soak, 0 DEVICE_REMOVED/HUNG; if fired, the DRED line is the artifact.

## 7. Dependency-ordered port sequence

1. `redstone-diag` sink+counters+rate limiter; fix DLL-dir resolution (`diag/src/lib.rs:18-22` uses `current_exe()`) (W1).
2. `redstone-abi` inventory+records+two-way symbol diff; decide orphans (W0).
3. `redstone-native` exports with `catch_unwind`; client loads DLL, reaches title screen (W0 scaffold;
   implementation waves replace the stubs in place — see `ABI.md` status).
4. `redstone-shaders` DXC loader + embed/hash + `D3DCompile` wrapper; `dx12host` compiles every authored HLSL and
   all blit/HUD variants offscreen, asserting hashes/entry points (W0/W1).
5. `redstone-gpu` device/queues/heaps/`pushDescriptors`; `dx12host` records one frame with ERROR 538/690 == 0 (W2).
6. `redstone-passes` blit/HUD/HDR + present path; Java untouched; rerun no-regression + icon PNG (W3).
7. Freeze C++ deployable for A/B until the Rust build passes the matrix; cutover only at W7.

Hard order: 1→2→3; 4 and 5 before 6; 2 before any rename.

## 8. Stays Java vs moves native

**Stays Java:** renderpearl backend classes; CreateInfo capture/uniform-table policy; GLSL→SPIR-V→HLSL for v1
(PRODUCT §6 keeps the chain until a DXC replacement is proven); shader-pack parsing/pass chain; LOD CPU meshing/cache;
config keys, settings UI, lang, bench driver/JSONL; mod init/mixins.
**Moves native:** sink/levels/counters/validation/DRED; JNI boundary + exports; HLSL embed/hash and DXC/D3DCompile
invocation; device/heaps/descriptors/`pushDescriptors`; blit/HUD/HDR pipeline + present path.

## 9. Dead code to drop (and superseded items)

- `.bak` files: `dx12_surface.cpp.bak-precallback-fix`, `jni_bridge_p68.cpp.bak-20261209-water-shadow`, Java `*.bak-*`.
- Scratch shader artifacts: `fixed.asm`, `mine.asm`, `new.asm`, `sun_cone_test.asm` (`new`==`sun_cone_test`) + 4 `.dxil`.
- NGX/DLSS and XeSS: `ngx_*`/`xess_render.*`, CMake `FATAL_ERROR` on NGX (`native/CMakeLists.txt:35-45`), xess
  include (`:50`), config keys `ngx_*`/`dlss_*`/`xess_*`, `pushNgxConfig`/`pushDlssConfig`/`pushXessConfig`, UI rows.
- Orphan exports: `dx12DrawIndexedIndirectCount` is **implemented** in Rust (`bridge::draw_indexed_indirect_count`;
  no Java declaration/caller, ABI parity only). `dx12RtGbufferWaterMask` stays an **intentional stub** (superseded
  by `dx12RtGbufferFrame`'s `waterMask` argument). Neither is on the adapter path.
- P33 parallel-bundle subsystem: `Dx12AsyncContext.java` (8 workers, enabled by default), `jni_bridge_p33`
  bundle/executor exports, `dx12_async_{bundle,executor,descriptor,fence}.cpp`. **Ported 2026-12-14, then
  deleted the same day** as an idle product path: the only Java caller (`Dx12AsyncContext`) recorded no
  bundle and started an 8-thread pool + 512 bundle allocator/list pairs. The 42 exports stay as
  typed-failure stubs (`docs/P33-BUNDLE-DELETE-2026-12-14.md`). The five live async-render exports
  (`async_render.rs`) are a different subsystem and remain.
- Past-bug probes: `DX12_DIAG_GREEN/WHITE/GRAY`, `dx12_diag_*.flag`, `uv2viz`, `lightmapviz`, `dumpshader`
  (`Dx12ShaderCompiler.java:29-105`); `gbuffer`/`KEY_LEGACY_GBUFFER` (`Dx12Config.java:67-71`).
- `Dx12BenchEntrypoint.DEFAULT_OUT` hardcoded author path (`:73-74`).

## 10. Top risks

1. **Evidence channel regression** — a Rust `eprintln!` where the sink is required makes a working feature "no evidence".
2. **Descriptor identity** — raw CPU handles cached across contexts/lists is the exact shape of ERROR 538/690;
   encode `(context, slot)` and forbid cross-list caching in types.
3. **Shader-source divergence** — two compilers (D3DCompile SM5.1 raster, DXC 6.3 RT) + Java-generated HLSL means a
   green build can still ship different text; golden-HLSL corpus + hash asserts + compile-diff in `dx12host`.
4. **Stale embedded headers** — no build step regenerates them; a `build.rs` that regenerates without comparing the
   committed hash hides a changed `.hlsl`.
5. **26.4 packed-vertex contract across JNI** — 32 B/face base+corner decode; reintroducing `remaining()/stride`
   silently produces garbage TLAS geometry (terrain fully shadowed).
6. **Threading** — async render thread, worker bundles, fence callbacks cross JNI; a Rust panic or `Send` violation
   aborts the JVM; `catch_unwind` is not optional.
7. **Verification is the bottleneck** (one GPU/client lease) — differential captures (validation counts, mask stats,
   HUD/icon PNGs, bench JSONL) are the gates; unit tests cannot substitute.
8. **Log volume** — no rotation today and a 368 MB artifact exists; Rust sink should cap/rotate or factory runs fill disks.
