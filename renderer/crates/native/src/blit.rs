//! Fullscreen scaled blit for the W3 surface present path (`dx12BlitSurface`).
//!
//! The oracle's `blitSurfaceReal` has two branches for a non-null source: a
//! `CopyTextureRegion` when the source size/format match the acquired back buffer, and the
//! P22 fullscreen-quad draw otherwise (`native/src/dx12_surface.cpp:1497-1617`,
//! `initBlitPipeline`/`blitBindSourceTexture` at `dx12_device.cpp:6207-6577`). The copy
//! cannot scale and cannot convert format, so `render_scale != 100` (the shipped
//! `render_scale=67` profile) needs the draw.
//!
//! This module is that draw for W3: one lazily compiled fullscreen-triangle pipeline per
//! back-buffer format, sampling the source with the oracle's linear/clamp static sampler.
//! The pipeline itself is a W2 [`GraphicsPipeline`] (`D3DCompile` through
//! [`crate::graphics::compile_stage`], the `CreateInfo`-identity `PipelineCache`, the
//! `RootSignatureCache` plan and the push-descriptor ring), so there is no second descriptor
//! or PSO machinery here. The two calls the W2 recording API cannot express are the swapchain
//! back-buffer side (`RTV` + `DrawInstanced`), exactly like [`crate::surface_raw`]: they are
//! recorded through the public [`ForeignDispatch`] list guard, whose `Drop` invalidates the
//! W2 draw-state cache, so no foreign state survives into the next draw.
//!
//! The same machinery also composites the `hud_native` GUI overlay (`dx12SetHudOverlay`): a
//! second [`BlitVariant`] of the same HLSL — the oracle's `kBlitHudPS` is textually identical to
//! `kBlitPS`; only the blend state differs — with the oracle's premultiplied-alpha `over` blend
//! (`ONE`/`INV_SRC_ALPHA`, `dx12_device.cpp:6342-6358`). [`record_hud_composite`] reuses
//! [`record_scaled_blit`]'s recorder, so the overlay costs one extra blend-enabled PSO per
//! back-buffer format and one draw, not a second renderer.
//!
//! **Deliberately not here (W5):** FSR 4 / DLSS / XeSS upscalers, CAS sharpening and the
//! HDR10 SDR→PQ transfer. The generated PSOs for the HDR10 back buffer (world **and** overlay)
//! write the sampled normalized values straight into `R10G10B10A2_UNORM` with no PQ; that is the
//! same "no colour-accurate HDR claim" the W3 readback makes (`JNI-BRIDGE.md` §7 #17) and is the
//! documented SDR-only fallback for the overlay (`JNI-BRIDGE.md` §6.7), tracked in
//! `JNI-BRIDGE.md` §7.1 gap 4 / §10.
//!
//! UV orientation: `tc` is `(0,0)` at the top-left of the attachment, matching the D3D
//! texture convention and the oracle's quad (`(-1,1) -> (0,0)`, `dx12_device.cpp:6416-6421`).
//! A source is therefore presented upright, never Y-flipped.

#![allow(unsafe_code)] // the back-buffer viewport/RTV/draw calls are raw D3D12 COM calls.

use std::collections::HashMap;
use std::sync::Arc;

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::{
    BindingKind, BlendState, CbvSrvUavHeap, ColorTargetDescription, CullMode, Device, DrawBinding,
    FillMode, GpuFormat, GraphicsPipeline, GraphicsPipelineDesc, PipelineCache, PrimitiveTopology,
    RasterizerState, ResourceState, ResourceUse, RootSignatureCache, ShaderBinding, Texture,
};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_VIEWPORT, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
};

use crate::graphics;
use crate::state::BridgeError;
use crate::surface_raw;

/// The HLSL fullscreen-triangle vertex shader.
///
/// Three `SV_VertexID` vertices cover the whole attachment (`(-1,1)`, `(3,1)`, `(-1,-3)`), so
/// the draw needs no vertex or index buffer (`DrawInstanced(3, 1, 0, 0)`). `tc` is the
/// interpolated `(0,0)`..`(1,1)` corner UV: `(0,0)` is the **top-left** of the target, the D3D
/// texture convention and the oracle quad's orientation.
pub(crate) const FULLSCREEN_VS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "VS_OUT main(uint id : SV_VertexID) {\n",
    "    float2 uv = float2((id << 1) & 2, id & 2);\n",
    "    VS_OUT o;\n",
    "    o.pos = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, 0.0f, 1.0f);\n",
    "    o.tc = uv;\n",
    "    return o;\n",
    "}\n",
);

/// The HLSL bilinear present pixel shader.
///
/// `t0`/`s0` are the source SRV and the root signature's `LINEAR`/`CLAMP` static sampler (the
/// oracle's `D3D12_FILTER_MIN_MAG_MIP_LINEAR` + `CLAMP`, `dx12_device.cpp:6249-6262`, selected
/// here by [`BindingKind::SampledImage`]). The GPU rasterizer/ROPs convert the sampled float4
/// into the back-buffer format, which is why a format-mismatched source (`R32G32B32A32_FLOAT`
/// world target -> `R8G8B8A8_UNORM` back buffer) is handled by one draw.
///
/// The `hud_native` overlay samples through this **same** shader: the oracle's `kBlitHudPS` is
/// character-for-character `kBlitPS` (`dx12_blit_shaders.h:60-66`), because the GUI target's RGB
/// is already premultiplied and the blend state does the composite. The sharpen/CAS and HDR10/PQ
/// variants remain W5 (`dx12_blit_shaders.h`).
pub(crate) const FULLSCREEN_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    return srcTex.Sample(blitSampler, IN.tc);\n",
    "}\n",
);

/// The oracle's premultiplied-alpha `over` blend (`CreateBlitPso(…, blend = true, …)`).
///
/// `SrcBlend = ONE`, `DestBlend = INV_SRC_ALPHA` for colour **and** alpha, `ADD` for both
/// (`native/src/dx12_device.cpp:6342-6358`; pinned by the `[dx12-hud] composite ok …
/// blend=premult-alpha` contract in `AGENTS.md` §5). GUI elements are drawn into the
/// transparent-cleared native GUI target with `SRC_ALPHA`/`INV_SRC_ALPHA`, so the target's RGB is
/// already premultiplied; compositing it with `SRC_ALPHA` again would multiply alpha twice and
/// darken text/icon edges (`dx12_blit_shaders.h:56-59`).
///
/// The ordinals are the Java `BlendFactor` ones the bridge uses everywhere (`ONE = 4`,
/// `INV_SRC_ALPHA = 9`, `ADD = 0`; `renderer/crates/gpu/src/pipeline.rs:322-339`).
pub(crate) const PREMULTIPLIED_OVER: BlendState = BlendState {
    src_color: 4, // D3D12_BLEND_ONE
    dst_color: 9, // D3D12_BLEND_INV_SRC_ALPHA
    color_op: 0,  // D3D12_BLEND_OP_ADD
    src_alpha: 4, // D3D12_BLEND_ONE
    dst_alpha: 9, // D3D12_BLEND_INV_SRC_ALPHA
    alpha_op: 0,  // D3D12_BLEND_OP_ADD
};

/// Which fullscreen present variant a PSO is built for.
///
/// Both variants share the vertex/pixel bytecode, the `t0` + `s0` root plan and the
/// `DrawInstanced(3, 1, 0, 0)` geometry; they differ only in the colour target's blend state,
/// which is part of the `CreateInfo` identity, so the `PipelineCache` keeps one PSO per
/// (back-buffer format, variant) exactly like the oracle's `pso`/`psoHud` pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BlitVariant {
    /// The world present (`dx12BlitSurface`): the sampled source replaces the back buffer.
    Present,
    /// The `hud_native` overlay: premultiplied-alpha `over` onto the world image.
    Hud,
}

/// The `GpuFormat` ordinal of a supported back-buffer DXGI format.
///
/// Only the two swapchain formats `SURFACE.md` §4.1 pins are supported: SDR
/// `R8G8B8A8_UNORM` (ordinal 6) and HDR10 `R10G10B10A2_UNORM` (ordinal 48). Both are 4 B/texel
/// and legal render-target formats, which is what the PSO needs.
fn back_buffer_format(format: DXGI_FORMAT) -> Option<GpuFormat> {
    let ordinal = match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => 6,
        DXGI_FORMAT_R10G10B10A2_UNORM => 48,
        _ => return None,
    };
    GpuFormat::try_new(ordinal).ok()
}

/// The evidence label of a back-buffer format.
pub(crate) fn format_label(format: DXGI_FORMAT) -> &'static str {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => "R8G8B8A8_UNORM",
        DXGI_FORMAT_R10G10B10A2_UNORM => "R10G10B10A2_UNORM",
        _ => "unsupported",
    }
}

/// Why a scaled blit could not be built or recorded.
///
/// Every variant is fail-soft at the JNI boundary: `dx12BlitSurface` returns `void`, so the
/// bridge logs the reason and records the oracle's black clear instead (a defined frame). The
/// variants separate the causes so the evidence line names the concrete step.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BlitError {
    /// The back-buffer format is not one of the two swapchain formats.
    #[error(
        "back-buffer DXGI format {0} has no fullscreen blit PSO (supported: \
         R8G8B8A8_UNORM=28, R10G10B10A2_UNORM=24)"
    )]
    UnsupportedFormat(i32),
    /// `D3DCompile` rejected the embedded HLSL (a build defect, not a runtime input).
    #[error("blit shader compile failed: {0}")]
    Compile(String),
    /// `CreateRootSignature`/`CreateGraphicsPipelineState` failed (logged once, then no retry
    /// for that format so a broken driver cannot compile every frame).
    #[error("blit pipeline creation failed: {0}")]
    Pipeline(String),
}

/// The lazily created fullscreen blit pipelines, one per back-buffer format.
///
/// The first scaled blit compiles the two shaders through the existing
/// [`crate::graphics::compile_stage`] path and asks the session's `PipelineCache` for the PSO
/// (keyed by `CreateInfo` identity); later blits reuse the `Arc`. A failure is remembered
/// (compile error, or a per-format PSO failure) so the per-frame path never retries and never
/// recompiles.
#[derive(Default)]
pub(crate) struct BlitPipelines {
    vs_bytecode: Option<Vec<u8>>,
    ps_bytecode: Option<Vec<u8>>,
    compile_error: Option<String>,
    pipelines: HashMap<(i32, BlitVariant), Arc<GraphicsPipeline>>,
    failed: HashMap<(i32, BlitVariant), String>,
}

impl BlitPipelines {
    /// The `variant` pipeline for `target`, compiling and creating it on first use.
    pub(crate) fn pipeline_for(
        &mut self,
        device: &Device,
        pipelines: &mut PipelineCache,
        roots: &mut RootSignatureCache,
        target: DXGI_FORMAT,
        variant: BlitVariant,
    ) -> Result<Arc<GraphicsPipeline>, BlitError> {
        let key = (target.0, variant);
        if let Some(pipeline) = self.pipelines.get(&key) {
            return Ok(Arc::clone(pipeline));
        }
        if let Some(error) = self.failed.get(&key) {
            return Err(BlitError::Pipeline(error.clone()));
        }
        if let Some(error) = &self.compile_error {
            return Err(BlitError::Compile(error.clone()));
        }
        let Some(format) = back_buffer_format(target) else {
            return Err(BlitError::UnsupportedFormat(target.0));
        };
        if self.vs_bytecode.is_none() {
            let vs = graphics::compile_stage("vertex", FULLSCREEN_VS.as_bytes(), "vs_5_1");
            let ps = graphics::compile_stage("fragment", FULLSCREEN_PS.as_bytes(), "ps_5_1");
            match (vs, ps) {
                (Ok(vs), Ok(ps)) => {
                    self.vs_bytecode = Some(vs);
                    self.ps_bytecode = Some(ps);
                }
                (Err(error), _) | (_, Err(error)) => {
                    let text = error.to_string();
                    self.compile_error = Some(text.clone());
                    redstone_diag::log(
                        Level::Error,
                        format!(
                            "[dx12-blit] fullscreen blit shader compile failed: {error} (the \
                             scaled path and the HUD composite stay unavailable for this process; \
                             the back buffer is cleared instead)"
                        ),
                    );
                    counter!("native.surface.blit.scaled_compile_failed").inc();
                    return Err(BlitError::Compile(text));
                }
            }
        }
        let (Some(vs_bytecode), Some(ps_bytecode)) =
            (self.vs_bytecode.clone(), self.ps_bytecode.clone())
        else {
            // Unreachable: the block above fills both or records `compile_error` and returns.
            return Err(BlitError::Compile(
                "blit shader bytecode is missing".to_owned(),
            ));
        };
        let vs_len = vs_bytecode.len();
        let ps_len = ps_bytecode.len();
        let desc = match variant {
            BlitVariant::Present => {
                fullscreen_pipeline_desc(format, vs_bytecode, ps_bytecode, target)
            }
            BlitVariant::Hud => hud_pipeline_desc(format, vs_bytecode, ps_bytecode, target),
        };
        match pipelines.get_or_create(device, &desc, roots) {
            Ok(pipeline) => {
                match variant {
                    BlitVariant::Present => {
                        evidence(format!(
                            "[dx12-blit] fullscreen blit pipeline ok rt={} fmt={} pso=0x{:X} \
                             srv_table=0 sampler=LinearClamp topology=TRIANGLES draw=3 vertices \
                             vs={vs_len}B ps={ps_len}B (FSR/CAS are W5)",
                            format_label(target),
                            target.0,
                            pipeline.pso_identity(false) as usize,
                        ));
                        counter!("native.surface.blit.scaled_pipeline").inc();
                    }
                    BlitVariant::Hud => {
                        evidence(format!(
                            "[dx12-hud] composite pipeline ok rt={} fmt={} pso=0x{:X} \
                             blend=premult-alpha src=ONE dst=INV_SRC_ALPHA srv_table=0 \
                             sampler=LinearClamp draw=3 vertices vs={vs_len}B ps={ps_len}B \
                             (HDR10: SDR-only fallback, no PQ until W5)",
                            format_label(target),
                            target.0,
                            pipeline.pso_identity(false) as usize,
                        ));
                        counter!("native.surface.hud.pipeline").inc();
                    }
                }
                self.pipelines.insert(key, Arc::clone(&pipeline));
                Ok(pipeline)
            }
            Err(error) => {
                let text = error.to_string();
                self.failed.insert(key, text.clone());
                let what = match variant {
                    BlitVariant::Present => "fullscreen blit PSO",
                    BlitVariant::Hud => "HUD composite PSO",
                };
                redstone_diag::log(
                    Level::Error,
                    format!(
                        "[dx12-blit] {what} for rt={} fmt={} failed: {error} (the back buffer is \
                         cleared instead)",
                        format_label(target),
                        target.0,
                    ),
                );
                match variant {
                    BlitVariant::Present => {
                        counter!("native.surface.blit.scaled_pso_failed").inc();
                    }
                    BlitVariant::Hud => {
                        counter!("native.surface.hud.pso_failed").inc();
                    }
                }
                Err(BlitError::Pipeline(text))
            }
        }
    }
}

/// The captured `CreateInfo` of the fullscreen blit pipeline.
///
/// One `SampledImage` binding at `t0` gives the W2 root signature exactly the oracle's layout:
/// one SRV descriptor table plus a static `LINEAR`/`CLAMP` sampler (`s0`,
/// `dx12_device.cpp:6213-6284`). There is no vertex input (the triangle comes from
/// `SV_VertexID`) and no depth attachment (the back buffer is a bare RTV).
fn fullscreen_pipeline_desc(
    format: GpuFormat,
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    target: DXGI_FORMAT,
) -> GraphicsPipelineDesc {
    fullscreen_pipeline_desc_with(
        format,
        vs_bytecode,
        ps_bytecode,
        None,
        format!("dx12Blit rt={}", format_label(target)),
    )
}

/// The captured `CreateInfo` of the `hud_native` overlay composite pipeline.
///
/// The identical root plan and geometry as the present blit, with the colour target's blend
/// state set to [`PREMULTIPLIED_OVER`] — the oracle's `psoHud` (`createBlitPso(hudBlob, "hud",
/// /*blend=*/true, DXGI_FORMAT_R8G8B8A8_UNORM, psoHud)` and its `psoHdrHud` sibling on
/// `R10G10B10A2_UNORM`, `dx12_device.cpp:6402-6411`).
fn hud_pipeline_desc(
    format: GpuFormat,
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    target: DXGI_FORMAT,
) -> GraphicsPipelineDesc {
    fullscreen_pipeline_desc_with(
        format,
        vs_bytecode,
        ps_bytecode,
        Some(PREMULTIPLIED_OVER),
        format!("dx12BlitHud rt={}", format_label(target)),
    )
}

/// The shared body of the two fullscreen `CreateInfo`s: one opaque-or-blended colour target,
/// triangle list, no vertex input, `t0` + static `LINEAR`/`CLAMP` `s0`, cull off.
fn fullscreen_pipeline_desc_with(
    format: GpuFormat,
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    blend: Option<BlendState>,
    name: String,
) -> GraphicsPipelineDesc {
    let color_target = match blend {
        Some(blend) => ColorTargetDescription::blended(format, blend),
        None => ColorTargetDescription::opaque(format),
    };
    GraphicsPipelineDesc::new(vs_bytecode, ps_bytecode)
        .with_color_targets(vec![color_target])
        .with_topology(PrimitiveTopology::Triangles)
        .with_bindings(vec![ShaderBinding::new(BindingKind::SampledImage, 0)])
        .with_rasterizer(RasterizerState {
            fill: FillMode::Solid,
            // The oracle's fullscreen quad runs with `CULL_MODE_NONE` (`dx12_device.cpp:6362`);
            // a fullscreen triangle has no meaningful back face and a cull-on PSO would be at
            // the mercy of the winding convention.
            cull: CullMode::None,
            front_counter_clockwise: false,
        })
        .with_name(name)
}

/// The swapchain back-buffer side of one scaled present.
pub(crate) struct ScaledBackBuffer<'a> {
    /// The acquired flip-model back buffer (`Surface::back_buffer(index)`).
    pub(crate) back_buffer: &'a ID3D12Resource,
    /// The surface's persistent RTV for that back buffer.
    pub(crate) rtv: D3D12_CPU_DESCRIPTOR_HANDLE,
    /// Back-buffer width in texels (the full-attachment viewport/scissor).
    pub(crate) width: u32,
    /// Back-buffer height in texels.
    pub(crate) height: u32,
}

/// The static error/warning labels of one fullscreen sample recording.
///
/// [`BridgeError`] carries a `&'static str` kind, so the shared recorder takes its labels as
/// constants instead of formatted strings; the two callers ([`record_scaled_blit`] and
/// [`record_hud_composite`]) differ only in these labels, the pipeline's blend state and the
/// counter they bump.
struct SampleLabels {
    /// `no_open_list` op name (the `CommandError::NoOpenList` payload).
    op: &'static str,
    /// Source transition into the shader-resource state.
    transition: &'static str,
    /// `set_pipeline`.
    pipeline: &'static str,
    /// Source SRV creation.
    srv: &'static str,
    /// `push_descriptors`.
    push: &'static str,
    /// Warning prefix when the end-of-recording `COMMON` restore fails.
    restore: &'static str,
}

/// The world present blit's labels.
const SCALED_BLIT_LABELS: SampleLabels = SampleLabels {
    op: "blitSurface: scaled blit",
    transition: "blitSurface: source transition (shader-read)",
    pipeline: "blitSurface: setPipeline",
    srv: "blitSurface: source SRV",
    push: "blitSurface: pushDescriptors (source SRV)",
    restore: "source COMMON restore failed after the scaled blit",
};

/// The `hud_native` overlay composite's labels.
const HUD_COMPOSITE_LABELS: SampleLabels = SampleLabels {
    op: "hudComposite",
    transition: "hudComposite: overlay transition (shader-read)",
    pipeline: "hudComposite: setPipeline",
    srv: "hudComposite: overlay SRV",
    push: "hudComposite: pushDescriptors (overlay SRV)",
    restore: "overlay COMMON restore failed after the composite",
};

/// Record one fullscreen sample draw of `source` into the acquired back buffer.
///
/// The order mirrors `blitSurfaceReal`'s P22 block (`dx12_surface.cpp:1534-1617,1734-1737`):
///
/// 1. source to the shader-resource state through the W2 tracker
///    (`ResourceUse::ShaderRead` = `NON_PIXEL_SHADER_RESOURCE | PIXEL_SHADER_RESOURCE`, the
///    oracle's `blitBindSourceTexture` target, so a pass that left it as a render target is
///    legal);
/// 2. `set_pipeline` (root signature + PSO + topology) and `push_descriptors` (the source SRV
///    copied into this frame's ring slot and the SRV table bound — the W2 `pushDescriptors`
///    path, not a second descriptor cache);
/// 3. back buffer `COMMON -> RENDER_TARGET`, full-attachment viewport/scissor,
///    `OMSetRenderTargets`, `DrawInstanced(3, 1, 0, 0)`, back buffer `-> COMMON`;
/// 4. source `-> COMMON` (the oracle's step 7: the next frame's GUI/world pass starts from
///    `COMMON`).
///
/// The raw block is recorded through [`ForeignDispatch`]; its `Drop` invalidates the W2
/// draw-state cache, so the next `set_pipeline`/`push_descriptors`/draw re-issues its state
/// instead of trusting a fast path. Every fallible call happens **before** the first back-buffer
/// barrier, so a failure here leaves the back buffer untouched and the caller can still record
/// the oracle's black clear as a defined fallback frame.
fn record_fullscreen_sample(
    context: &mut CommandContext,
    device: &Device,
    srv_heap: &mut CbvSrvUavHeap,
    labels: &SampleLabels,
    pipeline: &Arc<GraphicsPipeline>,
    source: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
) -> Result<(), BridgeError> {
    // 1. Source -> shader resource (the oracle's `blitBindSourceTexture`, 6513-6516).
    context
        .transition_texture(source, ResourceUse::ShaderRead)
        .map_err(|source| BridgeError::Command {
            kind: labels.transition,
            source,
        })?;
    // 2. PSO + root signature, then the SRV written into the frame's push ring.
    context
        .set_pipeline(pipeline, false)
        .map_err(|source| BridgeError::Command {
            kind: labels.pipeline,
            source,
        })?;
    let view = srv_heap
        .create_texture_srv(device, source, 0, 1)
        .map_err(|source| BridgeError::Descriptor {
            kind: labels.srv,
            source,
        })?;
    let pushed = context.push_descriptors(
        device,
        &[DrawBinding::Texture {
            texture: source,
            view: &view,
        }],
    );
    // The descriptor was copied into the ring reservation, so the persistent slot can go back
    // immediately (a per-frame allocation would otherwise drain the session SRV heap).
    if let Err(error) = srv_heap.release(&view) {
        diag!(
            Level::Warn,
            "[dx12-blit] releasing a transient fullscreen SRV slot failed: {error}"
        );
    }
    pushed.map_err(|source| BridgeError::Command {
        kind: labels.push,
        source,
    })?;

    // 3. The swapchain back-buffer side through the raw-list guard.
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(surface_raw::no_open_list(labels.op));
        };
        surface_raw::transition(
            list,
            back_buffer.back_buffer,
            ResourceState::COMMON,
            ResourceState::RENDER_TARGET,
        );
        let viewport = D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: back_buffer.width as f32,
            Height: back_buffer.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let scissor = RECT {
            left: 0,
            top: 0,
            right: back_buffer.width as i32,
            bottom: back_buffer.height as i32,
        };
        // SAFETY: the list is open (checked), the RTV belongs to the live surface that owns the
        // back buffer, the viewport/scissor cover the whole attachment, the descriptor table and
        // PSO were bound above on this same list, and the triangle has no vertex buffer.
        let rtv = back_buffer.rtv;
        unsafe {
            list.OMSetRenderTargets(
                1,
                Some(&rtv as *const D3D12_CPU_DESCRIPTOR_HANDLE),
                false,
                None,
            );
            list.RSSetViewports(&[viewport]);
            list.RSSetScissorRects(&[scissor]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        surface_raw::transition(
            list,
            back_buffer.back_buffer,
            ResourceState::RENDER_TARGET,
            ResourceState::COMMON,
        );
    }

    // 4. Source -> COMMON (oracle step 7). The tracker's end-of-list restore would do this
    // anyway; the explicit barrier keeps the source's state observable by the next recording
    // and matches the oracle's ordering. A failure here cannot un-draw the frame, so it is a
    // warning rather than a reason to clear over it.
    if let Err(error) = context.transition_texture(source, ResourceUse::Common) {
        diag!(
            Level::Warn,
            "[dx12-blit] {}: {error} (the end-of-list restore still covers it)",
            labels.restore
        );
    }
    Ok(())
}

/// Record one fullscreen scaled present into the acquired back buffer.
///
/// The pipeline is [`BlitVariant::Present`]: blend disabled, so the sampled source replaces the
/// back buffer (the `render_scale != 100` world present).
pub(crate) fn record_scaled_blit(
    context: &mut CommandContext,
    device: &Device,
    srv_heap: &mut CbvSrvUavHeap,
    pipeline: &Arc<GraphicsPipeline>,
    source: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
) -> Result<(), BridgeError> {
    record_fullscreen_sample(
        context,
        device,
        srv_heap,
        &SCALED_BLIT_LABELS,
        pipeline,
        source,
        back_buffer,
    )?;
    counter!("native.surface.blit.scaled").inc();
    Ok(())
}

/// Record the `hud_native` overlay composite over the frame the world blit just wrote.
///
/// This is the oracle's HUD-after-upscale step (`dx12_surface.cpp:1681-1715`): once the
/// back buffer holds the full-resolution world image (the scaled sampling blit or the exact-size
/// copy), the native-resolution GUI colour target is drawn over it with the
/// [`PREMULTIPLIED_OVER`] blend, so the overlay lands at display resolution instead of being
/// upscaled with the world (`hud_native=1`). The GUI target's texels outside the drawn GUI are
/// transparent black (`Dx12HudTarget` clears to `0,0,0,0`), so `over` leaves those pixels of the
/// world untouched.
///
/// Mechanics are identical to the world blit — same vertex shader, same `t0` + `LINEAR`/`CLAMP`
/// sampler, same full-attachment viewport/scissor, no Y flip, source `->` `COMMON` afterwards —
/// and are recorded by [`record_fullscreen_sample`]. **Ordering contract:** the world blit
/// writes the back buffer first, this draw follows on the same open list, and only then does
/// Java submit/present; the composite therefore never reads a half-written frame and the
/// back buffer is back in `COMMON` before the present.
pub(crate) fn record_hud_composite(
    context: &mut CommandContext,
    device: &Device,
    srv_heap: &mut CbvSrvUavHeap,
    pipeline: &Arc<GraphicsPipeline>,
    overlay: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
) -> Result<(), BridgeError> {
    record_fullscreen_sample(
        context,
        device,
        srv_heap,
        &HUD_COMPOSITE_LABELS,
        pipeline,
        overlay,
        back_buffer,
    )?;
    counter!("native.surface.hud.composite_recorded").inc();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba8() -> GpuFormat {
        GpuFormat::try_new(6).expect("RGBA8_UNORM ordinal")
    }

    #[test]
    fn only_the_two_swapchain_formats_have_a_blit_pso() {
        assert_eq!(
            back_buffer_format(DXGI_FORMAT_R8G8B8A8_UNORM).map(GpuFormat::ordinal),
            Some(6)
        );
        assert_eq!(
            back_buffer_format(DXGI_FORMAT_R10G10B10A2_UNORM).map(GpuFormat::ordinal),
            Some(48)
        );
        assert_eq!(
            back_buffer_format(
                windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R16G16B16A16_FLOAT
            ),
            None
        );
        assert_eq!(format_label(DXGI_FORMAT_R8G8B8A8_UNORM), "R8G8B8A8_UNORM");
        assert_eq!(
            format_label(DXGI_FORMAT_R10G10B10A2_UNORM),
            "R10G10B10A2_UNORM"
        );
    }

    #[test]
    fn the_blit_descriptor_is_one_sampled_image_with_a_linear_clamp_static_sampler() {
        let desc = fullscreen_pipeline_desc(
            rgba8(),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        // One opaque colour target with the back-buffer format, no depth, triangle list.
        assert_eq!(desc.color_targets().len(), 1);
        assert_eq!(
            desc.color_targets()[0].format.map(GpuFormat::ordinal),
            Some(6)
        );
        assert_eq!(desc.color_targets()[0].write_mask, 0x0F);
        assert!(desc.color_targets()[0].blend.is_none());
        assert!(desc.depth().is_none());
        assert_eq!(desc.topology(), PrimitiveTopology::Triangles);
        // The fullscreen triangle has no vertex input at all.
        assert!(desc.vertex_elements().is_empty());
        assert_eq!(desc.render_target_count(), 1);
        // Exactly the oracle's root signature: one SRV table + LINEAR/CLAMP s0, no CBV,
        // no UAV, no root constants.
        let plan = desc.root_signature_plan().expect("root signature plan");
        assert_eq!(plan.cbv_count(), 0);
        assert_eq!(plan.uav_count(), 0);
        assert_eq!(plan.srv_registers(), &[0]);
        assert_eq!(
            plan.static_samplers(),
            &[(0, redstone_gpu::StaticSamplerPreset::LinearClamp)]
        );
        assert_eq!(plan.layout().srv_table, Some(0));
        assert_eq!(plan.layout().uav_table, None);
        assert_eq!(plan.layout().root_constants, None);
        // Cull is off (the oracle's fullscreen quad) and the PSO's rasterizer sees it.
        assert_eq!(desc.rasterizer().cull, CullMode::None);
    }

    #[test]
    fn the_hdr10_variant_is_a_separate_pso_identity() {
        let sdr = fullscreen_pipeline_desc(
            rgba8(),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        let hdr = fullscreen_pipeline_desc(
            GpuFormat::try_new(48).expect("R10G10B10A2_UNORM ordinal"),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R10G10B10A2_UNORM,
        );
        assert_eq!(
            sdr.color_targets()[0].format.map(GpuFormat::ordinal),
            Some(6)
        );
        assert_eq!(
            hdr.color_targets()[0].format.map(GpuFormat::ordinal),
            Some(48)
        );
        assert_ne!(
            redstone_gpu::PipelineKey::of(&sdr),
            redstone_gpu::PipelineKey::of(&hdr),
            "the RTV format must separate the SDR and HDR10 cache entries"
        );
        assert_eq!(hdr.name(), Some("dx12Blit rt=R10G10B10A2_UNORM"));
    }

    #[test]
    fn the_fullscreen_vertex_shader_covers_the_attachment_without_vertex_buffers() {
        // The triangle is three SV_VertexID vertices; the shader must not declare an input
        // layout the W2 PSO would need a vertex buffer for.
        assert!(FULLSCREEN_VS.contains("SV_VertexID"));
        assert!(!FULLSCREEN_VS.contains("POSITION"));
        // Top-left texture orientation: uv 0,0 must produce clip-space top-left (-1, +1).
        assert!(FULLSCREEN_VS.contains("1.0f - uv.y * 2.0f"));
        assert!(FULLSCREEN_PS.contains("register(t0, space0)"));
        assert!(FULLSCREEN_PS.contains("register(s0, space0)"));
        assert!(FULLSCREEN_PS.contains("Sample(blitSampler, IN.tc)"));
        // No Y-flip in the sampling UV (the oracle presents the source upright).
        assert!(!FULLSCREEN_PS.contains("1.0f - IN.tc.y"));
    }

    #[test]
    fn the_hud_variant_is_premultiplied_alpha_over_the_world_image() {
        let desc = hud_pipeline_desc(
            rgba8(),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        // One colour target, same back-buffer format, but with the oracle's blend enabled:
        // ONE / INV_SRC_ALPHA for both colour and alpha, ADD for both (dx12_device.cpp:6342-6358).
        assert_eq!(desc.color_targets().len(), 1);
        assert_eq!(
            desc.color_targets()[0].format.map(GpuFormat::ordinal),
            Some(6)
        );
        assert_eq!(desc.color_targets()[0].write_mask, 0x0F);
        assert_eq!(desc.color_targets()[0].blend, Some(PREMULTIPLIED_OVER));
        let blend = desc.color_targets()[0].blend.expect("blend state");
        // The Java BlendFactor ordinals the W2 PSO maps to D3D12: ONE=4, INV_SRC_ALPHA=9, ADD=0.
        assert_eq!(
            blend.src_color, 4,
            "SrcBlend must be ONE (premultiplied source)"
        );
        assert_eq!(blend.dst_color, 9, "DestBlend must be INV_SRC_ALPHA");
        assert_eq!(blend.color_op, 0, "BlendOp must be ADD");
        assert_eq!(blend.src_alpha, 4);
        assert_eq!(blend.dst_alpha, 9);
        assert_eq!(blend.alpha_op, 0);
        // The overlay is the same draw as the world blit: same root plan, same geometry, no
        // depth, cull off.
        let plan = desc.root_signature_plan().expect("root signature plan");
        assert_eq!(plan.cbv_count(), 0);
        assert_eq!(plan.uav_count(), 0);
        assert_eq!(plan.srv_registers(), &[0]);
        assert_eq!(
            plan.static_samplers(),
            &[(0, redstone_gpu::StaticSamplerPreset::LinearClamp)]
        );
        assert!(desc.vertex_elements().is_empty());
        assert_eq!(desc.topology(), PrimitiveTopology::Triangles);
        assert_eq!(desc.rasterizer().cull, CullMode::None);
        assert_eq!(desc.name(), Some("dx12BlitHud rt=R8G8B8A8_UNORM"));
    }

    #[test]
    fn the_blend_state_separates_the_present_and_hud_cache_entries() {
        // Same HLSL, same format: only the blend state differs, so the PSO identity must differ
        // or `PipelineCache` would hand the world blit the overlay's blended PSO (and vice versa).
        let present = fullscreen_pipeline_desc(
            rgba8(),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        let hud = hud_pipeline_desc(
            rgba8(),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        assert_ne!(
            redstone_gpu::PipelineKey::of(&present),
            redstone_gpu::PipelineKey::of(&hud),
            "blend enable/state is part of the CreateInfo identity"
        );
        // The HDR10 overlay variant has the 10-bit RTV format and a distinct identity too.
        let hud_hdr = hud_pipeline_desc(
            GpuFormat::try_new(48).expect("R10G10B10A2_UNORM ordinal"),
            vec![1, 2, 3],
            vec![4, 5, 6],
            DXGI_FORMAT_R10G10B10A2_UNORM,
        );
        assert_eq!(
            hud_hdr.color_targets()[0].format.map(GpuFormat::ordinal),
            Some(48)
        );
        assert_ne!(
            redstone_gpu::PipelineKey::of(&hud),
            redstone_gpu::PipelineKey::of(&hud_hdr)
        );
        assert_eq!(hud_hdr.name(), Some("dx12BlitHud rt=R10G10B10A2_UNORM"));
    }

    #[test]
    fn the_hud_composite_reuses_the_world_blit_shader_and_sampler() {
        // The oracle's kBlitHudPS is character-for-character kBlitPS: the GUI target is already
        // premultiplied, so the blend state (not a second shader) does the composite.
        let present = fullscreen_pipeline_desc(
            rgba8(),
            vec![9, 9, 9],
            vec![7, 7, 7],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        let hud = hud_pipeline_desc(
            rgba8(),
            vec![9, 9, 9],
            vec![7, 7, 7],
            DXGI_FORMAT_R8G8B8A8_UNORM,
        );
        assert_eq!(present.vs_bytecode(), hud.vs_bytecode());
        assert_eq!(present.ps_bytecode(), hud.ps_bytecode());
        assert_eq!(
            present
                .root_signature_plan()
                .expect("present plan")
                .layout(),
            hud.root_signature_plan().expect("hud plan").layout()
        );
        // The overlay samples the same t0 with the same static LINEAR/CLAMP sampler.
        assert!(FULLSCREEN_PS.contains("Sample(blitSampler, IN.tc)"));
        // And it is the SDR transfer into either back-buffer format: no PQ/oetf code in the
        // fallback shader (the HDR10 variant of this wave is documented as SDR-only).
        assert!(!FULLSCREEN_PS.contains("LinearToPq"));
        assert!(!FULLSCREEN_PS.contains("Rec709ToRec2020"));
    }
}
