# STATUS — Minecraft 26.4 on DirectX 12

> **HISTORICAL - superseded by docs/STATUS.md.** Snapshot of the pre-Rust C++ renderer, 2026-12-09; kept as evidence, not current.

Last verified: 2026-12-09 21:30 local (evening program - see section 8). Client `Minecraft* 26.4`, DX12 backend, FSR 4 + RT shadows.
This revision **re-verified the three reported "26.4 regressions" against measurements** and fixed
what was actually broken in the backend. Two of the three turned out to be measurement artifacts of
the **title screen**; the evidence is recorded below so nobody has to re-derive it.

> **2026-12-09 evening — repo self-sufficiency + baseline triage** (see
> `docs/archive/TRIAGE-2026-12-09-EVENING.md`): the repo now builds and runs from its own layout; the triage
> matrix reproduces the post-TLAS-fix baseline (raw mask 0.696 at t-09000, fps 119.2–119.9, all mask
> deltas ≤0.6%). Sections below describe the state before that pass where they differ.

> **2026-12-09 17:0x — water + shadow fixes (this pass).** Two rendering-correctness bugs were found
> and fixed after this status was written; see §6 and §7 at the end. Profile is now
> `rt_samples=4, rt_sun_angle=0.267` (the physical solar radius; P0 reconciliation).

## Version tuple

| Component | Version |
|---|---|
| Minecraft | **26.4** |
| Fabric Loader | **0.20.1** |
| Fabric API | **0.169.2+26.4** |
| Loom | **1.19.7** |
| Mappings | none (26.4 is non-obfuscated) |
| Native | `dx12native/out/dx12_mc.dll` (rebuilt 2026-12-09 16:1x, vcvarsall x64 + CMake/Ninja) |

## Delivered profile (`gl4dx12.properties`)

```
render_scale=67   hud_native=1   rt_shadows=1   rt_samples=2
rt_denoise=1      rt_hand_denoise=1             amd_fg=0
fg_interp_gate_px=0                              rt_nrc=0
```

`options.txt` is the user's own (`maxFps:120`, `enableVsync:true`, `renderDistance:16`).

---

## 1. Camera motion vectors — NOT degraded; the report measured the title screen

**Claim:** "on 26.4 the capture falls back to synthesised data".

**Verdict: false for the world; the reported log line can only be produced outside a world.**

Evidence:

| Fact | Evidence |
|---|---|
| `captureWorldDepth()` is called **only** from the `LevelRenderer.render` hook inside `GameRenderer.renderLevel` | `GameRendererShaderPackMixin.dx12_runShaderPack` (identical in the 26.3 project) |
| At the title screen `minecraft.level == null`, `renderLevel` never runs, no world depth exists, so FSR 4 gets depth-only + synthetic MV. This is by design and identical on 26.3. | same hook in `dx12port-loom/.../GameRendererShaderPackMixin.java` |
| The reported line (`#2400`, `t=43047ms`, `REAL main-target depth ... SYNTHESISED`) comes from exactly such a **menu** session: that log's own Java side says `pipeline=minecraft:pipeline/panorama` and no `rt-shadow`/`rt-hand` line exists for it | `dll-diag.log` run at 16:01, `latest.log` 16:02–16:03 |
| In-world the capture is real, on the same DLL: `[dx12-fsr] blit-path dispatch ok ... inputs=captured depth(MV-compute copy, R32_FLOAT 1286x723) + camera MV (R16G16_FLOAT 1286x723), jitter=(...)` | in-world runs 16:20–16:27 (sweep), 15:5x earlier sessions |
| The hand denoiser and the FSR denoiser both see the real capture: `rt-hand: first dispatch ok (... depth=REAL mv=REAL(R16G16F) ...)`, `rt-denoise: first dispatch ok ... depth+MVs REAL (FSR4 capture)` | every in-world run |
| Camera-motion metric tracks the player (maxPx 15.6 while holding W, 0.4 standing still) — proof the matrices sent to the MV compute shader are the real per-frame camera matrices | `rt-motion: maxPx=... src=capture` |

The 26.4 `LevelRenderer.render` descriptor change (`(GraphicsResourceAllocator, boolean,
CameraRenderState, GpuBufferSlice, boolean)` — two booleans + `Vector4f` gone) is correct: with
`defaultRequire: 1` a wrong descriptor would throw `InvalidInjectionException`, and the RT chain that
lives in the same handler runs in-world.

**What the user should see:** in a world the blit log says `+ camera MV (R16G16_FLOAT <w>x<h>)`.
At the title screen it necessarily says `SYNTHESISED zero motion vectors` (no world depth exists);
that is not a regression.

## 2. Frame rate — 60 fps was the vanilla title-screen cap, not a 26.4 limit

**Claim:** "~60 fps, was ~119".

**Verdict: the 60 fps measurement was taken at the title screen, where vanilla 26.4 hard-caps the
framerate at 60. In-world the client runs at ~113–120 fps (the user's `maxFps:120` ceiling).**

Vanilla proof (`javap -c` on `.gradle/caches/fabric-loom/26.4/minecraft-CLIENT-only.jar`):

```
com.mojang.blaze3d.platform.FramerateLimitTracker.getFramerateLimit():
  tableswitch(FramerateThrottleReason)   NONE=config, WINDOW_ICONIFIED=10, SHORT_AFK=10,
                                         LONG_AFK=min(config,30), OUT_OF_LEVEL_MENU=60
getThrottleReason(): level == null && (screen != null || overlay != null) -> OUT_OF_LEVEL_MENU
```
26.3 ships the same tracker with the same 60 limit, so the title screen was 60 fps there too.

Measured (FSR dispatch cadence, 600 frames per sample, in-world unless noted):

| Config | in-world fps |
|---|---|
| title screen, any config | **60.0** (600 frames / 10.01 s) |
| `render_scale=67, hud_native=1, rt_shadows=1, rt_denoise=1, rt_hand_denoise=1` | 112.7, 119.4, 119.5, 118.1 |
| `rt_shadows=0` | 119.4, 119.4, 119.5, 119.6, 119.6 |
| `rt_denoise=0` | 113.2, 117.4, 117.7, 119.6 |
| `rt_hand_denoise=0` | 117.7, 114.0, 117.6, 117.1, 118.2 |
| `render_scale=100` | 113.4, 107.3, 117.4 |
| `hud_native=0` | 117.0, 117.6, 110.8, 119.6 |

Interpretation: every configuration lands on 113–120 fps, i.e. **on the 120 fps limiter**, not on a
GPU cost cliff (67 % vs 100 % render scale differs by <5 %). The RT stack costs a few fps at most.
The 26.3 figure "119.6" was the **frame-generation-presented** rate (`rendered=300 presented=600 in
5.0 s`, uplift 2.00x) — a different quantity from a rendered rate, so "60 vs 119" compared a
title-screen rendered rate with an in-world presented rate.

## 3. The optional pipelines that fail PSO creation

**Claim:** five pipelines fail. **Measured: exactly three**, stable across every run
(`latest.log`, all rotated logs today): `blit_depth_bounds`, `oit_composite`,
`oit_depth_bounds_cull`.

Root cause (bisected with a PSO-field probe because the D3D12 SDK debug layer is not installed —
`C:\Windows\System32\d3d12SDKLayers.dll` is absent, so `InfoQueue` returns nothing):

```
createGraphicsPipeline FAILED variant=withDepth hr=0x80070057 (E_INVALIDARG)
  probe dsv=unknown      -> fail
  probe numRT=0          -> fail
  probe rtv=rgba8        -> fail
  probe depthWrite=zero  -> fail
  probe depthFunc=always -> fail
  probe cull=none        -> fail
  probe sample=default   -> fail
  probe no-inputlayout   -> fail
  probe no-ps            -> OK          <-- only removing the PIXEL SHADER succeeds
  probe no-vs            -> fail
```

So `CreateGraphicsPipelineState` rejects the **pixel shader bytecode**; formats (including the
`R32G32B32A32_FLOAT` target these three use), depth state, blend, cull, sample state, empty input
layout and the vertex shader are all accepted. The three shaders are the only ones in 26.4 that read
`gl_FragCoord` (SV_Position as a PS input) — the other 192 compiled pipelines do not.

**Decision: skip them cleanly.** They are optional 26.4 depth-bounds/OIT effects; D3D12 has no
depth-bounds test, and the frontend already treats `handle == 0` as "do not draw". What changed:

* one `WARN` per pipeline per session (was: an `ERROR` per creation attempt) that names the pipeline
  and prints the PSO inputs, e.g.
  `minecraft:pipeline/oit_composite COMPILE FAILED (native) — skipped for the rest of this session
  (non-fatal): topology=TRIANGLES colors=[RGBA8_UNORM/mask=15/blend] depth=ALWAYS_PASS/write=true
  cull=true flipY=false`
* the invalid pipeline object is still cached (so it is not recompiled every frame), and the cache is
  cleared on resource reload, which retries automatically;
* native side: no longer builds an invalid `DSVFormat=UNKNOWN + NumRenderTargets=0` PSO variant for
  depth-only pipelines, disables blending on non-blendable formats (integer / 32-bit-float RTVs),
  and logs one line naming the failing variant + HRESULT instead of dumping every PSO field for
  every pipeline (the per-pipeline HLSL dump is now printed only on failure).

## 4. HUD (`hud_native=1`)

With FG off the HUD never goes through a present callback; it is composited by the blit:

```
[dx12-hud] composite ok #<n>: hud=1920x1080 backbuf=1920x1080 world=fsr4 blend=premult-alpha
[dx12-hud] gui-target=1920x1080 main-target=1286x723 window=1920x1080 frames=<n>
```

The GUI is rendered at native 1920x1080 into its own target and composited **after** FSR, so it is
1:1 in motion and cannot ghost. The 26.3→26.4 port kept `Dx12HudTarget`/`GuiRendererHudTargetMixin`
unchanged and the composite counter advances every frame, so the present-callback path is *not* used
(FG off) and does not need to be. `hud_native` is load-time (config read at startup, applied per
frame by `Dx12HudTarget.isEnabled()`), not hot-swappable without a restart.

## 5. Frame Generation — still off, reproduces the cold-start hang

Reproduced twice more today (16:28 and the 15:5x session) with `amd_fg=1`, `hud_native=1`:

```
[dx12-fg] FI swapchain created in 89.7 ms  (ForHwnd, own=1, bbCount=4)
[dx12-fg] context created in 178.8 ms
[dx12-fg] configure #1 interp=0 -> OK
[dx12-fg] presentCallback #1 frameID=1 gen=0 ... route ARMED
[dx12-fg] configure #2 interp=1 -> OK
[dx12-fg] interpolation dispatch #1 frameID=2 reset=1 -> OK
[dx12-fg] configure #3 interp=1 -> OK
[dx12-fg] presentCallback #2 frameID=2 gen=1 cmd=... <-- log stops here, process frozen
```

Precise failure point: the **first generated frame's present**. Everything before it works
(wrap-not-attempted → ForHwnd swapchain, context, HUD shadow ring, configure, prepare, interpolation
dispatch). Our `presentCallback` does not wait on anything (`deviceWaitIdle`/fence waits are absent
from the callback path), so a CPU deadlock inside our code is unlikely; the freeze is in the
generated-frame present on the FI swapchain. Removing the callback is not a workaround: the FI
swapchain only hands the "copy this frame" duty to the app when a callback is registered, so with
`hud_native=0` (no callback) a generated frame presents no image at all.

Net: **`amd_fg=0` stays the delivered setting.** FG itself is implemented and was verified working
on 26.3 (`uplift=2.00x`); on the 26.4 stack the cold-start hang is a hard freeze with no crash
report, so it is not shipped enabled. Do not enable it without a debugger attached.

---

## Backend fixes made in this pass (all in the 26.4 project + `dx12native`)

| # | Fix | Why |
|---|---|---|
| 1 | `Dx12CommandEncoderBackend.runPendingCallbacks()` — copy the queue before clearing it (3 call sites) | `List<Runnable> run = pendingCallbacks; pendingCallbacks.clear();` emptied the list it then iterated, so **every** `copyTextureToBuffer` callback was dropped. Vanilla's `Screenshot` writes its PNG in that callback → F2 never completed. Exceptions in a callback are now contained. |
| 2 | `Dx12RenderPassBackend.pushDescriptors()` — reuse six scratch arrays instead of allocating them per draw | ~7k draws/frame in-world → ~42k arrays/frame of young-gen garbage (audit §2.1). |
| 3 | `dx12PushDescriptors(ctx, count, ...)` — explicit binding count; JNI no longer infers it from `GetArrayLength` | Required by (2): the arrays are now capacity-sized, and the old native code would have walked stale entries (it crashed GUI init until this was added — worth remembering). |
| 4 | Native PSO: skip the `withoutDepth` variant when `NumRenderTargets == 0`; disable blend on non-blendable RTV formats; one-line failure log; per-pipeline HLSL dump only on failure | See §3. |
| 5 | Java: one `WARN` per failing pipeline with the PSO description | See §3. |

Not changed: the `setUniform(int,Object)` hot path was **already** fixed in the 26.4 port (it uses
the cached `uniformNamesByBinding()` table, so audit §2.2 does not apply here).

## Verification log lines (delivered build, in world)

```
[dx12-fsr] blit-path dispatch ok #N: src=1286x723 out=1920x1080
           inputs=captured depth(MV-compute copy, R32_FLOAT 1286x723) + camera MV (R16G16_FLOAT 1286x723), jitter=(...)
[dx12-hud] composite ok #N: hud=1920x1080 backbuf=1920x1080 world=fsr4 blend=premult-alpha
[rt-shadow] first dispatch: 1286x723 ... shader=authored spp=2 sunAngle=1.50deg
[rt-hand] first dispatch ok (1286x723, depth=REAL mv=REAL(R16G16F) history=R16F x2 ...)
[rt-denoise] first dispatch ok (... depth+MVs REAL (FSR4 capture) ...)
```

## Known gaps

* `blit_depth_bounds`, `oit_composite`, `oit_depth_bounds_cull`: skipped (see §3). Default rendering,
  RT shadows and FSR are unaffected.
* Frame Generation: off, cold-start hang documented in §5.
* `KonkreteRenderUtilsMixin` is `@Pseudo` and skipped when FancyMenu/Konkrete are absent.

---

## 6. Water was sampling the block atlas — `WaterMaskSampler` never reached the backend

**Symptom:** translucent terrain (water) was wrong: the water discard test compared the fragment
depth against *block-atlas texels*, so the water surface was randomly discarded / seabed showed
through.

**Root cause (two layers).**

1. `minecraft:pipeline/terrain_translucent_improved_fog` is built **twice** by 26.4, with and without
   `CHECK_WATER_MASK` (`RenderPipelines.TerrainParameters.checkWaterMask`), under the *same*
   location. `Dx12PipelineSources` kept one `RenderPipeline` per **name**, and the compiled-pipeline
   cache was keyed by `RenderPipeline` only, so one CreateInfo's binding table (9 entries, no
   `WaterMaskSampler`) was reused for the other variant (10 entries, `WaterMaskSampler` at binding
   9). `FrontendRenderPass` then handed index 9 to `backend.setUniform(int)`, which was out of
   range and **silently dropped** it; and because the compiled shaders had been built from the
   *water-mask* variant, `buildBindings()` still declared `WaterMaskSampler`, so `pushDescriptors`
   substituted `Sampler0` (the block atlas) and warned once.
2. The substitution itself was the visible corruption: any live texture is not a neutral stand-in
   for a depth mask.

**Evidence (before):** `[dx12-java] setUniform(9) out of range for
minecraft:pipeline/terrain_translucent_improved_fog (9 uniforms); ignored` ×217 per session, plus
`sampler 'WaterMaskSampler' declared by the pipeline but not bound by vanilla; substituting a
neutral binding`.

**Fix.**

* `PipelineBuilderCaptureMixin` now also records the *exact* `CreateInfo` (injected at `RETURN`) in
  `Dx12PipelineSources`, and `Dx12Device.compilePipeline(CreateInfo)` resolves sources by that
  identity first. Each variant is compiled from its own shaders.
* New `Dx12Device.PipelineVariantKey(RenderPipeline, List<String> uniformNames)` cache: one native
  PSO per (pipeline, binding table). Two variants of the same location no longer collapse.
* `Dx12CompiledRenderPipeline.mergeUniformNames()` keeps the union of tables as a defensive measure
  (it is what proved the 9→10 growth in the log).
* `Dx12RenderPassBackend.pushDescriptors()` no longer substitutes the atlas for a **required**
  sampler. Only a documented optional-sampler allowlist (`DepthBoundsSampler` and the OIT
  coefficients samplers, whose effects are skipped on D3D12 anyway) may fall back; a missing
  required sampler logs an ERROR once and **skips that draw** instead of sampling the wrong texture.
* `setUniform(int)` logs once per (pipeline, index) when an index cannot be resolved, printing the
  known table instead of dropping silently.

**Evidence (after):**

```
[dx12-java] uniform table minecraft:pipeline/terrain_translucent_improved_fog (9 entries, CreateInfo binding max 8): [..., Sampler0]
[dx12-java] uniform table minecraft:pipeline/terrain_translucent_improved_fog (10 entries, CreateInfo binding max 9): [..., Sampler0, WaterMaskSampler]
[dx12-java] WaterMaskSampler RESOLVED index=9 pipeline=minecraft:pipeline/terrain_translucent_improved_fog
            -> bound view=0x... fmt=R32_FLOAT 1286x723 (water mask from LevelTargetBundle.waterMask)
```

0 × `unresolvable`, 0 × `REQUIRED sampler` in the delivered session.

## 7. Shadows — P0: the cone and the denoiser disagreed by 5.6x

**Measured, not guessed.** `Dx12Native.dx12RtMaskStats` (new, one-shot, blocking readback) reports
the raw RT mask, the hand-denoised mask and the FSR Ray Regeneration output of the same frame:

| stage | mean | shadowed(0) | lit(1) | penumbra (0<v<1) |
|---|---|---|---|---|
| raw RT mask, sun cone **1.5°** | 0.509 | 32.2% | 40.9% | **26.9%** |
| hand-denoised | 0.509 | 17.5% | 38.7% | 43.7% |
| FSR RR denoised | 0.514 | 15.6% | 1.0% | **83.5%** |
| raw RT mask, sun cone **0.267°** | 0.392 | 60.0% | 38.4% | **1.7%** |
| hand-denoised | 0.392 | 59.3% | 37.6% | 3.1% |
| FSR RR denoised | 0.392 | 57.7% | 0.8% | 41.5% |

Both legs are from **one session, one pose, one sun**, seconds apart (live `rt_sun_angle` change;
the native side rebuilds the RTPSO and retires the old state object for 8 frames).

Reading: the mask does reach the composite (mean ≈ 0.5, real shadow structure, exact zeros), so the
raygen inputs are fine. What was wrong is the **scale**: the raygen integrated a 1.5° cone while the
denoiser's contract was told the sun radius is 0.267° (`fsr_ray_regeneration.h:66`, 0.00465 rad).
The mask therefore carried a penumbra 5.6x too wide, and the denoiser spread it further — 83.5% of
the image ended up neither lit nor shadowed, which reads as "no shadow / mush". With the cone at the
physical 0.267°, the raw penumbra fraction drops 16x (26.9% → 1.7%) and the denoised image keeps
41.5% — i.e. the denoiser is now the only source of softness instead of doubling an already-wrong
one.

**Fix:** `rt_sun_angle` default 1.5 → **0.267** (`Dx12Config`), matching the denoiser's 0.00465 rad
by construction. `sendSunConeConfig()` logs the ratio every session
(`sun cone: rt_sun_angle=0.2670deg ... denoiser angularRadius=0.0047rad=0.2664deg -> ratio=1.00`).
`rt-sun-cone-penumbra-test.py` remains the numeric harness (penumbra must still scale with occluder
distance, now ~5.6x narrower).

Diagnostics added (all inert unless triggered):
* `Dx12Native.dx12RtMaskStats(tex, tag)` — min/mean/max + shadowed/lit/penumbra fractions, writes
  `<workspace>\rt-shadow-mask.pgm`; accepts RGBA16_FLOAT and R16_FLOAT.
* live `rt_sun_angle` / `rt_samples` polling via `rt_sun_cone_live=1` in `gl4dx12.properties`
  (diagnostics only; the RTPSO is rebuilt at a frame boundary and the previous one is retired for
  8 frames before release).

---

## 8. 2026-12-09 evening - swarm program: validation, Java audit, G-buffer, Frame Generation

All numbers below are from the merged repo build (`main` @ `e272e2c`); native DLL
`4b8b7b94d4e0971e`, mod jar content hash `ec59f951613b2b1a`, harness baseline
`bench/baseline-matrix.jsonl` refreshed on that build (9 rows). The old `gbuffer` key is gone from the
shipped profile - the G-buffer is automatic inside `rt_denoise=1` only, so the shipped configuration
builds no G-buffer (the old `gbuffer=0` behaviour by construction). Everything else in the shipped
profile is unchanged: render_scale=67 hud_native=1 rt_shadows=1 rt_samples=4 rt_sun_angle=0.267
rt_denoise=0 rt_hand_denoise=1 amd_fg=0 rt_nrc=0 dx12_bench=0.

### 8.1 Repo self-sufficiency
Every script now derives its paths from this checkout (`scripts/common.ps1`: parameter > env >
repo-relative default > legacy layout > error); `build-native-26.4.ps1`, `deploy-dx12-26.4.ps1`,
`bench.ps1` and the new `check.ps1` work from the repo layout alone. Native diagnostics resolve
`$DX12_WORKSPACE` (scripts set it to the repo root) so `dll-diag.log`/`dll-diag-validation.log` land
beside the code, not in a hardcoded author path. `scripts/check.ps1` = build + matrix vs committed
baseline + no-regression log grep, non-zero on any failure: **PASS** on the merged build.

### 8.2 Validation violations (S1, `docs/archive/S1-VALIDATION-2026-12-09.md`)
Debug-layer inventory at the same profile/duration: unique messages **7 -> 4**, ERROR **9 -> 3**,
WARNING **8050 -> 3432**, CORRUPTION **0**.

| ID | reference section 9 | this pass | reading |
|---|---|---|---|
| ERROR 690 (PSO root sig vs PS SRV) | 1+2=3 | **0** | fixed: DXBC reflection extends the root-signature SRV/UAV ranges AND `pushDescriptors` writes the matching NULL descriptors at the table tail, in lockstep |
| ERROR 538 (RTV state 0xC0 at draw) | 3 | **0** | fixed: one global frame RTV/DSV heap + global counter reset by every `beginCommandList`; the game context interleaves with 20+ transient contexts, so a transient reset overwrote descriptors an open list had cached (blur/0,2,4 drew into a COMMON target). Per-context lazy RTV (16384) / DSV (4096) heaps + per-context counters |
| WARNING 1328 (buffer UAV initial state) | 1,482 | **1** | both listed BLAS/TLAS scratch sites now COMMON; the residual is the pre-existing startup buffer created outside our `createBuffer` paths (identical first occurrence in the reference), documented not claimed fixed |
| ERROR 646 / 1161 | 2 / 1 | 2 / 1 | unchanged: provider-internal ClearUAV, startup SBT residual (backlog items 4/5) |
| WARNING 820 | 6,568 | 3,430 | unchanged advisory class (section 4.1 residual) |

The merged-build regression check found one defect in the 538 fix, fixed in this revision: the reset site
still zeroed the old globals instead of the new per-context counters, so a context leaked RTV/DSV slots
until `frameDsvFor: dsv heap exhausted` (~9 s in-world). The lead's acceptance run caught it (`e272e2c`);
after the fix the 9-row matrix runs clean.

### 8.3 Java audit (S2)
Verified already fixed (no re-fix): 2.1 pushDescriptors scratch arrays, 2.3 copyTextureToBuffer callbacks
(26.4's `CommandEncoderBackend.copyTextureToBuffer` has no Runnable param at all), 2.2 setUniform hot path
(cached `uniformNamesByBinding()`). Fixed with counters: RtScene packed-face contract
(`vertexCount = remaining()/stride` time bomb -> explicit `packedBytes` + shared placeholder index;
0 direct ByteBuffers/session, was ~1.5 k), dead staging-pool/UBO-ring machinery deleted (clean negative:
`avgBlocksPerSubmit=1.01`, one 512 KiB block per submit), per-draw diag clock 1 per 256 calls
(`clockReads=19593` of `diagCalls=5015808`), exit watchdog no longer walks all thread stacks every 5 s,
2.7 caches now match their thread-safety comment, 2.8 present-path FSR fallback **0 calls** (was every
frame; the real path is the blit-path FSR dispatch, unchanged). Still open (reported, not fixed): 2.9
async-timeout latch, 2.10 dead parallel-bundle subsystem + 8 threads, 2.17 P38 lightmap handle.

### 8.4 G-buffer / Ray Regeneration contract (S3, `docs/archive/G-BUFFER-2026-12-09.md`)
The all-zero radiance was a real descriptor bug: the P2 prepare/resolve wrote UAV views at descriptor-table
offsets 0/1 while the UAV range starts at `kGbUavBase=5`, clobbering the t0/t1 SRVs and leaving u0/u1
uninitialised. Two-line fix -> radiance ring **meanRaw 0.699/0.716, meanDen 0.667/0.679, coverage
50.6%/52.2%**, "denoiser preserves radiance scale"; `denoise-on` resolved **0.6464** vs raw 0.695
(was 0.083-0.114 under the legacy contract). Under the shipped profile `gbuffer=1` vs `0` moved nothing
measurable (raw <=0.0078, image 0.0006), so the user switch was deleted and the path is automatic inside
`rt_denoise=1`; a falling-edge stale-guide leak (rt_denoise 1->0 left guides enabled) was fixed in the same
pass. **`rt_denoise=0` remains the shipped decision** - this is now an owner decision, not a technical
impossibility.

### 8.5 Frame Generation (S4, `docs/FRAMEGEN-26.4-COLDSTART-FIX.md`)
Root cause: `logLiveSwapchainIndex()` - a pure diagnostic added after the 26.3 verification - called the
FFX FrameInterpolationSwapchain's `GetBuffer()` **from inside FFX's present callback**; on a generated
frame it never returns (present thread 100% CPU, GPU idle, no TDR). Not a 26.4 driver regression. The probe
is removed and the rule is encoded in a comment (never re-enter the swapchain/FG context inside the present
callback). Client-free probe: freeze -> **3/3 PASS** (180 rendered / 180 generated / 360 presented, uplift
2.00x). 26.4 client `amd_fg=1+hud_native=1`, ~140 s in world: `rendered=597 presented=1194 in 5.0s
(119.2/s vs 238.5/s, uplift=2.00x, prepareFail=0)`, `presentCallback copies==hudDraws==presents`,
`fails=0`, HUD hearts/hotbar 0.00 % mismatch on generated frames, no freeze/TDR/crash. **`amd_fg=0`
remains the shipped default.**

### 8.6 Harness notes (do not re-derive)
* Same-session raw-mask determinism is the documented noise floor: duplicate `t-09000` max per-sample
  delta raw 0.021 (the harness prints NON-DETERMINISTIC at its 2e-3 gate; row means agree to ~0.0005).
  Effects >0.1 are safe; narrow A/Bs need more samples or a fixed sample seed.
* The RT scene census (`sections=/built=/tris=`) varies between launches (chunk-upload timing:
  1,280,926 vs 1,481,548 vs 2,420,450 tris at the same pose) while the mask mean is stable; it is not a
  stable cross-launch metric and should not be gated.
* Harness captures are written vertically flipped for every run, including the committed baseline PNGs -
  a pre-existing harness artifact, not a renderer issue (means/statistics unaffected).
* The literal `WaterMaskSampler RESOLVED ... fmt=R32_FLOAT` line quoted in earlier sections of this
  document is from the pre-26.4 delivered build and does not exist in the current tree. The current water
  evidence is the 10-entry `terrain_translucent_improved_fog` uniform table containing `WaterMaskSampler`,
  zero `setUniform ... out of range`, zero required-sampler substitutions, on a water-visible shore pose
  (`bench/scenarios/water-pose.json`).
### 8.7 Measurement stream (S5, `docs/archive/MEASURE-S5-2026-12-09.md`)
Pinned payload: native DLL 4b8b7b94 (the merged build), jar content id ec59f951.
* **Soak PASS (with stated shortfall):** 80 rows, in-world 419.8 s (7.0 min - window-bounded, not the
  10 min target), 4 poses ~300 blocks apart. fps mean 119.50 (min 118.83, max 119.99, stdev 0.267;
  GPU 3D util 15-27 % - the 120 fps limiter, not the GPU). Per-process VRAM 836 MB first / 1046 MB last /
  peak 1062 MB of a 15.06 GiB budget, tail-120 s mean 925.8 vs previous 1003.7 (-77.9 MB), late slope
  +1.23 MB/min; working set 3136.8 MB peak, late slope +4.69 MB/min. TLAS/BLAS census grows while the
  regions first generate (754k -> 2,514k tris) then is identical at rest (sections=2664 built=2664);
  tlasFail=0 on every line; 0 DEVICE_REMOVED/HUNG, 0 crash reports. No leak pattern.
* **Render distance = clean negative:** the 26.4 client ignores `options.txt` renderDistance (file read
  back 8 while the client logs "Changing view distance to 16, from 10"); all four launch legs produced
  identical draws/frame and RT census. The four equal fps rows are not a curve. Settlement: in-process
  harness override or an in-game readback of `options.renderDistance`, then re-run.
* **Exposure A/B vs non-DX12 = attempted, partial (honest).** With the mod removed the 26.4 client selects **Vulkan** (`Using graphics backend Vulkan ... 26.11.2`), not OpenGL; one Vulkan in-world frame was captured (docs/evidence/exposure-vulkan-presented.png) but a pose-matched second capture was blocked by Prism/26.4 quick-play leaving the client on the title screen. Scene-invariant metrics (identical yaw/pitch/time, fixed 1280x720 HUD): HUD composite identical (hotbar 1.001, all-HUD 0.988) and DX12 sky clipped higher (1.000 vs 0.981 Vulkan) -> no evidence that DX12 is systematically darker; full-frame ratio not claimed (pose translation, correlation 0.27). Evidence: docs/evidence/exposure-*.png + s5-exposure-invariants.json, docs/archive/MEASURE-S5-2026-12-09.md section 3.
  method + FSR-67%-vs-OpenGL-100% caveat are documented for one ~6 min window.
* Environment facts for future automation: vanilla 26.4 AFK throttle (`inactivityFpsLimit:"afk"` is 30 fps
  after >1 min idle, tooltip-confirmed in the 26.4 jar - long legs must set "minimized"), and Prism writes
  forward-slash command lines (javaw PID matching must normalise separators).
---

## 9. All AMD Redstone features enabled (owner decision, 2026-12-09 late)

The shipped profile is now **all-Redstone-on** - the four AMD FSR features plus our hand denoiser:

```
render_scale=67  hud_native=1  rt_shadows=1  rt_samples=4  rt_sun_angle=0.267
rt_denoise=1     rt_hand_denoise=1  amd_fg=1  rt_nrc=1  dx12_bench=0
```

Full write-up and per-feature evidence: `docs/ALL-REDSTONE-ON-2026-12-09.md`.

* **Activation proven per feature** in `dll-diag.log`: Ray Regeneration
  `rt-denoise ok #N ... signal=direct-diffuse`; Frame Generation
  `[dx12-fg] stats: ... uplift=2.00x prepareFail=0` and
  `presentCallback stats: ... copies==hudDraws==presents fails=0`; Radiance Caching
  `[dx12-nrc-gi] metric ... / gi ...`; HUD `composite ok #1` then
  `composite skipped in blit: HUD is composited after FG interpolation (route=callback)`.
* **Cost** (9-row matrix, AFK throttle controlled): all-on fps **69.0-80.4 (mean ~74.3)** vs **119.5**
  all-off. Attribution: Ray Regeneration alone and Frame Generation alone are individually free
  (~119.5); the RR+FG pair costs ~31% (~82.7) - an **open performance item** (likely FFX denoiser vs
  FI-swapchain queue serialization in the present path); NRC adds ~10% more.
* **NRC image effect:** its composite lifts blacks additively: capture mean +4.3% at t-09000, +14.0% at
  t-12000, the other rows within +-1.1% - accepted as part of the all-on decision, not a regression
  against the new baseline.
* **Gate:** `scripts/check.ps1` now also asserts RR/FG/NRC liveness lines and passes against the
  re-recorded all-on baseline; its fps tolerance is 10% for this profile because the FG present path
  widens run-to-run fps spread to ~9% (masks stay at 10%).
* **Harness:** `scripts/bench.ps1` forces `inactivityFpsLimit:"minimized"` during runs and restores
  the player's value - vanilla 26.4's AFK throttle otherwise caps long runs at 30 rendered / 60 presented
  once Frame Generation doubles the present rate.
* **Environment:** the live instance keeps `inactivityFpsLimit:"minimized"` for the demo (original value
  was `"afk"`); revert if the power-saving behaviour is preferred.
* **Baseline:** `bench/baseline-matrix.jsonl` re-recorded on the all-on build (9 rows, fps 68.99-80.44,
  raw mask 0.400-1.000, resolved mask 0.390-0.983).* **Visual artifact of the all-on profile (corrected 2026-12-09 late):** the no-material sky is NOT grained
  by Ray Regeneration. A single-session probe (`bench/scenarios/sky-guard.json`) measures deep-sky
  mean|diff| 1.1e-5 between RR-off and RR-on (cloud-free corner); a sky guard was added to make that a
  contract - the resolve kernel writes visibility 1 where the G-buffer linear depth is the 0 sky sentinel
  (`dll-diag`: `rt-denoise: gb-resolve first dispatch ... skyGuard=linearDepth0->v=1`). The visible grain
  is in **cloud pixels** (clouds have depth, so RR denoises them: HF metric 0.0094 -> 0.019), and
  **NRC darkens the sky** by 2.9% at 09:00 and 7-8% at 12:00 - an open defect (next probe:
  `nrc_debug_view=3` on the deep-sky patch). Evidence: section 4 of `docs/ALL-REDSTONE-ON-2026-12-09.md`.* **Round-1 follow-up (2026-12-09 late, goal `87b4a505`):** the NRC sky darkening is isolated to the GiTex
  composite term - with `nrc_gain=0` (GiTex neutral) the deep-sky measurement is identical to NRC-off
  (0.76298 vs 0.76299), while NRC-on vs off is 0.7822 vs 0.8059. A `nrc_debug_view=8` sky-classification
  probe was added, but the NRC debug-view path only renders part of the screen, so screenshots from it are
  not evidence until that path is fixed; next is a region readback of `nrcGi`. The RR+FG interaction is
  constrained: CPU staging is negligible (`prepare=0.03-0.04ms/call`, `presentCb=0.01-0.02ms/call`), the RR
  chain costs ~0.99ms GPU at 857x482 (timestamp pair), and the cost scales with render pixels
  (67%->50% scale: 80.6->112.7 fps) with no change from `hud_native=0` or `rt_samples=1` - GPU-side
  render-resolution work, root cause still open (see `docs/ALL-REDSTONE-ON-2026-12-09.md` section 8).* **NRC sky darkening fixed (2026-12-09 late, goal `87b4a505`):** 26.4 leaves part of the no-material sky at
  a far-plane reversed-Z depth of **~1.44e-4** rather than the exact 0 the old `d > 1e-6` sky test assumed,
  so NRC's D2b classified the sky as a surface and attenuated it (deep-sky mean 0.710 with NRC on vs 0.763
  off). Fix: far-epsilon sky test (`d <= 3e-4` = no-surface) in `IsSkyDepth`, measured via the new
  `nrc_debug_view=8` probe and the band-resolved `nrcGi` readback. Same-session A/B now gives deep-sky
  **0.7630 / 0.7630 / 0.7630** for NRC on/off/on. A tighter 1.7e-4 threshold regressed to 0.689 and is
  documented; the working 3e-4 also treats real surfaces beyond ~167 blocks as no-surface (beyond the
  shipped render-distance fog/horizon). NRC's geometry black-lift is unchanged (full image 0.479 vs 0.458).* **RR+FG attribution (round 3):** all software-serialization candidates are ruled out by measurement - CPU
  staging (`prepare=0.03-0.04ms/call`, `presentCb=0.01-0.02ms/call`), FG `PrepareV2` GPU **0.05 ms**, the
  present/blit draw chain **~0.00 ms**, and the RR chain GPU **0.99 ms** (857x482, opt-in timestamp pair).
  In-session RR cost with FG on is ~1.9 ms (80.3 vs 92.7 fps). The old "~31%" figure is partly a 120 fps
  cap artifact (FG-only sits at the cap, hiding FG's own cost). The clean 2x2 (FG off/on x RR off/on) above
  the cap at render_scale=100 was started and **cancelled** this round - it is the remaining measurement.
  Also found: only the FIRST per-session `render_scale` scenario override is honoured (one launch per
  scale for sweeps). Instrumentation committed: reusable GPU timer in `dx12_device`, FG prepare and
  present/blit GPU timers.
* **RR+FG interaction closed with a measured root cause (round 5):** it is gated by the FSR4 upscaling
  stage. Fresh launches on the full all-on profile (RR direct-diffuse + NRC + FG 2.00x confirmed active in
  dll-diag): render_scale **100 -> 119.19 fps** (blit 1280x720->1280x720, no upscale factor),
  **85 -> 53.69 fps** (1088x612->1280x720, non-monotonic vs 67%), **67 -> 74-80 fps**
  (857x482->1280x720). With an upscale factor the pair collapses; at 100% the full stack runs at the cap.
  All software-serialization candidates were measured out (CPU staging, FG PrepareV2 0.05 ms, blit draw
  ~0.00 ms, RR chain 0.99 ms). Practical note: all-on at render_scale=100 runs at 119 fps; the
  all-on+upscaling combination is the one with the performance cost.
