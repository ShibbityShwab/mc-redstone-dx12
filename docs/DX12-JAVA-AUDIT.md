# DX12 Java-side audit — Minecraft 26.3 / DirectXmod bridge

**Scope:** `dx12port-loom/src/main/java/com/xgdt/dx12/**` (72 files, ~24 kLOC).
**Mode:** report only. No files were edited.
**Date:** 2026-12-09.

---

## 0. How the claims in this report were verified

| Claim type | Method |
|---|---|
| Mixin targets / descriptors / shadow field types | `javap -p` on `.gradle/caches/fabric-loom/26.3/minecraft-CLIENT-only.jar` (the same jar the build compiles against) |
| Which backend methods the frontend actually calls | `javap -c` on `FrontendRenderPass`, `RenderPassBackend` |
| That `flattenUniforms` allocates | `javap -c` on `com.mojang.renderpearl.api.pipeline.BindGroupLayout` — it is literally `new ArrayList<>()` + `addAll` |
| Which callbacks vanilla really uses | `javap -c` on `net.minecraft.client.Screenshot` — it calls `copyTextureToBuffer(..., Runnable, ...)` |
| What is actually being printed at runtime | `%APPDATA%\PrismLauncher\instances\DX12-26.3\.minecraft\logs\latest.log` (live session, 11:31–11:33) |

Two facts from the build silence a whole class of false positives:

1. **`build.gradle` / `comments: "Minecraft 26.3 is non-obfuscated: no mappings dependency is declared."`** So `remap = false` on MC targets is *correct* here, not a bug. It is still applied inconsistently (one mixin omits it — cosmetic only).
2. `deploy-dx12.ps1:48`: **`$dropPattern = '__none__'`**. The comment two lines above says it "strips diagnostic mixins (profiling + debug logging)", but the pattern matches nothing, so **all 32 ship** and line 55 dutifully prints `dropped diagnostics: 0`. That is the single highest-leverage mixin fix and it is a one-line change.

---

## 1. Top 5 — do these first

| # | Finding | Why it wins |
|---|---|---|
| 1 | **`pushDescriptors()` allocates 6 arrays on every draw** (§2.1) | ~42 k arrays/frame in-world; hundreds of MB/s of young-gen garbage, in the one method called per draw. |
| 2 | **`setUniform(int,Object)` rebuilds the whole uniform list per uniform bind** (§2.2) | Bytecode-verified `new ArrayList` per call, ~3–8 calls per draw. This is why the GC log exists. |
| 3 | **Every `copyTextureToBuffer` callback is silently dropped** (§2.3) | `List<Runnable> run = this.pendingCallbacks;` then `clear()` — `run` *is* the same list. F2 screenshots never finish. Two-line fix. |
| 4 | **`OptionsListHeaderMixin` shadows `StringWidget` but the field is `FocusableTextWidget`** (§2.5) | Hard `InvalidMixinException` the first time any options screen with a header is built. Crash, not degradation. |
| 5 | **`CloudRendererShaderPackMixin` injects into a `render()` that does not exist** (§2.6) | `CloudRenderer.render` has two overloads, neither is `()V`; handler takes bare `CallbackInfo` → no target. First cloud frame = `InvalidInjectionException`. |

Findings 4 and 5 are both latent crashes that the current session has not hit yet (title screen: no clouds, no options screen). They will hit.

---

## 2. Findings

### 2.1 CRITICAL — `pushDescriptors()` allocates six arrays per draw

`dx12port-loom/src/main/java/com/xgdt/dx12/dx12/Dx12RenderPassBackend.java:363`

```java
int[] types = new int[count];
long[] buffers = new long[count];
long[] offsets = new long[count];
long[] lengths = new long[count];
int[] texelFormats = new int[count];
long[] views = new long[count];
```

Called from `drawIndexed` (`:619`), `drawIndexedIndirect` (`:681`), `draw` (`:1265`), `drawIndirect` (`:1296`). It fires whenever `anyDescriptorDirty`, which is **every draw** on the vanilla path (the game re-binds uniforms per draw, §2.2).

**Impact.** 6 arrays/draw. In-world the code's own comments put the rate at ~7000 draws/frame
(`Dx12RenderPassBackend.java:580`), i.e. **42 000 arrays/frame ≈ 2.5 M arrays/s** = roughly
**200–400 MB/s** of young-gen garbage. Measured title-screen rate is 18 draws/frame
(`latest.log`: `draws=82656` at `frames≈4700`), so the cost is invisible at the menu and
brutal in a world — which matches "runs fine until you load terrain".

**Fix.** Hoist to reusable fields, grown only when the pipeline's binding count increases:

```java
// fields
private int[] pTypes = new int[8];
private long[] pBuffers = new long[8], pOffsets = new long[8], pLengths = new long[8];
private int[] pTexelFormats = new int[8];
private long[] pViews = new long[8];

private void ensurePushCapacity(int count) {
    if (pTypes.length >= count) return;
    int n = Math.max(count, pTypes.length * 2);
    pTypes = new int[n]; pBuffers = new long[n]; pOffsets = new long[n];
    pLengths = new long[n]; pTexelFormats = new int[n]; pViews = new long[n];
}
```
then in `pushDescriptors()`: `ensurePushCapacity(count);` and pass `pTypes, pBuffers, …`.
(`dx12PushDescriptors` must keep its current contract — it reads the arrays; verify it does not
retain them across the call. If it *copies* per element, this is safe. If it memoises the
array reference, cache the descriptor block inside `Dx12CompiledRenderPipeline` keyed by
`anyDescriptorDirty` instead.)

**Same bug, second copy:** `Dx12ShaderPackRenderer.java:1305-1310` — identical six-array block,
inside a method documented as "hot". Per pack pass (~8/pass-chain/frame) it is smaller, but it is
the same fix and the two copies should become one helper (`Dx12DescriptorPush.push(...)`),
which also kills the duplicated logic the brief asked about.

---

### 2.2 CRITICAL — `setUniform(int, Object)` throws away a freshly built uniform list on every bind

`Dx12RenderPassBackend.java:279-291`

```java
List<BindGroupLayout.UniformDescription> uniforms =
    BindGroupLayout.flattenUniforms(compiled.info().getBindGroupLayouts());
...
String name = uniforms.get(index).name();
```

**Verified:** `javap -c BindGroupLayout.flattenUniforms` is
`new ArrayList()` → `for (layout : layouts) list.addAll(layout.uniforms())` → `areturn`.
A new `ArrayList` per call, every call.

**Verified call path:** `FrontendRenderPass.setUniform(String, …)` stores into a `HashMap` and
immediately dispatches `backend.setUniform(index, value)` (bytecode at offset 55-60 of the private
`setUniform`). So the backend's `setUniform(int, Object)` runs **once per uniform the game binds
per draw** — 3–8 for terrain, 5–10 for entities/particles/GUI.

**Impact.** ~7000 draws × ~5 uniforms = **~35 000 `ArrayList`s/frame**, and each iteration also
boxes through `uniforms.get(index).name()` (a record accessor, cheap) and compares a `String`.
This is the same order of magnitude as §2.1 and completely invisible in a profile that only looks
at native/GPU time.

**Fix.** Cache the flattened names on the compiled pipeline, exactly as `buildBindings()` already
does (`Dx12CompiledRenderPipeline.java:33-34` is the pattern to copy):

```java
// Dx12CompiledRenderPipeline
private volatile List<BindGroupLayout.UniformDescription> cachedUniforms;

public List<BindGroupLayout.UniformDescription> uniforms() {
    List<BindGroupLayout.UniformDescription> u = this.cachedUniforms;
    if (u == null) {
        u = List.copyOf(BindGroupLayout.flattenUniforms(this.info.getBindGroupLayouts()));
        this.cachedUniforms = u;
    }
    return u;
}
```

```java
// Dx12RenderPassBackend.setUniform(int, Object)
List<BindGroupLayout.UniformDescription> uniforms = compiled.uniforms();
```

Bonus: `setUniform(String, GpuBufferSlice)` at `:306` performs a **256-bit GPU buffer map and a
NaN scan** when `LOG_VERBOSE` is on — that is a debug path on a production hot path. It is gated,
but `LOG_VERBOSE` is exactly the flag one turns on to investigate stutter, so the instrument
destroys the signal it is meant to measure. Move it behind `DX12_DIAG_UNIFORMS` instead.

---

### 2.3 HIGH — `pendingCallbacks` is cleared before it is iterated: no readback callback ever runs

`Dx12CommandEncoderBackend.java:40`, `:565-567`, `:668-672`, `:605-607`

```java
private final List<Runnable> pendingCallbacks = new ArrayList<>();
...
List<Runnable> run = this.pendingCallbacks;   // same object, not a copy
this.pendingCallbacks.clear();                // empties `run` too
for (Runnable callback : run) { callback.run(); }   // iterates nothing
```

Three copies of this pattern (`:565`, `:605`, `:668`). The official Vulkan encoder reassigns
`this.pendingCallbacks = new ArrayList<>()`; this port made the field `final` and dropped the copy,
which silently inverted the behaviour.

**Why it matters.** `javap -c net.minecraft.client.Screenshot` shows vanilla calls
`CommandEncoder.copyTextureToBuffer(GpuTexture, GpuBuffer, long, Runnable, int)`. That `Runnable`
is how the screenshot writes its PNG and frees the readback buffer. **Right now F2 screenshots
never complete.** Any other `copyTextureToBuffer` consumer (map/debug readbacks) hangs the same way.

**Fix** (one of — both are two lines):

```java
List<Runnable> run = new ArrayList<>(this.pendingCallbacks);
this.pendingCallbacks.clear();
```
or make the field non-final and rotate it:
```java
private List<Runnable> pendingCallbacks = new ArrayList<>();
...
List<Runnable> run = this.pendingCallbacks;
this.pendingCallbacks = new ArrayList<>();
```

---

### 2.4 HIGH — a failed pipeline compile is cached permanently

`Dx12Device.java:285-313`, `:467-493`

`getOrCompilePipeline` / `precompilePipeline` use `computeIfAbsent(...)`, and `compilePipeline`
returns a **valid cache entry with `handle == 0`** on every failure path
(`:470`, `:475`, `:485`, `:492`):

```java
return new Dx12CompiledRenderPipeline(pipeline, 0L, vertexShader, fragmentShader, "", "");
```

`computeIfAbsent` stores it. `Dx12CompiledRenderPipeline.isValid()` is `handle != 0`, so every
future `setPipeline` for that pipeline short-circuits (`Dx12RenderPassBackend.java:173`) and the
pass is skipped for the rest of the session.

**Why it matters.** In 26.3 the `ShaderSource` arrives *later than* `createDevice`
(`Dx12Device.java:296-300`), and `Dx12FrontendDevice.compilePipeline` compiles inline on the
resource-reload pool. Any pipeline compiled before its shader source is registered gets
`"Couldn't find source for … shader"` → `INVALID` → `handle = 0` → **that pipeline never renders
again, even after the sources load.** This is a plausible cause of "some things just never draw"
after a resource reload. It also means one transient `D3DCompile` failure is unrecoverable.

**Fix.** Do not cache failures — return the invalid object but let the next caller retry:

```java
// Dx12Device
public Dx12CompiledRenderPipeline getOrCompilePipeline(RenderPipeline pipeline, boolean flipY) {
    Dx12CompiledRenderPipeline c = ...existing lookup...;
    if (c != null && !c.isValid()) { /* stale failure: recompile */ }
    ...
}
```
Concretely, replace `computeIfAbsent` with an explicit get → compile → put-if-valid:

```java
Dx12CompiledRenderPipeline existing = this.pipelineCache.get(pipeline);
if (existing != null && existing.isValid()) return existing;
Dx12CompiledRenderPipeline fresh = this.compilePipeline(pipeline, this.defaultShaderSource, false);
if (fresh.isValid()) this.pipelineCache.put(pipeline, fresh);
return fresh;                    // invalid one is returned but not remembered
```

---

### 2.5 HIGH — `OptionsListHeaderMixin` `@Shadow` type does not match the target field

`mixin/OptionsListHeaderMixin.java:24-25` — **owned by the UI agent, flagging anyway because it is a crash.**

```java
@Shadow @Final private StringWidget widget;
```

`javap -p net.minecraft.client.gui.components.OptionsList$HeaderEntry`:

```
private final int paddingTop;
private final net.minecraft.client.gui.components.FocusableTextWidget widget;
```

`FocusableTextWidget extends MultiLineTextWidget`; `StringWidget extends AbstractStringWidget`.
They are siblings — **not assignable**. Mixin's `@Shadow` resolution is exact-descriptor, so this
throws `InvalidMixinException: Shadow field widget … has a different type` when
`OptionsList$HeaderEntry` is first transformed. That is *any* vanilla options list with headers
(Video, Audio, Controls, Accessibility, Chat, Online). With `"required": true` in
`redstonerender.mixins.json` the client dies there.

It has not crashed yet only because `GuiSetScreenMixin` swaps the **Video** screen for
`Dx12VideoSettingsScreen`, and the live session is on the title screen.

**Fix.**
```java
import net.minecraft.client.gui.components.FocusableTextWidget;
@Shadow @Final private FocusableTextWidget widget;
```
`FocusableTextWidget` is an `AbstractWidget`, so `setPosition/extractRenderState` still resolve.

---

### 2.6 HIGH — `CloudRendererShaderPackMixin` targets a `render()` overload that does not exist

`mixin/CloudRendererShaderPackMixin.java:26-27`

```java
@Inject(method = "render", at = @At("HEAD"), cancellable = true, remap = false)
private void dx12_suppressVanillaClouds(CallbackInfo ci) { … }
```

`javap -p net.minecraft.client.renderer.CloudRenderer`:

```
public void render(net.minecraft.client.CloudStatus, com.mojang.renderpearl.api.commands.RenderPass);
private void render(com.mojang.renderpearl.api.commands.RenderPass, com.mojang.renderpearl.api.pipeline.RenderPipeline);
```

There is no `render()V`, and the handler takes only `CallbackInfo`, so Mixin has no candidate.
With `defaultRequire: 1` that is `InvalidInjectionException` at the first frame that renders
clouds. Two edits, both needed:

**Fix.**
```java
@Inject(
    method = "render(Lnet/minecraft/client/CloudStatus;Lcom/mojang/renderpearl/api/commands/RenderPass;)V",
    at = @At("HEAD"), cancellable = true, remap = false)
private void dx12_suppressVanillaClouds(net.minecraft.client.CloudStatus status,
                                        com.mojang.renderpearl.api.commands.RenderPass pass,
                                        CallbackInfo ci) {
```
and demote the per-120-calls `LOGGER.info` (`:30-33`) to `LOGGER.debug` — it prints once every
~2 s in-world for every player, pack or no pack.

---

### 2.7 HIGH — pipeline/shader caches are unsynchronised `HashMap`s that the resource-reload pool writes

`Dx12FrontendDevice.java:43-52` + `Dx12Device.java:117-125`, `:523-530`

```java
/**
 * Compile inline rather than dispatching to `executor`: vanilla awaits this future from
 * threads of that same pool during the resource reload …
 */
```
with

```java
private final Map<RenderPipeline, Dx12CompiledRenderPipeline> pipelineCache = new IdentityHashMap<>();
private final Map<FlipYKey, …> pipelineCacheFlipY = new HashMap<>();
private final Map<ShaderCompilationKey, …> shaderCache = new HashMap<>();
private Dx12ShaderCompiler glslCompiler;          // lazy, unsynchronised
```

The comment states the caller is a pool thread. `HashMap`/`IdentityHashMap` under concurrent
`computeIfAbsent` can corrupt the table (infinite loop on `HashMap` resize, or lost entries),
and `getOrCreateCompiler()` can construct two `Dx12ShaderCompiler` instances (each holding
shaderc/spvc contexts) with one leaked.

**Fix.** `ConcurrentHashMap` for the two `HashMap`s (keep `IdentityHashMap` semantics with
`Collections.synchronizedMap(new IdentityHashMap<>())`, or better, key by identity via a wrapper
and use `ConcurrentHashMap`), and synchronise the lazy compiler:

```java
private synchronized Dx12ShaderCompiler getOrCreateCompiler() { … }
```
If compilation is genuinely single-threaded today, the honest alternative is to *assert* it
(`if (Thread.currentThread() != RenderSystem.renderThread) throw …`) and delete the misleading
comment — but do not leave an unsynchronised cache behind a comment that says it runs on a pool.

---

### 2.8 HIGH — FSR4 records into the shared command context from the wrong thread

`Dx12GpuSurface.java:251-268` → `:287-329`

`present()` runs on Minecraft's main/render thread. It calls `fsr4PresentUpscale()`, which fetches
**`Dx12Device.sharedEncoder()`** and hands its `nativeHandle()` to `dx12Fsr4Present`, i.e. it
records commands into the same command list the async render thread is concurrently
`Close`+`Execute`-ing (`Dx12CommandEncoderBackend.java:617-622`: `pendingSubmit = true` and the
main thread returns *without* waiting). Two writers to one D3D12 command list is undefined
behaviour; worst case is a TDR.

Additionally there is **no config gate**: `latest.log` shows
`FSR4 present-path fallback (attempt 1..3)` — the path runs and fails on every single frame of a
normal session, paying a JNI round-trip plus native work for nothing.

**Fix.**
```java
private void fsr4PresentUpscale() {
    if (!Dx12Config.getInstance().isUpscaleActiveForPresent()) return;   // gate first
    if (Dx12Device.sharedEncoder() == null) return;
    …
}
```
and move the recording onto the render thread (inside `dx12AsyncSendCommandsReady`'s native side),
or wrap it in `Dx12CommandEncoderBackend.settlePendingSubmit()` before touching `ctx`. At minimum
verify with the native owner that `dx12Fsr4Present` is thread-safe with respect to `ctx`.

---

### 2.9 HIGH — a timed-out async submit only logs, then the allocator is reset under the GPU

`Dx12CommandEncoderBackend.java:142-156`

```java
boolean completed = Dx12Native.dx12AsyncRenderWaitComplete(this.ctx, 10_000L);
if (!completed) {
    System.err.println("[dx12] [P33] asyncRenderWaitComplete timeout! ctx=0x" …);
}
```

The caller (`ensureListOpen`, `:121-132`) then calls `dx12BeginCommandList`, which the code
documents as resetting the command allocator (waiting on `fenceValue-2`). If the render thread
never completed, that reset races the GPU → corruption/hang with a single stderr line as the only
trace. This is precisely "a failed native call that is ignored when it matters".

**Fix.** Fail loud and stop recording:
```java
if (!completed) {
    LOGGER.error("[dx12] async render thread stalled >10s (ctx=0x{}); dropping this frame",
        Long.toHexString(this.ctx));
    this.encoderStalled = true;   // new field
}
```
and in `ensureListOpen()`: `if (this.encoderStalled) return;` — skip the frame rather than reset a
live allocator.

---

### 2.10 MEDIUM — the whole parallel-bundle subsystem is dead code, but still starts 8 threads

`Dx12RenderPassBackend.java:688-1254` (~430 lines) + `Dx12AsyncContext.java` (226 lines)

`drawMultipleIndexed` has **zero call sites** in the entire source tree (grep). It is not on
`RenderPassBackend` — `javap com.mojang.renderpearl.backend.api.RenderPassBackend` shows the 26.3
interface has no such method, so it cannot even be reached through the interface. The code's own
javadoc at `:1195-1199` says 26.3 moved the batch replay into `FrontendRenderPass`. So:

* `tryParallelDrawMultipleIndexed`, the BUNDLE_MODE parsing, the `gProf*` counters that feed it,
  `Dx12AsyncContext` (descriptor partitions, bundle pool, worker pool), and
  `Dx12AsyncContext.countFallback()/fallbackCount()` (never read) are all unreachable.
* Yet `Dx12Device` constructor still runs `dx12InitAsyncRenderer(1)` (`:146`) and
  `Dx12AsyncContext.init()` (`:149`) → **8 daemon threads + a native descriptor heap + a bundle
  pool, allocated on every launch, for a render path nothing calls.**

**Fix.** Delete `Dx12RenderPassBackend.java:688-1254`, `Dx12AsyncContext.java`, the
`dx12Async*` JNI surface, and the two init calls. That is ~700 lines of the most complex code in
the mod gone, plus a fixed startup cost and 8 threads. If DirectXmod's future shader-pack path
wants bundles, it can reintroduce them behind a real call site.

**Landed 2026-12-14 (`swarm/bundle-cleanup`).** `Dx12AsyncContext.java` is deleted, the
`Dx12Device` init/shutdown calls are gone, the 42 JNI exports are typed-failure stubs, and the
native bundle/executor/descriptor/fence modules + tests are deleted. The batch path in
`Dx12RenderPassBackend` had already been replaced by the serial shim. The export surface stays at
197 declarations / 199 exports (now 140 implemented / 59 intentional stubs). Evidence:
`P33-BUNDLE-DELETE-2026-12-14.md`.

---

### 2.11 MEDIUM — `allocateGpuMapped` can wrap onto a slot the GPU is still reading, and has no size guard

`Dx12TransientMemory.java:147-163`

```java
long remaining = UBO_RING_BLOCK_SIZE - uboRingOffset;
if (size > remaining) { uboRingIdx = (uboRingIdx + 1) % UBO_RING_COUNT; uboRingOffset = 0; … }
Dx12GpuBuffer buf = uboRing[uboRingIdx];
long offset = uboRingOffset;
uboRingOffset += size;
return buf.map(offset, size, false, true);
```

Two defects:

1. **No `size > UBO_RING_BLOCK_SIZE` check.** A 4 KiB ring block and a single allocation larger
   than 4 KiB → `map(0, size>` block)` on a 4096-byte buffer. At best the native `map` returns a
   view over adjacent memory.
2. **The ring advances inside a frame.** The comment claims the ring exists so "different frames'
   uniform data does not overlap", but once a frame allocates >4 KiB it walks to the next slot, and
   after 3 such walks it lands on the slot the *previous* frame's GPU work may still be reading
   (`FRAMES_IN_FLIGHT = 2`). Symptom: occasional one-frame garbage transforms — flickering
   geometry — which is exactly the kind of thing that is blamed on the native renderer.

**Fix.**
```java
if (size > UBO_RING_BLOCK_SIZE) {
    // one-off: allocate a dedicated upload buffer for the frame rather than corrupting the ring
    Dx12GpuBuffer big = new Dx12GpuBuffer(usage | GpuBuffer.USAGE_COPY_DST, size);
    this.register(big);
    return big.map(0, size, false, true);
}
```
and grow `UBO_RING_BLOCK_SIZE` (or wrap with `(idx+1) % 3` only on `frameSlot` change) so a frame
cannot cycle slots.

---

### 2.12 MEDIUM — the staging "pool" is a no-op: one 512 KiB committed buffer is created per frame

`Dx12TransientMemory.java:425-445`

`recycleStagingBlocks()` computes the pool byte count, then ignores it:

```java
ArrayDeque<Dx12GpuBuffer> pool = this.stagingPools.get(this.stagingPoolIdx);
long bytes = this.stagingPoolBytes[this.stagingPoolIdx];
for (Dx12GpuBuffer block : this.retiredPooledStagingBlocks) {
    this.frame.add(block);      // <-- never `pool.add(...)`
}
this.stagingPoolBytes[this.stagingPoolIdx] = bytes;   // <-- unchanged
```

So `stagingPools` is **always empty**, `acquireStagingBlock` (`:263-286`) always takes the
`new Dx12GpuBuffer(…, 512 KiB)` branch, and the 3-slot pool, `MAX_POOL_BYTES_PER_POOL`,
`stagingPoolIdx` rotation and `pooled.close()` in the small-block branch are all unreachable.
Net effect: a **512 KiB `CreateCommittedResource` + destroy every frame** (twice on frames with
two `submit()`), which is the exact cost P54 was written to remove. The inline comment at `:432`
admits the pooling was unsafe and switched to frame-lifetime release, but left the corpse in place.

**Fix.** Either delete the pool machinery (simpler, honest) or do what the comment says and keep
blocks for `FRAMES_IN_FLIGHT`:
```java
this.retiredPooledStagingBlocks.clear();          // keep
for (Dx12GpuBuffer block : retired) this.frames ... // no
```
Minimal honest version: remove `stagingPools`, `stagingPoolBytes`, `STAGING_POOL_COUNT`,
`stagingPoolIdx`, `MAX_POOL_BYTES_PER_POOL`, `acquireStagingBlock`'s pool lookup, and the
`stagingBlockPooled` bookkeeping; allocate one `STAGING_BLOCK_SIZE` buffer per frame and hand it to
`this.frame`. ~60 lines lighter, same behaviour, no misleading comments.

---

### 2.13 MEDIUM — `Dx12RtScene` allocates a direct `ByteBuffer` of indices per section upload

`Dx12RtScene.java:113-119`, `:153-168`

```java
int quads = vertexCount / 4;
indexCount = quads * 6;
indices = buildQuadIndices(quads, index32);   // ByteBuffer.allocateDirect(...)
```

For every SOLID/CUTOUT section upload, on a chunk-worker thread, a fresh **direct** ByteBuffer is
allocated (up to ~196 KiB for a 65 k-vertex section) and filled with a fully deterministic
pattern (`base+0,1,2, 2,3,0`). `enableScene()` (`Dx12RtShadowDriver.java:836-855`) then calls
`invalidateCompiledGeometry` to force **every** section to remesh — so turning RT shadows on
produces one allocation per section × layer in a burst, plus the full remesh hitch.

**Fix.** The pattern is index-independent, so either (a) generate it once per `indexCount` in a
shared cache and tell native to use the *shared* pattern (`firstIndex` addressing), or (b) move
the quad-index synthesis into native (`dx12RtUpdateSection(..., indexBuffer=null, quads)`), which
removes the JNI copy of the index buffer entirely. If neither is acceptable short-term, pool the
buffers per worker thread with a `ThreadLocal<ByteBuffer>` sized to the largest section seen.

---

### 2.14 MEDIUM — the shadow composite multiplies the *whole* pixel, ambient included

`Dx12RtShadowDriver.java:75-87` (and the identical denoised variant `:152-164`)

```hlsl
float occlusion = (1.0 - visible) * saturate(PassParams.x);
return float4(scene.rgb * (1.0 - occlusion), scene.a);
```

`PassParams.x = rt_shadow_strength / 100`, **default 55** (`Dx12Config.java:141`). So a fully
shadowed pixel loses 55 % of *everything*: direct sun, sky ambient, block light, emissive — and
because it runs on the already tone-mapped `RGBA8_UNORM` main target, there is no radiance to
re-weight. Physically a shadow removes only the direct solar term; a surface in shadow keeps
most of its sky/block light.

**Why this is the "worse than Remix" issue in one line:** Remix shades with a real G-buffer and
re-adds ambient, so shadows have coloured bounce light and keep detail. Here shadows are a grey
multiply, so they simultaneously look too dark in sunlit rooms and invisible next to a torch, and
the strength slider is a fake "how much of this pixel was sun" constant. No amount of RT sample
count or denoiser quality fixes that — it is the compositing model.

**Fix** (Java-side, cheap, big visual win): attenuate only the sun term and leave a floor:

```hlsl
float occ  = (1.0 - visible) * saturate(PassParams.x);
// 0.45 = fraction of the pixel assumed to be direct sun; 0.35 = ambient retained in shadow
float shaded = 1.0 - occ * (1.0 - 0.35);
return float4(scene.rgb * shaded, scene.a);
```
Better still, expose the ambient retention as a config value (`rt_shadow_ambient`, default 35) and
feed it through `PassParams.y`/`Misc.y` instead of hard-coding. Expected effect: shadows stop
crushing, and the "strength" slider becomes a shadow-contrast control rather than a global dimmer.

---

### 2.15 MEDIUM — a full-resolution colour copy every frame, purely to satisfy the RTV/SRV rule

`Dx12RtShadowDriver.java:458-459`

```java
Dx12Native.dx12CopyTextureToTexture(ctx, color.handle(), this.colorCopy.handle(),
    0, 0, 0, 0, 0, 0, colorWidth, colorHeight);
```

At 2560×1440 RGBA8 that is ~14.7 MB read + 14.7 MB write **per frame**, ~1.8 GB/s of VRAM
bandwidth at 60 fps, to work around "a resource cannot be RTV and SRV simultaneously". D3D12
solves that with a transition + `ENHANCED_BARRIER`/split-barrier; the copy is the sledgehammer.

**Fix.** Transition the main target to `NON_PIXEL_SHADER_RESOURCE`, sample it in the composite,
transition back — or composite into `colorCopy` and blit back once. Either removes a full-frame
copy.

*(Checked for a subtler bug and it is clean: the argument list is `mip=0, layer=0, srcX=srcY=
dstX=dstY=0, w, h`, i.e. a full-texture copy with every offset zero, which matches
`Dx12CommandEncoderBackend.java:474`'s `ctx, src, dst, mip, layer, srcX, srcY, dstX, dstY, w, h`
order. No offset swap.)*

---

### 2.16 MEDIUM — `dx12SetPipeline` return value discarded in the composite path

`Dx12RtShadowDriver.java:520` and `Dx12ShaderPackRenderer` pass sites

```java
Dx12Native.dx12SetPipeline(ctx, pipeline, false);
Dx12ShaderPackRenderer.pushDescriptors(ctx, …);
Dx12Native.dx12Draw(ctx, 3, 1, 0, 0);
```

If `dx12SetPipeline` fails, the next `dx12Draw` executes with **whatever PSO was left bound by the
previous pass** — a full-screen triangle drawn with e.g. the terrain PSO, writing into the main
target. `Dx12RenderPassBackend.applyPipeline` correctly checks this (`:192-217`); the two direct
call sites do not.

**Fix.**
```java
if (!Dx12Native.dx12SetPipeline(ctx, pipeline, false)) {
    noteFailure("composite PSO bind failed");
    return;                       // do not draw with a stale PSO
}
```

---

### 2.17 MEDIUM — P38 lightmap diagnostic holds a raw handle forever (use-after-free bait), always on

`Dx12Device.java:70-94`, `:180-190` and `Dx12CommandEncoderBackend.java:649-666`

`debugLightmapHandle` is captured once, never cleared, and later passed to
`dx12DumpTextureToFile`. Lightmap textures **are** recreated (world unload/reload, dimension
change, resource reload). After the first recreate, the dump reads a destroyed resource. It is
gated behind `LOG_VERBOSE` in the encoder path but `Dx12Device.dumpDebugLightmap()` is called
unconditionally from the sync submit path (`:564`).

**Fix.** Delete the whole P38 lightmap path (it has served its purpose — the dumps exist as
`lightmap_*.png`), or at minimum null the handle in `Dx12GpuTexture.close()` when
`handle == debugLightmapHandle`:
```java
// Dx12GpuTexture.close()
if (this.handle == Dx12Device.peekDebugLightmapHandle()) Dx12Device.clearDebugLightmapHandle();
```

---

### 2.18 MEDIUM — exit watchdog calls `Thread.getAllStackTraces()` every 5 s, forever

`Dx12Mod.java:56-103`

`Thread.getAllStackTraces()` is a **safepoint + full stack walk of every JVM thread** (including
MC's ~40 worker threads). Doing it every 5 seconds for the whole session is a recurring stall that
shows up as periodic frame-time spikes and cannot be attributed by any Java-level profiler
(it happens in the watchdog thread). Two of these exist (`Dx12Device.close()` adds a second at
`:386-403`).

**Fix.** Only pay for stacks when something is already wrong:
```java
// cheap liveness check first
boolean renderAlive = false;
for (Thread t : Thread.getAllStackTraces().keySet()) …  // <-- this is the expensive bit
```
→ replace with a cached `Thread` reference captured once (`private static Thread renderThread;`
set from the first `GameRenderer.render`), then `renderThread.isAlive()` each tick and only
enumerate stacks after it dies.

---

### 2.19 LOW — per-draw `System.currentTimeMillis()` in `dx12DiagDue`

`Dx12RenderPassBackend.java:585-592`, called from `drawIndexed:600`, `drawIndexedIndirect:651`,
`draw`: no, `drawIndirect:1290`.

The 5 s throttle is the right fix for the 588 k-line disaster, but it still calls
`currentTimeMillis()` on **every draw** — 420 k calls/s at 7000 draws/frame. Cheaper and exact:
count draws and only compare time every N draws:
```java
private static int sDiagTicks;
private static boolean dx12DiagDue() {
    if ((++sDiagTicks & 0xFF) != 0) return false;
    long now = System.currentTimeMillis();
    if (now - sDiagLastMs < 5000L) return false;
    sDiagLastMs = now;
    return true;
}
```

### 2.20 LOW — leftover per-N-frame diagnostics still printing in normal play

Confirmed live in `latest.log` (session 11:31–11:33, no debug env vars set):

| File:line | Line emitted |
|---|---|
| `Dx12GpuSurface.java:116-119` | `[dx12-diag] surface.blitFromTexture called (present path via blit)` — plus the mangled `}        // original body continues below` on line 119 |
| `Dx12GpuSurface.java:120-123` | `[dx12-diag] blitFromTexture #600 tex=0x…` every 600 presents |
| `Dx12Device.java:602-604` | `[dx12-java] [DIAG] minecraft:blur/0 inputElems=0 sems=[]` **every pipeline compile, ungated** |
| `Dx12Device.java:569-570` | `[dx12-java] [DIAG] … slot[i] elem: …` per vertex element per compile, ungated |
| `Dx12Device.java:657` | `[dx12-java] [P31] cull=false for …` per compile, ungated |
| `Dx12HudTarget.java:108-115` | `[dx12-hud] gui-target=… main-target=…` every 600 frames |

None of these is expensive individually; together they are ~10 lines/5 s of synchronous
`System.err` writes and they make `latest.log` useless for spotting real problems. Gate the
compile-time ones behind `LOG_VERBOSE` (they already print once per pipeline, so gating loses
nothing you cannot re-enable) and delete the two `[dx12-diag] blitFromTexture` lines.

### 2.21 LOW — mojibake comments (764 in `Dx12Native.java`, 160 in `Dx12Config.java`)

`Dx12Native.java:22-33`, `:39`, `:52-56`, `:84-87`, `:114-200` — every Chinese comment is
double-encoded UTF-8 (`é«˜é¢‘è°ƒè¯•` instead of `高频调试`). Same in `Dx12Config.java` from
line ~490 onward. Two files are effectively undocumented for anyone reading them, and
`Dx12Native.java` is the file that defines the whole JNI contract.

**Fix.** They are recoverable deterministically:
```powershell
$enc = [System.Text.Encoding]::GetEncoding(28591)   # latin1
$bytes = $enc.GetBytes((Get-Content file.java -Raw))
[System.IO.File]::WriteAllText("file.java", [System.Text.Encoding]::UTF8.GetString($bytes),
    (New-Object System.Text.UTF8Encoding($false)))
```
Do this on a copy and diff — some lines will still be stale prose (`P54 fix` notes etc.) and should
be rewritten rather than recovered.

### 2.22 LOW — assorted correctness nits worth fixing in the same pass

| File:line | Problem | Fix |
|---|---|---|
| `Dx12RenderPassBackend.java:171-178` | `RenderPipeline pipeline = compiled.info();` executes **before** `if (compiled == null …)`, so the guard can never fire — a null `compiled` NPEs one line earlier. | Move the null check above the `info()` call. |
| `Dx12RenderPassBackend.java:50,62,540-573` | `DEBUG_DISABLE_DEPTH_TEST` is a `false` constant that nothing reads; `pushedDebugGroups` is incremented and never used (debug groups are never forwarded to native); 24 `public static long gProf*` counters are a global back-channel. | Delete the constant and the counter; or make them `long[] pProf` + `LongAdder` if profiling is kept (§4). |
| `Dx12RenderPassBackend.java:189` | `System.getenv("DX12_DIAG_NODEPTH")` on **every `setPipeline`** (a pass-level hot path; `System.getenv` is a validated map lookup + `String` hashing, and it is not JIT-foldable). | Hoist to `private static final boolean DIAG_NODEPTH = "1".equals(System.getenv(...));` at class init — same for `DX12_DIAG_ARGS` at `:657`. |
| `Dx12CompiledRenderPipeline.java:122-127` | `close()` calls `dx12DestroyPipeline(handle)` but never zeroes `handle`; `isClosed()` stays false, so a second `close()` is a double-free. | `this.handle = 0;` — field must become non-final. |
| `Dx12GpuTextureView.java:19-29` | `addViews()` runs before `dx12CreateTextureView`; if it returns 0 the constructor throws with the texture's view count already incremented → the texture can never be released. | Call `addViews()` only after a non-zero handle, or `removeViews()` in the failure branch. |
| `Dx12GpuTexture.java:44-52` | A view created after `close()` (possible via a late `createTextureView`) resurrects `views > 0` on a destroyed resource; the last `removeViews()` then double-destroys. | Reject `addViews()` when `closed`, and destroy immediately. |
| `Dx12Device.java:203-221` | `createBuffer(ByteBuffer)` builds a **throwaway** `Dx12CommandEncoderBackend` and `submit()`s it. That submit calls the *global* `dx12AsyncRenderBeginFrame(ctx)`; if a frame is in flight it either gets rejected (silent sync fallback → `dx12Submit` → possible out-of-band Present of a half-recorded frame) or it steals the frame from the shared encoder. | Use the shared encoder, exactly like `VulkanDevice`: `this.createCommandEncoder().writeToBuffer(...)` and **do not** submit. |
| `Dx12Device.java:88-92` | `dumpDebugLightmap()` is called from the SYNC submit path only, so it ticks at a different rate than the async one — two counters named `dx12DebugLightmapTick`, one per class. | Duplicate of §2.17; delete one. |
| `Dx12RtShadowDriver.java:543-553` | A second 5 s status logger that duplicates `logPeriodic()` (`:415-429`) and shares its `lastFrameLogNanos` field, so which of the two fires depends on whether `execute()` succeeded. | Delete the one inside `execute()`; let `logPeriodic()` in the `finally` own it. |
| `Dx12RtShadowDriver.java:952-962` | `Misc.x` is documented in `UNIFORM_HEADER` as *view distance* but is overwritten with `nrc_display_gamma`. Fine today (the driver stands down when a pack is active) but it is a semantic time-bomb. | Add a dedicated `float4 NrcParams` slot instead of borrowing `Misc`. |
| `Dx12ShaderPackRenderer.java:1472-1494` | `nrcCompositePipeline[4]` is keyed on `denoised ? 2 : 0`; indices 1 and 3 are dead, and the javadoc says the key includes `debug` when it does not. | Array of 2, index `denoised ? 1 : 0`. |
| `Dx12AsyncContext.java:196-198` | `fallbackCount()` has no callers. | Delete with §2.10. |
| `Dx12TransientMemory.java:128` | `allocateCpu` ignores `alignment`/`minimumAllocation` and does a fresh `ByteBuffer.allocateDirect` per call (mmap + Cleaner). | Pool a per-frame arena, or at least honour `alignment`. |

---

## 3. Measured / estimated impact

| Finding | Per frame (in-world, ~7000 draws) | Per second @ 60 fps | Evidence |
|---|---|---|---|
| §2.1 six arrays per draw | 42 000 arrays, ~1.5–2 MB | ~120 MB/s garbage | code, call sites counted |
| §2.2 `flattenUniforms` per uniform | ~35 000 `ArrayList` | ~210 MB/s garbage | bytecode-verified allocator |
| §2.15 full-res colour copy | 14.7 MB read + 14.7 MB write @1440p | ~1.8 GB/s VRAM | call site |
| §2.12 staging block churn | 1 × 512 KiB committed resource create+destroy | 30 MB/s driver alloc | unreachable pool code |
| §2.13 RT index synthesis | 1 direct buffer per section upload; all sections on enable | burst at world load / toggle | `invalidateCompiledGeometry` |
| §2.10 dead async context | 8 threads + native descriptor heap + bundle pool at startup | 0 (but never used) | zero call sites |
| §2.18 watchdog stack dump | `getAllStackTraces()` every 5 s | 12 × per minute, safepoint | call site |
| §2.20 log noise | ~2 lines/5 s | — | `latest.log` |

`latest.log` cross-check (title screen, panorama, 67 % render scale):
`draws=1931` @ `frames≈600` → `draws=82656` @ `frames≈4700` = **~18 draws/frame here**, so all
per-draw costs above are invisible at the menu and scale linearly once terrain is in view. That
matches the report's premise that the "runs fine on the title screen, stutters in world" shape is
allocation, not GPU load.

---

## 4. Mixin table — all 32

Legend: **K** = keep, **F** = fix, **D** = delete. "Gated" = the handler body is behind
`Dx12Native.LOG_VERBOSE` / `Dx12RenderProf.ENABLED`.

| # | Mixin | Target verified with javap | Verdict | Reason |
|---|---|---|---|---|
| 1 | `PreferredGraphicsApiMixin` | `PreferredGraphicsApi.getBackendsToTry()` ✓ | **K** | Load-bearing; the only reason DX12 is ever selected. Minor: allocates 3 backends per call (once per launch) and silently drops any backend the game would add. Add `remap = false` for consistency. |
| 2 | `GameRendererRenderDebugMixin` | `render()V` ✓, `@Shadow minecraft`/`gameRenderState` ✓ | **D** | Pure P15 debug; gated, but it is the 4th mixin on `GameRenderer.render` HEAD and buys nothing plugin can't get from an F3 overlay. |
| 3 | `GameRendererRenderScaleMixin` | `render()V` ✓, `resize(II)V` ✓, `@Shadow mainRenderTarget` ✓ | **K** | `render_scale` / DLSS quality is a shipping feature. Note it re-derives scale twice (inject + redirect) — fold into one helper. |
| 4 | `GuiRendererScissorClampMixin` | `enableScissor(ScreenRectangle,RenderPass)` ✓ (redirect of `RenderPass.enableScissor(IIII)V`) | **K** | Prevents the vanilla scissor assertion under render scale. Real crash fix. |
| 5 | `GuiRendererHudTargetMixin` | `render()V` ✓, `executeDrawRange(Supplier,RenderTarget,GpuBufferSlice,int,int)` ✓, index 2 = `RenderTarget` ✓ | **K** | Backs `hud_native`. |
| 6 | `GameRendererShaderPackMixin` | `extractCamera(DeltaTracker,float)` ✓, `render()V` ✓, `renderLevel()V` ✓, `ProjectionMatrixBuffer.getBuffer(Matrix4f)GpuBufferSlice` ✓, `LevelRenderer.render(...)V` ✓ | **K** | The single most load-bearing frame hook (DLSS capture, LOD, RT shadows, pack chain). |
| 7 | `CloudRendererShaderPackMixin` | `render` = `(CloudStatus,RenderPass)` / `(RenderPass,RenderPipeline)`; **no `()V`** | **F** | Handler takes a bare `CallbackInfo` → no target → `InvalidInjectionException` on the first cloud frame. Also logs INFO every 120 calls ungated. |
| 8 | `MinecraftRunDebugMixin` | `run()V` ✓ | **D** | One `System.err.println` at startup, ungated. |
| 9 | `MinecraftRunTickDebugMixin` | `runTick(boolean)` ✓ | **D** | Gated, but it is 5 reflective `getDeclaredField` lookups per client tick when enabled, plus a `println`; the same information is in an F3 overlay. |
| 10 | `MinecraftSetLevelDebugMixin` | `setLevel(ClientLevel)` ✓ | **D** | One ungated println on world join. |
| 11 | `MinecraftResourceLoadDebugMixin` | `onResourceLoadFinished(GameLoadCookie)` ✓, `onGameLoadFinished(GameLoadCookie)` ✓ | **D** | Two ungated printlns — **visible in `latest.log`** (`[… ] onGameLoadFinished() called`). |
| 12 | `ClientPacketListenerLoginDebugMixin` | `handleLogin(ClientboundLoginPacket)` ✓ | **D** | One ungated println on join. P0 archaeology. |
| 13 | `MinecraftDoWorldLoadDebugMixin` | `doWorldLoad(...)` ✓ | **D** | One ungated println. P0 archaeology. |
| 14 | `LevelRendererPrepareChunksDebugMixin` | `prepareChunkRenders(Matrix4fc,boolean)→ChunkSectionsToRender` ✓ | **D** | Ungated. 5 reflective field lookups + `printf` + `flush` on the render thread, 5× then every 60 frames, forever. Fields verified to still exist, so it will keep printing. |
| 15 | `CameraUpdateDebugMixin` | `update(DeltaTracker)` ✓, `Camera.depthFar` ✓ | **D** | Ungated reflection + `printf` every 60 frames. The P32 far-plane question is answered. |
| 16 | `FogRendererUpdateDebugMixin` | `updateBuffer(FogData)` ✓, `FogData.renderDistanceStart` ✓ | **D** | Same. |
| 17 | `SectionRenderDispatcherGetSliceDebugMixin` | `getRenderSectionSlice(SectionMesh,ChunkSectionLayer)` ✓ | **D** | Runs on a per-section-per-layer call (thousands×/frame); ungated counters; the null-slice bug is long fixed. |
| 18 | `SectionRenderDispatcherRtGeometryMixin` | `reset()V` ✓, `addSectionBuffersToUberBuffer(ChunkSectionLayer,CompiledSectionMesh,ByteBuffer,ByteBuffer)Z` ✓, `@Shadow sectionNode` ✓ | **K** | This is how RT geometry gets into the TLAS. Fix the two `catch (Throwable ignored)` blocks to log once — right now a broken capture is completely silent. |
| 19 | `MinecraftRenderFrameProfMixin` | `renderFrame(boolean)` ✓ (RETURN used deliberately for early returns) | **K*** | Correct by construction, `ENABLED`-gated. *Keep while P50/P51/P52 profiling is active; see §2.10 — once the bundle path is deleted the prof counters shrink a lot. |
| 20 | `GameRendererProfMixin` | `extract(DeltaTracker,boolean)` ✓, `render()V` ✓, `renderLevel()V` ✓ | **K*** | gated |
| 21 | `GuiRendererProfMixin` | `render()V` ✓ | **K*** | gated |
| 22 | `LevelRendererProfMixin` | `submitFeatures(...)` ✓, `prepareChunkRenders(...)` ✓, `compileSections(CameraRenderState)` ✓ | **K*** | gated. Note `compileSections` can run on worker threads if vanilla ever moves it; today it is main-thread. |
| 23 | `SectionRenderDispatcherProfMixin` | `uploadTerrainBuffersToGpu()V` ✓ | **K*** | gated |
| 24 | `ChunkSectionsToRenderProfMixin` | `renderGroup(ChunkSectionLayerGroup,RenderPass,GpuSampler,GpuTextureView,boolean)` ✓ | **K*** | gated — but this is the most fragile descriptor of the set (5 params incl. two `com.mojang` types); it is exactly the kind that broke in 26.2→26.3. |
| 25 | `SectionOcclusionGraphProfMixin` | `update(CameraRenderState,int,ChunkLoadingRenderState)` ✓ | **K*** | gated |
| 26 | `FeatureRenderDispatcherProfMixin` | `prepareFrame(SubmitNodeStorage)→PreparedFrame` ✓ | **K*** | gated |
| 27 | `PreparedFrameProfMixin` | `PreparedFrame.executeSolid(RenderPass)` ✓ | **K*** | gated |
| 28 | `FrameGraphBuilderProfMixin` | `execute(GraphicsResourceAllocator,Inspector)` ✓ (explicit descriptor is the right call — there are two overloads) | **K*** | gated |
| 29 | `KonkreteRenderUtilsMixin` | `@Pseudo`, `require = 0`, SOFT target | **K** | Correct soft-dep pattern; do not touch. |
| 30 | `GuiSetScreenMixin` | `Gui.setScreen(Screen)` ✓ | **K** | UI agent's. Note it depends on `OptionsScreen` building `VideoSettingsScreen` — verify after any UI rework. |
| 31 | `OptionsListRowMixin` | `OptionsList$Entry.extractContent(GuiGraphicsExtractor,int,int,boolean,float)` ✓, `children` ✓, `OptionInstanceWidget.widget()→AbstractWidget` ✓ | **K** | UI agent's. Only needed because the custom screen uses a half-width list; if that changes, delete. |
| 32 | `OptionsListHeaderMixin` | `extractContent(...)` ✓ but `widget` is **`FocusableTextWidget`**, not `StringWidget` | **F** | §2.5 — hard crash. UI agent's file. |

**Net: 32 = 9 keep + 10 keep-while-profiling + 11 delete + 2 fix.** The one-line version of this
table is `deploy-dx12.ps1:48`:

```powershell
$dropPattern = '.*(Debug|Prof)Mixin$'
```

That drops exactly the 11 `*DebugMixin` and 10 `*ProfMixin` entries and keeps the 11 that earn
their place (9 functional + the 2 that need fixing). Everything the prof mixins measure is
reproducible with `DX12_PROF=1` on a debug build.

One caveat on that regex: `SectionRenderDispatcherProfMixin` and `LevelRendererProfMixin` are the
only prof mixins on classes that also carry a *debug* mixin; both classes are fine, but after the
cleanup re-run `deploy-dx12.ps1` and confirm the printed `mixins kept: 11 dropped diagnostics: 21`.

Also: **`redstonerender.mixins.json` sets `"required": true` and `defaultRequire: 1`.** One stale
descriptor = hard crash for everyone. For the 8 diagnostic mixins, `require = 0` on each
`@Inject` would at least degrade instead of dying — but they should be deleted instead.

---

## 5. Why the image still looks worse than RTX Remix — the Java-side contributions

Ranked by visual impact per unit of work.

1. **The composite is a post-tonemap grey multiply, not lighting** (§2.14).
   `scene.rgb * (1 - 0.55·occlusion)` on an `RGBA8_UNORM` target, applied after the whole world
   render. There is no direct/indirect split to attenuate, so shadows kill ambient, emissives and
   block light together. Remix (and any deferred path tracer) keeps ambient, so its shadows read
   as *shadows* while these read as *dirt*. **This is the single biggest gap** and it is a ~15-line
   shader change plus one config value.
2. **Shadow edges are 1 pixel, with no penumbra unless a denoiser happens to be on**
   (`COMPOSITE_PS` docstring admits it; `rt_denoise` defaults to 0). A hard 1-texel edge at
   1286×723 upscaled to 1920×1080 is aliased stair-stepping — the signature "cheap" look.
   The sun cone + AMD Ray Regeneration path exists but is *off by default*, so the default
   configuration is `rt_shadows=1` with hard edges. Default `rt_denoise`/`rt_hand_denoise` to on,
   or dither the visibility sample radius from `rt_sun_angle` in the raygen.
3. **Visibility is a binary 0/1 with one ray** (`visible = saturate(...)`, `rt_samples` default
   clamped 1..8 but only applied at RTPSO build). The composite then treats it as a hard mask.
   With `rt_samples=1` there is no partial occlusion anywhere, so there is no contact-hardening
   falloff, no soft shadow under a tree.
4. **`NORMAL_OFFSET = 0.05` blocks** (`Dx12RtShadowDriver.java:60`) with a depth-derived normal is
   both too small (acne on grazing surfaces) and too large (peter-panning at 0.05 m). Remix derives
   a normal G-buffer and offsets in texel space. Expect acne when the sun is low — which the
   `rt_sun_angle` default makes worse.
5. **No material response.** The composite does not distinguish water/glass/leaves/emissive — the
   `Dx12RtScene` capture only includes SOLID/CUTOUT (`Dx12RtScene.java:78`), which is correct for
   *occluders* but means a translucent surface still gets the full world-space shadow multiply
   applied to its final colour, so translucent blocks get shadows they should not have.
6. **The whole chain runs at 67 % render scale then gets upscaled** (`latest.log`:
   `main-target=1286x723 window=1920x1080`). A 1-pixel shadow edge at 67 % becomes a ~1.5-pixel
   edge after upscale, and the FSR4 present path is *failing every frame* in the live session
   (`FSR4 present-path fallback (attempt 1..3)`), so the upscale is not even the good one. Fixing
   §2.8 is an image-quality fix, not just a perf fix.
7. **The RT GI term borrows `Misc.x` for gamma** (`:952-962`) and de-gammas with
   `pow(c, gamma)` where `gamma` is a *user knob* (`nrc_display_gamma`), not the actual transfer
   function. Any mismatch here shifts the entire image's brightness when NRC is on — one plausible
   reason A/B captures "look washed out with NRC".

Things that are *not* the problem, so do not spend time there: the fullscreen triangle's UV
mapping is exact (`FULLSCREEN_VS` + linear/clamp sampler = identity sampling at texel centres,
verified arithmetically), and the composite ordering (before hand + GUI) is correct.

---

## 6. Dead code / stench inventory (for the cleanup pass)

| Item | Location | Size |
|---|---|---|
| Parallel bundle recording (`tryParallelDrawMultipleIndexed` + helpers) | `Dx12RenderPassBackend.java:688-1254` | ~430 lines, zero call sites — **removed 2026-12-14** |
| `Dx12AsyncContext` | whole file | 226 lines — **deleted 2026-12-14** |
| 24 `public static long gProf*` globals + the 60-line report/reset block | `Dx12RenderPassBackend.java:540-573`, `Dx12CommandEncoderBackend.java:680-748` | ~110 lines |
| Staging pool graveyard | `Dx12TransientMemory.java:79-106`, `:263-286`, `:425-445` | ~60 lines |
| P38 lightmap / P27 atlas dump / P6 readback diagnostics | `Dx12Device.java:70-94,180-190`, `Dx12CommandEncoderBackend.java:60-78,317-328,626-666`, `Dx12GpuSurface.java:144-193` | ~150 lines, all `LOG_VERBOSE` or dead |
| NRC live-file polling (`nrc_live`, regex per key per second) | `Dx12RtShadowDriver.java:222-248,1063-1216` | ~150 lines, inert unless a `nrc_live=1` key is hand-added to the config |
| `DEBUG_DISABLE_DEPTH_TEST`, `pushedDebugGroups`, `frameCount` (write-only) | `Dx12RenderPassBackend.java:50,62,69,130-136,340` | dead fields |
| Env-gated branches that no longer matter | `DX12_DIAG_NODEPTH` (`:189`), `DX12_DIAG_ARGS` (`:657`), `DX12_DIAG_BUFFERS` (`Dx12GpuBuffer.java:30`), `DX12_DIAG_GREEN/WHITE/GRAY/WHITE_LIGHT` (`Dx12ShaderCompiler.java:31-72`) | 6 flags, none documented, none settable from the UI |
| Mojibake comments | `Dx12Native.java` (764 occurrences), `Dx12Config.java` (160) | two files |
| Mangled formatting | `Dx12GpuSurface.java:119` (`}        // original body continues below`), `Dx12RtShadowDriver.java:742` (`{        if (…`) | 2 places |
| Stale/mixed-language comments | `Dx12Device.java:601` (Portuguese: "P21 diagnóstico"), `Dx12RtShadowDriver.java:1026` ("flag-gendered fallback") | prose that no longer matches the code |

---

## 7. Threading summary (who touches what)

| State | Owner thread | Other touchers | Safe? |
|---|---|---|---|
| `Dx12RenderPassBackend` fields (`uniforms`, `textures`, `anyDescriptorDirty`) | main/render | none | ✔ |
| `gDiag*`, `gProf*`, `sDiagLastMs` | main/render | none | ✔ (but `volatile` if any reader is added) |
| `Dx12RenderProf` `acc[]`/`mark[]`/`frames` | main/render | none | ✔, but `mark[stage]` is a single slot — nested `begin(sameStage)` corrupts the delta. Add an assert or a counter. |
| `Dx12Device.pipelineCache` / `shaderCache` / `glslCompiler` | **resource-reload pool** (per the code's own comment) | main thread | ✘ §2.7 |
| `Dx12AsyncContext.lastResetFrameSlot` | main | none (but the instance is dead) | ✔ / dead |
| `Dx12RtScene` counters | **chunk worker threads** | render | ✔ (`AtomicLong`) |
| `Dx12RtScene.enabled` | main | chunk workers (read) | ✔ (`volatile`) |
| `Dx12RtShadowDriver` fields | main | none | ✔ |
| `Dx12HudTarget` statics | main (`GuiRenderer.render`) | none | ✔ |
| `Dx12GpuSurface.sBlitCount` etc. | main | none | ✔ |
| shared encoder `ctx` during FSR4 present | **main** | **render thread** | ✘ §2.8 |
| `Dx12CommandEncoderBackend.pendingSubmit` | main | **render thread** (native side) | guarded by `settlePendingSubmit`, but see §2.9 |

---

## 8. Environment-variable / flag census (should be one documented block or gone)

`DX12_LOG_VERBOSE`, `DX12_PROF`, `DX12_ASYNC`, `DX12_ASYNC_WORKERS`, `DX12_BUNDLE_MODE`,
`DX12_DIAG_NODEPTH`, `DX12_DIAG_ARGS`, `DX12_DIAG_BUFFERS`, `DX12_DIAG_GREEN`, `DX12_DIAG_WHITE`,
`DX12_DIAG_GRAY`, `DX12_DIAG_WHITE_LIGHT`, `DX12_NRC_LIVE`; plus system properties
`dx12.async`, `dx12.async.workers`, `dx12.bundleMode`; plus config keys read *live* by a regex
poll of the properties file (`nrc_live`, `nrc_*`). Twelve environment variables and four
system properties is not a knobbing story, it is archaeology. After §2.10 and §6 the survivors
are `DX12_LOG_VERBOSE`, `DX12_PROF` — keep those two and route everything else through
`Dx12Config` so it is discoverable in the UI.
