//! D3D12 device, direct queue, capability probe and device-lost reporting (W2).
//!
//! This is the Rust form of the frozen oracle's `ensureDevice` / `deviceCapabilities` /
//! `deviceStatusText` slices (`native/src/dx12_device.cpp:629-836, 1122-1513`). The ordering
//! is the one that matters and is preserved:
//!
//! 1. optional debug layer (`ID3D12Debug3`, then GPU validation when requested),
//! 2. optional DRED arming **before** `D3D12CreateDevice` (the runtime consumes the settings
//!    at device creation),
//! 3. `D3D12CreateDevice` at FL 12_2 then 12_1,
//! 4. `ID3D12InfoQueue` + `ID3D12InfoQueue1` registration and one creation-time drain,
//! 5. direct queue and queue fence,
//! 6. capability query and the oracle's `device: FL …` line.
//!
//! The foundation deliberately does **not** submit GPU work. `device_smoke_test` creates the
//! device/queue/fence, checks them and returns; W2 command/resource/swapchain modules own
//! the first `ExecuteCommandLists`.
//!
//! # Ownership
//!
//! [`Device`] owns the `ID3D12Device` (and optional `ID3D12Device5`), the bound
//! `IDXGIAdapter1`, the direct [`Queue`], the queue [`Fence`] and the optional InfoQueue.
//! COM refcounts keep the adapter and factory independent; the queue/fence stay alive as long
//! as W2 holds them. `Drop` unregisters the InfoQueue callback and ends the validation sink
//! session; it never waits on the GPU (there is nothing submitted in this layer).

#![allow(unsafe_code)] // D3D12/DRED/InfoQueue calls; every unsafe block has a safety comment.

use std::ffi::c_void;
use std::fmt;
use std::mem::size_of;
use std::time::Duration;

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::{
    D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_12_1, D3D_FEATURE_LEVEL_12_2,
};
use windows::Win32::Graphics::Direct3D12::{
    CLSID_D3D12Debug, CLSID_D3D12DeviceRemovedExtendedData, D3D12_AUTO_BREADCRUMB_NODE,
    D3D12_AUTO_BREADCRUMB_OP, D3D12_AUTO_BREADCRUMB_OP_BEGINEVENT,
    D3D12_AUTO_BREADCRUMB_OP_BEGINSUBMISSION,
    D3D12_AUTO_BREADCRUMB_OP_BUILDRAYTRACINGACCELERATIONSTRUCTURE,
    D3D12_AUTO_BREADCRUMB_OP_CLEARDEPTHSTENCILVIEW, D3D12_AUTO_BREADCRUMB_OP_CLEARRENDERTARGETVIEW,
    D3D12_AUTO_BREADCRUMB_OP_CLEARUNORDEREDACCESSVIEW, D3D12_AUTO_BREADCRUMB_OP_COPYBUFFERREGION,
    D3D12_AUTO_BREADCRUMB_OP_COPYRAYTRACINGACCELERATIONSTRUCTURE,
    D3D12_AUTO_BREADCRUMB_OP_COPYRESOURCE, D3D12_AUTO_BREADCRUMB_OP_COPYTEXTUREREGION,
    D3D12_AUTO_BREADCRUMB_OP_COPYTILES, D3D12_AUTO_BREADCRUMB_OP_DISPATCH,
    D3D12_AUTO_BREADCRUMB_OP_DISPATCHRAYS, D3D12_AUTO_BREADCRUMB_OP_DRAWINDEXEDINSTANCED,
    D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED, D3D12_AUTO_BREADCRUMB_OP_ENDEVENT,
    D3D12_AUTO_BREADCRUMB_OP_ENDSUBMISSION, D3D12_AUTO_BREADCRUMB_OP_EXECUTEBUNDLE,
    D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT, D3D12_AUTO_BREADCRUMB_OP_PRESENT,
    D3D12_AUTO_BREADCRUMB_OP_RESOLVEQUERYDATA, D3D12_AUTO_BREADCRUMB_OP_RESOLVESUBRESOURCE,
    D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER, D3D12_AUTO_BREADCRUMB_OP_SETMARKER,
    D3D12_AUTO_BREADCRUMB_OP_SETPIPELINESTATE1, D3D12_AUTO_BREADCRUMB_OP_WRITEBUFFERIMMEDIATE,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_FLAG_NONE,
    D3D12_COMMAND_SIGNATURE_DESC, D3D12_DRED_ALLOCATION_NODE, D3D12_DRED_ENABLEMENT_FORCED_ON,
    D3D12_FEATURE_DATA_FORMAT_SUPPORT, D3D12_FEATURE_FORMAT_SUPPORT, D3D12_FENCE_FLAG_NONE,
    D3D12_FORMAT_SUPPORT1, D3D12_FORMAT_SUPPORT1_DEPTH_STENCIL,
    D3D12_FORMAT_SUPPORT1_RENDER_TARGET, D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE,
    D3D12_FORMAT_SUPPORT1_TEXTURE2D, D3D12_FORMAT_SUPPORT2, D3D12_INDIRECT_ARGUMENT_DESC,
    D3D12_INDIRECT_ARGUMENT_TYPE, D3D12_INDIRECT_ARGUMENT_TYPE_DRAW,
    D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, D3D12_MESSAGE, D3D12_MESSAGE_CALLBACK_FLAG_NONE,
    D3D12_MESSAGE_CATEGORY, D3D12_MESSAGE_ID, D3D12_MESSAGE_SEVERITY, D3D12CreateDevice,
    D3D12GetDebugInterface, ID3D12CommandQueue, ID3D12CommandSignature, ID3D12Debug, ID3D12Debug1,
    ID3D12Debug3, ID3D12Device, ID3D12Device1, ID3D12Device5, ID3D12DeviceFactory,
    ID3D12DeviceRemovedExtendedData, ID3D12DeviceRemovedExtendedDataSettings, ID3D12Fence,
    ID3D12InfoQueue, ID3D12InfoQueue1, ID3D12RootSignature,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::core::{IUnknown, Interface, PCSTR, PCWSTR};

use redstone_diag::{Level, counter, diag, dred, evidence, validation};

use crate::adapter::{
    ALLOW_UNSUPPORTED_ENV, AdapterEntry, AdapterInfo, AdapterList, AdapterSelection, product_gate,
};
pub use crate::caps::{DeviceCaps, feature_level_text};
use crate::caps::{GraphicsGate, PRODUCT_GRAPHICS_REQUIREMENT, assess_graphics};
use crate::error::{GpuError, Hr, hr_code};
use crate::fence::Fence;

/// `DX12_DRED=1` arms device-removed extended data without enabling the debug layer.
pub const DRED_ENV: &str = "DX12_DRED";

/// Feature levels this product layer requests, in order. The oracle also fell back to 12_0 /
/// 11_1 / 11_0; RDNA4 is the only target and W2 must not silently accept a lower device.
pub const FEATURE_LEVELS: [D3D_FEATURE_LEVEL; 2] = [D3D_FEATURE_LEVEL_12_2, D3D_FEATURE_LEVEL_12_1];

/// Human-readable form of [`FEATURE_LEVELS`] for errors and logs.
pub const FEATURE_LEVELS_TEXT: &str = "12_2, 12_1";

/// Byte stride of one `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED` record.
///
/// The record is `D3D12_DRAW_INDEXED_ARGUMENTS`: indexCount, instanceCount,
/// startIndexLocation, baseVertexLocation, startInstanceLocation (five 4-byte fields).
pub const DRAW_INDEXED_ARGUMENT_STRIDE: u32 = 20;

/// Byte stride of one `D3D12_INDIRECT_ARGUMENT_TYPE_DRAW` record.
///
/// The record is `D3D12_DRAW_ARGUMENTS`: vertexCount, instanceCount, startVertexLocation,
/// startInstanceLocation (four 4-byte fields).
pub const DRAW_ARGUMENT_STRIDE: u32 = 16;

/// The two `ExecuteIndirect` command signatures, created once with the device.
///
/// The frozen oracle creates both in `createDevice` and keeps them in `gCtx`
/// (`dx12_device.cpp:1378-1405`). Each is a single-argument signature with no root signature:
/// the argument layout is fixed by the D3D12 record structs, so the only thing the signature
/// decides is the type and the byte stride. Keeping them on the device makes the
/// "no signature" branch of the oracle's indirect-draw functions structurally impossible while
/// preserving the exact `ByteStride` values the C++ used.
#[derive(Debug)]
pub struct CommandSignatures {
    indexed: ID3D12CommandSignature,
    non_indexed: ID3D12CommandSignature,
}

impl CommandSignatures {
    /// Create both signatures on `device`.
    fn create(device: &ID3D12Device) -> Result<Self, GpuError> {
        let indexed = create_command_signature(
            device,
            D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED,
            DRAW_INDEXED_ARGUMENT_STRIDE,
            "CreateCommandSignature(indexed)",
        )?;
        let non_indexed = create_command_signature(
            device,
            D3D12_INDIRECT_ARGUMENT_TYPE_DRAW,
            DRAW_ARGUMENT_STRIDE,
            "CreateCommandSignature(non-indexed)",
        )?;
        counter!("gpu.device.command_signature.ok").inc();
        Ok(Self {
            indexed,
            non_indexed,
        })
    }

    /// The `DRAW_INDEXED` signature (`ExecuteIndirect` for `DrawIndexedInstanced` arguments).
    pub fn indexed(&self) -> &ID3D12CommandSignature {
        &self.indexed
    }

    /// The `DRAW` signature (`ExecuteIndirect` for `DrawInstanced` arguments).
    pub fn non_indexed(&self) -> &ID3D12CommandSignature {
        &self.non_indexed
    }
}

fn create_command_signature(
    device: &ID3D12Device,
    argument_type: D3D12_INDIRECT_ARGUMENT_TYPE,
    byte_stride: u32,
    context: &'static str,
) -> Result<ID3D12CommandSignature, GpuError> {
    let argument = D3D12_INDIRECT_ARGUMENT_DESC {
        Type: argument_type,
        ..Default::default()
    };
    let description = D3D12_COMMAND_SIGNATURE_DESC {
        ByteStride: byte_stride,
        NumArgumentDescs: 1,
        pArgumentDescs: &argument,
        NodeMask: 0,
    };
    let mut signature: Option<ID3D12CommandSignature> = None;
    // SAFETY: `description` points at `argument`, which is alive for the whole call, and the
    // out parameter is a valid writable slot. A null root signature is what the oracle passes
    // for a signature with no root parameters.
    unsafe {
        device.CreateCommandSignature(&description, None::<&ID3D12RootSignature>, &mut signature)
    }
    .map_err(|error| GpuError::hresult(context, &error))?;
    signature.ok_or(GpuError::CommandSignatureMissing)
}

/// The CPU-visible part of the adapter/device decision; [`DeviceConfig::from_env`] is the only
/// constructor used by the host, the explicit constructors exist for tests and later W2 code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceConfig {
    /// Which DXGI adapter to create the device on.
    pub adapter: AdapterSelection,
    /// Enable the D3D12 debug layer (`DX12_DEBUG_LAYER=1`).
    pub debug_layer: bool,
    /// Stack GPU-based validation on the debug layer (`DX12_DEBUG_GPU_VALIDATION=1`).
    pub gpu_validation: bool,
    /// Arm DRED without the debug layer (`DX12_DRED=1`).
    pub dred: bool,
    /// Allow device creation on a non-RDNA4 adapter (`DX12_ALLOW_UNSUPPORTED_ADAPTER=1`).
    ///
    /// This is the documented oracle/parity/offscreen-probe override, **not** a supported
    /// product configuration: the shipped product refuses anything that is not AMD RDNA4
    /// (PRODUCT §0.3, porting-manifest tier R0). With this set, the refusal is replaced by an
    /// `[dx12-gate] OVERRIDE` evidence line and the `gpu.adapter.override` counter.
    pub allow_unsupported_adapter: bool,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self::from_flags(false, false, false)
    }
}

impl DeviceConfig {
    /// Build a config from explicit flags (pure; used by tests).
    pub fn from_flags(debug_layer: bool, gpu_validation: bool, dred: bool) -> Self {
        Self {
            adapter: AdapterSelection::Auto,
            debug_layer,
            gpu_validation,
            dred,
            allow_unsupported_adapter: false,
        }
    }

    /// Read the oracle's environment switches.
    pub fn from_env() -> Self {
        let mut config = Self::from_flags(
            validation::debug_layer_requested(),
            validation::gpu_validation_requested(),
            env_flag(DRED_ENV),
        );
        config.allow_unsupported_adapter = env_flag(ALLOW_UNSUPPORTED_ENV);
        config
    }
}

/// The effective validation plan after the oracle's "GPU validation requires the layer" rule
/// (`dx12_device.cpp:1141-1149`) and DRED's "any validation run arms it for free" rule
/// (`:663-665`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ValidationPlan {
    /// The debug layer should be enabled.
    pub debug_layer: bool,
    /// GPU-based validation should be enabled (only with `debug_layer`).
    pub gpu_validation: bool,
    /// DRED settings should be armed before `D3D12CreateDevice`.
    pub dred: bool,
    /// `gpu_validation` was requested without `debug_layer` and was ignored.
    pub gpu_validation_ignored: bool,
}

/// Resolve the environment request into the effective plan. Pure CPU.
pub fn resolve_validation_plan(
    debug_layer: bool,
    gpu_validation: bool,
    dred: bool,
) -> ValidationPlan {
    ValidationPlan {
        debug_layer,
        gpu_validation: gpu_validation && debug_layer,
        dred: dred || debug_layer,
        gpu_validation_ignored: gpu_validation && !debug_layer,
    }
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| value.starts_with('1'))
}

/// Raw format-support flags from `ID3D12Device::CheckFeatureSupport(FORMAT_SUPPORT)`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FormatSupport {
    /// `D3D12_FORMAT_SUPPORT1` bits.
    pub support1: u32,
    /// `D3D12_FORMAT_SUPPORT2` bits.
    pub support2: u32,
}

impl FormatSupport {
    /// Whether the format can be used as a render target.
    pub fn render_target(&self) -> bool {
        self.support1 & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 as u32 != 0
    }

    /// Whether the format can be used as a depth/stencil attachment.
    pub fn depth_stencil(&self) -> bool {
        self.support1 & D3D12_FORMAT_SUPPORT1_DEPTH_STENCIL.0 as u32 != 0
    }

    /// Whether a 2D texture of this format can be created.
    pub fn texture2d(&self) -> bool {
        self.support1 & D3D12_FORMAT_SUPPORT1_TEXTURE2D.0 as u32 != 0
    }

    /// Whether the format can be sampled in a shader.
    pub fn shader_sample(&self) -> bool {
        self.support1 & D3D12_FORMAT_SUPPORT1_SHADER_SAMPLE.0 as u32 != 0
    }
}

/// The oracle's GpuFormat ordinal → DXGI format maps (`dx12_device.cpp:1514-1590`).
///
/// D3D12 has no RGB/RGB16/RGB32 three-channel texture formats; the oracle approximated those
/// ordinals with the same-bit-width RGBA format. RGB32 float/uint/sint are different: they are
/// legal *vertex input* formats with an exact 12-byte width, so [`vertex_dxgi_format`] keeps
/// the three-component format while [`dxgi_format`] widens to RGBA for texture creation.
pub mod formats {
    use windows::Win32::Graphics::Dxgi::Common::*;

    /// Highest ordinal in the Java `GpuFormat` enum (inclusive).
    pub const LAST_ORDINAL: u32 = 55;

    /// Map a GpuFormat ordinal to the texture/view DXGI format.
    pub fn dxgi_format(gpu_format: u32) -> Option<DXGI_FORMAT> {
        let format = match gpu_format {
            0 => DXGI_FORMAT_R8_UNORM,
            1 => DXGI_FORMAT_R8_SNORM,
            2 => DXGI_FORMAT_R8G8_UNORM,
            3 => DXGI_FORMAT_R8G8_SNORM,
            4 => DXGI_FORMAT_R8G8B8A8_UNORM, // RGB8_UNORM (approximated)
            5 => DXGI_FORMAT_R8G8B8A8_SNORM, // RGB8_SNORM (approximated)
            6 => DXGI_FORMAT_R8G8B8A8_UNORM,
            7 => DXGI_FORMAT_R8G8B8A8_SNORM,
            8 => DXGI_FORMAT_R16_UNORM,
            9 => DXGI_FORMAT_R16_SNORM,
            10 => DXGI_FORMAT_R16G16_UNORM,
            11 => DXGI_FORMAT_R16G16_SNORM,
            12 => DXGI_FORMAT_R16G16B16A16_UNORM, // RGB16_UNORM (approximated)
            13 => DXGI_FORMAT_R16G16B16A16_SNORM, // RGB16_SNORM (approximated)
            14 => DXGI_FORMAT_R16G16B16A16_UNORM,
            15 => DXGI_FORMAT_R16G16B16A16_SNORM,
            16 => DXGI_FORMAT_R8_UINT,
            17 => DXGI_FORMAT_R8_SINT,
            18 => DXGI_FORMAT_R8G8_UINT,
            19 => DXGI_FORMAT_R8G8_SINT,
            20 => DXGI_FORMAT_R8G8B8A8_UINT, // RGB8_UINT (approximated)
            21 => DXGI_FORMAT_R8G8B8A8_SINT, // RGB8_SINT (approximated)
            22 => DXGI_FORMAT_R8G8B8A8_UINT,
            23 => DXGI_FORMAT_R8G8B8A8_SINT,
            24 => DXGI_FORMAT_R16_UINT,
            25 => DXGI_FORMAT_R16_SINT,
            26 => DXGI_FORMAT_R16G16_UINT,
            27 => DXGI_FORMAT_R16G16_SINT,
            28 => DXGI_FORMAT_R16G16B16A16_UINT, // RGB16_UINT (approximated)
            29 => DXGI_FORMAT_R16G16B16A16_SINT, // RGB16_SINT (approximated)
            30 => DXGI_FORMAT_R16G16B16A16_UINT,
            31 => DXGI_FORMAT_R16G16B16A16_SINT,
            32 => DXGI_FORMAT_R32_UINT,
            33 => DXGI_FORMAT_R32_SINT,
            34 => DXGI_FORMAT_R32G32_UINT,
            35 => DXGI_FORMAT_R32G32_SINT,
            36 => DXGI_FORMAT_R32G32B32A32_UINT, // RGB32_UINT (approximated)
            37 => DXGI_FORMAT_R32G32B32A32_SINT, // RGB32_SINT (approximated)
            38 => DXGI_FORMAT_R32G32B32A32_UINT,
            39 => DXGI_FORMAT_R32G32B32A32_SINT,
            40 => DXGI_FORMAT_R16_FLOAT,
            41 => DXGI_FORMAT_R16G16_FLOAT,
            42 => DXGI_FORMAT_R16G16B16A16_FLOAT, // RGB16_FLOAT (approximated)
            43 => DXGI_FORMAT_R16G16B16A16_FLOAT,
            44 => DXGI_FORMAT_R32_FLOAT,
            45 => DXGI_FORMAT_R32G32_FLOAT,
            46 => DXGI_FORMAT_R32G32B32_FLOAT, // RGB32_FLOAT (12 bytes)
            47 => DXGI_FORMAT_R32G32B32A32_FLOAT,
            48 => DXGI_FORMAT_R10G10B10A2_UNORM,
            49 => DXGI_FORMAT_R10G10B10A2_UINT,
            50 => DXGI_FORMAT_R11G11B10_FLOAT,
            51 => DXGI_FORMAT_D32_FLOAT,
            52 => DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
            53 => DXGI_FORMAT_D24_UNORM_S8_UINT,
            54 => DXGI_FORMAT_D16_UNORM,
            55 => return None, // S8_UINT has no standalone DXGI format
            _ => return None,
        };
        Some(format)
    }

    /// Map a GpuFormat ordinal to a *vertex input* DXGI format.
    ///
    /// P25 fix carried over: RGB32_* must stay a three-component format. Widening it to RGBA
    /// made POSITION consume 16 bytes and overlap TEXCOORD at offset 12, producing NaNs and
    /// dropping every triangle.
    pub fn vertex_dxgi_format(gpu_format: u32) -> Option<DXGI_FORMAT> {
        let format = match gpu_format {
            36 => DXGI_FORMAT_R32G32B32_UINT,
            37 => DXGI_FORMAT_R32G32B32_SINT,
            46 => DXGI_FORMAT_R32G32B32_FLOAT,
            _ => return dxgi_format(gpu_format),
        };
        Some(format)
    }

    /// Whether the ordinal has a depth aspect (`hasDepthAspect`, `dx12_device.cpp:1595`).
    pub fn has_depth_aspect(gpu_format: u32) -> bool {
        matches!(gpu_format, 51..=54)
    }
}

/// A direct command queue plus its timestamp frequency.
#[derive(Debug)]
pub struct Queue {
    raw: ID3D12CommandQueue,
    timestamp_frequency: u64,
}

impl Queue {
    /// Create another direct queue on `device`.
    pub fn create(device: &Device) -> Result<Self, GpuError> {
        let raw = device.create_direct_queue_raw()?;
        let timestamp_frequency = query_timestamp_frequency(&raw);
        Ok(Self::from_raw(raw, timestamp_frequency))
    }

    pub(crate) fn from_raw(raw: ID3D12CommandQueue, timestamp_frequency: u64) -> Self {
        Self {
            raw,
            timestamp_frequency,
        }
    }

    /// The raw queue, for W2 command submission.
    pub fn raw(&self) -> &ID3D12CommandQueue {
        &self.raw
    }

    /// `ID3D12CommandQueue::GetTimestampFrequency` result, or 0 when unavailable.
    pub fn timestamp_frequency(&self) -> u64 {
        self.timestamp_frequency
    }

    /// Signal `fence` with `value` after previously submitted work.
    pub fn signal(&self, fence: &Fence, value: u64) -> Result<(), GpuError> {
        // SAFETY: both COM interfaces are owned and live; Signal only enqueues the operation.
        unsafe { self.raw.Signal(fence.raw(), value) }
            .map_err(|error| GpuError::hresult("ID3D12CommandQueue::Signal", &error))
    }
}

fn query_timestamp_frequency(queue: &ID3D12CommandQueue) -> u64 {
    // SAFETY: the queue is live; GetTimestampFrequency takes no pointer arguments.
    match unsafe { queue.GetTimestampFrequency() } {
        Ok(frequency) => frequency,
        Err(error) => {
            diag!(
                Level::Warn,
                "[dx12-device] GetTimestampFrequency failed: HRESULT 0x{:08X}; keeping 0",
                hr_code(&error)
            );
            counter!("gpu.timestamp.frequency.fail").inc();
            0
        }
    }
}

/// The side-by-side Agility runtime selected for one [`Device::create`] call through the D3D12
/// Independent Devices API. Only constructed when `DX12_AGILITY_SDK=1`; dropped after device
/// creation (the independent device keeps its `D3D12Core.dll` loaded).
struct AgilityRuntime {
    factory: ID3D12DeviceFactory,
    config: crate::agility::AgilityProbeConfig,
}

/// The process's D3D12 device plus its direct queue, fence and diagnostics state.
///
/// W2 currently owns exactly one of these per process; `redstone-native` will hold it in the
/// manifest's `OnceCell<Device>` and every partial-init path returns `Err` before a Device
/// exists.
pub struct Device {
    device: ID3D12Device,
    device5: Option<ID3D12Device5>,
    adapter: IDXGIAdapter1,
    adapter_info: AdapterInfo,
    caps: DeviceCaps,
    graphics_gate: GraphicsGate,
    queue: Queue,
    fence: Fence,
    /// `ExecuteIndirect` signatures created with the device (`dx12_device.cpp:1378-1405`).
    command_signatures: CommandSignatures,
    info_queue: Option<ID3D12InfoQueue>,
    info_queue1: Option<ID3D12InfoQueue1>,
    info_callback_cookie: Option<u32>,
    debug_layer: bool,
    gpu_validation: bool,
    dred_armed: bool,
    config: DeviceConfig,
}

impl Device {
    /// Create the D3D12 device, direct queue, queue fence and diagnostics state.
    ///
    /// Creates a device but submits **no** GPU work.
    ///
    /// The RDNA4 product gate runs first: a non-RDNA4 adapter is refused with the typed
    /// [`GpuError::UnsupportedAdapter`] (PRODUCT §0.3, porting-manifest tier R0 "refuse, do not
    /// degrade"), before the debug layer, DRED or `D3D12CreateDevice` touch the adapter. The
    /// documented [`ALLOW_UNSUPPORTED_ENV`] override replaces the refusal with an evidence line
    /// for the frozen-oracle/parity lane.
    ///
    /// After the device exists, the capability probe runs and logs one `[dx12-caps]` line;
    /// [`crate::caps::assess_graphics`] then enforces only the product's hard graphics
    /// requirements (FL 12_1, DXR 1.0, shader model 6.5) and reports every optional/
    /// Agility-only/preview capability as a note. A graphics refusal is the typed
    /// [`GpuError::UnsupportedGraphicsCaps`]; the same [`ALLOW_UNSUPPORTED_ENV`] override
    /// replaces it with `[dx12-caps] OVERRIDE …`.
    pub fn create(config: DeviceConfig) -> Result<Self, GpuError> {
        let adapters = AdapterList::enumerate().map_err(creation_failure)?;
        let entry = adapters.select(config.adapter).map_err(creation_failure)?;
        let selected = entry.info().clone();

        evidence(format!(
            "[dx12-device] adapter selected: {}",
            selected.summary()
        ));
        enforce_product_gate(&selected, config.allow_unsupported_adapter)?;

        let plan = resolve_validation_plan(config.debug_layer, config.gpu_validation, config.dred);
        if plan.gpu_validation_ignored {
            evidence(
                "[dx12-val] DX12_DEBUG_GPU_VALIDATION=1 ignored: it requires \
                 DX12_DEBUG_LAYER=1 (GPU validation is a debug-layer feature)",
            );
        }

        // Optional side-by-side Agility runtime via the D3D12 Independent Devices API.
        // Default OFF (`DX12_AGILITY_SDK` unset/0). Every failure below falls back to the OS
        // runtime and keeps the historical D3D12CreateDevice path.
        let mut agility_runtime: Option<AgilityRuntime> = None;
        if crate::agility::requested_from_env() {
            match crate::agility::AgilityProbeConfig::from_env().and_then(|config| {
                crate::agility::create_device_factory(&config)
                    .map(|factory| AgilityRuntime { factory, config })
            }) {
                Ok(runtime) => {
                    evidence(format!(
                        "[dx12-device] Agility SDK runtime requested: version={} path={:?} \
                         (ID3D12DeviceFactory ready)",
                        runtime.config.sdk_version, runtime.config.sdk_path
                    ));
                    counter!("gpu.agility.factory.ok").inc();
                    agility_runtime = Some(runtime);
                }
                Err(error) => {
                    evidence(format!(
                        "[dx12-device] Agility SDK requested via DX12_AGILITY_SDK=1 but \
                         unavailable ({error}); falling back to the OS inbox runtime"
                    ));
                    counter!("gpu.agility.factory.fail").inc();
                }
            }
        }
        let mut using_agility = agility_runtime.is_some();
        let creation_label = |agility: bool| {
            if agility {
                "ID3D12DeviceFactory::CreateDevice"
            } else {
                "D3D12CreateDevice"
            }
        };

        let (mut layer_enabled, mut gpu_validation_enabled) = if plan.debug_layer {
            match agility_runtime.as_ref() {
                Some(runtime) => {
                    enable_debug_layer_with_factory(&runtime.factory, plan.gpu_validation)
                }
                None => enable_debug_layer(plan.gpu_validation),
            }
        } else {
            (false, false)
        };
        let mut dred_armed = if plan.dred {
            match agility_runtime.as_ref() {
                Some(runtime) => arm_dred_with_factory(&runtime.factory),
                None => arm_dred(),
            }
        } else {
            false
        };

        let active_factory = agility_runtime.as_ref().map(|runtime| &runtime.factory);
        let (mut created, mut created_level, mut last_hr) =
            create_device(active_factory, entry.adapter(), &FEATURE_LEVELS);
        if created.is_none() && layer_enabled {
            evidence(format!(
                "[dx12-val] {} failed with debug layer ({}); retrying WITHOUT \
                 the layer (validation disabled for this session)",
                creation_label(using_agility),
                dred::hr_text(last_hr)
            ));
            (created, created_level, last_hr) =
                create_device(active_factory, entry.adapter(), &FEATURE_LEVELS);
            layer_enabled = false;
            gpu_validation_enabled = false;
        }
        if created.is_none() && using_agility {
            evidence(format!(
                "[dx12-device] Agility runtime device creation failed (last HRESULT \
                 0x{last_hr:08X}); falling back to the OS inbox runtime"
            ));
            counter!("gpu.agility.device.fail").inc();
            using_agility = false;
            agility_runtime = None;
            // The previous debug-layer/DRED settings were scoped to the Agility factory;
            // configure the OS runtime's global state instead before the legacy retry.
            (layer_enabled, gpu_validation_enabled) = if plan.debug_layer {
                enable_debug_layer(plan.gpu_validation)
            } else {
                (false, false)
            };
            dred_armed = if plan.dred { arm_dred() } else { false };
            (created, created_level, last_hr) =
                create_device(None, entry.adapter(), &FEATURE_LEVELS);
            if created.is_none() && layer_enabled {
                evidence(format!(
                    "[dx12-val] D3D12CreateDevice failed with debug layer ({}); retrying WITHOUT \
                     the layer (validation disabled for this session)",
                    dred::hr_text(last_hr)
                ));
                (created, created_level, last_hr) =
                    create_device(None, entry.adapter(), &FEATURE_LEVELS);
                layer_enabled = false;
                gpu_validation_enabled = false;
            }
        }
        let Some(device) = created.take() else {
            evidence(format!(
                "[dx12-device] ERROR device creation failed at feature levels {} \
                 (last HRESULT 0x{last_hr:08X}, runtime={})",
                FEATURE_LEVELS_TEXT,
                if using_agility { "agility" } else { "os" }
            ));
            return Err(creation_failure(GpuError::DeviceCreation {
                levels: FEATURE_LEVELS_TEXT,
                last_hr,
            }));
        };
        let Some(feature_level) = created_level.take() else {
            return Err(creation_failure(GpuError::DeviceMissing));
        };
        if using_agility {
            if let Some(runtime) = agility_runtime.as_ref() {
                evidence(format!(
                    "[dx12-device] Agility SDK runtime active: version={} path={:?} \
                     (side-by-side D3D12Core via ID3D12DeviceFactory::CreateDevice)",
                    runtime.config.sdk_version, runtime.config.sdk_path
                ));
                counter!("gpu.agility.device.ok").inc();
            }
            evidence(format!(
                "[dx12-device] ID3D12DeviceFactory::CreateDevice ok FL={}",
                feature_level_text(feature_level)
            ));
        } else {
            evidence(format!(
                "[dx12-device] D3D12CreateDevice ok FL={}",
                feature_level_text(feature_level)
            ));
        }

        // SAFETY: the device is live; GetAdapterLuid writes a POD LUID and takes no pointers.
        let luid = unsafe { device.GetAdapterLuid() };
        let (adapter, adapter_info) = resolve_bound_adapter(&adapters, luid, entry);
        let mut caps = DeviceCaps::query(&device, feature_level);
        if using_agility {
            caps.agility_runtime = agility_runtime
                .as_ref()
                .map(|runtime| runtime.config.sdk_version);
        }
        let device5 = if caps.device5 {
            device.cast::<ID3D12Device5>().ok()
        } else {
            None
        };
        evidence(format!("[dx12-device] {}", caps.summary()));
        evidence(format!(
            "[dx12-device] capabilities: {}",
            caps.capabilities()
        ));
        // The executable capability statement: one line with every probed block, the gate
        // verdict and the advisory notes. The gate is computed before the line is written so
        // the line and the refusal can never disagree.
        let graphics_gate = assess_graphics(&caps);
        evidence(caps.caps_line(&adapter_info));
        if graphics_gate.accepted {
            counter!("gpu.caps.gate.ok").inc();
        } else if config.allow_unsupported_adapter {
            evidence(format!(
                "[dx12-caps] OVERRIDE {ALLOW_UNSUPPORTED_ENV}=1: {}",
                graphics_gate.failures_text()
            ));
            counter!("gpu.caps.gate.override").inc();
        } else {
            evidence(format!(
                "[dx12-caps] REFUSED {} ({PRODUCT_GRAPHICS_REQUIREMENT})",
                graphics_gate.failures_text()
            ));
            counter!("gpu.caps.gate.refused").inc();
            return Err(creation_failure(GpuError::UnsupportedGraphicsCaps {
                failures: graphics_gate.failures_text(),
                requirement: PRODUCT_GRAPHICS_REQUIREMENT,
            }));
        }
        if caps.shader_cache.is_some_and(|cache| cache.library()) {
            counter!("gpu.caps.shader_cache.library").inc();
        }
        if caps
            .options12
            .is_none_or(|options| !options.enhanced_barriers)
        {
            counter!("gpu.caps.enhanced_barriers.absent").inc();
        }
        counter!("gpu.caps.probe.ok").inc();

        let (info_queue, info_queue1, info_callback_cookie) = if layer_enabled {
            setup_info_queue(&device)
        } else {
            (None, None, None)
        };

        if layer_enabled {
            if validation::begin(gpu_validation_enabled) {
                evidence(format!(
                    "[dx12-val] session begin: adapter={} FL={} gpu_validation={} sink={}",
                    adapter_info.name,
                    feature_level_text(feature_level),
                    if gpu_validation_enabled { 1 } else { 0 },
                    validation_log_path_text()
                ));
            } else {
                evidence(format!(
                    "[dx12-val] validation sink open FAILED ({}); layer stays on but validation \
                     messages will NOT be recorded",
                    validation_log_path_text()
                ));
            }
        }

        // Creation-time messages were produced before the callback existed; record them once
        // (forceRecord in the oracle), then clear the queue.
        if let Some(queue) = &info_queue {
            let messages = collect_info_queue_messages(queue, 256, true, true);
            if !messages.is_empty() {
                counter!("gpu.info_queue.messages").add(messages.len() as u64);
                diag!(
                    Level::Info,
                    "[dx12-val] creation-time InfoQueue drain: {} message(s)",
                    messages.len()
                );
            }
        }

        let queue_raw = create_direct_queue(&device, info_queue.as_ref()).map_err(|error| {
            drain_info_queue_on_failure(info_queue.as_ref());
            abort_validation();
            creation_failure(error)
        })?;
        let timestamp_frequency = query_timestamp_frequency(&queue_raw);
        evidence(format!(
            "[dx12-device] queue: type=DIRECT timestamp_frequency={timestamp_frequency}"
        ));
        counter!("gpu.queue.create.ok").inc();

        let fence_raw = create_fence(&device, info_queue.as_ref(), 0).map_err(|error| {
            drain_info_queue_on_failure(info_queue.as_ref());
            abort_validation();
            creation_failure(error)
        })?;
        evidence("[dx12-device] fence: initial_value=0");
        counter!("gpu.fence.create.ok").inc();

        // The two ExecuteIndirect signatures are device-lifetime objects, exactly like the
        // oracle's `gCtx.cmdSigIndexed`/`cmdSigNonIndexed` (1378-1405).
        let command_signatures = CommandSignatures::create(&device).map_err(|error| {
            drain_info_queue_on_failure(info_queue.as_ref());
            abort_validation();
            creation_failure(error)
        })?;
        evidence(format!(
            "[dx12-device] command signatures: indexed_stride={DRAW_INDEXED_ARGUMENT_STRIDE} \
             draw_stride={DRAW_ARGUMENT_STRIDE}"
        ));

        evidence(format!(
            "[dx12-device] device ready: adapter=\"{}\" FL={} queue=direct fence=0 \
             validation={} dred={}",
            adapter_info.name,
            feature_level_text(feature_level),
            if layer_enabled { 1 } else { 0 },
            if dred_armed { 1 } else { 0 }
        ));
        counter!("gpu.device.create.ok").inc();

        Ok(Self {
            device,
            device5,
            adapter,
            adapter_info,
            caps,
            graphics_gate,
            queue: Queue::from_raw(queue_raw, timestamp_frequency),
            fence: Fence::from_raw(fence_raw, 0),
            command_signatures,
            info_queue,
            info_queue1,
            info_callback_cookie,
            debug_layer: layer_enabled,
            gpu_validation: gpu_validation_enabled,
            dred_armed,
            config,
        })
    }

    /// The raw device, for W2 resource/command/pipeline modules.
    pub fn raw_device(&self) -> &ID3D12Device {
        &self.device
    }

    /// `ID3D12Device1` for the opt-in `ID3D12PipelineLibrary` PSO cache.
    ///
    /// `ID3D12Device1` is an OS-runtime interface (Windows 10 1607+); a `None` means the
    /// persistent PSO cache is a no-op for this host.
    pub fn device1(&self) -> Option<ID3D12Device1> {
        self.device.cast().ok()
    }

    /// `ID3D12Device5` when DXR tier 1.0+ was reported.
    pub fn device5(&self) -> Option<&ID3D12Device5> {
        self.device5.as_ref()
    }

    /// The DXGI adapter bound to this device (retained for the W2 swapchain).
    pub fn raw_adapter(&self) -> &IDXGIAdapter1 {
        &self.adapter
    }

    /// Metadata of the bound adapter (re-read by LUID after creation).
    pub fn adapter_info(&self) -> &AdapterInfo {
        &self.adapter_info
    }

    /// Feature level and tier summary.
    pub fn caps(&self) -> &DeviceCaps {
        &self.caps
    }

    /// The graphics capability gate verdict (hard requirements + advisory notes).
    pub fn graphics_gate(&self) -> &GraphicsGate {
        &self.graphics_gate
    }

    /// The single `[dx12-caps] …` evidence line this device logged.
    pub fn caps_line(&self) -> String {
        self.caps.caps_line(&self.adapter_info)
    }

    /// The device's direct queue.
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// The queue fence.
    pub fn fence(&self) -> &Fence {
        &self.fence
    }

    /// The `ExecuteIndirect` command signatures created with this device.
    ///
    /// [`CommandSignatures::indexed`] is for `D3D12_DRAW_INDEXED_ARGUMENTS` records
    /// (20-byte stride); [`CommandSignatures::non_indexed`] is for `D3D12_DRAW_ARGUMENTS`
    /// records (16-byte stride).
    pub fn command_signatures(&self) -> &CommandSignatures {
        &self.command_signatures
    }

    /// The config this device was created with.
    pub fn config(&self) -> DeviceConfig {
        self.config
    }

    /// Whether the D3D12 debug layer is on for this session.
    pub fn debug_layer_enabled(&self) -> bool {
        self.debug_layer
    }

    /// Whether GPU-based validation was actually enabled.
    pub fn gpu_validation_enabled(&self) -> bool {
        self.gpu_validation
    }

    /// Whether DRED settings were armed before device creation.
    pub fn dred_armed(&self) -> bool {
        self.dred_armed
    }

    /// Whether an InfoQueue (and possibly InfoQueue1 callback) is available.
    pub fn info_queue_available(&self) -> bool {
        self.info_queue.is_some()
    }

    /// The oracle's `deviceCapabilities()` string.
    pub fn capabilities(&self) -> String {
        self.caps.capabilities()
    }

    /// The oracle's `device: FL …` summary.
    pub fn caps_summary(&self) -> String {
        self.caps.summary()
    }

    /// Timestamp frequency from the direct queue (0 when unavailable).
    pub fn timestamp_frequency(&self) -> u64 {
        self.queue.timestamp_frequency()
    }

    /// Create an additional fence on this device.
    pub fn create_fence(&self, initial_value: u64) -> Result<Fence, GpuError> {
        Fence::create(self, initial_value)
    }

    /// Wait for every fence value handed out so far.
    pub fn wait_idle(&self, timeout: Option<Duration>) -> Result<(), GpuError> {
        self.fence.wait_idle(timeout)
    }

    /// `ID3D12Device::GetDeviceRemovedReason`, as a raw HRESULT (0 when the device is alive).
    pub fn removed_reason(&self) -> Hr {
        removed_reason_hr(&self.device)
    }

    /// Query a format's support flags.
    pub fn format_support(&self, format: DXGI_FORMAT) -> Option<FormatSupport> {
        let mut data = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: format,
            Support1: D3D12_FORMAT_SUPPORT1(0),
            Support2: D3D12_FORMAT_SUPPORT2(0),
        };
        // SAFETY: `data` is a correctly sized, writable D3D12_FEATURE_DATA_FORMAT_SUPPORT and
        // the device is live for the whole call.
        match unsafe {
            self.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                std::ptr::addr_of_mut!(data).cast(),
                size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32,
            )
        } {
            Ok(()) => Some(FormatSupport {
                support1: data.Support1.0 as u32,
                support2: data.Support2.0 as u32,
            }),
            Err(error) => {
                diag!(
                    Level::Debug,
                    "[dx12-device] CheckFeatureSupport(FORMAT_SUPPORT) failed: HRESULT 0x{:08X}",
                    hr_code(&error)
                );
                None
            }
        }
    }

    /// Collect (and clear) the stored InfoQueue messages.
    ///
    /// With an `InfoQueue1` callback registered the messages are already in the validation
    /// sink, so this only clears; on older runtimes it records through the polling fallback,
    /// matching `dumpInfoQueueMessages(forceRecord=false)`. W2 command code should call this at
    /// the end of each frame.
    pub fn drain_info_queue(&self) -> Vec<dred::MessageSample> {
        let Some(queue) = &self.info_queue else {
            return Vec::new();
        };
        let record = self.info_callback_cookie.is_none();
        let messages = collect_info_queue_messages(queue, 256, record, true);
        if record && !messages.is_empty() {
            counter!("gpu.info_queue.polled").add(messages.len() as u64);
        }
        messages
    }

    /// The DRED auto-breadcrumb/page-fault summary, when DRED has data.
    pub fn dred_summary(&self) -> Option<dred::DredSummary> {
        query_dred_summary(&self.device)
    }

    /// Build and immediately write the `[dx12-device] DEVICE LOST ...` line, returning it so
    /// the JNI boundary can append the same text to its error string.
    pub fn report_device_lost(&self, site: &'static str, hr: Hr) -> String {
        device_lost_report(&self.device, self.info_queue.as_ref(), site, hr)
    }

    pub(crate) fn create_direct_queue_raw(&self) -> Result<ID3D12CommandQueue, GpuError> {
        create_direct_queue(&self.device, self.info_queue.as_ref())
    }

    pub(crate) fn create_fence_raw(&self, initial_value: u64) -> Result<ID3D12Fence, GpuError> {
        create_fence(&self.device, self.info_queue.as_ref(), initial_value)
    }
}

impl fmt::Debug for Device {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Device")
            .field("adapter", &self.adapter_info)
            .field("caps", &self.caps)
            .field("graphics_gate", &self.graphics_gate)
            .field("queue", &self.queue)
            .field("fence", &self.fence)
            .field("command_signatures", &self.command_signatures)
            .field("debug_layer", &self.debug_layer)
            .field("gpu_validation", &self.gpu_validation)
            .field("dred_armed", &self.dred_armed)
            .finish()
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        if let (Some(queue), Some(cookie)) = (&self.info_queue1, self.info_callback_cookie) {
            // SAFETY: the InfoQueue1 interface is owned and alive; the cookie came from the
            // matching RegisterMessageCallback call. Failure to unregister only leaves the
            // callback registered until the interface is destroyed.
            let _ = unsafe { queue.UnregisterMessageCallback(cookie) };
        }
        if validation::is_active() {
            validation::end();
            evidence("[dx12-val] session end (inventory written)");
        }
        evidence("[dx12-device] destroyDevice: done");
    }
}

/// Create the device, direct queue and fence and verify them without submitting GPU work.
///
/// Returns the live [`Device`] so the host can print the adapter/caps; the caller owns it.
/// `gpu_work=0` in the evidence line is literal: this function never creates a command list,
/// allocator or `ExecuteCommandLists` call.
pub fn device_smoke_test() -> Result<Device, GpuError> {
    let device = Device::create(DeviceConfig::from_env())?;
    let completed = device.fence().get_completed();
    counter!("gpu.device.probe.ok").inc();
    evidence(format!(
        "[dx12-device] smoke probe ok: adapter=\"{}\" caps=\"{}\" queue=direct \
         fence_completed={completed} gpu_work=0",
        device.adapter_info().name,
        device.capabilities()
    ));
    Ok(device)
}

fn creation_failure(error: GpuError) -> GpuError {
    counter!("gpu.device.create.fail").inc();
    error
}

/// Enforce the RDNA4-only product gate (PRODUCT §0.3, porting-manifest tier R0).
///
/// Always logs the classification, so every session's evidence states what the gate saw even
/// when it accepts. A refusal logs one `[dx12-gate] REFUSED …` line before returning the typed
/// error; the override (frozen-oracle/parity lane only) logs `[dx12-gate] OVERRIDE …` instead.
fn enforce_product_gate(selected: &AdapterInfo, allow_unsupported: bool) -> Result<(), GpuError> {
    let class = selected.classify();
    evidence(format!(
        "[dx12-gate] adapter class={} supported={} vendor=0x{:04X} name=\"{}\"",
        class.label(),
        yes_no(class.is_supported()),
        selected.vendor_id,
        selected.name
    ));
    match product_gate(selected) {
        Ok(_) => {
            counter!("gpu.adapter.rdna4").inc();
            Ok(())
        }
        Err(error) if allow_unsupported => {
            evidence(format!(
                "[dx12-gate] OVERRIDE {ALLOW_UNSUPPORTED_ENV}=1: {error}"
            ));
            counter!("gpu.adapter.override").inc();
            Ok(())
        }
        Err(error) => {
            evidence(format!("[dx12-gate] REFUSED {error}"));
            counter!("gpu.adapter.refused").inc();
            Err(creation_failure(error))
        }
    }
}

/// `yes`/`no` for the evidence line (the adapter module keeps its helper private).
fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn abort_validation() {
    if validation::is_active() {
        validation::end();
        evidence("[dx12-val] session end (device creation failed)");
    }
}

/// Record and clear stored validation messages on a creation-failure path.
///
/// The oracle calls `dumpInfoQueueMessages(forceRecord=true)` after device creation; a failure
/// between device creation and the first submit has no other chance to surface the debug
/// layer's message, so drain it before returning the error.
fn drain_info_queue_on_failure(info_queue: Option<&ID3D12InfoQueue>) {
    let Some(queue) = info_queue else {
        return;
    };
    let messages = collect_info_queue_messages(queue, 256, true, true);
    if !messages.is_empty() {
        counter!("gpu.info_queue.failure_drain").add(messages.len() as u64);
    }
}

fn validation_log_path_text() -> String {
    redstone_diag::validation_log_path().display().to_string()
}

fn enable_debug_layer(gpu_validation: bool) -> (bool, bool) {
    let mut debug: Option<ID3D12Debug> = None;
    // SAFETY: D3D12GetDebugInterface writes the requested interface into `debug`; the out
    // parameter is a valid, writable Option<ID3D12Debug>.
    let result = unsafe { D3D12GetDebugInterface(&mut debug) };
    let Some(debug) = debug.filter(|_| result.is_ok()) else {
        let hr = result.as_ref().err().map(hr_code).unwrap_or(0);
        evidence(format!(
            "[dx12-val] DX12_DEBUG_LAYER=1 but D3D12GetDebugInterface failed ({}); debug layer \
             absent; continuing WITHOUT validation",
            dred::hr_text(hr)
        ));
        return (false, false);
    };
    // SAFETY: the debug interface is owned and live; EnableDebugLayer has no arguments.
    unsafe { debug.EnableDebugLayer() };

    let mut gpu_enabled = false;
    if gpu_validation {
        if let Ok(debug3) = debug.cast::<ID3D12Debug3>() {
            // SAFETY: debug3 is a live ID3D12Debug3; both setters only flip runtime flags.
            unsafe {
                debug3.SetEnableSynchronizedCommandQueueValidation(true);
                debug3.SetEnableGPUBasedValidation(true);
            }
            gpu_enabled = true;
        } else if let Ok(debug1) = debug.cast::<ID3D12Debug1>() {
            // SAFETY: debug1 is a live ID3D12Debug1; SetEnableGPUBasedValidation only flips
            // a runtime flag.
            unsafe { debug1.SetEnableGPUBasedValidation(true) };
            gpu_enabled = true;
        } else {
            evidence(
                "[dx12-val] DX12_DEBUG_GPU_VALIDATION=1 but ID3D12Debug3/ID3D12Debug1 \
                 unavailable; GPU validation NOT enabled",
            );
        }
    }
    evidence(format!(
        "[dx12-val] D3D12 debug layer ENABLED (DX12_DEBUG_LAYER=1, gpu_validation={}) -> \
         messages go to {}",
        if gpu_enabled { 1 } else { 0 },
        validation_log_path_text()
    ));
    (true, gpu_enabled)
}

fn arm_dred() -> bool {
    let mut settings: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
    // SAFETY: the out parameter is a valid writable Option for the requested interface.
    let result = unsafe { D3D12GetDebugInterface(&mut settings) };
    let Some(settings) = settings.filter(|_| result.is_ok()) else {
        let hr = result.as_ref().err().map(hr_code).unwrap_or(0);
        evidence(format!(
            "[dx12-dred] D3D12GetDebugInterface(ID3D12DeviceRemovedExtendedDataSettings) \
             failed ({}); DRED unavailable",
            dred::hr_text(hr)
        ));
        return false;
    };
    // SAFETY: settings is a live DRED settings interface; these calls only set policy that the
    // runtime consumes at the next D3D12CreateDevice (which happens after this function).
    unsafe {
        settings.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
        settings.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
    }
    evidence(
        "[dx12-dred] DRED enabled for this device via D3D12GetDebugInterface \
         (DX12_DEBUG_LAYER=1 or DX12_DRED=1)",
    );
    true
}

/// Factory-scoped debug layer for the side-by-side Agility runtime
/// (`ID3D12DeviceFactory::GetConfigurationInterface(CLSID_D3D12Debug)`), the Independent Devices
/// equivalent of [`enable_debug_layer`]. Needs the SDK's `d3d12SDKLayers.dll` beside
/// `D3D12Core.dll`; if it is absent the layer is reported absent and validation stays off.
fn enable_debug_layer_with_factory(
    factory: &ID3D12DeviceFactory,
    gpu_validation: bool,
) -> (bool, bool) {
    // SAFETY: the factory is live and `GetConfigurationInterface` returns an owned interface.
    let debug: ID3D12Debug = match unsafe {
        factory.GetConfigurationInterface::<ID3D12Debug>(&CLSID_D3D12Debug)
    } {
        Ok(debug) => debug,
        Err(error) => {
            let hr = hr_code(&error);
            evidence(format!(
                "[dx12-val] DX12_DEBUG_LAYER=1 but ID3D12DeviceFactory::GetConfigurationInterface\
                 (CLSID_D3D12Debug) failed ({}); debug layer absent; continuing WITHOUT validation",
                dred::hr_text(hr)
            ));
            return (false, false);
        }
    };
    // SAFETY: the debug interface is owned and live; EnableDebugLayer has no arguments.
    unsafe { debug.EnableDebugLayer() };
    let mut gpu_enabled = false;
    if gpu_validation {
        if let Ok(debug3) = debug.cast::<ID3D12Debug3>() {
            // SAFETY: debug3 is a live ID3D12Debug3 from the factory; both setters only flip
            // runtime flags scoped to the factory.
            unsafe {
                debug3.SetEnableSynchronizedCommandQueueValidation(true);
                debug3.SetEnableGPUBasedValidation(true);
            }
            gpu_enabled = true;
        } else if let Ok(debug1) = debug.cast::<ID3D12Debug1>() {
            // SAFETY: debug1 is a live ID3D12Debug1; SetEnableGPUBasedValidation only flips
            // a runtime flag scoped to the factory.
            unsafe { debug1.SetEnableGPUBasedValidation(true) };
            gpu_enabled = true;
        } else {
            evidence(
                "[dx12-val] DX12_DEBUG_GPU_VALIDATION=1 but ID3D12Debug3/ID3D12Debug1 \
                 unavailable on the Agility factory; GPU validation NOT enabled",
            );
        }
    }
    evidence(format!(
        "[dx12-val] D3D12 debug layer ENABLED via ID3D12DeviceFactory (DX12_DEBUG_LAYER=1, \
         gpu_validation={}) -> messages go to {}",
        if gpu_enabled { 1 } else { 0 },
        validation_log_path_text()
    ));
    (true, gpu_enabled)
}

/// Factory-scoped DRED arming for the side-by-side Agility runtime
/// (`ID3D12DeviceFactory::GetConfigurationInterface(CLSID_D3D12DeviceRemovedExtendedData)`).
fn arm_dred_with_factory(factory: &ID3D12DeviceFactory) -> bool {
    // SAFETY: the factory is live and GetConfigurationInterface returns an owned interface.
    let settings: ID3D12DeviceRemovedExtendedDataSettings = match unsafe {
        factory.GetConfigurationInterface::<ID3D12DeviceRemovedExtendedDataSettings>(
            &CLSID_D3D12DeviceRemovedExtendedData,
        )
    } {
        Ok(settings) => settings,
        Err(error) => {
            let hr = hr_code(&error);
            evidence(format!(
                "[dx12-dred] ID3D12DeviceFactory::GetConfigurationInterface\
                 (CLSID_D3D12DeviceRemovedExtendedData) failed ({}); DRED unavailable",
                dred::hr_text(hr)
            ));
            return false;
        }
    };
    // SAFETY: settings is live; these calls only set policy the factory applies to its next
    // CreateDevice (which happens after this function).
    unsafe {
        settings.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
        settings.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
    }
    evidence(
        "[dx12-dred] DRED enabled for this device via ID3D12DeviceFactory::GetConfigurationInterface \
         (DX12_DEBUG_LAYER=1 or DX12_DRED=1)",
    );
    true
}

fn create_device(
    factory: Option<&ID3D12DeviceFactory>,
    adapter: &IDXGIAdapter1,
    levels: &[D3D_FEATURE_LEVEL],
) -> (Option<ID3D12Device>, Option<D3D_FEATURE_LEVEL>, Hr) {
    let mut last_hr = 0;
    let adapter_unknown: Option<IUnknown> = if factory.is_some() {
        match adapter.cast::<IUnknown>() {
            Ok(unknown) => Some(unknown),
            Err(error) => {
                let hr = hr_code(&error);
                diag!(
                    Level::Debug,
                    "[dx12-device] adapter -> IUnknown cast failed: HRESULT 0x{hr:08X}"
                );
                return (None, None, hr);
            }
        }
    } else {
        None
    };
    for &level in levels {
        let mut device: Option<ID3D12Device> = None;
        let result = match (factory, adapter_unknown.as_ref()) {
            // SAFETY: `adapter_unknown` is the live adapter and `device` is a valid writable
            // Option<ID3D12Device>. Independent Devices expects the adapter as an IUnknown.
            (Some(factory), Some(unknown)) => unsafe {
                factory.CreateDevice(unknown, level, &mut device)
            },
            // SAFETY: adapter is live; `device` is a valid writable Option<ID3D12Device>. The
            // adapter reference satisfies Param<IUnknown> through the generated COM hierarchy.
            _ => unsafe { D3D12CreateDevice(adapter, level, &mut device) },
        };
        match result {
            Ok(()) => {
                if let Some(device) = device {
                    return (Some(device), Some(level), 0);
                }
            }
            Err(error) => {
                last_hr = hr_code(&error);
                diag!(
                    Level::Debug,
                    "[dx12-device] {} FL {} failed: HRESULT 0x{last_hr:08X}",
                    if factory.is_some() {
                        "ID3D12DeviceFactory::CreateDevice"
                    } else {
                        "D3D12CreateDevice"
                    },
                    feature_level_text(level)
                );
            }
        }
    }
    (None, None, last_hr)
}

fn resolve_bound_adapter(
    adapters: &AdapterList,
    luid: LUID,
    fallback: &AdapterEntry,
) -> (IDXGIAdapter1, AdapterInfo) {
    // SAFETY: the factory is owned by `adapters` and live; EnumAdapterByLuid returns an owned
    // adapter for the LUID reported by the created device.
    match unsafe { adapters.factory().EnumAdapterByLuid::<IDXGIAdapter1>(luid) } {
        Ok(adapter) => {
            // SAFETY: adapter is a live IDXGIAdapter1; GetDesc1 writes a POD descriptor.
            match unsafe { adapter.GetDesc1() } {
                Ok(desc) => {
                    let mut info = AdapterInfo::from_desc1(fallback.info().index, &desc);
                    info.index = fallback.info().index;
                    (adapter, info)
                }
                Err(error) => {
                    diag!(
                        Level::Warn,
                        "[dx12-device] GetDesc1(bound adapter) failed: HRESULT 0x{:08X}; \
                         using the selected adapter metadata",
                        hr_code(&error)
                    );
                    (adapter, fallback.info().clone())
                }
            }
        }
        Err(error) => {
            diag!(
                Level::Debug,
                "[dx12-device] EnumAdapterByLuid failed: HRESULT 0x{:08X}; using the selected \
                 adapter",
                hr_code(&error)
            );
            (fallback.adapter().clone(), fallback.info().clone())
        }
    }
}

fn create_direct_queue(
    device: &ID3D12Device,
    info_queue: Option<&ID3D12InfoQueue>,
) -> Result<ID3D12CommandQueue, GpuError> {
    let desc = D3D12_COMMAND_QUEUE_DESC {
        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
        Priority: 0,
        Flags: D3D12_COMMAND_QUEUE_FLAG_NONE,
        NodeMask: 0,
    };
    // SAFETY: `desc` is a fully initialized command-queue descriptor and the device is live.
    match unsafe { device.CreateCommandQueue::<ID3D12CommandQueue>(&desc) } {
        Ok(queue) => Ok(queue),
        Err(error) => Err(device_failure(
            device,
            info_queue,
            "CreateCommandQueue",
            &error,
        )),
    }
}

fn create_fence(
    device: &ID3D12Device,
    info_queue: Option<&ID3D12InfoQueue>,
    initial_value: u64,
) -> Result<ID3D12Fence, GpuError> {
    // SAFETY: the device is live and D3D12_FENCE_FLAG_NONE is a valid flag set.
    match unsafe { device.CreateFence::<ID3D12Fence>(initial_value, D3D12_FENCE_FLAG_NONE) } {
        Ok(fence) => Ok(fence),
        Err(error) => Err(device_failure(device, info_queue, "CreateFence", &error)),
    }
}

fn device_failure(
    device: &ID3D12Device,
    info_queue: Option<&ID3D12InfoQueue>,
    context: &'static str,
    error: &windows::core::Error,
) -> GpuError {
    let hr = hr_code(error);
    if dred::is_device_lost_hr(hr) {
        GpuError::device_lost(
            context,
            hr,
            device_lost_report(device, info_queue, context, hr),
        )
    } else {
        GpuError::hresult(context, error)
    }
}

fn removed_reason_hr(device: &ID3D12Device) -> Hr {
    // SAFETY: the device is live; GetDeviceRemovedReason takes no pointers. A removed device
    // returns the removal HRESULT as Err, which is exactly the value the oracle printed.
    match unsafe { device.GetDeviceRemovedReason() } {
        Ok(()) => 0,
        Err(error) => hr_code(&error),
    }
}

fn device_lost_report(
    device: &ID3D12Device,
    info_queue: Option<&ID3D12InfoQueue>,
    site: &'static str,
    hr: Hr,
) -> String {
    counter!("gpu.device.lost").inc();
    let reason = removed_reason_hr(device);
    let dred_summary = query_dred_summary(device);
    let messages = info_queue
        .map(|queue| collect_info_queue_messages(queue, 24, false, false))
        .unwrap_or_default();
    let mut report = dred::DeviceLostReport::new(site, hr).with_removed_reason(reason);
    if let Some(summary) = &dred_summary {
        report = report.with_dred(summary);
    }
    report.with_messages(&messages).report()
}

fn query_dred_summary(device: &ID3D12Device) -> Option<dred::DredSummary> {
    let dred_data: ID3D12DeviceRemovedExtendedData = device.cast().ok()?;
    let mut summary = dred::DredSummary::default();

    // SAFETY: the DRED output points into memory owned by the runtime for the lifetime of the
    // device/query. Every node is read behind a null check and the walk is capped defensively
    // at 256 nodes (the format only prints 12).
    if let Ok(output) = unsafe { dred_data.GetAutoBreadcrumbsOutput() } {
        let mut node = output.pHeadAutoBreadcrumbNode;
        let mut total = 0u32;
        while !node.is_null() && total < 256 {
            // SAFETY: non-null node from the DRED chain; the runtime keeps it alive while the
            // device does.
            let current: &D3D12_AUTO_BREADCRUMB_NODE = unsafe { &*node };
            total += 1;
            if summary.breadcrumbs.len() < dred::MAX_BREADCRUMBS {
                let count = current.BreadcrumbCount;
                // SAFETY: pLastBreadcrumbValue may be null; it is only dereferenced after the
                // null check, and the node owns the value for the query's lifetime.
                let done = if !current.pLastBreadcrumbValue.is_null()
                    && unsafe { *current.pLastBreadcrumbValue } <= count
                {
                    // SAFETY: pointer validated non-null and bounded by the node's own count.
                    unsafe { *current.pLastBreadcrumbValue }
                } else {
                    count
                };
                let next_op = if !current.pCommandHistory.is_null() && done < count {
                    // SAFETY: `done < count` and pCommandHistory points at `count` entries.
                    let op = unsafe { *current.pCommandHistory.add(done as usize) };
                    Some((auto_breadcrumb_op_name(op), op.0))
                } else {
                    None
                };
                summary.breadcrumbs.push(dred::Breadcrumb {
                    command_list: pcwstr_to_string(current.pCommandListDebugNameW),
                    queue: pcwstr_to_string(current.pCommandQueueDebugNameW),
                    ops: count,
                    done,
                    next_op,
                });
            }
            node = current.pNext;
        }
        summary.total_nodes = Some(total);
    }

    // SAFETY: same runtime-owned page-fault output lifetime as above.
    if let Ok(fault) = unsafe { dred_data.GetPageFaultAllocationOutput() } {
        if fault.PageFaultVA != 0 {
            summary.page_fault = Some(dred::PageFault {
                va: fault.PageFaultVA,
                existing: allocation_nodes(fault.pHeadExistingAllocationNode),
                freed: allocation_nodes(fault.pHeadRecentFreedAllocationNode),
            });
        }
    }
    Some(summary)
}

fn auto_breadcrumb_op_name(op: D3D12_AUTO_BREADCRUMB_OP) -> String {
    let name = if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER {
        "SETMARKER"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_BEGINEVENT {
        "BEGINEVENT"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_ENDEVENT {
        "ENDEVENT"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_DRAWINSTANCED {
        "DRAWINSTANCED"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_DRAWINDEXEDINSTANCED {
        "DRAWINDEXEDINSTANCED"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT {
        "EXECUTEINDIRECT"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_DISPATCH {
        "DISPATCH"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_COPYBUFFERREGION {
        "COPYBUFFERREGION"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_COPYTEXTUREREGION {
        "COPYTEXTUREREGION"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_COPYRESOURCE {
        "COPYRESOURCE"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_COPYTILES {
        "COPYTILES"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_RESOLVESUBRESOURCE {
        "RESOLVESUBRESOURCE"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_CLEARRENDERTARGETVIEW {
        "CLEARRENDERTARGETVIEW"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_CLEARUNORDEREDACCESSVIEW {
        "CLEARUNORDEREDACCESSVIEW"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_CLEARDEPTHSTENCILVIEW {
        "CLEARDEPTHSTENCILVIEW"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER {
        "RESOURCEBARRIER"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEBUNDLE {
        "EXECUTEBUNDLE"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_PRESENT {
        "PRESENT"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_RESOLVEQUERYDATA {
        "RESOLVEQUERYDATA"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_BEGINSUBMISSION {
        "BEGINSUBMISSION"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_ENDSUBMISSION {
        "ENDSUBMISSION"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_WRITEBUFFERIMMEDIATE {
        "WRITEBUFFERIMMEDIATE"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_BUILDRAYTRACINGACCELERATIONSTRUCTURE {
        "BUILDRAYTRACINGACCELERATIONSTRUCTURE"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_COPYRAYTRACINGACCELERATIONSTRUCTURE {
        "COPYRAYTRACINGACCELERATIONSTRUCTURE"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_DISPATCHRAYS {
        "DISPATCHRAYS"
    } else if op == D3D12_AUTO_BREADCRUMB_OP_SETPIPELINESTATE1 {
        "SETPIPELINESTATE1"
    } else {
        "OP"
    };
    name.to_owned()
}

fn allocation_nodes(mut node: *const D3D12_DRED_ALLOCATION_NODE) -> Vec<dred::AllocationNode> {
    let mut nodes = Vec::new();
    while !node.is_null() && nodes.len() < dred::MAX_ALLOCATION_NODES {
        // SAFETY: non-null runtime-owned node from the DRED page-fault output.
        let current = unsafe { &*node };
        nodes.push(dred::AllocationNode {
            allocation_type: current.AllocationType.0,
            name: pcwstr_to_string(current.ObjectNameW),
        });
        node = current.pNext;
    }
    nodes
}

fn pcwstr_to_string(value: PCWSTR) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the debug name is a null-terminated UTF-16 string owned by the DRED node, which
    // stays alive while the device does; from_utf16_lossy copies before returning.
    let text = unsafe { String::from_utf16_lossy(value.as_wide()) };
    if text.is_empty() { None } else { Some(text) }
}

fn setup_info_queue(
    device: &ID3D12Device,
) -> (
    Option<ID3D12InfoQueue>,
    Option<ID3D12InfoQueue1>,
    Option<u32>,
) {
    let info_queue = match device.cast::<ID3D12InfoQueue>() {
        Ok(queue) => queue,
        Err(_) => {
            evidence(
                "[dx12-val] ID3D12InfoQueue unavailable despite debug layer; no validation \
                 messages can be recorded",
            );
            return (None, None, None);
        }
    };
    let info_queue1 = match info_queue.cast::<ID3D12InfoQueue1>() {
        Ok(queue) => queue,
        Err(_) => {
            evidence(
                "[dx12-val] ID3D12InfoQueue1 unavailable (older runtime); falling back to \
                 per-frame InfoQueue polling",
            );
            return (Some(info_queue), None, None);
        }
    };
    let mut cookie = 0u32;
    // SAFETY: the callback has the exact D3D12MessageFunc signature, the context pointer is
    // null and unused, and `cookie` is a valid writable u32. The callback only copies the
    // description into the thread-safe validation sink.
    match unsafe {
        info_queue1.RegisterMessageCallback(
            Some(info_queue_callback),
            D3D12_MESSAGE_CALLBACK_FLAG_NONE,
            std::ptr::null_mut(),
            &mut cookie,
        )
    } {
        Ok(()) => {
            diag!(
                Level::Info,
                "[dx12-val] infoQueue: message callback registered cookie={cookie}"
            );
            (Some(info_queue), Some(info_queue1), Some(cookie))
        }
        Err(error) => {
            evidence(format!(
                "[dx12-val] InfoQueue1::RegisterMessageCallback failed ({}); falling back to \
                 per-frame InfoQueue polling",
                dred::hr_text(hr_code(&error))
            ));
            (Some(info_queue), None, None)
        }
    }
}

/// Synchronous `ID3D12InfoQueue1` callback.
///
/// A CORRUPTION message breaks by default, so polling loses it; the callback records the
/// exact text before the debug layer raises. It must not panic and must not retain pointers.
///
/// # Safety
///
/// Called only by the D3D12 debug layer, which guarantees `description` is a null-terminated
/// string valid for the duration of the callback.
unsafe extern "system" fn info_queue_callback(
    _category: D3D12_MESSAGE_CATEGORY,
    severity: D3D12_MESSAGE_SEVERITY,
    id: D3D12_MESSAGE_ID,
    description: PCSTR,
    _context: *mut c_void,
) {
    if description.is_null() {
        return;
    }
    // SAFETY: the debug layer owns a null-terminated string valid for the callback duration;
    // from_utf8_lossy copies it before returning.
    let text = unsafe { String::from_utf8_lossy(description.as_bytes()).into_owned() };
    validation::record_raw(severity.0, id.0, &text);
}

/// Read up to `max` stored messages; optionally record them and/or clear the queue.
///
/// The oracle's `dumpInfoQueueMessages` reads the last 256, records them through the same
/// sink, then clears to stop multi-MB growth in long sessions.
fn collect_info_queue_messages(
    queue: &ID3D12InfoQueue,
    max: usize,
    record: bool,
    clear: bool,
) -> Vec<dred::MessageSample> {
    // SAFETY: the InfoQueue interface is live; GetNumStoredMessages has no arguments.
    let count = unsafe { queue.GetNumStoredMessages() };
    if count == 0 {
        return Vec::new();
    }
    let start = count.saturating_sub(max as u64);
    let mut samples = Vec::new();
    for index in start..count {
        let mut byte_len = 0usize;
        // SAFETY: a null message pointer asks only for the required byte length.
        if unsafe { queue.GetMessage(index, None, &mut byte_len) }.is_err() || byte_len == 0 {
            continue;
        }
        let mut buffer = vec![0u64; byte_len.div_ceil(size_of::<u64>())];
        let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
        // SAFETY: buffer is at least `byte_len` bytes and 8-byte aligned (u64), which covers
        // D3D12_MESSAGE's alignment; GetMessage writes within `byte_len`.
        if unsafe { queue.GetMessage(index, Some(message), &mut byte_len) }.is_err() {
            continue;
        }
        // SAFETY: the successful GetMessage populated a D3D12_MESSAGE at `message` and its
        // description pointer is valid until ClearStoredMessages or the next GetMessage.
        let (severity, id, description) = unsafe {
            let message = &*message;
            (
                message.Severity.0,
                message.ID.0,
                message_description(message),
            )
        };
        if record {
            validation::record_raw(severity, id, &description);
        }
        samples.push(dred::MessageSample { index, description });
    }
    if clear {
        // SAFETY: the queue is live; clearing after reading is the oracle's per-frame policy.
        unsafe { queue.ClearStoredMessages() };
    }
    samples
}

/// Copy the message description.
///
/// `# Safety`
///
/// `message.pDescription` must be null or point at `DescriptionByteLength` readable bytes.
unsafe fn message_description(message: &D3D12_MESSAGE) -> String {
    if message.pDescription.is_null() || message.DescriptionByteLength == 0 {
        return String::new();
    }
    // SAFETY: the caller guarantees the pointer/length pair from a populated D3D12_MESSAGE.
    let bytes =
        unsafe { std::slice::from_raw_parts(message.pDescription, message.DescriptionByteLength) };
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn format_ordinals_follow_the_oracle_map() {
        assert_eq!(formats::dxgi_format(0), Some(DXGI_FORMAT_R8_UNORM));
        assert_eq!(formats::dxgi_format(4), Some(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert_eq!(formats::dxgi_format(6), Some(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert_eq!(formats::dxgi_format(46), Some(DXGI_FORMAT_R32G32B32_FLOAT));
        assert_eq!(
            formats::dxgi_format(47),
            Some(DXGI_FORMAT_R32G32B32A32_FLOAT)
        );
        assert_eq!(formats::dxgi_format(51), Some(DXGI_FORMAT_D32_FLOAT));
        assert_eq!(
            formats::dxgi_format(52),
            Some(DXGI_FORMAT_D32_FLOAT_S8X24_UINT)
        );
        assert_eq!(formats::dxgi_format(55), None);
        assert_eq!(formats::dxgi_format(56), None);
    }

    #[test]
    fn vertex_formats_keep_the_three_component_width() {
        assert_eq!(
            formats::vertex_dxgi_format(36),
            Some(DXGI_FORMAT_R32G32B32_UINT)
        );
        assert_eq!(
            formats::vertex_dxgi_format(37),
            Some(DXGI_FORMAT_R32G32B32_SINT)
        );
        assert_eq!(
            formats::vertex_dxgi_format(46),
            Some(DXGI_FORMAT_R32G32B32_FLOAT)
        );
        assert_eq!(
            formats::vertex_dxgi_format(45),
            Some(DXGI_FORMAT_R32G32_FLOAT)
        );
        // Texture creation still widens the approximate RGB formats.
        assert_eq!(
            formats::dxgi_format(36),
            Some(DXGI_FORMAT_R32G32B32A32_UINT)
        );
    }

    #[test]
    fn depth_aspect_ordinals_match_the_oracle() {
        for ordinal in 51..=54 {
            assert!(formats::has_depth_aspect(ordinal));
        }
        for ordinal in [0, 4, 46, 47, 50, 55] {
            assert!(!formats::has_depth_aspect(ordinal));
        }
    }

    #[test]
    fn gpu_validation_requires_the_debug_layer() {
        let plan = resolve_validation_plan(false, true, false);
        assert_eq!(
            plan,
            ValidationPlan {
                debug_layer: false,
                gpu_validation: false,
                dred: false,
                gpu_validation_ignored: true,
            }
        );

        let plan = resolve_validation_plan(true, false, false);
        assert!(plan.debug_layer);
        assert!(plan.dred);
        assert!(!plan.gpu_validation);
        assert!(!plan.gpu_validation_ignored);
    }

    #[test]
    fn device_config_from_flags_preserves_the_env_request() {
        let config = DeviceConfig::from_flags(true, true, false);
        assert_eq!(config.adapter, AdapterSelection::Auto);
        assert!(config.debug_layer);
        assert!(config.gpu_validation);
        assert!(!config.dred);
    }

    #[test]
    fn format_support_bits_are_decoded_without_a_device() {
        let support = FormatSupport {
            support1: D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 as u32
                | D3D12_FORMAT_SUPPORT1_TEXTURE2D.0 as u32,
            support2: 0,
        };
        assert!(support.render_target());
        assert!(support.texture2d());
        assert!(!support.depth_stencil());
        assert!(!support.shader_sample());
    }

    #[test]
    #[ignore = "requires a D3D12 GPU and the factory GPU lease; never run under plain cargo test"]
    fn device_creation_and_fence_probe_require_a_lease() {
        let device = device_smoke_test().expect("device smoke probe");
        assert!(
            device.caps().feature_level.0 >= D3D_FEATURE_LEVEL_12_1.0,
            "device reports a feature level below the product floor: {}",
            device.caps().summary()
        );
        assert!(
            device.caps().shader_model >= crate::caps::REQUIRED_SHADER_MODEL,
            "device shader model is below the product floor: {}",
            device.caps().shader_model
        );
        assert!(
            device.graphics_gate().accepted,
            "graphics gate refused a leased device: {:?}",
            device.graphics_gate()
        );
        let caps_line = device.caps_line();
        assert!(
            caps_line.starts_with(crate::CAPS_TAG) && caps_line.contains("gate=ok"),
            "{caps_line}"
        );
        assert_eq!(device.fence().get_completed(), 0);
        assert_eq!(device.fence().next_value(), 0);
        device
            .wait_idle(Some(Duration::from_millis(100)))
            .expect("empty queue fence is immediately idle");
    }
}
