# PIPELINE.md — W2 D3D12 pipelines

Status: **W2 deliverable** (root signatures, PSO builders, the `CreateInfo`-identity cache,
the draw descriptor ring, the rebind guard). Implementation:
`renderer/crates/gpu/src/pipeline.rs` (pipeline objects) and `renderer/crates/gpu/src/cmd.rs`
(recording: `set_pipeline`, `push_descriptors`, `dispatch_compute`, `ForeignDispatch`).
Contract sources: `renderer/docs/PORTING-MANIFEST-core.md` C8 + C9, §3, §4;
`renderer/docs/CONTRACTS.md` §4/§5/§6; `renderer/docs/RESOURCES.md`;
`renderer/docs/COMMAND.md`; and the frozen oracle `native/src/dx12_device.cpp` (tag
`cpp-reference-2026-12-13`): 3851-3922 (enum maps), 4078-4894 (graphics pipeline),
4911-5031 (compute pipeline), 5145-5155 (`rebindOwnDrawState`), 5157-5637 (set/push/draw).

The one-sentence contract: **a pipeline is identified by its captured `CreateInfo`, its vertex
stride comes from its input layout, its root signature is derived from its binding table, and
the descriptor heap after a foreign dispatch is our own again before the next draw.**

## 1. API map

| Item | Module | Oracle |
|---|---|---|
| `PrimitiveTopology` (+ `d3d12`, `topology_type`) | `pipeline` | `toTopologyType` 3900, `toPrimitiveTopology` 3911 |
| `blend_factor`, `blend_op`, `comparison`, `is_blendable_format` | `pipeline` | 3851-4044 |
| `dxgi_texel_bytes`, `corrected_vertex_strides` | `pipeline` | `ordinalByteSize` 4414-4480 |
| `BlendState`, `ColorTargetDescription`, `VertexElement`, `ShaderBinding`, `BindingKind`, `BindingClass`, `StaticSamplerPreset` | `pipeline` | `PipelineDesc` 625-658 |
| `DepthConvention`, `DepthState` | `pipeline` | creation-time depth hint 1677, compare map 3885 |
| `FillMode`, `CullMode`, `RasterizerState` (`to_d3d12`) | `pipeline` | rasterizer setup 4569-4581 |
| `GraphicsPipelineDesc` (+ builder) | `pipeline` | captured `CreateInfo` |
| `RootSignaturePlan`, `ComputeRootPlan`, `RootLayout` | `pipeline` | 4102-4312, 4926-4973 |
| `RootSignature::{create_graphics, create_compute}`, `RootSignatureCache` | `pipeline` | `D3D12SerializeRootSignature` + `CreateRootSignature` |
| `PipelineKey`, `IdentityCache<V>`, `PipelineCache`, `IdentityCacheStats` | `pipeline` | the Java-side identity cache (`J:Dx12Device.java` 117-137, 328-401) |
| `GraphicsPipeline`, `ComputePipeline`, `ComputePipelineDesc` | `pipeline` | `Dx12Pipeline` / `Dx12ComputePipeline` (`h` 606-690) |
| `DrawHeap` (shader-visible push ring), `PushRingConfig` | `pipeline` + `heap` | per-frame draw heap 2685-2689, 5250-5558 |
| `DrawBinding`, `ComputeBinding` | `pipeline` / `cmd` | `DrawBinding` 801-837, `ComputeBinding` 693-698 |
| `CommandContext::{set_pipeline, set_vertex_buffer, set_index_buffer, push_descriptors, dispatch_compute, draw_*}` | `cmd` | 5157-5775 |
| `ForeignDispatch` guard, `DrawState`, `rebind_own_draw_state` | `cmd` | 5145-5155 |

## 2. Identity: the PSO cache is keyed by `CreateInfo`, never by name or pointer

`PipelineKey::of(&GraphicsPipelineDesc)` digests every field that reaches the PSO — VS/PS
bytecode, colour targets and blend, depth state, topology, vertex elements, shader bindings,
reflected extra registers — and **not** `name`. Two independent 64-bit FNV passes make the
digest; the map is `digest → [entries]` and each entry keeps its full descriptor, so a lookup
re-compares the descriptor before reporting a hit. Consequences:

* two `CreateInfo`s that differ only by name are the same pipeline (no duplicate PSO);
* two that differ in one binding, format, topology or blend are different pipelines;
* a digest collision costs one comparison and is counted (`IdentityCacheStats::digest_collisions`),
  it cannot return the wrong pipeline;
* `IdentityCache::remove(desc)` / `clear()` are the eviction surface; every removal is counted.

The historical incident this closes is the name-keyed cache that built `CHECK_WATER_MASK`
twice with different binding tables: `setUniform(9)` went out of range and the water mask was
replaced by the block atlas (`CONTRACTS.md` §4, `AGENTS.md` §6).

Name is still useful: `GraphicsPipelineDesc::with_name` writes the `ID3D12Object` debug name
(PSO + root signature) so a debug-layer message is attributable without a pointer.

### 2.1 Persistent PSO library

`PipelineCache` optionally owns a persistent `ID3D12PipelineLibrary` (`pso_cache.rs`). The
identity is still ours: each PSO is stored as `rr-g<compact 32-hex key>-<d|n>`, and the library's
own descriptor comparison is the final gate. `PipelineCache::get_or_create` keeps its signature;
a library hit returns the stored PSO without `CreateGraphicsPipelineState`, a miss creates and
stores it.

The file is wrapped in a versioned header (renderer, adapter LUID, driver, runtime, feature
level, shader model, compiler; see `PSO-CACHE.md` §4) and written temp-file + atomic rename.
Version/checksum mismatches delete the file and open an empty library; every other library
failure falls back to the in-memory cache without failing pipeline creation. The gate is
`D3D12_FEATURE_SHADER_CACHE` / `D3D12_SHADER_CACHE_SUPPORT_LIBRARY` — the OS runtime
`ID3D12Device1::CreatePipelineLibrary`, **no Agility requirement**. The full contract, counter
list and unrun GPU probe are in `renderer/docs/PSO-CACHE.md`.

## 3. Vertex stride comes from the input layout

`VertexElement` has `location`, `binding`, `format`, `offset`, `step_rate`, `semantic` — and
**no stride**. `corrected_vertex_strides` computes `max(offset + byte_size(format))` and
assigns that stride to every input slot present in the layout (the oracle's behaviour,
4412-4480), and `GraphicsPipeline::vertex_stride(slot)` is what `set_vertex_buffer` reads.
The client's `getVertexSize()` value is not accepted anywhere in this API; binding a vertex
buffer without a pipeline is a typed error (`CommandError::NoPipeline`).

`VertexElement::semantic_split()` moves a trailing numeric suffix into `SemanticIndex`
(`"TEXCOORD2"` → `("TEXCOORD", 2)`), because D3D12 requires the number in the index field.

### 3.1 Rasterizer state

`GraphicsPipelineDesc::with_rasterizer(RasterizerState { fill, cull, front_counter_clockwise })`
is applied to `D3D12_RASTERIZER_DESC` in both PSO variants (oracle `dx12_device.cpp:4569-4581`),
and every field is part of the identity digest and of the descriptor comparison, so a cull-off
pipeline can never share a PSO with a cull-on one.

| Field | Client value | D3D12 |
|---|---|---|
| `fill` | `PolygonMode.FILL` (0) / `WIREFRAME` (1) | `D3D12_FILL_MODE_SOLID` / `_WIREFRAME` |
| `cull` | `cullEnabled = false` / `true` | `D3D12_CULL_MODE_NONE` / `_BACK` |
| `front_counter_clockwise` | Minecraft's Vulkan front face (CCW) | `FrontCounterClockwise` |

The default is `RasterizerState::DEFAULT`: solid fill, `CULL_MODE_BACK`, counter-clockwise front
faces — exactly the state this layer hard-coded before the type existed, so an existing caller
that never calls `with_rasterizer` keeps its PSO (the digest's value moves because the field is
now hashed, but identity semantics — same content → same pipeline, a name never splits an entry —
are unchanged). The oracle's other rasterizer fields (depth bias 0, depth clipping on,
multisampling/antialiased lines off, no forced samples, conservative rasterization off) are
constants in `RasterizerState::to_d3d12()`.

`cull = false` is what the P31 `flipY` GUI pipelines need (the injected shader Y flip reverses
the winding) and `fill = Wireframe` was the second half of the same ABI gap. The native bridge
maps the packed descriptor's `cullEnabled`/`polygonMode` to `CullMode::from_enabled` /
`FillMode::from_ordinal` and passes the result (`JNI-BRIDGE.md` §7.2 gap 1, closed). GPU evidence:
the same quad drawn in both windings renders both with cull off, and with cull on the
counter-clockwise front face survives while the back face is dropped (`JNI-BRIDGE.md` §9).

## 4. Root signatures: one plan, two consumers

`RootSignaturePlan` (graphics) is ordered exactly like the oracle's:

```
[root CBV 0..cbv_count)             descriptor table: SRV            descriptor table: UAV
 CBV root descriptors               one 1-descriptor range per       one 1-descriptor range per
 (SetGraphicsRootConstantBufferView) SRV register, APPEND offsets      UAV register, APPEND offsets
                                    + reflected extras at the tail    + reflected extras at the tail
```

`RootSignaturePlan::layout()` returns the root-parameter indices a recording call needs
(`cbv_count`, `srv_table`, `uav_table`, `root_constants`), so no consumer hard-codes an index.
Static samplers are derived from the binding kind (texture → point/wrap, sampled image →
linear/clamp, voxel LOD → point-mip-linear/clamp, 3D noise → linear/wrap), matching
4146-4174.

`ComputeRootPlan` is `[0] = b0 <const_count × 32-bit values>` (omitted at 0) plus one merged
SRV-then-UAV table. `const_count` goes through `contracts::RootConstantLayout` and the whole
plan through `contracts::root_signature_cost`, so the 64-DWORD budget (constants + 1 per table
+ 2 per root descriptor) is rejected before `CreateRootSignature` can return an unlabelled
`E_INVALIDARG` (`CONTRACTS.md` §5). `srv + uav` is capped at the oracle's 60.

`RootSignatureCache` keys signatures by the plan (`RootSignatureKey::Graphics(plan)` /
`::Compute(plan)`), so pipelines that share parameters share one `ID3D12RootSignature`.
Serialisation uses `D3D12SerializeRootSignature(V1_0)`; the error blob is carried in
`PipelineError::RootSignatureSerialization` so an `E_INVALIDARG` is diagnosable.

## 5. The ERROR 690 pair

The oracle appends one 1-descriptor SRV/UAV range per *reflected* register the binding table
does not declare, and writes a NULL descriptor at the matching table slot on every push. Doing
only one half is worse than the original warning (it points at another draw's descriptor).

Here both halves move in lockstep by construction:

* the ranges are `GraphicsPipelineDesc::extra_srv_registers` / `extra_uav_registers`, appended
  by `RootSignaturePlan::graphics` after the declared registers;
* the NULL tail is `heap::PushTableLayout::new(srv, uav, extra_srv, extra_uav)`, whose
  `writes()` plan is the ordered filler (`Srv*`, `NullSrv*`, `Uav*`, `NullUav*`) and whose
  `total()` **includes** the tail, so a ring reservation cannot forget it;
* `push_descriptors` writes the NULL tail at `layout.null_srv_start()` / `null_uav_start()` and
  binds the tables after the tail.

`GraphicsPipeline::extra_srv_registers()` / `extra_uav_registers()` expose the counts for
callers that need the oracle's "return an invalid handle for subpass-only pipelines" policy;
that policy is a frontend decision and is not baked into the Rust type.

Shader reflection itself (DXBC → registers) belongs to `redstone-shaders`; this layer consumes
the finished lists, which is why a pipeline can be built in a CPU test without a DXC pass.

## 6. Descriptor heap binding and `pushDescriptors`

`DrawHeap` wraps a shader-visible `CBV_SRV_UAV` heap (the shipped 622,592-slot ring:
4 sections × (131,072 sync + 24,576 worker)) and a `PushRing` behind a mutex:

* `begin_frame(fence_value)` selects the section (`fence_value % 4`);
* `reserve(&PushTableLayout)` bump-allocates inside the section and reports the oracle's
  `next/need/cap/section/fence` profile when a reservation would cross it (never a silent
  wrap);
* `cpu_handle(slot)` / `gpu_handle(slot)` are absolute ring slots.

A `CommandContext` creates one lazily at its first `push_descriptors` (most one-shot contexts
never draw) and a higher layer may share one with `set_draw_heap` — the W6 render thread will,
exactly like the oracle's single process-wide `gCtx.drawHeap`.

`push_descriptors`:

1. requires a bound pipeline and validates the binding list against the pipeline's captured
   table — same length, and every index the same `BindingClass` (a mismatch is
   `BindingCountMismatch`/`BindingClassMismatch`, not a silently shifted table);
2. builds the `PushTableLayout` from the real counts plus the pipeline's reflected extras,
   reserves it, and writes descriptors with `DescriptorWriter` (`copy_from` for texture SRVs,
   `write_buffer_srv`/`write_buffer_uav` for texel/structured buffers, `write_null_srv`/`uav`
   for the tail);
3. transitions exactly what it binds (CBV → `VERTEX_AND_CONSTANT_BUFFER`, SRV textures →
   `SHADER_RESOURCE`, UAV → `UNORDERED_ACCESS`) — a sampled texture left in `COMMON` is
   undefined behaviour and was a full black screen;
4. binds the SRV/UAV tables at the reservation's **real GPU offset** (binding the heap start
   made every frame read frame 0's descriptors → black screen);
5. inserts one UAV barrier per storage buffer before the draw.

## 7. `rebindOwnDrawState` is structural

`ffxDispatch` leaves the provider's root signature and descriptor heap bound; the historical
symptom was `DEVICE_HUNG` with wild UAV writes (`AGENTS.md` §6). The oracle centralised the
restore in `rebindOwnDrawState` and told call sites not to copy it. In Rust:

```rust
let guard = ForeignDispatch::begin(ctx);   // borrows the draw state, snapshots the list
// ... provider call with guard.command_list() ...
drop(guard);                               // invalidates on drop, including on early return
```

`Drop` runs `DrawState::invalidate()`: the cached `(root signature, PSO, topology)`, the
current pipeline and the "our heap is bound" flag are cleared, and the counter
`gpu.cmd.rebind` increments. The plain `CommandContext::rebind_own_draw_state()` remains for
paths that cannot hold a guard.

`set_pipeline`'s fast path compares the full `(root signature, PSO, topology)` triple. The
oracle's PSO-pointer-only cache is exactly the bug: the same PSO re-bound after a foreign
dispatch kept the foreign root signature.

## 8. Compute dispatches

`ComputePipeline::create(device, &desc, &mut roots)` builds the root signature (shared via
`RootSignatureCache`), the PSO, and — when it has bindings — its own shader-visible heap of
`3 × (srv + uav)` slots (`COMPUTE_RING_SLOTS`, the oracle's `kComputeRing`).

`CommandContext::dispatch_compute(..)`:

* validates `srv`/`uav` counts against the plan and the constant count against the declared
  block and the 64-DWORD budget;
* validates each `ComputeBinding` (`count > 0`, `stride > 0`, view inside the buffer);
* writes slot `ring_slot % 3`'s SRVs then UAVs, transitions their buffers, binds the merged
  table at that slot's GPU handle, sets root constants, dispatches;
* inserts a UAV barrier per UAV buffer (UAV writes must be visible to later reads in the same
  list), invalidates the draw-state cache because the compute root signature is now bound, and
  rebinds the context's own draw heap when it has one (the oracle's eager
  `SetDescriptorHeaps(drawHeap)` tail, 5127-5131). A later draw that does not push descriptors
  therefore never observes the compute heap.

### 8.1 The native bridge path (P69 LOD / shader-pack compute)

The three ABI exports are wired through `renderer/crates/native/src/state.rs` and consume exactly
this API:

| Export | Bridge behaviour |
|---|---|
| `dx12CreateComputePipeline(byte[] cs, srv, uav, consts)` | `graphics::compile_compute` runs `D3DCompile` with the frozen oracle's profile (`cs_5_1`, entry `main`, flags 0, source name `compute`); `ComputePipeline::create` builds the root signature (shared through `RootSignatureCache`), the PSO and the per-pipeline shader-visible `3 × (srv + uav)` heap. The handle is a generation-checked registry entry; `srv`/`uav` negative or `srv + uav > 60`, an empty source, a compile error, a PSO failure and an over-budget root signature (`consts + 1 per table > 64`, `CONTRACTS.md` §5) all return `0` with one `[dx12-native] createComputePipeline …` error line. Compilation runs **before** `Session::create`, so a bad shader cannot allocate a device as a side effect. |
| `dx12DispatchCompute(ctx, pipeline, constants, srv[4 arrays], uav[4 arrays], groups)` | The Java parallel arrays are flattened into `ComputeDispatchBinding { buffer, offset, count, stride }` in **element** units; the bridge requires `srv.len == plan.srv_count()`, `uav.len == plan.uav_count()` and `constants.len <= plan.const_count()`, then calls `CommandContext::dispatch_compute` (tracked SRV/UAV transitions, per-slot descriptor writes, root constants, `Dispatch`, UAV barrier, draw-state invalidation). Success returns `null`; every rejection returns a diagnostic `String` (never an exception), which is the contract both Java callers rely on. |
| `dx12DestroyComputePipeline(handle)` | Takes the registry entry and drops the PSO/root signature/heap immediately, or through the session's `RetireQueue` while a list is open or the queue fence is behind — the same rule as graphics pipelines and resources. |

`dispatchCompute`'s packed arrays carry no stride field at the `ComputeBinding` level: the
per-binding `stride` is the structured record size Java obtained from `Dx12GpuBuffer`, and the
W2 `StrideBytes` contract rejects 0. This is why a shader-pack SSBO and the LOD `Corner` stream
share one path even though their record sizes differ.

### 8.2 Compiler and deployment constraints

The ABI is a **text-HLSL** boundary. The frozen `createComputePipeline` compiled
`compileShaderBytecode(src, "compute", "cs_5_1", …)` with `D3DCompile`
(`dx12_device.cpp:3924,4924`), so this port uses the same compiler and profile. DXC has no DXBC /
shader-model-5 profile; it is only relevant if a future contract moves compute to SM 6.x + DXIL.
No `dxcompiler.dll` needs to ship beside `dx12_mc.dll` for this path: `D3DCompile` comes from the
OS `d3dcompiler_47.dll`, which the graphics-pipeline path already loads. The machine-local DXC
(`tools/dxc/bin/x64/dxcompiler.dll` in this workspace, as reported by
`python factory/cli.py doctor`) belongs to the RT/DXR shader path, not to P69.

## 9. W3 consumers

| Consumer | Uses |
|---|---|
| `passes::blit` | `GraphicsPipelineDesc` with a full-screen triangle/quad layout, `DrawHeap` + `push_descriptors` for the source SRV and the `b0` CBV, `begin_render_pass` with the back-buffer RTV |
| `passes::hud_composite` | `push_descriptors` for the HUD texture SRV + sampler preset, the same draw heap section as the frame |
| `passes::item_atlas` | `begin_render_pass(render_area = Some(slot))` (full-attachment viewport, slot scissor) and `clear_color_region` |
| `passes::lod` | `ComputePipeline` + `dispatch_compute` for GPU mesh generation, then `set_vertex_buffer` with the pipeline-derived stride |
| `redstone-ffx::*` (W5) | `ForeignDispatch` around every provider dispatch, then `set_pipeline` + `push_descriptors` again |
| `redstone-rt` (W4) | `RootSignatureCache` sharing for the G-buffer/hand-denoise plans; `RootConstants<N>` for their 48-DWORD blocks |

### 9.1 Mip-level attachments size the pass from the level

`ColorAttachment::with_mip(k)` / `DepthAttachment::with_mip(k)` bind subresource `k`, and 26.4's
texture-atlas upload passes `colorMips[i] = k` for `TextureAtlas.mipViews[k]`. `begin_render_pass`
therefore derives the attachment from `AttachmentSize::for_mip_level(width, height, k)` —
`width >> k` x `height >> k` — not from the base texture. The base size made a 16×16 mip pass use a
64×64 viewport, so only the top-left quarter of each sprite landed in the mip: **mip 0 (all near
terrain) was correct while every distant surface sampled zoomed/dark atlas mips** (the frozen
C++/Rust dynamic-parity gap). A mip 0 pass is unchanged (`k = 0` is the base size).

Offscreen A/B against the frozen C++ DLL (left-half NDC quad into mip 1 of a 64×64 RGBA8
texture, 32×32 pass rect, readback `dx12CopyTextureToBuffer(mip = 1)`): the C++ oracle fills 16/32
columns, the pre-fix Rust DLL filled 32/32, the fixed DLL fills 16/32; mip 0 fills 32/64 in all
three. The durable regression is `tests/mip_attachment_gpu.rs` (lease-gated; asserts the filled
half, the level viewport and a validation-clean session), with the CPU contracts
`contracts::tests::mip_level_*` in front of it.

## 10. Verification (this task)

CPU tests in `pipeline::tests` (no device): enum maps (topology/blend/compare/blendable
formats/texel sizes), semantic splitting, stride correction and slot validation, root-plan
layout (CBV→SRV→UAV table indices), reflected-extra tail pairing with `PushTableLayout`,
duplicate-register rejection, the 64-DWORD compute budget and the 60-binding cap, descriptor
validation, render-target-count semantics, **pipeline identity by `CreateInfo`** (name-free,
every PSO-visible field separates), **rasterizer state** (oracle mapping, the solid/cull-back/CCW
default, cull-off and wireframe separation, and its presence in the digest), cache
hit/miss/collision/eviction accounting, and root signature key equality. `cmd::tests` covers the
recording half (ring rotation, fences, deferred deletes, copies, viewport/scissor, clear kinds).

The two lease-gated probes (`#[ignore]`) are
`pipeline::tests::root_signature_creation_requires_a_lease` (creates a graphics and a compute
root signature against a real device and checks the cache returns the same object) and
`cmd::tests::command_smoke_probe_requires_a_lease` (the full submit/readback probe). Neither
was executed in this task — see `COMMAND.md` §8 for the exact lease commands.

The W3.9 compute bridge adds two tests in `redstone-native`:
`compute_shader_compilation_uses_cs_5_1_and_bad_hlsl_returns_zero` (CPU: D3DCompile produces
DXBC, bad HLSL names `cs_5_1`, and the ABI path returns `0` without creating a device) and the
lease-gated `the_compute_dispatch_writes_a_uav_and_reads_it_back` (real `cs_5_1` compile →
root signature/PSO/heap → `Dispatch` → copy → map readback `[00C0FFEE, 00C0FFEF, 00C0FFF0,
00C0FFF1]`, `removed_reason=0`, debug-layer `error_lines=0`). Evidence is in
`JNI-BRIDGE.md` §18.

## 11. Deviations and open items

| Item | Decision |
|---|---|
| Shader compilation/reflection | Not in this module: `redstone-shaders` owns DXC/D3DCompile and DXBC reflection. The builders consume finished bytecode + explicit reflected-register lists (`PORTING-MANIFEST-core.md` §7 edge) |
| Depth variant DSV format | The oracle hard-codes `D32_FLOAT` for the `withDepth` variant; here the declared `DepthState::format` is used. The product profile is D32, so shipped behaviour is identical, and a D24 pass can no longer create a PSO/DSV format mismatch |
| Two PSO variants | Preserved, including the "no colour attachments → reuse the depth variant" rule (a PSO with neither RTV nor DSV is illegal). `GraphicsPipeline::without_depth_is_distinct()` reports which case applies |
| "Skip policy" for reflected-only pipelines | Not enforced here. `extra_srv/extra_uav` non-empty is reported; returning an invalid handle is the W3 frontend's decision (the oracle returned null so the client would not draw) |
| Blend on a non-blendable format | Disabled per target with a warning + counter instead of failing PSO creation (the 26.4 OIT/depth-bounds case) |
| Rasterizer default | Solid fill, cull back, counter-clockwise front faces: the pre-existing hard-coded PSO, preserved bit-for-bit for descriptors that do not call `with_rasterizer`. The ABI's `cullEnabled`/`polygonMode` now select `cull`/`fill`; `front_counter_clockwise` is explicit so the oracle's CCW constant is not hidden |
| `setPipeline` fast path | Keyed on `(root signature, PSO, topology)` instead of the PSO pointer alone |
| `pushDescriptors` binding order | Count/class validated against the captured table; the oracle silently used the draw order as the table order |
| Draw heap ownership | Per-context and lazily created in W2; shareable through `CommandContext::set_draw_heap`. The process-wide shared ring is the W6 async-thread decision |
| Root signature V1_1 / descriptor-range offsets | The oracle's V1_0 serialisation with APPEND offsets is preserved; nothing needs `DescriptorRange` offsets until W4's RTPSO (`ShaderTableLayout` covers that separately) |
