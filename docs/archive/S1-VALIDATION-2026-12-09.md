# S1 validation pass — 2026-12-09 evening (native device layer)

**Stream:** S1 `s1-validation` (client owner for this pass)
**Branch:** `s1-validation`, commits `326461c` (1328), `839f8d8` (water scenario),
`dc96b9a` (690 + 538 + debug-layer attribution); base `bb28d95`.
**Files:** `native/src/dx12_rt_scene.cpp`, `native/src/dx12_device.{h,cpp}`,
`bench/scenarios/water-pose.json`.
**Reference inventory:** `docs/DX12-DEBUG-LAYER-TRIAGE.md` section 9 (30 s,
`val-1`, real geometry): 7 unique messages, total 8,059, ERROR 9, WARNING 8,050,
CORRUPTION 0, 690 = 1+2, 538 = 3, 1328 = 1,482.

## 1. Debug-layer delta (same profile, shipped settings)

Measured with `DX12_DEBUG_LAYER=1`, shipped profile, water-shore scenario
(`bench/scenarios/water-pose.json`), 24.2 s of in-world session (client killed by
the harness at the end, so there is no 30 s full inventory; per-message-ID counts
are the comparable quantity).

| ID | §9 reference | this pass | reading |
|---|---|---|---|
| ERROR 690 (PSO root signature vs PS SRV) | 1 + 2 = 3 | **0** | **fixed** (DXBC reflection, §2) |
| ERROR 538 (RTV resource state at draw) | 3 | **0** | **fixed** (per-ctx frame heaps, §3) |
| WARNING 1328 (buffer UAV initial state) | 1,482 | **1** | fixed at the two listed sites; 1 startup residual (§5) |
| ERROR 646 (ClearUAV CPU-only heap) | 2 | 2 | unchanged, provider-internal (§5) |
| ERROR 1161 (DispatchRays SBT alignment) | 1 | 1 | unchanged startup residual (backlog item 4) |
| WARNING 820 (RTV clear value mismatch) | 6,568 | 3,430 | unchanged advisory class (§4.1 residual) |
| WARNING 680 (PS expects DSV, none bound) | — | **0** | avoided; see §2 |
| unique messages | 7 | **4** | |
| ERROR total | 9 | **3** | = 1161 (1) + 646 (2) |
| WARNING total | 8,050 | **3,432** | dominated by 820 |
| CORRUPTION | 0 | **0** | |

Artifacts: `bench/validation-s1-dbg3.log`, `bench/diag-s1-dbg3.log`.

Because the debug-layer runs exercise the *water* pose instead of `val-1`, the
raw totals/820 rate are scene-dependent; the unique set and the per-ID counts for
690/538/1328/646/1161 are the regression signal.

## 2. ERROR 690 — root signature did not cover shader-declared SRVs

**Root cause.** The root signature is built only from the Java
`PipelineDesc::Binding` table. 26.4's three optional pipelines
(`blit_depth_bounds`, `oit_composite`, `oit_depth_bounds_cull`) use GLSL
`subpassInput` (input attachments); SPIRV-Cross emits those as `Texture2D tN`,
but they have no Java binding-table entry, so `CreateGraphicsPipelineState`
rejected the PSO with *"Shader SRV descriptor range (BaseShaderRegister=N) is not
fully bound in root signature"*.

**Fix (native only).** `D3DReflect` the compiled VS/PS DXBC in
`createGraphicsPipeline`; for every SRV/UAV register the shader uses but the
binding table does not cover, append a 1-descriptor range to the root signature,
and extend `pushDescriptors` to write the matching **NULL descriptor** at the
tail of the same table in the same order (`Dx12Pipeline::extraSrvCount/
extraUavCount`). Ranges are never added without the descriptor writes.

The three pipelines are then created successfully for root-signature validity but
still return an invalid handle: this backend has no subpass/input-attachment
binding path, and drawing them with NULL descriptors would corrupt the frame
(D3D12 has no depth-bounds test). The frontend contract `handle == 0 -> do not
draw` is preserved, and only the `withDepth` PSO is built for them (building the
DSV=UNKNOWN variant of a depth-writing PS is what produced a temporary WARNING
680 during development).

Mechanism (`dll-diag.log`):

```
RS-REFLECT createGraphicsPipeline: ... bindings=1 extra_srv=4 [ t0=Bins0 t1=Bins1 t2=DepthBoundsSampler t3=AccumulateSampler]
RS-REFLECT createGraphicsPipeline: ... bindings=0 extra_srv=1 [ t0=DepthBoundsSampler]
RS-REFLECT createGraphicsPipeline: ... bindings=1 extra_srv=1 [ t1=DepthBoundsSampler]
createGraphicsPipeline SKIP-POLICY: ... withDepth PSO was created successfully; pipeline still returns an invalid handle ...
```

Effect: ERROR 690 count 3 -> 0; no new message class (680 = 0).

## 3. ERROR 538 — RTV resource in the wrong state at draw

**Attribution first.** D3D12 objects are now named in debug-layer sessions
(textures/buffers/heaps/command lists/PSOs) and each native pipeline creation
writes its pointer to `dll-diag.log` (Java's `COMPILE OK (handle=N)` uses the
same number), which turned the anonymous message into
`'dx12-tex#3977 857x482 fmt=6 usage=0xf'` + `minecraft:blur/0,/2,/4` as the three
offending draws.

**Root cause (ordered `DX12_DBG_PASSFLOW=1` trace).** The frame RTV/DSV slot
allocator was **one global descriptor heap + one global counter that every
CommandContext's `beginCommandList` reset**, while the game context interleaves
with 20+ transient contexts (timestamp/query readbacks, captures, FSR present
context, …). A transient context could reset the counter and write its views into
slots that the still-open game list had already cached in `rtvCache`.
`OMSetRenderTargets` records a CPU descriptor handle whose contents the GPU reads
at execution, so a later game-list draw bound a transient list's render target
(already transitioned back to COMMON) -> ERROR 538 on the first frame after FSR4
started working.

**Fix.** Every `CommandContext` gets its own lazy frame RTV heap (16,384 slots)
and DSV heap (4,096 slots) with per-context counters; `beginCommandList` resets
only its own counters. One context can no longer overwrite another context's
descriptor views. (Capacity: resource loading renders one pass per texture —
thousands of distinct render targets in one list — so the per-context heaps are
deliberately much larger than the old shared 256 slots.)

Mechanism:

```
per-ctx frame RTV heap created ctx=... slots=16384 (538 fix: was one shared heap + global slot counter)
per-ctx frame DSV heap created ctx=... slots=4096  (538 fix: was one shared heap + global slot counter)
```

Effect: ERROR 538 count 3 -> 0.

## 4. WARNING 1328 — buffer created with UNORDERED_ACCESS initial state

`dx12_rt_scene.cpp` BLAS scratch (~:984) and TLAS scratch (~:1131) passed
`D3D12_RESOURCE_STATE_UNORDERED_ACCESS` to `createRtBuffer`; D3D12 ignores
`InitialState` for buffers (they are always created in COMMON). Both sites now
pass COMMON; the explicit UAV barrier after the build is unchanged.

```
dx12-rt-scene: createRtBuffer[BLAS scratch] 299264B initial_state=0x0 (1328 fix: buffer InitialState must be COMMON)
dx12-rt-scene: createRtBuffer[TLAS scratch] 1792B initial_state=0x0 (1328 fix: buffer InitialState must be COMMON)
```

Effect: 1,482 -> 1 (see §5).

## 5. Residuals (documented, not claimed fixed)

* **1328 = 1.** Fires at validation t=43 ms in every run (the §9 reference has
  the same first `count=1` at t=40.6 ms). dbg3 instrumentation proves it is not
  any `createBuffer()` / `createRtBuffer()` call (all are logged around it;
  self-test buffer is heap=2 initial=0xac3). It lands just after the resource
  self-test and is not inside the `ngxInitForDevice` bracket. Most likely an
  SDK/driver-internal creation on our device; attributing it further would need a
  vendor trace. Present before this work, one occurrence per session.
* **646 = 2.** FSR-provider-internal `ClearUnorderedAccessViewFloat` against a
  CPU-write-only heap handle; provider-owned, unchanged, startup-only.
* **1161 = 1.** Known residual startup `DispatchRays` SBT alignment site (backlog
  item 4 concluded fixed for the per-frame dispatch; the remaining one is
  startup-only).

## 6. No-regression sweep

Shipped profile, no debug layer. Water-shore run at 20:51 (fps/water evidence):

```
[dx12-fsr] blit-path dispatch ok #1200: src=857x482 out=1280x720
           inputs=captured depth(MV-compute copy, R32_FLOAT 857x482) + camera MV (R16G16_FLOAT 857x482)
[dx12-hud] composite ok #1200: hud=1280x720 backbuf=1280x720 world=fsr4 blend=premult-alpha
rt-shadow ok #1200: 857x482 tlasSlot=0 built=2851 tris=2420450 shader=authored spp=4 sunAngle=0.27deg
rt-hand ok #1200: in=857x482 out=857x482 fmt=R16_FLOAT ... depth=REAL(857x482,R32F) mv=REAL(857x482,R16G16F)
rt-shadow scene: sections=2851 built=2851 tris=2420450 tlasSlot=0 tlasFail=0
[rt-shadow] first dispatch ok: 857x482; [rt-shadow] first hand-denoised dispatch ok
sun cone: rt_sun_angle=0.2670deg rt_samples=4 | denoiser angularRadius=0.0047rad=0.2664deg -> ratio=1.00
fps 119.1-119.7 in world (rt_denoise off as shipped)
```

Matrix rows produced before the client handoff (tag `s1-sweep`, 3/10 rows):

| row | fps | raw mask mean | baseline | delta |
|---|---|---|---|---|
| t-02000 | 119.3 | 0.8390 | 0.8386 | +0.05% |
| t-04000 | 119.1 | 0.8846 | 0.8838 | +0.09% |
| t-06000 | 119.6 | 0.9348 | 0.9342 | +0.06% |

`t-09000` (acceptance row) and the remaining rows are produced by the
`check.ps1 -SkipBuild` run in the same worktree (§7).

### Water evidence (new shore pose)

The committed sun-times pose shows no water surface, so `WaterMaskSampler` cannot
be exercised there. `bench/scenarios/water-pose.json` adds two poses found by an
offline Anvil scan of the `FrozenAB2` harness save:

* `water-09000` / `-repeat`: pose (-25.5, 64.0, -400.5, yaw 200, pitch -15) — open
  water top y=63, raised bank within 12 blocks.
* `water-12000`: pose (0.0, 63.0, -385.0, yaw 0, pitch -15) — shoreline (water top
  y=60, solid top y=63, 432 bank columns within 12 blocks).

Measured (shipped profile, no debug layer, tag `s1-water`): raw mask mean
0.837/0.827 at 09:00 and 0.602 at 12:00, fps 119.2/119.1/119.6 — a live scene with
terrain shadows, not a degenerate sky/water frame. The Java log shows both
`terrain_translucent_improved_fog` variants (9 entries without and 10 entries
with `WaterMaskSampler`), with **0** `setUniform out of range` and **0**
required-sampler substitutions. **Note:** the literal
`WaterMaskSampler RESOLVED ... fmt=R32_FLOAT` line quoted in
`docs/STATUS-26.4-d3d12.md` §6 / `AGENTS.md` §5 does not exist in this tree's
Java sources (also absent on `main`); the binding-table evidence above is what
the current code can produce.

**Harness quirk (not a renderer issue):** every `bench-v2` capture PNG is written
vertically flipped — the committed baseline captures
(e.g. `bench/matrix-triage-t-09000.png`) show the same orientation. Do not read
the flip in `bench/matrix-s1-water-water-09000.png` as a rendering regression.

## 7. Open / follow-ups

* The post-merge full gate (deploy merged `main` + 9-row sun-times matrix +
  `-UpdateBaseline` + `scripts/check.ps1`) is run by the coordinator after the
  S1/S2/S3/S4/S5 merges; the S1 stream intentionally did not take another client
  window for it. Expected gate artefacts of the *old* baseline: the non-shipped
  `denoise-on` `maskResolved` row (warm-up-sensitive) and index-paired comparison
  after the 10 -> 9 row scenario change — neither is a regression of this work.
* Residuals above (§5).
* The debug-layer mechanism lines added here (`RS-REFLECT`, `SKIP-POLICY`,
  `per-ctx frame * heap`, `ACTIVE-RTV-STATE-ESCAPE`, `dx12-flow:`) are all
  cheap/inert unless `DX12_DEBUG_LAYER=1` / `DX12_DBG_PASSFLOW=1`.
* `AGENTS.md` §5's water line was corrected by the coordinator to the
  binding-table evidence used here.
