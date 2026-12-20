//! Hand-written FFX API ABI (FidelityFX SDK 2.4, `ffx_api.h` + `dx12/ffx_api_dx12.h`).
//!
//! The SDK headers declare `FFX_API_ENTRY` as `__declspec(dllexport)` and ship no import library,
//! so every entry point is a `GetProcAddress` pointer resolved by [`crate::loader`]. The structs
//! below are `#[repr(C)]` copies of the headers the FSR4, Frame Generation and Ray Regeneration
//! hosts use, checked by size/offset tests.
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
/// `FFX_API_CONFIGURE_DESC_TYPE_UPSCALE_KEYVALUE` (`ffx_upscale.h:167`).
pub const FFX_API_CONFIGURE_DESC_TYPE_UPSCALE_KEYVALUE: u64 = 0x0001_0007;

pub const FFX_API_MESSAGE_TYPE_ERROR: u32 = 0;

pub const FFX_UPSCALE_ENABLE_HIGH_DYNAMIC_RANGE: u32 = 1 << 0;
pub const FFX_UPSCALE_ENABLE_DISPLAY_RESOLUTION_MOTION_VECTORS: u32 = 1 << 1;
pub const FFX_UPSCALE_ENABLE_DEPTH_INVERTED: u32 = 1 << 3;
pub const FFX_UPSCALE_ENABLE_DEPTH_INFINITE: u32 = 1 << 4;
pub const FFX_UPSCALE_ENABLE_AUTO_EXPOSURE: u32 = 1 << 5;
pub const FFX_UPSCALE_ENABLE_DEBUG_CHECKING: u32 = 1 << 7;
pub const FFX_UPSCALE_ENABLE_NON_LINEAR_COLORSPACE: u32 = 1 << 8;
pub const FFX_UPSCALE_ENABLE_DEBUG_VISUALIZATION: u32 = 1 << 9;
pub const FFX_UPSCALE_FLAG_DRAW_DEBUG_VIEW: u32 = 1 << 0;

/// `FfxApiConfigureUpscaleKey` (`ffx_upscale.h:176-183`). The SDK's float keys carry their value
/// through `ffxConfigureDescUpscaleKeyValue.ptr`; `u64` is unused for these five keys.
pub const FFX_API_CONFIGURE_UPSCALE_KEY_FVELOCITYFACTOR: u64 = 0;
pub const FFX_API_CONFIGURE_UPSCALE_KEY_FREACTIVENESSSCALE: u64 = 1;
pub const FFX_API_CONFIGURE_UPSCALE_KEY_FSHADINGCHANGESCALE: u64 = 2;
pub const FFX_API_CONFIGURE_UPSCALE_KEY_FACCUMULATIONADDEDPERFRAME: u64 = 3;
pub const FFX_API_CONFIGURE_UPSCALE_KEY_FMINDISOCCLUSIONACCUMULATION: u64 = 4;

/// `FFX_UPSCALER_VERSION` for SDK 4.1.2 (`upscalers/include/ffx_upscale.h:31-36`).
pub const FFX_UPSCALER_VERSION: u32 = (4 << 22) | (1 << 12) | 2;

/// `ffxConfigureDescGlobalDebug` descriptor type (`ffx_api.h:80`).
pub const FFX_API_CONFIGURE_DESC_TYPE_GLOBALDEBUG: u64 = 7;
/// `FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE` (`ffx_api.h:69`).
pub const FFX_API_CONFIGURE_GLOBALDEBUG_LEVEL_VERBOSE: u32 = 0x00ff_ffff;
/// `FFX_API_EFFECT_ID_DENOISER` (`ffx_api.h:166`).
pub const FFX_API_EFFECT_ID_DENOISER: u64 = 0x0005_0000;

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

/// `ffxConfigureDescUpscaleKeyValue` (`ffx_upscale.h:168-174`).
///
/// The SDK field `u64` is named `value` here to avoid colliding with the primitive type name;
/// the layout is unchanged. A float key passes `ptr` to a four-byte `f32` that stays live for the
/// duration of `ffxConfigure`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigureDescUpscaleKeyValue {
    pub header: FfxApiHeader,
    pub key: u64,
    pub value: u64,
    pub ptr: *mut c_void,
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

/// `ffxConfigureDescGlobalDebug` (`ffx_api.h:81-87`).
///
/// The global configure call takes a null context; the provider routes messages from that effect
/// into `fp_message` (the frozen RR/NRC hosts use it to log provider errors into `dll-diag.log`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigureDescGlobalDebug {
    pub header: FfxApiHeader,
    pub effect_id: u64,
    pub fp_message: Option<FfxApiMessage>,
    pub debug_level: u32,
}

// ---------------------------------------------------------------------------------------------
// Ray Regeneration (FidelityFX Denoiser, `denoisers/include/ffx_denoiser.h`, SDK 1.2.1)
// ---------------------------------------------------------------------------------------------

/// `FFX_DENOISER_VERSION` (`ffx_denoiser.h:57-65`): 1.2.1.
pub const FFX_DENOISER_VERSION: u32 = make_version(1, 2, 1);

// `FFX_API_MAKE_EFFECT_SUB_ID(FFX_API_EFFECT_ID_DENOISER = 0x00050000, n)`.
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER: u64 = 0x0005_0001;
pub const FFX_API_CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE: u64 = 0x0005_0021;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER: u64 = 0x0005_0041;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_DEBUG_VIEW: u64 = 0x0005_0042;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION: u64 = 0x0005_0043;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_DIFFUSE: u64 = 0x0005_0044;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_SPECULAR: u64 = 0x0005_0045;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT: u64 = 0x0005_0046;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_DIFFUSE: u64 = 0x0005_0047;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_INDIRECT_SPECULAR: u64 = 0x0005_0048;
pub const FFX_API_DISPATCH_DESC_TYPE_DENOISER_SPECULAR_OCCLUSION: u64 = 0x0005_0049;
pub const FFX_API_QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE: u64 = 0x0005_0081;
pub const FFX_API_QUERY_DESC_TYPE_DENOISER_GPU_MEMORY_USAGE: u64 = 0x0005_0082;

/// `FfxApiCreateContextDenoiserFlags` (`ffx_denoiser.h:554-560`).
pub const FFX_DENOISER_ENABLE_DEBUGGING: u32 = 1 << 0;
pub const FFX_DENOISER_ENABLE_VALIDATION: u32 = 1 << 1;

/// `FfxApiConfigureDenoiserKey` (`ffx_denoiser.h:562-585`).
pub const FFX_API_CONFIGURE_DENOISER_KEY_CROSS_BILATERAL_NORMAL_STRENGTH: u64 = 1;
pub const FFX_API_CONFIGURE_DENOISER_KEY_STABILITY_BIAS: u64 = 2;
pub const FFX_API_CONFIGURE_DENOISER_KEY_MAX_RADIANCE: u64 = 3;
pub const FFX_API_CONFIGURE_DENOISER_KEY_RADIANCE_CLIP_STD_K: u64 = 4;
pub const FFX_API_CONFIGURE_DENOISER_KEY_GAUSSIAN_KERNEL_RELAXATION: u64 = 5;
pub const FFX_API_CONFIGURE_DENOISER_KEY_DISOCCLUSION_THRESHOLD: u64 = 6;
pub const FFX_API_CONFIGURE_DENOISER_KEY_DEBUG_VIEW_LINEAR_DEPTH_BOUNDS: u64 = 7;

/// `FFX_API_DENOISER_DEBUG_VIEW_MAX_VIEWPORTS` and `FfxApiDenoiserDebugViewMode`
/// (`ffx_denoiser.h:324-352,587-593`).
pub const FFX_API_DENOISER_DEBUG_VIEW_MAX_VIEWPORTS: u32 = 12;
pub const FFX_API_DENOISER_DEBUG_VIEW_MODE_OVERVIEW: u32 = 0;
pub const FFX_API_DENOISER_DEBUG_VIEW_MODE_FULLSCREEN_VIEWPORT: u32 = 1;

/// `FfxApiDenoiserSignalFlags` (`ffx_denoiser.h:595-612`).
pub const FFX_DENOISER_SIGNAL_NONE: u32 = 0;
pub const FFX_DENOISER_SIGNAL_AMBIENT_OCCLUSION: u32 = 1 << 0;
pub const FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE: u32 = 1 << 1;
pub const FFX_DENOISER_SIGNAL_DIRECT_SPECULAR: u32 = 1 << 2;
pub const FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY: u32 = 1 << 3;
pub const FFX_DENOISER_SIGNAL_INDIRECT_DIFFUSE: u32 = 1 << 4;
pub const FFX_DENOISER_SIGNAL_INDIRECT_SPECULAR: u32 = 1 << 5;
pub const FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION: u32 = 1 << 6;

/// `FfxApiDispatchDenoiserFlags` (`ffx_denoiser.h:614-632`).
pub const FFX_DENOISER_DISPATCH_RESET: u32 = 1 << 0;
pub const FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO: u32 = 1 << 1;

/// The denoiser's SHADER-COMPILED software albedo encoding (`ffx_denoiser.h:203-246`): by default
/// `diffuseAlbedo`/`specularAlbedo` carry `sqrt(albedo)`; the identity is selected with
/// [`FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO`].
pub fn denoiser_version_text(version: u32) -> String {
    version_text(version)
}

/// `FfxApiFloatCoords3D` (`ffx_api_types.h:154-159`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FfxApiFloatCoords3D {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// `FfxApiFloat4` (`ffx_api_types.h:233-239`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FfxApiFloat4 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

/// `FfxApiMatrix4x4` (`ffx_api_types.h:246-249`), row-major with row vectors.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FfxApiMatrix4x4 {
    pub rows: [FfxApiFloat4; 4],
}

impl FfxApiMatrix4x4 {
    /// Identity in the SDK's row-major/row-vector convention.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            rows: [
                FfxApiFloat4 {
                    x: 1.0,
                    y: 0.0,
                    z: 0.0,
                    w: 0.0,
                },
                FfxApiFloat4 {
                    x: 0.0,
                    y: 1.0,
                    z: 0.0,
                    w: 0.0,
                },
                FfxApiFloat4 {
                    x: 0.0,
                    y: 0.0,
                    z: 1.0,
                    w: 0.0,
                },
                FfxApiFloat4 {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    w: 1.0,
                },
            ],
        }
    }

    /// A row-major matrix from 16 contiguous floats (`rows[r*4+c] = value`).
    #[must_use]
    pub fn from_row_major(values: &[f32; 16]) -> Self {
        let mut rows = [FfxApiFloat4::default(); 4];
        for (row, slot) in rows.iter_mut().enumerate() {
            *slot = FfxApiFloat4 {
                x: values[row * 4],
                y: values[row * 4 + 1],
                z: values[row * 4 + 2],
                w: values[row * 4 + 3],
            };
        }
        Self { rows }
    }

    /// The row-major bytes the descriptor carries.
    #[must_use]
    pub fn to_row_major(self) -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for (row, slot) in self.rows.iter().enumerate() {
            out[row * 4] = slot.x;
            out[row * 4 + 1] = slot.y;
            out[row * 4 + 2] = slot.z;
            out[row * 4 + 3] = slot.w;
        }
        out
    }
}

/// `FfxApiFloatBounds` (`ffx_api_types.h:253-257`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FfxApiFloatBounds {
    pub min: f32,
    pub max: f32,
}

/// `ffxCreateContextDescDenoiser` (`ffx_denoiser.h:82-105`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescDenoiser {
    pub header: FfxApiHeader,
    pub version: u32,
    pub max_render_size: FfxApiDimensions2D,
    pub signal_flags: u32,
    pub checkerboard_signal_flags: u32,
    pub flags: u32,
}

/// `FfxApiDenoiserSignal` (`ffx_denoiser.h:134-161`): the per-signal input/output pair.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct FfxApiDenoiserSignal {
    pub input: FfxApiResource,
    pub output: FfxApiResource,
    pub checkerboard_origin: u32,
}

/// `ffxDispatchDescDenoiser` (`ffx_denoiser.h:167-321`).
///
/// The per-signal descriptor (dominant-light / direct-diffuse / AO / …) is chained through
/// `header.next`; this common descriptor carries the guides, camera matrices and reset flag.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiser {
    pub header: FfxApiHeader,
    pub command_list: *mut c_void,
    pub linear_depth: FfxApiResource,
    pub motion_vectors: FfxApiResource,
    pub normals: FfxApiResource,
    pub specular_albedo: FfxApiResource,
    pub diffuse_albedo: FfxApiResource,
    pub motion_vector_scale: FfxApiFloatCoords3D,
    pub jitter_offsets: FfxApiFloatCoords2D,
    pub camera_position_delta: FfxApiFloatCoords3D,
    pub view: FfxApiMatrix4x4,
    pub projection: FfxApiMatrix4x4,
    pub linear_depth_bounds: FfxApiFloatBounds,
    pub render_size: FfxApiDimensions2D,
    pub frame_index: u32,
    pub flags: u32,
}

/// `ffxDispatchDescDenoiserDebugView` (`ffx_denoiser.h:330-352`).
///
/// Valid only when the context was created with [`FFX_DENOISER_ENABLE_DEBUGGING`]. The live host
/// keeps the validation-only mode (`DX12_RT_DENOISE_VALIDATE=1`); this descriptor is available
/// for callers that dispatch a provider debug visualization.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserDebugView {
    pub header: FfxApiHeader,
    pub output: FfxApiResource,
    pub output_size: FfxApiDimensions2D,
    pub mode: u32,
    pub viewport_index: u32,
}

/// `ffxDispatchDescDenoiserDominantLight` (`ffx_denoiser.h:415-436`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserDominantLight {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
    /// Direction from the light source to the target (`-sunDir`).
    pub direction: FfxApiFloatCoords3D,
    /// `LightColor * LightIntensity`.
    pub emission: FfxApiFloatCoords3D,
    /// Half-angle the light subtends at the shaded point, radians.
    pub angular_radius: f32,
}

/// `ffxDispatchDescDenoiserAmbientOcclusion` (`ffx_denoiser.h:358-369`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserAmbientOcclusion {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
}

/// `ffxDispatchDescDenoiserSpecularOcclusion` (`ffx_denoiser.h:482-493`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserSpecularOcclusion {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
}

/// `ffxDispatchDescDenoiserDirectDiffuse` (`ffx_denoiser.h:375-389`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserDirectDiffuse {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
}

/// `ffxDispatchDescDenoiserDirectSpecular` (`ffx_denoiser.h:395-409`): same shape as the direct
/// diffuse descriptor with a different header type.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserDirectSpecular {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
}

/// `ffxDispatchDescDenoiserIndirectDiffuse` (`ffx_denoiser.h:441-455`): RGBA16F radiance in/out;
/// A carries the indirect diffuse ray hit distance.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserIndirectDiffuse {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
}

/// `ffxDispatchDescDenoiserIndirectSpecular` (`ffx_denoiser.h:461-475`): RGBA16F radiance in/out;
/// A carries the indirect specular ray hit distance.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescDenoiserIndirectSpecular {
    pub header: FfxApiHeader,
    pub signal: FfxApiDenoiserSignal,
}

/// `ffxConfigureDescDenoiserKeyValue` (`ffx_denoiser.h:114-128`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ConfigureDescDenoiserKeyValue {
    pub header: FfxApiHeader,
    pub key: u64,
    pub count: u64,
    pub data: *const c_void,
}

/// `ffxQueryDescDenoiserGetDefaultKeyValue` (`ffx_denoiser.h:502-516`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct QueryDescDenoiserGetDefaultKeyValue {
    pub header: FfxApiHeader,
    pub key: u64,
    pub count: u64,
    pub data: *mut c_void,
}

/// Deeper guide roles are rejected before an FFX call, because the provider access-violates on a
/// depth-aspect guide (`PORTING-MANIFEST-ffx.md` §7). Returns the DXGI formats that must never be
/// handed to the denoiser as `linearDepth`/`motionVectors`/`normals`.
#[must_use]
pub const fn is_depth_aspect_format(dxgi_format: u32) -> bool {
    // D32_FLOAT_S8X24_UINT, D32_FLOAT, D24_UNORM_S8_UINT, D16_UNORM, and the typeless parents
    // (R32G8X24, R24G8, R16). A denoiser guide must be a plain R32_FLOAT / *_FLOAT resource.
    matches!(dxgi_format, 19 | 20 | 40 | 44 | 45 | 53 | 55)
}

// ---------------------------------------------------------------------------------------------
// Radiance Caching / NRC (`radiancecache/include/ffx_radiancecache.h`, NRC 0.9.0)
// ---------------------------------------------------------------------------------------------

/// `FFX_API_EFFECT_ID_RADIANCECACHE` (`ffx_api.h:167`).
pub const FFX_API_EFFECT_ID_RADIANCECACHE: u64 = 0x0006_0000;

// `FFX_API_MAKE_EFFECT_SUB_ID(FFX_API_EFFECT_ID_RADIANCECACHE = 0x00060000, n)`.
pub const FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE: u64 = 0x0006_0002;
pub const FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE: u64 = 0x0006_0004;
pub const FFX_API_DEBUG_DISPATCH_DESC_TYPE_RADIANCECACHE: u64 = 0x0006_0005;

/// `FFX_RADIANCECACHE_VERSION_MAJOR/MINOR/PATCH = 0/9/0`
/// (`ffx_radiancecache.h:31-36`), i.e. `make_version(0, 9, 0)` = `0x00009000`.
pub const FFX_RADIANCECACHE_VERSION: u32 = 0x0000_9000;

/// `ffxApiCreateContextRadianceCacheFlags` (`ffx_radiancecache.h:41-45`).
///
/// `TRY_FORCE_WMMA` is **not** used by this port: the frozen host ran both backends on this GPU and
/// forcing WMMA turns a working SSE/default context into an `ErrorParameter` on a device whose
/// WaveMMA tier is 0 (`nrc_gi.cpp:752`).
pub const FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA: u32 = 1 << 0;

/// `ffxApiDispatchRadianceCacheFlags` (`ffx_radiancecache.h:66-80`).
pub const FFX_RADIANCE_CACHE_DISPATCH_INFERENCE: u32 = 1 << 0;
pub const FFX_RADIANCE_CACHE_DISPATCH_TRAINING: u32 = 1 << 1;
pub const FFX_RADIANCE_CACHE_CLEAR_INFERENCE_COUNTER: u32 = 1 << 2;
pub const FFX_RADIANCE_CACHE_CLEAR_TRAINING_COUNTER: u32 = 1 << 3;
pub const FFX_RADIANCE_CACHE_CLEAR_ALL_COUNTERS: u32 =
    FFX_RADIANCE_CACHE_CLEAR_INFERENCE_COUNTER | FFX_RADIANCE_CACHE_CLEAR_TRAINING_COUNTER;
pub const FFX_RADIANCE_CACHE_RESET: u32 = 1 << 4;
pub const FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE: u32 = 1 << 5;
pub const FFX_RADIANCE_CACHE_OVERRIDE_WEIGHT_SMOOTHING: u32 = 1 << 6;

/// `ffxCreateContextDescRadianceCache` (`ffx_radiancecache.h:52-59`).
///
/// `maxInferenceSampleCount`/`maxTrainingSampleCount` are baked into the provider's dispatch
/// budgets at `ffxCreateContext` time and never change for the lifetime of the context.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CreateContextDescRadianceCache {
    pub header: FfxApiHeader,
    pub flags: u32,
    /// Must be [`FFX_RADIANCECACHE_VERSION`].
    pub version: u32,
    pub max_inference_sample_count: u32,
    pub max_training_sample_count: u32,
}

/// The anonymous `overrides` block of `ffxDispatchDescRadianceCache`
/// (`ffx_radiancecache.h:95-100`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct RadianceCacheOverrides {
    pub learning_rate: f32,
    pub weight_smoothing: f32,
}

/// `ffxDispatchDescRadianceCache` (`ffx_radiancecache.h:85-101`).
///
/// Every resource is a **buffer**: its `description.stride` must be set from the documented
/// per-record layout (44 B in, 12 B out, 4 B counters), never left at the `desc.Height` value that
/// `ffxApiGetResourceDX12` produces (`crate::contract`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct DispatchDescRadianceCache {
    pub header: FfxApiHeader,
    pub command_list: *mut c_void,
    pub prediction_inputs: FfxApiResource,
    pub prediction_outputs: FfxApiResource,
    pub train_inputs: FfxApiResource,
    pub train_targets: FfxApiResource,
    pub sample_counters: FfxApiResource,
    pub flags: u32,
    pub overrides: RadianceCacheOverrides,
}

/// Human text for the packed NRC version (`major.minor.patch`); `0.9.0` for SDK 2.4.0.
#[must_use]
pub fn radiance_cache_version_text(version: u32) -> String {
    version_text(version)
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
    fn the_denoiser_structs_match_the_sdk_c_layout() {
        // x64 values from `ffx_denoiser.h` (SDK 1.2.1) / `ffx_api_types.h`. The per-signal
        // descriptor is chained after the common one, so a wrong size shifts every guide.
        assert_eq!(size_of::<ConfigureDescGlobalDebug>(), 40);
        assert_eq!(offset_of!(ConfigureDescGlobalDebug, effect_id), 16);
        assert_eq!(offset_of!(ConfigureDescGlobalDebug, fp_message), 24);
        assert_eq!(offset_of!(ConfigureDescGlobalDebug, debug_level), 32);
        assert_eq!(size_of::<FfxApiFloatCoords3D>(), 12);
        assert_eq!(size_of::<FfxApiFloat4>(), 16);
        assert_eq!(size_of::<FfxApiMatrix4x4>(), 64);
        assert_eq!(size_of::<FfxApiFloatBounds>(), 8);
        assert_eq!(size_of::<CreateContextDescDenoiser>(), 40);
        assert_eq!(offset_of!(CreateContextDescDenoiser, version), 16);
        assert_eq!(offset_of!(CreateContextDescDenoiser, max_render_size), 20);
        assert_eq!(offset_of!(CreateContextDescDenoiser, signal_flags), 28);
        assert_eq!(
            offset_of!(CreateContextDescDenoiser, checkerboard_signal_flags),
            32
        );
        assert_eq!(offset_of!(CreateContextDescDenoiser, flags), 36);
        assert_eq!(size_of::<FfxApiDenoiserSignal>(), 104);
        assert_eq!(offset_of!(FfxApiDenoiserSignal, input), 0);
        assert_eq!(offset_of!(FfxApiDenoiserSignal, output), 48);
        assert_eq!(offset_of!(FfxApiDenoiserSignal, checkerboard_origin), 96);
        assert_eq!(size_of::<DispatchDescDenoiser>(), 448);
        assert_eq!(offset_of!(DispatchDescDenoiser, command_list), 16);
        assert_eq!(offset_of!(DispatchDescDenoiser, linear_depth), 24);
        assert_eq!(offset_of!(DispatchDescDenoiser, motion_vectors), 72);
        assert_eq!(offset_of!(DispatchDescDenoiser, normals), 120);
        assert_eq!(offset_of!(DispatchDescDenoiser, specular_albedo), 168);
        assert_eq!(offset_of!(DispatchDescDenoiser, diffuse_albedo), 216);
        assert_eq!(offset_of!(DispatchDescDenoiser, motion_vector_scale), 264);
        assert_eq!(offset_of!(DispatchDescDenoiser, jitter_offsets), 276);
        assert_eq!(offset_of!(DispatchDescDenoiser, camera_position_delta), 284);
        assert_eq!(offset_of!(DispatchDescDenoiser, view), 296);
        assert_eq!(offset_of!(DispatchDescDenoiser, projection), 360);
        assert_eq!(offset_of!(DispatchDescDenoiser, linear_depth_bounds), 424);
        assert_eq!(offset_of!(DispatchDescDenoiser, render_size), 432);
        assert_eq!(offset_of!(DispatchDescDenoiser, frame_index), 440);
        assert_eq!(offset_of!(DispatchDescDenoiser, flags), 444);
        assert_eq!(size_of::<DispatchDescDenoiserDominantLight>(), 152);
        assert_eq!(offset_of!(DispatchDescDenoiserDominantLight, signal), 16);
        assert_eq!(
            offset_of!(DispatchDescDenoiserDominantLight, direction),
            120
        );
        assert_eq!(offset_of!(DispatchDescDenoiserDominantLight, emission), 132);
        assert_eq!(
            offset_of!(DispatchDescDenoiserDominantLight, angular_radius),
            144
        );
        assert_eq!(size_of::<DispatchDescDenoiserAmbientOcclusion>(), 120);
        assert_eq!(size_of::<DispatchDescDenoiserSpecularOcclusion>(), 120);
        assert_eq!(size_of::<DispatchDescDenoiserDirectDiffuse>(), 120);
        assert_eq!(size_of::<ConfigureDescDenoiserKeyValue>(), 40);
        assert_eq!(offset_of!(ConfigureDescDenoiserKeyValue, key), 16);
        assert_eq!(offset_of!(ConfigureDescDenoiserKeyValue, count), 24);
        assert_eq!(offset_of!(ConfigureDescDenoiserKeyValue, data), 32);
        assert_eq!(size_of::<QueryDescDenoiserGetDefaultKeyValue>(), 40);
    }

    #[test]
    fn the_denoiser_desc_types_and_version_match_the_sdk_macros() {
        assert_eq!(FFX_API_CREATE_CONTEXT_DESC_TYPE_DENOISER, 0x0005_0001);
        assert_eq!(FFX_API_CONFIGURE_DESC_TYPE_DENOISER_KEYVALUE, 0x0005_0021);
        assert_eq!(FFX_API_DISPATCH_DESC_TYPE_DENOISER, 0x0005_0041);
        assert_eq!(
            FFX_API_DISPATCH_DESC_TYPE_DENOISER_DOMINANT_LIGHT,
            0x0005_0046
        );
        assert_eq!(
            FFX_API_DISPATCH_DESC_TYPE_DENOISER_DIRECT_DIFFUSE,
            0x0005_0044
        );
        assert_eq!(
            FFX_API_DISPATCH_DESC_TYPE_DENOISER_AMBIENT_OCCLUSION,
            0x0005_0043
        );
        assert_eq!(
            FFX_API_QUERY_DESC_TYPE_DENOISER_GET_DEFAULT_KEYVALUE,
            0x0005_0081
        );
        // FFX_DENOISER_VERSION = (major << 22) | (minor << 12) | patch.
        assert_eq!(FFX_DENOISER_VERSION, 0x0040_2001);
        assert_eq!(denoiser_version_text(FFX_DENOISER_VERSION), "1.2.1");
        assert_eq!(FFX_DENOISER_SIGNAL_DOMINANT_LIGHT_VISIBILITY, 1 << 3);
        assert_eq!(FFX_DENOISER_DISPATCH_RESET, 1 << 0);
        assert_eq!(FFX_DENOISER_DISPATCH_NON_ENCODED_ALBEDO, 1 << 1);
    }

    #[test]
    fn the_tuning_descriptors_and_keys_match_the_sdk_headers() {
        // FSR 4.1.2 `ffx_upscale.h:167-183`. The five upscaler tuning keys pass a float through
        // `ptr`; `value` is the SDK's `u64` slot.
        assert_eq!(FFX_API_CONFIGURE_DESC_TYPE_UPSCALE_KEYVALUE, 0x0001_0007);
        assert_eq!(FFX_API_CONFIGURE_UPSCALE_KEY_FVELOCITYFACTOR, 0);
        assert_eq!(FFX_API_CONFIGURE_UPSCALE_KEY_FREACTIVENESSSCALE, 1);
        assert_eq!(FFX_API_CONFIGURE_UPSCALE_KEY_FSHADINGCHANGESCALE, 2);
        assert_eq!(FFX_API_CONFIGURE_UPSCALE_KEY_FACCUMULATIONADDEDPERFRAME, 3);
        assert_eq!(
            FFX_API_CONFIGURE_UPSCALE_KEY_FMINDISOCCLUSIONACCUMULATION,
            4
        );
        assert_eq!(size_of::<ConfigureDescUpscaleKeyValue>(), 40);
        assert_eq!(offset_of!(ConfigureDescUpscaleKeyValue, key), 16);
        assert_eq!(offset_of!(ConfigureDescUpscaleKeyValue, value), 24);
        assert_eq!(offset_of!(ConfigureDescUpscaleKeyValue, ptr), 32);

        // Denoiser 1.2.1 `ffx_denoiser.h:562-585`: keys 1..7, six floats and one float-bounds.
        assert_eq!(
            FFX_API_CONFIGURE_DENOISER_KEY_CROSS_BILATERAL_NORMAL_STRENGTH,
            1
        );
        assert_eq!(FFX_API_CONFIGURE_DENOISER_KEY_STABILITY_BIAS, 2);
        assert_eq!(FFX_API_CONFIGURE_DENOISER_KEY_MAX_RADIANCE, 3);
        assert_eq!(FFX_API_CONFIGURE_DENOISER_KEY_RADIANCE_CLIP_STD_K, 4);
        assert_eq!(FFX_API_CONFIGURE_DENOISER_KEY_GAUSSIAN_KERNEL_RELAXATION, 5);
        assert_eq!(FFX_API_CONFIGURE_DENOISER_KEY_DISOCCLUSION_THRESHOLD, 6);
        assert_eq!(
            FFX_API_CONFIGURE_DENOISER_KEY_DEBUG_VIEW_LINEAR_DEPTH_BOUNDS,
            7
        );
        assert_eq!(size_of::<QueryDescDenoiserGetDefaultKeyValue>(), 40);
        assert_eq!(offset_of!(QueryDescDenoiserGetDefaultKeyValue, key), 16);
        assert_eq!(offset_of!(QueryDescDenoiserGetDefaultKeyValue, count), 24);
        assert_eq!(offset_of!(QueryDescDenoiserGetDefaultKeyValue, data), 32);

        // `ffxDispatchDescDenoiserDebugView`: header 16 + resource 48 + size 8 + mode 4 + index 4.
        assert_eq!(FFX_API_DENOISER_DEBUG_VIEW_MAX_VIEWPORTS, 12);
        assert_eq!(FFX_API_DENOISER_DEBUG_VIEW_MODE_OVERVIEW, 0);
        assert_eq!(FFX_API_DENOISER_DEBUG_VIEW_MODE_FULLSCREEN_VIEWPORT, 1);
        assert_eq!(size_of::<DispatchDescDenoiserDebugView>(), 80);
        assert_eq!(offset_of!(DispatchDescDenoiserDebugView, output), 16);
        assert_eq!(offset_of!(DispatchDescDenoiserDebugView, output_size), 64);
        assert_eq!(offset_of!(DispatchDescDenoiserDebugView, mode), 72);
        assert_eq!(
            offset_of!(DispatchDescDenoiserDebugView, viewport_index),
            76
        );
    }

    #[test]
    fn the_radiance_cache_desc_types_and_version_match_the_sdk_macros() {
        // `FFX_API_MAKE_EFFECT_SUB_ID(FFX_API_EFFECT_ID_RADIANCECACHE = 0x00060000, n)`.
        assert_eq!(FFX_API_EFFECT_ID_RADIANCECACHE, 0x0006_0000);
        assert_eq!(FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE, 0x0006_0002);
        assert_eq!(FFX_API_DISPATCH_DESC_TYPE_RADIANCECACHE, 0x0006_0004);
        assert_eq!(FFX_API_DEBUG_DISPATCH_DESC_TYPE_RADIANCECACHE, 0x0006_0005);
        // FFX_RADIANCECACHE_MAKE_VERSION(0, 9, 0).
        assert_eq!(FFX_RADIANCECACHE_VERSION, 0x0000_9000);
        assert_eq!(
            radiance_cache_version_text(FFX_RADIANCECACHE_VERSION),
            "0.9.0"
        );
        assert_eq!(FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA, 1 << 0);
        assert_eq!(FFX_RADIANCE_CACHE_DISPATCH_INFERENCE, 1 << 0);
        assert_eq!(FFX_RADIANCE_CACHE_DISPATCH_TRAINING, 1 << 1);
        assert_eq!(FFX_RADIANCE_CACHE_CLEAR_INFERENCE_COUNTER, 1 << 2);
        assert_eq!(FFX_RADIANCE_CACHE_CLEAR_TRAINING_COUNTER, 1 << 3);
        assert_eq!(FFX_RADIANCE_CACHE_CLEAR_ALL_COUNTERS, 0b1100);
        assert_eq!(FFX_RADIANCE_CACHE_RESET, 1 << 4);
        assert_eq!(FFX_RADIANCE_CACHE_OVERRIDE_LEARNING_RATE, 1 << 5);
        assert_eq!(FFX_RADIANCE_CACHE_OVERRIDE_WEIGHT_SMOOTHING, 1 << 6);
    }

    #[test]
    fn the_radiance_cache_structs_match_the_sdk_c_layout() {
        // x64 values from `ffx_radiancecache.h` compiled for the 2.4 SDK: a mismatch means the
        // provider reads the wrong bytes for a buffer handle, which is the stride-1 class of bug.
        assert_eq!(size_of::<CreateContextDescRadianceCache>(), 32);
        assert_eq!(offset_of!(CreateContextDescRadianceCache, flags), 16);
        assert_eq!(offset_of!(CreateContextDescRadianceCache, version), 20);
        assert_eq!(
            offset_of!(CreateContextDescRadianceCache, max_inference_sample_count),
            24
        );
        assert_eq!(
            offset_of!(CreateContextDescRadianceCache, max_training_sample_count),
            28
        );
        assert_eq!(size_of::<RadianceCacheOverrides>(), 8);
        // header 16 + commandList 8 + 5 x FfxApiResource 48 + flags 4 + overrides 8 = 276,
        // rounded to the pointer alignment of the embedded resources (8) = 280.
        assert_eq!(size_of::<DispatchDescRadianceCache>(), 280);
        assert_eq!(offset_of!(DispatchDescRadianceCache, command_list), 16);
        assert_eq!(offset_of!(DispatchDescRadianceCache, prediction_inputs), 24);
        assert_eq!(
            offset_of!(DispatchDescRadianceCache, prediction_outputs),
            72
        );
        assert_eq!(offset_of!(DispatchDescRadianceCache, train_inputs), 120);
        assert_eq!(offset_of!(DispatchDescRadianceCache, train_targets), 168);
        assert_eq!(offset_of!(DispatchDescRadianceCache, sample_counters), 216);
        assert_eq!(offset_of!(DispatchDescRadianceCache, flags), 264);
        assert_eq!(offset_of!(DispatchDescRadianceCache, overrides), 268);
    }

    #[test]
    fn the_matrix_helpers_preserve_the_sdk_row_major_convention() {
        let identity = FfxApiMatrix4x4::identity().to_row_major();
        assert_eq!(
            identity,
            [
                1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ]
        );
        let mut values = [0.0f32; 16];
        for (index, value) in values.iter_mut().enumerate() {
            *value = index as f32;
        }
        assert_eq!(
            FfxApiMatrix4x4::from_row_major(&values).to_row_major(),
            values
        );
        assert_eq!(FfxApiMatrix4x4::from_row_major(&values).rows[3].w, 15.0);
    }

    #[test]
    fn depth_aspect_guides_are_recognised_before_ffx_is_called() {
        // D32_FLOAT, D24_UNORM_S8_UINT, D32_FLOAT_S8X24_UINT, D16_UNORM and their typeless parents.
        for format in [19u32, 20, 40, 44, 45, 53, 55] {
            assert!(
                is_depth_aspect_format(format),
                "DXGI {format} is a depth/typeless guide format and must be rejected"
            );
        }
        // R32_FLOAT (the only legal linear-depth guide), R16G16_FLOAT, R16G16B16A16_FLOAT.
        for format in [41u32, 34, 10, 28] {
            assert!(
                !is_depth_aspect_format(format),
                "DXGI {format} is a colour/float guide and must be accepted"
            );
        }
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
