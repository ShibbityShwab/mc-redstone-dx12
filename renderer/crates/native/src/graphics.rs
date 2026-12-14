//! Graphics-pipeline construction for the JNI bridge (W3.3).
//!
//! `Dx12Native.dx12CreateGraphicsPipeline(ByteBuffer)` hands the native layer one packed
//! little-endian descriptor: the HLSL source pair, the colour/blend state, the depth state, the
//! topology, the vertex input layout (with the semantic names the Java compiler extracted) and the
//! binding table. This module owns the three steps between that buffer and a W2
//! [`GraphicsPipeline`](redstone_gpu::GraphicsPipeline):
//!
//! 1. [`parse_desc`] decodes and validates the wire format (`Dx12Device.buildNativeDesc` writes
//!    it, `native/src/jni_bridge_p4.cpp:45-164` is the frozen reader). Malformed buffers are a
//!    typed [`PipelineBuildError::Desc`] so the JNI layer can throw with a byte-precise message.
//! 2. [`compile_stage`] runs `D3DCompile` (target `vs_5_1` / `ps_5_1` / `cs_5_1`, entry `main`,
//!    flags 0) exactly like the oracle's `compileShaderBytecode`
//!    (`dx12_device.cpp:3923-3940`). The compute half is the shader-pack/LOD P69 path
//!    (`createComputePipeline`, 4911-4924).
//! 3. [`reflect_extra_registers`] reflects the compiled DXBC and reports the SRV/UAV registers the
//!    shader uses but the Java binding table does not declare. `PIPELINE.md` §5 (the ERROR 690
//!    pair) needs them so the W2 root-signature plan and the draw-time NULL tail agree.
//!
//! The W2 layer builds the root signature, both PSO variants, the corrected vertex strides and the
//! `CreateInfo`-identity cache entry ([`graphics_pipeline_desc`]); nothing here duplicates that.
//!
//! Note on the wire format: the Javadoc of `dx12CreateGraphicsPipeline` omits the
//! `semanticCount` + per-name `len`/bytes block that `Dx12Device.buildNativeDesc` writes and the
//! frozen C++ parser reads (`jni_bridge_p4.cpp:119-141`). [`parse_desc`] follows the writers, not
//! the Javadoc; `renderer/docs/JNI-BRIDGE.md` §1.3 records the discrepancy.
//!
//! Deviations from the oracle, both deliberate:
//!
//! * every ordinal/length/count is range-checked at its byte offset (the oracle forwarded
//!   whatever Java sent and silently mapped unknown blend/compare ordinals to defaults);
//! * a malformed descriptor is a hard error instead of "log to stderr and return 0", because the
//!   Java packer is the only writer and a silent zero handle hides the packing bug.

#![allow(unsafe_code)] // D3DCompile / D3DReflect / ID3DBlob are unsafe FFI calls in `windows`.

use redstone_gpu::{
    BindingKind, BlendState, ColorTargetDescription, CullMode, DepthState, FillMode, GpuFormat,
    GraphicsPipelineDesc, PipelineError, PipelineKey, PrimitiveTopology, RasterizerState,
    ShaderBinding, VertexElement,
};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DReflect};
use windows::Win32::Graphics::Direct3D::{
    D3D_SIT_BYTEADDRESS, D3D_SIT_CBUFFER, D3D_SIT_SAMPLER, D3D_SIT_STRUCTURED, D3D_SIT_TBUFFER,
    D3D_SIT_TEXTURE, D3D_SIT_UAV_APPEND_STRUCTURED, D3D_SIT_UAV_CONSUME_STRUCTURED,
    D3D_SIT_UAV_RWBYTEADDRESS, D3D_SIT_UAV_RWSTRUCTURED, D3D_SIT_UAV_RWSTRUCTURED_WITH_COUNTER,
    D3D_SIT_UAV_RWTYPED, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_SHADER_DESC, D3D11_SHADER_INPUT_BIND_DESC, ID3D11ShaderReflection,
};
use windows::core::{Interface, PCSTR};

/// Highest colour-attachment count the ABI can carry (the oracle's `colorCount > 8` guard).
pub(crate) const MAX_COLOR_TARGETS: usize = 8;
/// Highest input-element count the oracle accepts (`elemCount > 64`).
pub(crate) const MAX_INPUT_ELEMENTS: usize = 64;
/// Highest semantic-name count the oracle accepts (`semanticCount > 64`).
pub(crate) const MAX_SEMANTICS: usize = 64;
/// Highest binding-table entry count the oracle accepts (`entryCount > 64`).
pub(crate) const MAX_BINDINGS: usize = 64;
/// `D3D12_INPUT_ELEMENT_DESC::InputSlot` is a 4-bit field.
pub(crate) const MAX_VERTEX_SLOTS: u32 = 16;

/// D3D12 shader-model-5.1 register limits per class (`b0..b31`, `t0..t127`, `u0..u63`).
const MAX_CBV_REGISTER: u32 = 32;
const MAX_SRV_REGISTER: u32 = 128;
const MAX_UAV_REGISTER: u32 = 64;

/// The longest semantic name the ABI accepts (the oracle's `semanticNameLen > 64` guard).
const MAX_SEMANTIC_NAME_BYTES: usize = 64;

const VERTEX_ENTRY: &[u8] = b"vertex\0";
const FRAGMENT_ENTRY: &[u8] = b"fragment\0";
const MAIN_ENTRY: &[u8] = b"main\0";
const VS_TARGET: &[u8] = b"vs_5_1\0";
const PS_TARGET: &[u8] = b"ps_5_1\0";
const COMPUTE_ENTRY: &[u8] = b"compute\0";
const CS_TARGET: &[u8] = b"cs_5_1\0";
// The oracle's graphics fallback profiles (`dx12_device.cpp:4785`).
const VS50_TARGET: &[u8] = b"vs_5_0\0";
const PS50_TARGET: &[u8] = b"ps_5_0\0";

/// A malformed descriptor, a shader that `D3DCompile` rejected, or a W2 pipeline rejection.
#[derive(Debug, thiserror::Error)]
pub(crate) enum PipelineBuildError {
    /// The packed buffer does not match the documented layout.
    #[error("descriptor at byte {offset}: {message}")]
    Desc {
        /// Byte offset of the offending field (or of the first missing byte).
        offset: usize,
        /// What was wrong, with the field name and its value.
        message: String,
    },

    /// `D3DCompile` rejected the HLSL (a data error in the shader, not in the descriptor).
    #[error("{stage} shader (D3DCompile {target}) hr=0x{hr:08X}: {message}")]
    Compile {
        /// `vertex`, `fragment` or `compute`.
        stage: &'static str,
        /// `vs_5_1`, `ps_5_1` or `cs_5_1`.
        target: &'static str,
        /// Raw HRESULT.
        hr: i32,
        /// The compiler's error blob, compacted to one log line.
        message: String,
    },

    /// The W2 pipeline layer rejected the descriptor (a deterministic data error).
    #[error(transparent)]
    Pipeline(#[from] PipelineError),
}

impl PipelineBuildError {
    fn desc(offset: usize, message: impl Into<String>) -> Self {
        Self::Desc {
            offset,
            message: message.into(),
        }
    }
}

/// The decoded `dx12CreateGraphicsPipeline` descriptor, before compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedDesc {
    /// HLSL source for `vs_5_1` (the ABI calls it `vsBytes`; it is text).
    pub(crate) vs_source: Vec<u8>,
    /// HLSL source for `ps_5_1`.
    pub(crate) ps_source: Vec<u8>,
    /// Colour attachments, in slot order; `format: None` is the `-1` unused slot.
    pub(crate) color_targets: Vec<ColorTargetDescription>,
    /// Depth attachment state, absent for the GUI/present pipelines.
    pub(crate) depth: Option<DepthState>,
    /// Primitive topology.
    pub(crate) topology: PrimitiveTopology,
    /// Whether back-face culling is requested (`cullEnabled`).
    ///
    /// Applied as [`RasterizerState::cull`]: `false` → `CULL_MODE_NONE`, `true` →
    /// `CULL_MODE_BACK` (the oracle's mapping, `dx12_device.cpp:4571`).
    pub(crate) cull_enabled: bool,
    /// `PolygonMode` ordinal (`0` fill, `1` wireframe), applied as [`RasterizerState::fill`].
    pub(crate) polygon_mode: i32,
    /// Vertex input elements (the wire `stride` is not stored: W2 derives it from the layout).
    pub(crate) vertex_elements: Vec<VertexElement>,
    /// The binding table in declaration order (entry index == HLSL register).
    pub(crate) bindings: Vec<ShaderBinding>,
    /// Bytes left after the last declared entry (forward-compatibility tail; allowed).
    pub(crate) trailing_bytes: usize,
}

/// SRV/UAV registers a compiled shader uses that the Java binding table does not declare.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct ExtraRegisters {
    /// Missing SRV registers, in reflection order (vertex then pixel, deduplicated).
    pub(crate) srv: Vec<u32>,
    /// Missing UAV registers.
    pub(crate) uav: Vec<u32>,
    /// CBV registers the shader uses without a binding (diagnostic only: a root CBV cannot be
    /// synthesised because its GPU address comes from the draw).
    pub(crate) missing_cbv: Vec<u32>,
    /// Sampler registers with no static sampler (diagnostic only, same reason).
    pub(crate) missing_sampler: Vec<u32>,
    /// Whether the vertex/pixel DXBC reflection succeeded at all.
    pub(crate) reflected: (bool, bool),
}

// ---------------------------------------------------------------------------
// Descriptor decoding
// ---------------------------------------------------------------------------

/// A bounds-checked little-endian reader over the packed descriptor.
struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len() - self.offset
    }

    fn take(&mut self, len: usize, field: &str) -> Result<&'a [u8], PipelineBuildError> {
        if len > self.remaining() {
            return Err(PipelineBuildError::desc(
                self.offset,
                format!(
                    "{field} needs {len} byte(s) but only {} remain",
                    self.remaining()
                ),
            ));
        }
        let start = self.offset;
        self.offset += len;
        Ok(&self.bytes[start..self.offset])
    }

    fn u8(&mut self, field: &str) -> Result<u8, PipelineBuildError> {
        let bytes = self.take(1, field)?;
        Ok(bytes[0])
    }

    fn i32(&mut self, field: &str) -> Result<i32, PipelineBuildError> {
        let bytes = self.take(4, field)?;
        let mut raw = [0u8; 4];
        raw.copy_from_slice(bytes);
        Ok(i32::from_le_bytes(raw))
    }

    /// Read and validate a non-negative integer field.
    fn count(&mut self, field: &str, max: usize) -> Result<usize, PipelineBuildError> {
        let at = self.offset;
        let value = self.i32(field)?;
        if value < 0 {
            return Err(PipelineBuildError::desc(
                at,
                format!("{field} must not be negative (got {value})"),
            ));
        }
        let value = value as usize;
        if value > max {
            return Err(PipelineBuildError::desc(
                at,
                format!("{field} is {value}, the ABI allows at most {max}"),
            ));
        }
        Ok(value)
    }
}

/// Decode and validate the packed `dx12CreateGraphicsPipeline` descriptor.
///
/// The layout is the one `Dx12Device.buildNativeDesc` writes (and `jni_bridge_p4.cpp` reads):
///
/// ```text
/// i32 vsLen; u8[vsLen]; i32 psLen; u8[psLen];
/// i32 colorCount; colorCount x { i32 format; u8 writeMask; u8 blendEnabled;
///                                 u8 srcColor, dstColor, colorOp, srcAlpha, dstAlpha, alphaOp }
/// u8 hasDepth; if hasDepth { i32 depthFormat; u8 depthWrite; u8 depthCompareOp }
/// i32 topology; u8 cullEnabled; i32 polygonMode;
/// i32 inputElementCount; N x { i32 location, binding, format, offset, stride, stepRate }
/// i32 semanticCount; M x { i32 len; u8[len] }
/// i32 entryCount; K x { u8 type; u8 register }
/// ```
pub(crate) fn parse_desc(bytes: &[u8]) -> Result<ParsedDesc, PipelineBuildError> {
    let mut cursor = Cursor::new(bytes);

    let vs_len = positive_len(&mut cursor, "vsLen")?;
    let vs_source = cursor.take(vs_len, "vsLen/HLSL vertex source")?.to_vec();

    let ps_len = positive_len(&mut cursor, "psLen")?;
    let ps_source = cursor.take(ps_len, "psLen/HLSL fragment source")?.to_vec();

    let color_count = cursor.count("colorCount", MAX_COLOR_TARGETS)?;
    let mut color_targets = Vec::with_capacity(color_count);
    for index in 0..color_count {
        let format_field = format!("colorTarget[{index}].format");
        let format_at = cursor.offset;
        let format = cursor.i32(&format_field)?;
        let write_mask = cursor.u8(&format!("colorTarget[{index}].writeMask"))?;
        let blend_enabled = cursor.u8(&format!("colorTarget[{index}].blendEnabled"))? != 0;
        let mut blend = [0u8; 6];
        for (slot, name) in [
            "srcColor", "dstColor", "colorOp", "srcAlpha", "dstAlpha", "alphaOp",
        ]
        .into_iter()
        .enumerate()
        {
            blend[slot] = cursor.u8(&format!("colorTarget[{index}].{name}"))?;
        }
        let target = color_target(index, format_at, format, write_mask, blend_enabled, blend)?;
        color_targets.push(target);
    }

    let has_depth = cursor.u8("hasDepth")? != 0;
    let depth = if has_depth {
        let format_at = cursor.offset;
        let format = cursor.i32("depthFormat")?;
        let write = cursor.u8("depthWrite")? != 0;
        let compare_at = cursor.offset;
        let compare = cursor.u8("depthCompareOp")?;
        if compare > 7 {
            return Err(PipelineBuildError::desc(
                compare_at,
                format!("depthCompareOp is {compare}, expected a CompareOp ordinal 0..=7"),
            ));
        }
        let format = format_ordinal(format_at, "depthFormat", format, FormatUse::Depth)?;
        Some(DepthState {
            format,
            write,
            compare,
        })
    } else {
        None
    };

    let topology_at = cursor.offset;
    let topology = cursor.i32("topology")?;
    let Some(topology) = PrimitiveTopology::from_ordinal(topology) else {
        return Err(PipelineBuildError::desc(
            topology_at,
            format!("topology is {topology}, expected a PrimitiveTopology ordinal 0..=7"),
        ));
    };
    let cull_enabled = cursor.u8("cullEnabled")? != 0;
    let polygon_at = cursor.offset;
    let polygon_mode = cursor.i32("polygonMode")?;
    if !(0..=1).contains(&polygon_mode) {
        return Err(PipelineBuildError::desc(
            polygon_at,
            format!("polygonMode is {polygon_mode}, expected a PolygonMode ordinal 0..=1"),
        ));
    }

    let element_count = cursor.count("inputElementCount", MAX_INPUT_ELEMENTS)?;
    let mut vertex_elements = Vec::with_capacity(element_count);
    for index in 0..element_count {
        let location_at = cursor.offset;
        let location = cursor.i32(&format!("inputElement[{index}].location"))?;
        let binding_at = cursor.offset;
        let binding = cursor.i32(&format!("inputElement[{index}].binding"))?;
        let format_at = cursor.offset;
        let format = cursor.i32(&format!("inputElement[{index}].format"))?;
        let offset_at = cursor.offset;
        let offset = cursor.i32(&format!("inputElement[{index}].offset"))?;
        let stride_at = cursor.offset;
        let stride = cursor.i32(&format!("inputElement[{index}].stride"))?;
        let step_at = cursor.offset;
        let step_rate = cursor.i32(&format!("inputElement[{index}].stepRate"))?;
        if location < 0 {
            return Err(PipelineBuildError::desc(
                location_at,
                format!("inputElement[{index}].location is {location}, expected >= 0"),
            ));
        }
        if !(0..i32::from(MAX_VERTEX_SLOTS as u16)).contains(&binding) {
            return Err(PipelineBuildError::desc(
                binding_at,
                format!(
                    "inputElement[{index}].binding is {binding}, expected an input slot 0..{MAX_VERTEX_SLOTS}"
                ),
            ));
        }
        let gpu_format = format_ordinal(
            format_at,
            &format!("inputElement[{index}].format"),
            format,
            FormatUse::Vertex,
        )?;
        if offset < 0 {
            return Err(PipelineBuildError::desc(
                offset_at,
                format!("inputElement[{index}].offset is {offset}, expected >= 0"),
            ));
        }
        if stride < 0 {
            return Err(PipelineBuildError::desc(
                stride_at,
                format!("inputElement[{index}].stride is {stride}, expected >= 0"),
            ));
        }
        if step_rate < 0 {
            return Err(PipelineBuildError::desc(
                step_at,
                format!("inputElement[{index}].stepRate is {step_rate}, expected >= 0"),
            ));
        }
        vertex_elements.push(VertexElement {
            location: location as u32,
            binding: binding as u32,
            format: gpu_format,
            offset: offset as u32,
            step_rate: step_rate as u32,
            semantic: None,
        });
    }

    let semantic_count = cursor.count("semanticCount", MAX_SEMANTICS)?;
    for index in 0..semantic_count {
        let name_at = cursor.offset;
        let length = cursor.count(
            &format!("semantic[{index}].length"),
            MAX_SEMANTIC_NAME_BYTES,
        )?;
        let raw = cursor.take(length, &format!("semantic[{index}].name"))?;
        if raw.is_empty() {
            // The oracle treats an empty semantic as "fall back to TEXCOORD<location>".
            continue;
        }
        let name = std::str::from_utf8(raw).map_err(|_| {
            PipelineBuildError::desc(name_at, format!("semantic[{index}] is not valid UTF-8"))
        })?;
        if index < vertex_elements.len() {
            vertex_elements[index].semantic = Some(name.to_owned());
        }
        // More names than elements is tolerated (the oracle ignores the extras): Java pads the
        // list for the vertex format's elements, which can exceed the shader's declared inputs.
    }

    let entry_count = cursor.count("entryCount", MAX_BINDINGS)?;
    let mut bindings = Vec::with_capacity(entry_count);
    let mut seen_cbv: Vec<u32> = Vec::new();
    let mut seen_srv: Vec<u32> = Vec::new();
    let mut seen_uav: Vec<u32> = Vec::new();
    for index in 0..entry_count {
        let type_at = cursor.offset;
        let type_ordinal = cursor.u8(&format!("entry[{index}].type"))?;
        let register_at = cursor.offset;
        let register = cursor.u8(&format!("entry[{index}].register"))?;
        let Some(kind) = BindingKind::from_ordinal(type_ordinal) else {
            return Err(PipelineBuildError::desc(
                type_at,
                format!(
                    "entry[{index}].type is {type_ordinal}, expected a BindingKind ordinal 0..=7 \
                     (0=CBV, 1=SRV+sampler, 2=texel SRV, 3=sampled image, 4=voxel LOD, 5=UAV, \
                     6=structured SRV, 7=3D noise)"
                ),
            ));
        };
        let register = u32::from(register);
        let (limit, seen, class) = if kind.is_constant_buffer() {
            (MAX_CBV_REGISTER, &mut seen_cbv, "CBV")
        } else if kind.is_uav() {
            (MAX_UAV_REGISTER, &mut seen_uav, "UAV")
        } else {
            (MAX_SRV_REGISTER, &mut seen_srv, "SRV")
        };
        if register >= limit {
            return Err(PipelineBuildError::desc(
                register_at,
                format!(
                    "entry[{index}].register is {register}, but a shader-model-5.1 {class} \
                     register must be < {limit}"
                ),
            ));
        }
        if seen.contains(&register) {
            return Err(PipelineBuildError::desc(
                register_at,
                format!(
                    "entry[{index}] declares {class} register {register} a second time; a root \
                     signature requires one range per register"
                ),
            ));
        }
        seen.push(register);
        bindings.push(ShaderBinding::new(kind, register));
    }

    Ok(ParsedDesc {
        vs_source,
        ps_source,
        color_targets,
        depth,
        topology,
        cull_enabled,
        polygon_mode,
        vertex_elements,
        bindings,
        trailing_bytes: cursor.remaining(),
    })
}

fn positive_len(cursor: &mut Cursor<'_>, field: &str) -> Result<usize, PipelineBuildError> {
    let at = cursor.offset;
    let value = cursor.i32(field)?;
    if value <= 0 {
        return Err(PipelineBuildError::desc(
            at,
            format!("{field} is {value}, expected a positive HLSL source length"),
        ));
    }
    if value as usize > cursor.remaining() {
        return Err(PipelineBuildError::desc(
            at,
            format!(
                "{field} is {value} but only {} byte(s) follow",
                cursor.remaining()
            ),
        ));
    }
    Ok(value as usize)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FormatUse {
    Color,
    Vertex,
    Depth,
}

fn format_ordinal(
    at: usize,
    field: &str,
    ordinal: i32,
    use_kind: FormatUse,
) -> Result<GpuFormat, PipelineBuildError> {
    let format = GpuFormat::from_java(ordinal).map_err(|error| {
        PipelineBuildError::desc(at, format!("{field} ordinal {ordinal} is invalid: {error}"))
    })?;
    match use_kind {
        FormatUse::Color => {
            format.texture_format().map_err(|error| {
                PipelineBuildError::desc(
                    at,
                    format!("{field} ordinal {ordinal} is not a colour-attachment format: {error}"),
                )
            })?;
        }
        FormatUse::Vertex => {
            format.vertex_format().map_err(|error| {
                PipelineBuildError::desc(
                    at,
                    format!("{field} ordinal {ordinal} is not a vertex-input format: {error}"),
                )
            })?;
        }
        FormatUse::Depth => {
            if !format.has_depth_aspect() {
                return Err(PipelineBuildError::desc(
                    at,
                    format!("{field} ordinal {ordinal} has no depth aspect"),
                ));
            }
        }
    }
    Ok(format)
}

fn color_target(
    index: usize,
    format_at: usize,
    format: i32,
    write_mask: u8,
    blend_enabled: bool,
    blend: [u8; 6],
) -> Result<ColorTargetDescription, PipelineBuildError> {
    if write_mask > 0x0F {
        return Err(PipelineBuildError::desc(
            format_at + 4,
            format!("colorTarget[{index}].writeMask is 0x{write_mask:02X}, expected at most 0x0F"),
        ));
    }
    let blend_at = format_at + 4;
    let blend = BlendState {
        src_color: blend[0],
        dst_color: blend[1],
        color_op: blend[2],
        src_alpha: blend[3],
        dst_alpha: blend[4],
        alpha_op: blend[5],
    };
    // The ordinals are validated even when blending is off: the descriptor still carries them and
    // the oracle wrote them into the blend state regardless of `BlendEnable`.
    for (slot, (value, max, name)) in [
        (blend.src_color, 14, "srcColor"),
        (blend.dst_color, 14, "dstColor"),
        (blend.color_op, 4, "colorOp"),
        (blend.src_alpha, 14, "srcAlpha"),
        (blend.dst_alpha, 14, "dstAlpha"),
        (blend.alpha_op, 4, "alphaOp"),
    ]
    .into_iter()
    .enumerate()
    {
        if value > max {
            return Err(PipelineBuildError::desc(
                blend_at + 2 + slot,
                format!("colorTarget[{index}].{name} is {value}, expected an ordinal 0..={max}"),
            ));
        }
    }
    if format == -1 {
        // `-1` is the Java "unused slot" marker: DXGI_FORMAT_UNKNOWN, no blend, no write.
        return Ok(ColorTargetDescription {
            format: None,
            write_mask: 0,
            blend: None,
        });
    }
    let gpu_format = format_ordinal(
        format_at,
        &format!("colorTarget[{index}].format"),
        format,
        FormatUse::Color,
    )?;
    Ok(ColorTargetDescription {
        format: Some(gpu_format),
        write_mask,
        blend: blend_enabled.then_some(blend),
    })
}

// ---------------------------------------------------------------------------
// HLSL compilation
// ---------------------------------------------------------------------------

/// Compile one HLSL source with `D3DCompile` into SM 5.1 DXBC.
///
/// Mirrors the oracle (`dx12_device.cpp:3923-3940`): entry point `main`, default flags
/// (`flags1 = flags2 = 0`), the compiler's first error blob carried in the error message.
/// The target is the caller's already-frozen profile string; the entry stays `main` because the
/// ABI hands over one function per stage, exactly like the oracle.
pub(crate) fn compile_stage(
    stage: &'static str,
    source: &[u8],
    target: &'static str,
) -> Result<Vec<u8>, PipelineBuildError> {
    let source_name = match stage {
        "vertex" => VERTEX_ENTRY,
        "fragment" => FRAGMENT_ENTRY,
        "compute" => COMPUTE_ENTRY,
        other => {
            return Err(PipelineBuildError::Compile {
                stage: other,
                target,
                hr: 0,
                message: format!("unknown shader stage {other:?}"),
            });
        }
    };
    let target_name = match target {
        "vs_5_1" => VS_TARGET,
        "ps_5_1" => PS_TARGET,
        "cs_5_1" => CS_TARGET,
        "vs_5_0" => VS50_TARGET,
        "ps_5_0" => PS50_TARGET,
        other => {
            return Err(PipelineBuildError::Compile {
                stage,
                target: other,
                hr: 0,
                message: format!("unsupported shader-model target {other:?}"),
            });
        }
    };
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the pointers are valid for the call: `source` is a live slice, the three names are
    // static NUL-terminated byte strings, and `code`/`errors` are writable out parameters that
    // receive owned blobs. No include handler is used (`None`), which is what the oracle does.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::from_raw(source_name.as_ptr()),
            None,
            None::<&windows::Win32::Graphics::Direct3D::ID3DInclude>,
            PCSTR::from_raw(MAIN_ENTRY.as_ptr()),
            PCSTR::from_raw(target_name.as_ptr()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    match result {
        Ok(()) => {
            let blob = code.ok_or_else(|| PipelineBuildError::Compile {
                stage,
                target,
                hr: 0,
                message: "D3DCompile succeeded but produced no bytecode blob".to_owned(),
            })?;
            // SAFETY: the blob is live and owns its buffer; the slice is copied out before the
            // blob is dropped at the end of this function.
            let bytes = unsafe {
                let pointer = blob.GetBufferPointer().cast::<u8>();
                let length = blob.GetBufferSize();
                std::slice::from_raw_parts(pointer, length)
            };
            if bytes.is_empty() {
                return Err(PipelineBuildError::Compile {
                    stage,
                    target,
                    hr: 0,
                    message: "D3DCompile produced an empty bytecode blob".to_owned(),
                });
            }
            Ok(bytes.to_vec())
        }
        Err(error) => Err(PipelineBuildError::Compile {
            stage,
            target,
            hr: error.code().0,
            message: blob_text(errors.as_ref()),
        }),
    }
}

/// Compile a runtime compute shader with the frozen oracle's profile (`cs_5_1`, entry `main`).
///
/// The ABI's `dx12CreateComputePipeline` carries HLSL source, not bytecode, so this compile is
/// the compute counterpart of [`compile_stage`]'s graphics calls. It deliberately uses
/// `D3DCompile` (the OS `d3dcompiler_47.dll`) rather than DXC: the frozen
/// `createComputePipeline` compiles `cs_5_1` (`dx12_device.cpp:4924`), and DXC has no DXBC /
/// shader-model-5 profile. See `renderer/docs/PIPELINE.md` §8.2.
pub(crate) fn compile_compute(source: &[u8]) -> Result<Vec<u8>, PipelineBuildError> {
    compile_stage("compute", source, "cs_5_1")
}

/// The compiler's error text as one line (the diag sink is line-oriented).
fn blob_text(blob: Option<&ID3DBlob>) -> String {
    let Some(blob) = blob else {
        return "D3DCompile reported no error text".to_owned();
    };
    // SAFETY: the blob is live and owns its buffer; the slice is only read and copied.
    let text = unsafe {
        let pointer = blob.GetBufferPointer().cast::<u8>();
        let length = blob.GetBufferSize();
        String::from_utf8_lossy(std::slice::from_raw_parts(pointer, length)).into_owned()
    };
    let compact = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    if compact.chars().count() > 512 {
        let mut truncated: String = compact.chars().take(512).collect();
        truncated.push_str("...");
        truncated
    } else if compact.is_empty() {
        "D3DCompile reported no error text".to_owned()
    } else {
        compact
    }
}

// ---------------------------------------------------------------------------
// DXBC reflection (the ERROR 690 pair)
// ---------------------------------------------------------------------------

/// Reflect the compiled shaders and report the SRV/UAV registers the binding table omits.
///
/// Best-effort like the oracle: a failed reflection logs once and yields no extras, so a
/// reflection outage cannot turn pipeline creation into a hard failure. The caller builds the
/// root signature from [`ExtraRegisters::srv`]/[`uav`] and fills the table tail with NULL
/// descriptors; the two halves must move together (`PIPELINE.md` §5).
pub(crate) fn reflect_extra_registers(
    vs_bytecode: &[u8],
    ps_bytecode: &[u8],
    bindings: &[ShaderBinding],
) -> ExtraRegisters {
    let mut extras = ExtraRegisters::default();
    let mut uses = Vec::new();
    for (stage, bytecode) in [("vertex", vs_bytecode), ("fragment", ps_bytecode)] {
        match reflect_stage(bytecode) {
            Ok(use_) => {
                if stage == "vertex" {
                    extras.reflected.0 = true;
                } else {
                    extras.reflected.1 = true;
                }
                uses.push(use_);
            }
            Err(error) => {
                redstone_diag::log(
                    redstone_diag::Level::Warn,
                    format!(
                        "[dx12-native] createGraphicsPipeline: {stage} DXBC reflection failed \
                         ({error}); the root signature will not cover undeclared registers \
                         (ERROR 690 risk for subpass/input-attachment pipelines)"
                    ),
                );
            }
        }
    }
    let bound_srv: Vec<u32> = bindings
        .iter()
        .filter(|binding| binding.kind.is_srv())
        .map(|binding| binding.register)
        .collect();
    let bound_uav: Vec<u32> = bindings
        .iter()
        .filter(|binding| binding.kind.is_uav())
        .map(|binding| binding.register)
        .collect();
    let bound_cbv: Vec<u32> = bindings
        .iter()
        .filter(|binding| binding.kind.is_constant_buffer())
        .map(|binding| binding.register)
        .collect();
    let static_sampler: Vec<u32> = bindings
        .iter()
        .filter(|binding| binding.kind.static_sampler().is_some())
        .map(|binding| binding.register)
        .collect();
    for use_ in &uses {
        for register in &use_.srv {
            if !bound_srv.contains(register) && !extras.srv.contains(register) {
                extras.srv.push(*register);
            }
        }
        for register in &use_.uav {
            if !bound_uav.contains(register) && !extras.uav.contains(register) {
                extras.uav.push(*register);
            }
        }
        for register in &use_.cbv {
            if !bound_cbv.contains(register) && !extras.missing_cbv.contains(register) {
                extras.missing_cbv.push(*register);
            }
        }
        for register in &use_.sampler {
            if !static_sampler.contains(register) && !extras.missing_sampler.contains(register) {
                extras.missing_sampler.push(*register);
            }
        }
    }
    extras
}

#[derive(Default)]
struct StageUse {
    srv: Vec<u32>,
    uav: Vec<u32>,
    cbv: Vec<u32>,
    sampler: Vec<u32>,
}

fn reflect_stage(bytecode: &[u8]) -> Result<StageUse, String> {
    let mut reflection: Option<ID3D11ShaderReflection> = None;
    // SAFETY: `bytecode` is a live DXBC slice; the IID and out pointer are correct for the
    // interface; D3DReflect copies/AddRefs the interface it returns.
    unsafe {
        D3DReflect(
            bytecode.as_ptr().cast(),
            bytecode.len(),
            &ID3D11ShaderReflection::IID,
            (&mut reflection as *mut Option<ID3D11ShaderReflection>).cast(),
        )
    }
    .map_err(|error| format!("D3DReflect hr=0x{:08X}", error.code().0))?;
    let reflection = reflection.ok_or_else(|| "D3DReflect returned no interface".to_owned())?;
    let mut desc = D3D11_SHADER_DESC::default();
    // SAFETY: `desc` is a valid writable out parameter for the live reflection interface.
    unsafe { reflection.GetDesc(&mut desc) }.map_err(|error| {
        format!(
            "ID3D11ShaderReflection::GetDesc hr=0x{:08X}",
            error.code().0
        )
    })?;
    let mut use_ = StageUse::default();
    for index in 0..desc.BoundResources {
        let mut bind = D3D11_SHADER_INPUT_BIND_DESC::default();
        // SAFETY: `bind` is a valid writable out parameter; `index` is below BoundResources.
        unsafe { reflection.GetResourceBindingDesc(index, &mut bind) }.map_err(|error| {
            format!(
                "GetResourceBindingDesc({index}) hr=0x{:08X}",
                error.code().0
            )
        })?;
        let register = bind.BindPoint;
        if bind.Type == D3D_SIT_CBUFFER {
            use_.cbv.push(register);
        } else if bind.Type == D3D_SIT_TEXTURE
            || bind.Type == D3D_SIT_STRUCTURED
            || bind.Type == D3D_SIT_BYTEADDRESS
            || bind.Type == D3D_SIT_TBUFFER
        {
            use_.srv.push(register);
        } else if bind.Type == D3D_SIT_SAMPLER {
            use_.sampler.push(register);
        } else if bind.Type == D3D_SIT_UAV_RWTYPED
            || bind.Type == D3D_SIT_UAV_RWSTRUCTURED
            || bind.Type == D3D_SIT_UAV_RWBYTEADDRESS
            || bind.Type == D3D_SIT_UAV_APPEND_STRUCTURED
            || bind.Type == D3D_SIT_UAV_CONSUME_STRUCTURED
            || bind.Type == D3D_SIT_UAV_RWSTRUCTURED_WITH_COUNTER
        {
            use_.uav.push(register);
        }
    }
    Ok(use_)
}

// ---------------------------------------------------------------------------
// W2 descriptor
// ---------------------------------------------------------------------------

/// Build the W2 `CreateInfo` from the parsed descriptor and the compiled bytecode.
pub(crate) fn graphics_pipeline_desc(
    parsed: &ParsedDesc,
    vs_bytecode: Vec<u8>,
    ps_bytecode: Vec<u8>,
    extras: &ExtraRegisters,
) -> GraphicsPipelineDesc {
    let desc = GraphicsPipelineDesc::new(vs_bytecode, ps_bytecode)
        .with_color_targets(parsed.color_targets.clone())
        .with_topology(parsed.topology)
        .with_rasterizer(rasterizer_state(parsed))
        .with_vertex_elements(parsed.vertex_elements.clone())
        .with_bindings(parsed.bindings.clone())
        .with_extra_registers(extras.srv.clone(), extras.uav.clone());
    let desc = match parsed.depth {
        Some(depth) => desc.with_depth(depth),
        None => desc,
    };
    // The name is diagnostic only (not part of the identity); the digest makes a debug-layer
    // message attributable to one pipeline without a pointer.
    let key = PipelineKey::of(&desc);
    desc.with_name(format!("dx12Graphics key={}", key.hex()))
}

/// The rasterizer state the packed descriptor selects (oracle `dx12_device.cpp:4569-4581`).
///
/// `cullEnabled = false` → `CULL_MODE_NONE`, `true` → `CULL_MODE_BACK`; `polygonMode = 1` →
/// `FILL_MODE_WIREFRAME`, `0` → `FILL_MODE_SOLID`. Front faces are counter-clockwise for every
/// pipeline, which is the oracle's constant (`FrontCounterClockwise = TRUE`, 4572-4573) and the
/// client's Vulkan front-face convention. The parser rejects any other `polygonMode`, so the
/// fallback arm is defensive only.
pub(crate) fn rasterizer_state(parsed: &ParsedDesc) -> RasterizerState {
    RasterizerState {
        fill: FillMode::from_ordinal(parsed.polygon_mode).unwrap_or_default(),
        cull: CullMode::from_enabled(parsed.cull_enabled),
        front_counter_clockwise: true,
    }
}

// ---------------------------------------------------------------------------
// Log helpers
// ---------------------------------------------------------------------------

/// `PrimitiveTopology` label for the evidence line.
pub(crate) fn topology_label(topology: PrimitiveTopology) -> &'static str {
    match topology {
        PrimitiveTopology::Lines => "LINES",
        PrimitiveTopology::DebugLines => "DEBUG_LINES",
        PrimitiveTopology::DebugLineStrip => "DEBUG_LINE_STRIP",
        PrimitiveTopology::Points => "POINTS",
        PrimitiveTopology::Triangles => "TRIANGLES",
        PrimitiveTopology::TriangleStrip => "TRIANGLE_STRIP",
        PrimitiveTopology::TriangleFan => "TRIANGLE_FAN",
        PrimitiveTopology::Quads => "QUADS",
    }
}

/// Compact colour-attachment description for the evidence line.
pub(crate) fn color_target_summary(parsed: &ParsedDesc) -> String {
    let mut out = String::from("[");
    for (index, target) in parsed.color_targets.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        match target.format {
            None => out.push_str("unused"),
            Some(format) => {
                out.push_str(format_label(format.ordinal()));
                out.push_str(&format!("/mask{:X}", target.write_mask));
                if let Some(blend) = target.blend {
                    out.push_str(&format!("/blend{}>{}", blend.src_color, blend.dst_color));
                }
            }
        }
    }
    out.push(']');
    out
}

/// Compact depth-state description for the evidence line.
pub(crate) fn depth_summary(parsed: &ParsedDesc) -> String {
    match parsed.depth {
        None => "none".to_owned(),
        Some(depth) => format!(
            "{}/write={}/cmp{}",
            format_label(depth.format.ordinal()),
            u8::from(depth.write),
            depth.compare
        ),
    }
}

/// Compact rasterizer description for the evidence line (`solid/none/ccw`).
///
/// Logging the **W2 descriptor's** state (not the parsed fields) makes the create line
/// evidence that the bridge applied `cullEnabled`/`polygonMode`, not merely parsed them.
pub(crate) fn rasterizer_summary(rasterizer: RasterizerState) -> String {
    let fill = match rasterizer.fill {
        FillMode::Solid => "solid",
        FillMode::Wireframe => "wireframe",
    };
    let cull = match rasterizer.cull {
        CullMode::None => "none",
        CullMode::Back => "back",
    };
    let winding = if rasterizer.front_counter_clockwise {
        "ccw"
    } else {
        "cw"
    };
    format!("{fill}/{cull}/{winding}")
}

/// Compact binding-table description for the evidence line (`b0,t1,u0`).
pub(crate) fn binding_summary(bindings: &[ShaderBinding]) -> String {
    let mut out = String::from("[");
    for (index, binding) in bindings.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let prefix = if binding.kind.is_constant_buffer() {
            'b'
        } else if binding.kind.is_uav() {
            'u'
        } else {
            't'
        };
        out.push(prefix);
        out.push_str(&binding.register.to_string());
    }
    out.push(']');
    out
}

/// Short `GpuFormat` name for the evidence line; falls back to the ordinal.
pub(crate) fn format_label(ordinal: u32) -> &'static str {
    match ordinal {
        0 => "R8_UNORM",
        1 => "R8_SNORM",
        2 => "RG8_UNORM",
        6 => "RGBA8_UNORM",
        7 => "RGBA8_SNORM",
        11 => "RG16_SNORM",
        14 => "RGBA16_UNORM",
        40 => "R16_FLOAT",
        41 => "RG16_FLOAT",
        45 => "RG32_FLOAT",
        46 => "RGB32_FLOAT",
        47 => "RGBA32_FLOAT",
        51 => "D32_FLOAT",
        52 => "D32_FLOAT_S8",
        53 => "D24_UNORM_S8",
        54 => "D16_UNORM",
        _ => "fmt?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `buildNativeDesc` writer (little-endian, same field order), for tests.
    struct Writer {
        bytes: Vec<u8>,
    }

    impl Writer {
        const fn new() -> Self {
            Self { bytes: Vec::new() }
        }

        fn i32(mut self, value: i32) -> Self {
            self.bytes.extend_from_slice(&value.to_le_bytes());
            self
        }

        fn u8(mut self, value: u8) -> Self {
            self.bytes.push(value);
            self
        }

        fn raw(mut self, value: &[u8]) -> Self {
            self.bytes.extend_from_slice(value);
            self
        }

        fn semantic(mut self, name: &str) -> Self {
            self = self.i32(name.len() as i32);
            self.raw(name.as_bytes())
        }

        fn finish(self) -> Vec<u8> {
            self.bytes
        }
    }

    const VS: &[u8] = b"void main() {}";
    const PS: &[u8] = b"float4 main() : SV_Target { return 0; }";

    /// `writeMask | blendEnabled | srcColor, dstColor, colorOp, srcAlpha, dstAlpha, alphaOp`.
    const TARGET_OPAQUE: [u8; 8] = [0x0F, 0, 0, 0, 0, 0, 0, 0];
    const TARGET_UNUSED: [u8; 8] = [0; 8];
    const TARGET_BLEND_ALPHA: [u8; 8] = [0x0F, 1, 11, 9, 0, 4, 9, 0];

    fn target(format: i32, state: [u8; 8]) -> Vec<u8> {
        let mut bytes = format.to_le_bytes().to_vec();
        bytes.extend_from_slice(&state);
        bytes
    }

    struct Desc {
        color_count: i32,
        color_bytes: Vec<u8>,
        has_depth: bool,
        depth_bytes: Vec<u8>,
        topology: i32,
        cull: u8,
        polygon: i32,
        elements: Vec<[i32; 6]>,
        semantics: Vec<String>,
        entries: Vec<(u8, u8)>,
        tail: Vec<u8>,
    }

    impl Desc {
        fn gui() -> Self {
            Self {
                color_count: 1,
                color_bytes: target(6, TARGET_OPAQUE),
                has_depth: false,
                depth_bytes: Vec::new(),
                topology: 4,
                cull: 0,
                polygon: 0,
                elements: vec![[0, 0, 46, 0, 12, 0], [1, 0, 45, 12, 12, 0]],
                semantics: vec!["POSITION".to_owned(), "TEXCOORD0".to_owned()],
                entries: vec![(0, 0), (1, 1)],
                tail: Vec::new(),
            }
        }

        fn depth() -> Self {
            Self {
                has_depth: true,
                depth_bytes: {
                    let mut bytes = 51i32.to_le_bytes().to_vec();
                    bytes.push(1); // write
                    bytes.push(5); // GREATER_THAN_OR_EQUAL
                    bytes
                },
                cull: 1,
                ..Self::gui()
            }
        }

        fn bare() -> Self {
            Self {
                color_count: 0,
                color_bytes: Vec::new(),
                has_depth: false,
                depth_bytes: Vec::new(),
                topology: 4,
                cull: 0,
                polygon: 0,
                elements: Vec::new(),
                semantics: Vec::new(),
                entries: Vec::new(),
                tail: Vec::new(),
            }
        }

        /// Minecraft 26.4's `RenderPipelines.clouds` (fancy clouds), exactly as the Java packer
        /// writes it:
        ///
        /// * location `pipeline/clouds`, shaders `core/clouds`, `BlendFunction.TRANSLUCENT`,
        ///   `PrimitiveTopology.QUADS`, `DepthStencilState.DEFAULT`,
        ///   `withCull(hasBackFaceCulling=true)` and **no** `withVertexBinding` (the vertex
        ///   shader expands quads from `gl_VertexIndex` and `CloudFaces`);
        /// * bind group layouts PROJECTION + DYNAMIC_TRANSFORMS + FOG + CLOUD_INFO (four CBVs,
        ///   b0..b3) plus `CloudFaces`, an `isamplerBuffer` -> wire binding type 2 (texel SRV, t4).
        ///
        /// `DepthStencilState.DEFAULT` is `(CompareOp.GREATER_THAN_OR_EQUAL, writeDepth = true)`
        /// (javap of the client jar), i.e. D32_FLOAT / write=1 / cmp5 in the native evidence line.
        fn clouds() -> Self {
            Self {
                color_count: 1,
                color_bytes: target(6, TARGET_BLEND_ALPHA),
                has_depth: true,
                depth_bytes: {
                    let mut bytes = 51i32.to_le_bytes().to_vec(); // D32_FLOAT
                    bytes.push(1); // DepthStencilState.DEFAULT.writeDepth
                    bytes.push(5); // CompareOp.GREATER_THAN_OR_EQUAL
                    bytes
                },
                topology: 7, // PrimitiveTopology.QUADS
                cull: 1,     // CloudParameters.hasBackFaceCulling
                polygon: 0,
                elements: Vec::new(),
                semantics: Vec::new(),
                entries: vec![(0, 0), (0, 1), (0, 2), (0, 3), (2, 4)],
                tail: Vec::new(),
            }
        }

        fn build(&self) -> Vec<u8> {
            let mut w = Writer::new()
                .i32(VS.len() as i32)
                .raw(VS)
                .i32(PS.len() as i32)
                .raw(PS)
                .i32(self.color_count)
                .raw(&self.color_bytes)
                .u8(u8::from(self.has_depth))
                .raw(&self.depth_bytes)
                .i32(self.topology)
                .u8(self.cull)
                .i32(self.polygon)
                .i32(self.elements.len() as i32);
            for element in &self.elements {
                for value in element {
                    w = w.i32(*value);
                }
            }
            w = w.i32(self.semantics.len() as i32);
            for semantic in &self.semantics {
                w = w.semantic(semantic);
            }
            w = w.i32(self.entries.len() as i32);
            for (kind, register) in &self.entries {
                w = w.u8(*kind).u8(*register);
            }
            w.raw(&self.tail).finish()
        }
    }

    #[test]
    fn packed_descriptor_round_trips_the_documented_layout() {
        let desc = parse_desc(&Desc::gui().build()).expect("descriptor parses");

        assert_eq!(desc.vs_source, VS);
        assert_eq!(desc.ps_source, PS);
        assert_eq!(desc.color_targets.len(), 1);
        let color = desc.color_targets[0];
        assert_eq!(color.format, Some(GpuFormat::try_new(6).expect("RGBA8")));
        assert_eq!(color.write_mask, 0x0F);
        assert_eq!(color.blend, None);
        assert_eq!(desc.depth, None);
        assert_eq!(desc.topology, PrimitiveTopology::Triangles);
        assert!(!desc.cull_enabled);
        assert_eq!(desc.polygon_mode, 0);
        assert_eq!(desc.vertex_elements.len(), 2);
        assert_eq!(desc.vertex_elements[0].location, 0);
        assert_eq!(desc.vertex_elements[0].binding, 0);
        assert_eq!(
            desc.vertex_elements[0].format,
            GpuFormat::try_new(46).expect("RGB32")
        );
        assert_eq!(desc.vertex_elements[0].offset, 0);
        assert_eq!(desc.vertex_elements[0].step_rate, 0);
        assert_eq!(
            desc.vertex_elements[0].semantic.as_deref(),
            Some("POSITION")
        );
        assert_eq!(desc.vertex_elements[1].offset, 12);
        assert_eq!(
            desc.vertex_elements[1].semantic.as_deref(),
            Some("TEXCOORD0")
        );
        assert_eq!(desc.bindings.len(), 2);
        assert_eq!(desc.bindings[0].kind, BindingKind::ConstantBuffer);
        assert_eq!(desc.bindings[0].register, 0);
        assert_eq!(desc.bindings[1].kind, BindingKind::Texture);
        assert_eq!(desc.bindings[1].register, 1);
        assert_eq!(desc.trailing_bytes, 0);
        // The corrected stride comes from the layout, not from the Java `getVertexSize()` value.
        let strides =
            redstone_gpu::corrected_vertex_strides(&desc.vertex_elements).expect("vertex strides");
        assert_eq!(strides.get(&0), Some(&20));
        // D3D12 wants the numeric semantic suffix in the index field.
        assert_eq!(
            desc.vertex_elements[1].semantic_split(),
            ("TEXCOORD".to_owned(), 0)
        );
    }

    #[test]
    fn the_depth_state_is_decoded_into_the_w2_type() {
        let desc = parse_desc(&Desc::depth().build()).expect("descriptor parses");
        assert_eq!(
            desc.depth,
            Some(DepthState {
                format: GpuFormat::try_new(51).expect("D32"),
                write: true,
                compare: 5,
            })
        );
        assert!(desc.cull_enabled);
    }

    #[test]
    fn unused_color_slots_and_blend_are_preserved() {
        let mut two_slots = Desc::gui();
        two_slots.color_count = 2;
        two_slots.color_bytes = {
            let mut bytes = target(-1, TARGET_UNUSED);
            bytes.extend_from_slice(&target(6, TARGET_BLEND_ALPHA));
            bytes
        };
        let desc = parse_desc(&two_slots.build()).expect("descriptor parses");
        assert_eq!(desc.color_targets[0].format, None);
        assert_eq!(desc.color_targets[0].blend, None);
        assert_eq!(
            desc.color_targets[1].format,
            Some(GpuFormat::try_new(6).expect("RGBA8"))
        );
        assert_eq!(desc.color_targets[1].write_mask, 0x0F);
        assert_eq!(
            desc.color_targets[1].blend,
            Some(BlendState {
                src_color: 11,
                dst_color: 9,
                color_op: 0,
                src_alpha: 4,
                dst_alpha: 9,
                alpha_op: 0,
            })
        );
    }

    /// The vanilla cloud pass is a translucent, depth-writing, QUADS-only draw with an empty
    /// vertex layout. This pins the whole native translation against the 26.4 pipeline
    /// definition (see [`Desc::clouds`]) and against the evidence line the DLL logs:
    ///
    /// ```text
    /// topo=QUADS(7) raster=solid/back/ccw rt=[RGBA8_UNORM/maskF/blend11>9]
    /// depth=D32_FLOAT/write=1/cmp5 inputs=0 bindings=[b0,b1,b2,b3,t4]
    /// ```
    ///
    /// It exists because the dynamic-pose C++/Rust gap was attributed to this pass ("coverage
    /// realised per-pixel instead of blended"). Any future attempt to close that gap by changing
    /// the cloud PSO (alpha-to-coverage, a cutout alpha test, dropped depth writes, a different
    /// blend) has to break this test first.
    #[test]
    fn clouds_pipeline_is_the_264_translucent_quad_pass() {
        let desc = parse_desc(&Desc::clouds().build()).expect("cloud descriptor parses");

        assert_eq!(desc.topology, PrimitiveTopology::Quads);
        assert_eq!(topology_label(desc.topology), "QUADS");
        assert!(desc.cull_enabled, "fancy clouds cull back faces");
        assert_eq!(desc.polygon_mode, 0);
        // No vertex binding at all: the VS expands the quad from the cloud-faces texel buffer.
        assert!(desc.vertex_elements.is_empty());
        assert!(
            redstone_gpu::corrected_vertex_strides(&desc.vertex_elements)
                .expect("empty layout")
                .is_empty()
        );

        // TRANSLUCENT = SRC_ALPHA / INV_SRC_ALPHA for colour, ONE / INV_SRC_ALPHA for alpha.
        assert_eq!(desc.color_targets.len(), 1);
        let target = desc.color_targets[0];
        assert_eq!(
            target.format,
            Some(GpuFormat::try_new(6).expect("RGBA8_UNORM"))
        );
        assert_eq!(target.write_mask, 0x0F);
        assert_eq!(target.blend, Some(BlendState::ALPHA));
        assert_eq!(color_target_summary(&desc), "[RGBA8_UNORM/maskF/blend11>9]");

        // DepthStencilState.DEFAULT = (GREATER_THAN_OR_EQUAL, writeDepth = true).
        assert_eq!(
            desc.depth,
            Some(DepthState {
                format: GpuFormat::try_new(51).expect("D32_FLOAT"),
                write: true,
                compare: 5,
            })
        );
        assert_eq!(depth_summary(&desc), "D32_FLOAT/write=1/cmp5");

        // Four CBVs (Projection, DynamicTransforms, Fog, CloudInfo) then the CloudFaces texel
        // buffer at t4. A sampler binding here would mean the wire type was misread.
        assert_eq!(desc.bindings.len(), 5);
        assert!(
            desc.bindings[..4]
                .iter()
                .all(|binding| binding.kind == BindingKind::ConstantBuffer)
        );
        for (index, binding) in desc.bindings[..4].iter().enumerate() {
            assert_eq!(binding.register, index as u32);
        }
        assert_eq!(desc.bindings[4].kind, BindingKind::TexelBuffer);
        assert_eq!(desc.bindings[4].register, 4);
        assert_eq!(desc.bindings[4].kind.static_sampler(), None);
        assert_eq!(binding_summary(&desc.bindings), "[b0,b1,b2,b3,t4]");

        // The rasterizer the evidence line reports.
        assert_eq!(
            rasterizer_summary(rasterizer_state(&desc)),
            "solid/back/ccw"
        );
    }

    #[test]
    fn trailing_bytes_are_tolerated_like_the_oracle() {
        let mut desc = Desc::bare();
        desc.tail = vec![0xAB, 0xCD];
        let parsed = parse_desc(&desc.build()).expect("forward-compatible tail");
        assert_eq!(parsed.trailing_bytes, 2);
    }

    #[test]
    fn a_truncated_descriptor_names_the_field_and_the_byte() {
        let full = Desc::depth().build();
        // Cut inside the psLen field: the error must name it and point at its offset.
        let cut = 4 + VS.len() + 2;
        let error = parse_desc(&full[..cut]).expect_err("truncated descriptor");
        let message = error.to_string();
        assert!(message.contains("psLen"), "{message}");
        assert!(
            message.contains(&format!("byte {}", 4 + VS.len())),
            "{message}"
        );

        // Cut inside the entry list: the error names the entry field.
        let cut = full.len() - 2;
        let error = parse_desc(&full[..cut]).expect_err("truncated entries");
        assert!(error.to_string().contains("entry[1]"), "{error}");

        // Cut inside a semantic name.
        let with_semantic = Writer::new()
            .i32(1)
            .raw(b"v")
            .i32(1)
            .raw(b"p")
            .i32(0)
            .u8(0)
            .i32(4)
            .u8(0)
            .i32(0)
            .i32(1)
            .i32(0)
            .i32(0)
            .i32(46)
            .i32(0)
            .i32(12)
            .i32(0)
            .i32(1)
            .semantic("POSITION")
            .i32(0)
            .finish();
        let cut = with_semantic.len() - 4 - 2;
        let error = parse_desc(&with_semantic[..cut]).expect_err("truncated semantic name");
        assert!(error.to_string().contains("semantic[0].name"), "{error}");
    }

    #[test]
    fn malformed_lengths_and_counts_are_rejected_with_precise_messages() {
        for (bytes, expected) in [
            (Writer::new().i32(-7).finish(), "vsLen is -7"),
            (Writer::new().i32(0).finish(), "vsLen is 0"),
            (Writer::new().i32(1_000_000).finish(), "vsLen is 1000000"),
        ] {
            let error = parse_desc(&bytes).expect_err("bad vsLen");
            assert!(error.to_string().contains(expected), "{error}");
        }

        let mut too_many = Desc::bare();
        too_many.color_count = 9;
        let error = parse_desc(&too_many.build()).expect_err("too many colour targets");
        assert!(error.to_string().contains("colorCount is 9"), "{error}");

        for value in [99, -1] {
            let mut desc = Desc::bare();
            desc.topology = value;
            let error = parse_desc(&desc.build()).expect_err("bad topology");
            assert!(
                error.to_string().contains(&format!("topology is {value}")),
                "{error}"
            );
        }

        let mut desc = Desc::bare();
        desc.polygon = 2;
        let error = parse_desc(&desc.build()).expect_err("bad polygon mode");
        assert!(error.to_string().contains("polygonMode is 2"), "{error}");

        let mut desc = Desc::gui();
        desc.elements[0][1] = 16; // input slot out of range
        let error = parse_desc(&desc.build()).expect_err("bad input slot");
        assert!(
            error.to_string().contains("inputElement[0].binding is 16"),
            "{error}"
        );

        let mut desc = Desc::gui();
        desc.elements[0][3] = -4; // negative offset
        let error = parse_desc(&desc.build()).expect_err("negative offset");
        assert!(
            error.to_string().contains("inputElement[0].offset is -4"),
            "{error}"
        );

        let mut desc = Desc::gui();
        desc.color_bytes[4] = 0x10; // writeMask above 0xF
        let error = parse_desc(&desc.build()).expect_err("bad write mask");
        assert!(error.to_string().contains("writeMask is 0x10"), "{error}");

        let mut desc = Desc::gui();
        desc.color_bytes[6] = 15; // srcColor ordinal out of range
        let error = parse_desc(&desc.build()).expect_err("bad blend factor");
        assert!(
            error.to_string().contains("colorTarget[0].srcColor is 15"),
            "{error}"
        );

        let mut desc = Desc::depth();
        desc.depth_bytes[5] = 8; // compare ordinal out of range
        let error = parse_desc(&desc.build()).expect_err("bad compare op");
        assert!(error.to_string().contains("depthCompareOp is 8"), "{error}");
    }

    #[test]
    fn unknown_formats_semantics_and_binding_ordinals_are_rejected() {
        let mut desc = Desc::gui();
        desc.color_bytes[0..4].copy_from_slice(&999i32.to_le_bytes());
        let error = parse_desc(&desc.build()).expect_err("bad colour format");
        assert!(
            error
                .to_string()
                .contains("colorTarget[0].format ordinal 999"),
            "{error}"
        );

        let mut desc = Desc::gui();
        desc.elements[0][2] = 999; // vertex format
        let error = parse_desc(&desc.build()).expect_err("bad vertex format");
        assert!(
            error
                .to_string()
                .contains("inputElement[0].format ordinal 999"),
            "{error}"
        );

        // A semantic name is a UTF-8 string; invalid bytes are rejected instead of being handed
        // to D3D12 as a broken `const char*`.
        let raw = Writer::new()
            .i32(1)
            .raw(b"v")
            .i32(1)
            .raw(b"p")
            .i32(0) // colorCount
            .u8(0) // hasDepth
            .i32(4)
            .u8(0)
            .i32(0)
            .i32(1) // one input element
            .i32(0)
            .i32(0)
            .i32(46)
            .i32(0)
            .i32(12)
            .i32(0)
            .i32(1) // one semantic
            .i32(1)
            .raw(&[0xFF])
            .i32(0) // entryCount
            .finish();
        let error = parse_desc(&raw).expect_err("bad semantic bytes");
        assert!(error.to_string().contains("not valid UTF-8"), "{error}");

        let mut desc = Desc::gui();
        desc.entries[0].0 = 9;
        let error = parse_desc(&desc.build()).expect_err("bad binding kind");
        assert!(error.to_string().contains("entry[0].type is 9"), "{error}");
    }

    #[test]
    fn duplicate_and_out_of_range_registers_are_rejected() {
        let mut desc = Desc::gui();
        desc.entries = vec![(0, 0), (0, 0)];
        let error = parse_desc(&desc.build()).expect_err("duplicate CBV");
        assert!(
            error
                .to_string()
                .contains("declares CBV register 0 a second time"),
            "{error}"
        );

        let mut desc = Desc::gui();
        desc.entries = vec![(0, 200)];
        let error = parse_desc(&desc.build()).expect_err("CBV register out of range");
        assert!(error.to_string().contains("register is 200"), "{error}");
    }

    #[test]
    fn a_depth_format_without_a_depth_aspect_is_rejected() {
        let mut desc = Desc::depth();
        desc.depth_bytes[0..4].copy_from_slice(&6i32.to_le_bytes());
        let error = parse_desc(&desc.build()).expect_err("colour depth format");
        assert!(error.to_string().contains("has no depth aspect"), "{error}");
    }

    #[test]
    fn the_w2_descriptor_keeps_the_reflected_extra_registers() {
        let parsed = parse_desc(&Desc::gui().build()).expect("descriptor parses");
        let extras = ExtraRegisters {
            srv: vec![2, 5],
            uav: vec![0],
            ..ExtraRegisters::default()
        };
        let desc = graphics_pipeline_desc(&parsed, vec![0xAA], vec![0xBB], &extras);
        assert_eq!(desc.extra_srv_registers(), &[2, 5]);
        assert_eq!(desc.extra_uav_registers(), &[0]);
        assert_eq!(desc.bindings().len(), 2);
        assert_eq!(desc.render_target_count(), 1);
        assert!(
            desc.name()
                .is_some_and(|name| name.contains("dx12Graphics"))
        );
        // The plan itself must now carry the extra ranges (the 690 pair's first half).
        let plan = desc.root_signature_plan().expect("plan");
        assert_eq!(plan.srv_registers(), &[1, 2, 5]);
        assert_eq!(plan.cbv_registers(), &[0]);
    }

    #[test]
    fn the_w2_descriptor_applies_the_parsed_rasterizer_state() {
        let extras = ExtraRegisters::default();
        // Every flipY GUI pipeline is sent with cullEnabled=false (the P31 rule); it must reach
        // the W2 descriptor as CULL_MODE_NONE instead of being parsed and dropped.
        let gui_parsed = parse_desc(&Desc::gui().build()).expect("descriptor parses");
        let gui = graphics_pipeline_desc(&gui_parsed, vec![0xAA], vec![0xBB], &extras);
        assert_eq!(gui.rasterizer().cull, CullMode::None);
        assert_eq!(gui.rasterizer().fill, FillMode::Solid);
        assert!(gui.rasterizer().front_counter_clockwise);
        assert_eq!(rasterizer_summary(gui.rasterizer()), "solid/none/ccw");

        // cullEnabled=true maps to CULL_MODE_BACK (the oracle's mapping).
        let depth_parsed = parse_desc(&Desc::depth().build()).expect("descriptor parses");
        let depth = graphics_pipeline_desc(&depth_parsed, vec![0xAA], vec![0xBB], &extras);
        assert_eq!(depth.rasterizer().cull, CullMode::Back);
        assert_eq!(rasterizer_summary(depth.rasterizer()), "solid/back/ccw");

        // polygonMode=WIREFRAME is the second half of the same gap.
        let mut wire_desc = Desc::gui();
        wire_desc.cull = 1;
        wire_desc.polygon = 1;
        let wire_parsed = parse_desc(&wire_desc.build()).expect("descriptor parses");
        let wire = graphics_pipeline_desc(&wire_parsed, vec![0xAA], vec![0xBB], &extras);
        assert_eq!(wire.rasterizer().fill, FillMode::Wireframe);
        assert_eq!(wire.rasterizer().cull, CullMode::Back);
        assert_eq!(rasterizer_summary(wire.rasterizer()), "wireframe/back/ccw");

        // The rasterizer is PSO-visible identity: two descriptors that differ only by
        // cullEnabled must not share a cache entry (or the GUI draw stays culled forever).
        let mut cull_desc = Desc::gui();
        cull_desc.cull = 1;
        let cull_parsed = parse_desc(&cull_desc.build()).expect("descriptor parses");
        let cull = graphics_pipeline_desc(&cull_parsed, vec![0xAA], vec![0xBB], &extras);
        assert_ne!(PipelineKey::of(&gui), PipelineKey::of(&cull));
        assert_eq!(gui.rasterizer().fill, cull.rasterizer().fill);
        assert_ne!(gui.rasterizer().cull, cull.rasterizer().cull);
    }

    #[test]
    fn the_evidence_line_summaries_are_compact() {
        let parsed = parse_desc(&Desc::depth().build()).expect("descriptor parses");
        assert_eq!(color_target_summary(&parsed), "[RGBA8_UNORM/maskF]");
        assert_eq!(depth_summary(&parsed), "D32_FLOAT/write=1/cmp5");
        assert_eq!(binding_summary(&parsed.bindings), "[b0,t1]");
        assert_eq!(topology_label(parsed.topology), "TRIANGLES");
        assert_eq!(format_label(45), "RG32_FLOAT");
        assert_eq!(format_label(3), "fmt?");
        assert_eq!(
            rasterizer_summary(RasterizerState::DEFAULT),
            "solid/back/ccw"
        );
    }
}
