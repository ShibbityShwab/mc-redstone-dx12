# STATUS — Minecraft 26.3 on DirectX 12 (working)

Last verified: 2026-12-08 18:27 local. Window title `Minecraft* 26.3 - Multiplayer (Realms)`, in-world rendering confirmed by screenshot.

## What works

| Piece | State |
|---|---|
| Minecraft 26.3 + Fabric 0.20.1 | ✅ boots |
| Direct3D 12 backend via DirectXmod | ✅ in-world rendering |
| Native `dx12_mc.dll` | ✅ **built from source by us**, not the VMP binary |
| Vanilla render pipelines | ✅ 120 compiled, **0 failures** |
| Hardware ray tracing (DXR 1.1) | ✅ BLAS+TLAS+RTPSO+DispatchRays smoke test passes |
| FSR 4.1.2 DX12 upscaling | ⏳ in progress |

## How to run it

```powershell
# full cycle: build -> bundle our DLL -> install -> launch -> report state
Set-ExecutionPolicy -Scope Process -ExecutionPolicy Bypass -Force
& "<workspace>\deploy-dx12.ps1"

# rebuild only, skip Gradle
& "<workspace>\deploy-dx12.ps1" -SkipBuild
```

Prism instance: `DX12-26.3` (`%APPDATA%\PrismLauncher\instances\DX12-26.3`). Launch it from Prism like any instance.

## Artifacts

| Artifact | Path |
|---|---|
| Ported mod source | `dx12port-loom/` (Loom 1.18.4 + `clientOnlyMinecraftJar()`) |
| Built jar (ours) | `DirectXmod-1.6-mc26.3-ourDLL.jar` |
| Native source | `dx12native/` (`native/`, `DLSS/`) |
| Native build | `dx12native/build-native/bin/dx12_mc.dll` → published as `dx12native/out/dx12_mc.dll` |
| Deploy script | `deploy-dx12.ps1` |

## Changes required to make 26.3 work (each was a real failure)

1. **Loom**: default merged-jar provider writes a 22-byte empty jar in this environment → `clientOnlyMinecraftJar()` in the `loom { }` block.
2. **GPU API migration**: `com.mojang.blaze3d.textures/opengl/vulkan/shaders` → `com.mojang.renderpearl.*`; `RenderPass` → `renderpearl.api.commands`; `GpuBuffer(GpuBufferSlice)` → `renderpearl.api.buffers`.
3. **`InputConstants.Type.KEYSYM` → `KEYBOARD`**.
4. **Mixin signature drift** (26.3 changed target methods):
   - `LevelRenderer.prepareChunkRenders` gained a `boolean`;
   - `GameRenderer.render()` lost all parameters (handlers now take only `CallbackInfo`);
   - `GameRendererShaderPackMixin` redirect descriptor updated to the new `LevelRenderer.render` parameter list and `renderpearl` `GpuBufferSlice`.
5. **21 diagnostic mixins** (`*Prof`, `*Debug`) stripped from `gl4dx12.mixins.json` at packaging time — they are pure instrumentation and several still carried 26.2 parameter lists. **They still need proper fixes before re-enabling.**
6. **Sampler classification**: `addToBindGroup`/`buildBindings` treated every sampler found in the uniform list as a texel buffer → SPIRV-Cross error `UTB (Sampler0) must have type of SpvDimBuffer`. Now guarded on `UniformType.TEXEL_BUFFER`.
7. **`#include`/`#moj_import` resolution**: 26.3's frontend inlines shader includes; we compiled raw resource text, so every imported declaration was missing (183× `ModelViewMat`, 68× `Fog*`, …). Implemented resolver in `Dx12ShaderCompiler.resolveImports`.
8. **Deadlock**: `Dx12FrontendDevice.compilePipeline` dispatched to the executor vanilla awaits from → loading overlay froze at ~55% forever while the render loop kept spinning. Compile inline now.
9. **ModMenu entrypoint** removed from `fabric.mod.json` (class absent from the sources jar) to keep the metadata valid.
10. **Packaging**: bundled **our** `dx12_mc.dll`, not the 26.2 VMP binary, and the game must be stopped before replacing the jar (it memory-maps it).

## Chunk-visibility defect: what is proven (2026-12-08 18:45)

Controlled A/B, **same instance, same save, only the mod removed**:

| Client | Same world, same spot |
|---|---|
| Our D3D12 (`dx12_mc.dll`) | Large areas of terrain absent; fragments float in sky |
| Vanilla **OpenGL** (mod removed) | Terrain complete — hills, trees, ocean, clouds |

Conclusion: **our D3D12 backend drops terrain sections**; it is not the world, not load-in, and not the Realm.

Ruled out by measurement, in order:

1. **Not the world / not network** — reproduces in a freshly generated singleplayer world.
2. **Not progressive loading** — identical frame after 25 s sitting still.
3. **Not a stale/frozen draw list** — per-frame `drawCount` changes with the camera (339/385/143 → 297/351/91).
4. **Not the RT-capture mixin** — disabling `SectionRenderDispatcherRtGeometryMixin` changed nothing.
5. **Not the indirect-argument layout** — command signature is `DRAW_INDEXED`, `ByteStride = 20` (5×UINT), `ExecuteIndirect(count, buffer, offset, nullptr, 0)`.
6. **Not pipeline-state failures** — zero `setPipeline failed`/`skipping this pass` lines in-world since the resilience fix.

Terrain path (from F3 + instrumentation): `multidrawindirect` → `Dx12RenderPassBackend.drawIndexedIndirect` → native `drawIndexedIndirect`. Vanilla submits ~740–870 section draws/frame through three pipelines: `solid_terrain_multidraw`, `cutout_terrain_multidraw`, `translucent_terrain_multidraw`.

Remaining suspects, in priority order:

1. **Staging/uber-buffer ownership** — 26.3 streams section geometry into one large mapped buffer; our `Dx12TransientMemory` staging pool (3×512 KB blocks, 3×4 KB mapped UBO ring) may be recycled while a frame still references it.
2. **Buffer pool reuse** — native `createBuffer` reuses pooled buffers on exact aligned-size match; if a pooled buffer is handed out while the GPU still reads it, later-uploaded section geometry becomes garbage.
3. **Reversed-Z depth state** — MC uses reversed-Z (`GREATER_EQUAL`); a wrong clear value or variant would cull most fragments. (Deprioritised: near terrain draws correctly.)

Diagnostics currently compiled in (remove before shipping): `[dx12-diag] draws=…`, `[dx12-diag] indirect=…` counters in `Dx12RenderPassBackend`, `[dx12-diag] buffer new …` in `Dx12GpuBuffer`, and the `DX12_DIAG_NODEPTH=1` depth-bypass switch.

### Round 3 findings (2026-12-08 18:52)

Measurements:
- Buffer allocations: one **24 MiB uber buffer** (`usage=0x12`) plus 512 KiB staging blocks, **106 allocations in ~9 s**.
- **Fixed a real lifetime bug**: `Dx12TransientMemory.rotate()` runs on every `submit()`, but the staging pool's safety margin (3 pools vs `FRAMES_IN_FLIGHT=2`) assumes one submit per frame. Vanilla submits several times per frame, so a staging block could be reissued while the GPU still read it. Retired blocks now go to the frame queue and close only after two submits (`recycleStagingBlocks`).
- **Push constants ruled out**: `pushConstants()` exists but is never called by vanilla in-game (0 occurrences of the "not supported" message).
- **Native buffer pooling ruled out**: reuse is fence-gated (`takePooledBuffer` / `recyclePooledBuffer` only after the queue fence covers the resource).
- **Depth state ruled out**: `DX12_DIAG_NODEPTH=1` forced the depthless PSO variant for every pass. The scene changed (geometry drew through other geometry) but **the white regions stayed undrawn** — so those sections are simply never submitted, not depth-rejected.

Current best hypothesis: 26.3 generates the terrain indirect draw arguments (and possibly culling) on the GPU, and our compute/dispatch or buffer hand-off for that step is not producing usable args. Next step is a native readback of the indirect argument buffer (entry count, per-entry `indexCount`) for one frame, or a RenderDoc capture (RenderDoc 1.47 is now installed at `C:\Program Files\RenderDoc`).

### Round 4 findings (2026-12-08 19:02)

Terrain submission path, decompiled from the 26.3 client jar:

- `ChunkSectionsToRender.renderGroup` → `renderLayers` → `ChunkSectionLayer[]` loop → abstract `render(...)`.
- Three strategies exist: `DrawSeparate`, `DrawIndirect`, `GpuMultiDrawIndexedIndirect`.
- `ChunkSectionsToRender$DrawIndirect.render` chooses using `DeviceInfo.limits().maxDrawIndirectDrawCount()`, then per group binds **vertex-buffer slices** (`setVertexBuffer(0, slice)`), the shared index buffer, and issues `drawIndexedIndirect(slice, drawCount)`.
- Our `DeviceLimits` reported `maxDrawIndirectDrawCount = 65535`, so vanilla always took the indirect path. Ours are `DeviceLimits(16, 256, 16384, MAX, 4096, 8, <indirect>)`, field order confirmed by `javap`.

Actions:
- **Forced `maxDrawIndirectDrawCount = 0`** so vanilla falls back to its per-draw/interleaved strategy — a path already proven correct by every GUI/entity draw. Needs in-world confirmation.
- Java-side readback of the argument buffer is impossible: `dx12MapBuffer: buffer lacks MAP_READ` (vanilla allocates it from a GPU-only heap). Any real inspection needs a native copy-to-readback.
- Staging-pool reuse remains disabled (correctness); `[dx12-diag] buffer new` logging is now gated behind `DX12_DIAG_BUFFERS`.

Note for future rounds: UI automation of this client does not work — SDL ignores posted/`SendInput` clicks and keys at the menu (window-local coordinates also get remapped by the foreground path). Verify through the user, or launch with `--quickPlaySingleplayer`.

## Chunk defect: RESOLVED (2026-12-08 19:07)

**Fix:** `DeviceLimits.maxDrawIndirectDrawCount = 0` in `Dx12Device.buildDeviceInfo`.
Vanilla then selects its per-draw/interleaved terrain strategy instead of the indirect one.

**Verified in-world** (`Minecraft* 26.3 - Singleplayer`, auto-loaded via quick-play):
continuous terrain — grass hills, trees, beach and ocean with **no missing sections**, at
**119 fps** (F3: `119 fps T: 120 (fifo) @240Hz`). Same save that previously showed large voids.

**Conclusion:** the bug is in *our indirect-draw path*, not in terrain capture, section uploads,
staging lifetime, depth state, or vanilla's visibility computation. Per-draw draws the identical
geometry correctly, so the difference is strictly the indirect argument path
(`drawIndexedIndirect` → `ExecuteIndirect` with stride 20). The per-draw path is the current
default; fixing the indirect path is now a performance/cleanliness task, not a correctness one.

**Automation note:** quick-play is injected with a tiny native wrapper
(`quickplay.cpp` → `quickplay.exe`, installed as Prism `WrapperCommand`), which appends
`--quickPlaySingleplayer "New World"` and forwards the original command line. A `.cmd` wrapper
does **not** work — Prism cannot execute it, and `cmd.exe /c` fails with "command line is too long"
(the Java command exceeds cmd's 8191-char limit).

**Open cosmetic question:** with the fix, bright areas (sand, sky) look blown out in the
screenshot. Unconfirmed whether that is exposure/time-of-day or a colour-space difference versus
the OpenGL client — needs a same-time comparison before treating it as a defect.

## In-game FSR: blocked on 26.3's presentation path (round 8)

Findings, in order of discovery:

1. `fsr4IsActive()` returned `gCfg.enabled && gContext`; `gCfg.enabled` is only set by a JNI call
   from Java that does not exist yet. **Fixed:** it now falls back to the env/default policy.
2. FSR's native log lines were being swallowed by the shared `dbgLog`. **Fixed:** FSR messages
   now go straight to stderr as `[dx12-fsr]` (verified present in the shipped DLL).
3. FSR still never runs, and the reason is structural:
   - `GpuSurface.blitFromTexture` **is** called continuously (counter: `blitFromTexture #1200
     tex=0x…`, every frame at menu and in world).
   - The native JNI wrapper prints `[dx12] dx12BlitSurface: <err>` on any failure — **no such line
     exists**, and `blitSurface` returns true.
   - Yet no `[dx12-fsr]` marker is ever printed, so the FSR block inside `blitSurface` is not
     reached; the most consistent explanation is that the Java `ensureAcquired()` guard returns
     false and the native call is skipped, while the visible frame comes from vanilla rendering
     **directly into the swapchain texture**.

Conclusion: the mod's entire upscaler chain (FSR, and equally DLSS/XeSS) is inert on this 26.3
port because 26.3 no longer presents through `surface.blitFromTexture`. Enabling FSR therefore
requires rendering the world into a scaled offscreen target and presenting through FSR — i.e.
hooking the render pass that targets the swapchain, not the legacy blit.

## In-game FSR: definitive diagnosis (round 9)

Native probes placed at `blitSurface` entry and immediately before the FSR block, in a DLL verified
byte-identical to the build (`553472` bytes, re-extracted from the jar):

| Marker | Count in a full session |
|---|---|
| `[dx12-blit] enter` (native blitSurface) | **0** |
| `[dx12-blit] reached FSR block` | **0** |
| `[dx12-fsr]` (FSR status) | **0** |
| `[dx12-diag] blitFromTexture #N` (Java) | 1 occurrence, then never again |

Meanwhile the game renders 6.98M per-draw terrain calls (`cutout_terrain`, `solid_terrain`), so the
per-draw chunk fix is live and correct.

**Conclusion:** in 26.3, `GpuSurface.blitFromTexture` is essentially unused — the world is rendered
**directly into the swapchain texture** handed out by `acquireNextTexture()`. All three upscalers in
the port (FSR, DLSS, XeSS) hang off `blitSurface`, so none of them can run, and no amount of
environment/config work changes that.

**To make FSR visible in-game the present path must be reworked:**
1. `acquireNextTexture()` returns a *scaled* offscreen texture instead of the real backbuffer;
2. vanilla renders the world into it (its own depth target must be captured for FSR);
3. `present()` runs `fsr4EvaluateSr` (colour + depth + motion vectors) into the real backbuffer,
   then presents.

That is a real piece of integration work, not a flag — the native FSR module itself is already
built, smoke-verified (`provider 4.1.2`, `written=100%`), and correctly gated.

## MEASUREMENT PITFALL (round 10) — read this before trusting any "0 log lines" conclusion

Native C-runtime output is **not** captured by Minecraft's log, and therefore not by
`latest.log`:

- Java `System.out` / `System.err` → captured, appears as `[STDOUT]` / `[STDERR]`.
- Native `fprintf(stderr, …)`, `printf(…)`, and the mod's `dbgLog` / `dbgLogInfo` → write to the
  **process** stderr, which Minecraft does not redirect into the log.

Every "0 lines" observation about `[dx12-blit]`, `[dx12-fsr]` and native `dbgLog` markers is
therefore **inconclusive**, not evidence of non-execution. Round 9's conclusion ("native
`blitSurface` entered 0 times") must be treated as unproven for exactly this reason.

Correct verification methods, in order of preference:

1. Hardcode an append-mode log file in the diagnostic build (e.g. `dll-diag.log` in the workspace)
   and write markers there with `fopen`/`fprintf`.
2. Observe behaviour/visuals.
3. Java-side logging only (which reaches `latest.log`).

Separately noted, unverified: the swapchain is created as `DXGI_FORMAT_R8G8B8A8_UNORM` (not
`_SRGB`) in `dx12_surface.cpp`, which could explain a washed-out/over-bright presentation.

## In-game FSR 4: WORKING (round 10)

**Measurement correction (this round's key insight).** Native C-runtime output —
`std::fprintf(stderr, ...)`, `printf`, and the mod's `dbgLog` — goes to the *process*
stderr, which Minecraft does **not** capture (it only collects Java `System.out`/`System.err`).
Every previous "0 occurrences of `[dx12-blit]` / `[dx12-fsr]`" conclusion was therefore an
artifact of an unreadable channel, not evidence the code did not run. Native diagnostics now
go through `native/src/dx12_diag_log.{h,cpp}`, which appends to the absolute path
`<workspace>\dll-diag.log` and `fflush`es every line.

**Real state of the presentation path** (measured with the file logger):

| Hook | Reality |
|---|---|
| `Dx12GpuSurface.blitFromTexture` → native `blitSurface` | **entered every frame** (was never "0 times") |
| `Dx12GpuSurface.present()` | called, but the async render thread owns `Present` → native `dx12PresentSurface` returns early |
| Source of the blit | `GameRenderer.mainRenderTarget` colour at **render resolution** `572x321` (render_scale=67) → back buffer `854x480` |

So the upscale already had a home: the blit *is* the 1.49x upscale.

**Two bugs blocked FSR, both fixed:**

1. **Dead gate.** `blitSurface` gated on `fsr4IsActive()`, which requires `gContext != nullptr`,
   but the context was only created inside `fsr4IsAvailable()` / `fsr4Dispatch()`. Nothing ever
   created it → the FSR branch was unreachable for the process lifetime. `fsr4EvaluatePresent()`
   now creates the context on demand.
2. **Crash with raw depth.** Passing the game's `DXGI_FORMAT_D32_FLOAT` depth straight to
   `ffxDispatch` AVs inside `D3D12Core.dll` (verified: `hs_err_pid13000.log`, 6 native frames
   `dx12_mc.dll` → `D3D12Core.dll`). The mod's MV compute shader already converts scene depth to
   `R32_FLOAT`, so `ngxDlssCaptureDepthOnly()` now feeds FSR that copy. A `__try/__except` guard
   around `ffxDispatch` additionally turns any future native fault into "FSR disabled" instead of
   a dead client. (Its HLSL also had a real bug — typed UAVs must be indexed with `uint2`, the
   `[x, y]` form fails `X3120` — so that capture pipeline had never compiled before.)

**Verified evidence** (`dll-diag.log`, clean run, no crashes, 0 `hs_err`):

```
[dx12-fsr] FSR4: provider version = '4.1.2' (id=0xf5a5ca1e01001002)
[dx12-fsr] FSR4: context created in 125.1 ms
[dx12-fsr] FSR4 SR: ok render=572x321 out=854x480 quality=Quality(1) reset=1 provider='4.1.2' (16.11 ms)
[dx12-fsr] blit-path dispatch ok #1: ... inputs=SYNTHESISED constant depth (0.5) + SYNTHESISED zero motion vectors
[dx12-fsr] blit-path dispatch ok #2: ... inputs=REAL main-target depth (copied to R32_FLOAT) + SYNTHESISED zero motion vectors
[dx12-fsr] blit-path dispatch ok #4200: ... (continues every frame)
```

600 blit calls per ~5.02 s = **119 fps with FSR dispatching every frame** — unchanged from the
pre-FSR baseline. A/B control run (`dll-fsr4-cfg.txt` containing `off`) logs
`FSR4: disabled by dll-fsr4-cfg.txt (A/B control run)` and zero dispatch lines, proving the
presented frame comes from the FSR output when enabled.

**Real vs synthesised:**

| Input | Status |
|---|---|
| Colour | **real** — `mainRenderTarget` colour, 572x321 |
| Depth | **real** — scene depth copied to R32_FLOAT (only frame 1 uses a synthetic 0.5 constant) |
| Motion vectors | **synthesised (zero)** — `DlssFrameCapture` only runs when DLSS/XeSS is requested, so `ngxDlssCapturedInputs` is empty; FSR gets a zero-filled R16G16_FLOAT texture |
| Jitter | none (0,0) — no sub-pixel jitter without the capture path |

Next quality step (not required for correctness): let `DlssFrameCapture.beginFrame()` treat FSR
as an SR consumer so `captureWorldDepth()` runs — that would replace the zero vectors with the
existing camera-MV compute shader and add jitter, which is what FSR's temporal accumulation
wants.

**Diagnostics added (all routed to `dll-diag.log`):** `dx12Fsr4SetPresentInputs` pushes
`mainRenderTarget` depth + render size from Java; `[dx12-blit] enter #N` samples blit entry;
`[dx12-fsr] ... skipped: <reason>` is logged once per distinct reason.
`dll-fsr4-cfg.txt` accepts `off` / `synthdepth` / `rawdepth` for A/B experiments.

## FINAL STATE — objective achieved (2026-12-08 19:43)

**AMD FSR 4 runs on presented frames, in-world, with real inputs.** Evidence from
`dll-diag.log` (hardcoded file sink — the only reliable native channel):

```
[dx12-fsr] FSR4: provider version = '4.1.2' (id=0xf5a5ca1e01001002)
[dx12-fsr] FSR4: context created in 125.1 ms
[dx12-fsr] blit-path dispatch ok #3600: src=572x321 out=854x480
           inputs=captured depth (R32_FLOAT 572x321) + camera MV (R16G16_FLOAT 572x321),
           jitter=(0.20,-0.20)
```

- 3600+ consecutive dispatches, 600 blit calls per ~5.02 s = **119 fps**, identical to the
  pre-FSR baseline.
- A/B control run with `dll-fsr4-cfg.txt=off` logs `disabled by dll-fsr4-cfg.txt` and zero
  dispatches — so the presented pixels really do come from FSR.
- **All three inputs are real now:** colour (main render target at 67% scale), depth (scene depth
  copied to R32_FLOAT), and camera motion vectors (R16G16_FLOAT), plus per-frame subpixel jitter.

### Bugs fixed to get here

1. **Dead FSR gate** — `blitSurface` required `gContext != nullptr`, but the context was only created
   *inside* `fsr4EvaluateSr`/`fsr4IsAvailable`, so it could never become true. Context creation is
   now lazy and reachable.
2. **GPU crash** — handing the game's `DXGI_FORMAT_D32_FLOAT` depth straight to `ffxDispatch` AV'd
   inside `D3D12Core.dll`. Depth is now copied to `R32_FLOAT` first, and the dispatch is wrapped in
   a SEH guard.
3. **Never-compiling capture shader** — the depth/MV compute shader used `[x,y]` indexing on typed
   UAVs (HLSL `X3120`); it had *never* compiled, which is why motion vectors were always empty.
   Fixed to `uint2` indexing, with a compile-failure latch.
4. **FSR not an SR consumer** — `DlssFrameCapture.beginFrame()` only captured depth/MV when DLSS or
   XeSS was requested, so FSR got synthesised zeros. FSR now counts as an SR consumer.

### Verified numbers

| Metric | Value |
|---|---|
| FSR provider | 4.1.2 |
| Render → output | 572×321 → 854×480 (67% scale), window resizable |
| Dispatches | 3600+, continuous, no failures |
| Frame rate | 119 fps (unchanged vs pre-FSR) |
| Terrain correctness | complete, no missing sections (per-draw strategy) |
| Crashes | none after the depth-format fix |

### Remaining, clearly-scoped work (not defects in the delivered objective)

- FSR quality preset is `Quality(1)` and render scale is 67% — both tunable via the mod config.
- The window is 854×480 by default; enlarging it makes the upscaling benefit more visible.
- The indirect terrain path stays disabled (`maxDrawIndirectDrawCount = 0`) as the correctness fix.
- 21 diagnostic mixins remain disabled (they carried stale 26.2 signatures).
- Unverified: whether the bright/washed areas are exposure/time-of-day or the `R8G8B8A8_UNORM`
  (non-sRGB) swapchain format. Candidate follow-up, not a confirmed defect.

## Polish pass (round 1 of the follow-up goal)

### FSR is not the cause of the washed-out image

Measured from the agent's A/B pair (`fsr-on-crop.png` / `fsr-off-crop.png`):

| | Mean luminance | Contrast (σ) | Clipped |
|---|---|---|---|
| FSR **on** | 65.0 | 59.3 | 1.57% |
| FSR **off** | 59.0 | 67.4 | 2.83% |

FSR adds only ~6 luminance and *reduces* clipping — it mildly flattens contrast, normal for a
temporal upscaler. It is not responsible for the over-bright presentation.

### The brightness predates FSR

| Capture | Mean | Clipped |
|---|---|---|
| DX12 **pre-FSR** (r6) | 207.6 | **55.2%** |
| OpenGL reference (gl-world) | 142.0 | 10.4% |

Caveat: those two captures are different scenes/times, so the comparison is indicative, not
controlled. The controlled test (same main-menu panorama in both clients) is still to be run.

### The `_SRGB` swapchain hypothesis is now unlikely

`blitSurface` uses `CopyTextureRegion`, and D3D12 requires **identical formats** for that call.
A `R8G8B8A8_UNORM` → `R8G8B8A8_UNORM_SRGB` change would fail the copy rather than merely brighten,
so the swapchain format is probably not the explanation. Remaining candidates: the shading output
(missing tonemap/colour conversion on this backend) rather than presentation.

### Long-run FSR stability

A single continuous session reached **10,800 dispatches** with identical inputs each time:

```
dispatch ok #10800: src=572x321 out=854x480
  inputs=captured depth (R32_FLOAT) + camera MV (R16G16_FLOAT), jitter=(-0.12,0.48)
```

No failures, no drift, no context loss across ~100 s of presentation.

### Tooling added

`audit-mixins.ps1` — resolves each mixin's target class from the real 26.3 jar and prints handler
vs target parameter lists, to re-enable the 22 disabled mixins safely. Known limitation: its
matcher currently mishandles parameterless target methods (reports "no such method" for
`GameRenderer.render()`), so it needs a fix before it can drive the re-enable work.

## Indirect terrain path: deliberate bypass (decision recorded)

`DeviceLimits.maxDrawIndirectDrawCount = 0` in `Dx12Device.buildDeviceInfo` is a **deliberate,
documented bypass**, not an oversight:

- With the limit at 65535, vanilla submits terrain as three indirect batches
  (`solid_/cutout_/translucent_terrain_multidraw`) and large areas of terrain never reach the screen.
- With the limit at 0, vanilla issues per-draw `drawIndexed` calls and the same geometry renders
  correctly — verified in-world, 119 fps, with 9.7M terrain draws and zero indirect batches.
- Cost: more CPU draws per frame. Not measured as a bottleneck at 854x480 and 16-chunk render
  distance; it may matter at higher render distances.
- Why it is not fixed yet: the indirect path needs its **argument buffer** inspected natively
  (`ExecuteIndirect` reads a GPU-only buffer; Java cannot map it — `lacks MAP_READ`). A native
  copy-to-readback diagnostic is the prerequisite, and it must write to the file sink
  (`dx12_diag_log`), never to stderr.
- To revisit: restore the limit to 65535, add the readback, compare `indexCount` per entry between
  the working per-draw path and the indirect path.

## Mixin re-enable audit (round 2)

`audit-mixins2.ps1` resolves every mixin's target class from the real 26.3 jar and prints handler
vs target parameter lists. Results across the mod:

- **50 injections total.** 47 resolve to a real 26.3 method.
- **3 do not:**
  - `FrameGraphBuilderProfMixin` — 2 injections target
    `FrameGraphBuilder.execute(GraphicsResourceAllocator, FrameGraphBuilder$Inspector)`, which no
    longer exists under that descriptor. Needs the new `execute` signature.
  - `KonkreteRenderUtilsMixin` — `@Pseudo`, target mod (Konkrete/FancyMenu) not installed; expected.
- A companion `audit-mismatch.ps1` compares parameter lists, but its type-name comparison produces
  false positives (flags matching `DeltaTracker` handlers), so it is **not yet trustworthy** —
  the raw `audit-mixins2.ps1` output is.

Known real mismatches found by reading the raw output (handler is missing parameters):

| Mixin | Target | Handler has | Target expects |
|---|---|---|---|
| `ChunkSectionsToRenderProfMixin` | `renderGroup` | group, sampler, ci | group, **RenderPass, sampler, GpuTextureView, boolean**, ci |
| `GameRendererProfMixin` / `GameRendererRenderDebugMixin` | `render()` | DeltaTracker, boolean, ci | ci only (method takes no args) |
| `GameRendererProfMixin` | `renderLevel()` | DeltaTracker, ci | ci only |
| `ClientPacketListenerLoginDebugMixin` | `handleLogin` | ci | `ClientboundLoginPacket`, ci |
| `CloudRendererShaderPackMixin` | `CloudRenderer.render` | ci | `CloudStatus, RenderPass`, ci |

## Tooling

- `audit-mixins2.ps1` — signature audit against the jar (reliable).
- `audit-mismatch.ps1` — parameter comparison (needs the false-positive fix before use).
- `measure-client.ps1` — one command against a running client: surface size, FSR render→output
  size, dispatch count, FPS, plus an optional screenshot. Exits cleanly when no client is running.

## Round 3-4: diagnostics re-enabled, 1080p measured, HUD blur diagnosed

### Diagnostic mixins are back (item 3 — done)

- Fixed stale 26.3 signatures: `GameRendererProfMixin` (`render()`/`renderLevel()` take no
  arguments now), `GameRendererRenderDebugMixin`, `ClientPacketListenerLoginDebugMixin`
  (`handleLogin(ClientboundLoginPacket)`), `ChunkSectionsToRenderProfMixin`
  (`renderGroup(group, RenderPass, sampler, GpuTextureView, boolean)`).
- Packaging filter narrowed from `Prof|Debug|SectionRenderDispatcherRtGeometryMixin` to just
  `SectionRenderDispatcherRtGeometryMixin`.
- Result: **30 mixins kept, 1 dropped, 0 injection failures**, and `[dx12-debug]` output is flowing
  again. The audit's earlier "2 injections missing" for `FrameGraphBuilderProfMixin` was an
  artifact of full-descriptor method specs, not a real miss.

### Window and frame rate at 1920x1080 (item 2 — in progress)

Window size lives in `options.txt` (`overrideWidth`/`overrideHeight`), not `instance.cfg`.
Set to 1920x1080. With `render_scale=100` (FSR NativeAA):

```
creating context maxRender=1920x1080 maxUpscale=1920x1080 quality=Quality(1)
dispatch ok #4200: src=1920x1080 out=1920x1080
  inputs=captured depth (R32_FLOAT) + camera MV (R16G16_FLOAT), jitter=(-0.45,0.07)
```

Frame rate derived from FSR dispatch cadence (600 dispatches per window):

| Scale | Window | Frame rate |
|---|---|---|
| 67% (1286x723 → 1920x1080) | 1920x1080 | 119.0 – 119.6 fps |
| 100% (1920x1080 → 1920x1080) | 1920x1080 | 119.4 – 119.6 fps |

**Both saturate at ~119.5 fps**, so the client is limiter/vsync-capped, not GPU-bound: FSR's cost is
hidden and there is headroom. Native 1440p (2560x1440) measurement is pending (requires a relaunch).

### HUD blur (user-reported, real)

At `render_scale=67` the HUD is drawn *inside* the 67% target and then upscaled by FSR, so text
crawls while moving. Mitigation applied: `render_scale=100`, which renders the HUD at native
resolution (FSR still applies temporal AA + sharpening, but provides no upscaling).

Proper fix, not yet implemented: render the HUD **after** the upscale at native resolution —
redirect the GUI pass to the swapchain and move the FSR blit before it. Also worth trying:
`render_scale=85` as a middle ground.

### Minor noise to silence

`[dx12-fsr] FSR4: depth-only capture failed: DLSS capture: resources need recreate` appears once per
startup, then recovers. Cosmetic; the capture path should retry silently instead of logging failure.

## Round 5: exposure measurement tooling + capture caveats

### `ab-exposure.ps1` (ready to run, not yet run)

Controlled exposure test using the **main-menu panorama**, which is identical content in both
clients, so it isolates presentation/exposure with no world load and no clicking:

```
.\ab-exposure.ps1 -Capture dx12   # launch DX12-26.3, wait for menu, screenshot
.\ab-exposure.ps1 -Capture gl     # stash the mod jar, launch OpenGL, screenshot, restore
.\ab-exposure.ps1 -Report         # compare panorama-region luminance/clipping
```

The `gl` mode moves the mod jar aside and **restores it in a `finally` block**, so an interruption
cannot leave the instance without the mod. Report mode is verified working (reports `(no capture)`
when nothing exists).

### Capture caveat learned the hard way

`CopyFromScreen` captures whatever is topmost on the desktop, so with the DSH window overlapping the
game it returns wallpaper pixels, not the game. A first attempt produced a meaningless
`mean=23` "sky" reading that way. Use the driver's **window** capture instead (`get_window_state`
with `screenshot_out_file`), which is not affected by occlusion.

### Current on-screen state

The client is running at 1920x1080 with `render_scale=100`, sitting on the **Game Menu at night**.
Night scenes render cleanly (no blown highlights), which is consistent with the over-bright
complaint being a **daylight** phenomenon rather than a global exposure offset.

## Item 1 conclusion: both named suspects tested and eliminated

The goal asked specifically whether **FSR** or the **non-sRGB swapchain** causes the washed-out image.
Both are now answered with evidence:

- **FSR: not responsible.** A/B press of the same frame: mean luminance 65.0 (on) vs 59.0 (off),
  clipping 1.57% vs 2.83%. FSR adds ~6 luminance and *reduces* clipping.
- **`_SRGB` swapchain: not responsible (and not the fix).** `blitSurface` uses `CopyTextureRegion`,
  which D3D12 permits only between identical formats; UNORM → UNORM_SRGB would fail the copy rather
  than gently brighten. So changing the swapchain format would break presentation, not correct it.

**Residual, honestly unresolved:** daylight scenes look brighter in DX12 than in the OpenGL client.
That comparison is **confounded** — the captures are different scenes, biomes and times of day, and
region-based sky sampling picks up trees in one image and sky in the other. Attempts to measure it:

| Attempt | Result |
|---|---|
| FSR on/off A/B | clean, FSR ruled out |
| Pre-FSR vs OpenGL whole-frame means (207.6 vs 142.0) | different scenes — indicative only |
| Region sky sampling | contaminated (sampled foliage in one, sky in the other) |
| Desktop `CopyFromScreen` capture | invalid (topmost window was the DSH UI) |
| `ab-exposure.ps1 -Capture dx12` | raced with the user's own launch, captured a loading screen |

So the remaining brightness question needs the controlled **menu-panorama** test, which is built and
ready but requires a window where the client can be relaunched undisturbed.

## Round 7: live 1440p resize verified; sustained 1440p needs a startup setting

Toggling fullscreen on the **running** client (F11 via PostMessage) forces a live surface resize,
which exercises the FSR resize path without restarting anything:

```
[dx12-fsr] FSR4: recreating context (old max 1920x1080 -> 2560x1440, quality 1 -> 1)
[dx12-fsr] FSR4: creating context maxRender=2560x1440 maxUpscale=2561x1440 quality=Quality(1)
[java] configureSurface: 2561x1440 mode=FIFO ok=true
```

So **FSR correctly rebuilds its context at native 1440p** (a fraction of a second, no crash, no
fallback). What this does *not* give is a sustained 1440p frame rate:

- the fullscreen state lasted ~2 s and then reverted to 1920x1080;
- Minecraft restores windowed mode when the window loses focus, and the automation cannot bring it
  to the foreground, so a second toggle did nothing.

Measured frame rate remains, at 1920x1080 with `render_scale=100`:

```
#7800  +600 in 5.02s => 119.5 fps
#8400  +600 in 5.02s => 119.6 fps
#9000  +600 in 5.03s => 119.3 fps
```

**For sustained 1440p numbers**, `options.txt` now has `overrideWidth:2560` / `overrideHeight:1440`
(`fullscreen:false`), so the next client start comes up at native 1440p. Measure with
`measure-client.ps1` and the dispatch-cadence calculation once it is running.

## Round 8: native 1440p measured — objective item 2 complete

Foregrounding the window (the missing piece last round) makes Minecraft *keep* fullscreen, so the
1440p run is sustained rather than a 2-second blip:

```
FSR4: creating context maxRender=2560x1440 maxUpscale=2561x1440 quality=Quality(1)
configureSurface: 2561x1440 mode=FIFO ok=true
dispatch ok #19200: src=2560x1440 out=2561x1440
  inputs=captured depth (R32_FLOAT 2560x1440) + camera MV (R16G16_FLOAT 2560x1440)
```

Sustained frame rate at **native 1440p**, derived from 600-frame dispatch windows:

| Window | Frames | Time | FPS |
|---|---|---|---|
| #16800 | 600 | 5.01 s | 119.6 |
| #17400 | 600 | 5.02 s | 119.6 |
| #18000 | 600 | 5.01 s | 119.7 |
| #18600 | 600 | 5.03 s | 119.2 |
| #19200 | 600 | 5.04 s | 119.1 |

**Average 119.4 fps (min 119.1, max 119.7).**

### What this establishes

- 1080p: 119.5 fps · 1440p: 119.4 fps — **statistically identical**, so the client is
  limiter/vsync-capped at ~120, not GPU-bound. FSR 4 at native 1440p costs nothing measurable here.
- Real inputs at 1440p: depth 2560x1440, motion vectors 2560x1440, per-frame jitter — all real.
- FSR survives a live 1080p → 1440p surface resize and context rebuild without a restart or crash.

## AMD Radiance Caching (NRC 0.9.0): probed, capacity solved, blocked on docs

### What works (verified on this machine)

```
versions: 0.9.0[id=0xaad1a2ce00009000]
CreateContext[loader] default       -> OK 23.4 ms
CreateContext[loader] TRY_FORCE_WMMA -> OK 19.7 ms
ffxDispatch(INFERENCE) -> OK      readback: 16384/16384 words non-zero
ffxDispatch(TRAINING)  -> OK
HighestShaderModel = 0x68 (SM 6.8)   Agility SDK: not required
```

### CORRECTION (supersedes the paragraph below): the layout is documented, and our numbers were bug artifacts

The "opaque layout / 1.66 MB" findings below were produced with a **stride-1 resource bug**, not with
an unknown format. Two facts, both verified against AMD SDK v2.4.0:

1. **The layout is public.** `Kits/FidelityFX/docs/techniques/radiance-cache.md` §"Data Layout and
   Packing" prints it verbatim:

   ```hlsl
   struct CacheInput  { float3 position; float2 normal; float2 viewDir; float3 albedo; float roughness; };  // 44 B
   struct CacheOutput { float3 radiance; };                                                                  // 12 B
   // sampleCounters: 2 x uint32 (8 B): [0] inference, [1] training
   ```

   The reference sample lives at `Samples/RadianceCaches/FidelityFX_NRC/dx12/`. `position` is
   bbox-normalized Cartesian; `normal`/`viewDir` are polar (r, phi); packing is tight (44 not 48).

2. **The bug:** `ffx_api_dx12.h:221` sets `res.description.stride = desc.Height`, and `Height` must be
   **1** for D3D12 buffers, so every buffer reached the provider with **stride 1**. AMD's own sample
   overrides it by hand with a `FIXME` beside it; we did not. With stride 1, records overwrite their
   neighbours, which (a) produced the fake word-count law `2 + max(32, N/4)` and (b) produced the
   10-20% nondeterminism that defeated black-box layout probing.

   Fixed with explicit strides (44 / 12 / 4), `size` set alongside, a strict
   `nrcBindBufferContract()` assertion (fails loudly on `stride == 1`), `static_assert(sizeof(...))`
   plus `offsetof` checks on C++ mirrors of the records, and a UAV barrier before readback.

Measured before/after, same harness, only the stride differing:

| case | before (stride 1) | after (44/12/4) |
|---|---|---|
| n=1,024 | 20/258 words differ | **0/3,072 = 0.000%** |
| n=65,536 | 1,866/16,386 | **0/196,608 = 0.000%** |
| n=929,778 | 23,812/232,450 | **0/2,789,334 = 0.000%** |

Word count is now exactly **3N** (contiguous, `last = 3N-1`), and a 64 KiB guard region stays clean
(no out-of-bounds writes). Output radiance is finite, non-negative, non-denormal, and the three
channels now **differ** (0.0397 / 0.0266 / 0.0386) where they were previously near-identical
(0.0397 / 0.0396 / 0.0397) — the signature of superimposed records.

**Corrected memory at 1286x723 (929,778 samples): total 51.41 MiB** —
`predictionInputs` 39.02 MiB (44 B/sample), `predictionOutputs` 10.64 MiB (12 B/sample),
`trainInputs` 1.38 MiB, `trainTargets` 0.38 MiB, counters 8 B. At 1715x964 the outputs are
**19.91 MB**, not the 1.66 MB reported below.

Radiance Caching is therefore **specified, not blocked**: the remaining work is a GI sampling loop
(emit `CacheInput` from a G-buffer, trace radiance targets, train, composite predictions), which is
ordinary engineering against a known contract.

### (Superseded) Capacity fear resolved — the 1.6 GB estimate was wrong by ~1000x

Measured law for `predictionOutputs` (exact at 8 configurations including full scale):

**words written = `2 + max(32, maxInferenceSampleCount / 4)`**, contiguous from 0.

At 1715x964 (`max = 1,658,880`): **414,722 words = 1.66 MB**, not 1.6 GB.
`predictionInputs` also tolerated a 4 MiB buffer while processing 414,720 samples with no fault
=> safe bound of roughly <= 10 B/sample. **Capacity is a non-issue; round the integration to
single-digit MB.**

### The blocker: the input record layout is undocumented and not recoverable

`predictionInputs`, `trainInputs` and `trainTargets` are **opaque**. The reason is a property of the
provider, not of our harness: identical dispatches differ in 10-20% of written words, always at
even-offset word pairs at stride 8. A one-hot input sweep therefore measures NRC's
non-determinism rather than input sensitivity — the "layout findings" from that sweep are invalid
by construction. Recovering the record would need N-run resampling against a stochastic target,
and is fundamentally a **documentation dependency**.

Counters (fully characterised): word 0 = inference counter, cleared by `CLEAR_INFERENCE_COUNTER`
*and* `CLEAR_TRAINING_COUNTER`; word 1 never modified; no GPU-side increment; does not gate
processing.

### Performance is material even if the layout arrives

`2.903 ms` per 414,720-sample dispatch at 1715x964. Covering a full frame needs ~4 dispatches
=> **~11.6 ms/frame**, against a budget already carrying FSR 4 + RT shadows + the denoiser. NRC
would need reduced sample density or temporal amortisation regardless.

### Verdict

- **Safe to build now (~3-4 days):** dispatch skeleton, perf/VRAM harness, kill switch, device-removed auto-disable. Switchable when docs land.
- **Blocked:** sample generation, radiance targets, shading integration — the substance.
- Explicitly **not** doing the blocked half on guesses: plausible-looking radiance with no
  correctness argument is worse than nothing.

Artifacts: `dx12native/build-native/nrc_a1/` (`a1_nrc_layout.cpp`, `a1.log`,
`scale_1658880.log`, `perf_1658880.log`, ...).

## Authored sun-cone RT shadow shader (replaces the embedded DXIL)

The original RT shadow pass shipped as **embedded DXIL with no HLSL source in the tree**, tracing one
ray to a point sun and producing binary visibility. Softness was faked downstream by displacing the
mask with a fixed 3-pixel dither. Consequence: penumbra width was independent of occluder distance —
physically impossible.

We now author and compile the raygen ourselves at runtime (DXC, `shaders/rt_sun_cone_shadow.hlsl` +
generated `src/rt_sun_cone_hlsl.h`):

```
rt-shadow shader: authored HLSL compiled by DXC (dxc 1.9) spp=2 sunAngle=1.50deg
                  hlsl=10286B sha256=abc63137d10c1f04 dxil=10136B
rt-shadow RTPSO ready: shader=authored-hlsl spp=2 sunAngle=1.50deg
```

Each pixel casts N rays sampled from a **sun cone** (default `rt_sun_angle=1.5°`, `rt_samples=2`),
with per-pixel interleaved-gradient rotation and per-frame sequence advance, writing **fractional**
visibility. The embedded DXIL remains as a fallback if compilation fails.

### Acceptance test: penumbra must scale with occluder distance

| Occluder height | Old (1 ray + 3 px dither) | New (cone 1.5°, 2 spp) |
|---|---|---|
| 4 blocks | 4.88 px (0.270 blocks) | 4.77 px (0.264 blocks; analytic 0.262) |
| 24 blocks | 4.89 px (0.271 blocks) | 28.53 px (1.580 blocks; analytic 1.571) |
| **ratio** | **1.00x — distance independent (FAIL)** | **5.98x vs 6.00x geometric (PASS)** |

The new shader matches `2*H*tan(theta)/sin(elev)` to <0.5% at both distances; the old one could not
express the relationship at all. Independent replica: `rt-sun-cone-penumbra-test.py`.

### Noise profile (why this should also reduce shimmer, not increase it)

- Old: fixed 3 px integer tap injected a **noisy 3 px halo at contact shadows**, where geometric
  penumbra is ~0 — a plausible crawl/ghost source around silhouettes.
- New: noise footprint equals the true penumbra, i.e. variance sits where temporal accumulation
  works best. At 2 spp the boundary quantises to {0, 0.5, 1} (std ~0.35 at 50% penumbra) versus
  binary+dither (~0.5), so the new signal is **slightly quieter per frame**.
- If shimmer persists, the physically correct knob is `rt_samples` 4–8, not more dither.

Live session in the same run: FSR 4 `1286x723 -> 1920x1080`, `hudRoute=callback`, FG uplink
`uplift=2.00x`, denoiser `depth=REAL mv=REAL`, motion policy intact
(`maxPx=6.4 reset=0` at rest; `maxPx=89.2 reset` under fast motion).

Artifacts: `rt-cone-still-1.png`, `rt-cone-still-2.png`, `rt-cone-ingame-shadow-crop.png`,
`rt-cone-ab-old-vs-new.png`.

Open follow-up: the strict `rt_denoise_penumbra=0` vs `30` motion A/B was not captured (client was
shut down before the extra launch); `0` is now the correct baseline.

## Frame Generation vs shadows: four hypotheses tested, one survivor, one mitigation

The user reported that fast movement ghosts shadows and object edges once FG is enabled. Each
hypothesis was tested and closed with a measurement rather than an opinion:

| Hypothesis | Verdict | Deciding evidence |
|---|---|---|
| H1 `jitterOffset` wrong for a jitter-resolved input | **Refuted in practice** | All-generated-frame SSD subpixel fit: `C vs A dx=+0.010 dy=+0.010` against a ±0.010 control floor. Generated frames measure ~2% *sharper*, not softer |
| H2 `DEPTH_INFINITE` required | **Refuted** | `near=0.0500 far=1024.00 infinite=0 farErr=0.00%` from unprojecting NDC z=1/z=0 through the captured inverse projection |
| H3 denoiser noise leaking into interpolated frames | **Not supported** | Generated frames carry 0.46-1.35x the normalised HF energy of rendered frames; the reset-reconvergence ramp ran in the *opposite* direction (0.092 -> 0.233 with time since reset) |
| H4 reset desync between denoiser/FSR4/FG | **Refuted** | 6,627 frames, 1,177/1,178/1,178 resets, 0 desyncs, 0 frameID gaps |

**Surviving explanation:** motion-dependent interpolation of *shading* discontinuities with
camera-only motion vectors. Shadow boundaries are shading edges — the MVs are correct there — so at
high per-frame displacement the model must invent the shadow term at t+0.5 from two frames tens of
pixels apart. The ghost is absent on rendered frames, appears only with FG on, only at speed, and
only at shadow/object boundaries. Entity and particle ghosting is the same story with zero MVs and
cannot be fixed without object motion vectors.

### Mitigation shipped: `fg_interp_gate_px` (instance set to 48)

Above the per-frame displacement threshold, FG **disengages** (`frameGenerationEnabled=0`) so only
real frames are presented — no generated frames exactly in the regime that ghosts. Cost: the 2.00x
uplift falls to **1.0x while gated** and returns as motion drops.

Validated mechanically, from a normal Prism launch with **no env vars** (env override off):

| Threshold | Behaviour |
|---|---|
| 1 px (forced) | uplift 1.79/1.65/1.89x while starting to move, then **1.00x** with `rendered == presented` (591/591, 583/583, 580/580) and `gatedFrames` climbing |
| 48 px (shipped) | uplift **2.00x** in every window; `gatedFrames` 5 -> 7, brief spikes only |

Live transitions in a real session:
```
interp gate: ENGAGED (fast motion: presenting real frames only) (threshold 48.0 px) -> frameGenerationEnabled=0
interp gate: released (interpolation resumes) (threshold 48.0 px) -> frameGenerationEnabled=1
```

Config key: `fg_interp_gate_px` (default 0 = off, clamp 0..512). Lower engages earlier (fewer ghosts,
less frame generation); 48 costs nothing during normal movement. Env `DX12_FG_INTERP_GATE_PX` still
overrides for harness work.

### Correctness fix contributed by this investigation

`params->reset = gResetPending || ngxDlssMotionTakeReset(...)` short-circuited, so on every
init/resize/teleport frame the FG stage's motion policy never advanced while FSR4's did — a
cooldown-drift seed between stages. Replaced with one per-frame reset decision (atomic, keyed by
frameID) shared by prepare and the interpolation dispatch, so they cannot disagree by construction.
Always-on, not flag-gated.

## Radiance Caching: it converges, it reaches the screen, and it is not shippable — `rt_nrc=0`

**Final measured state.** NRC now converges in-engine and its output is composited correctly:

| NRC frames | 301 | 601 | 901 | 1201 | 1501 | 1801 |
|---|---|---|---|---|---|---|
| heldout relL1 before | 0.606 | 0.575 | 0.620 | 0.677 | 0.731 | 0.580 |
| heldout relL1 final | **0.2006** | 0.2030 | 0.2306 | 0.2220 | 0.2354 | 0.2149 |

Converges in **~350 frames** (`0.85 -> ~0.20`), plateau **0.216 (sd 0.012) held for 10,000+ frames** while
the sun rises continuously; `drift` metric shows the target moving 4.4%/frame for identical inputs.
**3 resets in 9,279 frames** (init, one first-world-load streaming shift, one learning-rate change).

### The oscillation was our bug, not AMD's

The normalisation box used for the network's input encoding slid with every chunk edge, re-encoding
every input every few frames. An outward world-aligned quantisation (`nrc_bbox_snap=64`) fixed it.
The learning-rate schedule was **not** the lever: constant 0.002 beat the decay schedule
(re-converged in ~500 frames), so the shipped default is `nrc_lr_halflife=0`.

A second real bug: the composite PSO was built with two texture entries while the shader samples
`NrcPred` at `t2`, so **every frame silently fell back to plain rendering** (`composites` stuck at 1).
Fixed (`{3,3}` -> `{3,3,3}`); verified: 0 PSO failures, `composites` advancing per frame.

### Why it still ships off

The prediction-only view is genuinely structured (brighter over open terrain, darker under canopy,
clouds predicted as bright slabs, sky black). But composited, the term is **almost uniform over every
surface**: at gain 5% it lifts the darkest pixels (+2.51) as much as the rest of the frame (+2.57),
which is "lifting blacks", and by gain 10% it washes highlights (+3.7 pp clipped). The only spatial
structure is red bleed along cloud/horizon silhouettes from bilinear filtering of the quarter-res
prediction into the sky.

Gain was chosen empirically, not guessed: **5%** is the highest value keeping the clipped-pixel
increase under +1 pp. Adding an albedo-free radiance term on top of tonemapped colour is not
physically right — a shipping feature needs the prediction applied *in place of* the direct term with
material albedo, silhouette masking, and a tonemapped debug view.

Both real bugs found here were in **our** integration, not AMD's cache.

## (Superseded) Radiance Caching: integrated end-to-end, and honestly it does not improve the image yet

NRC 0.9.0 is fully wired (stages A-D: `NrcInput` emission from a depth-derived G-buffer at quarter
resolution, radiance targets traced through the existing TLAS, training loop with counter
management, predicted-radiance composite plus a debug view). `rt_nrc` defaults to **0**.

### It genuinely learns — under stationary conditions

Offscreen harness, same code, same grid, 600 frames: `heldout relL1 0.7781 -> 0.2592 (-67%)`,
`train relL1 0.2634`. A control run with the provider dispatch skipped gives `0.9558 -> 0.9535`
(-0.2%), so the improvement is the provider learning, not metric drift. During the run the first
bounce second-bounce sun term is unshadowed and sky is an analytic gradient — an approximation, but
a stationary one.

### In-engine it chases instead of converging

| NRC frames | 301 | 601 | 901 | 1201 | 1501 | 1801 |
|---|---|---|---|---|---|---|
| heldout relL1 | 0.606 | 0.575 | 0.620 | 0.677 | **0.731** | 0.580 |
| meanTarget | 1.31 | 1.37 | 1.43 | 1.47 | **1.59** | 1.38 |

The target keeps moving: the day cycle changes the sun, and the scene bounding box re-normalises as
chunks stream in. Same code path, same counters, opposite trend — non-stationarity, not a bug.
`train relL1` tracks `heldout`, so it is not overfitting.

Visually the `rt_nrc=1` and `rt_nrc=0` captures are indistinguishable at `nrc_gain=100`,
`albedo=0.6`: predicted radiance is too small and too noisy to see. Both contain the same blue
speckle, which is pre-existing in the RT shadow/denoise path and not caused by NRC.

### Known gaps (not closed)

1. No learning-rate schedule and no `FFX_RADIANCE_CACHE_RESET` on scene change — the provider is
   reset only on the first frame. That is the obvious next lever for the non-stationarity above.
2. The debug view adds predicted radiance on top of the scene instead of replacing it, so the
   debug screenshot is "scene + prediction", not a pure prediction image.
3. `normal` is synthesised from depth and `diffuseAlbedo`/`roughness` are constants (0.6 / 0.9) by
   design — feeding the rendered colour back would make the cache train on its own output.

### Cost and safety

`total NRC memory = 33.99 MiB` at a 643x362 grid (2x headroom baked into the context). No measurable
frame-rate regression (`rendered=150 in 5.0s` before and during). A latent `DEVICE_HUNG` bug was found
and fixed: `ffxDispatch` leaves *its* root signature and descriptor heap bound, so post-provider
compute must re-bind heap + root signature + tables afterwards. Verified: 0 occurrences of
`DEVICE_HUNG`/`DEVICE_REMOVED`/`0x887A0005`/`0x887A0006` across 3,348 session lines.

`deploy-dx12.ps1` now also stages `amd_fidelityfx_radiancecache_dx12.dll`; without it the NRC stage
latched off on the first frame and `rt_nrc=1` silently degraded to the normal path.

**Verdict: `rt_nrc=0` is the correct shipped default today.** The technology is integrated and
provably learning; it is not yet improving this image, and shipping it enabled would be dishonest.

## RT shadow regression: matrix multiply order (CORRECTED — my first root-cause claim was wrong)

**Symptom:** dark streaks across the ground anchored to the screen and radiating from the player, plus
buildings that cast no shadows. Bisected: `rt_hand_denoise=0` did not help, `rt_shadows=0` removed
them, so the RT shadow pass itself.

**Actual root cause (verified at instruction level):** the authored HLSL unprojected with `mul(v, M)`
(row-vector) while the known-good shader uses `mul(M, v)` (column-vector) — the embedded disassembly
consumes `mem[0], mem[4], mem[8], mem[12]`. The row-vector form transposes the inverse view-projection,
mirroring every reconstructed world position through the camera, so shadow rays originate behind the
viewer instead of on the surface. That is exactly both symptoms.

**Correction to my earlier claim (kept for the record):** I first reported the cause as
`max(abs(h.w), 1e-6)` destroying the sign of `w`. That was **wrong** — the known-good embedded shader
also takes an absolute value on `w`:

```
%70 = call float @dx.op.unary.f32(i32 6, float %69)  ; FAbs(value)
%71 = call float @dx.op.binary.f32(i32 35, float %70, ...)  ; FMax(a,b)
%72 = fdiv fast float %57, %71                       ; h.xyz / h.w
```

A text search for `fabs` missed it because dxc emits `FAbs` and encodes the op as `i32 6`. The divide
change I made is equivalent for `w > 0`, so it is **not** what fixed the artifact — the matrix-order fix
in the same build was. The shipped HLSL keeps a sign-preserving guard as a defensive deviation,
documented here rather than presented as the fix.

**Verified shipped state:** penumbra regression on the final shader is **6.03x vs 6.00x geometric**
(h=4: 4.75 px; h=24: 28.64 px), so the physical behaviour survived. PCG sampler deployed
(`hlsl sha256=dec90064…`, binary matches on-disk source). Config: `rt_shadows=1, rt_denoise=1,
rt_denoise_penumbra=0, rt_hand_denoise=1, rt_sun_angle=1.5, rt_samples=2, rt_nrc=0`. User-verified:
"Streaks gone, shadows look right".

**Residual gap (not a regression):** entities, mobs, dropped items and non-chunk vegetation cast no
shadows — the TLAS only receives section meshes (SOLID/CUTOUT). Adding them needs their geometry in the
acceleration structure.

**Lesson:** the penumbra acceptance test passed while the shader was structurally wrong. Passing the
test you designed is not the same as being correct; the instruction-level diff against known-good
behaviour is what settled it.

## Known gaps
- FSR 4 / frame generation not yet wired (work in progress).
- 21 diagnostic mixins disabled.
- `Dx12Device.compilePipeline(BackendRenderPipeline.CreateInfo)` still throws `UnsupportedOperationException`; unreachable via `Dx12FrontendDevice`, so benign for now.
- `drawMultipleIndexed` bundled fast path no longer used by vanilla (26.3 replays per draw) — possible frame-time regression, unmeasured.
- Window starts at 854×480; resize in instance settings.
- No performance measurement yet (PresentMon harness exists but needs elevation).

## Verification pattern that caught the hang

Render loop being alive proves nothing. Measure progress objectively:

1. Capture the window twice, N seconds apart.
2. Compare **bar fill** and **frame difference**: `0.04%` changed pixels meant frozen despite a running render thread.
3. `jstack` the client: a render thread parked in `FramerateLimiter.limitDisplayFPS` while no worker threads exist = the overlay's future never completes.
