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
//! **Deliberately not here (W5):** FSR 4 / DLSS / XeSS upscalers, CAS sharpening, the
//! HDR10 SDR→PQ transfer and the `hud_native` premultiplied-alpha overlay. The generated PSO
//! for the HDR10 back buffer currently writes the sampled normalized values straight into
//! `R10G10B10A2_UNORM` (no PQ); that is the same "no colour-accurate HDR claim" the W3
//! readback makes (`JNI-BRIDGE.md` §7 #17) and is the remaining parity step, tracked in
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
    BindingKind, CbvSrvUavHeap, ColorTargetDescription, CullMode, Device, DrawBinding, FillMode,
    GpuFormat, GraphicsPipeline, GraphicsPipelineDesc, PipelineCache, PrimitiveTopology,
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
/// The oracle's sharpen/CAS, HUD-overlay and HDR10/PQ variants are W5 (`dx12_blit_shaders.h`);
/// this wave presents the bilinear image only.
pub(crate) const FULLSCREEN_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    return srcTex.Sample(blitSampler, IN.tc);\n",
    "}\n",
);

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
    pipelines: HashMap<i32, Arc<GraphicsPipeline>>,
    failed_formats: HashMap<i32, String>,
}

impl BlitPipelines {
    /// The pipeline for `target`, compiling and creating it on first use.
    pub(crate) fn pipeline_for(
        &mut self,
        device: &Device,
        pipelines: &mut PipelineCache,
        roots: &mut RootSignatureCache,
        target: DXGI_FORMAT,
    ) -> Result<Arc<GraphicsPipeline>, BlitError> {
        let key = target.0;
        if let Some(pipeline) = self.pipelines.get(&key) {
            return Ok(Arc::clone(pipeline));
        }
        if let Some(error) = self.failed_formats.get(&key) {
            return Err(BlitError::Pipeline(error.clone()));
        }
        if let Some(error) = &self.compile_error {
            return Err(BlitError::Compile(error.clone()));
        }
        let Some(format) = back_buffer_format(target) else {
            return Err(BlitError::UnsupportedFormat(key));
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
                             scaled path stays unavailable for this process; the back buffer is \
                             cleared instead)"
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
        let desc = fullscreen_pipeline_desc(format, vs_bytecode, ps_bytecode, target);
        match pipelines.get_or_create(device, &desc, roots) {
            Ok(pipeline) => {
                evidence(format!(
                    "[dx12-blit] fullscreen blit pipeline ok rt={} fmt={} pso=0x{:X} \
                     srv_table=0 sampler=LinearClamp topology=TRIANGLES draw=3 vertices vs={}B \
                     ps={}B (FSR/CAS/HUD are W5)",
                    format_label(target),
                    key,
                    pipeline.pso_identity(false) as usize,
                    desc.vs_bytecode().len(),
                    desc.ps_bytecode().len()
                ));
                counter!("native.surface.blit.scaled_pipeline").inc();
                self.pipelines.insert(key, Arc::clone(&pipeline));
                Ok(pipeline)
            }
            Err(error) => {
                let text = error.to_string();
                self.failed_formats.insert(key, text.clone());
                redstone_diag::log(
                    Level::Error,
                    format!(
                        "[dx12-blit] fullscreen blit PSO for rt={} fmt={key} failed: {error} \
                         (the back buffer is cleared instead)",
                        format_label(target)
                    ),
                );
                counter!("native.surface.blit.scaled_pso_failed").inc();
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
    GraphicsPipelineDesc::new(vs_bytecode, ps_bytecode)
        .with_color_targets(vec![ColorTargetDescription::opaque(format)])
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
        .with_name(format!("dx12Blit rt={}", format_label(target)))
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

/// Record one fullscreen scaled present into the acquired back buffer.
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
pub(crate) fn record_scaled_blit(
    context: &mut CommandContext,
    device: &Device,
    srv_heap: &mut CbvSrvUavHeap,
    pipeline: &Arc<GraphicsPipeline>,
    source: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
) -> Result<(), BridgeError> {
    // 1. Source -> shader resource (the oracle's `blitBindSourceTexture`, 6513-6516).
    context
        .transition_texture(source, ResourceUse::ShaderRead)
        .map_err(|source| BridgeError::Command {
            kind: "blitSurface: source transition (shader-read)",
            source,
        })?;
    // 2. PSO + root signature, then the SRV written into the frame's push ring.
    context
        .set_pipeline(pipeline, false)
        .map_err(|source| BridgeError::Command {
            kind: "blitSurface: setPipeline",
            source,
        })?;
    let view = srv_heap
        .create_texture_srv(device, source, 0, 1)
        .map_err(|source| BridgeError::Descriptor {
            kind: "blitSurface: source SRV",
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
            "[dx12-blit] releasing the transient blit SRV slot failed: {error}"
        );
    }
    pushed.map_err(|source| BridgeError::Command {
        kind: "blitSurface: pushDescriptors (source SRV)",
        source,
    })?;

    // 3. The swapchain back-buffer side through the raw-list guard.
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(surface_raw::no_open_list("blitSurface: scaled blit"));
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
            "[dx12-blit] source COMMON restore failed after the scaled blit: {error} (the \
             end-of-list restore still covers it)"
        );
    }
    counter!("native.surface.blit.scaled").inc();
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
}
