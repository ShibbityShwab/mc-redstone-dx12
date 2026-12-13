//! Hand-written FFX API ABI (FidelityFX SDK 2.4, `ffx_api.h` + `dx12/ffx_api_dx12.h`).
//!
//! The SDK headers declare `FFX_API_ENTRY` as `__declspec(dllexport)` and ship no import library,
//! so every entry point is a `GetProcAddress` pointer resolved by [`crate::loader`]. The structs
//! below are `#[repr(C)]` copies of the headers the FSR4 host uses, checked by size/offset tests.
//!
//! `ffxApiGetResourceDX12` is `static inline` in the SDK and therefore absent from the DLL. It is
//! reimplemented here exactly, including the buffer trap: for a buffer the helper reads
//! `description.size = desc.Width` and `description.stride = desc.Height`, which is 1 for every
//! legal D3D12 buffer. The NRC port must use the stride-carrying constructor instead
//! (`PORTING-MANIFEST-ffx.md` §7); FSR4 only consumes textures.

#![allow(unsafe_code)] // `ID3D12Resource::GetDesc` through a borrowed COM pointer.

use std::ffi::c_void;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
    D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ID3D12Resource,
};

// ---------------------------------------------------------------------------------------------
// Return codes (`ffx_api.h:33-43`)
// ---------------------------------------------------------------------------------------------

pub const FFX_API_RETURN_OK: u32 = 0;
pub const FFX_API_RETURN_ERROR: u32 = 1;
pub const FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE: u32 = 2;
pub const FFX_API_RETURN_ERROR_RUNTIME_ERROR: u32 = 3;
pub const FFX_API_RETURN_NO_PROVIDER: u32 = 4;
pub const FFX_API_RETURN_ERROR_MEMORY: u32 = 5;
pub const FFX_API_RETURN_ERROR_PARAMETER: u32 = 6;
pub const FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE: u32 = 7;

/// The SDK's return-code text (`fsr4_upscale.cpp:163-176`).
pub fn return_code_text(code: u32) -> &'static str {
    match code {
        FFX_API_RETURN_OK => "OK",
        FFX_API_RETURN_ERROR => "ERROR",
        FFX_API_RETURN_ERROR_UNKNOWN_DESCTYPE => "unknown descType",
        FFX_API_RETURN_ERROR_RUNTIME_ERROR => "runtime error",
        FFX_API_RETURN_NO_PROVIDER => "no provider",
        FFX_API_RETURN_ERROR_MEMORY => "out of memory",
        FFX_API_RETURN_ERROR_PARAMETER => "invalid parameter",
        FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE => "provider too old for descType",
        _ => "unknown error",
    }
}

// ---------------------------------------------------------------------------------------------
// Descriptor types and flags
// ---------------------------------------------------------------------------------------------

pub const FFX_API_QUERY_DESC_TYPE_GET_VERSIONS: u64 = 4;
pub const FFX_API_QUERY_DESC_TYPE_GET_PROVIDER_VERSION: u64 = 6;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_BACKEND_DX12: u64 = 0x0000_0002;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE: u64 = 0x0001_0000;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_UPSCALE_VERSION: u64 = 0x0001_000b;
pub const FFX_API_DISPATCH_DESC_TYPE_UPSCALE: u64 = 0x0001_0001;

pub const FFX_API_MESSAGE_TYPE_ERROR: u32 = 0;

pub const FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE: u32 = 1 << 0;
pub const FFX_UPSCALE_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
pub const FFX_UPSCALE_ENABLE_DEPTH_INVERTED: u32 = 1 << 3;
pub const FFX_UPSCALE_ENABLE_DEPTH_INFINITE: u32 = 1 << 4;
pub const FFX_UPSCALE_ENABLE_AUTO_EXPOSURE: u32 = 1 << 5;
pub const FFX_UPSCALE_ENABLE_DEBUG_CHECKING: u32 = 1 << 7;
pub const FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE: u32 = 1 << 8;

/// `FFX_UPSCALER_VERSION` for SDK 4.1.2 (`upscalers/include/ffx_upscale.h:31-36`).
pub const FFX_UPSCALER_VERSION: u32 = (4 << 22) | (1 << 12) | 2;

// ---------------------------------------------------------------------------------------------
// Surface formats and resource states (`ffx_api_types.h:28-105`)
// ---------------------------------------------------------------------------------------------

pub const FFX_API_SURFACE_FORMAT_UNKNOWN: u32 = 0;
pub const FFX_API_SURFACE_FORMAT_R32G32B32A32_TYPELESS: u32 = 1;
pub const FFX_API_SURFACE_FORMAT_R32G32B32A32_UINT: u32 = 2;
pub const FFX_API_SURFACE_FORMAT_R32G32B32A32_FLOAT: u32 = 3;
pub const FFX_API_SURFACE_FORMAT_R16G16B16A16_FLOAT: u32 = 4;
pub const FFX_API_SURFACE_FORMAT_R32G32B32_FLOAT: u32 = 5;
pub const FFX_API_SURFACE_FORMAT_R32G32_FLOAT: u32 = 6;
pub const FFX_API_SURFACE_FORMAT_R8_UINT: u32 = 7;
pub const FFX_API_SURFACE_FORMAT_R32_UINT: u32 = 8;
pub const FFX_API_SURFACE_FORMAT_R8G8B8A8_TYPELESS: u32 = 9;
pub const FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM: u32 = 10;
pub const FFX_API_SURFACE_FORMAT_R8G8B8A8_SNORM: u32 = 11;
pub const FFX_API_SURFACE_FORMAT_R8G8B8A8_SRGB: u32 = 12;
pub const FFX_API_SURFACE_FORMAT_B8G8R8A8_TYPELESS: u32 = 13;
pub const FFX_API_SURFACE_FORMAT_B8G8R8A8_UNORM: u32 = 14;
pub const FFX_API_SURFACE_FORMAT_B8G8R8A8_SRGB: u32 = 15;
pub const FFX_API_SURFACE_FORMAT_R11G11B10_FLOAT: u32 = 16;
pub const FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM: u32 = 17;
pub const FFX_API_SURFACE_FORMAT_R16G16_FLOAT: u32 = 18;
pub const FFX_API_SURFACE_FORMAT_R16G16_UINT: u32 = 19;
pub const FFX_API_SURFACE_FORMAT_R16_FLOAT: u32 = 21;
pub const FFX_API_SURFACE_FORMAT_R16_UINT: u32 = 22;
pub const FFX_API_SURFACE_FORMAT_R16_UNORM: u32 = 23;
pub const FFX_API_SURFACE_FORMAT_R16_SNORM: u32 = 24;
pub const FFX_API_SURFACE_FORMAT_R8_UNORM: u32 = 25;
pub const FFX_API_SURFACE_FORMAT_R8G8_UNORM: u32 = 26;
pub const FFX_API_SURFACE_FORMAT_R8G8_UINT: u32 = 27;
pub const FFX_API_SURFACE_FORMAT_R32_FLOAT: u32 = 28;
pub const FFX_API_SURFACE_FORMAT_R9G9B9E5_SHAREDEXP: u32 = 29;
pub const FFX_API_SURFACE_FORMAT_R16G16B16A16_TYPELESS: u32 = 30;
pub const FFX_API_SURFACE_FORMAT_R32G32_TYPELESS: u32 = 31;
pub const FFX_API_SURFACE_FORMAT_R10G10B10A2_TYPELESS: u32 = 32;
pub const FFX_API_SURFACE_FORMAT_R16G16_TYPELESS: u32 = 33;
pub const FFX_API_SURFACE_FORMAT_R16_TYPELESS: u32 = 34;
pub const FFX_API_SURFACE_FORMAT_R8_TYPELESS: u32 = 35;
pub const FFX_API_SURFACE_FORMAT_R8G8_TYPELESS: u32 = 36;
pub const FFX_API_SURFACE_FORMAT_R32_TYPELESS: u32 = 37;
pub const FFX_API_SURFACE_FORMAT_R32G32_UINT: u32 = 38;
pub const FFX_API_SURFACE_FORMAT_R8_SNORM: u32 = 39;

pub const FFX_API_RESOURCE_USAGE_READ_ONLY: u32 = 0;
pub const FFX_API_RESOURCE_USAGE_UAV: u32 = 1 << 1;
pub const FFX_API_RESOURCE_USAGE_DEPTHTARGET: u32 = 1 << 2;
pub const FFX_API_RESOURCE_USAGE_STENCILTARGET: u32 = 1 << 5;

pub const FFX_API_RESOURCE_STATE_COMMON: u32 = 1 << 0;
pub const FFX_API_RESOURCE_STATE_UNORDERED_ACCESS: u32 = 1 << 1;
pub const FFX_API_RESOURCE_STATE_COMPUTE_READ: u32 = 1 << 2;
pub const FFX_API_RESOURCE_STATE_PIXEL_READ: u32 = 1 << 3;
pub const FFX_API_RESOURCE_STATE_PIXEL_COMPUTE_READ: u32 =
    FFX_API_RESOURCE_STATE_PIXEL_READ | FFX_API_RESOURCE_STATE_COMPUTE_READ;
pub const FFX_API_RESOURCE_STATE_COPY_SRC: u32 = 1 << 4;
pub const FFX_API_RESOURCE_STATE_COPY_DEST: u32 = 1 << 5;
pub const FFX_API_RESOURCE_STATE_GENERIC_READ: u32 =
    FFX_API_RESOURCE_STATE_COPY_SRC | FFX_API_RESOURCE_STATE_COMPUTE_READ;
pub const FFX_API_RESOURCE_STATE_INDIRECT_ARGUMENT: u32 = 1 << 6;
pub const FFX_API_RESOURCE_STATE_PRESENT: u32 = 1 << 7;
pub const FFX_API_RESOURCE_STATE_RENDER_TARGET: u32 = 1 << 8;
pub const FFX_API_RESOURCE_STATE_DEPTH_ATTACHMENT: u32 = 1 << 9;

pub const FFX_API_RESOURCE_TYPE_BUFFER: u32 = 0;
pub const FFX_API_RESOURCE_TYPE_TEXTURE2D: u32 = 2;

pub const FFX_API_RESOURCE_FLAGS_NONE: u32 = 0;

/// `ffxApiGetSurfaceFormatDX12` (`dx12/ffx_api_dx12.h:68-202`).
///
/// Takes the DXGI `u32` rather than `DXGI_FORMAT` so the mapping is testable without COM types.
pub fn surface_format_from_dxgi(format: u32) -> u32 {
    match format {
        1 => FFX_API_SURFACE_FORMAT_R32G32B32A32_TYPELESS,
        2 => FFX_API_SURFACE_FORMAT_R32G32B32A32_FLOAT,
        4 => FFX_API_SURFACE_FORMAT_R32G32B32A32_UINT,
        9 => FFX_API_SURFACE_FORMAT_R16G16B16A16_TYPELESS,
        10 => FFX_API_SURFACE_FORMAT_R16G16B16A16_FLOAT,
        15 => FFX_API_SURFACE_FORMAT_R32G32_TYPELESS,
        16 => FFX_API_SURFACE_FORMAT_R32G32_FLOAT,
        // R32G8X24_TYPELESS / D32_FLOAT_S8X24_UINT / R32_FLOAT_X8X24_TYPELESS
        19..=21 => FFX_API_SURFACE_FORMAT_R32_FLOAT,
        // R24G8_TYPELESS / D24_UNORM_S8_UINT / R24_UNORM_X8_TYPELESS
        44..=46 => FFX_API_SURFACE_FORMAT_R32_UINT,
        // X32_TYPELESS_G8X24_UINT / X24_TYPELESS_G8_UINT
        22 | 47 => FFX_API_SURFACE_FORMAT_R8_UINT,
        23 => FFX_API_SURFACE_FORMAT_R10G10B10A2_TYPELESS,
        24 => FFX_API_SURFACE_FORMAT_R10G10B10A2_UNORM,
        26 => FFX_API_SURFACE_FORMAT_R11G11B10_FLOAT,
        27 => FFX_API_SURFACE_FORMAT_R8G8B8A8_TYPELESS,
        28 => FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM,
        29 => FFX_API_SURFACE_FORMAT_R8G8B8A8_SRGB,
        31 => FFX_API_SURFACE_FORMAT_R8G8B8A8_SNORM,
        90 => FFX_API_SURFACE_FORMAT_B8G8R8A8_TYPELESS,
        87 => FFX_API_SURFACE_FORMAT_B8G8R8A8_UNORM,
        91 => FFX_API_SURFACE_FORMAT_B8G8R8A8_SRGB,
        33 => FFX_API_SURFACE_FORMAT_R16G16_TYPELESS,
        34 => FFX_API_SURFACE_FORMAT_R16G16_FLOAT,
        36 => FFX_API_SURFACE_FORMAT_R16G16_UINT,
        42 => FFX_API_SURFACE_FORMAT_R32_UINT,
        39 => FFX_API_SURFACE_FORMAT_R32_TYPELESS,
        40 | 41 => FFX_API_SURFACE_FORMAT_R32_FLOAT,
        50 => FFX_API_SURFACE_FORMAT_R8G8_UINT,
        48 => FFX_API_SURFACE_FORMAT_R8G8_TYPELESS,
        49 => FFX_API_SURFACE_FORMAT_R8G8_UNORM,
        53 => FFX_API_SURFACE_FORMAT_R16_TYPELESS,
        54 => FFX_API_SURFACE_FORMAT_R16_FLOAT,
        57 => FFX_API_SURFACE_FORMAT_R16_UINT,
        55 | 56 => FFX_API_SURFACE_FORMAT_R16_UNORM,
        58 => FFX_API_SURFACE_FORMAT_R16_SNORM,
        60 => FFX_API_SURFACE_FORMAT_R8_TYPELESS,
        61 | 65 => FFX_API_SURFACE_FORMAT_R8_UNORM,
        63 => FFX_API_SURFACE_FORMAT_R8_SNORM,
        62 => FFX_API_SURFACE_FORMAT_R8_UINT,
        67 => FFX_API_SURFACE_FORMAT_R9G9B9E5_SHAREDEXP,
        _ => FFX_API_SURFACE_FORMAT_UNKNOWN,
    }
}

// ---------------------------------------------------------------------------------------------
// ABI structs
// ---------------------------------------------------------------------------------------------

/// `ffxApiHeader`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FfxApiHeader {
    pub r#type: u64,
    pub next: *mut FfxApiHeader,
}

/// `ffxAllocationCallbacks` (all pointers, never supplied by this renderer).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct FfxAllocationCallbacks {
    pub user_data: *mut c_void,
    pub alloc: Option<unsafe extern "system" fn(*mut c_void, u64) -> *mut c_void>,
    pub dealloc: Option<unsafe extern "system" fn(*mut c_void, *mut c_void)>,
}

pub type FfxContext = *mut c_void;
pub type FfxApiMessage = unsafe extern "system" fn(u32, *const u16);

pub type PfnFfxCreateContext = unsafe extern "system" fn(
    *mut FfxContext,
    *mut FfxApiHeader,
    *const FfxAllocationCallbacks,
) -> u32;
pub type PfnFfxDestroyContext =
    unsafe extern "system" fn(*mut FfxContext, *const FfxAllocationCallbacks) -> u32;
pub type PfnFfxConfigure = unsafe extern "system" fn(*mut FfxContext, *const FfxApiHeader) -> u32;
pub type PfnFfxQuery = unsafe extern "system" fn(*mut FfxContext, *mut FfxApiHeader) -> u32;
pub type PfnFfxDispatch = unsafe extern "system" fn(*mut FfxContext, *const FfxApiHeader) -> u32;

/// `FfxApiDimensions2D`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FfxApiDimensions2D {
    pub width: u32,
    pub height: u32,
}

/// `FfxApiRect2D` (`ffx_api_types.h:162-168`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FfxApiRect2D {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// `FfxApiFloatCoords2D`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FfxApiFloatCoords2D {
    pub x: f32,
    pub y: f32,
}

/// `FfxApiResourceDescription` (the three anonymous unions are three `u32` slots in both
/// interpretations, so the layout is identical).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FfxApiResourceDescription {
    pub resource_type: u32,
    pub format: u32,
    pub width_or_size: u32,
    pub height_or_stride: u32,
    pub depth_or_alignment: u32,
    pub mip_count: u32,
    pub flags: u32,
    pub usage: u32,
}

/// `FfxApiResource`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FfxApiResource {
    pub resource: *mut c_void,
    pub description: FfxApiResourceDescription,
    pub state: u32,
}

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescUpscale {
    pub header: FfxApiHeader,
    pub flags: u32,
    pub max_render_size: FfxApiDimensions2D,
    pub max_upscale_size: FfxApiDimensions2D,
    pub fp_message: Option<FfxApiMessage>,
}

/// `ffxCreateContextDescUpscaleVersion`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescUpscaleVersion {
    pub header: FfxApiHeader,
    pub version: u32,
}

/// `ffxCreateBackendDX12Desc`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateBackendDx12Desc {
    pub header: FfxApiHeader,
    pub device: *mut c_void,
}

/// `ffxDispatchDescUpscale`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescUpscale {
    pub header: FfxApiHeader,
    pub command_list: *mut c_void,
    pub color: FfxApiResource,
    pub depth: FfxApiResource,
    pub motion_vectors: FfxApiResource,
    pub exposure: FfxApiResource,
    pub reactive: FfxApiResource,
    pub transparency_and_composition: FfxApiResource,
    pub output: FfxApiResource,
    pub jitter_offset: FfxApiFloatCoords2D,
    pub motion_vector_scale: FfxApiFloatCoords2D,
    pub render_size: FfxApiDimensions2D,
    pub upscale_size: FfxApiDimensions2D,
    pub enable_sharpening: u8,
    pub sharpness: f32,
    pub frame_time_delta: f32,
    pub pre_exposure: f32,
    pub reset: u8,
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov_angle_vertical: f32,
    pub view_space_to_meters_factor: f32,
    pub flags: u32,
}

/// `ffxQueryDescGetVersions`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueryDescGetVersions {
    pub header: FfxApiHeader,
    pub create_desc_type: u64,
    pub device: *mut c_void,
    pub output_count: *mut u64,
    pub version_ids: *mut u64,
    pub version_names: *mut *const i8,
}

/// `ffxQueryGetProviderVersion`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueryGetProviderVersion {
    pub header: FfxApiHeader,
    pub version_id: u64,
    pub version_name: *const i8,
}

// ---------------------------------------------------------------------------------------------
// Frame Generation (`ffx_framegeneration.h`, SDK 4.0.2)
// ---------------------------------------------------------------------------------------------

/// `FFX_FRAMEGENERATION_MAKE_VERSION` (`ffx_framegeneration.h:32`).
const fn make_version(major: u32, minor: u32, patch: u32) -> u32 {
    (major << 22) | (minor << 12) | patch
}

/// `FFX_FRAMEGENERATION_VERSION` (`ffx_framegeneration.h:28-33`).
pub const FFX_FRAMEGENERATION_VERSION: u32 = make_version(4, 0, 2);
/// `FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION` (`dx12/ffx_api_framegeneration_dx12.h:26-31`).
pub const FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION: u32 = make_version(4, 0, 0);

// `FFX_API_MAKE_EFFECT_SUB_ID(FFX_API_EFFECT_ID_FRAMEGENERATION = 0x00020000, n)`.
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION: u64 = 0x0002_0001;
pub const FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION: u64 = 0x0002_0002;
pub const FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION: u64 = 0x0002_0003;
pub const FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION_PREPARE_V2: u64 = 0x0002_000c;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION_VERSION: u64 = 0x0002_000e;

// `FFX_API_MAKE_BACKEND_EFFECT_SUB_ID(DX12, FFX_API_EFFECT_ID_FRAMEGENERATIONSWAPCHAIN = 0x00030000, n)`.
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_WRAP_DX12: u64 = 0x0003_0001;
pub const FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_REGISTERUIRESOURCE_DX12: u64 =
    0x0003_0002;
pub const FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONCOMMANDLIST_DX12: u64 =
    0x0003_0003;
pub const FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONTEXTURE_DX12: u64 =
    0x0003_0004;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_NEW_DX12: u64 = 0x0003_0005;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12: u64 =
    0x0003_0006;
pub const FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_WAIT_FOR_PRESENTS_DX12: u64 =
    0x0003_0007;
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12: u64 = 0x0003_000b;

/// `FFX_API_CALLBACK_DESC_TYPE_FRAMEGENERATION_PRESENT` (`ffx_framegeneration.h:78`).
pub const FFX_API_CALLBACK_DESC_TYPE_FRAMEGENERATION_PRESENT: u64 = 0x0002_0005;

/// `FfxApiCreateContextFramegenerationFlags` (`ffx_framegeneration.h:40-49`).
pub const FFX_FRAMEGENERATION_ENABLE_ASYNC_WORKLOAD_SUPPORT: u32 = 1 << 0;
pub const FFX_FRAMEGENERATION_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
pub const FFX_FRAMEGENERATION_ENABLE_MOTION_VECTORS_JITTER_CANCELLATION: u32 = 1 << 2;
pub const FFX_FRAMEGENERATION_ENABLE_DEPTH_INVERTED: u32 = 1 << 3;
pub const FFX_FRAMEGENERATION_ENABLE_DEPTH_INFINITE: u32 = 1 << 4;
pub const FFX_FRAMEGENERATION_ENABLE_HIGH_DYNAMIC_RANGE: u32 = 1 << 5;
pub const FFX_FRAMEGENERATION_ENABLE_DEBUG_CHECKING: u32 = 1 << 6;

/// `FfxApiUiCompositionFlags` (`ffx_framegeneration.h:62-66`).
pub const FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_USE_PREMUL_ALPHA: u32 = 1 << 0;
pub const FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_ENABLE_INTERNAL_UI_DOUBLE_BUFFERING: u32 = 1 << 1;

/// `FfxApiBackbufferTransferFunction` (`ffx_api_types.h:132-137`).
pub const FFX_API_BACKBUFFER_TRANSFER_FUNCTION_SRGB: u32 = 0;
pub const FFX_API_BACKBUFFER_TRANSFER_FUNCTION_PQ: u32 = 1;
pub const FFX_API_BACKBUFFER_TRANSFER_FUNCTION_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration` (`ffx_framegeneration.h:69-76`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescFrameGeneration {
    pub header: FfxApiHeader,
    pub flags: u32,
    pub display_size: FfxApiDimensions2D,
    pub max_render_size: FfxApiDimensions2D,
    pub back_buffer_format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion` (`ffx_framegeneration.h:266-272`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescFrameGenerationVersion {
    pub header: FfxApiHeader,
    pub version: u32,
}

pub type PfnPresentCallback =
    unsafe extern "system" fn(*mut CallbackDescFrameGenerationPresent, *mut c_void) -> u32;
pub type PfnFrameGenerationCallback =
    unsafe extern "system" fn(*mut DispatchDescFrameGeneration, *mut c_void) -> u32;

/// `ffxDispatchDescFrameGeneration` (`ffx_framegeneration.h:92-104`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescFrameGeneration {
    pub header: FfxApiHeader,
    pub command_list: *mut c_void,
    pub present_color: FfxApiResource,
    pub outputs: [FfxApiResource; 4],
    pub num_generated_frames: u32,
    pub reset: u8,
    pub backbuffer_transfer_function: u32,
    pub min_max_luminance: [f32; 2],
    pub generation_rect: FfxApiRect2D,
    pub frame_id: u64,
}

/// `ffxCallbackDescFrameGenerationPresent` (`ffx_framegeneration.h:79-89`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CallbackDescFrameGenerationPresent {
    pub header: FfxApiHeader,
    pub device: *mut c_void,
    pub command_list: *mut c_void,
    pub current_back_buffer: FfxApiResource,
    pub current_ui: FfxApiResource,
    pub output_swap_chain_buffer: FfxApiResource,
    pub is_generated_frame: u8,
    pub frame_id: u64,
}

/// `ffxConfigureDescFrameGeneration` (`ffx_framegeneration.h:110-125`).
///
/// Field order is the header's exactly: the two callback pointers sit between the swapchain and
/// the enable booleans, and `HUDLessColor` is a full resource (48 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigureDescFrameGeneration {
    pub header: FfxApiHeader,
    pub swapchain: *mut c_void,
    pub present_callback: Option<PfnPresentCallback>,
    pub present_callback_user_context: *mut c_void,
    pub frame_generation_callback: Option<PfnFrameGenerationCallback>,
    pub frame_generation_callback_user_context: *mut c_void,
    pub frame_generation_enabled: u8,
    pub allow_async_workloads: u8,
    pub hud_less_color: FfxApiResource,
    pub flags: u32,
    pub only_present_generated: u8,
    pub generation_rect: FfxApiRect2D,
    pub frame_id: u64,
}

/// `ffxDispatchDescFrameGenerationPrepareV2` (`ffx_framegeneration.h:225-249`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescFrameGenerationPrepareV2 {
    pub header: FfxApiHeader,
    pub frame_id: u64,
    pub flags: u32,
    pub command_list: *mut c_void,
    pub render_size: FfxApiDimensions2D,
    pub jitter_offset: FfxApiFloatCoords2D,
    pub motion_vector_scale: FfxApiFloatCoords2D,
    pub frame_time_delta: f32,
    pub reset: u8,
    pub camera_near: f32,
    pub camera_far: f32,
    pub camera_fov_angle_vertical: f32,
    pub view_space_to_meters_factor: f32,
    pub depth: FfxApiResource,
    pub motion_vectors: FfxApiResource,
    pub camera_position: [f32; 3],
    pub camera_up: [f32; 3],
    pub camera_right: [f32; 3],
    pub camera_forward: [f32; 3],
}

/// `ffxCreateContextDescFrameGenerationSwapChainForHwndDX12`
/// (`dx12/ffx_api_framegeneration_dx12.h:52-61`).
///
/// `desc`/`fullscreen_desc`/`dxgi_factory`/`game_queue` stay as raw `c_void` so `api.rs` needs no
/// DXGI wrapper types; the layout is pointer-for-pointer identical.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescFrameGenerationSwapChainForHwndDx12 {
    pub header: FfxApiHeader,
    pub swapchain: *mut *mut c_void,
    pub hwnd: *mut c_void,
    pub desc: *mut c_void,
    pub fullscreen_desc: *mut c_void,
    pub dxgi_factory: *mut c_void,
    pub game_queue: *mut c_void,
}

/// `ffxCreateContextDescFrameGenerationSwapChainVersionDX12`
/// (`dx12/ffx_api_framegeneration_dx12.h:128-133`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescFrameGenerationSwapChainVersionDx12 {
    pub header: FfxApiHeader,
    pub version: u32,
}

/// `ffxConfigureDescFrameGenerationSwapChainRegisterUiResourceDX12`
/// (`dx12/ffx_api_framegeneration_dx12.h:63-69`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigureDescFrameGenerationSwapChainRegisterUiResourceDx12 {
    pub header: FfxApiHeader,
    pub ui_resource: FfxApiResource,
    pub flags: u32,
}

/// `ffxQueryDescFrameGenerationSwapChainInterpolationTextureDX12`
/// (`dx12/ffx_api_framegeneration_dx12.h:78-83`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueryDescFrameGenerationSwapChainInterpolationTextureDx12 {
    pub header: FfxApiHeader,
    pub output_texture: *mut FfxApiResource,
}

/// `ffxDispatchDescFrameGenerationSwapChainWaitForPresentsDX12`
/// (`dx12/ffx_api_framegeneration_dx12.h:85-89`).
///
/// The dispatch blocks until the swapchain's outstanding presents/queues are drained; it is the
/// supported way to reach a safe teardown point with async workloads enabled.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescFrameGenerationSwapChainWaitForPresentsDx12 {
    pub header: FfxApiHeader,
}

/// Packed SDK version → `major.minor.patch` (shared by every effect).
pub fn version_text(version: u32) -> String {
    format!(
        "{}.{}.{}",
        (version >> 22) & 0x3ff,
        (version >> 12) & 0x3ff,
        version & 0xfff
    )
}

/// Human text for the packed FSR4 SDK version (`major.minor.patch`).
pub fn upscaler_version_text(version: u32) -> String {
    version_text(version)
}

// ---------------------------------------------------------------------------------------------
// Resource translation
// ---------------------------------------------------------------------------------------------

/// Reimplementation of `ffxApiGetResourceDX12` (`dx12/ffx_api_dx12.h:204-270`).
///
/// # Safety
///
/// `resource` must be null or a live `ID3D12Resource` pointer owned by the caller for the
/// duration of the call. The returned description borrows nothing.
pub unsafe fn resource_from_dx12(resource: *mut c_void, state: u32) -> FfxApiResource {
    let mut out = FfxApiResource {
        resource,
        description: FfxApiResourceDescription::default(),
        state,
    };
    if resource.is_null() {
        return out;
    }
    let raw: *mut c_void = resource;
    // SAFETY: the caller promises a live COM pointer; `from_raw_borrowed` does not AddRef, so the
    // reference lives exactly as long as this function and is never stored.
    let Some(resource_ref) =
        (unsafe { <ID3D12Resource as windows::core::Interface>::from_raw_borrowed(&raw) })
    else {
        return out;
    };
    // SAFETY: the interface is live; GetDesc writes a POD description.
    let desc: D3D12_RESOURCE_DESC = unsafe { resource_ref.GetDesc() };
    if desc.Dimension == windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_UNKNOWN {
        return out;
    }

    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        out.description.resource_type = FFX_API_RESOURCE_TYPE_BUFFER;
        out.description.flags = FFX_API_RESOURCE_FLAGS_NONE;
        out.description.usage = FFX_API_RESOURCE_USAGE_UAV;
        out.description.width_or_size = desc.Width as u32;
        // This is the documented trap: D3D12 mandates Height == 1 for buffers, so this is 1.
        out.description.height_or_stride = desc.Height;
        return out;
    }

    out.description.flags = FFX_API_RESOURCE_FLAGS_NONE;
    out.description.usage = match desc.Format.0 {
        // D16_UNORM / D32_FLOAT
        55 | 40 => FFX_API_RESOURCE_USAGE_DEPTHTARGET,
        // D24_UNORM_S8_UINT / D32_FLOAT_S8X24_UINT
        45 | 20 => FFX_API_RESOURCE_USAGE_DEPTHTARGET | FFX_API_RESOURCE_USAGE_STENCILTARGET,
        _ => FFX_API_RESOURCE_USAGE_READ_ONLY,
    };
    if desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0 {
        out.description.usage |= FFX_API_RESOURCE_USAGE_UAV;
    }
    out.description.width_or_size = desc.Width as u32;
    out.description.height_or_stride = desc.Height;
    out.description.depth_or_alignment = u32::from(desc.DepthOrArraySize);
    out.description.mip_count = u32::from(desc.MipLevels);
    out.description.resource_type = match desc.Dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => 1,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => {
            if desc.DepthOrArraySize == 6 {
                3
            } else {
                FFX_API_RESOURCE_TYPE_TEXTURE2D
            }
        }
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => 4,
        _ => 0,
    };
    out.description.format = surface_format_from_dxgi(desc.Format.0 as u32);
    out
}

// ---------------------------------------------------------------------------------------------
// Quality modes
// ---------------------------------------------------------------------------------------------

/// `FfxApiUpscaleQualityMode` plus the display names the host logs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpscaleQuality {
    NativeAa,
    #[default]
    Quality,
    Balanced,
    Performance,
    UltraPerformance,
}

impl UpscaleQuality {
    /// The Java/native ordinal (`Dx12Fsr4SetConfig`: 0 NativeAA … 4 UltraPerformance), clamped.
    pub const fn from_ordinal(raw: i32) -> Self {
        match raw {
            i32::MIN..=0 => Self::NativeAa,
            1 => Self::Quality,
            2 => Self::Balanced,
            3 => Self::Performance,
            _ => Self::UltraPerformance,
        }
    }

    pub const fn ordinal(self) -> u32 {
        match self {
            Self::NativeAa => 0,
            Self::Quality => 1,
            Self::Balanced => 2,
            Self::Performance => 3,
            Self::UltraPerformance => 4,
        }
    }

    /// `qualityName` (`fsr4_upscale.cpp:178-186`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::NativeAa => "NativeAA",
            Self::Quality => "Quality",
            Self::Balanced => "Balanced",
            Self::Performance => "Performance",
            Self::UltraPerformance => "UltraPerformance",
        }
    }

    /// Per-dimension render scale the mode selects (display only, FSR reads the dispatch sizes).
    pub const fn render_scale(self) -> f32 {
        match self {
            Self::NativeAa => 1.0,
            Self::Quality => 1.5,
            Self::Balanced => 1.7,
            Self::Performance => 2.0,
            Self::UltraPerformance => 3.0,
        }
    }
}

impl std::fmt::Display for UpscaleQuality {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn the_ffi_structs_match_the_sdk_c_layout() {
        // Values from the 2.4 headers compiled for x64. If one of these fails, every call into the
        // provider is reading the wrong bytes, so pin sizes *and* the fields the provider reads.
        assert_eq!(size_of::<FfxApiHeader>(), 16);
        assert_eq!(size_of::<FfxApiResourceDescription>(), 32);
        assert_eq!(size_of::<FfxApiResource>(), 48);
        assert_eq!(offset_of!(FfxApiResource, description), 8);
        assert_eq!(offset_of!(FfxApiResource, state), 40);
        assert_eq!(size_of::<CreateContextDescUpscale>(), 48);
        assert_eq!(offset_of!(CreateContextDescUpscale, flags), 16);
        assert_eq!(offset_of!(CreateContextDescUpscale, max_render_size), 20);
        assert_eq!(offset_of!(CreateContextDescUpscale, max_upscale_size), 28);
        assert_eq!(offset_of!(CreateContextDescUpscale, fp_message), 40);
        assert_eq!(size_of::<CreateContextDescUpscaleVersion>(), 24);
        assert_eq!(size_of::<CreateBackendDx12Desc>(), 24);
        assert_eq!(size_of::<DispatchDescUpscale>(), 432);
        assert_eq!(offset_of!(DispatchDescUpscale, command_list), 16);
        assert_eq!(offset_of!(DispatchDescUpscale, color), 24);
        assert_eq!(offset_of!(DispatchDescUpscale, motion_vectors), 120);
        assert_eq!(offset_of!(DispatchDescUpscale, output), 312);
        assert_eq!(offset_of!(DispatchDescUpscale, jitter_offset), 360);
        assert_eq!(offset_of!(DispatchDescUpscale, render_size), 376);
        assert_eq!(offset_of!(DispatchDescUpscale, enable_sharpening), 392);
        assert_eq!(offset_of!(DispatchDescUpscale, reset), 408);
        assert_eq!(offset_of!(DispatchDescUpscale, camera_near), 412);
        assert_eq!(offset_of!(DispatchDescUpscale, flags), 428);
        assert_eq!(size_of::<QueryDescGetVersions>(), 56);
        assert_eq!(offset_of!(QueryDescGetVersions, create_desc_type), 16);
        assert_eq!(offset_of!(QueryDescGetVersions, device), 24);
        assert_eq!(offset_of!(QueryDescGetVersions, output_count), 32);
        assert_eq!(size_of::<QueryGetProviderVersion>(), 32);
        assert_eq!(size_of::<FfxAllocationCallbacks>(), 24);
    }

    #[test]
    fn the_sdk_version_decodes_to_4_1_2() {
        assert_eq!(FFX_UPSCALER_VERSION, 0x0100_1002);
        assert_eq!(upscaler_version_text(FFX_UPSCALER_VERSION), "4.1.2");
        assert_eq!(upscaler_version_text(0), "0.0.0");
    }

    #[test]
    fn the_framegeneration_desc_types_match_the_sdk_macros() {
        // `FFX_API_MAKE_EFFECT_SUB_ID(0x00020000, n)`: effect id in the middle byte, sub-id low.
        assert_eq!(
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION,
            0x0002_0001
        );
        assert_eq!(FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATION, 0x0002_0002);
        assert_eq!(FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION, 0x0002_0003);
        assert_eq!(
            FFX_API_DISPATCH_DESC_TYPE_FRAMEGENERATION_PREPARE_V2,
            0x0002_000c
        );
        assert_eq!(
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION_VERSION,
            0x0002_000e
        );
        // `FFX_API_MAKE_BACKEND_EFFECT_SUB_ID(DX12 = 0, 0x00030000, n)`.
        assert_eq!(
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_FOR_HWND_DX12,
            0x0003_0006
        );
        assert_eq!(
            FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_VERSION_DX12,
            0x0003_000b
        );
        assert_eq!(
            FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_REGISTERUIRESOURCE_DX12,
            0x0003_0002
        );
        assert_eq!(
            FFX_API_QUERY_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_INTERPOLATIONTEXTURE_DX12,
            0x0003_0004
        );
        // SDK 4.0.2 / swapchain DX12 4.0.0.
        assert_eq!(FFX_FRAMEGENERATION_VERSION, 0x0100_0002);
        assert_eq!(version_text(FFX_FRAMEGENERATION_VERSION), "4.0.2");
        assert_eq!(
            version_text(FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION),
            "4.0.0"
        );
    }

    #[test]
    fn the_framegeneration_structs_match_the_sdk_c_layout() {
        // Same rule as the upscale layouts: a mismatch means the provider reads the wrong bytes
        // for that field on every frame. Sizes are x64 values from the 2.4 headers.
        assert_eq!(size_of::<FfxApiRect2D>(), 16);
        assert_eq!(size_of::<CreateContextDescFrameGeneration>(), 40);
        assert_eq!(offset_of!(CreateContextDescFrameGeneration, flags), 16);
        assert_eq!(
            offset_of!(CreateContextDescFrameGeneration, display_size),
            20
        );
        assert_eq!(
            offset_of!(CreateContextDescFrameGeneration, max_render_size),
            28
        );
        assert_eq!(
            offset_of!(CreateContextDescFrameGeneration, back_buffer_format),
            36
        );
        assert_eq!(size_of::<CreateContextDescFrameGenerationVersion>(), 24);
        assert_eq!(
            size_of::<CreateContextDescFrameGenerationSwapChainForHwndDx12>(),
            64
        );
        assert_eq!(
            offset_of!(
                CreateContextDescFrameGenerationSwapChainForHwndDx12,
                swapchain
            ),
            16
        );
        assert_eq!(
            offset_of!(CreateContextDescFrameGenerationSwapChainForHwndDx12, hwnd),
            24
        );
        assert_eq!(
            offset_of!(
                CreateContextDescFrameGenerationSwapChainForHwndDx12,
                game_queue
            ),
            56
        );
        assert_eq!(
            size_of::<CreateContextDescFrameGenerationSwapChainVersionDx12>(),
            24
        );
        assert_eq!(size_of::<CallbackDescFrameGenerationPresent>(), 192);
        assert_eq!(
            offset_of!(CallbackDescFrameGenerationPresent, current_back_buffer),
            32
        );
        assert_eq!(
            offset_of!(CallbackDescFrameGenerationPresent, output_swap_chain_buffer),
            128
        );
        assert_eq!(
            offset_of!(CallbackDescFrameGenerationPresent, is_generated_frame),
            176
        );
        assert_eq!(
            offset_of!(CallbackDescFrameGenerationPresent, frame_id),
            184
        );
        assert_eq!(size_of::<ConfigureDescFrameGeneration>(), 144);
        assert_eq!(offset_of!(ConfigureDescFrameGeneration, swapchain), 16);
        assert_eq!(
            offset_of!(ConfigureDescFrameGeneration, present_callback),
            24
        );
        assert_eq!(
            offset_of!(ConfigureDescFrameGeneration, frame_generation_enabled),
            56
        );
        assert_eq!(offset_of!(ConfigureDescFrameGeneration, hud_less_color), 64);
        assert_eq!(offset_of!(ConfigureDescFrameGeneration, flags), 112);
        assert_eq!(
            offset_of!(ConfigureDescFrameGeneration, only_present_generated),
            116
        );
        assert_eq!(
            offset_of!(ConfigureDescFrameGeneration, generation_rect),
            120
        );
        assert_eq!(offset_of!(ConfigureDescFrameGeneration, frame_id), 136);
        assert_eq!(
            size_of::<ConfigureDescFrameGenerationSwapChainRegisterUiResourceDx12>(),
            72
        );
        assert_eq!(
            offset_of!(
                ConfigureDescFrameGenerationSwapChainRegisterUiResourceDx12,
                ui_resource
            ),
            16
        );
        assert_eq!(
            offset_of!(
                ConfigureDescFrameGenerationSwapChainRegisterUiResourceDx12,
                flags
            ),
            64
        );
        assert_eq!(
            size_of::<QueryDescFrameGenerationSwapChainInterpolationTextureDx12>(),
            24
        );
        assert_eq!(size_of::<DispatchDescFrameGenerationPrepareV2>(), 232);
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, frame_id),
            16
        );
        assert_eq!(offset_of!(DispatchDescFrameGenerationPrepareV2, flags), 24);
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, command_list),
            32
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, render_size),
            40
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, jitter_offset),
            48
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, frame_time_delta),
            64
        );
        assert_eq!(offset_of!(DispatchDescFrameGenerationPrepareV2, reset), 68);
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, camera_near),
            72
        );
        assert_eq!(offset_of!(DispatchDescFrameGenerationPrepareV2, depth), 88);
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, motion_vectors),
            136
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, camera_position),
            184
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGenerationPrepareV2, camera_forward),
            220
        );
        assert_eq!(size_of::<DispatchDescFrameGeneration>(), 312);
        assert_eq!(offset_of!(DispatchDescFrameGeneration, command_list), 16);
        assert_eq!(offset_of!(DispatchDescFrameGeneration, present_color), 24);
        assert_eq!(offset_of!(DispatchDescFrameGeneration, outputs), 72);
        assert_eq!(
            offset_of!(DispatchDescFrameGeneration, num_generated_frames),
            264
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGeneration, backbuffer_transfer_function),
            272
        );
        assert_eq!(
            offset_of!(DispatchDescFrameGeneration, generation_rect),
            284
        );
        assert_eq!(offset_of!(DispatchDescFrameGeneration, frame_id), 304);
    }

    #[test]
    fn the_surface_format_map_matches_the_sdk_switch() {
        assert_eq!(
            surface_format_from_dxgi(28),
            FFX_API_SURFACE_FORMAT_R8G8B8A8_UNORM
        );
        assert_eq!(
            surface_format_from_dxgi(41),
            FFX_API_SURFACE_FORMAT_R32_FLOAT
        );
        assert_eq!(
            surface_format_from_dxgi(40),
            FFX_API_SURFACE_FORMAT_R32_FLOAT
        );
        assert_eq!(
            surface_format_from_dxgi(34),
            FFX_API_SURFACE_FORMAT_R16G16_FLOAT
        );
        assert_eq!(
            surface_format_from_dxgi(20),
            FFX_API_SURFACE_FORMAT_R32_FLOAT,
            "D32_FLOAT_S8X24 maps to the R32_FLOAT view"
        );
        assert_eq!(
            surface_format_from_dxgi(45),
            FFX_API_SURFACE_FORMAT_R32_UINT,
            "D24_UNORM_S8_UINT maps to the R32_UINT view"
        );
        assert_eq!(
            surface_format_from_dxgi(87),
            FFX_API_SURFACE_FORMAT_B8G8R8A8_UNORM
        );
        assert_eq!(
            surface_format_from_dxgi(999),
            FFX_API_SURFACE_FORMAT_UNKNOWN
        );
    }

    #[test]
    fn return_codes_name_the_contract_errors() {
        assert_eq!(return_code_text(FFX_API_RETURN_OK), "OK");
        assert_eq!(
            return_code_text(FFX_API_RETURN_PROVIDER_NO_SUPPORT_NEW_DESCTYPE),
            "provider too old for descType"
        );
        assert_eq!(return_code_text(5), "out of memory");
        assert_eq!(return_code_text(999), "unknown error");
    }

    #[test]
    fn quality_ordinals_clamp_and_round_trip() {
        assert_eq!(UpscaleQuality::from_ordinal(-4), UpscaleQuality::NativeAa);
        assert_eq!(UpscaleQuality::from_ordinal(0), UpscaleQuality::NativeAa);
        assert_eq!(UpscaleQuality::from_ordinal(1), UpscaleQuality::Quality);
        assert_eq!(
            UpscaleQuality::from_ordinal(4),
            UpscaleQuality::UltraPerformance
        );
        assert_eq!(
            UpscaleQuality::from_ordinal(99),
            UpscaleQuality::UltraPerformance
        );
        for ordinal in 0..=4 {
            assert_eq!(
                UpscaleQuality::from_ordinal(ordinal).ordinal(),
                ordinal as u32
            );
        }
        assert_eq!(UpscaleQuality::Quality.render_scale(), 1.5);
    }
}
