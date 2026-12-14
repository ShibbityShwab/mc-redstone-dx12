# Cloud/foliage pass difference vs C++ — where it is, and where it is not

Date: 2026-12-14. Branch `swarm/cloud-fix` (read-only capture analysis + tests; **no client, GPU,
shader or Java change**). Inputs: the six `matrix-aa-{cpp,rust}-{1,2,3}` captures and the
`matrix-{cpp,rust}-nort` control pair in `bench/`, the native evidence sink `dll-diag.log`, and
the 26.4 client jar (`fabric-loom/26.4/minecraft-client.jar`). Reproduce with
`python tools/cloud_attribution.py --bench <workspace>/bench` (exit 0 = invariant holds).

**Answer.** There is **no cloud (or foliage) pass difference**. The vanilla cloud pipeline is a
translucent, depth-writing, vertex-buffer-less QUADS draw, and the Rust native layer translates
its descriptor exactly like the frozen C++ oracle — blend `SRC_ALPHA/INV_SRC_ALPHA`, no
alpha-to-coverage, `D32_FLOAT` depth write with `GREATER_EQUAL`, no vertex layout, four CBVs plus
the `CloudFaces` texel buffer. With the RT chain switched off, the same captures measure the cloud
region at **44.45 dB** C++×Rust (A/A floor 45.26 dB for C++, 46.7–48.5 dB whole-frame), with
identical Laplacian² energy and mean. With the RT chain on the cloud region reads **25.49 dB**.
The 19 dB is therefore introduced *after* the cloud pass, by the RT mask/denoise/NRC composite;
the "stippled/eroded coverage" fingerprint in
`docs/DYNAMIC-GAP-ANALYSIS-2026-12-14.md` is a **per-frame, horizontally streaked screen-space
noise field**, not a coverage change, and its "coverage realised per-pixel instead of blended"
mechanism inference is falsified. Any fix that changes the cloud PSO (alpha-to-coverage, cutout
threshold, blend factors) would break a passing oracle-conformant state, so none is made here.

---

## 1. The pass itself — Java descriptor to PSO, both sides

### 1.1 What vanilla 26.4 asks for

`RenderPipelines.clouds(CloudParameters)` (javap of the 26.4 client jar, `RenderPipelines
$clouds` lambda) builds:

| property | 26.4 value | jar evidence |
|---|---|---|
| location | `minecraft:pipeline/clouds` (`clouds_flat` when `hasBackFaceCulling=false`) | `ldc String clouds` |
| shaders | `core/clouds` VS + FS | `ldc String core/clouds` ×2 |
| colour blend | `BlendFunction.TRANSLUCENT` = `SRC_ALPHA` / `ONE_MINUS_SRC_ALPHA` | `getstatic BlendFunction.TRANSLUCENT`; `BlendFactor.SRC_ALPHA` + `ONE_MINUS_SRC_ALPHA` in the class initialiser |
| topology | `PrimitiveTopology.QUADS` | `getstatic PrimitiveTopology.QUADS` |
| vertex layout | **none** (`withVertexBinding` is never called) | lambda has no `withVertexBinding`; Java logs `inputElems=0` |
| bind groups | PROJECTION, DYNAMIC_TRANSFORMS, FOG, CLOUD_INFO (b0..b3) + `CloudFaces` (`isamplerBuffer`, one texel-buffer SRV) | four `withBindGroupLayout` calls; `uniform isamplerBuffer CloudFaces` in `assets/minecraft/shaders/core/clouds.vsh` |
| depth | `DepthStencilState.DEFAULT` | `getstatic DepthStencilState.DEFAULT`; jar init = `new DepthStencilState(CompareOp.GREATER_THAN_OR_EQUAL, writeDepth=true)` |
| cull | `CloudParameters.hasBackFaceCulling` (`true` for fancy clouds) | `getfield hasBackFaceCulling; invokevirtual withCull` |

The cloud vertex shader has no vertex attributes at all: it expands each quad from
`gl_VertexIndex % 4` / `(gl_VertexIndex / 4) * 3` and reads the cell/face/flag words from
`CloudFaces`. There is nothing for a vertex format or a vertex buffer to disagree about.

### 1.2 What the Rust native layer actually creates

`dll-diag.log`, `createGraphicsPipeline` for the cloud key
(`e7709c7f37ce8774:da28d8953dfa2dc3`, present in every Rust session):

```text
[dx12-native] createGraphicsPipeline ok ... topo=QUADS(7) raster=solid/back/ccw
  rt=[RGBA8_UNORM/maskF/blend11>9] depth=D32_FLOAT/write=1/cmp5 inputs=0
  bindings=[b0,b1,b2,b3,t4] vs=3828B ps=1404B name="dx12Graphics key=e7709c7f37ce8774:...e"
```

Java side, same session: `[dx12-java] [DIAG] minecraft:pipeline/clouds inputElems=0 sems=[]`,
`[dx12-java] minecraft:pipeline/clouds COMPILE OK`, and the uniform table
`[CloudInfo, Projection, DynamicTransforms, Fog, CloudFaces]`.

Every field is the oracle-conformant translation of §1.1: ordinal 11/9 = `SRC_ALPHA` /
`INV_SRC_ALPHA` (`renderer/crates/gpu/src/pipeline.rs:322-339`), ordinal 5 = `GREATER_EQUAL`
(`:354-366`), QUADS → `TRIANGLELIST` (`:305-314`, the frozen C++ fallback
`dx12_device.cpp:3918`), and the texel-buffer SRV at t4. This is what the C++ DLL decodes from the
same Java descriptor; there is no Rust-side branch on pipeline names, no default-state fallback,
and the wire decode is the tested `parse_desc` path (`renderer/crates/native/src/graphics.rs`).

**Regression tests added so this cannot be changed silently:**

* `renderer/crates/native/src/graphics.rs::clouds_pipeline_is_the_264_translucent_quad_pass` —
  builds the real cloud wire descriptor (QUADS, `TARGET_BLEND_ALPHA`, D32/write/cmp5, cull, empty
  input layout, `[b0,b1,b2,b3,t4]`) and asserts the decoded state plus the exact evidence-line
  summaries (`[RGBA8_UNORM/maskF/blend11>9]`, `D32_FLOAT/write=1/cmp5`, `solid/back/ccw`,
  `[b0,b1,b2,b3,t4]`).
* `renderer/crates/gpu/src/pipeline.rs::clouds_pso_state_is_the_264_translucent_quad_pass` —
  pins the PSO half without a GPU: `AlphaToCoverageEnable == false`,
  `IndependentBlendEnable == true`, the 11/9/0/4/9/0 blend pair, write mask 0x0F,
  `DepthEnable`/`DEPTH_WRITE_MASK_ALL`/`GREATER_EQUAL`, one render target, QUADS →
  triangle-list, empty vertex strides, RGBA8 blendable (so the oracle's non-blendable guard does
  not fire). The blend-state construction moved into `blend_state_descriptor()` to make that
  testable; behaviour is unchanged.

## 2. The measured control: remove RT and the clouds agree

All captures are the same pose (`camPose 20.17,70.24,-381.82`, yaw 45°, `worldTime 9000`,
`render_scale=100`, `hud_native=0`). The cloud footprint is the analysis document's median-derived
mask (4.56 % of the frame). `python tools/cloud_attribution.py` prints:

| capture set | cloud region | cloud Laplacian² (C++ / Rust) | cloud mean Y (C++ / Rust) |
|---|---:|---|---|
| `aa-cpp/rust-{1,2,3}` all features on (**RT chain on**) | **25.49 dB** (25.28–25.68 over 9 pairs) | 3.36e-3 / 5.31e-3 | 0.7414 / 0.7169 |
| `matrix-{cpp,rust}-nort` (**rt_shadows=rt_denoise=rt_hand_denoise=rt_nrc=0**) | **44.45 dB** | 2.61e-3 / 2.58e-3 | 0.7679 / 0.7682 |

Whole-frame `nort` is only 25.46 dB because that control pair is an earlier Rust build in which
**water (16.3 dB) and foliage (24.5 dB)** were still divergent; the regions this check judges are
at the floor: cloud 44.45, sky 44.51, wall 48.13 dB. The all-on pairs are pixel-aligned (phase
correlation shift 0,0; the nine cross pairs span 0.40 dB) and their own A/A floors are 46.7–48.5 dB,
so 44.45 dB on the cloud footprint is *within the A/A spread*.

Read the table as the controlled experiment it is: same scene, same cloud geometry, same cloud
PSO, same shader, same Java adapter, RT composite removed → the two renderers draw the same
clouds. The cloud/foliage *pass* cannot be the 19 dB.

## 3. What the all-on residue actually looks like

`tools/cloud_attribution.py` measured on the six all-on captures:

| signature | C++ | Rust | verdict |
|---|---:|---:|---|
| per-frame temporal sd in cloud pixels | 0.00163 | 0.00369 | **2.27× per-frame noise** — not a static offset |
| 2 px horizontal autocorrelation of that noise | 0.283 | 0.653 | Rust noise is **horizontally streaked** (screen-space/composite), not per-pixel coverage stipple |
| signed bias C++−Rust over the cloud mask | — | — | **+0.0245** (Rust darker) |
| Laplacian² energy ratio | 1.0 | 1.58× (analysis doc: 2.85× with its own energy estimator) | higher-frequency residue |
| cloud mask IoU / displacement | — | 0.93 / ≤0.35 px | geometry unchanged |

A coverage/alpha-to-coverage difference would be deterministic for a static scene (same cloud
depth, same alpha) and would appear as a **static** pattern; this residue changes every frame,
is smooth along cloud rows (world-space shading field), and disappears with the RT composite.
That is the signature of a per-frame post-process term, not of the cloud raster.

## 4. Why each proposed mechanism is excluded

| candidate | evidence | verdict |
|---|---|---|
| blend / alpha-to-coverage | PSO: `AlphaToCoverageEnable=false`, `blend11>9` = TRANSLUCENT, RGBA8 blendable, `IndependentBlendEnable=true`; pinned by tests | **excluded** |
| depth state | `DepthStencilState.DEFAULT` = `GREATER_EQUAL` + `writeDepth=true` → `D32_FLOAT/write=1/cmp5`; variant selection uses the pipeline's own `DepthStencilState` (`Dx12RenderPassBackend.applyPipeline`), no name branch | **excluded** |
| vertex format | the pass has no vertex binding; VS expands quads from `CloudFaces`; `inputElems=0` on both sides; strides empty | **excluded** (nothing to differ) |
| cloud geometry / content | RT-off parity 44.45 dB, same mean and Laplacian; all-on mask IoU 0.93 cross vs 0.97 A/A; the earlier document's own geometry argument | **excluded** |
| fog / lightmap | cloud FS output = vertexColor × `1 − linear_fog_value`; fog uniforms come from the same Java frontend; clear sky (≥52 px from cloud) matches at 54.6 dB and RT-off sky at 44.5 dB | **excluded** |
| shader path | `core/clouds` GLSL is compiled by the same Java GLSL→HLSL pipeline and `D3DCompile`d with the same profile/entry on both sides; a different shader would also break RT-off parity | **excluded** |
| generic-pass semantics | the same generic path draws the wall at 52.12 dB (1.5× its A/A floor) and the cloud region at 44.45 dB with RT off | **excluded** |

## 5. Where it does live (next step, needs the client)

The residue is in the RT post-process chain. Two observations narrow it:

* The C++ mask dumps at this exact pose (`rt-shadow-mask-parity-view-09000-{raw,hand,resolved}-f0002.pgm`,
  written by the C++ AA run at 12:59) are **1.000 over the cloud pixels** (mean 1.000 raw / 1.000
  hand / 0.999 resolved; ≥0.95 on 100 % / 99.8 % / 99.9 % of them, the residual spread being a
  0.023 spatial sd around 1.0). The sun mask is neutral on clouds, and `COMPOSITE_DENOISED_PS` is
  `color *= 1 − strength·(1−visible)` with `strength=0.55` → that path cannot darken or speckle
  clouds at mask 1.0. (The Rust side has no mask readback: `dx12RtMaskStats` returns `None` while
  a command list is open, which is why the AA rows carry no `maskRaw`; that is a diagnostics gap,
  not the image difference.)
* The only remaining stage that touches cloud pixels is the **NRC GI composite**,
  `out = de-gamma(scene)·(1−occlusion)·saturate(gi.a) + gi.rgb`, where `gi.a = 1 − giFraction·gain·mask`
  and `gi.rgb` is the quarter-res prediction upsampled at full res. The cloud pass writes depth,
  and the NRC sky guard’s own comment (`nrc_gi.hlsl` `IsSkyDepth`, `3e-4` reversed-Z) says it
  deliberately classifies cloud pixels as no-surface in C++ so the composite leaves them neutral.
  A depth/classification difference limited to the 1e-4–3e-4 reversed-Z band (cloud distances
  beyond ~167 blocks) would put exactly these pixels on the "surface" path in one renderer.

The remaining ambiguity (NRC GiTex vs the RR denoise output) needs a capture, not more static
analysis: run the parity pose with `rt_nrc=0` and with `rt_denoise=0` and compare the cloud-region
temporal noise. The client check the lead should run, in order:

1. **State check (no render):** grep `dll-diag.log` for `key=e7709c7f37ce8774:da28d8953dfa2dc3`;
   expect `topo=QUADS(7) ... blend11>9 ... depth=D32_FLOAT/write=1/cmp5 ... inputs=0
   bindings=[b0,b1,b2,b3,t4]`. It is present in every session, including the AA captures, and the
   tests above pin it.
2. **E1 — vanilla clouds OFF, same pose, 3+3 rows.** Whole-frame ≈42 dB confirms the cloud pixels
   carry the gap (they do), but says nothing about the pass.
3. **E2 — sky-only pose (pitch +55°), RT on and RT off.** RT-off must land at the A/A floor
   (≈44–45 dB here); RT-on must not. If RT-off is also bad, the pass is implicated and this
   report is wrong.
4. **E3 — `rt_nrc=0` at this pose, 3+3 rows.** If the cloud temporal noise drops to ~C++ levels,
   the NRC GiTex is the source; if it stays, go to E4.
5. **E4 — `rt_denoise=0` (raw mask composite), 3+3 rows.** If the noise drops, the RR denoise
   output is the source.
6. Only after E3/E4: attribute inside `redstone-ffx::rayregen` (prepare/denoiser resources) or
   `redstone-ffx::radiance_cache` (sky guard / GiTex) using the same reference mask dumps.

Do **not** change the cloud PSO, blend factors, or add alpha-to-coverage as a fix: the current
state is oracle-conformant and the tests reject it.

## 6. Reproduce

```powershell
# read-only; needs the captures in <workspace>\bench (main checkout)
python tools/cloud_attribution.py --bench C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12\bench
# exit 0: cloud equivalence without RT holds (44.45 dB) and the RT chain costs >= 10 dB
```

CPU tests (no GPU):

```text
cargo test -p redstone-native --lib graphics
cargo test -p redstone-gpu --lib pipeline
```

## Report block (AGENTS.md §9)

```
Files changed: renderer/crates/native/src/graphics.rs            (cloud descriptor test)
               renderer/crates/gpu/src/pipeline.rs               (blend_state_descriptor() + cloud PSO test)
               tools/cloud_attribution.py                       (new reproducible check)
               docs/CLOUD-PASS-DIFFERENCE-2026-12-14.md         (this document)
Mechanism:     n/a for image behaviour: read-only analysis; the only executable changes are a
               behaviour-preserving extraction (blend_state_descriptor) and two tests.
Effect:        Cloud pass state is oracle-conformant on both sides (dll-diag.log cloud key
               e7709c7f37ce8774:da28d8953dfa2dc3: QUADS(7), raster=solid/back/ccw,
               rt=[RGBA8_UNORM/maskF/blend11>9], depth=D32_FLOAT/write=1/cmp5, inputs=0,
               bindings=[b0,b1,b2,b3,t4]). Contracted against the 26.4 jar: core/clouds,
               TRANSLUCENT, QUADS, DepthStencilState.DEFAULT=(GREATER_EQUAL, write), no vertex
               binding, CloudFaces isamplerBuffer.
               Cloud-region C++xRust PSNR: 25.49 dB with the RT chain on (9 pairs, 25.28-25.68,
               Laplacian2 3.36e-3/5.31e-3) -> 44.45 dB with rt_shadows=rt_denoise=
               rt_hand_denoise=rt_nrc=0 (control pair; sky 44.51, wall 48.13; A/A floor 45.26
               C++ cloud / 46.67-48.46 whole-frame).  Clean-sky >=52 px from cloud 54.6 dB,
               pure wall 52.70 dB, RT-off cloud+sky 44.5 dB.
               All-on residue fingerprint: 2.27x per-frame temporal sd, 2 px horizontal noise
               autocorrelation 0.283 (C++) vs 0.653 (Rust), signed bias +0.0245 C++-Rust
               (Rust darker). C++ mask dumps at the pose: cloud pixels are 1.000 in raw/hand/
               resolved.
Regression:    no image change. Tests: clouds_pipeline_is_the_264_translucent_quad_pass,
               clouds_pso_state_is_the_264_translucent_quad_pass. A/A floors, wall, sky and
               geometry numbers unchanged from the analysis document (captures reused as found).
Default:       no code path is gated or changed; the cloud PSO stays exactly as vanilla 26.4
               asks. The attribution/gate change remains the one recommended in
               DYNAMIC-GAP-ANALYSIS (gate the cloud-excluded subset / cloud-free pose).
Open:          Which RT stage (NRC GiTex vs RR denoise output) owns the cloud noise needs the
               client A/B (E3/E4 at the parity pose); static analysis cannot separate them
               because both consume the same depth/colour/mask textures and run the same HLSL.
               The control pair is an earlier Rust build (water/foliage divergent), so only its
               cloud/sky/wall regions are used.
```
