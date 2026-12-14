# 26.4 subpasses, attachment load/store, and viewport in the D3D12 adapter

Status: **Java-side contract implemented, CPU-tested; native ABI unchanged (no Rust edits).**
Date: 2026-12-14. Branch: `swarm/mc-subpass`.

This document records the evidence and the exact behaviour of the change. It follows
`docs/PRIOR-ART-MINECRAFT-2026-12-14.md` §2/§5 (the 26.4 render-pass audit) and the two
recommendations in its "highest-value fixes" list. The task text named `Dx12CoordCommandEncoder`;
that class does not exist in this tree. The real seam is
`Dx12CommandEncoderBackend#createRenderPass` + `Dx12RenderPassBackend`, and those are what changed.

## 1. What the shipped 26.4 jar says

All of this was read from the client jar (`javap -p -s/-c` and a class-file string scan), not from
memory or from the changelog:

| Fact | Evidence |
|---|---|
| `RenderPassDescriptor.Attachment` carries `(textureView, load, store, clearValue)` | `javap`; `withAttachment` sets load/store `1/1`, `withAttachmentDontStore` sets `1/0`, `withAttachmentDontLoad` sets `0/1`, `withAttachmentDontLoadDontStore` sets `0/0` |
| A subpass binds flat attachment indices | `RenderPassLayout$Subpass`: `inputAttachments()`, `colorAttachments()`, `depthStencilAttachment()`, `index()`; `ATTACHMENT_UNUSED = -1` |
| Limits | `MAXIMUM_ATTACHMENTS=64`, `MAXIMUM_SUBPASSES=64`, `MAX_COLOR_ATTACHMENTS=4`, `MAX_INPUT_ATTACHMENTS=4` |
| The only multi-subpass layout in the client is OIT | a dump of `RenderPassLayouts` shows every other layout (`COLOR_ONLY`, `DEPTH_ONLY`, `COLOR_DEPTH`, `WATER_MASK`) has one subpass; `OIT` has five |
| `nextSubpass()` has exactly one vanilla caller | `LevelRenderer.executeOit` (bytecode `invokeinterface RenderPass.nextSubpass`) |
| `setViewport()` has zero vanilla call sites | class-file scan: only `RenderPass`, `FrontendRenderPass`, `GlRenderPass`, `VulkanRenderPass`, and the backend interface contain the name |
| `improvedTransparency` defaults to **false** | `Options` static init: `OptionInstance.createBoolean(..., iconst_0, ...)` before the field store |

The authoritative dump of `RenderPassLayouts.OIT` produced by a throwaway JVM program:

```
OIT name=OIT attachments=7 subpasses=5
  attachment[0] = RGBA8_UNORM       attachment[1] = D32_FLOAT
  attachment[2] = RGBA32_FLOAT      attachment[3] = RGBA32_FLOAT
  attachment[4] = RGBA16_FLOAT      attachment[5] = RGBA16_FLOAT
  attachment[6] = RGBA16_FLOAT
  subpass[0] Depth Bounds        input=[]              color=[2]     depth=1
  subpass[1] Depth Bounds Cull   input=[2]             color=[3]     depth=1
  subpass[2] Transmittance       input=[3]             color=[4, 5]  depth=1
  subpass[3] Accumulate          input=[3, -1, 4, 5]   color=[6]     depth=1
  subpass[4] Composite           input=[3, 6, 4, 5]    color=[0]     depth=1
```

`LevelRenderer.executeOit` creates that descriptor with
`withAttachmentDontStore` for the depth-bounds/transmittance/accumulate targets and
`withAttachmentDontLoadDontStore` for the culled-bounds target, then walks
Depth Bounds → (blit depth bounds + cull) → Transmittance → Accumulate → Composite with
`nextSubpass()` between stages.

The OIT shaders are the blocker for a D3D12 implementation:

```glsl
// assets/minecraft/shaders/include/oit_depth_sample.glsl
layout (input_attachment_index = 0) uniform subpassInput DepthBoundsSampler;
vec4 depthBoundsSample = subpassLoad(DepthBoundsSampler);
```

D3D12 has no subpasses and no `subpassLoad`. Our GLSL→SPIR-V→HLSL path and the native descriptor
table have no input-attachment storage-class binding, and
`renderer/crates/native/src/state.rs` (`create_graphics_pipeline`) deliberately skips a shader that
uses an SRV/UAV register the Java binding table does not declare (the "SKIP-POLICY" comment names
26.4's `subpassInput` pipelines). Emulating only the subpass *transitions* would therefore still
write the stage outputs into whatever attachment set the final D3D12 pass happens to have — which is
exactly the reported bug ("OIT renders its phases into subpass-0 attachments").

The first half of that claim was checked directly with a throwaway JVM probe that ran the real
`Dx12ShaderCompiler` over the jar's OIT sources (no client, no GPU):

- `blit_depth_bounds.fsh` and `oit_depth_bounds_cull.fsh` compile to HLSL, and SPIRV-Cross does
  emit `Texture2D<float4> DepthBoundsSampler : register(t0/t1, space0)` for the `subpassInput`;
- but the compiled `entries` list is empty for the blit and contains only `Projection` (`b0`) for
  the cull. The input attachment is **not** in the Java binding table, so the native pipeline
  reflection sees an undeclared SRV register and returns handle `0` through its SKIP-POLICY. Even if
  the PSO were forced through, `Dx12RenderPassBackend.setUniform(int, Object)` has no
  `GpuTextureView` (raw input-attachment) path, so the view would never reach a descriptor.
- `oit_composite.fsh` additionally needs the pipeline's `OIT_*` shader defines; with them it goes
  through the same input-attachment path.

## 2. Implementation

| File | Change |
|---|---|
| `java-mod/.../dx12/Dx12RenderPassPlan.java` (new) | Pure-Java policy: flat attachment→subpass mapping, first colour/depth use, clear-on-first-use, load/store bookkeeping, refusal predicates. No native calls, unit-tested. |
| `java-mod/.../dx12/Dx12CommandEncoderBackend.java` | Reads the whole descriptor (not `subpass(0)` only); builds the plan; begins subpass 0; exposes `beginSubpassNative(plan)`; refuses unsupported layouts; multi-subpass/subpass counters and evidence lines. |
| `java-mod/.../dx12/Dx12RenderPassBackend.java` | Real `nextSubpass()` (ends and re-begins the native pass, swaps colour/depth sets, resets pipeline/descriptor state, re-applies the scissor); `setViewport()` is documented and counted; refused passes drop every binding/draw without touching native state. |
| `java-mod/.../dx12/Dx12OitSupport.java` (new) | Explicit OIT refusal decision + one-time log + `DX12_ALLOW_OIT` diagnosis override. |
| `java-mod/.../mixin/GameRendererOitMixin.java` (new) | Forces `GameRenderer.useImprovedTransparency()` to false **only when it would return true** while a DX12 device is active. Registered in `redstonerender.mixins.json`. |
| `java-mod/.../dx12/Dx12Backend.java` | Marks the backend active after the device self-tests succeed. |
| `java-mod/src/test/.../Dx12RenderPassPlanTest.java` (new) | 9 CPU tests for the plan, the refusal gate and the refused-pass behaviour. |
| `java-mod/src/test/.../Dx12OitSupportTest.java` (new) | 4 CPU tests for the OIT gate and its override. |

### 2.1 Subpass emulation

D3D12 has no subpass concept, so `nextSubpass()`:

1. ends the current native pass (`dx12EndRenderPass`), which transitions every attachment back to
   `COMMON` (the same point `vkCmdNextSubpass`'s dependency would cover);
2. begins the next subpass with exactly that subpass's colour indices and depth index as a new
   native pass (`dx12BeginRenderPass`), which transitions them to `RENDER_TARGET` / `DEPTH_WRITE`;
3. re-applies the last scissor (the pass begin resets it to the render area);
4. drops the previous pipeline and descriptor state — the frontend re-applies its uniform map after
   the next `setPipeline`, which is what the Vulkan/GL backends effectively do too;
5. updates `hasDepth` from the new subpass so the with/without-depth PSO choice is per subpass.

Render-target contents survive that end/begin pair because D3D12 render targets are ordinary
resources; only a `DISCARD`-style ending access could lose them, and this backend does not use one.
The barriers on both sides are emitted by the existing `dx12EndRenderPass`/`dx12BeginRenderPass`
implementations, so no native change (and no ABI change) was needed.

### 2.2 Clear and load/store policy

- A clear value is applied **once**, at the attachment's first colour/depth use. The old code
  applied every `clearValue` at the subpass-0 begin; with OIT that would clear the depth-bounds
  target again at the cull stage and the transmittance targets after they had been written.
- `load=false` is treated as load. D3D12 cannot discard a render target's previous contents; the
  26.4 contract calls them undefined, and the client writes every pixel it later reads. Preserving
  them is a legal value of "undefined" and cannot corrupt a correct pass.
- `store=false` is treated as store. This is **required** for correctness in the emulation: the
  next subpass is a new D3D12 pass, and OIT reads the previous stage's colour as an input
  attachment. A discarded attachment could not be read. `store=false` is a tiling performance hint
  in 26.4, never an image contract.
- The plan records the flags and reports `dontLoad=`/`dontStore=` counts in the one-time
  multi-subpass log line, so the decision is observable rather than implied.

### 2.3 Explicit OIT refusal

`Dx12OitSupport` + `GameRendererOitMixin` are the enforcement point:

- `GameRendererOitMixin` injects at `RETURN` of `useImprovedTransparency()` and only overrides a
  `true` result. The default path (`improvedTransparency=false`) is untouched, so there is no
  per-frame log and no behaviour change for the shipped profile.
- When the option is on, the mixin returns false; `LevelRenderer` then takes the classic sorted
  translucency path, which this backend already renders (the shipped `water`/translucent path).
  The user's persisted option is not edited.
- `Dx12CommandEncoderBackend.createRenderPass` independently refuses any layout with input
  attachments, a same-subpass feedback loop, an unused colour slot (the native begin currently
  compacts zero handles), or no colour/depth subpass: it opens **no native pass** and records
  **zero draws**. This covers `DX12_ALLOW_OIT=1` (the mixin leaves the option alone, the pass is
  refused, and the log says so) and any future caller that tries the same shape.
- `DX12_ALLOW_OIT=1` / `-Ddx12.allowOit=true` is diagnosis only. It does not make OIT render; it
  makes the refusal visible in `latest.log`.

Expected log lines (System.err reaches `latest.log`):

```
[dx12-java] improved transparency (OIT) disabled explicitly: 26.4 OIT needs subpassInput input attachments; classic translucency is used. (RenderPassLayouts.OIT has 5 subpasses; see docs/SUBPASS-VIEWPORT-26.4.md)
```

with `DX12_ALLOW_OIT=1`:

```
[dx12-java] REFUSED render pass 'OIT' (5 subpasses, 7 attachments): it uses input attachments (GLSL subpassInput), which this backend cannot bind. No draw is recorded and the native pass stays closed; rendering into subpass-0 attachments would be wrong. ...
```

### 2.4 Viewport

A real sub-rectangle raster viewport needs `RSSetViewports` on the command list. ABI v1 exposes no
viewport setter; `dx12BeginRenderPass` defines viewport = full attachment and `dx12SetScissor` sets
only the scissor. Adding `dx12SetViewport` would be an additive ABI v2 export, which the task
explicitly asked to avoid if possible. Therefore:

- a request for `(0, 0, attachmentW, attachmentH)` is accepted silently (it is already the state);
- any other rect is rejected with one explicit `[dx12-java] setViewport(...) cannot be applied`
  line and counted (`gViewportRequests`/`gViewportRefusals`);
- vanilla 26.4 never calls the method (0 call sites in the client jar), so no shipped path changes.

This is a documented contract gap, not a silent no-op: if a future mod needs a sub-rect viewport,
the additive `dx12SetViewport` export (and the ABI v2 manifest/owner gate) is the missing piece.

## 3. Evidence

Build and tests (JDK 25, Gradle 9.9.3, `--no-daemon`):

```
> Task :compileJava
> Task :compileTestJava
> Task :test
BUILD SUCCESSFUL
```

- `Dx12RenderPassPlanTest` (9 tests) covers:
  - a 2-subpass layout maps colour/depth per subpass and does not carry a previous subpass's colours
    into the next;
  - a clear is applied at the attachment's first framebuffer use only; the shared depth target is
    **not** cleared again in subpass 1;
  - the actual `RenderPassLayouts.OIT` structure (5 subpasses, indices `[2] [3] [4,5] [6] [0]`, all
    depth 1, inputs `[2] [3] [3,-1,4,5] [3,6,4,5]`) and its first-use clears/load/store flags;
  - `advance()` stops at the last subpass;
  - the frontend layout builder rejects a same-subpass input+colour pair (the plan keeps the
    defense-in-depth check);
  - unused colour slots are flagged;
  - a refused pass advances its plan but drops every binding/draw/native transition even with
    `ctx=0` (so the test would crash if a native call leaked through).
- The full suite is **35 tests, 0 failures, 0 skipped** (22 pre-existing tests plus the 13 new
  ones).
- `Dx12OitSupportTest` (4 tests) covers the inactive-backend no-op, the active-backend refusal,
  the `DX12_ALLOW_OIT` override, and `1`/`true` vs `0` parsing.

The full Java build (jar included) succeeds; `redstonerender-1.6.jar` contains
`Dx12RenderPassPlan.class`, `Dx12OitSupport.class`, `GameRendererOitMixin.class`, and the updated
`redstonerender.mixins.json`.

## 4. Not verified here (no client/GPU lane)

No in-client, screenshot, or GPU run was possible in this task (the worktree has no client/GPU
lease). The following would settle the remaining risk:

1. **OIT refusal path:** enable `Improved Transparency` (video settings), enter a world with
   water/glass/leaves, and check `latest.log` for the one-time refusal line and the absence of any
   `nextSubpass`/`subpass-begin`/`REFUSED render pass 'OIT'` lines. The expected result is classic
   sorted translucency (same as `improvedTransparency=false`) and no OIT pass.
2. **Override path:** `DX12_ALLOW_OIT=1`, same pose, check for `REFUSED render pass 'OIT'` and
   `draws=0`; the frame will be missing the OIT composition, which is the point of the diagnostic.
3. **Non-OIT regression:** the usual in-world pose plus the AGENTS §5 no-regression block
   (`dx12-fsr`, `dx12-hud`, `rt-shadow`, `rt-hand`, `rt-denoise`, `dx12-fg`, water table, fps). No
   code on the single-subpass path changed semantically: the same attachment arrays/clear flags are
   passed for subpass 0, and the same render-area scissor is re-applied.
4. **A real multi-subpass layout without input attachments** (only reachable from a mod or a
   synthetic descriptor) would exercise the `subpass-begin`/`nextSubpass` lines on a GPU. No such
   layout exists in vanilla 26.4, so the client lane cannot exercise it.

## 5. Open items

- Full OIT support requires an input-attachment binding path: translating `subpassInput`/
  `subpassLoad` to an SRV `texelFetch`, binding the attachment view at the `CreateInfo.Uniform`'s
  `inputAttachmentIndex`/`binding`, and validating the composite pass on a GPU. That is a larger
  feature than this contract fix and remains unimplemented.
- A true sub-rectangle `setViewport` requires the additive `dx12SetViewport` export (owner ABI v2
  decision).
- The unused-colour-slot refusal is conservative because `dx12BeginRenderPass` compacts zero
  handles. Supporting holey MRT layouts would need the native begin to preserve null RTV slots.
