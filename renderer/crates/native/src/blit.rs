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
//! (back-buffer format, variant), sampling the source with the oracle's linear/clamp static
//! sampler. The pipeline itself is a W2 [`GraphicsPipeline`] (`D3DCompile` through
//! [`crate::graphics::compile_stage`], the `CreateInfo`-identity `PipelineCache`, the
//! `RootSignatureCache` plan), so there is no second PSO machinery here. The three calls the W2
//! recording API cannot express are the swapchain back-buffer side (`RTV` + `DrawInstanced`), the
//! per-draw parameter blocks and the SRV bind: they are recorded through the public
//! [`ForeignDispatch`] list guard, whose `Drop` invalidates the W2 draw-state cache, so no
//! foreign state survives into the next draw.
//!
//! **Why the SRV is written directly instead of pushed through `push_descriptors`.** The oracle's
//! `blitBindRawTextureSRV` writes the SRV into the frame's draw-heap slot and binds the GPU handle
//! (`dx12_device.cpp:6520-6577`); it never copies a descriptor. The W2 `push_descriptors` path
//! copies with `CopyDescriptorsSimple` from the session's **shader-visible** SRV heap, which the
//! debug layer rejects with ERROR 654 ("SrcDescriptorRangeStart points to a descriptor heap type
//! that is CPU write only"): a shader-visible heap is CPU write-only by definition. This module
//! therefore owns a three-slot shader-visible SRV ring ([`BlitSrvRing`], one slot per command-ring
//! slot) and creates the view straight into it — the oracle's pattern, no copy, no slot churn, and
//! a validation-clean frame.
//!
//! The same machinery also composites the `hud_native` GUI overlay (`dx12SetHudOverlay`): a
//! second kind of variant of the same HLSL — the oracle's `kBlitHudPS` is textually identical to
//! `kBlitPS`; only the blend state differs — with the oracle's premultiplied-alpha `over` blend
//! (`ONE`/`INV_SRC_ALPHA`, `dx12_device.cpp:6342-6358`). [`record_hud_composite`] reuses
//! [`record_scaled_blit`]'s recorder, so the overlay costs one extra blend-enabled PSO per
//! back-buffer format and one draw, not a second renderer.
//!
//! # Variants (W5.8: HDR10 PQ + CAS)
//!
//! The oracle builds **six** fullscreen PSOs from four pixel-shader bodies
//! (`dx12_device.cpp:6286-6411`, sources in `dx12_blit_shaders.h`):
//!
//! | Variant | PS body | RTV format | Blend | Root params |
//! |---|---|---|---|---|
//! | [`BlitVariant::Present`] | `kBlitPS` | `R8G8B8A8_UNORM` | opaque | SRV table |
//! | [`BlitVariant::PresentSharpen`] | `kBlitSharpenPS` (CAS) | `R8G8B8A8_UNORM` | opaque | `b0` + SRV table |
//! | [`BlitVariant::PresentHdr`] | `kBlitHdrBody` | `R10G10B10A2_UNORM` | opaque | `b1` + SRV table |
//! | [`BlitVariant::PresentHdrSharpen`] | `kBlitHdrSharpenBody` | `R10G10B10A2_UNORM` | opaque | `b0` + `b1` + SRV table |
//! | [`BlitVariant::Hud`] | `kBlitHudPS` | `R8G8B8A8_UNORM` | premult `over` | SRV table |
//! | [`BlitVariant::HudHdr`] | `kBlitHdrHudBody` | `R10G10B10A2_UNORM` | premult `over` | `b1` + SRV table |
//!
//! The SDR bodies are byte-identical to the frozen oracle (`FULLSCREEN_PS` is unchanged from the
//! W3 port), so the SDR present path is unchanged. The HDR10 bodies are the oracle's
//! `kHdrPrelude` + `kBlitHdrBody`/`kBlitHdrSharpenBody`/`kBlitHdrHudBody`:
//!
//! 1. sRGB EOTF decode (the world/render target is SDR-encoded, so this is **not** a second
//!    gamma: it is the inverse of the encode the world shaders already applied);
//! 2. Rec.709 → Rec.2020 primaries;
//! 3. linear light × paper white (default 203 nits) = absolute luminance;
//! 4. SMPTE ST 2084 inverse EOTF (PQ) into `R10G10B10A2_UNORM`.
//!
//! The HUD body de-premultiplies the GUI target's RGB by alpha, converts straight SDR to PQ, and
//! re-premultiplies, so the existing `(ONE, INV_SRC_ALPHA)` over-blend keeps working (AA edges
//! mix in PQ space, an industry-standard approximation; opaque pixels are exact).
//!
//! # Parameter blocks
//!
//! The oracle binds `b0` (sharpness, texel size) and `b1` (paper white, display peak, hdrEnabled)
//! as 4-DWORD **root constants**. The W2 graphics root-signature plan has no root-constant
//! support (and `redstone-gpu` is outside this task's write scope), so this module binds the same
//! two cbuffers as **root CBVs** — the hazard table's preferred form ("prefer a CBV over fat root
//! constants") — from one small UPLOAD buffer: two 16-byte blocks per command-ring slot, each
//! 256-byte aligned ([`BlitParams`]). The shader text is the oracle's, so the cbuffer layout is
//! identical; the values are written from [`BlitParamValues`] before the draw. CPU writes are
//! safe because `CommandContext::begin` waits the slot's own fence, so a ring slot's parameter
//! block is never in flight when it is rewritten.
//!
//! CAS is applied exactly where the oracle applies it: only on the non-upscaler sampled path, and
//! only when `upscale_mode == 1 && sharpness > 0` (`dx12_surface.cpp:1559-1566`). An FSR4 / DLSS /
//! XeSS output is already display-resolution and must not be sharpened again (it would destroy
//! temporal stability), so the FSR4 blit path always uses [`BlitVariant::Present`]/`PresentHdr`.
//!
//! UV orientation: `tc` is `(0,0)` at the top-left of the attachment, matching the D3D
//! texture convention and the oracle's quad (`(-1,1) -> (0,0)`, `dx12_device.cpp:6416-6421`).
//! A source is therefore presented upright, never Y-flipped.

#![allow(unsafe_code)] // the back-buffer viewport/RTV/draw calls are raw D3D12 COM calls.

use std::collections::HashMap;
use std::sync::Arc;

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::{
    BindingKind, BlendState, Buffer, BufferUsage, ColorTargetDescription, CullMode, Device,
    FillMode, GpuFormat, GraphicsPipeline, GraphicsPipelineDesc, MapAccess, PipelineCache,
    PrimitiveTopology, RING_SLOTS, RasterizerState, ResourceState, ResourceUse, RootSignatureCache,
    ShaderBinding, Texture,
};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_DESCRIPTOR_HANDLE, D3D12_DESCRIPTOR_HEAP_DESC,
    D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
    D3D12_GPU_DESCRIPTOR_HANDLE, D3D12_SHADER_RESOURCE_VIEW_DESC,
    D3D12_SHADER_RESOURCE_VIEW_DESC_0, D3D12_SRV_DIMENSION_TEXTURE2D, D3D12_TEX2D_SRV,
    D3D12_VIEWPORT, ID3D12DescriptorHeap, ID3D12Resource,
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

/// The HLSL bilinear present pixel shader (SDR), **unchanged** from the W3 port.
///
/// `t0`/`s0` are the source SRV and the root signature's `LINEAR`/`CLAMP` static sampler (the
/// oracle's `D3D12_FILTER_MIN_MAG_MIP_LINEAR` + `CLAMP`, `dx12_device.cpp:6249-6262`, selected
/// here by [`BindingKind::SampledImage`]). The GPU rasterizer/ROPs convert the sampled float4
/// into the back-buffer format, which is why a format-mismatched source (`R32G32B32A32_FLOAT`
/// world target -> `R8G8B8A8_UNORM` back buffer) is handled by one draw.
///
/// The `hud_native` overlay samples through this **same** shader: the oracle's `kBlitHudPS` is
/// character-for-character `kBlitPS` (`dx12_blit_shaders.h:60-66`), because the GUI target's RGB
/// is already premultiplied and the blend state does the composite.
pub(crate) const FULLSCREEN_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    return srcTex.Sample(blitSampler, IN.tc);\n",
    "}\n",
);

/// The SDR CAS/unsharp pixel shader — the oracle's `kBlitSharpenPS` verbatim
/// (`dx12_blit_shaders.h:36-54`): a 5-tap unsharp mask in **source-texel** units, clamped to
/// ±0.15 so a hard edge cannot ring, output saturated.
///
/// `b0`/`space0` is `{ float sharpness; float2 texelSize; float pad; }`. The oracle binds it as
/// root constants; this port binds the identical cbuffer through a root CBV (see the module doc).
pub(crate) const SHARPEN_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "cbuffer BlitParams : register(b0, space0) {\n",
    "    float sharpness;\n",
    "    float2 texelSize;\n",
    "    float pad;\n",
    "};\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    float4 c = srcTex.Sample(blitSampler, IN.tc);\n",
    "    float3 n = srcTex.Sample(blitSampler, IN.tc + float2(0.0, -texelSize.y)).rgb;\n",
    "    float3 s = srcTex.Sample(blitSampler, IN.tc + float2(0.0,  texelSize.y)).rgb;\n",
    "    float3 e = srcTex.Sample(blitSampler, IN.tc + float2( texelSize.x, 0.0)).rgb;\n",
    "    float3 w = srcTex.Sample(blitSampler, IN.tc + float2(-texelSize.x, 0.0)).rgb;\n",
    "    float3 blur = (n + s + e + w) * 0.25;\n",
    "    float3 diff = clamp((c.rgb - blur) * sharpness, -0.15, 0.15);\n",
    "    return float4(saturate(c.rgb + diff), c.a);\n",
    "}\n",
);

/// The HDR10 prelude — the oracle's `kHdrPrelude` verbatim (`dx12_blit_shaders.h:81-113`).
///
/// `b1`/`space0` is `{ float paperWhiteNits; float displayPeakNits; float hdrEnabled; float
/// hdrPad; }` (the shipped shader reads only `paperWhiteNits`; the other three keep the oracle's
/// 16-byte block shape and are reported honestly by the caller). `SdrToPq2020` is the exact
/// pipeline in the module doc: sRGB EOTF → Rec.709/2020 matrix → × paper white → ST 2084.
pub(crate) const HDR_PRELUDE: &str = concat!(
    "cbuffer HdrParams : register(b1, space0) {\n",
    "    float paperWhiteNits;\n",
    "    float displayPeakNits;\n",
    "    float hdrEnabled;\n",
    "    float hdrPad;\n",
    "};\n",
    "float3 SrgbToLinear(float3 c) {\n",
    "    float3 lo = c / 12.92;\n",
    "    float3 hi = pow((c + 0.055) / 1.055, 2.4);\n",
    "    return lerp(hi, lo, step(c, float3(0.04045, 0.04045, 0.04045)));\n",
    "}\n",
    "float3 Rec709ToRec2020(float3 c) {\n",
    "    return float3(dot(c, float3(0.6274040, 0.3292820, 0.0433136)),\n",
    "                  dot(c, float3(0.0690970, 0.9195400, 0.0113612)),\n",
    "                  dot(c, float3(0.0163916, 0.0880132, 0.8955950)));\n",
    "}\n",
    "float LinearToPqScalar(float nits) {\n",
    "    const float m1 = 0.1593017578125;\n",
    "    const float m2 = 78.84375;\n",
    "    const float c1 = 0.8359375;\n",
    "    const float c2 = 18.8515625;\n",
    "    const float c3 = 18.6875;\n",
    "    float y = max(nits, 0.0) / 10000.0;\n",
    "    float yp = pow(y, m1);\n",
    "    return pow(max((c1 + c2 * yp) / (1.0 + c3 * yp), 0.0), m2);\n",
    "}\n",
    "float3 SdrToPq2020(float3 c) {\n",
    "    float3 lin2020 = Rec709ToRec2020(SrgbToLinear(saturate(c)));\n",
    "    float3 nits = lin2020 * paperWhiteNits;\n",
    "    return float3(LinearToPqScalar(nits.r), LinearToPqScalar(nits.g),\n",
    "                  LinearToPqScalar(nits.b));\n",
    "}\n",
);

/// The HDR10 world present — the oracle's `kBlitHdrBody` verbatim (`:115-122`).
pub(crate) const HDR_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    float4 s = srcTex.Sample(blitSampler, IN.tc);\n",
    "    return float4(SdrToPq2020(s.rgb), s.a);\n",
    "}\n",
);

/// The HDR10 + CAS present — the oracle's `kBlitHdrSharpenBody` verbatim (`:124-143`).
///
/// The sharpen happens in **SDR-encoded** space (before the transfer function), exactly like the
/// oracle: sharpening PQ codes directly would shift mid-tones. The prelude's `b1` and this body's
/// `b0` are the same two blocks the SDR/SDR-sharpen variants use.
pub(crate) const HDR_SHARPEN_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "cbuffer BlitParams : register(b0, space0) {\n",
    "    float sharpness;\n",
    "    float2 texelSize;\n",
    "    float pad;\n",
    "};\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    float4 c = srcTex.Sample(blitSampler, IN.tc);\n",
    "    float3 n = srcTex.Sample(blitSampler, IN.tc + float2(0.0, -texelSize.y)).rgb;\n",
    "    float3 s = srcTex.Sample(blitSampler, IN.tc + float2(0.0,  texelSize.y)).rgb;\n",
    "    float3 e = srcTex.Sample(blitSampler, IN.tc + float2( texelSize.x, 0.0)).rgb;\n",
    "    float3 w = srcTex.Sample(blitSampler, IN.tc + float2(-texelSize.x, 0.0)).rgb;\n",
    "    float3 blur = (n + s + e + w) * 0.25;\n",
    "    float3 diff = clamp((c.rgb - blur) * sharpness, -0.15, 0.15);\n",
    "    float3 sharp = saturate(c.rgb + diff);\n",
    "    return float4(SdrToPq2020(sharp), c.a);\n",
    "}\n",
);

/// The HDR10 HUD overlay — the oracle's `kBlitHdrHudBody` verbatim (`:145-158`).
///
/// The GUI target is premultiplied SDR: de-premultiply, convert straight SDR to PQ at the paper
/// white, then re-premultiply so the `(ONE, INV_SRC_ALPHA)` over-blend still composites correctly
/// (opaque pixels are exact; AA edges blend in PQ space, the documented approximation).
pub(crate) const HDR_HUD_PS: &str = concat!(
    "struct VS_OUT { float4 pos : SV_Position; float2 tc : TEXCOORD0; };\n",
    "Texture2D<float4> srcTex : register(t0, space0);\n",
    "SamplerState blitSampler : register(s0, space0);\n",
    "float4 main(VS_OUT IN) : SV_Target {\n",
    "    float4 c = srcTex.Sample(blitSampler, IN.tc);\n",
    "    float a = saturate(c.a);\n",
    "    float3 straight = (a > 1e-5) ? (c.rgb / a) : float3(0.0, 0.0, 0.0);\n",
    "    float3 pq = SdrToPq2020(straight);\n",
    "    return float4(pq * a, a);\n",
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

/// Which fullscreen present variant a PSO is built for (the oracle's six PSOs).
///
/// Variants share the vertex bytecode and the `DrawInstanced(3, 1, 0, 0)` geometry; they differ in
/// the pixel shader, the colour target's RTV format and blend state, and the declared parameter
/// cbuffers. All three are part of the `CreateInfo` identity, so the `PipelineCache` keeps one PSO
/// per `(back-buffer format, variant)` exactly like the oracle's `pso`/`psoSharpen`/`psoHud`/
/// `psoHdr`/`psoHdrSharpen`/`psoHdrHud` set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BlitVariant {
    /// SDR world present (`pso`): the sampled source replaces the back buffer.
    Present,
    /// SDR CAS sharpened upscale (`psoSharpen`): `upscale_mode=1 && sharpness>0`, no upscaler.
    PresentSharpen,
    /// HDR10 world present (`psoHdr`): sRGB→PQ/Rec.2020 at the pushed paper white.
    PresentHdr,
    /// HDR10 CAS sharpened upscale (`psoHdrSharpen`): sharpen in SDR space, then PQ.
    PresentHdrSharpen,
    /// SDR `hud_native` overlay (`psoHud`): premultiplied-alpha `over` onto the world image.
    Hud,
    /// HDR10 `hud_native` overlay (`psoHdrHud`): de-premultiply → PQ → re-premultiply.
    HudHdr,
}

impl BlitVariant {
    /// The world-present variant for a back-buffer transfer and the CAS decision.
    pub(crate) const fn present(hdr: bool, sharpen: bool) -> Self {
        match (hdr, sharpen) {
            (false, false) => Self::Present,
            (false, true) => Self::PresentSharpen,
            (true, false) => Self::PresentHdr,
            (true, true) => Self::PresentHdrSharpen,
        }
    }

    /// The HUD-overlay variant for a back-buffer transfer.
    pub(crate) const fn hud(hdr: bool) -> Self {
        if hdr { Self::HudHdr } else { Self::Hud }
    }

    /// Whether this variant writes the PQ/Rec.2020 transfer into a `R10G10B10A2` target.
    pub(crate) const fn is_hdr(self) -> bool {
        matches!(
            self,
            Self::PresentHdr | Self::PresentHdrSharpen | Self::HudHdr
        )
    }

    /// Whether this variant applies the CAS/unsharp mask.
    pub(crate) const fn sharpen(self) -> bool {
        matches!(self, Self::PresentSharpen | Self::PresentHdrSharpen)
    }

    /// Whether this is the premultiplied `hud_native` overlay.
    pub(crate) const fn is_hud(self) -> bool {
        matches!(self, Self::Hud | Self::HudHdr)
    }

    /// Whether the pipeline declares the `b0` sharpen constant buffer.
    const fn declares_b0(self) -> bool {
        self.sharpen()
    }

    /// Whether the pipeline declares the `b1` HDR constant buffer.
    const fn declares_b1(self) -> bool {
        self.is_hdr()
    }

    /// The `(ONE, INV_SRC_ALPHA)` blend for the overlay variants, `None` for the world present.
    const fn blend(self) -> Option<BlendState> {
        if self.is_hud() {
            Some(PREMULTIPLIED_OVER)
        } else {
            None
        }
    }

    /// The oracle's diagnostic PSO name (`dx12Blit` / `dx12BlitHdr` / `dx12BlitHudHdr` / …).
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Present => "dx12Blit",
            Self::PresentSharpen => "dx12BlitSharpen",
            Self::PresentHdr => "dx12BlitHdr",
            Self::PresentHdrSharpen => "dx12BlitHdrSharpen",
            Self::Hud => "dx12BlitHud",
            Self::HudHdr => "dx12BlitHudHdr",
        }
    }

    /// The evidence suffix (`pq=0/1 sharp=0/1`).
    const fn flags(self) -> &'static str {
        match self {
            Self::Present => "pq=0 sharp=0",
            Self::PresentSharpen => "pq=0 sharp=1",
            Self::PresentHdr => "pq=1 sharp=0",
            Self::PresentHdrSharpen => "pq=1 sharp=1",
            Self::Hud => "pq=0 sharp=0",
            Self::HudHdr => "pq=1 sharp=0",
        }
    }
}

/// Assemble the exact source the oracle compiles for one variant.
///
/// SDR bodies are used verbatim; HDR bodies are `kHdrPrelude + body`, exactly like
/// `initBlitPipeline`'s `prelude + kBlitHdrBody` (`dx12_device.cpp:6298-6313`).
fn compose_pixel_shader(variant: BlitVariant) -> String {
    match variant {
        BlitVariant::Present | BlitVariant::Hud => FULLSCREEN_PS.to_owned(),
        BlitVariant::PresentSharpen => SHARPEN_PS.to_owned(),
        BlitVariant::PresentHdr => format!("{HDR_PRELUDE}{HDR_PS}"),
        BlitVariant::PresentHdrSharpen => format!("{HDR_PRELUDE}{HDR_SHARPEN_PS}"),
        BlitVariant::HudHdr => format!("{HDR_PRELUDE}{HDR_HUD_PS}"),
    }
}

/// The `(source, label)` of a variant's pixel shader.
fn pixel_shader_source(variant: BlitVariant) -> (&'static str, &'static str) {
    match variant {
        BlitVariant::Present | BlitVariant::Hud => (FULLSCREEN_PS, "blit_ps"),
        BlitVariant::PresentSharpen => (SHARPEN_PS, "blit_sharpen_ps"),
        BlitVariant::PresentHdr => (HDR_PS, "blit_hdr_ps"),
        BlitVariant::PresentHdrSharpen => (HDR_SHARPEN_PS, "blit_hdr_sharpen_ps"),
        BlitVariant::HudHdr => (HDR_HUD_PS, "blit_hdr_hud_ps"),
    }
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
    /// for that variant so a broken driver cannot compile every frame).
    #[error("blit pipeline creation failed: {0}")]
    Pipeline(String),
}

// ---------------------------------------------------------------------------
// Parameter blocks (b0 sharpen / b1 HDR)
// ---------------------------------------------------------------------------

/// Fullscreen draws one frame can record: the world present plus the `hud_native` overlay.
///
/// Both are recorded on the same command list and ring slot, so the SRV ring and the parameter
/// buffer are indexed per **draw**, not per frame: sharing one entry would let the HUD's
/// descriptor / parameter write overwrite the world draw's before the list executes. The HDR10 HUD
/// probe caught exactly that (the world draw sampled the GUI texture).
pub(crate) const BLIT_DRAWS_PER_FRAME: usize = 2;
/// Bytes per parameter block slot (`D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT` is 256).
const PARAM_BLOCK_BYTES: u64 = 256;
/// Parameter-buffer entries (`b0`/`b1` pairs): three ring slots x two draws.
const PARAM_FRAME_SLOTS: usize = RING_SLOTS * BLIT_DRAWS_PER_FRAME;
/// The two parameter blocks (`b0`, `b1`) per entry.
const PARAM_SLOTS: usize = PARAM_FRAME_SLOTS * 2;
/// Total size of the parameter buffer.
const PARAM_BUFFER_BYTES: u64 = PARAM_BLOCK_BYTES * PARAM_SLOTS as u64;
/// Record stride handed to the buffer contract (one 16-byte cbuffer block).
const PARAM_STRIDE: u32 = 16;

/// The four-float payloads of the two fullscreen cbuffers.
///
/// `b0` mirrors the oracle's `{ sharpness, 1/srcWidth, 1/srcHeight, 0 }` (the sharpen taps are in
/// **source texel** units, `dx12_surface.cpp:1577-1584`). `b1` mirrors `setBlitHdrParams`:
/// `{ paperWhiteNits, displayPeakNits, hdrEnabled, 0 }` (`dx12_device.cpp:6491-6501`).
///
/// `display_peak_nits` is always `0.0` here: the native layer has no display-peak accessor
/// (`gpu::Surface` stores the chosen format and the paper white, not the probed `HdrOutput`), and
/// the shipped shader never reads it. `hdrEnabled` is `1.0` whenever the HDR variant is used (the
/// surface's format is `R10G10B10A2`, i.e. the PQ transfer is live).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BlitParamValues {
    /// `b0`: `sharpness`, `1/width`, `1/height`, pad.
    pub(crate) sharpen: [f32; 4],
    /// `b1`: `paperWhiteNits`, `displayPeakNits`, `hdrEnabled`, pad.
    pub(crate) hdr: [f32; 4],
}

impl Default for BlitParamValues {
    fn default() -> Self {
        Self {
            sharpen: [0.0; 4],
            hdr: [0.0; 4],
        }
    }
}

impl BlitParamValues {
    /// Build the oracle's `b0` payload: sharpness plus the source texel size.
    pub(crate) fn sharpen(sharpness: f32, source_width: u32, source_height: u32) -> Self {
        Self {
            sharpen: [
                sharpness,
                if source_width > 0 {
                    1.0 / source_width as f32
                } else {
                    0.0
                },
                if source_height > 0 {
                    1.0 / source_height as f32
                } else {
                    0.0
                },
                0.0,
            ],
            hdr: [0.0; 4],
        }
    }

    /// Build the oracle's `b1` payload: the paper-white level of an HDR10 present.
    pub(crate) fn hdr(paper_white_nits: u32) -> Self {
        Self {
            sharpen: [0.0; 4],
            hdr: [paper_white_nits as f32, 0.0, 1.0, 0.0],
        }
    }

    /// Both blocks for the HDR10 + CAS variant.
    pub(crate) fn hdr_sharpen(
        paper_white_nits: u32,
        sharpness: f32,
        source_width: u32,
        source_height: u32,
    ) -> Self {
        Self {
            sharpen: Self::sharpen(sharpness, source_width, source_height).sharpen,
            hdr: Self::hdr(paper_white_nits).hdr,
        }
    }

    /// The values a variant actually declares (the undeclared block stays zero).
    pub(crate) fn for_variant(
        variant: BlitVariant,
        paper_white_nits: u32,
        sharpness: f32,
        source_width: u32,
        source_height: u32,
    ) -> Self {
        match (variant.declares_b0(), variant.declares_b1()) {
            (false, false) => Self::default(),
            (true, false) => Self::sharpen(sharpness, source_width, source_height),
            (false, true) => Self::hdr(paper_white_nits),
            (true, true) => {
                Self::hdr_sharpen(paper_white_nits, sharpness, source_width, source_height)
            }
        }
    }
}

/// The persistent UPLOAD buffer that holds the two fullscreen cbuffers.
///
/// One 16-byte `b0` block and one 16-byte `b1` block per command-ring slot, each at a 256-byte
/// aligned offset (the D3D12 root-CBV alignment rule). `CommandContext::begin` waits the ring
/// slot's own fence before reusing it, so rewriting a slot's blocks while a previous frame is in
/// flight is impossible on this path. The last written values are remembered per slot so an
/// unchanged frame performs no CPU write at all.
#[derive(Default)]
pub(crate) struct BlitParams {
    buffer: Option<Buffer>,
    written: [Option<BlitParamValues>; PARAM_FRAME_SLOTS],
}

impl BlitParams {
    /// Byte offsets of this slot's `b0` and `b1` blocks.
    pub(crate) fn offsets(slot: usize) -> (u64, u64) {
        let slot = slot % PARAM_FRAME_SLOTS;
        (
            slot as u64 * PARAM_BLOCK_BYTES,
            (PARAM_FRAME_SLOTS + slot) as u64 * PARAM_BLOCK_BYTES,
        )
    }

    /// The live parameter buffer, once [`Self::write`] created it.
    pub(crate) fn buffer(&self) -> Option<&Buffer> {
        self.buffer.as_ref()
    }

    /// Ensure the parameter buffer exists and write `values` into ring slot `slot`.
    pub(crate) fn write(
        &mut self,
        device: &Device,
        slot: usize,
        values: BlitParamValues,
    ) -> Result<(), BridgeError> {
        let slot = slot % PARAM_FRAME_SLOTS;
        if self.written[slot] == Some(values) {
            return Ok(());
        }
        if self.buffer.is_none() {
            let description = BufferDescription::for_buffer(PARAM_STRIDE, PARAM_BUFFER_BYTES)
                .map_err(|source| BridgeError::Contract {
                    kind: "blit parameter buffer",
                    source,
                })?;
            let buffer =
                Buffer::create(device, BufferUsage::UPLOAD, description).map_err(|source| {
                    BridgeError::Resource {
                        kind: "blit parameter buffer",
                        source,
                    }
                })?;
            self.buffer = Some(buffer);
            // A recreated buffer has no valid contents, so every slot must be rewritten.
            self.written = [None; PARAM_FRAME_SLOTS];
        }
        let buffer = self.buffer.as_mut().expect("created above");
        {
            let mut range = buffer
                .map(MapAccess::Write, 0, PARAM_BUFFER_BYTES)
                .map_err(|source| BridgeError::Resource {
                    kind: "map blit parameter buffer",
                    source,
                })?;
            let bytes = range.as_mut_slice();
            let (b0, b1) = Self::offsets(slot);
            for (block, offset) in [(values.sharpen, b0), (values.hdr, b1)] {
                let start = offset as usize;
                let end = start + core::mem::size_of::<[f32; 4]>();
                if let Some(target) = bytes.get_mut(start..end) {
                    for (index, value) in block.iter().enumerate() {
                        target[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
                    }
                }
            }
        }
        self.written[slot] = Some(values);
        Ok(())
    }
}

/// The shader-visible descriptor heap the fullscreen draws write their SRV into.
///
/// One slot per command-ring slot. `CommandContext::begin` waits the slot's own fence, so a
/// rewrite cannot race a frame that still samples the descriptor. Creating the view directly
/// (rather than copying it out of the session's shader-visible heap) is the oracle's
/// `blitBindRawTextureSRV` shape and the only validation-clean way to bind it: a shader-visible
/// heap is CPU write-only, so reading it as a `CopyDescriptorsSimple` source is ERROR 654.
#[derive(Default)]
struct BlitSrvRing {
    ring: Option<BlitSrvHeap>,
}

/// Descriptors in the fullscreen SRV ring: one per (ring slot, draw in frame).
const BLIT_SRV_SLOTS: usize = RING_SLOTS * BLIT_DRAWS_PER_FRAME;

/// The created heap plus the handles `BlitSrvRing` indexes by ring slot.
struct BlitSrvHeap {
    heap: ID3D12DescriptorHeap,
    cpu_base: D3D12_CPU_DESCRIPTOR_HANDLE,
    gpu_base: D3D12_GPU_DESCRIPTOR_HANDLE,
    increment: u32,
}

impl BlitSrvRing {
    /// Create the heap on first use.
    fn ensure(&mut self, device: &Device) -> Result<(), String> {
        if self.ring.is_some() {
            return Ok(());
        }
        let description = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: BLIT_SRV_SLOTS as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        };
        // SAFETY: POD descriptor; the device is live.
        let heap: ID3D12DescriptorHeap =
            unsafe { device.raw_device().CreateDescriptorHeap(&description) }
                .map_err(|error| format!("CreateDescriptorHeap failed: {error}"))?;
        // SAFETY: the heap is live; these are property queries.
        let (cpu_base, gpu_base, increment) = unsafe {
            (
                heap.GetCPUDescriptorHandleForHeapStart(),
                heap.GetGPUDescriptorHandleForHeapStart(),
                device
                    .raw_device()
                    .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV),
            )
        };
        evidence(format!(
            "[dx12-blit] SRV ring ready: {BLIT_SRV_SLOTS} slots (shader-visible, written with \
             CreateShaderResourceView; no descriptor copy source)"
        ));
        self.ring = Some(BlitSrvHeap {
            heap,
            cpu_base,
            gpu_base,
            increment,
        });
        Ok(())
    }

    /// Write `texture`'s 2D SRV into ring slot `slot`; return its GPU handle and the heap to bind.
    fn write(
        &mut self,
        device: &Device,
        slot: usize,
        texture: &Texture,
    ) -> Result<(D3D12_GPU_DESCRIPTOR_HANDLE, ID3D12DescriptorHeap), String> {
        self.ensure(device)?;
        let ring = self.ring.as_ref().expect("ensured above");
        let slot = (slot % BLIT_SRV_SLOTS) as u32;
        let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: ring.cpu_base.ptr + slot as usize * ring.increment as usize,
        };
        let description = srv_description(texture.dxgi_format());
        // SAFETY: the descriptor slot is inside this state's live heap, the texture is live (the
        // caller rejects volume/cubemap sources) and the view is a 2D SRV of its full format.
        unsafe {
            device
                .raw_device()
                .CreateShaderResourceView(texture.raw(), Some(&description), cpu)
        };
        let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: ring.gpu_base.ptr + u64::from(slot) * u64::from(ring.increment),
        };
        Ok((gpu, ring.heap.clone()))
    }
}

/// The default `D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING` (identity swizzle, no forced zero/one).
const DEFAULT_COMPONENT_MAPPING: u32 = 0x1688;

/// The SRV description the fullscreen draws sample (`Texture2D`, mip 0, one mip).
fn srv_description(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: DEFAULT_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ResourceMinLODClamp: 0.0,
                PlaneSlice: 0,
            },
        },
    }
}

/// The lazily created fullscreen blit pipelines, one per `(back-buffer format, variant)`.
///
/// The first scaled blit compiles the vertex shader once and the requested variant's pixel shader
/// through the existing [`crate::graphics::compile_stage`] path and asks the session's
/// `PipelineCache` for the PSO (keyed by `CreateInfo` identity); later blits reuse the `Arc`. A
/// failure is remembered (PS compile error, or a per-variant PSO failure) so the per-frame path
/// never retries and never recompiles.
#[derive(Default)]
pub(crate) struct BlitPipelines {
    vs_bytecode: Option<Vec<u8>>,
    ps_bytecode: HashMap<BlitVariant, Vec<u8>>,
    compile_error: Option<String>,
    pipelines: HashMap<(i32, BlitVariant), Arc<GraphicsPipeline>>,
    failed: HashMap<(i32, BlitVariant), String>,
    /// The `b0`/`b1` UPLOAD buffer shared by every variant (one per ring slot).
    params: BlitParams,
    /// The dedicated shader-visible SRV ring the fullscreen draws write into.
    srv_ring: BlitSrvRing,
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
        let Some(format) = back_buffer_format(target) else {
            return Err(BlitError::UnsupportedFormat(target.0));
        };
        if self.vs_bytecode.is_none() {
            if let Some(error) = &self.compile_error {
                return Err(BlitError::Compile(error.clone()));
            }
            match graphics::compile_stage("vertex", FULLSCREEN_VS.as_bytes(), "vs_5_1") {
                Ok(vs) => self.vs_bytecode = Some(vs),
                Err(error) => {
                    let text = error.to_string();
                    self.compile_error = Some(text.clone());
                    redstone_diag::log(
                        Level::Error,
                        format!(
                            "[dx12-blit] fullscreen blit vertex shader compile failed: {error} \
                             (the scaled path and the HUD composite stay unavailable for this \
                             process; the back buffer is cleared instead)"
                        ),
                    );
                    counter!("native.surface.blit.scaled_compile_failed").inc();
                    return Err(BlitError::Compile(text));
                }
            }
        }
        if !self.ps_bytecode.contains_key(&variant) {
            if let Some(error) = &self.compile_error {
                return Err(BlitError::Compile(error.clone()));
            }
            let (_, label) = pixel_shader_source(variant);
            let text = compose_pixel_shader(variant);
            match graphics::compile_stage("fragment", text.as_bytes(), "ps_5_1") {
                Ok(ps) => {
                    self.ps_bytecode.insert(variant, ps);
                }
                Err(error) => {
                    // Only this variant is disabled: a broken HDR body must not take the SDR
                    // present path down with it (and vice versa).
                    let message = format!("{label}: {error}");
                    self.failed.insert(key, message.clone());
                    redstone_diag::log(
                        Level::Error,
                        format!(
                            "[dx12-blit] {label} compile failed for rt={} fmt={}: {error}",
                            format_label(target),
                            target.0,
                        ),
                    );
                    counter!("native.surface.blit.shader_compile_failed").inc();
                    return Err(BlitError::Compile(message));
                }
            }
        }
        let (Some(vs_len), Some(ps_len)) = (
            self.vs_bytecode.as_ref().map(Vec::len),
            self.ps_bytecode.get(&variant).map(Vec::len),
        ) else {
            // Unreachable: both blocks above fill the bytecode or record a failure and return.
            return Err(BlitError::Compile(
                "blit shader bytecode is missing".to_owned(),
            ));
        };
        let desc = fullscreen_pipeline_desc(
            format,
            self.vs_bytecode.clone().unwrap_or_default(),
            self.ps_bytecode.get(&variant).cloned().unwrap_or_default(),
            target,
            variant,
        );
        match pipelines.get_or_create(device, &desc, roots) {
            Ok(pipeline) => {
                let (srv_table, cbv_count) = pipeline
                    .description()
                    .root_signature_plan()
                    .map(|plan| (plan.layout().srv_table, plan.cbv_count()))
                    .unwrap_or((None, 0));
                let srv_table = srv_table.unwrap_or(0);
                evidence(format!(
                    "[{}] pipeline ok rt={} fmt={} pso=0x{:X} variant={} {} blend={} \
                     rootParams=cbv{}+srv{} sampler=LinearClamp topology=TRIANGLES draw=3 \
                     vertices vs={vs_len}B ps={ps_len}B",
                    if variant.is_hud() {
                        "dx12-hud"
                    } else {
                        "dx12-blit"
                    },
                    format_label(target),
                    target.0,
                    pipeline.pso_identity(false) as usize,
                    variant.name(),
                    variant.flags(),
                    if variant.is_hud() {
                        "premult-alpha src=ONE dst=INV_SRC_ALPHA"
                    } else {
                        "opaque"
                    },
                    cbv_count,
                    srv_table,
                ));
                match variant.is_hud() {
                    true => {
                        counter!("native.surface.hud.pipeline").inc();
                    }
                    false => {
                        counter!("native.surface.blit.scaled_pipeline").inc();
                    }
                }
                self.pipelines.insert(key, Arc::clone(&pipeline));
                Ok(pipeline)
            }
            Err(error) => {
                let text = error.to_string();
                self.failed.insert(key, text.clone());
                let what = match variant.is_hud() {
                    true => "HUD composite PSO",
                    false => "fullscreen blit PSO",
                };
                redstone_diag::log(
                    Level::Error,
                    format!(
                        "[dx12-blit] {what} ({}) for rt={} fmt={} failed: {error} (the back \
                         buffer is cleared instead)",
                        variant.name(),
                        format_label(target),
                        target.0,
                    ),
                );
                match variant.is_hud() {
                    true => {
                        counter!("native.surface.hud.pso_failed").inc();
                    }
                    false => {
                        counter!("native.surface.blit.scaled_pso_failed").inc();
                    }
                }
                Err(BlitError::Pipeline(text))
            }
        }
    }
}

/// The captured `CreateInfo` of a fullscreen blit pipeline.
///
/// The binding table is the oracle's root layout: `b0` (sharpen) and/or `b1` (HDR) constant
/// buffers first, then one `SampledImage` at `t0` plus the static `LINEAR`/`CLAMP` sampler (`s0`,
/// `dx12_device.cpp:6213-6284`). There is no vertex input (the triangle comes from
/// `SV_VertexID`) and no depth attachment (the back buffer is a bare RTV).
fn fullscreen_pipeline_desc(
    format: GpuFormat,
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    target: DXGI_FORMAT,
    variant: BlitVariant,
) -> GraphicsPipelineDesc {
    fullscreen_pipeline_desc_with(
        format,
        vs_bytecode,
        ps_bytecode,
        variant.blend(),
        format!("{} rt={}", variant.name(), format_label(target)),
        variant,
    )
}

/// The binding table a variant needs, in root-parameter order.
///
/// `RootSignaturePlan::graphics` puts the CBVs first (dense, in declaration order), then the SRV
/// descriptor table, so this order is also the root-parameter order `push_descriptors` binds.
fn variant_bindings(variant: BlitVariant) -> Vec<ShaderBinding> {
    let mut bindings = Vec::with_capacity(3);
    if variant.declares_b0() {
        bindings.push(ShaderBinding::new(BindingKind::ConstantBuffer, 0));
    }
    if variant.declares_b1() {
        bindings.push(ShaderBinding::new(BindingKind::ConstantBuffer, 1));
    }
    bindings.push(ShaderBinding::new(BindingKind::SampledImage, 0));
    bindings
}

/// The shared body of the fullscreen `CreateInfo`s: one opaque-or-blended colour target, triangle
/// list, no vertex input, the variant's `b0`/`b1` constants plus `t0` + static `LINEAR`/`CLAMP`
/// `s0`, cull off.
fn fullscreen_pipeline_desc_with(
    format: GpuFormat,
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    blend: Option<BlendState>,
    name: String,
    variant: BlitVariant,
) -> GraphicsPipelineDesc {
    let color_target = match blend {
        Some(blend) => ColorTargetDescription::blended(format, blend),
        None => ColorTargetDescription::opaque(format),
    };
    GraphicsPipelineDesc::new(vs_bytecode, ps_bytecode)
        .with_color_targets(vec![color_target])
        .with_topology(PrimitiveTopology::Triangles)
        .with_bindings(variant_bindings(variant))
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
/// [`record_hud_composite`]) differ only in these labels, the pipeline's variant/blend state and
/// the counter they bump.
struct SampleLabels {
    /// `no_open_list` op name (the `CommandError::NoOpenList` payload).
    op: &'static str,
    /// Source transition into the shader-resource state.
    transition: &'static str,
    /// `set_pipeline`.
    pipeline: &'static str,
    /// Source SRV creation in the fullscreen SRV ring.
    srv: &'static str,
    /// Warning prefix when the end-of-recording `COMMON` restore fails.
    restore: &'static str,
}

/// The world present blit's labels.
const SCALED_BLIT_LABELS: SampleLabels = SampleLabels {
    op: "blitSurface: scaled blit",
    transition: "blitSurface: source transition (shader-read)",
    pipeline: "blitSurface: setPipeline",
    srv: "blitSurface: source SRV",
    restore: "source COMMON restore failed after the scaled blit",
};

/// The `hud_native` overlay composite's labels.
const HUD_COMPOSITE_LABELS: SampleLabels = SampleLabels {
    op: "hudComposite",
    transition: "hudComposite: overlay transition (shader-read)",
    pipeline: "hudComposite: setPipeline",
    srv: "hudComposite: overlay SRV",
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
/// 2. `set_pipeline` (root signature + PSO + topology), then the variant's `b0`/`b1` parameter
///    blocks and the source SRV written into this frame's ring slots (parameters as root CBVs,
///    the SRV into the module's shader-visible ring — the oracle's `blitBindRawTextureSRV`);
/// 3. inside one raw guard: descriptor heap, root CBVs, the SRV table, then back buffer
///    `COMMON -> RENDER_TARGET`, full-attachment viewport/scissor, `OMSetRenderTargets`,
///    `DrawInstanced(3, 1, 0, 0)`, back buffer `-> COMMON`;
/// 4. source `-> COMMON` (the oracle's step 7: the next frame's GUI/world pass starts from
///    `COMMON`).
///
/// The raw block is recorded through [`ForeignDispatch`]; its `Drop` invalidates the W2
/// draw-state cache, so the next `set_pipeline`/`push_descriptors`/draw re-issues its state
/// instead of trusting a fast path. Every fallible call happens **before** the first back-buffer
/// barrier, so a failure here leaves the back buffer untouched and the caller can still record
/// the oracle's black clear as a defined fallback frame.
#[allow(clippy::too_many_arguments)]
fn record_fullscreen_sample(
    context: &mut CommandContext,
    device: &Device,
    blit: &mut BlitPipelines,
    labels: &SampleLabels,
    draw_index: usize,
    variant: BlitVariant,
    pipeline: &Arc<GraphicsPipeline>,
    source: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
    values: BlitParamValues,
) -> Result<(), BridgeError> {
    // The root-parameter indices this draw binds (CBVs first, then the SRV table).
    let layout = pipeline
        .description()
        .root_signature_plan()
        .map_err(|error| BridgeError::Argument {
            message: format!("blit root signature plan: {error}"),
        })?
        .layout();
    // 1. Source -> shader resource (the oracle's `blitBindSourceTexture`, 6513-6516).
    context
        .transition_texture(source, ResourceUse::ShaderRead)
        .map_err(|source| BridgeError::Command {
            kind: labels.transition,
            source,
        })?;
    // 2. PSO + root signature (topology included).
    context
        .set_pipeline(pipeline, false)
        .map_err(|source| BridgeError::Command {
            kind: labels.pipeline,
            source,
        })?;
    // 3. The variant's parameter blocks (the oracle's root constants b0/b1) and the source SRV,
    //    written into this command-ring slot. `begin` waited this slot's fence, so rewriting a
    //    slot cannot race a frame that still reads it.
    // Per-draw slot: the world present and the HUD composite share one command-ring slot, so they
    // must not share a descriptor/parameter entry (the HUD would overwrite the world's before the
    // list executes).
    let slot = context.current_slot() * BLIT_DRAWS_PER_FRAME + draw_index;
    let (b0_offset, b1_offset) = BlitParams::offsets(slot);
    if variant.declares_b0() || variant.declares_b1() {
        blit.params.write(device, slot, values)?;
    }
    let (srv_gpu, srv_heap) =
        blit.srv_ring
            .write(device, slot, source)
            .map_err(|error| BridgeError::Argument {
                message: format!("{}: {error}", labels.srv),
            })?;

    // 4. The root parameters and the swapchain back-buffer side through the raw-list guard.
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(surface_raw::no_open_list(labels.op));
        };
        // SAFETY: the list is open (checked), the PSO/root signature are live and owned by the
        // session's pipeline cache, the SRV heap is this module's live shader-visible ring, and
        // every root CBV address is a 256-byte aligned offset into a live UPLOAD buffer.
        unsafe {
            list.SetDescriptorHeaps(&[Some(srv_heap)]);
            if variant.declares_b0() || variant.declares_b1() {
                let buffer = blit.params.buffer().ok_or_else(|| BridgeError::Argument {
                    message: "blit parameter buffer missing after write".to_owned(),
                })?;
                let address = buffer.gpu_virtual_address();
                let mut cbv = 0u32;
                if variant.declares_b0() {
                    list.SetGraphicsRootConstantBufferView(cbv, address + b0_offset);
                    cbv += 1;
                }
                if variant.declares_b1() {
                    list.SetGraphicsRootConstantBufferView(cbv, address + b1_offset);
                }
            }
            if let Some(table) = layout.srv_table {
                list.SetGraphicsRootDescriptorTable(table, srv_gpu);
            }
        }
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

    // 5. Source -> COMMON (oracle step 7). The tracker's end-of-list restore would do this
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
/// `variant` selects the oracle PSO (`pso`/`psoSharpen`/`psoHdr`/`psoHdrSharpen`); `values` is
/// the `b0`/`b1` payload the variant declares. The SDR bilinear variant has no parameter block,
/// so the SDR pixels are byte-identical to W3; only the descriptor mechanism changed (the SRV is
/// written into the module's ring instead of copied out of the session heap, see the module doc).
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_scaled_blit(
    context: &mut CommandContext,
    device: &Device,
    blit: &mut BlitPipelines,
    pipeline: &Arc<GraphicsPipeline>,
    source: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
    variant: BlitVariant,
    values: BlitParamValues,
) -> Result<(), BridgeError> {
    record_fullscreen_sample(
        context,
        device,
        blit,
        &SCALED_BLIT_LABELS,
        0,
        variant,
        pipeline,
        source,
        back_buffer,
        values,
    )?;
    counter!("native.surface.blit.scaled").inc();
    if variant.is_hdr() {
        counter!("native.surface.blit.pq").inc();
    }
    if variant.sharpen() {
        counter!("native.surface.blit.cas").inc();
    }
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
/// and are recorded by [`record_fullscreen_sample`]. On an HDR10 back buffer the variant is
/// [`BlitVariant::HudHdr`] (`psoHdrHud`): de-premultiply → PQ → re-premultiply, `b1` = the same
/// paper-white block the world present used. **Ordering contract:** the world blit writes the
/// back buffer first, this draw follows on the same open list, and only then does Java
/// submit/present; the composite therefore never reads a half-written frame and the back buffer
/// is back in `COMMON` before the present.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record_hud_composite(
    context: &mut CommandContext,
    device: &Device,
    blit: &mut BlitPipelines,
    pipeline: &Arc<GraphicsPipeline>,
    overlay: &Texture,
    back_buffer: &ScaledBackBuffer<'_>,
    variant: BlitVariant,
    values: BlitParamValues,
) -> Result<(), BridgeError> {
    record_fullscreen_sample(
        context,
        device,
        blit,
        &HUD_COMPOSITE_LABELS,
        1,
        variant,
        pipeline,
        overlay,
        back_buffer,
        values,
    )?;
    counter!("native.surface.hud.composite_recorded").inc();
    if variant.is_hdr() {
        counter!("native.surface.hud.pq").inc();
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// CPU reference math for the HDR10 transfer (test/probe only)
// ---------------------------------------------------------------------------

/// The SDR→HDR10 transfer, reproduced from `native/src/dx12_hdr.cpp:349-400`.
///
/// This is the reference the GPU probes compare their readback against. It is compiled only for
/// tests: the shipped path is the HLSL above, and the JNI readback diagnostic deliberately does
/// **not** PQ-decode (`JNI-BRIDGE.md` §7 #17).
#[cfg(test)]
pub(crate) mod pq {
    /// The shipped default paper-white level (`dx12_hdr.cpp:31`).
    pub(crate) const DEFAULT_PAPER_WHITE_NITS: f32 = 203.0;

    /// sRGB EOTF (`hdrSrgbToLinear`).
    pub(crate) fn srgb_to_linear(value: f32) -> f32 {
        if value <= 0.0 {
            0.0
        } else if value >= 1.0 {
            1.0
        } else if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }

    /// SMPTE ST 2084 inverse EOTF: absolute luminance (nits) → PQ code (`hdrLinearToPq`).
    pub(crate) fn linear_to_pq(nits: f32) -> f32 {
        let m1 = 0.159_301_76_f32;
        let m2 = 78.843_75f32;
        let c1 = 0.835_937_5f32;
        let c2 = 18.851_563_f32;
        let c3 = 18.687_5f32;
        let y = (nits / 10_000.0).max(0.0);
        let yp = y.powf(m1);
        ((c1 + c2 * yp) / (1.0 + c3 * yp)).max(0.0).powf(m2)
    }

    /// SMPTE ST 2084 EOTF: PQ code → absolute luminance (nits) (`hdrPqToLinear`).
    pub(crate) fn pq_to_linear(code: f32) -> f32 {
        let m1 = 0.159_301_76_f32;
        let m2 = 78.843_75f32;
        let c1 = 0.835_937_5f32;
        let c2 = 18.851_563_f32;
        let c3 = 18.687_5f32;
        if code <= 0.0 {
            return 0.0;
        }
        let p = code.powf(1.0 / m2);
        let numerator = (p - c1).max(0.0);
        let denominator = c2 - c3 * p;
        if denominator <= 1e-9 {
            return 10_000.0;
        }
        10_000.0 * (numerator / denominator).powf(1.0 / m1)
    }

    /// SDR sRGB value → PQ code at `paper_white_nits` (`hdrSdrToPq`).
    pub(crate) fn sdr_to_pq(value: f32, paper_white_nits: f32) -> f32 {
        linear_to_pq(srgb_to_linear(value) * paper_white_nits)
    }

    /// Rec.709 → Rec.2020 primaries (`Rec709ToRec2020` in the prelude).
    pub(crate) fn rec709_to_rec2020(color: [f32; 3]) -> [f32; 3] {
        [
            color[0] * 0.627_404 + color[1] * 0.329_282 + color[2] * 0.043_313_6,
            color[0] * 0.069_097_0 + color[1] * 0.919_54 + color[2] * 0.011_361_2,
            color[0] * 0.016_391_6 + color[1] * 0.088_013_2 + color[2] * 0.895_595,
        ]
    }

    /// Decode one `R10G10B10A2_UNORM` texel to its normalized `(r, g, b, a)` code values.
    pub(crate) fn decode_r10g10b10a2(texel: [u8; 4]) -> [f32; 4] {
        let word = u32::from_le_bytes(texel);
        [
            (word & 0x3ff) as f32 / 1023.0,
            ((word >> 10) & 0x3ff) as f32 / 1023.0,
            ((word >> 20) & 0x3ff) as f32 / 1023.0,
            ((word >> 30) & 0x3) as f32 / 3.0,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc_for(variant: BlitVariant, target: DXGI_FORMAT) -> GraphicsPipelineDesc {
        let format = back_buffer_format(target).expect("supported target");
        fullscreen_pipeline_desc(format, vec![1, 2, 3], vec![4, 5, 6], target, variant)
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
    fn the_sdr_bilinear_descriptor_is_one_sampled_image_and_is_unchanged() {
        let desc = desc_for(BlitVariant::Present, DXGI_FORMAT_R8G8B8A8_UNORM);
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
        // Exactly the W3/oracle root plan: one SRV table + LINEAR/CLAMP s0, no CBV, no UAV,
        // no root constants. The SDR present path stays byte-identical to the W3 port.
        assert_eq!(
            desc.bindings(),
            &[ShaderBinding::new(BindingKind::SampledImage, 0)]
        );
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
        // The world present always uses the bilinear body; `compose_pixel_shader` is identity
        // for the SDR present/HUD variants.
        assert_eq!(compose_pixel_shader(BlitVariant::Present), FULLSCREEN_PS);
    }

    #[test]
    fn the_hdr10_variant_is_a_separate_pso_identity() {
        let sdr = desc_for(BlitVariant::Present, DXGI_FORMAT_R8G8B8A8_UNORM);
        let hdr = desc_for(BlitVariant::PresentHdr, DXGI_FORMAT_R10G10B10A2_UNORM);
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
        assert_eq!(hdr.name(), Some("dx12BlitHdr rt=R10G10B10A2_UNORM"));
    }

    #[test]
    fn the_six_variants_have_distinct_create_info_identities_and_root_plans() {
        let variants = [
            BlitVariant::Present,
            BlitVariant::PresentSharpen,
            BlitVariant::PresentHdr,
            BlitVariant::PresentHdrSharpen,
            BlitVariant::Hud,
            BlitVariant::HudHdr,
        ];
        let mut keys = Vec::new();
        for variant in variants {
            let target = if variant.is_hdr() {
                DXGI_FORMAT_R10G10B10A2_UNORM
            } else {
                DXGI_FORMAT_R8G8B8A8_UNORM
            };
            let desc = desc_for(variant, target);
            keys.push(redstone_gpu::PipelineKey::of(&desc));
            let plan = desc.root_signature_plan().expect("plan");
            let expected_cbv = u32::from(variant.sharpen()) + u32::from(variant.is_hdr());
            assert_eq!(plan.cbv_count(), expected_cbv, "{variant:?}");
            // The SRV table follows the CBVs; `push_descriptors` binds the same indices.
            assert_eq!(
                plan.layout().srv_table,
                Some(expected_cbv),
                "{variant:?} root table index"
            );
            assert_eq!(
                plan.layout().root_constants,
                None,
                "root CBVs, not constants"
            );
            assert_eq!(plan.srv_registers(), &[0], "{variant:?}");
            assert_eq!(
                desc.color_targets()[0].blend,
                variant.blend(),
                "{variant:?} blend"
            );
        }
        // Every variant is a distinct CreateInfo (no cache collision can hand one variant
        // another's PSO).
        for (index, key) in keys.iter().enumerate() {
            for other in &keys[index + 1..] {
                assert_ne!(key, other, "two variants share a pipeline key");
            }
        }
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
    fn the_hdr_variants_apply_exactly_one_transfer_and_one_gamma_decode() {
        // The oracle's prelude, verbatim (`dx12_blit_shaders.h:81-113`).
        for needle in [
            "cbuffer HdrParams : register(b1, space0)",
            "float paperWhiteNits;",
            "SrgbToLinear",
            "Rec709ToRec2020",
            "float LinearToPqScalar(float nits)",
            "SdrToPq2020",
            "step(c, float3(0.04045, 0.04045, 0.04045))",
        ] {
            assert!(HDR_PRELUDE.contains(needle), "prelude missing {needle}");
        }
        assert!(HDR_PS.contains("SdrToPq2020(s.rgb)"));
        assert!(HDR_HUD_PS.contains("float3 straight = "));
        assert!(HDR_HUD_PS.contains("c.rgb / a"));
        assert!(HDR_HUD_PS.contains("pq * a"));
        assert!(HDR_SHARPEN_PS.contains("SdrToPq2020(sharp)"));
        assert!(HDR_SHARPEN_PS.contains("clamp((c.rgb - blur) * sharpness"));
        // No double gamma: the transfer is applied exactly once (one SdrToPq2020 call in each
        // body), and the source is *not* pre-multiplied by the paper white.
        for (body, expected) in [(HDR_PS, 1usize), (HDR_SHARPEN_PS, 1), (HDR_HUD_PS, 1)] {
            assert_eq!(body.matches("SdrToPq2020(").count(), expected);
            assert!(!body.contains("pow(sharp"));
        }
        // The compiled translation unit is prelude + body, exactly like the oracle.
        let composed = compose_pixel_shader(BlitVariant::PresentHdr);
        assert!(composed.starts_with("cbuffer HdrParams"));
        assert!(composed.ends_with(HDR_PS));
        // The SDR bodies stay free of the PQ transfer (no accidental gamma on the SDR path).
        for body in [FULLSCREEN_PS, SHARPEN_PS] {
            assert!(!body.contains("LinearToPq"));
            assert!(!body.contains("Rec709ToRec2020"));
            assert!(!body.contains("paperWhiteNits"));
        }
    }

    #[test]
    fn the_cas_body_is_the_oracle_five_tap_unsharp_mask() {
        assert!(SHARPEN_PS.contains("cbuffer BlitParams : register(b0, space0)"));
        for tap in ["-texelSize.y", "texelSize.y", "texelSize.x", "-texelSize.x"] {
            assert!(SHARPEN_PS.contains(tap), "tap {tap} missing");
        }
        assert!(SHARPEN_PS.contains("(n + s + e + w) * 0.25"));
        // ±0.15 ring clamp and a saturated result, exactly as the oracle.
        assert!(SHARPEN_PS.contains("clamp((c.rgb - blur) * sharpness, -0.15, 0.15)"));
        assert!(SHARPEN_PS.contains("saturate(c.rgb + diff)"));
        assert!(SHARPEN_PS.contains("return float4(saturate(c.rgb + diff), c.a);"));
    }

    #[test]
    fn the_param_values_pack_the_oracle_root_constant_layout() {
        let sharpen = BlitParamValues::sharpen(0.75, 857, 482);
        assert_eq!(sharpen.sharpen[0], 0.75);
        assert!((sharpen.sharpen[1] - 1.0 / 857.0).abs() < 1e-7);
        assert!((sharpen.sharpen[2] - 1.0 / 482.0).abs() < 1e-7);
        assert_eq!(sharpen.sharpen[3], 0.0);
        assert_eq!(sharpen.hdr, [0.0; 4]);
        let hdr = BlitParamValues::hdr(203);
        assert_eq!(hdr.hdr, [203.0, 0.0, 1.0, 0.0]);
        let both = BlitParamValues::hdr_sharpen(400, 0.5, 0, 0);
        assert_eq!(both.hdr, [400.0, 0.0, 1.0, 0.0]);
        assert_eq!(both.sharpen[0], 0.5);
        assert_eq!(both.sharpen[1], 0.0, "a zero width yields no texel step");
        // `for_variant` only fills the blocks the variant declares.
        assert_eq!(
            BlitParamValues::for_variant(BlitVariant::Present, 203, 0.8, 8, 8),
            BlitParamValues::default()
        );
        assert_eq!(
            BlitParamValues::for_variant(BlitVariant::HudHdr, 203, 0.8, 8, 8),
            BlitParamValues::hdr(203)
        );
        assert_eq!(
            BlitParamValues::for_variant(BlitVariant::PresentSharpen, 203, 0.8, 8, 8),
            BlitParamValues::sharpen(0.8, 8, 8)
        );
    }

    #[test]
    fn the_parameter_buffer_offsets_are_two_fifty_six_aligned_and_distinct() {
        for slot in 0..PARAM_FRAME_SLOTS {
            let (b0, b1) = BlitParams::offsets(slot);
            assert_eq!(b0 % 256, 0, "root-CBV offset must be 256-aligned");
            assert_eq!(b1 % 256, 0);
            assert_ne!(b0, b1);
        }
        // The blocks never alias across slots.
        let all: Vec<u64> = (0..PARAM_FRAME_SLOTS)
            .flat_map(|slot| {
                let (b0, b1) = BlitParams::offsets(slot);
                [b0, b1]
            })
            .collect();
        assert_eq!(all.len(), PARAM_SLOTS);
        assert_eq!(PARAM_FRAME_SLOTS, RING_SLOTS * BLIT_DRAWS_PER_FRAME);
        assert_eq!(PARAM_BUFFER_BYTES, 12 * 256);
        assert_eq!(BLIT_SRV_SLOTS, PARAM_FRAME_SLOTS);
        for (index, offset) in all.iter().enumerate() {
            assert!(!all[index + 1..].contains(offset));
            assert!(*offset + 16 <= PARAM_BUFFER_BYTES);
        }
    }

    #[test]
    fn the_pq_reference_matches_smpte_st_2084() {
        // Values from the standard's inverse EOTF (10-bit code = the normalized PQ value).
        let cases = [
            (100.0f32, 0.508_078_4f32),
            (203.0, 0.580_688_9),
            (1000.0, 0.751_827_1),
            (10_000.0, 1.0),
        ];
        for (nits, expected) in cases {
            let code = pq::linear_to_pq(nits);
            assert!(
                (code - expected).abs() < 1e-5,
                "PQ({nits} nits) = {code}, expected {expected}"
            );
        }
        // Round trip through the EOTF.
        for nits in [10.0f32, 100.0, 203.0, 1000.0] {
            let back = pq::pq_to_linear(pq::linear_to_pq(nits));
            assert!((back - nits).abs() < 0.05, "{nits} -> {back}");
        }
    }

    #[test]
    fn the_sdr_to_pq_curve_is_monotonic_and_zero_is_zero() {
        let mut previous = -1.0f32;
        for step in 0..=20 {
            let value = step as f32 / 20.0;
            let code = pq::sdr_to_pq(value, pq::DEFAULT_PAPER_WHITE_NITS);
            assert!(code.is_finite(), "PQ({value}) is not finite");
            assert!(
                (0.0..=1.0).contains(&code),
                "PQ({value}) = {code} outside 0..1"
            );
            assert!(code > previous, "PQ curve must be strictly increasing");
            previous = code;
        }
        // 1.0 SDR white maps to PQ(203 nits), not PQ(10000) and not 1.0: that is the paper-white
        // definition (a distinct value from the naive `linear_to_pq(1.0)` = 1.0).
        assert!(
            (pq::sdr_to_pq(1.0, 203.0) - 0.580_688_9).abs() < 1e-5,
            "SDR white at 203 nits must be PQ(203), not capped at 1.0"
        );
        assert!(pq::sdr_to_pq(1.0, 203.0) < 0.6);
        // A 0.5 grey is the sRGB EOTF of 0.5 times the paper white, not a naive 0.5*203.
        assert!((pq::sdr_to_pq(0.5, 203.0) - 0.427_019).abs() < 1e-4);
        assert!(pq::sdr_to_pq(0.0, 203.0) < 1e-5);
        // A grey is achromatic after the Rec.2020 matrix (each row sums to 1).
        let grey = pq::rec709_to_rec2020([0.5, 0.5, 0.5]);
        for channel in grey {
            assert!((channel - 0.5).abs() < 1e-6, "grey shifted: {grey:?}");
        }
    }

    #[test]
    fn the_hud_variant_is_premultiplied_alpha_over_the_world_image() {
        let desc = desc_for(BlitVariant::Hud, DXGI_FORMAT_R8G8B8A8_UNORM);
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
        // HDR10: the same blend, the 10-bit RTV and the b1 paper-white block.
        let hud_hdr = desc_for(BlitVariant::HudHdr, DXGI_FORMAT_R10G10B10A2_UNORM);
        assert_eq!(
            hud_hdr.color_targets()[0].format.map(GpuFormat::ordinal),
            Some(48)
        );
        assert_eq!(hud_hdr.color_targets()[0].blend, Some(PREMULTIPLIED_OVER));
        assert_eq!(
            hud_hdr
                .root_signature_plan()
                .expect("hud hdr plan")
                .cbv_count(),
            1
        );
        assert_eq!(hud_hdr.name(), Some("dx12BlitHudHdr rt=R10G10B10A2_UNORM"));
        assert_eq!(
            compose_pixel_shader(BlitVariant::HudHdr),
            format!("{HDR_PRELUDE}{HDR_HUD_PS}")
        );
    }

    #[test]
    fn the_hud_composite_reuses_the_world_blit_shader_and_sampler() {
        // The oracle's kBlitHudPS is character-for-character kBlitPS: the GUI target is already
        // premultiplied, so the blend state (not a second shader) does the composite.
        let present = desc_for(BlitVariant::Present, DXGI_FORMAT_R8G8B8A8_UNORM);
        let hud = desc_for(BlitVariant::Hud, DXGI_FORMAT_R8G8B8A8_UNORM);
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
        assert_eq!(compose_pixel_shader(BlitVariant::Hud), FULLSCREEN_PS);
    }

    #[test]
    fn the_variant_helpers_map_transfer_and_cas_to_the_oracle_psos() {
        assert_eq!(
            BlitVariant::present(false, false),
            BlitVariant::Present,
            "the shipped SDR path is the plain bilinear pso"
        );
        assert_eq!(
            BlitVariant::present(false, true),
            BlitVariant::PresentSharpen
        );
        assert_eq!(BlitVariant::present(true, false), BlitVariant::PresentHdr);
        assert_eq!(
            BlitVariant::present(true, true),
            BlitVariant::PresentHdrSharpen
        );
        assert_eq!(BlitVariant::hud(false), BlitVariant::Hud);
        assert_eq!(BlitVariant::hud(true), BlitVariant::HudHdr);
        assert!(!BlitVariant::Present.is_hdr() && !BlitVariant::Present.sharpen());
        assert!(BlitVariant::PresentSharpen.sharpen());
        assert!(BlitVariant::PresentHdr.is_hdr());
        assert!(
            BlitVariant::PresentHdrSharpen.is_hdr() && BlitVariant::PresentHdrSharpen.sharpen()
        );
        assert!(!BlitVariant::Hud.sharpen(), "the HUD is never sharpened");
        assert!(BlitVariant::HudHdr.is_hdr() && BlitVariant::HudHdr.is_hud());
        // The oracle's six PSO names, one per variant.
        let names: Vec<&str> = [
            BlitVariant::Present,
            BlitVariant::PresentSharpen,
            BlitVariant::PresentHdr,
            BlitVariant::PresentHdrSharpen,
            BlitVariant::Hud,
            BlitVariant::HudHdr,
        ]
        .iter()
        .map(|variant| variant.name())
        .collect();
        assert_eq!(
            names,
            [
                "dx12Blit",
                "dx12BlitSharpen",
                "dx12BlitHdr",
                "dx12BlitHdrSharpen",
                "dx12BlitHud",
                "dx12BlitHudHdr"
            ]
        );
    }
}
