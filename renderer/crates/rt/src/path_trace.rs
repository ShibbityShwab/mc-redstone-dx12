//! Opt-in DXR path tracer: CPU layout/math/budget contracts + one four-signal dispatch.
//!
//! Wired through `redstone-native` (`dx12RtDispatchPathTrace`) and Java only while the opt-in
//! `rt_path_trace=1` route is active; the shipped default (`rt_path_trace=0`) never allocates or
//! dispatches it. It remains a prototype renderer (block-average materials, dynamic entity/particle
//! proxy cubes in the main TLAS, primary dielectric transport plus bounded one-event secondary
//! dielectric transport, shared G-buffer guides for RR).
//! The four-signal output
//! follows AMD RR 1.2.1's albedo-free contract: see `docs/PATH-TRACE-RR-ALBEDO-2026-12-20.md`,
//! the guide pack/unpack helpers below, and `rt_path_trace.hlsl`.
//!
//! * [`PathTracePipeline`](crate::rtpso::PathTracePipeline) owns the RTPSO/root signature/SBT and
//!   the per-ring-set material + light buffers;
//! * [`dispatch`] binds the existing main/water TLASes and the four RGBA16F signal targets;
//! * [`PathTraceConstants`] is the exact 18-float4 cbuffer the HLSL reads;
//! * the `pub` math helpers are the CPU mirror used by tests for Fresnel/GGX/RNG/energy checks.
//!
//! The four outputs map to AMD FidelityFX Ray Regeneration 1.2.1's
//! `FFX_DENOISER_SIGNAL_{DIRECT,INDIRECT}_{DIFFUSE,SPECULAR}` signals. Wiring the four RR
//! dispatches lives in `redstone-ffx::rayregen::dispatch_path_trace`. The raygen also writes
//! the three path-primary RR guide textures (`u7..u9`, see [`rr_guide_normal_texel`] and
//! [`rr_guide_albedo`]); the state handoff selects them in place of the shared raster
//! G-buffer's normal/albedo views and falls back to the raster guides before they exist. A
//! dedicated RGBA16F linear-HDR primary-emission channel (`u10`, see [`primary_emission_texel`])
//! is copied to the Java preview by `dx12RtPathTraceEmissionCopy`; it never enters RR. The
//! specular-albedo guide `u9` carries the full coloured RGB F0 (`sqrt(saturate(F0.rgb))`, see
//! [`rr_guide_specular_f0_texel`]); it is both RR's specular guide and the source of the
//! optional preview copy `dx12RtPathTraceSpecularGuideCopy`.

#![allow(unsafe_code)] // DXR-only COM calls; each unsafe block carries a SAFETY note.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use redstone_diag::{counter, evidence};
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::StrideBytes;
use redstone_gpu::descriptor::DescriptorWriter;
use redstone_gpu::heap::CpuReadableDescriptor;
use redstone_gpu::resource::{
    Buffer, ResourceUse, SrvViewDescription, Texture, UavViewDescription,
};
use redstone_gpu::{Device, GpuError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_DISPATCH_RAYS_DESC, D3D12_GPU_VIRTUAL_ADDRESS_RANGE,
    D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE, ID3D12GraphicsCommandList4,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_BC1_UNORM_SRGB,
    DXGI_FORMAT_BC2_UNORM_SRGB, DXGI_FORMAT_BC3_UNORM_SRGB, DXGI_FORMAT_BC7_UNORM_SRGB,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
};
use windows::core::Interface;

use crate::accel::{AccelScene, HitAttributeBinding};
use crate::dxr::DxrError;
use crate::materials::OpticalClass;
use crate::rtpso::{
    PATH_TRACE_ATLAS_SRV, PATH_TRACE_ATTRIBUTE_COUNT_DWORDS, PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE,
    PATH_TRACE_ATTRIBUTE_RECORD_STRIDE, PATH_TRACE_DESCRIPTORS, PATH_TRACE_EMISSIVE_SRV,
    PATH_TRACE_GUIDE_ALBEDO_UAV, PATH_TRACE_GUIDE_NORMAL_UAV, PATH_TRACE_GUIDE_PRIMARY_UAV,
    PATH_TRACE_LABPBR_FLAG_DWORDS, PATH_TRACE_MAIN_ATTRIBUTE_DATA,
    PATH_TRACE_MAIN_ATTRIBUTE_INSTANCES, PATH_TRACE_MATERIAL_STRIDE, PATH_TRACE_NORMAL_SRV,
    PATH_TRACE_PAYLOAD_BYTES, PATH_TRACE_PRIMARY_EMISSION_UAV, PATH_TRACE_ROOT_ATTRIBUTE_COUNTS,
    PATH_TRACE_ROOT_LABPBR_FLAGS, PATH_TRACE_ROOT_SRVS, PATH_TRACE_ROOT_UAVS,
    PATH_TRACE_ROOT_UNIFORMS, PATH_TRACE_ROOT_WATER_BOUNDS, PATH_TRACE_RR_GUIDE_DIFFUSE_UAV,
    PATH_TRACE_RR_GUIDE_NORMAL_UAV, PATH_TRACE_RR_GUIDE_SPECULAR_UAV, PATH_TRACE_SPECULAR_SRV,
    PATH_TRACE_UAV_BASE, PATH_TRACE_WATER_ATTRIBUTE_DATA, PATH_TRACE_WATER_ATTRIBUTE_INSTANCES,
    PATH_TRACE_WATER_BOUNDS_DWORDS, PathTracePipeline, descriptor_set, heap_slot,
};
use crate::scene::SceneBounds;
use crate::stats::RGBA16F_ORDINAL;

/// Number of RGBA16F output targets (direct/indirect diffuse, direct/indirect specular).
pub const PATH_TRACE_OUTPUTS: usize = 4;
/// Environment selector for the path-trace signal work mode. Unset/`auto` and `nrc` enable the
/// NRC-only fast path only under the safe passthrough conditions below; `full`/`all` keep the
/// previous four-signal shader work; unknown values fail closed to full. The preview is also
/// gated by the Java `DX12_PT_SIGNAL_MODE` constants and the native evidence line.
pub const PATH_TRACE_SIGNAL_MODE_ENV: &str = "DX12_PT_SIGNAL_MODE";
/// Effective work mode of the path-trace raygen for this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTraceSignalMode {
    /// Previous behavior: trace/sample/write all four RR signals and the RR guide trio.
    Full,
    /// NRC-only passthrough fast path: emit raw `IndirectDiffuse`, path-primary guides `u4`/`u5`,
    /// dedicated preview guide `u6` plus legacy guide alphas, and additive emission `u10`; skip
    /// primary NEE, direct buckets, first-lobe-specular continuations, water/glass secondary
    /// transport, `IndirectSpecular` and RR-guide writes.
    NrcOnly,
}

impl PathTraceSignalMode {
    /// True when the raygen should skip work with no NRC/emission consumer.
    pub const fn is_nrc_only(self) -> bool {
        matches!(self, Self::NrcOnly)
    }

    /// Stable short name used by the native evidence line and tests.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::NrcOnly => "nrc-only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignalModeRequest {
    Auto,
    Nrc,
    Full,
}

fn signal_mode_request(value: Option<&str>) -> SignalModeRequest {
    let Some(value) = value else {
        return SignalModeRequest::Auto;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => SignalModeRequest::Auto,
        "nrc" | "nrc-only" | "nrc_only" | "fast" => SignalModeRequest::Nrc,
        "full" | "all" | "off" | "0" | "false" | "no" => SignalModeRequest::Full,
        // Unknown values fail closed to the previous full four-signal behavior.
        _ => SignalModeRequest::Full,
    }
}

fn preview_env_flag(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

/// Conservative debug-env check shared with the Java preview gate: unset/blank/off-like values
/// are off; every other value disables the NRC-only fast path so a diagnostic request never
/// silently loses its inputs. (The debug view parsers themselves still treat unknown values as
/// off, which only makes this gate stricter.)
fn debug_env_requested(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "0" | "off" | "false" | "no") => false,
        Some(_) => true,
    }
}

/// Pure decision function for the path-trace signal work mode.
///
/// NRC-only is eligible only for the default passthrough consumer: guided modulation off,
/// full-primary off, RR-denoised guided buckets not requested (`DX12_PT_RR_ALLOW` unset), no
/// material/emission debug view and no LabPBR raw-sample probe. Any of those consumers keeps
/// the previous full four-signal work. An explicit `full`/`all`/off-like request always keeps
/// full work; `auto` and `nrc` both enable NRC-only only when eligible.
pub fn path_trace_signal_mode_decision(
    request: Option<&str>,
    guided_modulation: bool,
    full_primary: bool,
    rr_allow: bool,
    debug_view: bool,
    labpbr_debug: bool,
) -> PathTraceSignalMode {
    if signal_mode_request(request) == SignalModeRequest::Full {
        return PathTraceSignalMode::Full;
    }
    if guided_modulation || full_primary || rr_allow || debug_view || labpbr_debug {
        return PathTraceSignalMode::Full;
    }
    PathTraceSignalMode::NrcOnly
}

/// Process-cached effective signal mode from the same environment switches the Java preview
/// reads once at class initialization. Native reads it before the path-trace dispatch so the
/// b2 flag and the Java log always describe the same process-wide mode.
pub fn path_trace_signal_mode_from_env() -> PathTraceSignalMode {
    static CACHED: OnceLock<PathTraceSignalMode> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let request = std::env::var(PATH_TRACE_SIGNAL_MODE_ENV).ok();
        let flag = |name: &str| preview_env_flag(std::env::var(name).ok().as_deref());
        let debug_view =
            debug_env_requested(std::env::var("DX12_PT_MATERIAL_DEBUG").ok().as_deref())
                || debug_env_requested(std::env::var("DX12_PT_EMISSION_DEBUG").ok().as_deref());
        let labpbr_debug =
            debug_env_requested(std::env::var("DX12_PT_LABPBR_DEBUG").ok().as_deref());
        path_trace_signal_mode_decision(
            request.as_deref(),
            flag("DX12_PT_GUIDED_MODULATION"),
            flag("DX12_PT_FULL_PRIMARY"),
            flag("DX12_PT_RR_ALLOW"),
            debug_view,
            labpbr_debug,
        )
    })
}
/// Bytes of one `PathTraceConstants` float4.
pub const CONSTANT_FLOAT4_FLOATS: usize = 4;
/// Number of float4 rows in `PathTraceConstants`.
pub const CONSTANT_FLOAT4_ROWS: usize = 18;
/// Total floats/dwords in `PathTraceConstants`.
pub const CONSTANT_FLOATS: usize = CONSTANT_FLOAT4_FLOATS * CONSTANT_FLOAT4_ROWS;
/// Size of `PathTraceConstants` in bytes (288; Java reserves a 512-byte aligned ring slot).
pub const CONSTANT_BYTES: usize = CONSTANT_FLOATS * 4;
/// `RT_PATH_LIGHT_MAX` in the prototype shader.
pub const PATH_TRACE_LIGHT_MAX: usize = 8;
/// Default indirect continuation count used by the CPU budget and `Default` constants.
pub const DEFAULT_MAX_BOUNCES: u32 = 2;
/// Default proxy material albedo (neutral stone-ish grey).
pub const DEFAULT_ALBEDO: [f32; 3] = [0.8, 0.8, 0.8];
/// Default proxy material perceptual roughness.
pub const DEFAULT_ROUGHNESS: f32 = 0.7;
/// Default dielectric F0.
pub const DEFAULT_F0: f32 = 0.04;
/// Default minimum perceptual roughness.
pub const DEFAULT_MIN_ROUGHNESS: f32 = 0.02;
/// Default lower/upper lobe selection probability.
pub const DEFAULT_MIN_P_SPEC: f32 = 0.05;
/// Default upper lobe selection probability.
pub const DEFAULT_MAX_P_SPEC: f32 = 0.95;
/// Default firefly/throughput clamp.
pub const DEFAULT_FIREFLY_CLAMP: f32 = 64.0;
/// Number of half-float codes (the zero word plus the normal exponent 1..30, both signs) used
/// by the primary guide side channel in the direct-signal alpha. Mirrors
/// `RT_PATH_GUIDE_CODE_COUNT` in
/// `rt_path_trace.hlsl` and `GUIDE_CODE_COUNT` in `Dx12PathTracePass.COMPOSITE_PS`.
pub const PRIMARY_GUIDE_CODE_COUNT: u32 = 61_440;
/// Codes per sign: 30 exponents x 1024 mantissas.
pub const PRIMARY_GUIDE_HALF_CODES: u32 = 30_720;
/// Reserved payload meaning "primary sky / uncovered" (both direct alphas are 0).
pub const PRIMARY_GUIDE_SKY_PAYLOAD: u32 = 0;
/// Linear-HDR clamp of the additive primary-emission channel (`u10`), mirroring
/// `RT_PATH_PRIMARY_EMISSION_MAX` in `rt_path_trace.hlsl`.
pub const PRIMARY_EMISSION_MAX: f32 = 64.0;
/// LabPBR/proxy emission multiplier (the shader's `emissiveCode / 255 * 4` contract).
pub const PRIMARY_EMISSION_SCALE: f32 = 4.0;

/// CPU mirror of the shader's primary emission source: `saturate(albedo) * emissive * 4`,
/// clamped to the additive channel's HDR ceiling. Terrain passes the resolved LabPBR scalar
/// (`emissiveCode/255` for block averages, the `_s` alpha for sidecars); proxy cubes pass their
/// face emission value. The same expression feeds both the primary RR-independent channel and
/// later-bounce radiance, so no mode needs its own emission formula.
#[must_use]
pub fn primary_emission_rgb(albedo: [f32; 3], emissive: f32) -> [f32; 3] {
    albedo.map(|channel| {
        (channel.clamp(0.0, 1.0) * emissive.max(0.0) * PRIMARY_EMISSION_SCALE)
            .clamp(0.0, PRIMARY_EMISSION_MAX)
    })
}

/// Clamp an already-computed linear-HDR emission value to the finite non-negative channel range.
/// Non-finite inputs become zero so one bad proxy record cannot poison the additive preview.
#[must_use]
pub fn clamp_primary_emission(emission: [f32; 3]) -> [f32; 3] {
    emission.map(|channel| {
        if channel.is_finite() {
            channel.clamp(0.0, PRIMARY_EMISSION_MAX)
        } else {
            0.0
        }
    })
}

/// CPU mirror of the `u10` RGBA16F texel: RGB = clamped linear-HDR primary emission,
/// A = 1 on a covered primary hit (including non-emissive surfaces and dielectric entries).
/// The sky writes the all-zero sentinel instead.
#[must_use]
pub fn primary_emission_texel(emission: [f32; 3]) -> [f32; 4] {
    let clamped = clamp_primary_emission(emission);
    [clamped[0], clamped[1], clamped[2], 1.0]
}

/// Full-primary preview additive step: reconstructed linear-HDR radiance plus the primary
/// emission channel, before the dedicated exposure -> ACES -> sRGB transfer. Zero emission
/// leaves every reconstructed value unchanged.
#[must_use]
pub fn full_primary_add_emission(radiance: [f32; 3], emission: [f32; 3]) -> [f32; 3] {
    let clamped = clamp_primary_emission(emission);
    [
        radiance[0].max(0.0) + clamped[0],
        radiance[1].max(0.0) + clamped[1],
        radiance[2].max(0.0) + clamped[2],
    ]
}

/// Narkowicz ACES fit used by the guided preview's emission contribution and the full-primary
/// display transfer (identical constants in `Dx12PathTracePass`).
#[must_use]
pub fn aces_fitted(value: f32) -> f32 {
    let x = value.max(0.0);
    if !x.is_finite() {
        return 1.0;
    }
    ((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0)
}

/// Guided preview additive step: the display-linear carrier result plus an ACES-fitted
/// emission contribution. The guided target is display-referred, so emission is exposed and
/// tone-mapped on its own before being added, then the existing sRGB encode runs once. Zero
/// emission preserves the carrier byte-for-byte at the source-formula level.
#[must_use]
pub fn guided_display_add_emission(display_linear: [f32; 3], emission: [f32; 3]) -> [f32; 3] {
    let clamped = clamp_primary_emission(emission);
    [
        display_linear[0].max(0.0) + aces_fitted(clamped[0]),
        display_linear[1].max(0.0) + aces_fitted(clamped[1]),
        display_linear[2].max(0.0) + aces_fitted(clamped[2]),
    ]
}

/// CPU mirror of the HLSL `PathPayload` byte layout (`rt_path_trace.hlsl`), pinned against
/// [`PATH_TRACE_PAYLOAD_BYTES`] and the 32-byte DXR payload limit by unit tests.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PathPayloadLayout {
    /// `InstanceID() + 1`; zero means no hit (surface ray) or an unblocked/occluded shadow test.
    pub instance_plus_one: u32,
    /// DXR `PrimitiveIndex()` within the hit instance's section geometry.
    pub primitive_index: u32,
    /// DXR `BuiltInTriangleIntersectionAttributes.barycentrics` (`b1, b2`).
    pub barycentrics: [f32; 2],
    /// `RayTCurrent()`.
    pub t: f32,
    /// World-space screen-pixel footprint at the ray origin for `CutoutAnyHit`; a negative
    /// value marks a primary camera ray (AnyHit uses only the ray-cone growth term).
    pub atlas_footprint: f32,
}

const _: () = assert!(
    std::mem::size_of::<PathPayloadLayout>() == PATH_TRACE_PAYLOAD_BYTES as usize,
    "PathPayloadLayout must mirror PATH_TRACE_PAYLOAD_BYTES"
);

/// The first-bounce reflectance the path shader removed from the four RR signals.
///
/// `diffuse_albedo = BaseColor * (1 - metalness)`; `specular_f0` is the scalar specular
/// reflectance of the current primary BRDF (the shader's `f0.x`, including the water/glass
/// Fresnel split `F`). Re-applying it once after RR reconstructs the full radiance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrimaryGuide {
    pub diffuse_albedo: [f32; 3],
    pub specular_f0: f32,
}

/// Map a guide code (0..`PRIMARY_GUIDE_CODE_COUNT`) to a normal IEEE binary16 bit pattern
/// (exponent 1..30) or the zero word for code 0. Exponent 0/denormals and 31/NaN-Inf are
/// never produced.
#[must_use]
pub fn guide_word_from_code(code: u32) -> u16 {
    assert!(code < PRIMARY_GUIDE_CODE_COUNT, "guide code out of range");
    if code == 0 {
        return 0;
    }
    let c = code - 1;
    let sign = if c >= PRIMARY_GUIDE_HALF_CODES {
        0x8000u16
    } else {
        0u16
    };
    let r = c - if sign != 0 {
        PRIMARY_GUIDE_HALF_CODES
    } else {
        0
    };
    let exponent = (r >> 10) + 1;
    let mantissa = r & 1023;
    sign | ((exponent as u16) << 10) | (mantissa as u16)
}

/// Inverse of [`guide_word_from_code`].
#[must_use]
pub fn guide_code_from_word(word: u16) -> u32 {
    if word == 0 {
        return 0;
    }
    let sign = word & 0x8000;
    let exponent = u32::from((word >> 10) & 31);
    let mantissa = u32::from(word & 1023);
    debug_assert!(
        (1..=30).contains(&exponent),
        "guide half word must be normal"
    );
    1 + (if sign != 0 {
        PRIMARY_GUIDE_HALF_CODES
    } else {
        0
    }) + ((exponent - 1) << 10)
        + mantissa
}

/// Pack the first-bounce guide exactly like the shader's `PrimaryGuidePayload`:
/// `R8 | G8 << 8 | B8 << 16 | F0_7 << 24`, clamped to at least 1 (0 is the sky sentinel).
#[must_use]
pub fn primary_guide_payload(diffuse_albedo: [f32; 3], specular_f0: f32) -> u32 {
    let q = |v: f32| -> u32 { (v.clamp(0.0, 1.0) * 255.0).round() as u32 };
    let r = q(diffuse_albedo[0]);
    let g = q(diffuse_albedo[1]);
    let b = q(diffuse_albedo[2]);
    let s = (specular_f0.clamp(0.0, 1.0) * 127.0).round() as u32;
    (r | (g << 8) | (b << 16) | (s << 24)).max(1)
}

/// Split a 31-bit guide payload into the `[low, high]` binary16 bit words stored in
/// `DirectDiffuse.a` and `DirectSpecular.a` (via `f16tof32` in the shader).
#[must_use]
pub fn primary_guide_words(payload: u32) -> [u16; 2] {
    assert!(payload <= 0x7FFF_FFFF, "guide payload is 31 bits");
    [
        guide_word_from_code(payload % PRIMARY_GUIDE_CODE_COUNT),
        guide_word_from_code(payload / PRIMARY_GUIDE_CODE_COUNT),
    ]
}

/// The two half words a sky / uncovered pixel writes into the direct alphas (both zero).
#[must_use]
pub fn sky_guide_words() -> [u16; 2] {
    [0, 0]
}

/// Decode the `[low, high]` half words back to the first-bounce guide; `None` is the sky /
/// uncovered sentinel. Mirrors `DecodePrimaryGuide` in `Dx12PathTracePass.COMPOSITE_PS`.
#[must_use]
pub fn primary_guide_from_words(words: [u16; 2]) -> Option<PrimaryGuide> {
    let payload =
        guide_code_from_word(words[1]) * PRIMARY_GUIDE_CODE_COUNT + guide_code_from_word(words[0]);
    if payload == 0 {
        return None;
    }
    Some(PrimaryGuide {
        diffuse_albedo: [
            (payload & 255) as f32 / 255.0,
            ((payload >> 8) & 255) as f32 / 255.0,
            ((payload >> 16) & 255) as f32 / 255.0,
        ],
        specular_f0: ((payload >> 24) & 127) as f32 / 127.0,
    })
}

/// Coverage flag bit (bit 7) of the dedicated RGBA8 guide alpha, mirroring
/// `RT_PATH_GUIDE_COVERED_BIT` in `rt_path_trace.hlsl`.
pub const PRIMARY_GUIDE_COVERED_BIT: u8 = 128;

/// Quantize a first-bounce guide into the dedicated RGBA8_UNORM texel written at `u6`:
/// `rgb` = linear diffuse albedo, `a = 128 | round(saturate(F0) * 127)`. A covered hit always
/// has bit 7 set, so it can never collide with the all-zero sky/uncovered sentinel. Mirrors
/// `PrimaryGuideDedicated` in `rt_path_trace.hlsl` and the `DecodeDedicatedGuide` inverse in
/// the Java preview shaders.
#[must_use]
pub fn primary_guide_texel(diffuse_albedo: [f32; 3], specular_f0: f32) -> [u8; 4] {
    let q = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    let s = (specular_f0.clamp(0.0, 1.0) * 127.0).round() as u8;
    [
        q(diffuse_albedo[0]),
        q(diffuse_albedo[1]),
        q(diffuse_albedo[2]),
        PRIMARY_GUIDE_COVERED_BIT | s,
    ]
}

/// Decode a dedicated RGBA8 guide texel; `None` is the sky/uncovered sentinel (bit 7 clear).
/// Mirrors `DecodeDedicatedGuide` in `Dx12PathTracePass`'s shaders.
#[must_use]
pub fn primary_guide_from_texel(texel: [u8; 4]) -> Option<PrimaryGuide> {
    if texel[3] & PRIMARY_GUIDE_COVERED_BIT == 0 {
        return None;
    }
    Some(PrimaryGuide {
        diffuse_albedo: [
            f32::from(texel[0]) / 255.0,
            f32::from(texel[1]) / 255.0,
            f32::from(texel[2]) / 255.0,
        ],
        specular_f0: f32::from(texel[3] & 127) / 127.0,
    })
}

/// AMD RR normalised material type for opaque/proxy primary hits.
pub const RR_GUIDE_MATERIAL_OPAQUE: f32 = 0.0;
/// AMD RR normalised material type for foliage/cutout primary hits (`id / 3`).
pub const RR_GUIDE_MATERIAL_FOLIAGE: f32 = 1.0 / 3.0;
/// AMD RR normalised material type for water/glass/ice primary hits (`id / 3`).
pub const RR_GUIDE_MATERIAL_WATER: f32 = 2.0 / 3.0;
/// Neutral sky specular guide value matching `rt_gbuffer.hlsl`: `0.04 * (1 - 0.5 * 1)`.
pub const RR_GUIDE_SKY_SPECULAR_F0: f32 = 0.02;

/// CPU mirror of `RRGuideOctEncode` in `rt_path_trace.hlsl` (AMD `denoising.md` 5.3.1).
/// Encodes a unit-ish normal into the RR guide's `[0,1]` RG octahedral layout.
#[must_use]
pub fn rr_guide_octa_encode(normal: [f32; 3]) -> [f32; 2] {
    let divisor = (normal[0].abs() + normal[1].abs() + normal[2].abs()).max(1e-8);
    let n = [
        normal[0] / divisor,
        normal[1] / divisor,
        normal[2] / divisor,
    ];
    let sign_not_zero = |value: f32| if value >= 0.0 { 1.0 } else { -1.0 };
    let encoded = if n[2] >= 0.0 {
        [n[0], n[1]]
    } else {
        [
            (1.0 - n[1].abs()) * sign_not_zero(n[0]),
            (1.0 - n[0].abs()) * sign_not_zero(n[1]),
        ]
    };
    [encoded[0] * 0.5 + 0.5, encoded[1] * 0.5 + 0.5]
}

/// CPU mirror of `RRGuideNormal` (`u7`): `[octa_u, octa_v, saturate(roughness),
/// saturate(material_type)]`. The material type is the RR normalised encoding
/// ([`RR_GUIDE_MATERIAL_OPAQUE`], [`RR_GUIDE_MATERIAL_FOLIAGE`], [`RR_GUIDE_MATERIAL_WATER`]).
#[must_use]
pub fn rr_guide_normal_texel(normal: [f32; 3], roughness: f32, material_type: f32) -> [f32; 4] {
    let octa = rr_guide_octa_encode(normal);
    [
        octa[0],
        octa[1],
        roughness.clamp(0.0, 1.0),
        material_type.clamp(0.0, 1.0),
    ]
}

/// CPU mirror of `RRGuideAlbedo` (`u8`/`u9`): default FFX sqrt encoding of linear RGB albedo.
/// The shader writes the full resolved primary F0 per channel for the `u9` specular guide.
#[must_use]
pub fn rr_guide_albedo(linear_albedo: [f32; 3]) -> [f32; 3] {
    linear_albedo.map(|value| value.clamp(0.0, 1.0).sqrt())
}

/// CPU mirror of the `u9` full-RGB specular F0 guide texel written by `OutRRGuideSpecular`:
/// `[sqrt(saturate(F0.r)), sqrt(saturate(F0.g)), sqrt(saturate(F0.b)), 1.0]`. LabPBR metal F0
/// is the block albedo tint (`LoadMaterial`/`ApplyLabPbrTextures` lerp toward `albedo`), so the
/// sqrt transfer preserves e.g. gold `[1.0, 0.77, 0.34]` and copper `[0.95, 0.64, 0.54]`.
#[must_use]
pub fn rr_guide_specular_f0_texel(specular_f0: [f32; 3]) -> [f32; 4] {
    let s = rr_guide_albedo(specular_f0);
    [s[0], s[1], s[2], 1.0]
}

/// Inverse of [`rr_guide_specular_f0_texel`], the CPU mirror of the Java `DecodeSpecularGuide`
/// (`float3 s = saturate(guide.rgb); return s * s;`). `None` for a non-finite / negative texel
/// (an unwritten or corrupted guide), so callers can fall back to the scalar `u6` F0.
#[must_use]
pub fn rr_guide_specular_f0_from_texel(texel: [f32; 4]) -> Option<[f32; 3]> {
    let mut out = [0.0f32; 3];
    for (channel, value) in out.iter_mut().zip(texel[..3].iter()) {
        if !value.is_finite() {
            return None;
        }
        let s = value.clamp(0.0, 1.0);
        *channel = s * s;
    }
    Some(out)
}

/// The neutral sky texels written to `u7..u9`, identical to the shared G-buffer's sky guide.
#[must_use]
pub fn rr_guide_sky_texels() -> ([f32; 4], [f32; 4], [f32; 4]) {
    let normals = rr_guide_normal_texel([0.0, 1.0, 0.0], 1.0, RR_GUIDE_MATERIAL_OPAQUE);
    let diffuse = [1.0, 1.0, 1.0, 1.0];
    let specular = rr_guide_albedo([
        RR_GUIDE_SKY_SPECULAR_F0,
        RR_GUIDE_SKY_SPECULAR_F0,
        RR_GUIDE_SKY_SPECULAR_F0,
    ]);
    (
        normals,
        diffuse,
        [specular[0], specular[1], specular[2], 1.0],
    )
}

static DISPATCH_COUNT: AtomicU64 = AtomicU64::new(0);
static FIRST_LOGGED: AtomicBool = AtomicBool::new(false);

/// The 288-byte cbuffer at `b0` of `rt_path_trace.hlsl`.
///
/// Each field is one `float4`; the field order is the cbuffer declaration order. The test
/// `constants_field_names_match_the_hlsl_contract` reads the shader source and checks every name.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathTraceConstants {
    /// `xy` = render size in pixels, `zw` = `1 / size`.
    pub viewport: [f32; 4],
    /// World-space camera position; `w` = 1.
    pub camera_pos: [f32; 4],
    /// Normalised camera right; `w` = tangent of half the horizontal FOV.
    pub camera_right: [f32; 4],
    /// Normalised camera up; `w` = tangent of half the vertical FOV.
    pub camera_up: [f32; 4],
    /// Normalised camera forward; `w` = frame index used to decorrelate path RNG.
    pub camera_forward: [f32; 4],
    /// Direction toward the sun; `w` = relative sun strength.
    pub sun_direction: [f32; 4],
    /// Sun radiance RGB; `w` = cosine of the sun-cone half-angle.
    pub sun_color: [f32; 4],
    /// Zenith sky RGB; `w` = strength.
    pub sky_zenith: [f32; 4],
    /// Horizon sky RGB; `w` = strength.
    pub sky_horizon: [f32; 4],
    /// `x` = max indirect continuations, `y` = ray tMax, `z` = firefly clamp, `w` = seed salt.
    pub path_params: [f32; 4],
    /// Default proxy albedo RGB; `w` = default perceptual roughness.
    pub surface_defaults: [f32; 4],
    /// `x` = dielectric F0, `y` = min roughness, `z`/`w` = pSpec clamp.
    pub surface_params: [f32; 4],
    /// `x` = material rows in the proxy buffer, `y` = block-light count, `zw` reserved.
    pub counts: [f32; 4],
    /// `x` = grid cells per axis, `y` = cell size in blocks, `z` = cell cap, `w` = index base.
    pub light_params: [f32; 4],
    /// Full jittered/bobbed inverse(view-proj), column-major rows, so primary rays match
    /// raster capture MVs and RR jitter exactly on every frame.
    pub camera_inv_view_proj: [[f32; 4]; 4],
}

impl Default for PathTraceConstants {
    fn default() -> Self {
        Self {
            viewport: [1.0, 1.0, 1.0, 1.0],
            camera_pos: [0.0, 0.0, 0.0, 1.0],
            camera_right: [1.0, 0.0, 0.0, 1.0],
            camera_up: [0.0, 1.0, 0.0, 1.0],
            camera_forward: [0.0, 0.0, 1.0, 0.0],
            sun_direction: [0.5, 0.8, 0.2, 1.0],
            sun_color: [1.0, 0.95, 0.85, 0.9999],
            sky_zenith: [0.15, 0.25, 0.45, 1.0],
            sky_horizon: [0.50, 0.60, 0.70, 1.0],
            path_params: [
                DEFAULT_MAX_BOUNCES as f32,
                128.0,
                DEFAULT_FIREFLY_CLAMP,
                0.0,
            ],
            surface_defaults: [
                DEFAULT_ALBEDO[0],
                DEFAULT_ALBEDO[1],
                DEFAULT_ALBEDO[2],
                DEFAULT_ROUGHNESS,
            ],
            surface_params: [
                DEFAULT_F0,
                DEFAULT_MIN_ROUGHNESS,
                DEFAULT_MIN_P_SPEC,
                DEFAULT_MAX_P_SPEC,
            ],
            counts: [0.0, 0.0, 0.0, 0.0],
            light_params: [16.0, 8.0, 24.0, 4096.0],
            camera_inv_view_proj: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        }
    }
}

impl PathTraceConstants {
    /// Row-major float view in cbuffer order.
    pub fn to_floats(&self) -> [f32; CONSTANT_FLOATS] {
        let rows = [
            self.viewport,
            self.camera_pos,
            self.camera_right,
            self.camera_up,
            self.camera_forward,
            self.sun_direction,
            self.sun_color,
            self.sky_zenith,
            self.sky_horizon,
            self.path_params,
            self.surface_defaults,
            self.surface_params,
            self.counts,
            self.light_params,
            self.camera_inv_view_proj[0],
            self.camera_inv_view_proj[1],
            self.camera_inv_view_proj[2],
            self.camera_inv_view_proj[3],
        ];
        let mut out = [0.0f32; CONSTANT_FLOATS];
        for (row, values) in rows.iter().enumerate() {
            out[row * 4..row * 4 + 4].copy_from_slice(values);
        }
        out
    }

    /// Little-endian cbuffer bytes ready for an upload buffer / root CBV.
    pub fn to_bytes(&self) -> [u8; CONSTANT_BYTES] {
        let mut out = [0u8; CONSTANT_BYTES];
        for (slot, value) in self.to_floats().iter().enumerate() {
            out[slot * 4..slot * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        out
    }

    /// Set the render size and its reciprocals.
    pub fn set_viewport(&mut self, width: u32, height: u32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        self.viewport = [w, h, 1.0 / w, 1.0 / h];
    }

    /// Set the proxy-material and block-light counts the shader will see.
    pub fn set_counts(&mut self, materials: u32, lights: u32) {
        self.counts[0] = materials as f32;
        self.counts[1] = lights as f32;
    }

    /// Build the clip(z=1)->world matrix for a camera at `camera_pos` with orthonormal basis and
    /// half-FOV tangents. Equivalent to `inverse(viewProj)` for ray directions; useful to CPU/GPU
    /// tests whose cameras are synthetic. Rows are HLSL cbuffer columns (column-major).
    pub fn set_camera_basis_inverse(
        &mut self,
        right: [f32; 3],
        up: [f32; 3],
        forward: [f32; 3],
        tan_half_x: f32,
        tan_half_y: f32,
    ) {
        let p = self.camera_pos;
        self.camera_inv_view_proj = [
            [
                right[0] * tan_half_x,
                right[1] * tan_half_x,
                right[2] * tan_half_x,
                0.0,
            ],
            [
                up[0] * tan_half_y,
                up[1] * tan_half_y,
                up[2] * tan_half_y,
                0.0,
            ],
            [0.0, 0.0, 0.0, 0.0],
            [p[0] + forward[0], p[1] + forward[1], p[2] + forward[2], 1.0],
        ];
    }
}

/// The four output targets. They must be render-resolution RGBA16F textures.
#[derive(Clone, Copy)]
pub struct PathTraceTargets<'a> {
    /// `u0`: direct diffuse radiance (sun + block-light NEE at the primary hit).
    pub direct_diffuse: &'a Texture,
    /// `u1`: indirect diffuse radiance (paths whose first continuation lobe is diffuse).
    pub indirect_diffuse: &'a Texture,
    /// `u2`: direct specular radiance (GGX NEE at the primary hit).
    pub direct_specular: &'a Texture,
    /// `u3`: indirect specular radiance (paths whose first continuation lobe is specular).
    pub indirect_specular: &'a Texture,
}

impl<'a> PathTraceTargets<'a> {
    /// Outputs in `u0..u3` bind order.
    pub fn all(&self) -> [&'a Texture; PATH_TRACE_OUTPUTS] {
        [
            self.direct_diffuse,
            self.indirect_diffuse,
            self.direct_specular,
            self.indirect_specular,
        ]
    }
}

/// Optional Minecraft block-atlas SRV for the path-trace dispatch (`t11`).
///
/// The descriptor is copied from a CPU-readable mirror into the pipeline's own shader-visible
/// descriptor set at `PATH_TRACE_ATLAS_SRV`; the pipeline never owns the atlas texture. The
/// Java adapter passes `Dx12GpuTextureView.handle()` (`Dx12Object*`, not a raw descriptor
/// pointer) to `dx12RtPathTraceSetAtlasSrv`; the native bridge resolves that handle to a
/// persistent texture view and hands its `copy_source()` here. When the view disappears the
/// handle resolves to `None` and the shader keeps the block-average material fallback.
#[derive(Clone, Copy)]
pub struct PathTraceAtlasSrv {
    /// CPU-readable descriptor in the session view heap's mirror (never the shader-visible heap).
    pub descriptor: CpuReadableDescriptor,
    /// True when the SRV format performs sRGB -> linear conversion on read, so the shader must
    /// NOT apply the manual sRGB EOTF a second time.
    pub hardware_linear: bool,
}

impl PathTraceAtlasSrv {
    /// Build the atlas binding, recording whether the DXGI view format linearizes on read.
    pub fn new(descriptor: CpuReadableDescriptor, format: DXGI_FORMAT) -> Self {
        Self {
            descriptor,
            hardware_linear: format_is_srgb(format),
        }
    }
}

/// Whether a DXGI view format converts sRGB texels to linear on read.
///
/// `GpuFormat` (the RenderPearl surface used by `Dx12GpuTexture`) has no sRGB variants, so the
/// stitched block atlas is currently `R8G8B8A8_UNORM`: the texels stay sRGB-encoded and the
/// shader applies the manual EOTF. A future sRGB view format still works through the root
/// constant flag and skips the manual decode.
pub fn format_is_srgb(format: DXGI_FORMAT) -> bool {
    matches!(
        format,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
            | DXGI_FORMAT_BC1_UNORM_SRGB
            | DXGI_FORMAT_BC2_UNORM_SRGB
            | DXGI_FORMAT_BC3_UNORM_SRGB
            | DXGI_FORMAT_BC7_UNORM_SRGB
    )
}

/// CPU mirror of the shader's Minecraft atlas UV -> mip-0 texel mapping.
///
/// Minecraft's baked-quad UVs have a top-left origin with +v pointing down the sprite; D3D12
/// texture row 0 is the top row and `Load` uses `(x, y)` with the same row order, so there is
/// NO V flip. UVs are clamped to the atlas, then scaled by the atlas dimensions and floored to
/// the containing texel. This nearest-texel helper is the CPU reference for the old mip-0
/// lookup; the shader samples with the filtered trilinear path below.
pub fn atlas_texel_coord(uv: [f32; 2], width: u32, height: u32) -> Option<(u32, u32)> {
    if width == 0 || height == 0 || !uv[0].is_finite() || !uv[1].is_finite() {
        return None;
    }
    let u = uv[0].clamp(0.0, 1.0);
    let v = uv[1].clamp(0.0, 1.0);
    let x = (u * width as f32).floor().min((width - 1) as f32) as u32;
    let y = (v * height as f32).floor().min((height - 1) as f32) as u32;
    Some((x, y))
}

/// Minecraft's stitched block atlas density assumed by the screen-space footprint estimate:
/// 16 mip-0 texels per world-unit block face (mirrors `RT_PATH_ATLAS_TEXELS_PER_BLOCK`).
pub const ATLAS_TEXELS_PER_BLOCK: f32 = 16.0;

/// CPU mirror of the shader's `AtlasClampUv`: any NaN component selects `(0, 0)`, otherwise
/// clamp to `[0, 1]` (no wrap, `+/-Inf` clamps to the corresponding edge).
pub fn atlas_clamp_uv(uv: [f32; 2]) -> [f32; 2] {
    if uv[0].is_nan() || uv[1].is_nan() {
        return [0.0, 0.0];
    }
    [uv[0].clamp(0.0, 1.0), uv[1].clamp(0.0, 1.0)]
}

/// CPU mirror of `AtlasMipDimensions`: `max(1, floor(size / 2^mip))` per axis.
pub fn atlas_mip_dimensions(width: u32, height: u32, mip: u32) -> (u32, u32) {
    (
        width.checked_shr(mip).unwrap_or(0).max(1),
        height.checked_shr(mip).unwrap_or(0).max(1),
    )
}

/// CPU mirror of `AtlasMipLodFromDerivatives`: the D3D Tex2D LOD formula
/// `rho = max(length(duv_dx * size), length(duv_dy * size))`, `lod = log2(max(rho, 1))`,
/// clamped to `[0, mip_count - 1]`. Zero or NaN `rho` selects mip 0; `+Inf` selects the
/// last mip.
pub fn atlas_mip_lod_from_derivatives(
    duv_dx: [f32; 2],
    duv_dy: [f32; 2],
    width: u32,
    height: u32,
    mip_count: u32,
) -> f32 {
    if width == 0 || height == 0 || mip_count == 0 {
        return 0.0;
    }
    let length = |d: [f32; 2]| {
        let x = d[0] * width as f32;
        let y = d[1] * height as f32;
        (x * x + y * y).sqrt()
    };
    let rho = length(duv_dx).max(length(duv_dy));
    let max_lod = (mip_count - 1) as f32;
    if !(rho > 0.0) {
        return 0.0;
    }
    if rho.is_infinite() {
        return max_lod;
    }
    rho.log2().clamp(0.0, max_lod)
}

/// CPU mirror of `AtlasMipLodFromFootprint`: convert an isotropic world-space pixel footprint
/// at the hit into an estimated normalized-UV screen derivative using the 16-texels-per-block
/// Minecraft density, then apply the D3D LOD formula. Zero/negative/NaN -> mip 0; `+Inf` ->
/// the last mip.
pub fn atlas_mip_lod_from_footprint(
    world_footprint: f32,
    width: u32,
    height: u32,
    mip_count: u32,
) -> f32 {
    if width == 0 || height == 0 || mip_count == 0 || !(world_footprint > 0.0) {
        return 0.0;
    }
    let texel_footprint = world_footprint * ATLAS_TEXELS_PER_BLOCK;
    atlas_mip_lod_from_derivatives(
        [texel_footprint / width as f32, 0.0],
        [0.0, 0.0],
        width,
        height,
        mip_count,
    )
}

/// Four clamped bilinear taps and their weights for one mip level, mirroring `AtlasBilinear`.
///
/// Order is `(x0,y0), (x0+1,y0), (x0,y0+1), (x0+1,y0+1)`, i.e. top-left, top-right,
/// bottom-left, bottom-right. Tap indices are clamped to `[0, mipSize - 1]` (clamp
/// addressing, never wrap); top-left origin with `+v` down, so no V flip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtlasBilinearTaps {
    pub texels: [(u32, u32); 4],
    pub weights: [f32; 4],
}

/// CPU mirror of the four-tap bilinear filter in `AtlasBilinear` at one mip level. Returns
/// `None` only when the atlas has zero width/height.
pub fn atlas_bilinear_taps(
    uv: [f32; 2],
    width: u32,
    height: u32,
    mip: u32,
) -> Option<AtlasBilinearTaps> {
    if width == 0 || height == 0 {
        return None;
    }
    let (mip_width, mip_height) = atlas_mip_dimensions(width, height, mip);
    let clamped = atlas_clamp_uv(uv);
    let texel_x = clamped[0] * mip_width as f32 - 0.5;
    let texel_y = clamped[1] * mip_height as f32 - 0.5;
    let base_x = texel_x.floor();
    let base_y = texel_y.floor();
    let fx = texel_x - base_x;
    let fy = texel_y - base_y;
    let x0 = base_x as i64;
    let y0 = base_y as i64;
    let max_x = i64::from(mip_width) - 1;
    let max_y = i64::from(mip_height) - 1;
    let clamp_x = |value: i64| value.clamp(0, max_x) as u32;
    let clamp_y = |value: i64| value.clamp(0, max_y) as u32;
    Some(AtlasBilinearTaps {
        texels: [
            (clamp_x(x0), clamp_y(y0)),
            (clamp_x(x0 + 1), clamp_y(y0)),
            (clamp_x(x0), clamp_y(y0 + 1)),
            (clamp_x(x0 + 1), clamp_y(y0 + 1)),
        ],
        weights: [
            (1.0 - fx) * (1.0 - fy),
            fx * (1.0 - fy),
            (1.0 - fx) * fy,
            fx * fy,
        ],
    })
}

/// CPU mirror of the mip selection and blend factor in `AtlasSampleFiltered`:
/// returns `(mip0, mip1, blend)` with `mip0 = floor(clamped_lod)`, `mip1 = min(mip0 + 1,
/// max_mip)` and `blend = clamped_lod - mip0`. NaN/negative LOD -> mip 0; `+Inf` -> last mip
/// with zero blend.
pub fn atlas_trilinear_weights(lod: f32, mip_count: u32) -> (u32, u32, f32) {
    let max_mip = mip_count.saturating_sub(1);
    if !(lod >= 0.0) {
        // Mirrors `AtlasSampleFiltered`: NaN/negative LOD is sanitized to 0 before selection.
        let mip0 = 0u32;
        let mip1 = (mip0 + 1).min(max_mip);
        return (mip0, mip1, 0.0);
    }
    let clamped_lod = lod.min(max_mip as f32);
    let mip0 = (clamped_lod.floor() as u32).min(max_mip);
    let mip1 = (mip0 + 1).min(max_mip);
    let blend = if mip1 == mip0 {
        0.0
    } else {
        (clamped_lod - mip0 as f32).max(0.0)
    };
    (mip0, mip1, blend)
}

/// World-space footprint across one pixel of a ray differential `ddirection` for the ray
/// direction `direction` hitting a plane of normal `normal` at distance `t`. Mirrors
/// `AtlasTangentFootprint`: `dP = t * (dD - D * (N.dD)/(N.D))`, denominator clamped to
/// `0.05` away from zero for grazing rays.
pub fn atlas_tangent_footprint(
    direction: [f32; 3],
    ddirection: [f32; 3],
    normal: [f32; 3],
    t: f32,
) -> f32 {
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let ndd = dot(normal, direction);
    let nd_delta = dot(normal, ddirection);
    let denom = if ndd.abs() < 0.05 {
        if ndd >= 0.0 { 0.05 } else { -0.05 }
    } else {
        ndd
    };
    let mut dp = [0.0f32; 3];
    for axis in 0..3 {
        dp[axis] = t * (ddirection[axis] - direction[axis] * (nd_delta / denom));
    }
    (dp[0] * dp[0] + dp[1] * dp[1] + dp[2] * dp[2]).sqrt()
}

/// CPU mirror of `AtlasPrimaryFootprint`: camera ray differentials across one pixel
/// (`CameraRight * 2*tanHalfX/width`, `-CameraUp * 2*tanHalfY/height`) projected onto the
/// surface tangent plane; the larger of the two screen axes is the primary footprint.
pub fn atlas_primary_footprint(
    direction: [f32; 3],
    normal: [f32; 3],
    t: f32,
    camera_right: [f32; 4],
    camera_up: [f32; 4],
    viewport_width: f32,
    viewport_height: f32,
) -> f32 {
    let scale_x = 2.0 * camera_right[3].abs() / viewport_width.max(1.0);
    let scale_y = 2.0 * camera_up[3].abs() / viewport_height.max(1.0);
    let ddx = [
        camera_right[0] * scale_x,
        camera_right[1] * scale_x,
        camera_right[2] * scale_x,
    ];
    let ddy = [
        -camera_up[0] * scale_y,
        -camera_up[1] * scale_y,
        -camera_up[2] * scale_y,
    ];
    atlas_tangent_footprint(direction, ddx, normal, t)
        .max(atlas_tangent_footprint(direction, ddy, normal, t))
}

/// CPU mirror of `AtlasCameraPixelAngle`: the larger angular pixel size on either screen axis.
pub fn atlas_camera_pixel_angle(
    camera_right: [f32; 4],
    camera_up: [f32; 4],
    viewport_width: f32,
    viewport_height: f32,
) -> f32 {
    let angle_x = 2.0 * camera_right[3].abs() / viewport_width.max(1.0);
    let angle_y = 2.0 * camera_up[3].abs() / viewport_height.max(1.0);
    angle_x.max(angle_y)
}

/// CPU mirror of the `CutoutAlphaPasses` footprint: the primary ray-cone growth
/// `max(ray_t, 0) * pixel_angle`, plus the ray-gen origin footprint hint when it is
/// non-negative (secondary/shadow rays).
pub fn atlas_cutout_footprint(footprint_hint: f32, ray_t: f32, pixel_angle: f32) -> f32 {
    let mut footprint = ray_t.max(0.0) * pixel_angle;
    if footprint_hint >= 0.0 {
        footprint += footprint_hint;
    }
    footprint
}

/// CPU mirror of the shader's piecewise sRGB EOTF (`AtlasSrgbToLinear` in `rt_path_trace.hlsl`).
pub fn atlas_srgb_to_linear(component: f32) -> f32 {
    let c = component.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// CPU mirror of the shader's sampled-atlas diffuse albedo: linear RGB times the per-face tint.
pub fn atlas_albedo(texel_rgb: [f32; 3], tint: [f32; 3], hardware_linear: bool) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    for channel in 0..3 {
        let sampled = texel_rgb[channel].clamp(0.0, 1.0);
        let linear = if hardware_linear {
            sampled
        } else {
            atlas_srgb_to_linear(sampled)
        };
        out[channel] = (linear * tint[channel].clamp(0.0, 1.0)).clamp(0.0, 1.0);
    }
    out
}

/// CPU mirror of the shader's CUTOUT alpha cutoff (`RT_PATH_CUTOUT_ALPHA_CUTOFF`): Minecraft
/// 26.4's CUTOUT alpha test uses 0.5. Alpha equal to the cutoff is opaque (inclusive).
pub const CUTOUT_ALPHA_CUTOFF: f32 = 0.5;

/// Whether an atlas alpha value survives the CUTOUT alpha test (`alpha >= 0.5`).
///
/// Mirrors `CutoutAlphaPasses` in `rt_path_trace.hlsl` after `saturate`: NaN fails the comparison
/// and is discarded, exactly like an HLSL `>=` comparison with NaN.
pub fn cutout_alpha_passes(alpha: f32) -> bool {
    alpha.clamp(0.0, 1.0) >= CUTOUT_ALPHA_CUTOFF
}

/// Whether an RGBA8_UNORM atlas alpha byte (`0..=255`) survives the CUTOUT alpha test.
pub fn cutout_alpha_byte_passes(alpha: u8) -> bool {
    cutout_alpha_passes(f32::from(alpha) / 255.0)
}

/// CPU mirror of the shader's LabPBR `_s` red-channel decode: perceptual smoothness byte ->
/// linear roughness `(1 - smoothness)^2`, clamped to the shader's `[0.04, 1]` range.
pub fn labpbr_roughness_from_smoothness(smoothness: u8) -> f32 {
    let s = f32::from(smoothness) / 255.0;
    ((1.0 - s) * (1.0 - s)).clamp(0.04, 1.0)
}

/// CPU mirror of the shader's LabPBR `_s` green-channel decode: dielectric F0 (0..8%) for bytes
/// 0..=229, or `(1.0, true)` for the predefined/custom metal range 230..=255 (F0 = albedo).
pub fn labpbr_specular_green(green: u8) -> (f32, bool) {
    if green < 230 {
        ((f32::from(green) / 255.0 * 0.08).clamp(0.0, 1.0), false)
    } else {
        (1.0, true)
    }
}

/// CPU mirror of the shader's LabPBR `_s` alpha decode: emissive 0..254 scaled linearly, and
/// 255 = the ignored/no-emission sentinel.
pub fn labpbr_emissive(alpha: u8) -> f32 {
    if alpha == 255 {
        0.0
    } else {
        f32::from(alpha) / 255.0
    }
}

/// CPU mirror of the shader's LabPBR `_s` blue decode: 0..=64 = porosity (0..1), 65..=255 =
/// subsurface scattering (0..1). Returns `(porosity, sss)`.
pub fn labpbr_blue(blue: u8) -> (f32, f32) {
    if blue <= 64 {
        (f32::from(blue) / 64.0, 0.0)
    } else {
        (0.0, f32::from(blue - 65) / 190.0)
    }
}

/// CPU mirror of the shader's Minecraft default-cube-face LabPBR tangent frame.
///
/// Returns `(T, B)` in world space where `T` follows Minecraft's +u texture axis and `B` follows
/// its +v (down) axis for DirectX Y-down normal maps, so `T x B = -N` for all six axis-aligned
/// faces. The old `abs(N)` frame matched only UP and inverted B on DOWN/NORTH/SOUTH/WEST/EAST and
/// T on NORTH/EAST. For tilted normals the selected world axis is projected into the shading plane
/// exactly like `LabPbrFaceUVTangentBasis` in `rt_path_trace.hlsl`.
pub fn labpbr_default_face_tangent_basis(n: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let n = normalize(n);
    let an = [n[0].abs(), n[1].abs(), n[2].abs()];
    let (t0, b0) = if an[1] >= an[0] && an[1] >= an[2] {
        (
            [1.0, 0.0, 0.0],
            if n[1] < 0.0 {
                [0.0, 0.0, -1.0]
            } else {
                [0.0, 0.0, 1.0]
            },
        )
    } else if an[0] >= an[2] {
        (
            if n[0] < 0.0 {
                [0.0, 0.0, 1.0]
            } else {
                [0.0, 0.0, -1.0]
            },
            [0.0, -1.0, 0.0],
        )
    } else {
        (
            if n[2] < 0.0 {
                [-1.0, 0.0, 0.0]
            } else {
                [1.0, 0.0, 0.0]
            },
            [0.0, -1.0, 0.0],
        )
    };
    let t = {
        let v = t0;
        let d = dot(n, v);
        normalize([v[0] - n[0] * d, v[1] - n[1] * d, v[2] - n[2] * d])
    };
    let b_perp = {
        let d = dot(n, b0);
        [b0[0] - n[0] * d, b0[1] - n[1] * d, b0[2] - n[2] * d]
    };
    let dt = dot(t, b_perp);
    let b = normalize([
        b_perp[0] - t[0] * dt,
        b_perp[1] - t[1] * dt,
        b_perp[2] - t[2] * dt,
    ]);
    (t, b)
}

/// CPU mirror of the RedstonePBR 1.1.0 porosity roughness nudge in `ApplyLabPbrTextures`:
/// `saturate(roughness + 0.08 * porosity * (1 - roughness))`. Both inputs are clamped to
/// `[0, 1]`; `porosity == 0` is an exact no-op and porosity never decreases roughness.
#[must_use]
pub fn labpbr_porosity_roughness(roughness: f32, porosity: f32) -> f32 {
    let r = roughness.clamp(0.0, 1.0);
    let p = porosity.clamp(0.0, 1.0);
    (r + 0.08 * p * (1.0 - r)).clamp(0.0, 1.0)
}

/// CPU mirror of the height-gated LabPBR material AO term:
/// `saturate(ao + 0.10 * height * (1.0 - ao))`. `ao` and `height` are clamped to `[0, 1]`;
/// `ao == 1` stays neutral for every height, and high points recover at most 10% of the
/// existing cavity darkening (`height == 0` leaves `ao` unchanged).
#[must_use]
pub fn labpbr_height_weighted_ao(ao: f32, height: f32) -> f32 {
    let a = ao.clamp(0.0, 1.0);
    let h = height.clamp(0.0, 1.0);
    (a + 0.10 * h * (1.0 - a)).clamp(0.0, 1.0)
}

/// CPU mirror of `SubsurfaceWrappedNdotL`: `wrap = 0.10 * saturate(sss)`,
/// `saturate((ndotl + wrap) / (1 + wrap))`. `ndotl` is the raw `dot(N, L)` (it may be negative);
/// `sss == 0` reduces exactly to `saturate(ndotl)` and `sss` is clamped to `[0, 1]`.
#[must_use]
pub fn labpbr_subsurface_wrapped_ndotl(ndotl: f32, sss: f32) -> f32 {
    let wrap = 0.10 * sss.clamp(0.0, 1.0);
    ((ndotl + wrap) / (1.0 + wrap)).clamp(0.0, 1.0)
}

/// Record the offscreen path-trace dispatch on the caller's open list.
///
/// Preconditions are typed errors, mirroring the existing water-reflection pass: no main TLAS,
/// no water TLAS, closed list, empty size, or a non-RGBA16F output. Every output is transitioned
/// to `UNORDERED_ACCESS` before the dispatch and back to `SHADER_RESOURCE` after it, so a later
/// compute pass can consume the signals.
#[allow(clippy::too_many_arguments)]
pub fn dispatch(
    device: &Device,
    context: &mut CommandContext,
    pipeline: &mut PathTracePipeline,
    scene: &AccelScene,
    hit_attributes: HitAttributeBinding<'_>,
    atlas: Option<PathTraceAtlasSrv>,
    targets: PathTraceTargets<'_>,
    uniforms: &Buffer,
    uniform_offset: u32,
    width: u32,
    height: u32,
) -> Result<(), DxrError> {
    if !context.is_open() {
        return Err(DxrError::MaskDispatch {
            reason: "no open command list".to_owned(),
        });
    }
    let Some(main_tlas) = scene.active_tlas() else {
        return Err(DxrError::NoActiveTlas);
    };
    let Some(water_tlas) = scene.active_water_tlas() else {
        return Err(DxrError::NoWaterTlas);
    };
    if width == 0 || height == 0 {
        return Err(DxrError::MaskDispatch {
            reason: format!("dispatch size {width}x{height} is empty"),
        });
    }
    for (what, texture) in [
        ("direct diffuse", targets.direct_diffuse),
        ("indirect diffuse", targets.indirect_diffuse),
        ("direct specular", targets.direct_specular),
        ("indirect specular", targets.indirect_specular),
    ] {
        if texture.description().format().ordinal() != RGBA16F_ORDINAL {
            return Err(DxrError::MaskDispatch {
                reason: format!("path-trace {what} target is not RGBA16F"),
            });
        }
        if texture.description().width() != width || texture.description().height() != height {
            return Err(DxrError::MaskDispatch {
                reason: format!(
                    "path-trace {what} target {}x{} does not match dispatch {width}x{height}",
                    texture.description().width(),
                    texture.description().height()
                ),
            });
        }
    }
    // Path-primary guides: the NRC pair (u4/u5), dedicated preview guide (u6), RR trio
    // (u7..u9) and additive primary emission (u10) are persistent pipeline-owned textures at
    // this dispatch size. Allocated on the first dispatch and recreated only on a render-size
    // change, so a normal frame adds no allocation and no device wait.
    pipeline.ensure_path_guides(device, width, height)?;
    let (guide_normal, guide_albedo) =
        pipeline
            .path_guides()
            .ok_or_else(|| DxrError::MaskDispatch {
                reason: "path-trace NRC guide textures were not created".to_owned(),
            })?;
    let guide_primary = pipeline
        .primary_guide()
        .ok_or_else(|| DxrError::MaskDispatch {
            reason: "path-trace dedicated primary guide texture was not created".to_owned(),
        })?;
    let primary_emission = pipeline
        .primary_emission()
        .ok_or_else(|| DxrError::MaskDispatch {
            reason: "path-trace primary emission texture was not created".to_owned(),
        })?;
    let (rr_guide_normal, rr_guide_diffuse, rr_guide_specular) = pipeline
        .path_rr_guides()
        .ok_or_else(|| DxrError::MaskDispatch {
            reason: "path-trace RR guide textures were not created".to_owned(),
        })?;
    let guide_textures = [
        guide_normal,
        guide_albedo,
        guide_primary,
        rr_guide_normal,
        rr_guide_diffuse,
        rr_guide_specular,
        primary_emission,
    ];

    let set = descriptor_set(context);
    // Instance counts are written as root constants b1; they are also the shader's explicit
    // absent-attributes guard (zero = keep the block-average fallback, never read the table).
    let main_count = hit_attributes
        .main
        .filter(|view| view.face_count() > 0 && view.instance_count() > 0)
        .map_or(0, |view| view.instance_count());
    let water_count = hit_attributes
        .water
        .filter(|view| view.face_count() > 0 && view.instance_count() > 0)
        .map_or(0, |view| view.instance_count());
    // P-022c conservative water-family culling: only when the water TLAS has instances AND
    // `AccelScene::water_bounds()` produced a conservative AABB covering every active water
    // section cube. `None` disables every `WaterScene` trace in the shader.
    let active_water_bounds = water_trace_bounds(water_tlas.instance_count(), scene.water_bounds());
    let (water_bounds_min, water_bounds_max) = match active_water_bounds {
        Some(bounds) => (
            [bounds.lower[0], bounds.lower[1], bounds.lower[2], 1.0],
            [bounds.upper[0], bounds.upper[1], bounds.upper[2], 0.0],
        ),
        None => ([0.0; 4], [0.0; 4]),
    };
    {
        let writer = DescriptorWriter::new(device, pipeline.heap());
        writer.write_acceleration_structure_srv(
            heap_slot(set, 0, PATH_TRACE_DESCRIPTORS),
            main_tlas.gpu_virtual_address(),
        )?;
        writer.write_acceleration_structure_srv(
            heap_slot(set, 1, PATH_TRACE_DESCRIPTORS),
            water_tlas.gpu_virtual_address(),
        )?;
        let materials_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(PATH_TRACE_MATERIAL_STRIDE as u32)?,
            0,
            pipeline.materials(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 2, PATH_TRACE_DESCRIPTORS),
            pipeline.materials(set),
            &materials_view,
        )?;
        let lights_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(16)?,
            0,
            pipeline.lights(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 3, PATH_TRACE_DESCRIPTORS),
            pipeline.lights(set),
            &lights_view,
        )?;
        let grid_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(4)?,
            0,
            pipeline.grid(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 4, PATH_TRACE_DESCRIPTORS),
            pipeline.grid(set),
            &grid_view,
        )?;
        let material_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(4)?,
            0,
            pipeline.material_data().size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 5, PATH_TRACE_DESCRIPTORS),
            pipeline.material_data(),
            &material_view,
        )?;
        let entity_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(16)?,
            0,
            pipeline.entity_boxes(set).size(),
        )?;
        writer.write_buffer_srv(
            heap_slot(set, 6, PATH_TRACE_DESCRIPTORS),
            pipeline.entity_boxes(set),
            &entity_view,
        )?;
        // Per-TLAS-slot hit-attribute snapshots: main (t7/t8) and water (t9/t10) families.
        // Each SRV view is limited to the valid snapshot prefix (instance count / face count);
        // a missing or empty family binds the pipeline's zeroed fallback and contributes
        // instance_count = 0 to the root constants, so the shader never reads it.
        let main = hit_attributes
            .main
            .filter(|view| view.face_count() > 0 && view.instance_count() > 0);
        let water = hit_attributes
            .water
            .filter(|view| view.face_count() > 0 && view.instance_count() > 0);
        let (main_data, main_data_bytes, main_instances, main_instance_bytes) = match main {
            Some(view) => (
                view.data_buffer(),
                view.data_bytes(),
                view.instance_buffer(),
                view.instance_bytes(),
            ),
            None => (
                pipeline.attribute_data_fallback(),
                u64::from(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE),
                pipeline.attribute_instances_fallback(),
                u64::from(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE),
            ),
        };
        let (water_data, water_data_bytes, water_instances, water_instance_bytes) = match water {
            Some(view) => (
                view.data_buffer(),
                view.data_bytes(),
                view.instance_buffer(),
                view.instance_bytes(),
            ),
            None => (
                pipeline.attribute_data_fallback(),
                u64::from(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE),
                pipeline.attribute_instances_fallback(),
                u64::from(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE),
            ),
        };
        let main_data_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE)?,
            0,
            main_data_bytes,
        )?;
        writer.write_buffer_srv(
            heap_slot(set, PATH_TRACE_MAIN_ATTRIBUTE_DATA, PATH_TRACE_DESCRIPTORS),
            main_data,
            &main_data_view,
        )?;
        let main_instance_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE)?,
            0,
            main_instance_bytes,
        )?;
        writer.write_buffer_srv(
            heap_slot(
                set,
                PATH_TRACE_MAIN_ATTRIBUTE_INSTANCES,
                PATH_TRACE_DESCRIPTORS,
            ),
            main_instances,
            &main_instance_view,
        )?;
        let water_data_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE)?,
            0,
            water_data_bytes,
        )?;
        writer.write_buffer_srv(
            heap_slot(set, PATH_TRACE_WATER_ATTRIBUTE_DATA, PATH_TRACE_DESCRIPTORS),
            water_data,
            &water_data_view,
        )?;
        let water_instance_view = SrvViewDescription::for_structured_buffer(
            StrideBytes::new(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE)?,
            0,
            water_instance_bytes,
        )?;
        writer.write_buffer_srv(
            heap_slot(
                set,
                PATH_TRACE_WATER_ATTRIBUTE_INSTANCES,
                PATH_TRACE_DESCRIPTORS,
            ),
            water_instances,
            &water_instance_view,
        )?;
        // Minecraft block atlas (`t11`): copy the adapter's persistent view descriptor from its
        // CPU-readable mirror into this set. With no atlas the slot is an explicit NULL SRV and
        // the root constant disables the shader sample, so the block-average fallback is kept.
        if let Some(atlas) = atlas {
            writer.copy_from(
                heap_slot(set, PATH_TRACE_ATLAS_SRV, PATH_TRACE_DESCRIPTORS),
                atlas.descriptor,
            )?;
        } else {
            writer.write_null_srv(heap_slot(set, PATH_TRACE_ATLAS_SRV, PATH_TRACE_DESCRIPTORS))?;
        }
        // LabPBR sidecar atlases (`t12` `_s`, `t13` `_n`) and the derived emissive atlas
        // (`t14`, the `_s` alpha byte replicated into RGB): pipeline-owned RGBA8_UNORM textures,
        // uploaded once per atlas rebuild command list; NULL SRV when no sidecar exists. The
        // matching `LabPbrAtlasFlags` root-constant bits gate the shader reads, so an unbound
        // atlas is never sampled and the block-average material fallback stays exact.
        let sidecar_srvs = [
            (PATH_TRACE_SPECULAR_SRV, pipeline.labpbr_specular()),
            (PATH_TRACE_NORMAL_SRV, pipeline.labpbr_normal()),
            (PATH_TRACE_EMISSIVE_SRV, pipeline.labpbr_emissive()),
        ];
        for (slot, texture) in sidecar_srvs {
            if let Some(texture) = texture {
                let view = SrvViewDescription::for_texture(texture.description(), 0, 1)?;
                writer.write_texture_srv(
                    heap_slot(set, slot, PATH_TRACE_DESCRIPTORS),
                    texture,
                    &view,
                )?;
            } else {
                writer.write_null_srv(heap_slot(set, slot, PATH_TRACE_DESCRIPTORS))?;
            }
        }
        for (index, texture) in targets.all().iter().enumerate() {
            let view = UavViewDescription::for_texture(texture.description(), 0)?;
            writer.write_texture_uav(
                heap_slot(
                    set,
                    PATH_TRACE_UAV_BASE + index as u32,
                    PATH_TRACE_DESCRIPTORS,
                ),
                texture,
                &view,
            )?;
        }
        // Path-primary guides: NRC bridge (`u4` normal+a, `u5` albedo+roughness), dedicated
        // preview (`u6` RGBA8), RR normals/albedo (`u7..u9`, RR channel layouts) and additive
        // primary emission (`u10` RGBA16F). All are written by this raygen; RR reads only
        // u7..u9, never u4/u5/u6/u10.
        for (register, texture) in [
            (PATH_TRACE_GUIDE_NORMAL_UAV, guide_normal),
            (PATH_TRACE_GUIDE_ALBEDO_UAV, guide_albedo),
            (PATH_TRACE_GUIDE_PRIMARY_UAV, guide_primary),
            (PATH_TRACE_RR_GUIDE_NORMAL_UAV, rr_guide_normal),
            (PATH_TRACE_RR_GUIDE_DIFFUSE_UAV, rr_guide_diffuse),
            (PATH_TRACE_RR_GUIDE_SPECULAR_UAV, rr_guide_specular),
            (PATH_TRACE_PRIMARY_EMISSION_UAV, primary_emission),
        ] {
            let view = UavViewDescription::for_texture(texture.description(), 0)?;
            writer.write_texture_uav(
                heap_slot(set, PATH_TRACE_UAV_BASE + register, PATH_TRACE_DESCRIPTORS),
                texture,
                &view,
            )?;
        }
    }

    let outputs = targets.all();
    for texture in outputs {
        context.transition_texture(texture, ResourceUse::UnorderedAccess)?;
    }
    for texture in guide_textures {
        context.transition_texture(texture, ResourceUse::UnorderedAccess)?;
    }
    {
        let guard = ForeignDispatch::begin(context);
        let Some(list) = guard.command_list() else {
            return Err(DxrError::MaskDispatch {
                reason: "no open command list".to_owned(),
            });
        };
        let list4: ID3D12GraphicsCommandList4 = list
            .cast()
            .map_err(|error| GpuError::hresult("cast ID3D12GraphicsCommandList4", &error))?;
        let heaps = [Some(pipeline.heap().raw().clone())];
        // SAFETY: the descriptor heap is shader-visible and live; root signature, SBT and state
        // object belong to `pipeline`; the CBV is the caller's uniform-ring slot; all four output
        // textures are live and were transitioned to UNORDERED_ACCESS above.
        unsafe {
            list.SetDescriptorHeaps(&heaps);
            list.SetComputeRootSignature(pipeline.root());
            list.SetComputeRootConstantBufferView(
                PATH_TRACE_ROOT_UNIFORMS,
                uniforms.gpu_virtual_address() + u64::from(uniform_offset),
            );
            list.SetComputeRootDescriptorTable(
                PATH_TRACE_ROOT_SRVS,
                pipeline
                    .heap()
                    .gpu_handle(heap_slot(set, 0, PATH_TRACE_DESCRIPTORS))?,
            );
            list.SetComputeRootDescriptorTable(
                PATH_TRACE_ROOT_UAVS,
                pipeline.heap().gpu_handle(heap_slot(
                    set,
                    PATH_TRACE_UAV_BASE,
                    PATH_TRACE_DESCRIPTORS,
                ))?,
            );
            let attribute_counts = [
                main_count,
                water_count,
                u32::from(atlas.is_some()),
                u32::from(atlas.is_some_and(|atlas| atlas.hardware_linear)),
            ];
            debug_assert_eq!(
                attribute_counts.len() as u32,
                PATH_TRACE_ATTRIBUTE_COUNT_DWORDS
            );
            list.SetComputeRoot32BitConstants(
                PATH_TRACE_ROOT_ATTRIBUTE_COUNTS,
                PATH_TRACE_ATTRIBUTE_COUNT_DWORDS,
                attribute_counts.as_ptr().cast(),
                0,
            );
            let labpbr_flags = [pipeline.labpbr_flags(), 0, 0, 0];
            debug_assert_eq!(labpbr_flags.len() as u32, PATH_TRACE_LABPBR_FLAG_DWORDS);
            list.SetComputeRoot32BitConstants(
                PATH_TRACE_ROOT_LABPBR_FLAGS,
                PATH_TRACE_LABPBR_FLAG_DWORDS,
                labpbr_flags.as_ptr().cast(),
                0,
            );
            let water_bounds_dwords = [
                water_bounds_min[0],
                water_bounds_min[1],
                water_bounds_min[2],
                water_bounds_min[3],
                water_bounds_max[0],
                water_bounds_max[1],
                water_bounds_max[2],
                water_bounds_max[3],
            ];
            debug_assert_eq!(
                water_bounds_dwords.len() as u32,
                PATH_TRACE_WATER_BOUNDS_DWORDS
            );
            list.SetComputeRoot32BitConstants(
                PATH_TRACE_ROOT_WATER_BOUNDS,
                PATH_TRACE_WATER_BOUNDS_DWORDS,
                water_bounds_dwords.as_ptr().cast(),
                0,
            );
            list4.SetPipelineState1(pipeline.state());
        }
        let desc = dispatch_desc(pipeline, width, height);
        // SAFETY: SBT starts are 64-byte aligned (validated by `SbtPlan`), the state object and
        // the descriptor tables are bound above.
        unsafe { list4.DispatchRays(&desc) };
    }
    for texture in targets.all() {
        context.transition_texture(texture, ResourceUse::ShaderRead)?;
    }
    for texture in guide_textures {
        context.transition_texture(texture, ResourceUse::ShaderRead)?;
    }

    let n = DISPATCH_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    let stats = scene.stats();
    if !FIRST_LOGGED.swap(true, Ordering::Relaxed) {
        evidence(format!(
            "[rt-path-trace] dispatch ok: {width}x{height} tlasSlot={} waterSlot={} outputs={} \
             attrInstances={main_count}/{water_count} waterBounds={} \
             (direct/indirect diffuse + direct/indirect specular; RGBA16F; opt-in RR path)",
            stats.tlas_slot,
            stats.water_tlas_slot,
            PATH_TRACE_OUTPUTS,
            if active_water_bounds.is_some() {
                "on"
            } else {
                "off"
            }
        ));
    } else if n % 600 == 0 {
        evidence(format!(
            "[rt-path-trace] ok #{n}: {width}x{height} tlasSlot={} waterSlot={}",
            stats.tlas_slot, stats.water_tlas_slot
        ));
    }
    counter!("rt.path_trace.dispatch").inc();
    Ok(())
}

fn dispatch_desc(
    pipeline: &PathTracePipeline,
    width: u32,
    height: u32,
) -> D3D12_DISPATCH_RAYS_DESC {
    let sbt = pipeline.sbt_layout();
    let raygen = sbt.layout.raygen();
    let miss = sbt.layout.miss();
    let hit = sbt.layout.hit_group();
    D3D12_DISPATCH_RAYS_DESC {
        RayGenerationShaderRecord: D3D12_GPU_VIRTUAL_ADDRESS_RANGE {
            StartAddress: raygen.start().get(),
            SizeInBytes: raygen.size_in_bytes(),
        },
        MissShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: miss.start().get(),
            SizeInBytes: miss.size_in_bytes(),
            StrideInBytes: u64::from(miss.record_stride().get()),
        },
        HitGroupTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: hit.start().get(),
            SizeInBytes: hit.size_in_bytes(),
            StrideInBytes: u64::from(hit.record_stride().get()),
        },
        CallableShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE::default(),
        Width: width,
        Height: height,
        Depth: 1,
    }
}

// ---------------------------------------------------------------------------
// CPU mirror of the shader's sampling math (unit-tested energy/sanity checks)
// ---------------------------------------------------------------------------

/// Schlick Fresnel with scalar dielectric F0.
pub fn fresnel_schlick(f0: f32, cos_theta: f32) -> f32 {
    let m = (1.0 - cos_theta).clamp(0.0, 1.0);
    let m2 = m * m;
    f0 + (1.0 - f0) * m2 * m2 * m
}

/// Dielectric transport constants mirrored from `rt_path_trace.hlsl`.
pub const WATER_IOR: f32 = 1.33;
pub const GLASS_IOR: f32 = 1.50;
pub const ICE_IOR: f32 = 1.31;
pub const WATER_ROUGHNESS: f32 = 0.02;
pub const FLOWING_WATER_ROUGHNESS: f32 = 0.04;
pub const GLASS_ROUGHNESS: f32 = 0.06;
pub const STAINED_GLASS_ROUGHNESS: f32 = 0.08;
pub const ICE_ROUGHNESS: f32 = 0.16;
pub const WATER_ABSORPTION: [f32; 3] = [0.55, 0.22, 0.12];
pub const GLASS_ABSORPTION: [f32; 3] = [0.04, 0.035, 0.03];
pub const STAINED_GLASS_ABSORPTION: [f32; 3] = [0.08, 0.07, 0.06];
pub const ICE_ABSORPTION: [f32; 3] = [0.10, 0.05, 0.025];
pub const WATER_MAX_THICKNESS: f32 = 6.0;
pub const GLASS_MAX_THICKNESS: f32 = 1.0;
pub const ICE_MAX_THICKNESS: f32 = 2.0;
/// Maximum number of exit-face iterations (including total-internal-reflection bounces) in the
/// primary dielectric transport loop. Mirrors `RT_PATH_DIELECTRIC_MAX_EXIT` in the shader.
pub const DIELECTRIC_MAX_EXIT_ITERATIONS: u32 = 4;

/// Per-class dielectric transport parameters selected for a primary hit. The shader's
/// `SelectDielectricOptics` is the exact mirror.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DielectricOptics {
    /// Effective class used for medium-family validation (unknown/opaque/leaves fall back to
    /// water in the layer-2 dielectric branch so legacy layers keep their old appearance).
    pub class: OpticalClass,
    pub ior: f32,
    pub roughness: f32,
    pub absorption: [f32; 3],
    pub max_thickness: f32,
}

impl DielectricOptics {
    const WATER: Self = Self {
        class: OpticalClass::Water,
        ior: WATER_IOR,
        roughness: WATER_ROUGHNESS,
        absorption: WATER_ABSORPTION,
        max_thickness: WATER_MAX_THICKNESS,
    };
    const FLOWING_WATER: Self = Self {
        class: OpticalClass::FlowingWater,
        ior: WATER_IOR,
        roughness: FLOWING_WATER_ROUGHNESS,
        absorption: WATER_ABSORPTION,
        max_thickness: WATER_MAX_THICKNESS,
    };
    const GLASS: Self = Self {
        class: OpticalClass::Glass,
        ior: GLASS_IOR,
        roughness: GLASS_ROUGHNESS,
        absorption: GLASS_ABSORPTION,
        max_thickness: GLASS_MAX_THICKNESS,
    };
    const STAINED_GLASS: Self = Self {
        class: OpticalClass::StainedGlass,
        ior: GLASS_IOR,
        roughness: STAINED_GLASS_ROUGHNESS,
        absorption: STAINED_GLASS_ABSORPTION,
        max_thickness: GLASS_MAX_THICKNESS,
    };
    const ICE: Self = Self {
        class: OpticalClass::Ice,
        ior: ICE_IOR,
        roughness: ICE_ROUGHNESS,
        absorption: ICE_ABSORPTION,
        max_thickness: ICE_MAX_THICKNESS,
    };
}

/// Resolve material-table flags to the explicit optical class used by the dielectric branch.
/// Missing class bits fall back to legacy glass bit 2 or water; non-dielectric classes are only
/// seen in the layer-2 branch through a mis-classified face and keep the legacy water fallback.
pub fn dielectric_class(flags: u32, has_block: bool) -> OpticalClass {
    if !has_block {
        return OpticalClass::Water;
    }
    match OpticalClass::from_flags(flags) {
        OpticalClass::Glass => OpticalClass::Glass,
        OpticalClass::StainedGlass => OpticalClass::StainedGlass,
        OpticalClass::Ice => OpticalClass::Ice,
        OpticalClass::Water => OpticalClass::Water,
        OpticalClass::FlowingWater => OpticalClass::FlowingWater,
        OpticalClass::Unknown | OpticalClass::Opaque | OpticalClass::LeavesCutout => {
            OpticalClass::Water
        }
    }
}

/// Select IOR, roughness, absorption and thickness bound for a primary dielectric hit. Mirrors
/// `SelectDielectricOptics` in `rt_path_trace.hlsl`.
pub fn dielectric_optics(flags: u32, has_block: bool) -> DielectricOptics {
    match dielectric_class(flags, has_block) {
        OpticalClass::Water => DielectricOptics::WATER,
        OpticalClass::FlowingWater => DielectricOptics::FLOWING_WATER,
        OpticalClass::Glass => DielectricOptics::GLASS,
        OpticalClass::StainedGlass => DielectricOptics::STAINED_GLASS,
        OpticalClass::Ice => DielectricOptics::ICE,
        _ => DielectricOptics::WATER,
    }
}

/// Medium family used to validate that a translucent exit face belongs to the entered medium:
/// source and flowing water share a family, clear and stained glass share a family, ice is its
/// own family.
pub const fn optical_family(class: OpticalClass) -> u32 {
    match class {
        OpticalClass::Water | OpticalClass::FlowingWater => 2,
        OpticalClass::Glass | OpticalClass::StainedGlass => 4,
        OpticalClass::Ice => 6,
        _ => 0,
    }
}

/// Whether `flags` at an exit face describes the same optical medium family as `entry`.
pub fn exit_matches_medium(entry: OpticalClass, exit_flags: u32, exit_has_block: bool) -> bool {
    if !exit_has_block {
        // No material grid/row: keep the legacy single-interface approximation.
        return true;
    }
    optical_family(entry) == optical_family(dielectric_class(exit_flags, true))
}

/// Unpolarised Fresnel reflectance for a dielectric interface. `eta = n_from / n_to` is the
/// same ratio `refract_direction` takes (entering water from air is `1 / WATER_IOR`; leaving
/// glass is `GLASS_IOR`). Returns 1 on total internal reflection. Mirrors `DielectricFresnel`.
pub fn dielectric_fresnel(eta: f32, cos_i: f32) -> f32 {
    let cos_i = cos_i.clamp(0.0, 1.0);
    let sin2_t = eta * eta * (1.0 - cos_i * cos_i);
    if sin2_t >= 1.0 {
        return 1.0;
    }
    let cos_t = (1.0 - sin2_t).max(0.0).sqrt();
    let rs = (eta * cos_i - cos_t) / (eta * cos_i + cos_t).max(1e-5);
    let rp = (cos_i - eta * cos_t) / (cos_i + eta * cos_t).max(1e-5);
    (0.5 * (rs * rs + rp * rp)).clamp(0.0, 1.0)
}

/// Dielectric normal-incidence reflectance `((n-1)/(n+1))^2`.
pub fn dielectric_f0(ior: f32) -> f32 {
    let r = (ior - 1.0) / (ior + 1.0);
    r * r
}

/// Snell refraction for incident direction `i` toward normal `n` facing against `i`, with
/// `eta = n_from / n_to` (entering water from air is `1/WATER_IOR`). Returns `None` on total
/// internal reflection. Mirrors the shader's `RefractDirection`.
pub fn refract_direction(i: [f32; 3], n: [f32; 3], eta: f32) -> Option<[f32; 3]> {
    let cos_i = (-dot(n, i)).clamp(-1.0, 1.0);
    let k = 1.0 - eta * eta * (1.0 - cos_i * cos_i);
    if k < 0.0 {
        return None;
    }
    let scale = eta * cos_i - k.sqrt();
    Some(normalize([
        eta * i[0] + scale * n[0],
        eta * i[1] + scale * n[1],
        eta * i[2] + scale * n[2],
    ]))
}

/// Beer-Lambert bounded absorption: `radiance * exp(-sigma * clamp(distance, 0, max))`.
pub fn absorb_through(
    radiance: [f32; 3],
    distance: f32,
    sigma: [f32; 3],
    max_thickness: f32,
) -> [f32; 3] {
    let d = distance.clamp(0.0, max_thickness);
    [
        radiance[0] * (-sigma[0] * d).exp(),
        radiance[1] * (-sigma[1] * d).exp(),
        radiance[2] * (-sigma[2] * d).exp(),
    ]
}

// ---------------------------------------------------------------------------
// P-022b secondary dielectric transport: CPU mirrors of the shader's trace-mode and bounded
// exit decisions. A secondary ray tests both TLAS families and resolves at most one new
// dielectric interface; both of that event's outgoing branches then trace opaque geometry/sky
// only (no recursive dielectric entry).
// ---------------------------------------------------------------------------

/// Maximum dielectric interfaces a single secondary ray may resolve. The HLSL helper's two
/// outgoing branches call `TraceOpaqueSecondaryRadiance`, which traces only `Scene`; there is no
/// recursive call back into `ShadeDielectricSecondary`.
pub const SECONDARY_DIELECTRIC_MAX_ENTRIES: u32 = 1;
/// Maximum exit/TIR probes inside one secondary dielectric event. Mirrors the shared
/// `RT_PATH_DIELECTRIC_MAX_EXIT` bound in the shader.
pub const SECONDARY_DIELECTRIC_MAX_EXIT_ITERATIONS: u32 = DIELECTRIC_MAX_EXIT_ITERATIONS;
/// Worst-case TLAS intersection calls for one secondary ray that hits the dielectric family:
/// two nearest-hit probes (`Scene` + `WaterScene`), one opaque reflection probe, up to four
/// `WaterScene` exit/TIR probes, and one opaque transmission probe.
pub const SECONDARY_DIELECTRIC_TRACE_CALLS: u32 =
    2 + 1 + SECONDARY_DIELECTRIC_MAX_EXIT_ITERATIONS + 1;

/// Conservative world-space AABB of the active water TLAS family.
///
/// `accel` builds the union of the full 16-world-unit cubes of every active water instance, so
/// this is a superset of all water/glass/ice geometry. The shader slab-tests each candidate ray
/// segment against it and skips `WaterScene` traces that are guaranteed misses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaterFamilyBounds {
    /// Component-wise minimum of the family AABB.
    pub lower: [f32; 3],
    /// Component-wise maximum of the family AABB.
    pub upper: [f32; 3],
}

/// Outward expansion of the water-family AABB used by the slab test. Mirrors
/// `RT_PATH_WATER_BOUNDS_EPSILON` in `rt_path_trace.hlsl`: a grazing ray is still traced, so
/// float rounding can never turn a real boundary hit into a culled miss.
pub const WATER_BOUNDS_EPSILON: f32 = 0.001;

impl WaterFamilyBounds {
    /// Whether the bounds are finite and ordered, i.e. a valid AABB that can be slab-tested.
    /// Non-finite/inverted bounds make [`Self::ray_may_hit`] return `true` (conservative).
    pub fn is_conservative(&self) -> bool {
        self.lower
            .iter()
            .chain(&self.upper)
            .all(|value| value.is_finite())
            && (0..3).all(|axis| self.lower[axis] <= self.upper[axis])
    }

    /// CPU mirror of the shader's `WaterRayMayHit` slab test (without the availability flag).
    ///
    /// Returns `false` only when the ray segment `[origin + tmin * direction,
    /// origin + tmax * direction]` provably misses the AABB. The test is inclusive at the box
    /// faces (a touching ray returns `true`), treats a direction component with magnitude below
    /// `1e-12` as parallel to its slab, and returns `true` for any non-finite input or invalid
    /// (non-finite/inverted) bounds, mirroring HLSL's conservative fallback.
    pub fn ray_may_hit(&self, origin: [f32; 3], direction: [f32; 3], tmin: f32, tmax: f32) -> bool {
        if !self.is_conservative() {
            return true;
        }
        if origin
            .iter()
            .chain(&direction)
            .any(|value| !value.is_finite())
            || !tmin.is_finite()
            || !tmax.is_finite()
        {
            return true;
        }
        let lo = [
            self.lower[0] - WATER_BOUNDS_EPSILON,
            self.lower[1] - WATER_BOUNDS_EPSILON,
            self.lower[2] - WATER_BOUNDS_EPSILON,
        ];
        let hi = [
            self.upper[0] + WATER_BOUNDS_EPSILON,
            self.upper[1] + WATER_BOUNDS_EPSILON,
            self.upper[2] + WATER_BOUNDS_EPSILON,
        ];
        let mut t_near = tmin.max(0.0);
        let mut t_far = tmax;
        if t_near > t_far {
            return false;
        }
        for axis in 0..3 {
            let o = origin[axis];
            let d = direction[axis];
            if d.abs() < 1e-12 {
                let o0 = o + d * t_near;
                let o1 = o + d * t_far;
                if !o0.is_finite() || !o1.is_finite() {
                    return true;
                }
                if o0.max(o1) < lo[axis] || o0.min(o1) > hi[axis] {
                    return false;
                }
            } else {
                let inv_d = 1.0 / d;
                let t0 = (lo[axis] - o) * inv_d;
                let t1 = (hi[axis] - o) * inv_d;
                t_near = t_near.max(t0.min(t1));
                t_far = t_far.min(t0.max(t1));
                if t_near > t_far {
                    return false;
                }
            }
        }
        t_near <= t_far
    }
}

/// Whether the shader should trace `WaterScene` at all: only when the water TLAS has at least
/// one instance and `AccelScene::water_bounds()` produced a conservative AABB.
pub fn water_trace_bounds(
    water_instance_count: u32,
    bounds: Option<SceneBounds>,
) -> Option<WaterFamilyBounds> {
    if water_instance_count == 0 {
        return None;
    }
    bounds.map(|bounds| WaterFamilyBounds {
        lower: bounds.lower,
        upper: bounds.upper,
    })
}

/// CPU mirror of the shader's `WaterTraceTMax`: cut the water candidate segment at an opaque hit
/// distance because a water hit must be strictly nearer to win (`water.t < opaque.t`). Negative
/// or non-finite opaque distances keep `tmax`.
pub fn water_trace_tmax(tmax: f32, opaque_t: Option<f32>) -> f32 {
    match opaque_t {
        Some(opaque_t) if opaque_t >= 0.0 && opaque_t < tmax => opaque_t,
        _ => tmax,
    }
}

/// Which surface family a secondary ray sees after testing both TLASes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecondaryHitSurface {
    /// The nearest hit is on the opaque `Scene` TLAS (SOLID/CUTOUT/proxy families).
    Opaque,
    /// The nearest hit is on the translucent `WaterScene` family (water/glass/ice classes).
    Dielectric,
}

/// CPU mirror of the shader's `TraceSecondaryNearest` decision.
///
/// A water hit wins only when it exists and is strictly nearer than an opaque hit; a tie keeps
/// the opaque hit, matching `water.t < opaque.t`. NaN compares false in HLSL, so a non-finite
/// water distance cannot displace an opaque hit.
pub fn choose_secondary_hit(
    opaque_t: Option<f32>,
    water_t: Option<f32>,
) -> Option<SecondaryHitSurface> {
    match (opaque_t, water_t) {
        (None, None) => None,
        (Some(_), None) => Some(SecondaryHitSurface::Opaque),
        (None, Some(_)) => Some(SecondaryHitSurface::Dielectric),
        (Some(opaque), Some(water)) if water < opaque => Some(SecondaryHitSurface::Dielectric),
        (Some(_), Some(_)) => Some(SecondaryHitSurface::Opaque),
    }
}

/// Probe of one bounded exit/TIR iteration in the secondary dielectric transport loop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SecondaryExitProbe {
    /// `WaterScene` returned no hit: the ray leaves the medium into the exterior/sky.
    Miss,
    /// The next layer-2 face belongs to a different optical medium family: not crossed as air.
    OtherMedium {
        /// Ray distance to that face.
        distance: f32,
    },
    /// The next face in the entered medium family. Its cosine determines refraction vs TIR.
    Interface {
        /// Ray distance to the face.
        distance: f32,
        /// `saturate(dot(Ne, -exitDirection))` at the exit candidate.
        cos_exit: f32,
    },
}

/// CPU result of the bounded secondary exit loop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SecondaryExitResult {
    /// Fresnel transmission product for the accepted exit (`0` if blocked/exhausted).
    pub transmission: f32,
    /// Accumulated inside path length (or `max_thickness` for an immediate miss).
    pub path_length: f32,
    /// Whether a non-TIR exit interface was accepted.
    pub exited: bool,
    /// Whether an exit face belonged to another medium family (no exterior leak).
    pub blocked_by_other_medium: bool,
    /// Whether all exit/TIR iterations were consumed without exiting or being blocked.
    pub exhausted: bool,
    /// Exit-loop iterations executed.
    pub iterations: u32,
    /// Number of internal total-internal-reflection bounces followed.
    pub tir_bounces: u32,
}

/// CPU mirror of the bounded exit/TIR loop in `ShadeDielectricSecondary`.
///
/// `probes` is the sequence of `WaterScene` outcomes; missing tail probes behave like `Miss`,
/// exactly as a ray that runs out of geometry. `max_iterations` is explicit so tests can pin the
/// shader's `RT_PATH_DIELECTRIC_MAX_EXIT` cap. The loop accumulates distance, reflects on TIR,
/// accepts only a non-TIR face in the same medium family, and zeroes transmission when another
/// family blocks the exit or the iteration cap is exhausted.
pub fn trace_secondary_exit(
    optics: DielectricOptics,
    probes: &[SecondaryExitProbe],
    max_iterations: u32,
) -> SecondaryExitResult {
    let mut transmission = 1.0f32;
    let mut path_length = 0.0f32;
    let mut exited = false;
    let mut blocked_by_other_medium = false;
    let mut loop_completed = true;
    let mut iterations = 0u32;
    let mut tir_bounces = 0u32;

    for index in 0..max_iterations as usize {
        iterations += 1;
        let probe = probes
            .get(index)
            .copied()
            .unwrap_or(SecondaryExitProbe::Miss);
        match probe {
            SecondaryExitProbe::Miss => {
                loop_completed = false;
                break;
            }
            SecondaryExitProbe::OtherMedium { distance } => {
                path_length += distance.max(0.0);
                blocked_by_other_medium = true;
                loop_completed = false;
                break;
            }
            SecondaryExitProbe::Interface { distance, cos_exit } => {
                path_length += distance.max(0.0);
                let cos_exit = cos_exit.clamp(0.0, 1.0);
                let k = 1.0 - optics.ior * optics.ior * (1.0 - cos_exit * cos_exit);
                if k >= 0.0 {
                    let exit_f = dielectric_fresnel(optics.ior, cos_exit);
                    transmission = (1.0 - exit_f).clamp(0.0, 1.0);
                    exited = true;
                    loop_completed = false;
                    break;
                }
                tir_bounces += 1;
            }
        }
    }

    if loop_completed || blocked_by_other_medium {
        transmission = 0.0;
    }
    if !exited && path_length <= 0.0 {
        path_length = optics.max_thickness;
    }
    SecondaryExitResult {
        transmission,
        path_length,
        exited,
        blocked_by_other_medium,
        exhausted: loop_completed && !blocked_by_other_medium,
        iterations,
        tir_bounces,
    }
}

// ---------------------------------------------------------------------------
// Shared sky / atmosphere radiance: CPU oracle for the HLSL `SkyRadiance()` in
// rt_path_trace.hlsl (and the shared model ported from `SKY_REPLACE_PS` in
// Dx12RtShadowDriver.java). Keep the two implementations in step; the GPU probe
// `path_trace_gpu.rs` compares primary sky pixels against this oracle.
//
// Physical model: spherical exponential atmosphere (Rg = 6360 km, Ra = 6420 km,
// Hr = 8 km, Hm = 1.2 km), Rayleigh + Mie (Henyey-Greenstein g = 0.76) single
// scattering with 12 view samples x 4 sun-path samples, a constant multiple-
// scattering fill (SKY_MS) and Beer-Lambert transmittance. Art-directed, NOT
// radiometry: Rayleigh/Mie extinction is scaled down to 0.06x / 0.05x (the noon
// horizon stays pale without a full multiple-scattering solve), SKY_MS is a
// constant fill fraction, and the twilight band, warm glow and hash star field
// are look terms. The day gradient uses SkyZenith/SkyHorizon * strength.
//
// Radiometric anchor: AddDirect() treats `SunColor.rgb * max(SunDirection.w, 0)`
// as the irradiance perpendicular to the rays of the sun cone with half-angle
// acos(SunColor.w). The visible disk has radiance L = E / (pi sin^2 A), so its
// integral over the cone reproduces that NEE irradiance. BSDF-sampled secondary
// hits on the disk and NEE are independent estimators of the same sun integral
// (no double count); the glow is sky radiance NEE never samples. The disk is
// clamped to SKY_SUN_DISK_MAX so RGBA16F outputs stay finite for tiny cone angles.
// ---------------------------------------------------------------------------

/// Earth radius at the ground in metres (SKY_REPLACE_PS `RG`).
pub const SKY_RG: f32 = 6_360_000.0;
/// Atmosphere top radius in metres (`RA`).
pub const SKY_RA: f32 = 6_420_000.0;
/// Rayleigh scale height in metres (`HR`).
pub const SKY_HR: f32 = 8_000.0;
/// Mie scale height in metres (`HM`).
pub const SKY_HM: f32 = 1_200.0;
/// Rayleigh scattering coefficients, already scaled by the art-directed 0.06.
pub const SKY_BETA_R: [f32; 3] = [5.802e-6 * 0.06, 13.558e-6 * 0.06, 33.1e-6 * 0.06];
/// Mie scattering coefficient, already scaled by the art-directed 0.05.
pub const SKY_BETA_M: f32 = 21e-6 * 0.05;
/// Sun irradiance scale calibrated to the Java path-trace sun strength of 4.0.
pub const SKY_SUN_E: f32 = 20.0;
/// Constant multiple-scattering fill fraction (`MS`).
pub const SKY_MULTIPLE_SCATTERING: f32 = 0.06;
/// Mie Henyey-Greenstein anisotropy (`g`).
pub const SKY_MIE_G: f32 = 0.76;
/// View samples along the camera ray (`N`).
pub const SKY_VIEW_SAMPLES: u32 = 12;
/// Sun-path samples per view sample (`NS`).
pub const SKY_SUN_SAMPLES: u32 = 4;
/// Upper bound on the visible sun-disk radiance (keeps RGBA16F finite).
pub const SKY_SUN_DISK_MAX: f32 = 60_000.0;
/// `SunDirection.w` value at which the sky's relative sun strength is 1.
pub const SKY_RELATIVE_SUN_STRENGTH: f32 = 4.0;

fn saturate(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

fn lerp_scalar(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn frac(x: f32) -> f32 {
    x - x.floor()
}

/// Solid angle of the NEE sun cone with cosine half-angle `cos_half_angle`:
/// `2*pi*(1 - cos A)`, i.e. `pi * sin^2 A` to first order for the sub-degree sun.
pub fn sky_sun_cone_solid_angle(cos_half_angle: f32) -> f32 {
    let c = cos_half_angle.clamp(-1.0, 1.0);
    2.0 * std::f32::consts::PI * (1.0 - c)
}

/// Perpendicular irradiance the NEE sun cone delivers: `SunColor.rgb * max(SunDirection.w, 0)`.
pub fn sky_sun_irradiance(constants: &PathTraceConstants) -> [f32; 3] {
    let strength = constants.sun_direction[3].max(0.0);
    [
        constants.sun_color[0] * strength,
        constants.sun_color[1] * strength,
        constants.sun_color[2] * strength,
    ]
}

/// Radiance of the visible sun disk that makes the cone carry exactly
/// [`sky_sun_irradiance`]: `E / (pi * sin^2 A)`, clamped per channel to
/// [`SKY_SUN_DISK_MAX`]. Zero when the cone is degenerate (cosine <= 0 or sin^2 <= 1e-8).
pub fn sky_sun_disk_radiance(constants: &PathTraceConstants) -> [f32; 3] {
    let cos_cone = constants.sun_color[3].clamp(-1.0, 1.0);
    let sin2_cone = saturate(1.0 - cos_cone * cos_cone);
    if cos_cone <= 0.0 || sin2_cone <= 1e-8 {
        return [0.0, 0.0, 0.0];
    }
    let denom = (std::f32::consts::PI * sin2_cone).max(1e-8);
    let irradiance = sky_sun_irradiance(constants);
    [
        (irradiance[0] / denom).min(SKY_SUN_DISK_MAX),
        (irradiance[1] / denom).min(SKY_SUN_DISK_MAX),
        (irradiance[2] / denom).min(SKY_SUN_DISK_MAX),
    ]
}

/// Single-scattering Rayleigh/Mie atmosphere plus the constant multiple-scattering fill.
///
/// `origin` is the planet-centre-relative camera position (`(0, SKY_RG + altitude, 0)`),
/// `dir` the view direction and `sun` the unit vector toward the sun. Mirror of
/// `SkyAtmosphere` in `rt_path_trace.hlsl`, itself a 1:1 port of `SKY_REPLACE_PS::atmosphere`.
pub fn sky_atmosphere(origin: [f32; 3], dir: [f32; 3], sun: [f32; 3]) -> [f32; 3] {
    let b = dot(origin, dir);
    let c = dot(origin, origin) - SKY_RA * SKY_RA;
    let disc = b * b - c;
    if disc <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let mut t_max = -b + disc.sqrt();
    let cg = dot(origin, origin) - SKY_RG * SKY_RG;
    let dg = b * b - cg;
    if dg > 0.0 {
        let tg = -b - dg.sqrt();
        if tg > 0.0 {
            t_max = t_max.min(tg);
        }
    }
    let ds = t_max / SKY_VIEW_SAMPLES as f32;
    let mu = dot(dir, sun);
    let pi = std::f32::consts::PI;
    let phase_r = 3.0 / (16.0 * pi) * (1.0 + mu * mu);
    let g = SKY_MIE_G;
    let phase_m = 3.0 / (8.0 * pi) * ((1.0 - g * g) * (1.0 + mu * mu))
        / (1.0 + g * g - 2.0 * g * mu).max(1e-4).powf(1.5);
    let mut radiance = [0.0f32; 3];
    let mut tau_r = 0.0f32;
    let mut tau_m = 0.0f32;
    for i in 0..SKY_VIEW_SAMPLES {
        let t = (i as f32 + 0.5) * ds;
        let p = [
            origin[0] + dir[0] * t,
            origin[1] + dir[1] * t,
            origin[2] + dir[2] * t,
        ];
        let h = (p[1] - SKY_RG).max(0.0);
        let rho_r = (-h / SKY_HR).exp();
        let rho_m = (-h / SKY_HM).exp();
        tau_r += rho_r * ds;
        tau_m += rho_m * ds;
        // Sun-path optical depth; skip samples whose sun ray is blocked by the planet.
        let b2 = dot(p, sun);
        let c2 = dot(p, p) - SKY_RA * SKY_RA;
        let disc2 = b2 * b2 - c2;
        if disc2 <= 0.0 {
            continue;
        }
        let t_exit = -b2 + disc2.sqrt();
        let c2g = dot(p, p) - SKY_RG * SKY_RG;
        let d2g = b2 * b2 - c2g;
        if d2g > 0.0 {
            let tg2 = -b2 - d2g.sqrt();
            if tg2 > 0.0 && tg2 < t_exit {
                continue;
            }
        }
        let dss = t_exit / SKY_SUN_SAMPLES as f32;
        let mut s_r = 0.0f32;
        let mut s_m = 0.0f32;
        for j in 0..SKY_SUN_SAMPLES {
            let f = (j as f32 + 0.5) * dss;
            let q = [p[0] + sun[0] * f, p[1] + sun[1] * f, p[2] + sun[2] * f];
            let hh = (q[1] - SKY_RG).max(0.0);
            s_r += (-hh / SKY_HR).exp() * dss;
            s_m += (-hh / SKY_HM).exp() * dss;
        }
        for channel in 0..3 {
            let tsun = (-(SKY_BETA_R[channel] * s_r + SKY_BETA_M * s_m)).exp();
            let scattering = SKY_BETA_R[channel] * rho_r * (phase_r + SKY_MULTIPLE_SCATTERING)
                + SKY_BETA_M * rho_m * (phase_m + SKY_MULTIPLE_SCATTERING);
            radiance[channel] += scattering * tsun * SKY_SUN_E * ds;
        }
    }
    for channel in 0..3 {
        radiance[channel] *= (-(SKY_BETA_R[channel] * tau_r + SKY_BETA_M * tau_m)).exp();
    }
    radiance
}

/// CPU mirror of the HLSL `SkyHash13`.
fn sky_hash13(p: [f32; 3]) -> f32 {
    let mut q = [
        frac(p[0] * 0.1031),
        frac(p[1] * 0.1031),
        frac(p[2] * 0.1031),
    ];
    let d = dot(q, [q[1] + 33.33, q[2] + 33.33, q[0] + 33.33]);
    q = [q[0] + d, q[1] + d, q[2] + d];
    frac((q[0] + q[1]) * q[2])
}

/// CPU oracle for the shared linear-HDR sky radiance: one field used by primary sky misses,
/// indirect diffuse/specular escape rays and dielectric reflection/transmission misses.
///
/// Mirror of `SkyRadiance` in `rt_path_trace.hlsl`; see the block comment above for the
/// physical model, art-directed assumptions and the NEE sun-disk energy anchor.
pub fn sky_radiance(constants: &PathTraceConstants, direction: [f32; 3]) -> [f32; 3] {
    let dir_len = dot(direction, direction).max(1e-12).sqrt();
    let d = [
        direction[0] / dir_len,
        direction[1] / dir_len,
        direction[2] / dir_len,
    ];
    let sun = normalize([
        constants.sun_direction[0],
        constants.sun_direction[1],
        constants.sun_direction[2],
    ]);
    let sun_y = sun[1];
    let relative_sun = saturate(constants.sun_direction[3] * (1.0 / SKY_RELATIVE_SUN_STRENGTH));
    let altitude = constants.camera_pos[1].max(0.0);
    let origin = [0.0, SKY_RG + altitude, 0.0];

    // Physical single scattering + MS fill (ported from SKY_REPLACE_PS::atmosphere).
    let atmosphere = sky_atmosphere(origin, d, sun);
    let mut radiance = [
        atmosphere[0] * relative_sun,
        atmosphere[1] * relative_sun,
        atmosphere[2] * relative_sun,
    ];

    // Art-directed day gradient in the cbuffer sky colours; fades out as the sun sets.
    let day = saturate(sun_y * 3.0 + 0.20) * relative_sun;
    let zenith = [
        constants.sky_zenith[0] * constants.sky_zenith[3],
        constants.sky_zenith[1] * constants.sky_zenith[3],
        constants.sky_zenith[2] * constants.sky_zenith[3],
    ];
    let horizon = [
        constants.sky_horizon[0] * constants.sky_horizon[3],
        constants.sky_horizon[1] * constants.sky_horizon[3],
        constants.sky_horizon[2] * constants.sky_horizon[3],
    ];
    let up_mix = saturate(d[1]);
    let shape = 0.55 + 0.45 * d[1] * d[1];
    for channel in 0..3 {
        radiance[channel] += lerp_scalar(horizon[channel], zenith[channel], up_mix) * shape * day;
    }

    // Sun disk: radiometrically tied to the NEE cone; hard edge so the visible solid angle
    // equals 2*pi*(1 - cosCone). Fades at the horizon like SKY_REPLACE_PS.
    let cos_cone = constants.sun_color[3].clamp(-1.0, 1.0);
    let mu = dot(d, sun);
    let disk = if cos_cone > 0.0 && mu >= cos_cone {
        1.0
    } else {
        0.0
    };
    let disk_scale = disk * saturate(sun_y * 20.0 + 0.5);
    let disk_radiance = sky_sun_disk_radiance(constants);
    for channel in 0..3 {
        radiance[channel] += disk_radiance[channel] * disk_scale;
    }

    // Forward glow around the sun (art-directed, ported from SKY_REPLACE_PS).
    let glow = saturate(mu).powf(400.0) * 0.8 * saturate(sun_y * 5.0 + 0.2) * relative_sun;
    let glow_tint = [1.0, 0.55, 0.25];
    for channel in 0..3 {
        radiance[channel] += glow_tint[channel] * glow;
    }

    // Warm twilight band hugging the horizon on the sun's side.
    let flat_dir = normalize([d[0] + 1e-5, 0.0, d[2] + 1e-5]);
    let flat_sun = normalize([sun[0] + 1e-5, 0.0, sun[2] + 1e-5]);
    let toward_sun = saturate(0.5 + 0.5 * dot(flat_dir, flat_sun));
    let twilight = saturate(1.0 - sun_y.abs() * 6.0) * toward_sun;
    let twilight_scale = twilight * (-(d[1].max(0.0)) * 6.0).exp() * 0.30 * relative_sun;
    let twilight_tint = [1.0, 0.35, 0.10];
    for channel in 0..3 {
        radiance[channel] += twilight_tint[channel] * twilight_scale;
    }

    // Night: fade to a dark blue sky with a sparse procedural star field.
    let night = saturate((-sun_y - 0.06) / 0.10);
    let night_base = 0.6 + 0.4 * saturate(d[1]);
    let star = sky_hash13([
        (d[0] * 420.0).floor(),
        (d[1] * 420.0).floor(),
        (d[2] * 420.0).floor(),
    ])
    .powf(90.0)
        * 1.2;
    let night_tint = [0.004, 0.008, 0.018];
    for channel in 0..3 {
        let night_sky = night_tint[channel] * night_base + star;
        radiance[channel] = lerp_scalar(radiance[channel], night_sky, night);
        radiance[channel] = radiance[channel].max(0.0);
    }
    radiance
}

/// CPU slab intersection against one scoped dynamic entity/particle proxy box.
///
/// P-021b: the shader no longer intersects proxy AABBs analytically — the boxes are instances of
/// the shared unit-cube BLAS in the main TLAS (see [`crate::accel`]). This CPU oracle remains as
/// the analytic reference the GPU probes compare TLAS proxy visibility against.
pub fn ray_aabb_intersect(
    origin: [f32; 3],
    dir: [f32; 3],
    min: [f32; 3],
    max: [f32; 3],
    t_min: f32,
    t_max: f32,
) -> Option<f32> {
    slab_interval(origin, dir, min, max, t_min, t_max)
}

fn slab_interval(
    origin: [f32; 3],
    dir: [f32; 3],
    min: [f32; 3],
    max: [f32; 3],
    t_min: f32,
    t_max: f32,
) -> Option<f32> {
    let mut t_near = t_min;
    let mut t_far = t_max;
    for axis in 0..3 {
        let d = if dir[axis].abs() < 1.0e-6 {
            if dir[axis] >= 0.0 { 1.0e-6 } else { -1.0e-6 }
        } else {
            dir[axis]
        };
        let inv = 1.0 / d;
        let a = (min[axis] - origin[axis]) * inv;
        let b = (max[axis] - origin[axis]) * inv;
        t_near = t_near.max(a.min(b));
        t_far = t_far.min(a.max(b));
        if t_near > t_far {
            return None;
        }
    }
    if t_near > 0.0 { Some(t_near) } else { None }
}

fn ggx_alpha(roughness: f32) -> f32 {
    (roughness * roughness).max(1e-4)
}

/// Isotropic GGX NDF. `roughness` is perceptual; the shader's `DistributionGgx` receives
/// `alpha = roughness^2` and squares it again internally, matching this function.
pub fn ggx_distribution(ndoth: f32, roughness: f32) -> f32 {
    let alpha = ggx_alpha(roughness);
    let a2 = alpha * alpha;
    let ndoth = ndoth.max(0.0);
    let denom = ndoth * ndoth * (a2 - 1.0) + 1.0;
    a2 / (std::f32::consts::PI * denom * denom).max(1e-8)
}

/// Smith G1 for GGX, matching the shader's alpha convention.
pub fn smith_g1(ndotx: f32, roughness: f32) -> f32 {
    let alpha = ggx_alpha(roughness);
    let a2 = alpha * alpha;
    let ndotx = ndotx.max(0.0);
    (2.0 * ndotx) / (ndotx + (a2 + (1.0 - a2) * ndotx * ndotx).sqrt()).max(1e-8)
}

/// Smith separable G2.
pub fn smith_g2(ndotv: f32, ndotl: f32, roughness: f32) -> f32 {
    smith_g1(ndotv, roughness) * smith_g1(ndotl, roughness)
}

/// GGX direct specular evaluated with an explicit `N·H`.
pub fn direct_specular_ndoth(
    ndotv: f32,
    ndotl: f32,
    ndoth: f32,
    vdoth: f32,
    roughness: f32,
    f0: f32,
) -> f32 {
    if ndotv <= 0.0 || ndotl <= 0.0 {
        return 0.0;
    }
    let d = ggx_distribution(ndoth, roughness);
    let f = fresnel_schlick(f0, vdoth);
    let g = smith_g2(ndotv, ndotl, roughness);
    d * f * g / (4.0 * ndotv * ndotl).max(1e-6)
}

/// PDF of the NDF-sampled GGX reflection direction with respect to solid angle around L.
pub fn ggx_reflection_pdf(ndoth: f32, vdoth: f32, roughness: f32) -> f32 {
    if vdoth <= 1e-6 || ndoth <= 0.0 {
        return 0.0;
    }
    ggx_distribution(ndoth, roughness) * ndoth / (4.0 * vdoth)
}

/// PCG32-style hash advance used by the prototype (exact shader mirror).
pub fn pcg_next(state: &mut u32) -> u32 {
    *state = state.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let word = ((*state >> ((*state >> 28) + 4)) ^ *state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

/// Uniform float in `[0,1)` from 24 high bits of `pcg_next`.
pub fn pcg_rand(state: &mut u32) -> f32 {
    (pcg_next(state) >> 8) as f32 * (1.0 / 16_777_216.0)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let len = dot(v, v).sqrt().max(1e-8);
    [v[0] / len, v[1] / len, v[2] / len]
}

fn tangent_frame(n: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let helper = if n[1].abs() < 0.999 {
        [0.0, 1.0, 0.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let t = normalize(cross(helper, n));
    let b = cross(n, t);
    (t, b)
}

/// CPU mirror of the shader's NDF-sampled GGX half vector.
pub fn sample_ggx_half_vector(n: [f32; 3], roughness: f32, u1: f32, u2: f32) -> [f32; 3] {
    let alpha = ggx_alpha(roughness);
    let a2 = alpha * alpha;
    let cos_theta = ((1.0 - u1) / (1.0 + (a2 - 1.0) * u1).max(1e-6))
        .clamp(0.0, 1.0)
        .sqrt();
    let sin_theta = (1.0 - cos_theta * cos_theta).clamp(0.0, 1.0).sqrt();
    let phi = 2.0 * std::f32::consts::PI * u2;
    let (t, b) = tangent_frame(n);
    normalize([
        t[0] * phi.cos() * sin_theta + b[0] * phi.sin() * sin_theta + n[0] * cos_theta,
        t[1] * phi.cos() * sin_theta + b[1] * phi.sin() * sin_theta + n[1] * cos_theta,
        t[2] * phi.cos() * sin_theta + b[2] * phi.sin() * sin_theta + n[2] * cos_theta,
    ])
}

/// CPU mirror of the GGX lobe throughput for one continuation ray.
///
/// Returns `(L, weight)` or `None` when the sample falls below the surface. `view` points from
/// the surface toward the previous vertex (the shader's `V`).
pub fn ggx_sample_direction(
    n: [f32; 3],
    view: [f32; 3],
    roughness: f32,
    f0: f32,
    u1: f32,
    u2: f32,
) -> Option<([f32; 3], f32)> {
    let h = sample_ggx_half_vector(n, roughness, u1, u2);
    let ndotv = dot(n, view).max(0.0);
    let vdoth = dot(view, h).max(0.0);
    let ndoth = dot(n, h).max(0.0);
    if ndotv <= 0.0 || vdoth <= 0.0 || ndoth <= 1e-5 {
        return None;
    }
    let incoming = [-view[0], -view[1], -view[2]];
    let dh = dot(incoming, h);
    let l = normalize([
        incoming[0] - 2.0 * dh * h[0],
        incoming[1] - 2.0 * dh * h[1],
        incoming[2] - 2.0 * dh * h[2],
    ]);
    let ndotl = dot(n, l);
    if ndotl <= 0.0 {
        return None;
    }
    let g = smith_g2(ndotv, ndotl, roughness);
    let f = fresnel_schlick(f0, vdoth);
    let weight = f * g * vdoth / (ndotv * ndoth).max(1e-6);
    Some((l, weight))
}

/// CPU mirror of `BlockFaceNormal` for tests and the design doc.
pub fn block_face_normal(point: [f32; 3], incoming_direction: [f32; 3]) -> [f32; 3] {
    let q = [
        point[0] - point[0].floor(),
        point[1] - point[1].floor(),
        point[2] - point[2].floor(),
    ];
    let edge = [
        q[0].min(1.0 - q[0]),
        q[1].min(1.0 - q[1]),
        q[2].min(1.0 - q[2]),
    ];
    let mut n = [0.0f32; 3];
    if edge[0] <= edge[1] && edge[0] <= edge[2] {
        n[0] = if q[0] < 0.5 { -1.0 } else { 1.0 };
    } else if edge[1] <= edge[2] {
        n[1] = if q[1] < 0.5 { -1.0 } else { 1.0 };
    } else {
        n[2] = if q[2] < 0.5 { -1.0 } else { 1.0 };
    }
    if dot(n, incoming_direction) > 0.0 {
        n = [-n[0], -n[1], -n[2]];
    }
    n
}

/// CPU worst-case ray/output budget for one frame of the prototype.
///
/// The [`Self::rays_per_pixel`] baseline counts two primary TLAS intersections, `max_bounces`
/// continuation rays, and shadow rays for `max_bounces + 1` opaque NEE vertices. The P-022b
/// bounded secondary dielectric transport adds a hard-capped number of extra intersection calls
/// and opaque NEE vertices; [`Self::rays_per_pixel_with_secondary_dielectrics`] includes them.
/// Both are arithmetic upper bounds: sky pixels and early terminations issue fewer rays. They are
/// not a measurement of RX 9070 XT throughput.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathTraceBudget {
    /// Internal render width.
    pub width: u32,
    /// Internal render height.
    pub height: u32,
    /// Indirect continuation count (`PathParams.x`).
    pub max_bounces: u32,
    /// Block lights present in the grid.
    pub light_count: u32,
}

impl PathTraceBudget {
    /// Pixel count.
    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    /// Four RGBA16F outputs (8 B each) at the internal resolution.
    pub fn output_bytes(&self) -> u64 {
        self.pixels() * PATH_TRACE_OUTPUTS as u64 * 8
    }

    /// Shadow rays per visited vertex (one sun + capped block lights).
    pub fn shadow_rays_per_vertex(&self) -> u64 {
        1 + u64::from(self.light_count.min(PATH_TRACE_LIGHT_MAX as u32))
    }

    /// Opaque-only baseline rays per pixel (2 primary intersections + continuations + shadow
    /// rays), before the P-022b secondary dielectric calls.
    pub fn rays_per_pixel(&self) -> u64 {
        2 + u64::from(self.max_bounces)
            + u64::from(self.max_bounces + 1) * self.shadow_rays_per_vertex()
    }

    /// Opaque-only baseline total rays for one frame.
    pub fn rays_per_frame(&self) -> u64 {
        self.pixels() * self.rays_per_pixel()
    }

    /// Rays per second needed to sustain `fps`.
    pub fn rays_per_second(&self, fps: f64) -> f64 {
        self.rays_per_frame() as f64 * fps
    }

    /// Worst-case rays per pixel including the bounded P-022b secondary dielectric transport.
    ///
    /// * Opaque primary: the last continuation may hit a dielectric surface, spending
    ///   [`SECONDARY_DIELECTRIC_TRACE_CALLS`] intersections and up to two opaque NEE vertices
    ///   instead of the one continuation intersection / one vertex. Earlier bounces stay opaque.
    /// * Dielectric primary: its reflection ray and post-exit transmission ray may both resolve a
    ///   secondary dielectric event, and its own exit loop costs up to
    ///   [`DIELECTRIC_MAX_EXIT_ITERATIONS`] probes. Each event can add up to two opaque NEE
    ///   vertices (reflected hit, transmitted hit).
    ///
    /// The result is `max(opaque path, dielectric primary path)`; there are no recursive
    /// dielectric entries because secondary outgoing branches trace only `Scene`/sky.
    pub fn rays_per_pixel_with_secondary_dielectrics(&self) -> u64 {
        let shadow = self.shadow_rays_per_vertex();
        let bounces = u64::from(self.max_bounces);
        let opaque = if bounces == 0 {
            2 + shadow
        } else {
            // 2 primary + (bounces - 1) opaque continuations + one dielectric continuation
            // plus primary, opaque, and two dielectric-NEE vertices.
            bounces + 1 + u64::from(SECONDARY_DIELECTRIC_TRACE_CALLS) + (bounces + 2) * shadow
        };
        let dielectric_primary = 2
            + u64::from(DIELECTRIC_MAX_EXIT_ITERATIONS)
            + 2 * u64::from(SECONDARY_DIELECTRIC_TRACE_CALLS)
            + 4 * shadow;
        opaque.max(dielectric_primary)
    }

    /// Worst-case total rays for one frame including bounded secondary dielectric transport.
    pub fn rays_per_frame_with_secondary_dielectrics(&self) -> u64 {
        self.pixels() * self.rays_per_pixel_with_secondary_dielectrics()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::materials::FLAG_GLASS;

    #[test]
    fn constants_block_is_fourteen_float4s_and_encodes_little_endian() {
        assert_eq!(CONSTANT_FLOAT4_ROWS, 18);
        assert_eq!(CONSTANT_FLOATS, 72);
        assert_eq!(CONSTANT_BYTES, 288);
        assert_eq!(std::mem::size_of::<PathTraceConstants>(), CONSTANT_BYTES);
        let mut constants = PathTraceConstants::default();
        constants.set_viewport(1280, 720);
        constants.set_counts(7, 3);
        assert_eq!(
            constants.viewport,
            [1280.0, 720.0, 1.0 / 1280.0, 1.0 / 720.0]
        );
        assert_eq!(constants.counts, [7.0, 3.0, 0.0, 0.0]);
        let floats = constants.to_floats();
        assert_eq!(floats[0..4], constants.viewport);
        assert_eq!(floats[52..56], constants.light_params);
        let bytes = constants.to_bytes();
        for (index, value) in floats.iter().enumerate() {
            assert_eq!(&bytes[index * 4..index * 4 + 4], &value.to_le_bytes());
        }
    }

    #[test]
    fn constants_field_names_match_the_hlsl_contract() {
        let source =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for name in [
            "PathTraceConstants",
            "Viewport",
            "CameraPos",
            "CameraRight",
            "CameraUp",
            "CameraForward",
            "SunDirection",
            "SunColor",
            "SkyZenith",
            "SkyHorizon",
            "PathParams",
            "SurfaceDefaults",
            "SurfaceParams",
            "Counts",
            "LightParams",
            "CameraInvViewProj",
        ] {
            assert!(source.contains(name), "shader missing cbuffer field {name}");
        }
        for binding in [
            "RaytracingAccelerationStructure Scene : register(t0);",
            "RaytracingAccelerationStructure WaterScene : register(t1);",
            "StructuredBuffer<float4> Materials : register(t2);",
            "StructuredBuffer<float4> LightData : register(t3);",
            "StructuredBuffer<uint> LightGrid : register(t4);",
            "StructuredBuffer<uint> MaterialData : register(t5);",
            "StructuredBuffer<float4> EntityBoxes : register(t6);",
            "#define RT_PATH_PROXY_INSTANCE_TAG 0x59585250u",
            "const bool isProxy = !waterFamily && inst.reserved0 == RT_PATH_PROXY_INSTANCE_TAG;",
            "result.proxy = true;",
            "void ResolveProxySurface(",
            "void ResolveHitSurface(",
            "if (attributes.proxy)",
            "RWTexture2D<float4> OutDirectDiffuse : register(u0);",
            "RWTexture2D<float4> OutIndirectDiffuse : register(u1);",
            "RWTexture2D<float4> OutDirectSpecular : register(u2);",
            "RWTexture2D<float4> OutIndirectSpecular : register(u3);",
        ] {
            assert!(
                source.contains(binding),
                "shader missing binding: {binding}"
            );
        }
        assert!(source.contains("[shader(\"raygeneration\")]\nvoid PathTraceRayGen()"));
        assert!(source.contains("instance = InstanceID() + 1u"));
        assert!(source.contains("payload.t = RayTCurrent()"));
        assert!(source.contains("payload.t = -1.0;"));
        assert!(source.contains("bounce < maxBounces"));
        assert!(source.contains("LookupLabPbrAlbedo(P, blockAlbedo, blockFlags)"));
        assert!(source.contains("flagsOffset = MaterialData[8]"));
        assert!(source.contains("roughnessCode = (blockFlags >> 8u)"));
        assert!(source.contains("metalCode = (blockFlags >> 16u)"));
        assert!(source.contains("emissiveCode = (blockFlags >> 20u)"));
        // P-021b: the analytic primary-only proxy intersection is gone; proxies are main-TLAS
        // cube instances identified through the hit-attribute instance table.
        assert!(
            !source.contains("IntersectEntityBoxes"),
            "the analytic proxy AABB primary path must not remain (double hits / primary-only)"
        );
        assert!(!source.contains("useEntity"));
        assert!(!source.contains("entityHit"));
        assert!(source.contains("if (!opaqueHit && !waterHit)"));
        // RR 1.2.1 albedo-free contract: primary emission is additive and must not enter a
        // signal that is multiplied by the first-bounce guide after denoising.
        assert!(
            !source.contains("directDiffuse += emission"),
            "primary emission must not be baked into an RR signal that re-applies the guide"
        );
        for token in [
            "void AddDirectPrimary(",
            "dDiffuse += (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;",
            "dSpecular += sunIrradiance * ndl * DirectSpecularWithoutF0(N, V, L, roughness);",
            "float DirectSpecularWithoutF0(",
            "if (bounce > 0) weight *= FresnelSchlick(f0.x, vdoth);",
            "if (bounce > 0) throughput *= albedo / max(1.0 - pSpec, 1e-4);",
            "else throughput *= 1.0 / max(1.0 - pSpec, 1e-4);",
            "AddDirectPrimary(P, N, -primary, roughness, primaryExtras.ao, primaryExtras.sss, true,",
            "primaryDiffuseAlbedo = albedo;",
            "primarySpecularF0 = f0.x;",
            // Coloured-metal F0 slice: the full resolved RGB F0 goes to the u9 specular guide;
            // the scalar f0.x above stays only in the legacy payload / u6 alpha fallback.
            "primarySpecularF0RGB = f0;",
            "OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);",
            "EncodePrimaryGuide(primaryDiffuseAlbedo, primarySpecularF0, guideLow, guideHigh);",
            "float firstContinuationDistance = RT_PATH_RR_HIT_DISTANCE_MISS;",
            "firstContinuationDistance = (next.instance != 0u) ? next.t : RT_PATH_RR_HIT_DISTANCE_MISS;",
            "#define RT_PATH_RR_HIT_DISTANCE_MISS 65504.0",
            "OutIndirectDiffuse[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);",
            "OutIndirectSpecular[pix] = float4(0.0, 0.0, 0.0, RT_PATH_RR_HIT_DISTANCE_MISS);",
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);",
            "uint PrimaryGuidePayload(float3 diffuseAlbedo, float specularF0)",
            "float GuideHalfValue(uint code)",
        ] {
            assert!(
                source.contains(token),
                "shader missing RR albedo-free contract token: {token}"
            );
        }
        // Sun NEE must evaluate cosine and BRDF at the sampled cone direction, not at the
        // cone centre with a visibility-only scalar (the legacy mask shortcut).
        assert!(source.contains("float3 SampleSunDirection("));
        assert!(source.contains("const float ndl = saturate(dot(N, L));"));
        assert!(source.contains("DirectSpecular(N, V, L, roughness, f0.x)"));
        assert!(!source.contains("float SunVisibility("));
        for token in [
            "static const float WATER_IOR = 1.33;",
            "static const float GLASS_IOR = 1.50;",
            "static const float ICE_IOR = 1.31;",
            "static const float WATER_ROUGHNESS = 0.02;",
            "static const float GLASS_ROUGHNESS = 0.06;",
            "static const float ICE_ROUGHNESS = 0.16;",
            "static const float3 STAINED_GLASS_ABSORPTION = float3(0.08, 0.07, 0.06);",
            "static const float3 ICE_ABSORPTION = float3(0.10, 0.05, 0.025);",
            "static const float ICE_MAX_THICKNESS = 2.0;",
            "#define RT_PATH_OPTICAL_CLASS_SHIFT 4u",
            "#define RT_PATH_OPTICAL_CLASS_MASK 0xFu",
            "#define RT_PATH_OPTICAL_WATER 2u",
            "#define RT_PATH_OPTICAL_FLOWING_WATER 3u",
            "#define RT_PATH_OPTICAL_GLASS 4u",
            "#define RT_PATH_OPTICAL_STAINED_GLASS 5u",
            "#define RT_PATH_OPTICAL_ICE 6u",
            "#define RT_PATH_DIELECTRIC_MAX_EXIT 4",
            "struct DielectricOptics",
            "uint ResolveOpticalClass(uint blockFlags, bool hasBlock)",
            "DielectricOptics SelectDielectricOptics(uint blockFlags, bool hasBlock)",
            "uint OpticalMediumFamily(uint opticalClass)",
            "bool ExitMatchesPrimaryMedium(uint entryClass, float3 Pe, float3 Ne)",
            "const bool hasExitBlock = LookupLabPbrAlbedo(Pe + Ne * 0.01, exitAlbedo, exitFlags);",
            "float DielectricFresnel(float eta, float cosI)",
            "bool RefractDirection(",
            "float3 AbsorbThrough(",
            "const float3 waterFallback = BlockFaceNormal(P, primary);",
            "const DielectricOptics optics = SelectDielectricOptics(blockFlags, hasBlock);",
            "const float F = clamp(DielectricFresnel(1.0 / ior, cosI), 0.0, 1.0);",
            // Water/glass first-interface Fresnel is the first-bounce guide now: the reflection
            // and transmission radiance are demodulated by F and (1-F) and re-applied after RR.
            "primaryDiffuseAlbedo = float3(1.0 - F, 1.0 - F, 1.0 - F);",
            "primarySpecularF0 = F;",
            "primarySpecularF0RGB = float3(F, F, F);",
            "directSpecular += radiance;",
            "directDiffuse += radiance;",
            "PathPayload exitHit = MakePayload();",
            "exitOrigin = Pe - Ne * RT_PATH_BIAS;",
            "exitOrigin = Pe + Ne * RT_PATH_BIAS;",
            "exitDistance += exitHit.t;",
            "if (!ExitMatchesPrimaryMedium(optics.opticalClass, Pe, Ne))",
            "const float exitF = clamp(DielectricFresnel(ior, cosExit), 0.0, 1.0);",
            "exitTransmission = 1.0 - exitF;",
            "internalBounce < RT_PATH_DIELECTRIC_MAX_EXIT",
            "if (loopCompleted || blockedByOtherMedium)",
            "radiance = AbsorbThrough(radiance, exitDistance, sigma, maxThickness);",
            "radiance *= exitTransmission;",
        ] {
            assert!(
                source.contains(token),
                "shader missing dielectric transport token: {token}"
            );
        }
        // No hardcoded +Y dielectric face normal may remain: water and glass both resolve the
        // real hit-attribute normal or the block-face geometric fallback.
        assert!(!source.contains("isGlass ? BlockFaceNormal(P, primary)"));
        assert!(!source.contains(": float3(0.0, 1.0, 0.0);"));
    }

    #[test]
    fn primary_guide_side_channel_is_a_normal_half_roundtrip() {
        // Every guide code maps to a normal binary16 pattern (exponent 1..30, never a denormal
        // or NaN/Inf) and back; storing f16tof32(word) into RGBA16F and reading f32tof16(value)
        // therefore recovers the word exactly, which is what the shader <-> Java contract needs.
        fn f16_to_f32(bits: u16) -> f32 {
            let sign = u32::from(bits & 0x8000) << 16;
            let exponent = u32::from((bits >> 10) & 31);
            let mantissa = u32::from(bits & 1023);
            assert!(
                (1..=30).contains(&exponent),
                "test helper expects normal half"
            );
            f32::from_bits(sign | ((exponent + 112) << 23) | (mantissa << 13))
        }
        fn f32_to_f16_bits(value: f32) -> u16 {
            let bits = value.to_bits();
            let sign = ((bits >> 16) & 0x8000) as u16;
            let exponent = ((bits >> 23) & 0xFF) as u32;
            let mantissa = ((bits & 0x7F_FFFF) >> 13) as u16;
            assert!(
                (113..=142).contains(&exponent),
                "test helper expects normal half"
            );
            sign | (((exponent - 112) as u16) << 10) | mantissa
        }
        for code in 0..PRIMARY_GUIDE_CODE_COUNT {
            let word = guide_word_from_code(code);
            if code == 0 {
                assert_eq!(word, 0, "code 0 must be the zero alpha word (sky payload)");
            } else {
                let exponent = (word >> 10) & 31;
                assert!(
                    (1..=30).contains(&exponent),
                    "code {code} produced exponent {exponent}"
                );
                assert_eq!(f32_to_f16_bits(f16_to_f32(word)), word);
            }
            assert_eq!(guide_code_from_word(word), code);
        }

        // Sky is the reserved sentinel and is never produced by a surface guide.
        assert_eq!(primary_guide_from_words(sky_guide_words()), None);
        assert_eq!(sky_guide_words(), [0, 0]);
        let white = primary_guide_payload([1.0, 1.0, 1.0], 1.0);
        assert_eq!(white, 0x7FFF_FFFF);
        let white_decoded = primary_guide_from_words(primary_guide_words(white)).unwrap();
        assert!(white_decoded.diffuse_albedo.iter().all(|v| *v > 0.99));
        assert!(white_decoded.specular_f0 > 0.98);

        let guide = primary_guide_from_words(primary_guide_words(primary_guide_payload(
            [0.72, 0.66, 0.55],
            0.04,
        )))
        .expect("a surface guide must not collide with the sky sentinel");
        for (got, want) in guide.diffuse_albedo.iter().zip([0.72, 0.66, 0.55]) {
            assert!((got - want).abs() <= 0.5 / 255.0 + 1e-6, "{got} vs {want}");
        }
        assert!((guide.specular_f0 - 0.04).abs() <= 0.5 / 127.0 + 1e-6);
    }

    #[test]
    fn albedo_free_primary_signals_reconstruct_full_radiance_after_guide_reapply() {
        // CPU pin for denoising.md 5.1.1: the raw direct signal is independent of the
        // first-bounce albedo/F0, and signal * decoded guide equals the full albedo-modulated
        // reference. This is the exact algebra the shader + Java composite implement.
        const PI: f32 = std::f32::consts::PI;
        let irradiance = 3.2f32;
        let ndl = 0.7f32;
        let dd_signal = irradiance * ndl / PI;
        let lobe = 0.12f32;
        let ds_signal = irradiance * ndl * lobe;
        let first_albedos = [[0.8, 0.8, 0.8], [0.2, 0.5, 0.9]];
        let mut seen_dd = Vec::new();
        let mut seen_ds = Vec::new();
        for (albedo, f0) in [(first_albedos[0], 0.04f32), (first_albedos[1], 0.5f32)] {
            // The shader's direct signal has no first-bounce factor.
            let dd_raw = [dd_signal; 3];
            let ds_raw = ds_signal;
            let guide =
                primary_guide_from_words(primary_guide_words(primary_guide_payload(albedo, f0)))
                    .unwrap();
            for channel in 0..3 {
                let raw = dd_raw[channel];
                let full = albedo[channel];
                let reference = full * irradiance * ndl / PI;
                let reapply = raw * guide.diffuse_albedo[channel];
                assert!(
                    (raw - dd_signal).abs() < 1e-7,
                    "raw direct diffuse must not depend on first-bounce albedo"
                );
                assert!(
                    (reapply - reference).abs() <= dd_signal / 255.0 + 1e-6,
                    "re-applied diffuse {reapply} vs full reference {reference}"
                );
            }
            let reference = f0 * ds_signal;
            let reapply = ds_raw * guide.specular_f0;
            assert!((reapply - reference).abs() <= ds_signal / 127.0 + 1e-6);
            seen_dd.push(dd_raw);
            seen_ds.push(ds_raw);
        }
        assert_eq!(
            seen_dd[0], seen_dd[1],
            "different albedos must share one raw DD signal"
        );
        assert_eq!(
            seen_ds[0], seen_ds[1],
            "different F0 must share one raw DS signal"
        );

        // Subsequent-bounce albedo stays in the indirect signal: bounce 0 throughput has no
        // first-bounce albedo, bounce 1 multiplies the bounce-vertex albedo. The guide is
        // re-applied once afterwards, reconstructing first * bounce * L.
        let bounce_albedo = [0.3f32, 0.6, 0.2];
        let bounce_radiance = [1.5f32, 1.2, 0.9];
        let mut raw_indirect = Vec::new();
        for first in first_albedos {
            let throughput_bounce0 = [1.0f32; 3];
            let throughput_bounce1 = [
                throughput_bounce0[0] * bounce_albedo[0],
                throughput_bounce0[1] * bounce_albedo[1],
                throughput_bounce0[2] * bounce_albedo[2],
            ];
            let signal: [f32; 3] = [
                throughput_bounce1[0] * bounce_radiance[0],
                throughput_bounce1[1] * bounce_radiance[1],
                throughput_bounce1[2] * bounce_radiance[2],
            ];
            let guide =
                primary_guide_from_words(primary_guide_words(primary_guide_payload(first, 0.04)))
                    .unwrap();
            for channel in 0..3 {
                let reapply = signal[channel] * guide.diffuse_albedo[channel];
                let reference = first[channel] * bounce_albedo[channel] * bounce_radiance[channel];
                assert!(
                    (reapply - reference).abs() <= signal[channel] / 255.0 + 1e-6,
                    "re-applied indirect {reapply} vs reference {reference}"
                );
            }
            raw_indirect.push(signal);
        }
        assert_eq!(
            raw_indirect[0], raw_indirect[1],
            "first-bounce albedo must be absent from the raw indirect signal"
        );
    }

    #[test]
    fn guide_side_channel_source_contract_is_pinned_across_shader_and_java() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_GUIDE_CODE_COUNT 61440u",
            "#define RT_PATH_GUIDE_HALF_CODES 30720u",
            "if (code == 0u) return 0u; // zero alpha = sky/uncovered",
            "return f16tof32(GuideWordFromCode(code));",
            "max(r | (g << 8u) | (b << 16u) | (s << 24u), 1u)",
            "lowAlpha = GuideHalfValue(payload % RT_PATH_GUIDE_CODE_COUNT);",
            "highAlpha = GuideHalfValue(payload / RT_PATH_GUIDE_CODE_COUNT);",
        ] {
            assert!(
                shader.contains(token),
                "shader missing guide token: {token}"
            );
        }
        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        for token in [
            "static const uint GUIDE_CODE_COUNT = 61440u;",
            "static const uint GUIDE_HALF_CODES = 30720u;",
            "if (word == 0u) return 0u;",
            "uint GuideCodeFromValue(float v)",
            "return GuideCodeFromWord(f32tof16(v) & 0xFFFFu);",
            "bool DecodePrimaryGuide(float lowValue, float highValue,",
            "bool covered = DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);",
            "float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);",
            "specularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(p, 0)));",
            "float3 diffuse = NonNeg(dd.rgb + id.rgb) * diffuseAlbedo;",
            "float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;",
        ] {
            assert!(
                java_pass.contains(token),
                "Java composite missing guide token: {token}"
            );
        }
        // The guide layout must be identical on both sides of the alpha side channel.
        let cpu_sample = [0.72f32, 0.66, 0.55];
        let payload = primary_guide_payload(cpu_sample, 0.04);
        assert_eq!(
            payload & 255,
            u32::from((cpu_sample[0] * 255.0f32).round() as u8)
        );
        assert_eq!(
            (payload >> 8) & 255,
            u32::from((cpu_sample[1] * 255.0f32).round() as u8)
        );
        assert_eq!(
            (payload >> 16) & 255,
            u32::from((cpu_sample[2] * 255.0f32).round() as u8)
        );
        assert_eq!((payload >> 24) & 127, 5);
    }

    #[test]
    fn dedicated_primary_guide_texel_roundtrip_and_sentinel() {
        // The dedicated RGBA8 guide separates coverage from value: bit 7 of alpha is the coverage
        // flag and only the all-zero texel (bit 7 clear) is the sky/uncovered sentinel.
        for alpha in 0..PRIMARY_GUIDE_COVERED_BIT {
            assert_eq!(
                primary_guide_from_texel([255, 255, 255, alpha]),
                None,
                "alpha {alpha} has the coverage bit clear and must decode as sky"
            );
        }
        // A covered hit always sets bit 7, even for a black diffuse guide with zero F0, so it can
        // never collide with the sky sentinel.
        let black = primary_guide_texel([0.0, 0.0, 0.0], 0.0);
        assert_eq!(black, [0, 0, 0, 128]);
        let black_decoded = primary_guide_from_texel(black).expect("covered black guide");
        assert_eq!(black_decoded.diffuse_albedo, [0.0, 0.0, 0.0]);
        assert_eq!(black_decoded.specular_f0, 0.0);
        // Quantization matches the legacy in-band payload width (diffuse 8-bit, scalar F0 7-bit).
        for (albedo, f0) in [
            ([0.72, 0.66, 0.55], 0.04),
            ([1.0, 1.0, 1.0], 1.0),
            ([0.2, 0.5, 0.9], 0.5),
        ] {
            let texel = primary_guide_texel(albedo, f0);
            assert_eq!(texel[3] & PRIMARY_GUIDE_COVERED_BIT, 128);
            let guide = primary_guide_from_texel(texel).expect("covered guide");
            for (got, want) in guide.diffuse_albedo.iter().zip(albedo) {
                assert!((got - want).abs() <= 0.5 / 255.0 + 1e-6, "{got} vs {want}");
            }
            assert!((guide.specular_f0 - f0).abs() <= 0.5 / 127.0 + 1e-6);
        }
        // All 128 F0 codes round-trip independently of the coverage bit.
        for s in 0..=127u8 {
            let guide = primary_guide_from_texel([0, 0, 0, PRIMARY_GUIDE_COVERED_BIT | s])
                .expect("covered F0 code");
            assert!((guide.specular_f0 - f32::from(s) / 127.0).abs() < 1e-6);
        }
        assert_eq!(primary_guide_texel([1.0; 3], 1.0), [255, 255, 255, 255]);
        assert_eq!(primary_guide_from_texel([0, 0, 0, 0]), None);
        assert_eq!(
            primary_guide_from_texel([0, 0, 0, 255])
                .unwrap()
                .specular_f0,
            1.0
        );
    }

    #[test]
    fn dedicated_primary_guide_channel_is_pinned_across_shader_java_and_native() {
        // R-002/F-011-A round 17: the first-bounce guide travels on a dedicated full-resolution
        // RGBA8_UNORM texture (u6) that RR never touches, so broad coverage no longer depends on
        // the RR provider preserving the in-band direct alpha. The legacy alpha decoding remains
        // only as the PT_GUIDE_DEDICATED=0 fallback.
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "RWTexture2D<float4> OutPrimaryGuide : register(u6);",
            "#define RT_PATH_GUIDE_COVERED_BIT 128u",
            "float4 PrimaryGuideDedicated(float3 diffuseAlbedo, float specularF0)",
            "const uint s = RT_PATH_GUIDE_COVERED_BIT | (uint)round(saturate(specularF0) * 127.0);",
            "return float4(a, float(s) / 255.0);",
            "void WritePrimaryGuide(uint2 pix, float3 diffuseAlbedo, float specularF0)",
            "OutPrimaryGuide[pix] = PrimaryGuideDedicated(diffuseAlbedo, specularF0);",
            "OutPrimaryGuide[pix] = zero;",
            "WritePrimaryGuide(pix, primaryDiffuseAlbedo, primarySpecularF0);",
            // The legacy in-band packing is kept for the fallback only.
            "EncodePrimaryGuide(primaryDiffuseAlbedo, primarySpecularF0, guideLow, guideHigh);",
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
        ] {
            assert!(
                shader.contains(token),
                "shader missing dedicated-guide token: {token}"
            );
        }
        // The dedicated guide is written on every covered primary path (opaque/proxy and the
        // dielectric/water branch) and cleared on sky; the raygen has exactly two covered writes.
        assert_eq!(
            shader
                .matches("WritePrimaryGuide(pix, primaryDiffuseAlbedo, primarySpecularF0);")
                .count(),
            2,
            "opaque/proxy and water/glass primary branches must both write the dedicated guide"
        );
        assert_eq!(
            shader.matches("OutPrimaryGuide[pix] = zero;").count(),
            1,
            "sky/uncovered writes the all-zero sentinel exactly once"
        );

        let dispatch_source = include_str!("path_trace.rs");
        for token in [
            "PATH_TRACE_GUIDE_PRIMARY_UAV",
            "pipeline.primary_guide()",
            "writer.write_texture_uav(",
            "context.transition_texture(guide_primary, ResourceUse::UnorderedAccess)?;",
            "context.transition_texture(guide_primary, ResourceUse::ShaderRead)?;",
        ] {
            assert!(
                dispatch_source.contains(token),
                "path_trace dispatch missing dedicated-guide token: {token}"
            );
        }
        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub const PATH_TRACE_GUIDE_PRIMARY_UAV: u32 = 6;",
            "guide_primary: Option<Texture>,",
            "pub fn primary_guide(&self) -> Option<&Texture>",
            "self.guide_primary = Some(primary);",
            "GpuFormat::try_new(6)?",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing dedicated-guide token: {token}"
            );
        }

        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        for token in [
            "Texture2D<float4> PrimaryGuide : register(t5);",
            "bool DecodeDedicatedGuide(float4 guide, out float3 diffuseAlbedo, out float specularF0)",
            "uint a = (uint)round(saturate(guide.a) * 255.0);",
            "if ((a & 128u) == 0u) return false;",
            "diffuseAlbedo = saturate(guide.rgb);",
            "specularF0 = float(a & 127u) / 127.0;",
            "DecodeDedicatedGuide(PrimaryGuide.Load(int3(p, 0)), diffuseAlbedo, specularF0Scalar)",
            "#if PT_GUIDE_DEDICATED",
            "DecodePrimaryGuide(dd.a, ds.a, diffuseAlbedo, specularF0Scalar);",
            "Dx12Native.dx12RtPathTraceGuideCopy(ctx, guideTexture.handle())",
            "GpuFormat.RGBA8_UNORM",
        ] {
            assert!(
                java_pass.contains(token),
                "Java preview missing dedicated-guide token: {token}"
            );
        }

        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "fn rt_path_trace_copy_guide(",
            "pub(crate) fn rt_path_trace_copy_guide(ctx: u64, guide_texture: u64)",
            "pipeline.primary_guide()",
            "copy_texture_to_texture(",
            "dx12RtPathTraceGuideCopy",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing dedicated-guide token: {token}"
            );
        }
        let exports = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/exports/w4.rs"
        ))
        .expect("read the Rust native W4 exports");
        assert!(exports.contains("Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceGuideCopy"));
        let native_java = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        ))
        .expect("read Dx12Native.java");
        assert!(native_java.contains(
            "public static native boolean dx12RtPathTraceGuideCopy(long ctx, long guideTexHandle);"
        ));
    }

    #[test]
    fn path_payload_layout_is_24_bytes_within_dxr_limits() {
        assert_eq!(PATH_TRACE_PAYLOAD_BYTES, 24);
        assert!(
            PATH_TRACE_PAYLOAD_BYTES <= 32,
            "DXR payload limit is 32 bytes"
        );
        assert_eq!(std::mem::size_of::<PathPayloadLayout>(), 24);
        assert_eq!(std::mem::align_of::<PathPayloadLayout>(), 4);
        assert_eq!(
            std::mem::offset_of!(PathPayloadLayout, instance_plus_one),
            0
        );
        assert_eq!(std::mem::offset_of!(PathPayloadLayout, primitive_index), 4);
        assert_eq!(std::mem::offset_of!(PathPayloadLayout, barycentrics), 8);
        assert_eq!(std::mem::offset_of!(PathPayloadLayout, t), 16);
        assert_eq!(std::mem::offset_of!(PathPayloadLayout, atlas_footprint), 20);

        let payload = PathPayloadLayout {
            instance_plus_one: 7,
            primitive_index: 11,
            barycentrics: [0.25, 0.5],
            t: 3.5,
            atlas_footprint: -1.0,
        };
        // SAFETY: `payload` is a live, plain-old-data value and the slice covers exactly its bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&payload as *const PathPayloadLayout).cast::<u8>(),
                std::mem::size_of::<PathPayloadLayout>(),
            )
        };
        assert_eq!(&bytes[0..4], &7u32.to_le_bytes());
        assert_eq!(&bytes[4..8], &11u32.to_le_bytes());
        assert_eq!(&bytes[8..12], &0.25f32.to_le_bytes());
        assert_eq!(&bytes[12..16], &0.5f32.to_le_bytes());
        assert_eq!(&bytes[16..20], &3.5f32.to_le_bytes());
        assert_eq!(&bytes[20..24], &(-1.0f32).to_le_bytes());

        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "struct PathPayload",
            "uint instance;",
            "uint primitive_index;",
            "float2 barycentrics;",
            "float t;",
            "float atlas_footprint;",
            "PathPayload MakePayload()",
            "payload.instance = InstanceID() + 1u;",
            "payload.primitive_index = PrimitiveIndex();",
            "payload.barycentrics = attr.barycentrics;",
            "payload.t = RayTCurrent();",
            "payload.atlas_footprint = -1.0;",
        ] {
            assert!(
                shader.contains(token),
                "shader missing expanded PathPayload token: {token}"
            );
        }
    }

    #[test]
    fn hit_attribute_srv_and_shading_contract_is_pinned() {
        use crate::rtpso::{
            PATH_TRACE_ATLAS_SRV, PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE,
            PATH_TRACE_ATTRIBUTE_RECORD_STRIDE, PATH_TRACE_DESCRIPTORS, PATH_TRACE_EMISSIVE_SRV,
            PATH_TRACE_GUIDE_ALBEDO_UAV, PATH_TRACE_GUIDE_NORMAL_UAV, PATH_TRACE_GUIDE_PRIMARY_UAV,
            PATH_TRACE_MAIN_ATTRIBUTE_DATA, PATH_TRACE_MAIN_ATTRIBUTE_INSTANCES,
            PATH_TRACE_NORMAL_SRV, PATH_TRACE_PRIMARY_EMISSION_UAV,
            PATH_TRACE_ROOT_ATTRIBUTE_COUNTS, PATH_TRACE_ROOT_LABPBR_FLAGS,
            PATH_TRACE_ROOT_WATER_BOUNDS, PATH_TRACE_RR_GUIDE_DIFFUSE_UAV,
            PATH_TRACE_RR_GUIDE_NORMAL_UAV, PATH_TRACE_RR_GUIDE_SPECULAR_UAV,
            PATH_TRACE_SPECULAR_SRV, PATH_TRACE_SRV_COUNT, PATH_TRACE_UAV_BASE,
            PATH_TRACE_UAV_COUNT, PATH_TRACE_WATER_ATTRIBUTE_DATA,
            PATH_TRACE_WATER_ATTRIBUTE_INSTANCES, PATH_TRACE_WATER_BOUNDS_DWORDS,
        };
        assert_eq!(PATH_TRACE_SRV_COUNT, 15);
        assert_eq!(PATH_TRACE_MAIN_ATTRIBUTE_DATA, 7);
        assert_eq!(PATH_TRACE_MAIN_ATTRIBUTE_INSTANCES, 8);
        assert_eq!(PATH_TRACE_WATER_ATTRIBUTE_DATA, 9);
        assert_eq!(PATH_TRACE_WATER_ATTRIBUTE_INSTANCES, 10);
        assert_eq!(PATH_TRACE_ATLAS_SRV, 11);
        assert_eq!(PATH_TRACE_SPECULAR_SRV, 12);
        assert_eq!(PATH_TRACE_NORMAL_SRV, 13);
        assert_eq!(PATH_TRACE_EMISSIVE_SRV, 14);
        assert_eq!(PATH_TRACE_UAV_BASE, 15);
        assert_eq!(PATH_TRACE_UAV_COUNT, 11);
        assert_eq!(PATH_TRACE_GUIDE_NORMAL_UAV, 4);
        assert_eq!(PATH_TRACE_GUIDE_ALBEDO_UAV, 5);
        assert_eq!(PATH_TRACE_GUIDE_PRIMARY_UAV, 6);
        assert_eq!(PATH_TRACE_RR_GUIDE_NORMAL_UAV, 7);
        assert_eq!(PATH_TRACE_RR_GUIDE_DIFFUSE_UAV, 8);
        assert_eq!(PATH_TRACE_RR_GUIDE_SPECULAR_UAV, 9);
        assert_eq!(PATH_TRACE_PRIMARY_EMISSION_UAV, 10);
        assert_eq!(PATH_TRACE_DESCRIPTORS, 26);
        assert_eq!(PATH_TRACE_ROOT_ATTRIBUTE_COUNTS, 3);
        assert_eq!(PATH_TRACE_ROOT_LABPBR_FLAGS, 4);
        assert_eq!(PATH_TRACE_ROOT_WATER_BOUNDS, 5);
        assert_eq!(PATH_TRACE_WATER_BOUNDS_DWORDS, 8);
        assert_eq!(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE, 112);
        assert_eq!(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE, 16);

        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "cbuffer PathTraceHitAttributeCounts : register(b1)",
            "uint4 HitAttributeInstanceCounts;",
            "struct HitAttributeRecord",
            "float4 uv01;",
            "float4 uv23;",
            "float4 lightmap01;",
            "float4 lightmap23;",
            "float4 brightness;",
            "float4 rgb;",
            "float4 normal;",
            "struct HitAttributeInstance",
            "uint first_face;",
            "uint face_count;",
            "StructuredBuffer<HitAttributeRecord> HitAttributes : register(t7);",
            "StructuredBuffer<HitAttributeInstance> HitAttributeInstances : register(t8);",
            "StructuredBuffer<HitAttributeRecord> WaterHitAttributes : register(t9);",
            "StructuredBuffer<HitAttributeInstance> WaterHitAttributeInstances : register(t10);",
            "Texture2D<float4> BlockAtlas : register(t11);",
            "cbuffer PathTraceLabPbrFlags : register(b2)",
            "uint4 LabPbrAtlasFlags;",
            "Texture2D<float4> BlockSpecularAtlas : register(t12);",
            "Texture2D<float4> BlockNormalAtlas : register(t13);",
            "Texture2D<float4> BlockEmissiveAtlas : register(t14);",
            "float4 LabPbrLoad(int2 texel, uint mip, int2 maximum, uint atlasKind)",
            "float4 LabPbrBilinear(float2 uv, uint width, uint height, uint mip, uint atlasKind)",
            "float4 LabPbrSampleFiltered(float2 uv, float lod, uint width, uint height, uint mipCount,",
            "float4 LabPbrSampleEmissiveSidecar(HitAttributesSample attributes, float atlasFootprint,",
            "LabPbrTexel SampleLabPbrSidecars(HitAttributesSample attributes, float atlasFootprint)",
            "void ApplyLabPbrTextures(HitAttributesSample attributes, float atlasFootprint, inout float3 N,",
            "if ((LabPbrAtlasFlags.x & 1u) != 0u)",
            "if ((LabPbrAtlasFlags.x & 2u) != 0u)",
            "if ((LabPbrAtlasFlags.x & 4u) != 0u)",
            "result.roughness = clamp((1.0 - smoothness) * (1.0 - smoothness), 0.04, 1.0);",
            "const float gByte = s.g * 255.0;",
            "result.f0 = saturate(s.g * 0.08);",
            "result.emissive = (rawEmissive >= 0.9995) ? 0.0 : saturate(rawEmissive);",
            "const float z = sqrt(saturate(1.0 - dot(xy, xy)));",
            "result.ao = saturate(n.b);",
            "const float3 perturbed = normalize(lerp(N, mapped, 0.35));",
            "if (dot(perturbed, N) > 0.05) N = perturbed;",
            // P-021b: every hit family resolves its material through ResolveHitSurface, which
            // keeps the LoadMaterial -> atlas -> LabPBR chain for terrain and flat proxy shading
            // for dynamic TLAS proxy cubes.
            "ResolveHitSurface(P, primaryInstance, primaryAttributes, surfaceFootprint, N, albedo,",
            "ResolveHitSurface(Pr, rp.instance, reflectionAttributes, reflectionFootprint, Nr,",
            "ResolveHitSurface(Pt, tp.instance, transmissionAttributes,",
            "ResolveHitSurface(P, next.instance, bounceAttributes, surfaceFootprint, N, albedo,",
            "ApplyLabPbrTextures(attributes, footprint, N, albedo, roughness, f0, emission, extras);",
            "HitAttributesSample SampleHitAttributes(uint instancePlusOne, uint primitiveIndex,",
            "if (instancePlusOne == 0u || instancePlusOne > instanceCount) return result;",
            "const uint face = primitiveIndex >> 1u;",
            "if (face >= inst.face_count) return result;",
            "const uint recordIndex = inst.first_face + face;",
            "const float3 w = float3(1.0 - barycentrics.x - barycentrics.y,",
            "if ((primitiveIndex & 1u) != 0u)",
            "result.uv = uv2 * w.x + uv3 * w.y + uv0 * w.z;",
            "result.uv = uv0 * w.x + uv1 * w.y + uv2 * w.z;",
            "result.lightmap = lm2 * w.x + lm3 * w.y + lm0 * w.z;",
            "result.brightness = rec.brightness.z * w.x + rec.brightness.w * w.y",
            "result.rgb = rec.rgb.rgb;",
            "result.normal = rec.normal.xyz;",
            "float3 ResolveHitNormal(HitAttributesSample attributes, float3 P, float3 D, float3 fallback)",
            "if (attributes.valid)",
            "const float n2 = dot(attributes.normal, attributes.normal);",
            "float HitAttributeAttenuation(HitAttributesSample attributes)",
            "if (!attributes.valid) return 1.0;",
            "return saturate(attributes.brightness) * light;",
            // Atlas filtering helpers: GetDimensions(width, height, mips) + manual trilinear
            // Load taps, UV clamp (no wrap, no V flip), per-tap sRGB EOTF only when the SRV
            // format does not linearize on read, linear RGB x per-face tint. The mip is chosen
            // from explicit screen-space footprint estimates (DXR lib_6_3 forbids ddx/ddy).
            "float3 AtlasSrgbToLinear(float3 c)",
            "float2 AtlasClampUv(float2 uv)",
            "float2 AtlasMipDimensions(uint width, uint height, uint mip)",
            "float AtlasMipLodFromDerivatives(float2 duvDx, float2 duvDy, uint width, uint height,",
            "float AtlasMipLodFromFootprint(float worldFootprint, uint width, uint height, uint mipCount)",
            "float AtlasCameraPixelAngle()",
            "float AtlasTangentFootprint(float3 D, float3 dD, float3 N, float t)",
            "float AtlasPrimaryFootprint(float3 D, float3 N, float t)",
            "float4 AtlasLoadLinear(int2 texel, uint mip, int2 maximum)",
            "float4 AtlasBilinear(float2 uv, uint width, uint height, uint mip)",
            "float4 AtlasSampleFiltered(float2 uv, float lod, uint width, uint height, uint mipCount)",
            "bool SampleAtlasAlbedo(HitAttributesSample attributes, float atlasFootprint, out float3 albedo)",
            "void ResolveAtlasAlbedo(HitAttributesSample attributes, float atlasFootprint, inout float3 albedo)",
            "if (!attributes.valid || HitAttributeInstanceCounts.z == 0u) return false;",
            "BlockAtlas.GetDimensions(0, atlasWidth, atlasHeight, atlasMips);",
            "const float2 duvDx = float2(texelFootprint / (float)width, 0.0);",
            "const float atlasLod = AtlasMipLodFromFootprint(",
            "AtlasSrgbToLinear(rgb) : rgb,",
            "const float4 s0 = AtlasBilinear(uv, width, height, mip0);",
            "const float4 s1 = AtlasBilinear(uv, width, height, mip1);",
            "return lerp(s0, s1, blend);",
            "saturate(saturate(sample.rgb) * saturate(attributes.rgb))",
            "if (SampleAtlasAlbedo(attributes, atlasFootprint, sampled))",
            "albedo = saturate(albedo * saturate(attributes.rgb));",
            // Primary shading uses the sampled-then-tinted albedo, geometric normal and baked
            // attenuation, while the block-average lookup and BlockFaceNormal stay the fallback.
            "const HitAttributesSample primaryAttributes = SampleHitAttributes(",
            "N = ResolveHitNormal(primaryAttributes, P, primary, BlockFaceNormal(P, primary));",
            "surfaceFootprint = AtlasPrimaryFootprint(primary, N, primaryT);",
            "primaryAttenuation = HitAttributeAttenuation(primaryAttributes);",
            "directDiffuse *= primaryAttenuation;",
            "directSpecular *= primaryAttenuation;",
            // Water/glass primary uses the geometric face normal instead of the hardcoded +Y.
            "const HitAttributesSample waterAttributes = SampleHitAttributes(",
            "N = ResolveHitNormal(waterAttributes, P, primary, waterFallback);",
            "LoadMaterial(P, instancePlusOne, albedo, roughness, f0, emission);",
            "ResolveAtlasAlbedo(attributes, footprint, albedo);",
            // Ray-cone footprint propagation and AnyHit origin hints through the payload.
            "payload.atlas_footprint = atlasFootprintHint;",
            // P-022b: secondary dual-TLAS rays and the opaque post-dielectric branch copy the
            // origin footprint into their payloads through the shared helpers.
            "opaque.atlas_footprint = atlasFootprintHint;",
            "water.atlas_footprint = atlasFootprintHint;",
            "hit.atlas_footprint = originFootprint;",
            "surfaceFootprint += next.t * pixelAngle;",
            "AddDirectPrimary(P, N, -primary, roughness, primaryExtras.ao, primaryExtras.sss, true,",
        ] {
            assert!(
                shader.contains(token),
                "shader missing hit-attribute binding/shading token: {token}"
            );
        }
        // Fallback paths are explicit: absent counts/faces return before any table read, and the
        // global normal/attenuation are only overridden for a valid attribute sample.
        assert!(shader.contains("if (!attributes.valid) return 1.0;"));
        assert!(shader.contains("else if (attributes.valid)"));
        assert!(shader.contains(
            "ResolveHitSurface(P, primaryInstance, primaryAttributes, surfaceFootprint, N, albedo,"
        ));
        assert!(shader.contains("if (attributes.proxy)"));

        // Native dispatch must pass the hit-attribute binding borrowed from the active TLAS slot.
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "let hit_attributes = rt.hit_attribute_binding();",
            "hit_attributes,",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing hit-attribute dispatch token: {token}"
            );
        }
        let dispatch_source = include_str!("path_trace.rs");
        for token in [
            "SrvViewDescription::for_structured_buffer(",
            "PATH_TRACE_ATTRIBUTE_RECORD_STRIDE",
            "PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE",
            "SetComputeRoot32BitConstants(",
            "PATH_TRACE_ROOT_ATTRIBUTE_COUNTS",
            "PATH_TRACE_ROOT_LABPBR_FLAGS",
            "PATH_TRACE_ROOT_WATER_BOUNDS",
            "water_trace_bounds(water_tlas.instance_count(), scene.water_bounds())",
            "PATH_TRACE_SPECULAR_SRV",
            "PATH_TRACE_NORMAL_SRV",
            "PATH_TRACE_EMISSIVE_SRV",
            "pipeline.labpbr_emissive()",
            "PATH_TRACE_LABPBR_FLAG_DWORDS",
            "pipeline.attribute_data_fallback()",
            "pipeline.attribute_instances_fallback()",
            "writer.copy_from(",
            "PATH_TRACE_ATLAS_SRV",
            "writer.write_null_srv(",
            "u32::from(atlas.is_some())",
            "PATH_TRACE_GUIDE_NORMAL_UAV",
            "PATH_TRACE_GUIDE_ALBEDO_UAV",
            "pipeline.ensure_path_guides(device, width, height)?",
            "pipeline.path_guides()",
            "PATH_TRACE_UAV_BASE + register",
        ] {
            assert!(
                dispatch_source.contains(token),
                "path_trace dispatch missing attribute binding token: {token}"
            );
        }
    }

    #[test]
    fn path_primary_guide_outputs_are_pinned() {
        // F-013-A: the path raygen writes a full-resolution primary guide for the NRC bridge
        // (u4 normal+a, u5 albedo+roughness) without touching the four RR albedo-free signals.
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "RWTexture2D<float4> OutGuideNormal : register(u4);",
            "RWTexture2D<float4> OutGuideAlbedo : register(u5);",
            "RWTexture2D<float4> OutPrimaryGuide : register(u6);",
            // Sky marks the guide invalid (alpha 0) so the NRC shader falls back per cell.
            "OutGuideNormal[pix] = zero;",
            "OutGuideAlbedo[pix] = zero;",
            // Opaque/proxy primary captures the resolved shading normal/albedo/roughness before
            // any continuation vertex can overwrite them.
            "primaryGuideNormal = N;",
            "primaryGuideAlbedo = albedo;",
            "primaryGuideRoughness = roughness;",
            // Water/glass/ice primary: interface normal + diffuse-side (1-F)/optical roughness.
            "OutGuideNormal[pix] = float4(N, 1.0);",
            "OutGuideAlbedo[pix] = float4(saturate(primaryDiffuseAlbedo), saturate(optics.roughness));",
            // Opaque end-of-raygen write and the covered-surface alpha marker.
            "OutGuideNormal[pix] = float4(primaryGuideNormal, 1.0);",
            "OutGuideAlbedo[pix] = float4(saturate(primaryGuideAlbedo), saturate(primaryGuideRoughness));",
            // Dedicated preview guide on the opaque/proxy and water/glass primary branches.
            "WritePrimaryGuide(pix, primaryDiffuseAlbedo, primarySpecularF0);",
            "OutPrimaryGuide[pix] = zero;",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing primary guide token: {token}"
            );
        }
        // The four RR signal outputs keep their exact albedo-free write forms (guides are a
        // separate output, never folded into the alpha guide side channel).
        for token in [
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);",
        ] {
            assert!(
                shader.contains(token),
                "RR signal output write changed: {token}"
            );
        }
        // The dispatch owns the guide textures through the pipeline, validates them at dispatch
        // size, writes them into the u4/u5 descriptors and transitions them UAV -> ShaderRead.
        let dispatch_source = include_str!("path_trace.rs");
        for token in [
            "pipeline.ensure_path_guides(device, width, height)?;",
            "context.transition_texture(texture, ResourceUse::UnorderedAccess)?;",
            "context.transition_texture(texture, ResourceUse::ShaderRead)?;",
        ] {
            assert!(
                dispatch_source.contains(token),
                "path_trace dispatch missing guide lifecycle token: {token}"
            );
        }
    }

    #[test]
    fn rr_primary_guide_channel_mapping_matches_the_ffx_layout() {
        use crate::gbuffer::octa_decode;

        // FFX normals guide: octahedral normal in RG, linear roughness in B, material type in A.
        // The octa encoder is the same one the shared G-buffer uses, so a covered path hit and
        // a covered raster hit decode to the same normal in RR.
        let raw = [0.3f32, -0.8, 0.5];
        let length = (raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2]).sqrt();
        let normal = [raw[0] / length, raw[1] / length, raw[2] / length];
        let texel = rr_guide_normal_texel(normal, 0.7, RR_GUIDE_MATERIAL_FOLIAGE);
        for channel in &texel[..2] {
            assert!(
                (0.0..=1.0).contains(channel),
                "octa channel out of range: {texel:?}"
            );
        }
        let decoded = octa_decode([texel[0], texel[1]]);
        for (got, want) in decoded.iter().zip(normal) {
            assert!(
                (got - want).abs() < 2e-3,
                "octa normal must round-trip: {decoded:?} vs {normal:?}"
            );
        }
        assert!((texel[2] - 0.7).abs() < 1e-6, "roughness stays linear in B");
        assert!((texel[3] - RR_GUIDE_MATERIAL_FOLIAGE).abs() < 1e-6);
        assert_eq!(RR_GUIDE_MATERIAL_OPAQUE, 0.0);
        assert!((RR_GUIDE_MATERIAL_FOLIAGE - 1.0 / 3.0).abs() < 1e-6);
        assert!((RR_GUIDE_MATERIAL_WATER - 2.0 / 3.0).abs() < 1e-6);
        let clamped = rr_guide_normal_texel([0.0, 0.0, 1.0], 2.0, -1.0);
        assert_eq!(clamped[2], 1.0);
        assert_eq!(clamped[3], 0.0);

        // u8/u9: default FFX sqrt encoding of linear RGB albedo (no NON_ENCODED_ALBEDO flag).
        let encoded = rr_guide_albedo([0.25, 0.64, 1.0]);
        for (got, want) in encoded.iter().zip([0.5f32, 0.8, 1.0]) {
            assert!((got - want).abs() < 1e-6, "sqrt albedo: {encoded:?}");
        }
        assert_eq!(rr_guide_albedo([-0.5, 2.0, 0.0]), [0.0, 1.0, 0.0]);

        // Sky uses the shared G-buffer's neutral guide, not the NRC zero sentinel.
        let (sky_normal, sky_diffuse, sky_specular) = rr_guide_sky_texels();
        assert_eq!(sky_normal[0], 0.5);
        assert_eq!(sky_normal[1], 1.0);
        assert_eq!(sky_normal[2], 1.0);
        assert_eq!(sky_normal[3], RR_GUIDE_MATERIAL_OPAQUE);
        assert_eq!(sky_diffuse, [1.0, 1.0, 1.0, 1.0]);
        let sky_f0_sqrt = RR_GUIDE_SKY_SPECULAR_F0.sqrt();
        for channel in &sky_specular[..3] {
            assert!((channel - sky_f0_sqrt).abs() < 1e-6);
        }
        assert_eq!(sky_specular[3], 1.0);
        assert_eq!(RR_GUIDE_SKY_SPECULAR_F0, 0.02);
    }

    #[test]
    fn rr_path_primary_guides_are_pinned_across_shader_dispatch_native_and_ffx() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "RWTexture2D<float4> OutRRGuideNormal : register(u7);",
            "RWTexture2D<float4> OutRRGuideDiffuse : register(u8);",
            "RWTexture2D<float4> OutRRGuideSpecular : register(u9);",
            "#define RT_PATH_RR_MATERIAL_OPAQUE 0.0",
            "#define RT_PATH_RR_MATERIAL_FOLIAGE (1.0 / 3.0)",
            "#define RT_PATH_RR_MATERIAL_WATER (2.0 / 3.0)",
            "#define RT_PATH_RR_MATERIAL_FLAG_FOLIAGE 8u",
            "#define RT_PATH_RR_SKY_SPECULAR_F0 0.02",
            "float2 RRGuideSignNotZero(float2 v)",
            "float2 RRGuideOctEncode(float3 n)",
            "float4 RRGuideNormal(float3 n, float roughness, float materialType)",
            "float4 RRGuideAlbedo(float3 linearAlbedo)",
            "float PrimaryRRMaterialType(float3 P, HitAttributesSample attributes)",
            "if (attributes.proxy) return RT_PATH_RR_MATERIAL_OPAQUE;",
            "OutRRGuideNormal[pix] = RRGuideNormal(N, optics.roughness, RT_PATH_RR_MATERIAL_WATER);",
            "OutRRGuideDiffuse[pix] = RRGuideAlbedo(primaryDiffuseAlbedo);",
            // Coloured-metal F0 slice: u9 carries the full RGB F0 (not a replicated scalar).
            "primarySpecularF0RGB = float3(0.0, 0.0, 0.0);",
            "primarySpecularF0RGB = float3(F, F, F);",
            "primarySpecularF0RGB = f0;",
            "OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);",
            "primaryGuideMaterialType = PrimaryRRMaterialType(P, primaryAttributes);",
            "OutRRGuideNormal[pix] = RRGuideNormal(primaryGuideNormal, primaryGuideRoughness,",
            "OutRRGuideDiffuse[pix] = RRGuideAlbedo(primaryGuideAlbedo);",
            "OutRRGuideDiffuse[pix] = float4(1.0, 1.0, 1.0, 1.0);",
            "void CutoutAnyHit(inout PathPayload payload, in BuiltInTriangleIntersectionAttributes attr)",
            "if (!CutoutAlphaPasses(InstanceID() + 1u, PrimitiveIndex(), attr.barycentrics,",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing path-primary RR guide token: {token}"
            );
        }
        // Every raygen path writes all three RR guides: primary sky, water/glass/ice, and the
        // opaque/proxy end-of-raygen branch. Cutout acceptance is still resolved by AnyHit before
        // the closest hit commits, so the guides describe the hit the shader actually shaded.
        let lines = shader.lines().map(str::trim_start).collect::<Vec<_>>();
        for prefix in [
            "OutRRGuideNormal[pix] =",
            "OutRRGuideDiffuse[pix] =",
            "OutRRGuideSpecular[pix] =",
        ] {
            assert_eq!(
                lines.iter().filter(|line| line.starts_with(prefix)).count(),
                3,
                "expected all three raygen exit branches to write {prefix}"
            );
        }
        // The RR guides are separate outputs; the four albedo-free signal writes are unchanged.
        for token in [
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);",
        ] {
            assert!(shader.contains(token), "RR signal write changed: {token}");
        }

        let dispatch_source = include_str!("path_trace.rs");
        for token in [
            "pipeline.path_rr_guides()",
            "let guide_textures = [",
            "(PATH_TRACE_GUIDE_NORMAL_UAV, guide_normal),",
            "(PATH_TRACE_GUIDE_ALBEDO_UAV, guide_albedo),",
            "(PATH_TRACE_GUIDE_PRIMARY_UAV, guide_primary),",
            "(PATH_TRACE_RR_GUIDE_NORMAL_UAV, rr_guide_normal),",
            "(PATH_TRACE_RR_GUIDE_DIFFUSE_UAV, rr_guide_diffuse),",
            "(PATH_TRACE_RR_GUIDE_SPECULAR_UAV, rr_guide_specular),",
            "for texture in guide_textures {",
            "context.transition_texture(texture, ResourceUse::UnorderedAccess)?;",
            "context.transition_texture(texture, ResourceUse::ShaderRead)?;",
        ] {
            assert!(
                dispatch_source.contains(token),
                "path_trace dispatch missing RR guide token: {token}"
            );
        }

        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub const PATH_TRACE_RR_GUIDE_NORMAL_UAV: u32 = 7;",
            "pub const PATH_TRACE_RR_GUIDE_DIFFUSE_UAV: u32 = 8;",
            "pub const PATH_TRACE_RR_GUIDE_SPECULAR_UAV: u32 = 9;",
            "pub const PATH_TRACE_UAV_COUNT: u32 = 11;",
            "rr_guide_normal: Option<Texture>,",
            "rr_guide_diffuse: Option<Texture>,",
            "rr_guide_specular: Option<Texture>,",
            "pub fn path_rr_guides(&self) -> Option<(&Texture, &Texture, &Texture)>",
            "self.rr_guide_normal = rr_normal;",
            "self.rr_guide_diffuse = rr_diffuse;",
            "self.rr_guide_specular = rr_specular;",
            "for _ in 0..6 {",
            "let rr_new = existing_rr != Some((width, height));",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing RR guide lifecycle token: {token}"
            );
        }

        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "let path_guides = pipeline",
            ".path_rr_guides()",
            "|(normals, diffuse_albedo, specular_albedo)|",
            "redstone_ffx::rayregen::PathPrimaryGuides {",
            "path_guides,",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing RR guide handoff token: {token}"
            );
        }

        let ffx_source = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../ffx/src/rayregen.rs"
        ))
        .expect("read rayregen.rs");
        for token in [
            "pub struct PathPrimaryGuides<'a>",
            "pub enum PathTraceGuideSource",
            "pub fn choose_path_trace_guide_source(",
            "path-trace RR guides=path-primary",
            "path-trace RR guides=raster",
            "inputs.guides.linear_depth.raw()",
            "inputs.guides.motion.raw()",
            "guide_normals.raw()",
            "guide_diffuse.raw()",
            "guide_specular.raw()",
            "counter!(\"rt.path_trace.rr_guides.path_primary\").inc();",
            "counter!(\"rt.path_trace.rr_guides.raster\").inc();",
        ] {
            assert!(
                ffx_source.contains(token),
                "rayregen missing RR guide selection token: {token}"
            );
        }
    }

    #[test]
    fn coloured_metal_f0_is_carried_in_rgb_by_the_rr_specular_guide() {
        // Gold and copper LabPBR metal F0 (block-albedo tinted) round-trip through the u9
        // sqrt-encoded RGB guide; the scalar f0.x fallback would flatten both to grey.
        for f0 in [[1.0f32, 0.77, 0.34], [0.95, 0.64, 0.54], [0.04, 0.04, 0.04]] {
            let texel = rr_guide_specular_f0_texel(f0);
            assert_eq!(texel[3], 1.0, "u9 alpha stays 1");
            for channel in 0..3 {
                assert!((texel[channel] - f0[channel].sqrt()).abs() < 1e-6);
            }
            let decoded = rr_guide_specular_f0_from_texel(texel).expect("finite guide");
            for channel in 0..3 {
                assert!((decoded[channel] - f0[channel]).abs() < 1e-6);
            }
        }
        let gold =
            rr_guide_specular_f0_from_texel(rr_guide_specular_f0_texel([1.0, 0.77, 0.34])).unwrap();
        assert!(
            gold[0] > gold[1] && gold[1] > gold[2],
            "gold keeps its warm tint"
        );
        assert!(
            (gold[0] - gold[2]) > 0.5,
            "gold must not collapse to the scalar grey"
        );
        // Out-of-range / corrupt texels: saturation for values, None for non-finite.
        assert_eq!(
            rr_guide_specular_f0_from_texel([2.0, 0.5, -1.0, 1.0]),
            Some([1.0, 0.25, 0.0])
        );
        assert_eq!(
            rr_guide_specular_f0_from_texel([f32::NAN, 0.5, 0.5, 1.0]),
            None
        );
        assert_eq!(
            rr_guide_specular_f0_from_texel([0.5, f32::INFINITY, 0.5, 1.0]),
            None
        );

        // Re-apply algebra: the raw direct specular signal is independent of F0 (albedo-free),
        // and re-applying the RGB guide reconstructs f0.rgb * lobe exactly per channel, while
        // the scalar f0.x fallback would paint gold with a single grey value.
        let lobe = 0.25f32;
        let f0 = [1.0f32, 0.77, 0.34];
        let raw_specular = lobe;
        let guide = rr_guide_specular_f0_from_texel(rr_guide_specular_f0_texel(f0)).unwrap();
        for channel in 0..3 {
            let reference = f0[channel] * lobe;
            let reapply = raw_specular * guide[channel];
            assert!((reapply - reference).abs() < 1e-6, "channel {channel}");
            // The scalar fallback (f0.x replicated) is only right for the red channel.
            assert!(
                (raw_specular * f0[0] - reference).abs() > 1e-3 || channel == 0,
                "scalar fallback cannot carry the tint of channel {channel}"
            );
        }
        // LabPBR metal: LoadMaterial/ApplyLabPbrTextures lerp F0 toward the albedo tint and
        // remove the diffuse albedo; the RGB guide therefore reconstructs the coloured metal.
        let albedo = [0.9f32, 0.55, 0.25];
        let dielectric = 0.04f32;
        let metalness = 1.0f32;
        let metal_f0: [f32; 3] =
            std::array::from_fn(|i| dielectric * (1.0 - metalness) + albedo[i] * metalness);
        let diffuse_albedo: [f32; 3] = albedo.map(|a| a * (1.0 - metalness));
        assert_eq!(diffuse_albedo, [0.0, 0.0, 0.0], "metal has no diffuse");
        let reconstructed =
            rr_guide_specular_f0_from_texel(rr_guide_specular_f0_texel(metal_f0)).unwrap();
        for channel in 0..3 {
            assert!((reconstructed[channel] - albedo[channel]).abs() < 1e-6);
        }
    }

    #[test]
    fn coloured_f0_guide_copy_is_pinned_across_shader_native_abi_and_java() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        assert_eq!(
            shader
                .lines()
                .map(str::trim_start)
                .filter(|line| line.starts_with("OutRRGuideSpecular[pix] ="))
                .count(),
            3,
            "sky + water/glass + opaque/proxy must all write u9"
        );
        assert_eq!(
            shader
                .matches("OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);")
                .count(),
            2,
            "covered branches write the full RGB F0 to u9"
        );
        for token in [
            "float3 primarySpecularF0RGB = float3(0.0, 0.0, 0.0);",
            "primarySpecularF0RGB = float3(F, F, F);",
            "primarySpecularF0RGB = f0;",
            "OutRRGuideSpecular[pix] = RRGuideAlbedo(primarySpecularF0RGB);",
            // The scalar fallback payload and u6 writer are unchanged.
            "float primarySpecularF0 = 0.0;",
            "primarySpecularF0 = f0.x;",
            "uint PrimaryGuidePayload(float3 diffuseAlbedo, float specularF0)",
        ] {
            assert!(
                shader.contains(token),
                "shader missing coloured-F0 token: {token}"
            );
        }
        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub fn path_rr_specular_guide(&self) -> Option<&Texture>",
            "pub const PATH_TRACE_RR_GUIDE_SPECULAR_UAV: u32 = 9;",
            "pub const PATH_TRACE_UAV_COUNT: u32 = 11;",
            "PATH_TRACE_RR_GUIDE_SPECULAR_UAV: u32 = 9;",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing coloured-F0 token: {token}"
            );
        }
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "fn rt_path_trace_copy_specular_guide(",
            "pub(crate) fn rt_path_trace_copy_specular_guide(",
            "pipeline.path_rr_specular_guide()",
            "path_trace_specular_guide_copy_extent(",
            "rt.path_trace.specular_guide_copy",
            "dx12RtPathTraceSpecularGuideCopy",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing coloured-F0 copy token: {token}"
            );
        }
        let exports = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/exports/w4.rs"
        ))
        .expect("read the Rust native exports");
        assert!(
            exports.contains("Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceSpecularGuideCopy"),
            "w4.rs must export the specular F0 guide copy"
        );
        let native_java = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        ))
        .expect("read Dx12Native.java");
        assert!(
            native_java.contains(
                "public static native boolean dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle);"
            ),
            "Dx12Native.java must declare the specular F0 guide copy"
        );
        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        for token in [
            "Texture2D<float4> PrimarySpecularGuide : register(t8);",
            "float3 DecodeSpecularGuide(float4 guide)",
            "float3 s = saturate(guide.rgb);",
            "return s * s;",
            "float specularF0Scalar;",
            "float3 specularF0 = float3(specularF0Scalar, specularF0Scalar, specularF0Scalar);",
            "specularF0 = DecodeSpecularGuide(PrimarySpecularGuide.Load(int3(p, 0)));",
            // Guided composite re-applies the RGB F0 (same formula text, now float3).
            "float3 specular = NonNeg(ds.rgb + is.rgb) * specularF0;",
            // Full-primary reconstruction and spatial denoise re-apply / compare RGB F0.
            "float3 specular = specularF0 * (NonNeg(ds.rgb) + NonNeg(is.rgb));",
            "float3 nSpecular = nSpecularF0 * (NonNeg(nds.rgb) + NonNeg(nis.rgb));",
            "float3 dF0 = nSpecularF0 - specularF0;",
            "float guideDist2 = dot(dAlbedo, dAlbedo) + 2.0 * dot(dF0, dF0);",
            // Material-debug shows the true F0 colour and derives metal-likely from the max.
            "float3 F0View(float3 specularF0)",
            "return specularF0;",
            "float3 MetalLikely(float3 specularF0)",
            "max(specularF0.r, max(specularF0.g, specularF0.b))",
            // Copy + diagnostics + pipeline wiring.
            "Dx12Native.dx12RtPathTraceSpecularGuideCopy(ctx, specularGuideTexture.handle())",
            "specularGuideDefine(boolean available)",
            "\"#define PT_F0_GUIDE_DEDICATED 1\\n\"",
            "specularGuideTexture = new Dx12GpuTexture(",
            "primary specular F0 guide=RGBA16F ",
            "native=u9 copy=dx12RtPathTraceSpecularGuideCopy preview=t8",
            "layout=rgb:sqrt(F0_rgb),a:1; fallback=scalar u6/legacy F0 replicated",
            "primary specular F0 guide=scalar fallback ",
        ] {
            assert!(
                java_pass.contains(token),
                "Java preview missing coloured-F0 token: {token}"
            );
        }
        let manifest = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../renderer/tools/abi/abi_manifest.json"
        ))
        .expect("read abi_manifest.json");
        assert!(manifest.contains("\"name\": \"dx12RtPathTraceSpecularGuideCopy\""));
        let abi = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../renderer/docs/ABI.md"
        ))
        .expect("read ABI.md");
        assert!(abi.contains("dx12RtPathTraceSpecularGuideCopy"));
        let signatures = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../renderer/tools/abi/data/java-signatures.txt"
        ))
        .expect("read java-signatures.txt");
        assert!(signatures.contains(
            "public static native boolean dx12RtPathTraceSpecularGuideCopy(long ctx, long specularTexHandle);"
        ));
        assert!(signatures.contains("descriptor: (JJ)Z"));
    }

    #[test]
    fn block_atlas_uv_mapping_is_top_left_without_v_flip() {
        // Minecraft baked-quad UVs are top-left origin with +v down the sprite; D3D12 texture row
        // 0 is also the top row, so v=0 must map to y=0 (no flip). Pin the four corners, texel
        // centres, clamping and the empty/non-finite rejection.
        assert_eq!(atlas_texel_coord([0.0, 0.0], 64, 32), Some((0, 0)));
        assert_eq!(atlas_texel_coord([1.0, 1.0], 64, 32), Some((63, 31)));
        assert_eq!(
            atlas_texel_coord([0.5 / 64.0, 0.5 / 32.0], 64, 32),
            Some((0, 0))
        );
        assert_eq!(
            atlas_texel_coord([2.5 / 64.0, 1.5 / 32.0], 64, 32),
            Some((2, 1))
        );
        assert_eq!(atlas_texel_coord([-1.0, -1.0], 64, 32), Some((0, 0)));
        assert_eq!(atlas_texel_coord([2.0, 2.0], 64, 32), Some((63, 31)));
        assert_eq!(atlas_texel_coord([0.5, 0.5], 0, 32), None);
        assert_eq!(atlas_texel_coord([0.5, 0.5], 64, 0), None);
        assert_eq!(atlas_texel_coord([f32::NAN, 0.5], 64, 32), None);
        // A texel one row down (y=1) is below the top row on screen: v grows downward.
        let (_, top) = atlas_texel_coord([0.01, 0.01], 64, 32).unwrap();
        let (_, below) = atlas_texel_coord([0.01, 0.04], 64, 32).unwrap();
        assert_eq!((top, below), (0, 1));
    }

    #[test]
    fn block_atlas_bilinear_taps_use_texel_centres_edge_clamp_and_no_v_flip() {
        // Texel centres sit at (i + 0.5) / size, so a UV at a texel centre selects that single
        // texel (weight 1) and the tap indices are the containing texel and its neighbours.
        let centre = atlas_bilinear_taps([2.5 / 8.0, 1.5 / 4.0], 8, 4, 0).unwrap();
        assert_eq!(centre.texels, [(2, 1), (3, 1), (2, 2), (3, 2)]);
        assert_eq!(centre.weights, [1.0, 0.0, 0.0, 0.0]);

        // A UV exactly between two texel centres blends 50/50 across the shared edge.
        let edge = atlas_bilinear_taps([3.0 / 8.0, 1.5 / 4.0], 8, 4, 0).unwrap();
        assert_eq!(edge.texels, [(2, 1), (3, 1), (2, 2), (3, 2)]);
        assert_eq!(edge.weights, [0.5, 0.5, 0.0, 0.0]);

        // Clamp addressing, never wrap: uv=0 puts half the weight outside texel -1 (clamped
        // back to 0) and uv=1 clamps the +x/+y tap back to the last texel. `v` grows downward
        // (top-left origin, no V flip): a larger v selects a larger y.
        let origin = atlas_bilinear_taps([0.0, 0.0], 8, 4, 0).unwrap();
        assert_eq!(origin.texels, [(0, 0); 4]);
        assert_eq!(origin.weights, [0.25, 0.25, 0.25, 0.25]);
        let far = atlas_bilinear_taps([1.0, 1.0], 8, 4, 0).unwrap();
        assert_eq!(far.texels, [(7, 3); 4]);
        let top = atlas_bilinear_taps([0.5, 0.375], 8, 4, 0).unwrap();
        let below = atlas_bilinear_taps([0.5, 0.625], 8, 4, 0).unwrap();
        assert!(top.texels[0].1 < below.texels[0].1);
        // Out-of-range finite UVs clamp to the same samples as the edge.
        assert_eq!(
            atlas_bilinear_taps([-5.0, 0.375], 8, 4, 0).unwrap(),
            atlas_bilinear_taps([0.0, 0.375], 8, 4, 0).unwrap()
        );
        assert_eq!(
            atlas_bilinear_taps([2.0, 0.375], 8, 4, 0).unwrap(),
            atlas_bilinear_taps([1.0, 0.375], 8, 4, 0).unwrap()
        );
        // NaN selects (0,0) in AtlasClampUv instead of propagating; zero dimensions reject.
        assert_eq!(atlas_clamp_uv([f32::NAN, 0.75]), [0.0, 0.0]);
        assert_eq!(
            atlas_clamp_uv([f32::INFINITY, f32::NEG_INFINITY]),
            [1.0, 0.0]
        );
        assert_eq!(
            atlas_bilinear_taps([f32::NAN, 0.75], 8, 4, 0)
                .unwrap()
                .texels,
            atlas_bilinear_taps([0.0, 0.0], 8, 4, 0).unwrap().texels
        );
        assert!(atlas_bilinear_taps([0.5, 0.5], 0, 4, 0).is_none());
        assert!(atlas_bilinear_taps([0.5, 0.5], 8, 0, 0).is_none());

        // Lower mip dimensions follow max(1, size >> mip); a 1x1 tail clamps every tap to (0,0).
        assert_eq!(atlas_mip_dimensions(2048, 2048, 0), (2048, 2048));
        assert_eq!(atlas_mip_dimensions(2048, 2048, 4), (128, 128));
        assert_eq!(atlas_mip_dimensions(64, 32, 40), (1, 1));
        let mip1 = atlas_bilinear_taps([0.5, 0.5], 8, 4, 1).unwrap();
        assert_eq!(mip1.texels, [(1, 0), (2, 0), (1, 1), (2, 1)]);
        let tail = atlas_bilinear_taps([0.5, 0.5], 8, 4, 4).unwrap();
        assert_eq!(tail.texels, [(0, 0); 4]);
        for taps in [centre, edge, origin, far, top, below, mip1, tail] {
            let sum: f32 = taps.weights.iter().sum();
            assert!((sum - 1.0).abs() < 1.0e-6, "bilinear weights must sum to 1");
            assert!(taps.weights.iter().all(|w| *w >= 0.0));
        }
    }

    #[test]
    fn block_atlas_mip_lod_matches_d3d_tex2d_formula_and_handles_degenerate_inputs() {
        // 2048x2048 with 5 mips (2048, 1024, 512, 256, 128): one texel of screen footprint is
        // LOD 0, 2 texels LOD 1, 3 texels log2(3), and >= 16 texels clamps to the last mip.
        let one = 1.0 / 2048.0;
        assert_eq!(
            atlas_mip_lod_from_derivatives([one, 0.0], [0.0, 0.0], 2048, 2048, 5),
            0.0
        );
        assert_eq!(
            atlas_mip_lod_from_derivatives([2.0 * one, 0.0], [0.0, 0.0], 2048, 2048, 5),
            1.0
        );
        assert!(
            (atlas_mip_lod_from_derivatives([3.0 * one, 0.0], [0.0, 0.0], 2048, 2048, 5)
                - 3.0f32.log2())
            .abs()
                < 1.0e-6
        );
        // The LOD uses the larger footprint axis (isotropic trilinear, no anisotropic filter).
        assert_eq!(
            atlas_mip_lod_from_derivatives([one, 0.0], [0.0, 4.0 * one], 2048, 2048, 5),
            2.0
        );
        assert_eq!(
            atlas_mip_lod_from_derivatives([32.0 * one, 0.0], [0.0, 0.0], 2048, 2048, 5),
            4.0
        );
        // Degenerate derivatives: zero and NaN select mip 0; +Inf selects the last mip.
        assert_eq!(
            atlas_mip_lod_from_derivatives([0.0, 0.0], [0.0, 0.0], 2048, 2048, 5),
            0.0
        );
        assert_eq!(
            atlas_mip_lod_from_derivatives(
                [f32::NAN, f32::NAN],
                [f32::NAN, f32::NAN],
                2048,
                2048,
                5
            ),
            0.0
        );
        assert_eq!(
            atlas_mip_lod_from_derivatives([f32::INFINITY, 0.0], [0.0, 0.0], 2048, 2048, 5),
            4.0
        );
        // Sub-texel footprints clamp to mip 0; empty atlases/mip chains return 0.
        assert_eq!(
            atlas_mip_lod_from_derivatives([0.25 * one, 0.0], [0.0, 0.0], 2048, 2048, 5),
            0.0
        );
        assert_eq!(
            atlas_mip_lod_from_derivatives([one, 0.0], [0.0, 0.0], 0, 2048, 5),
            0.0
        );
        assert_eq!(
            atlas_mip_lod_from_derivatives([one, 0.0], [0.0, 0.0], 2048, 2048, 0),
            0.0
        );

        // World-footprint form: 16 mip-0 texels per block. A 1/16-world-unit footprint is one
        // texel (LOD 0), 2/16 is LOD 1, 3/16 is log2(3), +Inf clamps to the last mip.
        assert_eq!(atlas_mip_lod_from_footprint(1.0 / 16.0, 2048, 2048, 5), 0.0);
        assert_eq!(atlas_mip_lod_from_footprint(2.0 / 16.0, 2048, 2048, 5), 1.0);
        assert!(
            (atlas_mip_lod_from_footprint(3.0 / 16.0, 2048, 2048, 5) - 3.0f32.log2()).abs()
                < 1.0e-6
        );
        assert_eq!(atlas_mip_lod_from_footprint(32.0, 2048, 2048, 5), 4.0);
        assert_eq!(atlas_mip_lod_from_footprint(1.0 / 64.0, 2048, 2048, 5), 0.0);
        assert_eq!(atlas_mip_lod_from_footprint(0.0, 2048, 2048, 5), 0.0);
        assert_eq!(atlas_mip_lod_from_footprint(-1.0, 2048, 2048, 5), 0.0);
        assert_eq!(atlas_mip_lod_from_footprint(f32::NAN, 2048, 2048, 5), 0.0);
        assert_eq!(
            atlas_mip_lod_from_footprint(f32::INFINITY, 2048, 2048, 5),
            4.0
        );
        assert_eq!(atlas_mip_lod_from_footprint(1.0 / 16.0, 2048, 0, 5), 0.0);
    }

    #[test]
    fn block_atlas_trilinear_weights_blend_adjacent_mips_with_degenerate_guards() {
        assert_eq!(atlas_trilinear_weights(0.0, 5), (0, 1, 0.0));
        assert_eq!(atlas_trilinear_weights(0.5, 5), (0, 1, 0.5));
        let (mip0, mip1, blend) = atlas_trilinear_weights(1.7, 5);
        assert_eq!((mip0, mip1), (1, 2));
        assert!((blend - 0.7).abs() < 1.0e-6);
        let (mip0, mip1, blend) = atlas_trilinear_weights(3.25, 5);
        assert_eq!((mip0, mip1), (3, 4));
        assert!((blend - 0.25).abs() < 1.0e-6);
        // At or beyond the last mip the blend is zero (the sampler early-outs to one mip).
        assert_eq!(atlas_trilinear_weights(4.0, 5), (4, 4, 0.0));
        assert_eq!(atlas_trilinear_weights(99.0, 5), (4, 4, 0.0));
        assert_eq!(atlas_trilinear_weights(f32::INFINITY, 5), (4, 4, 0.0));
        // Negative/NaN LOD is sanitized to mip 0 with zero blend (mip1 is the next level).
        assert_eq!(atlas_trilinear_weights(-2.0, 5), (0, 1, 0.0));
        assert_eq!(atlas_trilinear_weights(f32::NAN, 5), (0, 1, 0.0));
        // A single-level atlas is exactly mip 0 bilinear; an empty mip count stays at (0,0).
        assert_eq!(atlas_trilinear_weights(1.7, 1), (0, 0, 0.0));
        assert_eq!(atlas_trilinear_weights(1.7, 0), (0, 0, 0.0));
    }

    #[test]
    fn block_atlas_srgb_decode_happens_per_tap_before_the_linear_blend() {
        // 2x1 atlas: encoded black at x=0, encoded white at x=1. A UV on the shared texel
        // boundary (u=0.5) gives 0.5/0.5 bilinear weights.
        let taps = atlas_bilinear_taps([0.5, 0.5], 2, 1, 0).unwrap();
        assert_eq!(taps.texels, [(0, 0), (1, 0), (0, 0), (1, 0)]);
        assert_eq!(taps.weights, [0.5, 0.5, 0.0, 0.0]);
        let encoded_red = [0.0f32, 1.0, 0.0, 1.0];
        // Correct order: decode each tap with the exact EOTF, then blend linearly.
        let decoded_first: f32 = taps
            .weights
            .iter()
            .zip(encoded_red)
            .map(|(weight, encoded)| weight * atlas_srgb_to_linear(encoded))
            .sum();
        assert!(
            (decoded_first - 0.5).abs() < 1.0e-6,
            "linear light blend of sRGB black/white taps must be 0.5, got {decoded_first}"
        );
        // Wrong order (blend encoded values, then decode) would darken the result to EOTF(0.5).
        let encoded_avg: f32 = taps
            .weights
            .iter()
            .zip(encoded_red)
            .map(|(weight, encoded)| weight * encoded)
            .sum();
        let decoded_last = atlas_srgb_to_linear(encoded_avg);
        assert!((decoded_last - 0.21404).abs() < 2.0e-4);
        assert!(decoded_first > decoded_last + 0.2);
        // Alpha is linear: the same 0/1 taps blend to 0.5 without any EOTF, and cutout sees 0.5.
        let alpha = 0.5f32 * 0.0 + 0.5f32 * 1.0;
        assert!((alpha - 0.5).abs() < 1.0e-6);
        assert!(cutout_alpha_passes(alpha), "0.5 alpha is inclusive");
    }

    #[test]
    fn block_atlas_footprint_math_matches_the_shader_ray_differentials() {
        // Camera facing the -Z face head-on: the primary pixel footprint equals t * pixelAngle.
        let right = [1.0f32, 0.0, 0.0, 1.0];
        let up = [0.0f32, 1.0, 0.0, 1.0];
        let direction = [0.0f32, 0.0, 1.0];
        let normal = [0.0f32, 0.0, -1.0];
        let pixel_angle = atlas_camera_pixel_angle(right, up, 100.0, 100.0);
        assert!((pixel_angle - 0.02).abs() < 1.0e-7);
        let facing = atlas_primary_footprint(direction, normal, 10.0, right, up, 100.0, 100.0);
        assert!((facing - 0.2).abs() < 1.0e-6);
        assert!((facing - 10.0 * pixel_angle).abs() < 1.0e-6);

        // Grazing hit: the tangent-plane projection grows the footprint by ~1/cos, and the
        // clamped denominator keeps a parallel ray finite rather than dividing by zero.
        let grazing_primary =
            atlas_primary_footprint(direction, [1.0, 0.0, 0.0], 10.0, right, up, 100.0, 100.0);
        let expected = (0.2f32.powi(2) + 4.0f32.powi(2)).sqrt();
        assert!(
            (grazing_primary - expected).abs() < 1.0e-3,
            "grazing footprint {grazing_primary} != {expected}"
        );
        let parallel = atlas_tangent_footprint(direction, [0.02, 0.0, 0.0], [1.0, 0.0, 0.0], 10.0);
        assert!(parallel.is_finite() && (parallel - expected).abs() < 1.0e-3);

        // AnyHit footprint: primary rays use only the ray-cone term; secondary/shadow rays add
        // the ray-gen origin footprint hint when it is non-negative.
        assert!((atlas_cutout_footprint(-1.0, 10.0, 0.02) - 0.2).abs() < 1.0e-6);
        assert!((atlas_cutout_footprint(0.2, 5.0, 0.02) - 0.3).abs() < 1.0e-6);
        assert!((atlas_cutout_footprint(f32::NAN, 10.0, 0.02) - 0.2).abs() < 1.0e-6);
        assert!((atlas_cutout_footprint(0.2, -3.0, 0.02) - 0.2).abs() < 1.0e-6);
        assert!((atlas_cutout_footprint(0.0, 10.0, 0.02) - 0.2).abs() < 1.0e-6);

        // The source pins the same constants/algorithm as this CPU mirror.
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_ATLAS_TEXELS_PER_BLOCK 16.0",
            "const float3 dDdx = CameraRight.xyz * (2.0 * abs(CameraRight.w) / max(Viewport.x, 1.0));",
            "const float3 dDdy = -CameraUp.xyz * (2.0 * abs(CameraUp.w) / max(Viewport.y, 1.0));",
            "const float denom = (abs(ndd) < 0.05) ? (ndd >= 0.0 ? 0.05 : -0.05) : ndd;",
            "const float3 dP = t * (dD - D * (ndDelta / denom));",
            "const float2 duvDx = float2(texelFootprint / (float)width, 0.0);",
            "return clamp(log2(rho), 0.0, maxLod);",
            "if (!(rho > 0.0)) return 0.0; // zero or NaN footprint",
        ] {
            assert!(
                shader.contains(token),
                "shader missing atlas footprint token: {token}"
            );
        }
    }

    #[test]
    fn block_atlas_srgb_decode_tint_and_format_flags_match_shader() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        // Exact piecewise sRGB EOTF endpoints and the 0.5 reference value.
        assert_eq!(atlas_srgb_to_linear(0.0), 0.0);
        assert_eq!(atlas_srgb_to_linear(1.0), 1.0);
        assert!((atlas_srgb_to_linear(0.5) - 0.21404).abs() < 2.0e-4);
        assert!((atlas_srgb_to_linear(0.04045) - 0.04045 / 12.92).abs() < 1.0e-6);
        // UNORM atlas text: manual decode then per-face tint. sRGB view format: hardware already
        // linearized, so the shader must not decode a second time.
        let unorm = atlas_albedo([0.5, 0.5, 0.5], [1.0, 0.5, 0.25], false);
        let hw = atlas_albedo([0.5, 0.5, 0.5], [1.0, 0.5, 0.25], true);
        assert!((unorm[0] - 0.21404).abs() < 2.0e-4);
        assert!((unorm[1] - 0.10702).abs() < 2.0e-4);
        assert!((unorm[2] - 0.05351).abs() < 2.0e-4);
        assert!((hw[0] - 0.5).abs() < 1.0e-6);
        assert!((hw[1] - 0.25).abs() < 1.0e-6);
        assert!((hw[2] - 0.125).abs() < 1.0e-6);
        // RenderPearl's GpuFormat has no sRGB variant: the block atlas is RGBA8_UNORM.
        assert!(!format_is_srgb(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert!(format_is_srgb(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB));
        assert!(format_is_srgb(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB));
    }

    #[test]
    fn cutout_alpha_cutoff_is_half_with_an_inclusive_boundary() {
        assert_eq!(CUTOUT_ALPHA_CUTOFF, 0.5);
        // Boundary: 0.5 survives, the next representable value below does not.
        assert!(cutout_alpha_passes(0.5));
        assert!(!cutout_alpha_passes(f32::from_bits(0.5f32.to_bits() - 1)));
        assert!(cutout_alpha_passes(0.500_001));
        assert!(!cutout_alpha_passes(0.499_999));
        assert!(!cutout_alpha_passes(0.0));
        assert!(cutout_alpha_passes(1.0));
        assert!(!cutout_alpha_passes(f32::NAN));
        // RGBA8_UNORM texel boundary: 128/255 (0.50196) is the first passing byte, 127/255
        // (0.49804) is the last discarded byte. 127.5/255 is not representable in RGBA8.
        assert!(!cutout_alpha_byte_passes(127));
        assert!(cutout_alpha_byte_passes(128));
        assert!(!cutout_alpha_byte_passes(0));
        assert!(cutout_alpha_byte_passes(255));
        // The CPU mirror and the shader source constant must agree.
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        assert!(shader.contains("#define RT_PATH_CUTOUT_ALPHA_CUTOFF 0.5"));
    }

    #[test]
    fn cutout_hit_group_and_anyhit_alpha_contract_is_pinned() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_CUTOUT_ALPHA_CUTOFF 0.5",
            "bool CutoutAlphaPasses(uint instancePlusOne, uint primitiveIndex, float2 barycentrics,\n                       float atlasFootprintHint)",
            "if (HitAttributeInstanceCounts.z == 0u) return true;",
            "const HitAttributesSample attributes = SampleHitAttributes(\n        instancePlusOne, primitiveIndex, barycentrics, false);",
            "if (!attributes.valid) return true;",
            "BlockAtlas.GetDimensions(0, atlasWidth, atlasHeight, atlasMips);",
            "float footprint = max(RayTCurrent(), 0.0) * AtlasCameraPixelAngle();",
            "if (atlasFootprintHint >= 0.0) footprint += atlasFootprintHint;",
            "const float atlasLod = AtlasMipLodFromFootprint(",
            "const float alpha = AtlasSampleFiltered(\n        attributes.uv, atlasLod, atlasWidth, atlasHeight, atlasMips).a;",
            "return alpha >= RT_PATH_CUTOUT_ALPHA_CUTOFF;",
            "[shader(\"anyhit\")]\nvoid CutoutAnyHit(inout PathPayload payload, in BuiltInTriangleIntersectionAttributes attr)",
            "if (!CutoutAlphaPasses(InstanceID() + 1u, PrimitiveIndex(), attr.barycentrics,\n                           payload.atlas_footprint))\n        IgnoreHit();",
        ] {
            assert!(
                shader.contains(token),
                "shader missing cutout alpha contract token: {token}"
            );
        }
        // Every TraceRay must drop RAY_FLAG_FORCE_OPAQUE: that flag skips AnyHit shaders, so
        // primary, reflection, transmission, diffuse and shadow rays would otherwise ignore the
        // cutout alpha test. SOLID geometry stays opaque by its BLAS geometry flag + hit group.
        let calls: Vec<&str> = shader.split("TraceRay(").skip(1).collect();
        assert_eq!(
            calls.len(),
            8,
            "expected eight TraceRay call sites (2 primary, shadow, 2 dual-TLAS nearest, \
             opaque post-dielectric branch, primary dielectric exit loop, secondary dielectric exit loop)"
        );
        for call in &calls {
            let end = call.find(");").expect("TraceRay call is terminated");
            assert!(
                !call[..end].contains("RAY_FLAG_FORCE_OPAQUE"),
                "TraceRay still forces opaque and would skip the cutout AnyHit shader"
            );
            assert!(
                call[..end].contains("RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH"),
                "TraceRay lost its first-hit termination flag"
            );
        }
        // The shadow ray still skips ClosestHit: an accepted cutout hit leaves payload.t at -1
        // (occluded); a rejected hit continues to Miss, which writes t = 0 (visible).
        let shadow = calls
            .iter()
            .find(|call| {
                call[..call.find(");").expect("terminated")]
                    .contains("RAY_FLAG_SKIP_CLOSEST_HIT_SHADER")
            })
            .expect("shadow TraceRay call");
        assert!(
            shadow.trim_start().starts_with("Scene,"),
            "the alpha-tested shadow ray must trace the main Scene TLAS"
        );

        // Native pipeline/topology tokens: second hit group in the state object and SBT, BLAS
        // opaque flag only for non-cutout keys, and per-instance hit-group contribution.
        let pipeline_source = include_str!("rtpso.rs");
        for token in [
            "create_state_object_with_cutout",
            "SbtPlan::build_hit_groups",
            "rtpso::CUTOUT_HIT_GROUP",
            "rtpso::PATH_TRACE_HIT_GROUP_RECORDS",
        ] {
            assert!(
                pipeline_source.contains(token),
                "rtpso.rs missing cutout hit-group pipeline token: {token}"
            );
        }
        let accel_source = include_str!("accel.rs");
        for token in [
            "pub const HIT_GROUP_CUTOUT: u32 = 1;",
            "pub const fn hit_group_for_key(key: RtKey) -> u32",
            "pub const fn geometry_flags_for_key(key: RtKey) -> D3D12_RAYTRACING_GEOMETRY_FLAGS",
            "D3D12_RAYTRACING_GEOMETRY_FLAG_NONE",
            "hit_group & 0x00FF_FFFF",
        ] {
            assert!(
                accel_source.contains(token),
                "accel.rs missing cutout instance/BLAS token: {token}"
            );
        }
        let rtpso_source = include_str!("dxr/rtpso.rs");
        for token in [
            "pub const CUTOUT_ANY_HIT: &str = \"CutoutAnyHit\";",
            "pub const CUTOUT_HIT_GROUP: &str = \"CutoutHitGroup\";",
            "pub const PATH_TRACE_HIT_GROUP_RECORDS: u32 = 2;",
        ] {
            assert!(
                rtpso_source.contains(token),
                "dxr/rtpso.rs missing cutout export token: {token}"
            );
        }
        let gpu_source = include_str!("dxr/gpu.rs");
        for token in [
            "create_state_object_with_cutout",
            "AnyHitShaderImport: PCWSTR(cutout_any_hit_name.as_ptr())",
            "HitGroupExport: PCWSTR(cutout_hit_group_name.as_ptr())",
        ] {
            assert!(
                gpu_source.contains(token),
                "dxr/gpu.rs missing cutout state-object token: {token}"
            );
        }
    }

    #[test]
    fn path_trace_atlas_bridge_tokens_are_pinned() {
        // Java -> JNI -> native state -> rt dispatch -> shader. Every link is named so a silent
        // removal of the atlas hand-off fails this CPU-only source contract.
        let java_native = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        ))
        .expect("read Dx12Native.java");
        for token in ["public static native void dx12RtPathTraceSetAtlasSrv(long atlasViewHandle);"]
        {
            assert!(
                java_native.contains(token),
                "Dx12Native.java missing atlas ABI token: {token}"
            );
        }
        let driver = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java"
        ))
        .expect("read Dx12RtShadowDriver.java");
        for token in [
            "getAtlasOrThrow(AtlasIds.BLOCKS)",
            "instanceof Dx12GpuTextureView",
            "Dx12Native.dx12RtPathTraceSetAtlasSrv(",
            "path-trace block atlas SRV bound",
        ] {
            assert!(
                driver.contains(token),
                "Dx12RtShadowDriver.java missing atlas bridge token: {token}"
            );
        }
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read native state.rs");
        for token in [
            "fn rt_path_trace_set_atlas_srv",
            "path_trace_atlas_view",
            "view.copy_source()",
            "redstone_rt::path_trace::PathTraceAtlasSrv::new(",
            "path-trace atlas SRV bound",
        ] {
            assert!(
                native_state.contains(token),
                "native state.rs missing atlas bridge token: {token}"
            );
        }
        let exports = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/exports/w4.rs"
        ))
        .expect("read native exports/w4.rs");
        assert!(exports.contains("Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceSetAtlasSrv"));
    }

    #[test]
    fn the_prototype_is_opt_in_and_explicit() {
        let pipeline_source = include_str!("rtpso.rs");
        // This is the Rust native crate under renderer/crates/native, not the deleted C++ tree.
        // Read at runtime so the static no-native-build-input gate stays clean.
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        let native_state = native_state.as_str();
        assert!(pipeline_source.contains("pub struct PathTracePipeline"));
        // Stage-A wired the pipeline through the native bridge and a second ABI-v2 export; it is
        // still opt-in because Java calls the export only while rt_path_trace=1 and the pipeline
        // is created lazily inside ensure_path_trace_pipeline.
        assert!(native_state.contains("ensure_path_trace_pipeline"));
        assert!(native_state.contains("rt_dispatch_path_trace"));
        assert!(pipeline_source.contains("pub fn upload_material_snapshot"));
    }

    fn sky_day_constants() -> PathTraceConstants {
        let mut constants = PathTraceConstants::default();
        let sun = normalize([0.3, 0.8, 0.2]);
        constants.camera_pos = [8.0, 64.0, 8.0, 1.0];
        constants.sun_direction = [sun[0], sun[1], sun[2], SKY_RELATIVE_SUN_STRENGTH];
        constants.sun_color = [1.0, 0.96, 0.92, 0.267_f32.to_radians().cos()];
        constants.sky_zenith = [0.45, 0.55, 0.72, 0.60];
        constants.sky_horizon = [0.5375, 0.625, 0.7544, 0.45];
        constants
    }

    /// Midpoint solid-angle quadrature of `L * cos(theta)` over the upper hemisphere.
    /// Binning in `cos(theta)` makes `d(omega) = d(cos theta) d(phi)` exact.
    fn sky_hemisphere_irradiance(constants: &PathTraceConstants) -> [f32; 3] {
        const N_COS: u32 = 24;
        const N_PHI: u32 = 48;
        let mut sum = [0.0f32; 3];
        let d_cos = 1.0 / N_COS as f32;
        let d_phi = 2.0 * std::f32::consts::PI / N_PHI as f32;
        for iz in 0..N_COS {
            let cos_theta = (iz as f32 + 0.5) * d_cos;
            let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
            for ip in 0..N_PHI {
                let phi = (ip as f32 + 0.5) * d_phi;
                let dir = [sin_theta * phi.cos(), cos_theta, sin_theta * phi.sin()];
                let radiance = sky_radiance(constants, dir);
                for channel in 0..3 {
                    sum[channel] += radiance[channel] * cos_theta * d_cos * d_phi;
                }
            }
        }
        sum
    }

    #[test]
    fn sky_model_source_contract_is_shared_by_primary_and_every_secondary_lookup() {
        let source =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "float3 SkyAtmosphere(float3 o, float3 d, float3 s)",
            "float3 SkyRadiance(float3 dir)",
            "float SkyHash13(float3 p)",
            "float3 SunIrradiance()",
            "float3 SkySunDiskRadiance()",
            "static const float SKY_RG = 6360000.0;",
            "static const float SKY_RA = 6420000.0;",
            "static const float SKY_HR = 8000.0;",
            "static const float SKY_HM = 1200.0;",
            "static const float3 SKY_BETA_R = float3(5.802e-6, 13.558e-6, 33.1e-6) * 0.06;",
            "static const float SKY_BETA_M = 21e-6 * 0.05;",
            "static const float SKY_SUN_E = 20.0;",
            "static const float SKY_MS = 0.06;",
            "static const float SKY_MIE_G = 0.76;",
            "static const float SKY_SUN_DISK_MAX = 60000.0;",
            "static const int SKY_VIEW_SAMPLES = 12;",
            "static const int SKY_SUN_SAMPLES = 4;",
            "SkyAtmosphere(origin, d, S) * relativeSun",
            "L += SkySunDiskRadiance() * disk * saturate(sunY * 20.0 + 0.5);",
            "nightSky += pow(h, 90.0) * 1.2;",
            "const float3 sunIrradiance = SunIrradiance();",
            // Primary sky miss (same function, alpha 0 background slot).
            "const float3 sky = min(max(SkyRadiance(primary), 0.0), float3(firefly, firefly, firefly));",
            "OutDirectDiffuse[pix] = float4(sky, 0.0);",
            "OutDirectSpecular[pix] = zero;",
            // Secondary sky lookups: opaque post-dielectric branch, primary dielectric reflection,
            // primary dielectric transmission and indirect escape.
            "if (hit.instance == 0u) return SkyRadiance(direction);",
            "radiance = SkyRadiance(R);",
            "radiance = SkyRadiance(exitDirection);",
            "const float3 radiance = throughput * SkyRadiance(L);",
        ] {
            assert!(
                source.contains(token),
                "shader missing sky-model token: {token}"
            );
        }
        assert!(
            !source.contains("lerp(SkyHorizon.rgb * SkyHorizon.w, SkyZenith.rgb * SkyZenith.w, w)"),
            "the placeholder two-colour SkyRadiance must stay removed"
        );
        // Only the definition and the five explicit miss sites may call SkyRadiance.
        // Comments are excluded by counting the call form `SkyRadiance(` in code lines that
        // do not start with a comment marker.
        let calls = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .filter(|line| line.contains("SkyRadiance("))
            .filter(|line| !line.contains("float3 SkyRadiance(float3 dir)"))
            .count();
        assert_eq!(
            calls, 5,
            "expected exactly primary + secondary opaque + reflection + transmission + indirect \
             SkyRadiance calls"
        );
    }

    #[test]
    fn sky_day_zenith_and_horizon_are_finite_positive_and_daylight_blue() {
        let constants = sky_day_constants();
        for dir in [
            [0.0, 1.0, 0.0],
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            normalize([0.4, 0.5, 0.7]),
            normalize([0.0, 0.05, 1.0]),
        ] {
            let sky = sky_radiance(&constants, dir);
            assert!(
                sky.iter().all(|value| value.is_finite() && *value > 0.0),
                "day sky at {dir:?} must be finite positive, got {sky:?}"
            );
        }
        let zenith = sky_radiance(&constants, [0.0, 1.0, 0.0]);
        let horizon = sky_radiance(&constants, [1.0, 0.0, 0.0]);
        assert!(
            zenith[2] > zenith[0],
            "Rayleigh + zenith gradient should make the day zenith blue-dominant: {zenith:?}"
        );
        assert!(
            zenith.iter().sum::<f32>() > 0.5,
            "day zenith must not be dark: {zenith:?}"
        );
        assert!(
            horizon.iter().all(|value| *value > 0.01),
            "day horizon must be lit: {horizon:?}"
        );
        // Camera altitude is part of the model (origin sits on the atmosphere shell), but a
        // few hundred blocks of Minecraft altitude must not visibly change the sky.
        let mut high = constants;
        high.camera_pos[1] = 384.0;
        let high_zenith = sky_radiance(&high, [0.0, 1.0, 0.0]);
        for channel in 0..3 {
            assert!(
                (high_zenith[channel] - zenith[channel]).abs() < 0.05 * zenith[channel] + 1e-4,
                "altitude changed zenith channel {channel}: {zenith:?} -> {high_zenith:?}"
            );
        }
    }

    #[test]
    fn sky_sun_disk_matches_the_nee_cone_energy_and_stays_bounded() {
        // Use a unit-strength sun so the disk stays below the RGBA16F-safety clamp and the
        // analytic energy identity can be checked exactly.
        let mut constants = sky_day_constants();
        constants.sun_direction[3] = 1.0;
        let cos_half = 0.267_f32.to_radians().cos();
        constants.sun_color[3] = cos_half;
        let irradiance = sky_sun_irradiance(&constants);
        let disk = sky_sun_disk_radiance(&constants);
        let sin2 = 1.0 - cos_half * cos_half;
        // Integral of cos(theta) over the sun cone: pi * sin^2(A).
        let projected_solid_angle = std::f32::consts::PI * sin2;
        let solid_angle = sky_sun_cone_solid_angle(cos_half);
        assert!(solid_angle > 0.0 && solid_angle.is_finite());
        assert!(
            (solid_angle - projected_solid_angle).abs() < 1e-4 * projected_solid_angle,
            "cone solid angle {solid_angle} disagrees with pi*sin^2 A {projected_solid_angle}"
        );
        for channel in 0..3 {
            assert!(disk[channel] > 0.0 && disk[channel] < SKY_SUN_DISK_MAX);
            let integrated = disk[channel] * projected_solid_angle;
            assert!(
                (integrated - irradiance[channel]).abs() <= 1e-4 * irradiance[channel],
                "disk channel {channel} carries {integrated}, NEE irradiance is {}",
                irradiance[channel]
            );
        }

        // The disk is visible exactly inside the cone and adds its radiance there.
        let sun = normalize([
            constants.sun_direction[0],
            constants.sun_direction[1],
            constants.sun_direction[2],
        ]);
        let on_sun = sky_radiance(&constants, sun);
        // 2 degrees off the sun is far outside the 0.267-degree cone.
        let off_sun = normalize([sun[0], sun[1] - 0.03, sun[2]]);
        let away = sky_radiance(&constants, off_sun);
        assert!(on_sun.iter().all(|value| value.is_finite()));
        for channel in 0..3 {
            let added = on_sun[channel] - away[channel];
            assert!(
                added >= 0.9 * disk[channel] && added <= 1.1 * disk[channel] + 1.0,
                "sun-direction radiance must add the disk (channel {channel}: +{added}, disk {})",
                disk[channel]
            );
        }

        // Default shipped strength (4.0) at the 0.267-degree cone lands just under the clamp;
        // degenerate / ultra-tiny / huge cones must stay finite, non-negative and bounded.
        let hot = sky_day_constants();
        let hot_disk = sky_sun_disk_radiance(&hot);
        assert!(hot_disk.iter().all(|value| *value <= SKY_SUN_DISK_MAX));
        assert!(hot_disk[0] > 50_000.0, "default disk {hot_disk:?}");
        for cos_cone in [-1.0f32, 0.0, 1e-9, 0.5, 0.999999, 1.0] {
            let mut extreme = sky_day_constants();
            extreme.sun_color[3] = cos_cone;
            let extreme_disk = sky_sun_disk_radiance(&extreme);
            assert!(
                extreme_disk
                    .iter()
                    .all(|value| value.is_finite() && *value >= 0.0 && *value <= SKY_SUN_DISK_MAX),
                "extreme cosCone {cos_cone} produced {extreme_disk:?}"
            );
            for dir in [
                sun,
                [0.0, 1.0, 0.0],
                [1.0, 0.0, 0.0],
                normalize([-0.4, -0.2, 0.9]),
            ] {
                let sky = sky_radiance(&extreme, dir);
                assert!(
                    sky.iter().all(|value| value.is_finite()
                        && *value >= 0.0
                        && *value <= SKY_SUN_DISK_MAX + 10.0),
                    "extreme cosCone {cos_cone} sky at {dir:?} = {sky:?}"
                );
            }
        }
        // Zero sun strength removes the disk and every daylight term.
        let mut dark_sun = sky_day_constants();
        dark_sun.sun_direction[3] = 0.0;
        assert_eq!(sky_sun_disk_radiance(&dark_sun), [0.0, 0.0, 0.0]);
        let no_sun = sky_radiance(&dark_sun, [0.0, 1.0, 0.0]);
        assert!(
            no_sun
                .iter()
                .all(|value| value.is_finite() && *value <= 1e-6),
            "zero sun strength must not leave a day sky: {no_sun:?}"
        );
    }

    #[test]
    fn sky_night_is_dark_with_bounded_star_peaks() {
        let day_constants = sky_day_constants();
        let mut night_constants = sky_day_constants();
        let night_sun = normalize([0.2, -0.8, 0.1]);
        night_constants.sun_direction = [night_sun[0], night_sun[1], night_sun[2], 4.0];
        night_constants.sun_color[3] = 0.267_f32.to_radians().cos();

        let day_irradiance = sky_hemisphere_irradiance(&day_constants);
        let night_irradiance = sky_hemisphere_irradiance(&night_constants);
        assert!(
            day_irradiance
                .iter()
                .all(|value| value.is_finite() && *value > 0.05),
            "day sky hemisphere energy must be positive and substantial: {day_irradiance:?}"
        );
        assert!(
            day_irradiance.iter().all(|value| *value < 20.0),
            "day sky hemisphere energy must be bounded: {day_irradiance:?}"
        );
        assert!(
            night_irradiance
                .iter()
                .all(|value| value.is_finite() && *value >= 0.0),
            "night irradiance must be finite non-negative: {night_irradiance:?}"
        );
        let day_luma =
            0.2126 * day_irradiance[0] + 0.7152 * day_irradiance[1] + 0.0722 * day_irradiance[2];
        let night_luma = 0.2126 * night_irradiance[0]
            + 0.7152 * night_irradiance[1]
            + 0.0722 * night_irradiance[2];
        assert!(
            night_luma * 10.0 < day_luma,
            "night sky irradiance {night_luma} must be far below day {day_luma}"
        );
        assert!(
            night_luma < 0.1,
            "night sky irradiance {night_luma} is not dark"
        );

        // Mean radiance is dominated by the dark night base; sparse stars are bounded peaks.
        let mut sum = 0.0f32;
        let mut count = 0u32;
        let mut peak = 0.0f32;
        for iz in 0..48u32 {
            let cos_theta = (iz as f32 + 0.5) / 48.0;
            let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
            for ip in 0..96u32 {
                let phi = (ip as f32 + 0.5) * 2.0 * std::f32::consts::PI / 96.0;
                let dir = [sin_theta * phi.cos(), cos_theta, sin_theta * phi.sin()];
                let sky = sky_radiance(&night_constants, dir);
                assert!(sky.iter().all(|value| value.is_finite() && *value >= 0.0));
                let luma = 0.2126 * sky[0] + 0.7152 * sky[1] + 0.0722 * sky[2];
                sum += luma;
                count += 1;
                peak = peak.max(sky[0]).max(sky[1]).max(sky[2]);
            }
        }
        let mean = sum / count as f32;
        assert!(mean < 0.05, "night sky mean luminance {mean} is too bright");
        assert!(
            peak <= 1.3,
            "night star peak radiance {peak} exceeds the hash star bound"
        );
        // Below-the-horizon directions (bottom void of the world) stay finite and dark too.
        for dir in [[0.0, -1.0, 0.0], normalize([0.3, -0.4, 0.2])] {
            let below = sky_radiance(&night_constants, dir);
            assert!(below.iter().all(|value| value.is_finite() && *value >= 0.0));
            assert!(below.iter().all(|value| *value <= 1.3));
        }
    }

    #[test]
    fn fresnel_schlick_has_the_expected_endpoints_and_is_monotonic() {
        assert_eq!(fresnel_schlick(0.04, 1.0), 0.04);
        assert!((fresnel_schlick(0.04, 0.0) - 1.0).abs() < 1e-6);
        let mut previous = fresnel_schlick(0.04, 0.0);
        for step in 1..=100 {
            let cos_theta = step as f32 / 100.0;
            let value = fresnel_schlick(0.04, cos_theta);
            assert!(value <= previous + 1e-6 && value >= 0.04 - 1e-6);
            previous = value;
        }
    }

    #[test]
    fn dielectric_fresnel_and_snell_refraction_follow_expected_bounds() {
        let water = dielectric_f0(WATER_IOR);
        let glass = dielectric_f0(GLASS_IOR);
        assert!((water - 0.02006).abs() < 1.0e-4);
        assert!((glass - 0.04).abs() < 1.0e-5);
        assert!(water < glass);

        let normal = refract_direction([0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 1.0 / WATER_IOR)
            .expect("normal incidence must refract");
        assert!((normal[0]).abs() < 1.0e-6);
        assert!((normal[1] + 1.0).abs() < 1.0e-5);
        assert!((dot(normal, normal) - 1.0).abs() < 1.0e-5);

        // 45 degrees in air -> sin(theta_t) = sin(45deg) / 1.33; direction stays downward.
        let incident = normalize([1.0, -1.0, 0.0]);
        let refracted = refract_direction(incident, [0.0, 1.0, 0.0], 1.0 / WATER_IOR)
            .expect("below the critical angle must refract");
        let expected_sin = (0.5_f32).sqrt() / WATER_IOR;
        assert!((refracted[0] - expected_sin).abs() < 1.0e-5);
        assert!(refracted[1] < 0.0);
        assert!((dot(refracted, refracted) - 1.0).abs() < 1.0e-5);

        // Water -> air above the critical angle (sin > 1/1.33): total internal reflection.
        let steep_exit = normalize([0.866, 0.5, 0.0]);
        assert!(refract_direction(steep_exit, [0.0, -1.0, 0.0], WATER_IOR).is_none());
        // Just below the critical angle still refracts.
        let shallow_exit = normalize([0.5, 0.866, 0.0]);
        assert!(refract_direction(shallow_exit, [0.0, -1.0, 0.0], WATER_IOR).is_some());
    }

    #[test]
    fn beer_lambert_absorption_is_per_channel_positive_and_bounded() {
        let white = [1.0_f32, 1.0, 1.0];
        let water = absorb_through(white, 2.0, WATER_ABSORPTION, WATER_MAX_THICKNESS);
        assert!(
            water[0] < water[1] && water[1] < water[2],
            "red absorbs fastest"
        );
        assert!(water[0] > 0.0 && water[2] <= 1.0);
        assert_eq!(
            absorb_through([2.0, 3.0, 4.0], 0.0, WATER_ABSORPTION, WATER_MAX_THICKNESS),
            [2.0, 3.0, 4.0]
        );

        // Distances beyond the medium maximum give the same bounded result as the maximum.
        let far = absorb_through(white, 100.0, WATER_ABSORPTION, WATER_MAX_THICKNESS);
        let at_max = absorb_through(
            white,
            WATER_MAX_THICKNESS,
            WATER_ABSORPTION,
            WATER_MAX_THICKNESS,
        );
        for channel in 0..3 {
            assert!((far[channel] - at_max[channel]).abs() < 1.0e-6);
            assert!(far[channel] > 0.0);
        }
        // Negative distance clamps to zero attenuation.
        assert_eq!(
            absorb_through(white, -5.0, WATER_ABSORPTION, WATER_MAX_THICKNESS),
            white
        );
        // Thin glass is nearly clear across the visible range.
        let glass = absorb_through(
            white,
            GLASS_MAX_THICKNESS,
            GLASS_ABSORPTION,
            GLASS_MAX_THICKNESS,
        );
        assert!(glass[0] > 0.95 && glass[1] > 0.95 && glass[2] > 0.95);
    }

    #[test]
    fn parallel_slab_exit_restores_the_incident_direction_and_tir_is_reported() {
        // A ray entering and exiting opposite parallel glass faces must leave parallel to its
        // incident direction. Entry is air -> glass eta = 1/1.5; exit is glass -> air eta = 1.5
        // with the exit normal facing against the inside ray.
        let incident = normalize([0.6, -0.8, 0.0]);
        let inside = refract_direction(incident, [0.0, 1.0, 0.0], 1.0 / GLASS_IOR)
            .expect("entry must refract into glass");
        assert!(inside[1] < 0.0);
        let outside = refract_direction(inside, [0.0, 1.0, 0.0], GLASS_IOR)
            .expect("exit below critical angle must refract into air");
        assert!((outside[0] - incident[0]).abs() < 1.0e-5);
        assert!((outside[1] - incident[1]).abs() < 1.0e-5);
        assert!((dot(outside, outside) - 1.0).abs() < 1.0e-5);

        // 60 degrees from the inside normal exceeds glass->air critical angle (sin > 1/1.5).
        let inside_steep = normalize([0.866, -0.5, 0.0]);
        assert!(refract_direction(inside_steep, [0.0, 1.0, 0.0], GLASS_IOR).is_none());
    }

    #[test]
    fn optical_class_flag_matrix_selects_per_class_ior_roughness_absorption() {
        use OpticalClass::*;
        let water = dielectric_optics(Water.flag_bits(), true);
        assert_eq!(water.class, Water);
        assert_eq!(water.ior, WATER_IOR);
        assert_eq!(water.roughness, WATER_ROUGHNESS);
        assert_eq!(water.absorption, WATER_ABSORPTION);
        assert_eq!(water.max_thickness, WATER_MAX_THICKNESS);
        assert!((water.ior - 1.33).abs() < 1e-6);

        let flowing = dielectric_optics(FlowingWater.flag_bits(), true);
        assert_eq!(flowing.class, FlowingWater);
        assert_eq!(flowing.ior, WATER_IOR);
        assert_eq!(flowing.roughness, FLOWING_WATER_ROUGHNESS);
        assert_eq!(flowing.absorption, WATER_ABSORPTION);
        assert!(flowing.roughness > water.roughness);

        let glass = dielectric_optics(Glass.flag_bits() | FLAG_GLASS, true);
        assert_eq!(glass.class, Glass);
        assert_eq!(glass.ior, GLASS_IOR);
        assert_eq!(glass.roughness, GLASS_ROUGHNESS);
        assert_eq!(glass.absorption, GLASS_ABSORPTION);
        assert_eq!(glass.max_thickness, GLASS_MAX_THICKNESS);
        assert!((glass.ior - 1.50).abs() < 1e-6);

        let stained = dielectric_optics(StainedGlass.flag_bits() | FLAG_GLASS, true);
        assert_eq!(stained.class, StainedGlass);
        assert_eq!(stained.ior, GLASS_IOR);
        assert_eq!(stained.roughness, STAINED_GLASS_ROUGHNESS);
        assert_eq!(stained.absorption, STAINED_GLASS_ABSORPTION);
        assert_eq!(stained.max_thickness, GLASS_MAX_THICKNESS);
        assert!(stained.absorption[0] > glass.absorption[0]);

        let ice = dielectric_optics(Ice.flag_bits(), true);
        assert_eq!(ice.class, Ice);
        assert_eq!(ice.ior, ICE_IOR);
        assert_eq!(ice.roughness, ICE_ROUGHNESS);
        assert_eq!(ice.absorption, ICE_ABSORPTION);
        assert_eq!(ice.max_thickness, ICE_MAX_THICKNESS);
        assert!((ice.ior - 1.31).abs() < 1e-6);
        assert!(ice.ior < water.ior && water.ior < glass.ior);
        assert!(glass.roughness > water.roughness);
        assert!(ice.roughness > glass.roughness);

        // Explicit non-dielectric classes still decode as themselves in the shared flag
        // contract, but the layer-2 transport branch keeps the legacy water fallback.
        for class in [Opaque, LeavesCutout, Unknown] {
            assert_eq!(OpticalClass::from_flags(class.flag_bits()), class);
            let fallback = dielectric_optics(class.flag_bits(), true);
            assert_eq!(fallback.class, Water, "{class:?}");
            assert_eq!(fallback.ior, WATER_IOR);
        }
        // No material table (old DLL / synthetic probe) and legacy bit-2 glass rows.
        assert_eq!(dielectric_optics(0, false).class, Water);
        let legacy_glass = dielectric_optics(FLAG_GLASS, true);
        assert_eq!(legacy_glass.class, Glass);
        assert_eq!(legacy_glass.ior, GLASS_IOR);
        assert_eq!(
            OpticalClass::from_flags(FLAG_GLASS),
            OpticalClass::Glass,
            "bit 2 keeps its legacy meaning when the class nibble is zero"
        );

        // Exit validation compares medium families, never raw block identity.
        assert!(exit_matches_medium(Water, FlowingWater.flag_bits(), true));
        assert!(exit_matches_medium(Water, Water.flag_bits(), true));
        assert!(exit_matches_medium(Glass, StainedGlass.flag_bits(), true));
        assert!(!exit_matches_medium(Water, Glass.flag_bits(), true));
        assert!(!exit_matches_medium(Glass, Water.flag_bits(), true));
        assert!(!exit_matches_medium(Ice, Glass.flag_bits(), true));
        assert!(exit_matches_medium(Ice, Ice.flag_bits(), true));
        assert!(
            exit_matches_medium(Ice, 0, false),
            "missing grid keeps fallback"
        );
        assert_eq!(DIELECTRIC_MAX_EXIT_ITERATIONS, 4);
    }

    #[test]
    fn exact_dielectric_fresnel_meets_f0_grazing_tir_and_split_bounds() {
        for ior in [WATER_IOR, GLASS_IOR, ICE_IOR] {
            let f0 = dielectric_f0(ior);
            let normal = dielectric_fresnel(1.0 / ior, 1.0);
            assert!(
                (normal - f0).abs() < 1e-6,
                "normal-incidence Fresnel for ior {ior}: {normal} vs {f0}"
            );
            // Entering from air at grazing incidence reflects completely.
            assert!((dielectric_fresnel(1.0 / ior, 0.0) - 1.0).abs() < 1e-6);
            // Fresnel rises monotonically as the incidence cosine falls.
            let mut previous = normal;
            for step in 1..=100 {
                let cos_i = 1.0 - step as f32 / 100.0;
                let value = dielectric_fresnel(1.0 / ior, cos_i);
                assert!(value.is_finite());
                assert!(value >= previous - 1e-6 && value <= 1.0 + 1e-6);
                previous = value;
            }
            for cos_i in [1.0, 0.8, 0.5, 0.2, 0.0] {
                let f = dielectric_fresnel(1.0 / ior, cos_i).clamp(0.0, 1.0);
                let transmitted = 1.0 - f;
                assert!(
                    (f + transmitted - 1.0).abs() < 1e-6,
                    "split must conserve energy"
                );
                // Five-percent Fresnel guide reapplication reconstructs the full split.
                let reflected_radiance = 2.5f32;
                let transmitted_radiance = 0.75f32;
                let full = f * reflected_radiance + transmitted * transmitted_radiance;
                let guide_reapplied = reflected_radiance * f + transmitted_radiance * (1.0 - f);
                assert!((full - guide_reapplied).abs() < 1e-5);
            }
        }
        // Internal glass->air reflection reaches 1 at TIR (critical sin = 1/1.5).
        let critical_cos = (1.0 - 1.0 / (GLASS_IOR * GLASS_IOR)).sqrt();
        assert!(dielectric_fresnel(GLASS_IOR, critical_cos * 0.99) >= 0.999_9);
        assert!(dielectric_fresnel(GLASS_IOR, critical_cos * 1.01) < 0.99);
        // Internal below-critical reflectance matches Fresnel symmetry with the entry angle.
        let cos_outside = 0.6f32;
        let sin_outside = (1.0 - cos_outside * cos_outside).sqrt();
        let sin_inside = sin_outside / GLASS_IOR;
        let cos_inside = (1.0 - sin_inside * sin_inside).sqrt();
        let outside = dielectric_fresnel(1.0 / GLASS_IOR, cos_outside);
        let inside = dielectric_fresnel(GLASS_IOR, cos_inside);
        assert!((outside - inside).abs() < 1e-5, "{outside} vs {inside}");
    }

    #[test]
    fn secondary_dielectric_trace_mode_tests_both_tlas_families_and_is_bounded() {
        use SecondaryHitSurface::{Dielectric, Opaque};
        assert_eq!(choose_secondary_hit(None, None), None);
        assert_eq!(choose_secondary_hit(Some(4.0), None), Some(Opaque));
        assert_eq!(choose_secondary_hit(None, Some(4.0)), Some(Dielectric));
        assert_eq!(choose_secondary_hit(Some(4.0), Some(3.5)), Some(Dielectric));
        assert_eq!(choose_secondary_hit(Some(3.5), Some(4.0)), Some(Opaque));
        // `water.t < opaque.t` keeps the opaque hit on an exact tie.
        assert_eq!(choose_secondary_hit(Some(4.0), Some(4.0)), Some(Opaque));
        // A non-finite water distance compares false in HLSL and cannot displace an opaque hit.
        assert_eq!(
            choose_secondary_hit(Some(4.0), Some(f32::NAN)),
            Some(Opaque)
        );
        assert_eq!(choose_secondary_hit(None, Some(f32::NAN)), Some(Dielectric));

        assert_eq!(SECONDARY_DIELECTRIC_MAX_ENTRIES, 1);
        assert_eq!(
            SECONDARY_DIELECTRIC_MAX_EXIT_ITERATIONS,
            DIELECTRIC_MAX_EXIT_ITERATIONS
        );
        assert_eq!(
            SECONDARY_DIELECTRIC_TRACE_CALLS,
            2 + 1 + SECONDARY_DIELECTRIC_MAX_EXIT_ITERATIONS + 1
        );
        assert_eq!(SECONDARY_DIELECTRIC_TRACE_CALLS, 8);
    }

    #[test]
    fn secondary_dielectric_exit_loop_handles_tir_media_and_max_depth() {
        let glass = dielectric_optics(OpticalClass::Glass.flag_bits(), true);
        let max_iterations = SECONDARY_DIELECTRIC_MAX_EXIT_ITERATIONS;

        // A ray that finds no exit face leaves to sky with the bounded slab absorption distance.
        let miss = trace_secondary_exit(glass, &[SecondaryExitProbe::Miss], max_iterations);
        assert!(!miss.exited && !miss.blocked_by_other_medium && !miss.exhausted);
        assert_eq!(miss.transmission, 1.0);
        assert_eq!(miss.iterations, 1);
        assert_eq!(miss.path_length, glass.max_thickness);

        // cos_exit = 0.2 is above glass's critical angle (TIR); cos_exit = 0.8 refracts out.
        let exited = trace_secondary_exit(
            glass,
            &[
                SecondaryExitProbe::Interface {
                    distance: 0.4,
                    cos_exit: 0.2,
                },
                SecondaryExitProbe::Interface {
                    distance: 0.6,
                    cos_exit: 0.8,
                },
            ],
            max_iterations,
        );
        assert!(exited.exited && !exited.blocked_by_other_medium && !exited.exhausted);
        assert_eq!(exited.iterations, 2);
        assert_eq!(exited.tir_bounces, 1);
        assert!((exited.path_length - 1.0).abs() < 1e-6);
        let expected_exit = 1.0 - dielectric_fresnel(glass.ior, 0.8);
        assert!((exited.transmission - expected_exit).abs() < 1e-5);
        // Entry reflection plus both transmitted interfaces cannot exceed unit energy.
        let entry_f = dielectric_fresnel(1.0 / glass.ior, 0.7);
        assert!(entry_f + (1.0 - entry_f) * exited.transmission <= 1.0 + 1e-5);
        let absorbed = absorb_through(
            [1.0, 1.0, 1.0],
            exited.path_length,
            glass.absorption,
            glass.max_thickness,
        );
        assert!(
            absorbed
                .iter()
                .all(|value| value.is_finite() && *value > 0.9 && *value <= 1.0)
        );

        // A second medium family is not crossed as air; the path contributes zero transmission
        // while retaining the accumulated inside distance for diagnostics.
        let blocked = trace_secondary_exit(
            glass,
            &[
                SecondaryExitProbe::Interface {
                    distance: 0.3,
                    cos_exit: 0.2,
                },
                SecondaryExitProbe::OtherMedium { distance: 0.2 },
            ],
            max_iterations,
        );
        assert!(!blocked.exited && blocked.blocked_by_other_medium && !blocked.exhausted);
        assert_eq!(blocked.transmission, 0.0);
        assert_eq!(blocked.tir_bounces, 1);
        assert_eq!(blocked.iterations, 2);
        assert!((blocked.path_length - 0.5).abs() < 1e-6);

        // Four TIR faces exhaust the hard cap instead of leaking out of the medium.
        let tir_probe = SecondaryExitProbe::Interface {
            distance: 0.25,
            cos_exit: 0.1,
        };
        let exhausted = trace_secondary_exit(glass, &[tir_probe; 4], 4);
        assert!(exhausted.exhausted && !exhausted.exited && !exhausted.blocked_by_other_medium);
        assert_eq!(exhausted.transmission, 0.0);
        assert_eq!(exhausted.iterations, 4);
        assert_eq!(exhausted.tir_bounces, 4);
        assert!((exhausted.path_length - 1.0).abs() < 1e-6);
    }

    #[test]
    fn water_bounds_slab_culling_skips_only_guaranteed_misses() {
        let bounds = WaterFamilyBounds {
            lower: [-8.0, 0.0, -8.0],
            upper: [24.0, 16.0, 24.0],
        };
        assert!(bounds.is_conservative());
        let scene_bounds = SceneBounds {
            lower: bounds.lower,
            upper: bounds.upper,
        };
        // Absent family, or present family without conservative bounds, disables water traces.
        assert!(water_trace_bounds(0, None).is_none());
        assert!(water_trace_bounds(0, Some(scene_bounds)).is_none());
        assert!(water_trace_bounds(1, None).is_none());
        assert_eq!(water_trace_bounds(1, Some(scene_bounds)), Some(bounds));

        // Clear misses in each axis and for a diagonal.
        assert!(!bounds.ray_may_hit([-32.0, 8.0, 0.0], [-1.0, 0.0, 0.0], 0.0, 128.0));
        assert!(!bounds.ray_may_hit([0.0, 32.0, 0.0], [0.0, 1.0, 0.0], 0.0, 128.0));
        assert!(!bounds.ray_may_hit([0.0, 8.0, 32.0], [0.0, 0.0, 1.0], 0.0, 128.0));
        assert!(!bounds.ray_may_hit([-4.0, -4.0, -4.0], [-1.0, -1.0, -1.0], 0.0, 128.0));
        // Segment ends before the box, or starts after it.
        assert!(!bounds.ray_may_hit([-32.0, 8.0, 0.0], [1.0, 0.0, 0.0], 0.0, 10.0));
        assert!(!bounds.ray_may_hit([32.0, 8.0, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        // Negative segment entirely behind the origin.
        assert!(!bounds.ray_may_hit([0.0, 8.0, 0.0], [0.0, 1.0, 0.0], -100.0, -1.0));
        // Parallel to a slab while inside the other two slabs is a possible hit; outside one is not.
        assert!(bounds.ray_may_hit([-32.0, 8.0, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        assert!(!bounds.ray_may_hit([-32.0, 32.0, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        // Diagonal crossing and a segment starting inside the box.
        assert!(bounds.ray_may_hit([-32.0, -16.0, -32.0], [1.0, 1.0, 1.0], 0.0, 128.0));
        assert!(bounds.ray_may_hit([0.0, 8.0, 0.0], [0.0, 1.0, 0.0], 0.0, 128.0));
        // Touch on the box face is inclusive (conservative): traced, not culled.
        assert!(bounds.ray_may_hit([-32.0, 0.0, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        assert!(bounds.ray_may_hit([24.0, 8.0, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        // The outward epsilon keeps a grazing ray that lands just outside the reported face.
        assert!(bounds.ray_may_hit([-32.0, -0.0005, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        // An almost-parallel ray is culled only when its whole (tiny) motion range stays outside.
        assert!(!bounds.ray_may_hit([-8.002, 8.0, 0.0], [1e-13, 0.0, 0.0], 0.0, 1e6));
        assert!(bounds.ray_may_hit([-8.002, 8.0, 0.0], [1e-13, 0.0, 0.0], 0.0, 1e20));
        // Zero-length/zero-direction segment: inside cannot be culled, outside is a guaranteed miss.
        assert!(bounds.ray_may_hit([0.0, 8.0, 0.0], [0.0, 0.0, 0.0], 0.0, 0.0));
        assert!(!bounds.ray_may_hit([-32.0, 8.0, 0.0], [0.0, 0.0, 0.0], 0.0, 128.0));
        // A point box still catches a ray through the point and misses otherwise.
        let point = WaterFamilyBounds {
            lower: [1.0, 2.0, 3.0],
            upper: [1.0, 2.0, 3.0],
        };
        assert!(point.ray_may_hit([0.0, 0.0, 0.0], [1.0, 2.0, 3.0], 0.0, 128.0));
        assert!(!point.ray_may_hit([0.0, 0.0, 1.0], [1.0, 2.0, 3.0], 0.0, 128.0));

        // Conservative failures: any non-finite input or invalid bounds must never cull.
        assert!(bounds.ray_may_hit([f32::NAN, 8.0, 0.0], [1.0, 0.0, 0.0], 0.0, 128.0));
        assert!(bounds.ray_may_hit([0.0, 8.0, 0.0], [1.0, f32::INFINITY, 0.0], 0.0, 128.0));
        assert!(bounds.ray_may_hit([0.0, 8.0, 0.0], [1.0, 0.0, 0.0], f32::NAN, 128.0));
        assert!(bounds.ray_may_hit([0.0, 8.0, 0.0], [1.0, 0.0, 0.0], 0.0, f32::INFINITY));
        assert!(bounds.ray_may_hit(
            [0.0, 8.0, 0.0],
            [1.0, 0.0, 0.0],
            f32::INFINITY,
            f32::INFINITY
        ));
        let inverted = WaterFamilyBounds {
            lower: [1.0, 1.0, 1.0],
            upper: [0.0, 0.0, 0.0],
        };
        assert!(!inverted.is_conservative());
        assert!(inverted.ray_may_hit([-32.0, 8.0, 0.0], [-1.0, 0.0, 0.0], 0.0, 128.0));
        let non_finite = WaterFamilyBounds {
            lower: [f32::NAN, 0.0, 0.0],
            upper: [1.0, 1.0, 1.0],
        };
        assert!(!non_finite.is_conservative());
        assert!(non_finite.ray_may_hit([-32.0, 8.0, 0.0], [-1.0, 0.0, 0.0], 0.0, 128.0));

        // Opaque-front candidate shortening mirrors WaterTraceTMax.
        assert_eq!(water_trace_tmax(128.0, None), 128.0);
        assert_eq!(water_trace_tmax(128.0, Some(5.0)), 5.0);
        assert_eq!(water_trace_tmax(128.0, Some(-1.0)), 128.0);
        assert_eq!(water_trace_tmax(128.0, Some(f32::NAN)), 128.0);
        assert_eq!(water_trace_tmax(128.0, Some(256.0)), 128.0);
        // An opaque hit before the water AABB makes the shortened segment a guaranteed miss.
        assert!(!bounds.ray_may_hit(
            [-32.0, 8.0, 0.0],
            [1.0, 0.0, 0.0],
            0.0,
            water_trace_tmax(128.0, Some(16.0))
        ));
        // An opaque hit behind the near water face still traces the water candidate.
        assert!(bounds.ray_may_hit(
            [-32.0, 8.0, 0.0],
            [1.0, 0.0, 0.0],
            0.0,
            water_trace_tmax(128.0, Some(40.0))
        ));
    }

    #[test]
    fn water_family_culling_source_contract_is_pinned() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_WATER_BOUNDS_EPSILON 0.001",
            "cbuffer PathTraceWaterBounds : register(b3)",
            "float4 WaterBoundsMin;",
            "float4 WaterBoundsMax;",
            "bool WaterRayMayHit(float3 origin, float3 direction, float tmin, float tmax)",
            "if (WaterBoundsMin.w < 0.5) return false;",
            "if (any(isnan(origin)) || any(isinf(origin))",
            "if (abs(d) < 1e-12)",
            "return tNear <= tFar;",
            "float WaterTraceTMax(float tmax, PathPayload opaque)",
            "WaterRayMayHit(origin, direction, tmin, WaterTraceTMax(tmax, opaque))",
            "WaterRayMayHit(exitOrigin, exitDirection, er.TMin, er.TMax)",
            "WaterRayMayHit(ray.Origin, ray.Direction, ray.TMin, WaterTraceTMax(ray.TMax, opaque))",
        ] {
            assert!(
                shader.contains(token),
                "shader missing P-022c water-culling token: {token}"
            );
        }
        assert_eq!(
            shader.matches("if (WaterRayMayHit(").count(),
            4,
            "all four WaterScene trace sites (nearest, secondary exit, primary, primary exit) \
             must be guarded by the conservative slab test"
        );
        let water_calls: Vec<usize> = shader
            .match_indices("TraceRay(WaterScene,")
            .map(|(index, _)| index)
            .collect();
        assert_eq!(water_calls.len(), 4, "expected four WaterScene trace sites");
        for index in water_calls {
            let prefix = &shader[index.saturating_sub(1200)..index];
            assert!(
                prefix.contains("if (WaterRayMayHit("),
                "unguarded WaterScene TraceRay near byte {index}"
            );
        }

        let dispatch_source = include_str!("path_trace.rs");
        for token in [
            "pub struct WaterFamilyBounds",
            "pub const WATER_BOUNDS_EPSILON: f32 = 0.001;",
            "pub fn water_trace_bounds(",
            "pub fn water_trace_tmax(",
            "water_trace_bounds(water_tlas.instance_count(), scene.water_bounds())",
            "PATH_TRACE_ROOT_WATER_BOUNDS",
            "PATH_TRACE_WATER_BOUNDS_DWORDS",
        ] {
            assert!(
                dispatch_source.contains(token),
                "path_trace dispatch missing P-022c bounds token: {token}"
            );
        }
        let accel_source = include_str!("accel.rs");
        for token in [
            "pub fn water_bounds(&self) -> Option<SceneBounds>",
            "water_family_bounds(&self.scene, entries.iter().map(|(key, _)| *key))",
            "fn water_family_bounds(",
            "self.water_bounds = None;",
        ] {
            assert!(
                accel_source.contains(token),
                "accel scene missing P-022c water-bounds token: {token}"
            );
        }
    }

    #[test]
    fn secondary_dielectric_source_contract_pins_dual_tlas_and_non_recursive_branches() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "bool TraceSecondaryNearest(",
            "return water.instance != 0u && (opaque.instance == 0u || water.t < opaque.t);",
            "float3 TraceOpaqueSecondaryRadiance(",
            "float3 ShadeDielectricSecondary(",
            "const bool reflectionHitsWater = TraceSecondaryNearest(",
            "const bool transmissionHitsWater = TraceSecondaryNearest(",
            "const bool nextHitsWater = TraceSecondaryNearest(",
            "radiance = ShadeDielectricSecondary(",
            "radiance = F * reflected;",
            "radiance += (1.0 - F) * exitTransmission * transmitted;",
            "transmitted = AbsorbThrough(transmitted, exitDistance, optics.sigma,",
            "const float3 radiance = throughput * ShadeDielectricSecondary(",
            "firstContinuationDistance = nextWater.t;",
            "if (firstLobe == 0) indirectDiffuse += radiance;",
            "else indirectSpecular += radiance;",
            // The primary water guide/transmission contract must remain in place.
            "primaryDiffuseAlbedo = float3(1.0 - F, 1.0 - F, 1.0 - F);",
            "primarySpecularF0 = F;",
            "primarySpecularF0RGB = float3(F, F, F);",
            "directSpecular += radiance;",
            "directDiffuse += radiance;",
        ] {
            assert!(
                shader.contains(token),
                "shader missing P-022b secondary dielectric token: {token}"
            );
        }

        let opaque_start = shader
            .find("float3 TraceOpaqueSecondaryRadiance(")
            .expect("TraceOpaqueSecondaryRadiance definition");
        let secondary_start = shader
            .find("float3 ShadeDielectricSecondary(")
            .expect("ShadeDielectricSecondary definition");
        assert!(opaque_start < secondary_start);
        let opaque_window = &shader[opaque_start..secondary_start];
        assert!(
            opaque_window.contains("TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,")
        );
        assert!(
            !opaque_window.contains("WaterScene"),
            "the post-dielectric opaque helper must not re-enter the water TLAS"
        );
        assert!(
            !opaque_window.contains("ShadeDielectricSecondary("),
            "the opaque helper must not recurse into dielectric transport"
        );

        let raygen_marker = "// Ray-gen";
        let secondary_end = secondary_start
            + shader[secondary_start..]
                .find(raygen_marker)
                .expect("Ray-gen marker");
        let secondary_window = &shader[secondary_start..secondary_end];
        let body_open = secondary_window
            .find('{')
            .expect("ShadeDielectricSecondary body");
        let secondary_body = &secondary_window[body_open..];
        assert!(
            !secondary_body.contains("ShadeDielectricSecondary("),
            "ShadeDielectricSecondary must not call itself recursively"
        );
        assert!(
            !secondary_body.contains("TraceSecondaryNearest("),
            "a secondary dielectric event must not recurse into the dual-TLAS nearest trace"
        );
        assert!(
            secondary_body
                .contains("TraceRay(WaterScene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,")
        );
        assert!(secondary_body.contains("internalBounce < RT_PATH_DIELECTRIC_MAX_EXIT"));
        assert!(secondary_body.contains("TraceOpaqueSecondaryRadiance("));
    }

    #[test]
    fn optical_class_flag_contract_is_pinned_across_java_native_and_hlsl() {
        let java = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/BlockMaterialLibrary.java"
        ))
        .expect("read BlockMaterialLibrary.java");
        for token in [
            "UNKNOWN(0)",
            "OPAQUE(1)",
            "WATER(2)",
            "FLOWING_WATER(3)",
            "GLASS(4)",
            "STAINED_GLASS(5)",
            "ICE(6)",
            "LEAVES_CUTOUT(7)",
            "private static final int FLAG_GLASS = 4;",
            "private static final int FLAG_FOLIAGE = 8;",
            "static final int OPTICAL_CLASS_SHIFT = 4;",
            "static final int OPTICAL_CLASS_MASK = 0xF;",
            "public static OpticalClass classifyKey(String blockKey)",
            "public static OpticalClass opticalClass(BlockState state)",
            "static int packLowFlags(boolean normalMap, boolean specularMap, boolean glassLike,",
            "blockKey.contains(\"leaves\")",
        ] {
            assert!(
                java.contains(token),
                "Java material table missing optical contract token: {token}"
            );
        }
        assert!(
            !java.contains("final boolean glassLike = blockKey.contains(\"glass\");"),
            "the legacy glass name heuristic must be replaced by the explicit class"
        );
        assert!(
            java.contains(
                "final OpticalClass opticalClass = opticalClass(block.defaultBlockState());"
            ),
            "pushToNative must classify each row explicitly"
        );
        assert!(
            java.contains("| ((cls & OPTICAL_CLASS_MASK) << OPTICAL_CLASS_SHIFT);"),
            "class bits must be packed into the shared flag nibble"
        );

        // Native Rust constants and Java literals are one contract.
        assert_eq!(crate::materials::FLAG_GLASS, 4);
        assert_eq!(crate::materials::FLAG_FOLIAGE, 8);
        assert_eq!(crate::materials::OPTICAL_CLASS_SHIFT, 4);
        assert_eq!(crate::materials::OPTICAL_CLASS_MASK, 0xF);
        for class in [
            OpticalClass::Unknown,
            OpticalClass::Opaque,
            OpticalClass::Water,
            OpticalClass::FlowingWater,
            OpticalClass::Glass,
            OpticalClass::StainedGlass,
            OpticalClass::Ice,
            OpticalClass::LeavesCutout,
        ] {
            assert_eq!(
                OpticalClass::from_code(class.code()),
                class,
                "native optical code roundtrip"
            );
        }

        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_OPTICAL_CLASS_SHIFT 4u",
            "#define RT_PATH_OPTICAL_CLASS_MASK 0xFu",
            "#define RT_PATH_OPTICAL_UNKNOWN 0u",
            "#define RT_PATH_OPTICAL_OPAQUE 1u",
            "#define RT_PATH_OPTICAL_WATER 2u",
            "#define RT_PATH_OPTICAL_FLOWING_WATER 3u",
            "#define RT_PATH_OPTICAL_GLASS 4u",
            "#define RT_PATH_OPTICAL_STAINED_GLASS 5u",
            "#define RT_PATH_OPTICAL_ICE 6u",
            "#define RT_PATH_OPTICAL_LEAVES_CUTOUT 7u",
            "#define RT_PATH_DIELECTRIC_MAX_EXIT 4",
            "uint cls = (blockFlags >> RT_PATH_OPTICAL_CLASS_SHIFT) & RT_PATH_OPTICAL_CLASS_MASK;",
            "const bool hasBlock = LookupLabPbrAlbedo(P - N * 0.01, blockAlbedo, blockFlags);",
            "const DielectricOptics optics = SelectDielectricOptics(blockFlags, hasBlock);",
            "const float3 waterFallback = BlockFaceNormal(P, primary);",
            "N = ResolveHitNormal(waterAttributes, P, primary, waterFallback);",
            "const float F = clamp(DielectricFresnel(1.0 / ior, cosI), 0.0, 1.0);",
            "if (optics.roughness > 0.0)",
            "const float ru1 = Rand(rng);",
            "const float ru2 = Rand(rng);",
            "if (SampleGgxHalfVector(N, optics.roughness, ru1, ru2, Hr))",
            "internalBounce < RT_PATH_DIELECTRIC_MAX_EXIT",
            "if (!ExitMatchesPrimaryMedium(optics.opticalClass, Pe, Ne))",
            "const float exitF = clamp(DielectricFresnel(ior, cosExit), 0.0, 1.0);",
            "exitTransmission = 1.0 - exitF;",
            "if (loopCompleted || blockedByOtherMedium)",
            "radiance = AbsorbThrough(radiance, exitDistance, sigma, maxThickness);",
            "radiance *= exitTransmission;",
        ] {
            assert!(
                shader.contains(token),
                "shader missing optical-class primary transport token: {token}"
            );
        }
        assert!(
            !shader.contains("isGlass ? BlockFaceNormal(P, primary)"),
            "water must not keep the old hardcoded +Y fallback"
        );
        // The new primary branch must not disturb the shared physical-sky, atlas or cutout
        // contracts; those remain covered by their own source-contract tests above.
        assert!(shader.contains("float3 SkyRadiance(float3 dir)"));
        assert!(shader.contains("float4 AtlasSampleFiltered(float2 uv, float lod, uint width, uint height, uint mipCount)"));
        assert!(shader.contains("#define RT_PATH_CUTOUT_ALPHA_CUTOFF 0.5"));
    }

    #[test]
    fn tlas_proxy_cube_shader_tokens_pin_hit_attributes_and_flat_shading() {
        let source =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        // The proxy instance tag is the same value the CPU instance table writes and the bytes
        // spell ASCII "PRXY".
        let tag = format!(
            "{:#010X}u",
            crate::hit_attributes::HIT_ATTRIBUTE_PROXY_INSTANCE_TAG
        );
        assert_eq!(tag, "0x59585250u");
        assert!(source.contains(&format!("#define RT_PATH_PROXY_INSTANCE_TAG {tag}")));
        assert_eq!(crate::hit_attributes::HIT_ATTRIBUTE_PROXY_FACE_COUNT, 6);
        assert_eq!(
            crate::hit_attributes::HIT_ATTRIBUTE_PROXY_FACE_NORMALS.len(),
            6
        );
        for token in [
            // Hit-attribute proxy payload extraction (same 112 B records as terrain, six per box).
            "result.kind = (uint)max(rec.normal.w, 0.0);",
            "result.color = rec.rgb.rgb;",
            "result.emission = max(rec.rgb.w, 0.0);",
            "result.thickness = max(rec.uv01.x, 0.0);",
            "const bool isProxy = !waterFamily && inst.reserved0 == RT_PATH_PROXY_INSTANCE_TAG;",
            // Flat/tinted proxy shading + the shared terrain/proxy material resolver.
            "void ResolveProxySurface(HitAttributesSample attributes, out float3 albedo, out float roughness,",
            "albedo = saturate(attributes.color);",
            "emission = albedo * max(attributes.emission, 0.0) * RT_PATH_PROXY_EMISSION_SCALE;",
            "if (attributes.proxy)",
            "ResolveHitSurface(P, primaryInstance, primaryAttributes, surfaceFootprint, N, albedo,",
            "ResolveHitSurface(Pr, rp.instance, reflectionAttributes, reflectionFootprint, Nr,",
            "ResolveHitSurface(Pt, tp.instance, transmissionAttributes,",
            "ResolveHitSurface(P, next.instance, bounceAttributes, surfaceFootprint, N, albedo,",
            // Primary selection no longer knows about analytic entity hits: the nearest of the
            // opaque (terrain + proxy cubes) and water TLASes wins.
            "const bool useWater = waterHit && (!opaqueHit || wet.t < opaque.t);",
            "const uint primaryInstance = useWater ? wet.instance : opaque.instance;",
            // Shadow, continuation, reflection and transmission rays all trace Scene, which now
            // contains the proxy cube instances.
            "TraceRay(Scene, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH",
            "| RAY_FLAG_SKIP_CLOSEST_HIT_SHADER,",
        ] {
            assert!(
                source.contains(token),
                "shader missing proxy token: {token}"
            );
        }
        // Terrain keeps the exact existing LoadMaterial -> atlas -> LabPBR chain inside
        // ResolveHitSurface; proxy hits return before any of it.
        let resolver = source
            .find("void ResolveHitSurface(")
            .expect("ResolveHitSurface definition");
        let window = &source[resolver..resolver + 900];
        for token in [
            "LoadMaterial(P, instancePlusOne, albedo, roughness, f0, emission);",
            "ResolveAtlasAlbedo(attributes, footprint, albedo);",
            "ApplyLabPbrTextures(attributes, footprint, N, albedo, roughness, f0, emission, extras);",
            "ResolveProxySurface(attributes, albedo, roughness, f0, emission);",
        ] {
            assert!(
                window.contains(token),
                "ResolveHitSurface missing token: {token}"
            );
        }
        // Emissive proxy radiance stays out of the primary RR signals (albedo-free contract):
        // ResolveProxySurface only feeds the continuation `bounceEmission`/emission adders, and
        // primary emission is still never added to a guide-reapplied signal.
        assert!(
            source.contains("const float3 radiance = throughput * (dd + ds + bounceEmission);")
        );
        assert!(!source.contains("directDiffuse += emission"));
        assert!(source.contains(
            "emission = albedo * max(attributes.emission, 0.0) * RT_PATH_PROXY_EMISSION_SCALE;"
        ));
    }

    #[test]
    fn proxy_kind_contract_covers_block_entities_and_held_items_within_capacity() {
        let source =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        // The shader kind codes mirror redstone_rt::accel (Java capture record kinds).
        for (code, name, roughness) in [
            (0u32, "ENTITY", "RT_PATH_PROXY_ROUGHNESS"),
            (1u32, "ITEM", "RT_PATH_PROXY_ROUGHNESS"),
            (2u32, "PARTICLE", "RT_PATH_PROXY_PARTICLE_ROUGHNESS"),
            (3u32, "BLOCK_ENTITY", "RT_PATH_PROXY_BLOCK_ENTITY_ROUGHNESS"),
            (4u32, "HELD_ITEM", "RT_PATH_PROXY_HELD_ITEM_ROUGHNESS"),
        ] {
            assert_eq!(
                crate::accel::ENTITY_PROXY_KIND_MAX,
                4,
                "the shader kind table below must cover every CPU kind"
            );
            assert!(
                source.contains(&format!("#define RT_PATH_PROXY_KIND_{name} {code}u")),
                "shader missing kind define {name}={code}"
            );
            assert!(
                source.contains(roughness),
                "shader missing roughness define {roughness}"
            );
        }
        // Block entities are rougher than the generic proxy, held items slightly smoother, and
        // particles keep the existing roughest non-thin lobe.
        assert!(source.contains(
            "else if (attributes.kind == RT_PATH_PROXY_KIND_BLOCK_ENTITY)\n        roughness = RT_PATH_PROXY_BLOCK_ENTITY_ROUGHNESS;"
        ));
        assert!(source.contains(
            "else if (attributes.kind == RT_PATH_PROXY_KIND_HELD_ITEM)\n        roughness = RT_PATH_PROXY_HELD_ITEM_ROUGHNESS;"
        ));
        // Capacity is shared across Java, the native `t6` upload buffer and the TLAS/hit-attribute
        // path; the shader has no fixed-size proxy array that could silently clamp at 32.
        assert_eq!(crate::accel::ENTITY_PROXY_CAPACITY, 64);
        assert_eq!(
            crate::accel::ENTITY_PROXY_CAPACITY as u32,
            crate::rtpso::ENTITY_BOX_CAPACITY
        );
        assert_eq!(
            crate::rtpso::ENTITY_BOX_BUFFER_BYTES,
            (4 + 64 * 16) * 4,
            "64 boxes of 16 floats behind one float4 count header"
        );
        assert!(!source.contains("EntityBoxes[32]"));
        assert!(!source.contains("ProxyBoxes[32]"));
        // The box index lives in the full 32-bit reserved instance-table word; no bit-packed
        // slot index limits the new capacity below 64.
        assert!(source.contains(
            "uint reserved1;    // 0 for terrain; proxy box index for a dynamic proxy cube"
        ));
    }

    #[test]
    fn entity_proxy_aabb_intersection_returns_nearest_front_hit_and_rejects_misses() {
        let origin = [0.0_f32, 0.0, -4.0];
        let min = [-1.0_f32, -1.0, -1.0];
        let max = [1.0_f32, 1.0, 1.0];
        let hit = ray_aabb_intersect(origin, [0.0, 0.0, 1.0], min, max, 0.1, 100.0)
            .expect("ray through the box center must hit");
        assert!((hit - 3.0).abs() < 1.0e-4);
        assert!(ray_aabb_intersect(origin, [0.0, 0.0, -1.0], min, max, 0.1, 100.0).is_none());
        assert!(
            ray_aabb_intersect([3.0, 0.0, -4.0], [0.0, 0.0, 1.0], min, max, 0.1, 100.0).is_none()
        );
        assert!(ray_aabb_intersect(origin, [0.0, 0.0, 1.0], min, max, 10.0, 100.0).is_none());
        // Parallel zero component stays data (no NaN): off-axis ray must miss.
        assert!(
            ray_aabb_intersect([2.0, 0.0, -4.0], [0.0, 0.0, 1.0], min, max, 0.1, 100.0).is_none()
        );
    }

    #[test]
    fn ggx_direct_lobe_is_nonnegative_reciprocal_and_zero_below_the_horizon() {
        let a = direct_specular_ndoth(0.8, 0.5, 0.9, 0.85, 0.4, 0.04);
        let b = direct_specular_ndoth(0.5, 0.8, 0.9, 0.85, 0.4, 0.04);
        assert!((a - b).abs() < 1e-6, "lobe must be reciprocal in V/L");
        assert!(a > 0.0 && a.is_finite());
        assert_eq!(direct_specular_ndoth(0.8, 0.0, 1.0, 1.0, 0.4, 0.04), 0.0);
        assert_eq!(direct_specular_ndoth(0.0, 0.8, 1.0, 1.0, 0.4, 0.04), 0.0);
        assert!(ggx_distribution(1.0, 0.2) > ggx_distribution(0.5, 0.2));
        assert!(ggx_reflection_pdf(1.0, 1.0, 0.2) > ggx_reflection_pdf(0.5, 0.7, 0.2));
    }

    #[test]
    fn ggx_samples_stay_above_the_surface_and_conserve_energy_at_normal_incidence() {
        let n = [0.0, 0.0, 1.0];
        let v = [0.0, 0.0, 1.0];
        for roughness in [0.05, 0.2, 0.5, 0.9] {
            let mut state = 0x1234_5678u32;
            let mut sum = 0.0f64;
            let mut count = 0u32;
            for _ in 0..8192 {
                let u1 = pcg_rand(&mut state);
                let u2 = pcg_rand(&mut state);
                let Some((l, weight)) = ggx_sample_direction(n, v, roughness, 1.0, u1, u2) else {
                    continue;
                };
                assert!(dot(n, l) > 0.0, "GGX sample left the hemisphere");
                assert!(weight.is_finite() && weight >= 0.0);
                // F0 = 1 makes Fresnel identically 1; the remaining weight must be <= 1 for V=N.
                assert!(
                    weight <= 1.0 + 1e-4,
                    "weight {weight} exceeds energy at r={roughness}"
                );
                sum += f64::from(weight);
                count += 1;
            }
            let mean = sum / f64::from(count);
            assert!(
                mean > 0.15 && mean <= 1.0001,
                "white-furnace mean {mean} out of range for roughness {roughness}"
            );
        }
    }

    #[test]
    fn pcg_is_deterministic_and_roughly_uniform() {
        let mut a = 0xDEAD_BEEFu32;
        let mut b = 0xDEAD_BEEFu32;
        let mut sum = 0.0f64;
        let mut low = 0u32;
        for _ in 0..10_000 {
            let x = pcg_rand(&mut a);
            let y = pcg_rand(&mut b);
            assert_eq!(x.to_bits(), y.to_bits());
            assert!((0.0..1.0).contains(&x));
            sum += f64::from(x);
            if x < 0.5 {
                low += 1;
            }
        }
        let mean = sum / 10_000.0;
        assert!((mean - 0.5).abs() < 0.02, "PCG mean {mean}");
        assert!((low as i64 - 5000).abs() < 200, "PCG low split {low}");
        let mut c = 1u32;
        let first = pcg_next(&mut c);
        let second = pcg_next(&mut c);
        assert_ne!(first, second);
        assert_ne!(first, 0);
    }

    #[test]
    fn block_face_normal_faces_the_incoming_ray_on_every_axis() {
        // Floor +Y: hits at y=5.0 from above (ray travelling downward).
        assert_eq!(
            block_face_normal([7.2, 5.0, 11.4], [0.0, -1.0, 0.0]),
            [0.0, 1.0, 0.0]
        );
        // Wall -X: at x=7.0 hit by a ray travelling +X.
        assert_eq!(
            block_face_normal([7.0, 2.3, 11.5], [1.0, 0.0, 0.0]),
            [-1.0, 0.0, 0.0]
        );
        // Ceiling -Y: at y=1.0 hit by a ray travelling upward.
        assert_eq!(
            block_face_normal([8.2, 1.0, 11.5], [0.0, 1.0, 0.0]),
            [0.0, -1.0, 0.0]
        );
        // Wall +Z: at z=13.0 hit by a ray travelling -Z.
        assert_eq!(
            block_face_normal([8.2, 2.3, 13.0], [0.0, 0.0, -1.0]),
            [0.0, 0.0, 1.0]
        );
    }

    #[test]
    fn path_trace_budget_is_the_documented_worst_case() {
        let internal_720p = PathTraceBudget {
            width: 1280,
            height: 720,
            max_bounces: DEFAULT_MAX_BOUNCES,
            light_count: 8,
        };
        assert_eq!(internal_720p.pixels(), 921_600);
        assert_eq!(internal_720p.output_bytes(), 29_491_200);
        assert_eq!(internal_720p.shadow_rays_per_vertex(), 9);
        // 2 primary intersections + 2 continuations + 3 vertices * (1 sun + 8 lights).
        assert_eq!(internal_720p.rays_per_pixel(), 31);
        assert_eq!(internal_720p.rays_per_frame(), 28_569_600);
        assert!((internal_720p.rays_per_second(60.0) - 1_714_176_000.0).abs() < 1.0);
        assert_eq!(
            internal_720p.rays_per_frame() * 60,
            1_714_176_000,
            "exact integer count at 60 fps"
        );

        let native_1440p = PathTraceBudget {
            width: 2560,
            height: 1440,
            max_bounces: DEFAULT_MAX_BOUNCES,
            light_count: 8,
        };
        assert_eq!(native_1440p.pixels(), 3_686_400);
        assert_eq!(native_1440p.output_bytes(), 117_964_800);
        assert_eq!(native_1440p.rays_per_frame(), 114_278_400);
        assert_eq!(
            native_1440p.rays_per_frame() / internal_720p.rays_per_frame(),
            4
        );

        // `GameRendererRenderScaleMixin` truncates `width * 67 / 100`: 2560x1440 -> 1715x964.
        let shipped_67 = PathTraceBudget {
            width: 1715,
            height: 964,
            max_bounces: DEFAULT_MAX_BOUNCES,
            light_count: 8,
        };
        assert_eq!(shipped_67.pixels(), 1_653_260);
        assert_eq!(shipped_67.output_bytes(), 52_904_320);
        assert_eq!(shipped_67.rays_per_frame(), 51_251_060);
        assert_eq!(shipped_67.rays_per_frame() * 60, 3_075_063_600);

        let no_lights = PathTraceBudget {
            light_count: 0,
            max_bounces: 0,
            ..internal_720p
        };
        // 2 primary + 0 continuation + 1 primary vertex * 1 sun ray.
        assert_eq!(no_lights.rays_per_pixel(), 3);
        assert_eq!(no_lights.rays_per_frame(), 2_764_800);

        // P-022b bounded secondary dielectric transport: for two bounces and eight block
        // lights the opaque path is 47 rays (11 intersections + 4 NEE vertices * 9 shadow
        // rays) and the dielectric-primary path is 58 (2 primary + 4 exit probes + 2 secondary
        // dielectric events * 8 trace calls + 4 NEE vertices * 9 shadow rays).
        assert_eq!(
            internal_720p.rays_per_pixel_with_secondary_dielectrics(),
            58
        );
        assert_eq!(
            internal_720p.rays_per_frame_with_secondary_dielectrics(),
            53_452_800
        );
        // With no block lights and no indirect bounce the dielectric-primary worst case still
        // bounds at 26 rays/pixel, not an unbounded recursion.
        assert_eq!(no_lights.rays_per_pixel_with_secondary_dielectrics(), 26);
        assert_eq!(
            no_lights.rays_per_frame_with_secondary_dielectrics(),
            23_961_600
        );
        // Four bounces let the opaque path overtake the dielectric-primary path: 13
        // intersections + 6 NEE vertices * 9 = 67.
        let four_bounces = PathTraceBudget {
            max_bounces: 4,
            ..internal_720p
        };
        assert_eq!(four_bounces.rays_per_pixel_with_secondary_dielectrics(), 67);
    }

    #[test]
    fn labpbr_sidecar_decode_mirrors_the_shader_contract() {
        // Red: perceptual smoothness -> linear roughness = (1 - s)^2 (LabPBR 1.3).
        assert!((labpbr_roughness_from_smoothness(0) - 1.0).abs() < 1e-6);
        let mid = labpbr_roughness_from_smoothness(128);
        let expected = (1.0 - 128.0 / 255.0f32).powi(2);
        assert!((mid - expected).abs() < 1e-6);
        assert_eq!(labpbr_roughness_from_smoothness(255), 0.04);
        assert_eq!(labpbr_roughness_from_smoothness(254), 0.04);

        // Green: 0..=229 dielectric F0 scaled to 0..8%; 230..=255 = metal.
        assert_eq!(labpbr_specular_green(0), (0.0, false));
        assert_eq!(labpbr_specular_green(229).1, false);
        assert!((labpbr_specular_green(229).0 - 229.0 / 255.0 * 0.08).abs() < 1e-6);
        assert_eq!(labpbr_specular_green(230), (1.0, true));
        assert_eq!(labpbr_specular_green(255), (1.0, true));

        // Alpha: 0..=254 emissive, 255 ignored.
        assert_eq!(labpbr_emissive(0), 0.0);
        assert!((labpbr_emissive(254) - 254.0 / 255.0).abs() < 1e-6);
        assert_eq!(labpbr_emissive(255), 0.0);

        // Blue: 0..=64 porosity, 65..=255 subsurface scattering.
        assert_eq!(labpbr_blue(0), (0.0, 0.0));
        assert_eq!(labpbr_blue(64), (1.0, 0.0));
        assert_eq!(labpbr_blue(65), (0.0, 0.0));
        assert!((labpbr_blue(255).1 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn labpbr_default_face_tangent_basis_matches_minecraft_face_uvs() {
        // u = T along Minecraft's +u, v = B along +v (down), DirectX Y-down LabPBR normal map.
        // T x B = -N for all six default cube faces. The old abs(N) frame matched only UP.
        let cases = [
            ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]), // UP
            ([0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]), // DOWN
            ([-1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, -1.0, 0.0]), // WEST
            ([1.0, 0.0, 0.0], [0.0, 0.0, -1.0], [0.0, -1.0, 0.0]), // EAST
            ([0.0, 0.0, -1.0], [-1.0, 0.0, 0.0], [0.0, -1.0, 0.0]), // NORTH
            ([0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]), // SOUTH
        ];
        let close = |a: [f32; 3], b: [f32; 3]| (0..3).all(|i| (a[i] - b[i]).abs() < 1e-6);
        for (n, expected_t, expected_b) in cases {
            let (t, b) = labpbr_default_face_tangent_basis(n);
            assert!(close(t, expected_t), "T for N={n:?}: got {t:?}");
            assert!(close(b, expected_b), "B for N={n:?}: got {b:?}");
            let handed = cross(t, b);
            assert!(
                close(handed, [-n[0], -n[1], -n[2]]),
                "T x B must be -N for {n:?}"
            );
            assert!(dot(t, n).abs() < 1e-6);
            assert!(dot(b, n).abs() < 1e-6);
            assert!(dot(t, b).abs() < 1e-6);
        }
        // Tilted shading normal: orthonormal, right-signed basis projected into the tangent plane.
        let tilted = normalize([0.8, 0.6, 0.3]);
        let (t, b) = labpbr_default_face_tangent_basis(tilted);
        assert!((dot(t, t) - 1.0).abs() < 1e-5);
        assert!((dot(b, b) - 1.0).abs() < 1e-5);
        assert!(dot(t, b).abs() < 1e-5);
        assert!(dot(t, tilted).abs() < 1e-5);
        assert!(dot(b, tilted).abs() < 1e-5);
        let handed = cross(t, b);
        for i in 0..3 {
            assert!((handed[i] + tilted[i]).abs() < 1e-5);
        }
        // Source pins: the shader now uses the sign-correct face-UV helper, not the abs(N) box.
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "void LabPbrFaceUVTangentBasis(float3 N, out float3 T, out float3 B)",
            "LabPbrFaceUVTangentBasis(N, T, B);",
            "b0 = N.y < 0.0 ? float3(0.0, 0.0, -1.0) : float3(0.0, 0.0, 1.0);",
            "t0 = N.x < 0.0 ? float3(0.0, 0.0, 1.0) : float3(0.0, 0.0, -1.0);",
            "t0 = N.z < 0.0 ? float3(-1.0, 0.0, 0.0) : float3(1.0, 0.0, 0.0);",
            "B = normalize(bPerp - T * dot(T, bPerp));",
        ] {
            assert!(shader.contains(token), "missing shader token {token:?}");
        }
        assert!(
            !shader.contains("Box-projected tangent frame from the geometric face normal"),
            "old abs(N) tangent box must be gone"
        );
    }

    #[test]
    fn labpbr_shading_mirrors_are_bounded_and_default_equivalent() {
        // Porosity roughness nudge: porosity=0 is an exact no-op, porosity only raises
        // roughness, and the result stays inside [0, 1].
        for r in [0.0f32, 0.04, 0.18, 0.5, 0.75, 0.99, 1.0] {
            assert_eq!(labpbr_porosity_roughness(r, 0.0), r);
            let nudged = labpbr_porosity_roughness(r, 1.0);
            let expected = (r + 0.08 * (1.0 - r)).clamp(0.0, 1.0);
            assert!((nudged - expected).abs() < 1e-6);
            assert!(nudged >= r && nudged <= 1.0);
        }
        assert_eq!(labpbr_porosity_roughness(1.0, 1.0), 1.0);
        assert!((labpbr_porosity_roughness(0.0, 1.0) - 0.08).abs() < 1e-6);
        let mut last = 0.0f32;
        for p in 0..=64 {
            let value = labpbr_porosity_roughness(0.4, p as f32 / 64.0);
            assert!(value >= last && (0.0..=1.0).contains(&value));
            last = value;
        }
        assert_eq!(
            labpbr_porosity_roughness(0.4, -1.0),
            labpbr_porosity_roughness(0.4, 0.0)
        );
        assert_eq!(
            labpbr_porosity_roughness(0.4, 2.0),
            labpbr_porosity_roughness(0.4, 1.0)
        );

        // Height-gated cavity AO: `ao + 0.10 * height * (1 - ao)`. The neutral `ao=1` stays 1
        // for every height, height recovers up to 10% of existing cavity darkening, height 0
        // leaves `ao` unchanged, and the result is monotonic in height and bounded to [0, 1].
        assert_eq!(labpbr_height_weighted_ao(1.0, 1.0), 1.0);
        assert_eq!(labpbr_height_weighted_ao(1.0, 0.0), 1.0);
        for i in 0..=255 {
            assert_eq!(labpbr_height_weighted_ao(1.0, i as f32 / 255.0), 1.0);
        }
        assert!((labpbr_height_weighted_ao(0.0, 1.0) - 0.10).abs() < 1e-6);
        assert_eq!(labpbr_height_weighted_ao(0.7, 0.0), 0.7);
        assert!((labpbr_height_weighted_ao(0.7, 1.0) - 0.73).abs() < 1e-6);
        let mut last = 0.0f32;
        for i in 0..=255 {
            let h = i as f32 / 255.0;
            let value = labpbr_height_weighted_ao(0.7, h);
            assert!(value >= last && (0.0..=1.0).contains(&value));
            assert!((value - (0.7 + 0.10 * h * 0.3)).abs() < 1e-6);
            last = value;
        }
        // The old `ao * lerp(0.90, 1.0, height)` formula darkened neutral AO; pin its removal.
        assert!((labpbr_height_weighted_ao(1.0, 0.0) - 0.90).abs() > 1e-3);
        assert_eq!(
            labpbr_height_weighted_ao(0.6, -1.0),
            labpbr_height_weighted_ao(0.6, 0.0)
        );
        assert_eq!(
            labpbr_height_weighted_ao(0.6, 2.0),
            labpbr_height_weighted_ao(0.6, 1.0)
        );

        // Wrapped sun diffuse dot: sss=0 equals the legacy saturate(dot(N,L)) for every dot;
        // sss adds only a bounded, monotonic wrap in [0, 1].
        for dot in [-1.0f32, -0.5, -0.1, 0.0, 0.25, 0.75, 1.0] {
            assert_eq!(
                labpbr_subsurface_wrapped_ndotl(dot, 0.0),
                dot.clamp(0.0, 1.0)
            );
        }
        assert!((labpbr_subsurface_wrapped_ndotl(0.0, 1.0) - 0.1 / 1.1).abs() < 1e-6);
        assert_eq!(labpbr_subsurface_wrapped_ndotl(1.0, 1.0), 1.0);
        assert_eq!(labpbr_subsurface_wrapped_ndotl(-1.0, 1.0), 0.0);
        assert_eq!(
            labpbr_subsurface_wrapped_ndotl(0.2, 2.0),
            labpbr_subsurface_wrapped_ndotl(0.2, 1.0)
        );
        assert_eq!(
            labpbr_subsurface_wrapped_ndotl(0.2, -1.0),
            labpbr_subsurface_wrapped_ndotl(0.2, 0.0)
        );
        let mut last = 0.0f32;
        for i in 0..=100 {
            let sss = i as f32 / 100.0;
            let value = labpbr_subsurface_wrapped_ndotl(-0.1, sss);
            assert!(value >= last && (0.0..=1.0).contains(&value));
            last = value;
        }
        assert!(
            labpbr_subsurface_wrapped_ndotl(-0.05, 1.0)
                > labpbr_subsurface_wrapped_ndotl(-0.05, 0.0)
        );
        assert_eq!(labpbr_subsurface_wrapped_ndotl(-0.1, 1.0), 0.0);
    }

    #[test]
    fn labpbr_shading_extension_decodes_and_threads_extras_through_call_sites() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            // Extras struct + neutral defaults: AO=1, SSS=0, porosity=0, height=1.
            "struct LabPbrExtras",
            "LabPbrExtras DefaultLabPbrExtras()",
            "extras.ao = 1.0;",
            "extras.sss = 0.0;",
            "extras.porosity = 0.0;",
            "extras.height = 1.0;",
            // `_s.B` porosity/SSS decode and `_n.B`/`_n.A` AO/height decode.
            "if (s.b <= (64.0 / 255.0))",
            "result.porosity = saturate(s.b * (255.0 / 64.0));",
            "result.sss = 0.0;",
            "result.sss = saturate((s.b * 255.0 - 65.0) / 190.0);",
            "result.ao = saturate(n.b);",
            "result.height = saturate(n.a);",
            // Porosity roughness nudge and height-gated cavity AO in ApplyLabPbrTextures.
            "roughness = saturate(roughness + 0.08 * texel.porosity * (1.0 - roughness));",
            "extras.ao = texel.validNormal",
            "? saturate(texel.ao + 0.10 * texel.height * (1.0 - texel.ao))",
            ": 1.0;",
            "extras.sss = texel.sss;",
            "extras.porosity = texel.porosity;",
            "extras.height = texel.height;",
            // SSS wrap is diffuse-only; specular keeps the plain cosine.
            "float SubsurfaceWrappedNdotL(float ndotl, float sss)",
            "const float wrap = 0.10 * saturate(sss);",
            "return saturate((ndotl + wrap) / (1.0 + wrap));",
            "const float ndlDiffuse = SubsurfaceWrappedNdotL(rawNdotL, sss);",
            "dDiffuse += albedo * (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;",
            "const float spec = DirectSpecular(N, V, L, roughness, f0.x);",
            "dSpecular += sunIrradiance * ndl * spec;",
            "dDiffuse += (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;",
            "dSpecular += sunIrradiance * ndl * DirectSpecularWithoutF0(N, V, L, roughness);",
            // AO gates only local block-light diffuse in both direct functions.
            "dDiffuse += albedo * (1.0 / RT_PATH_PI) * local * saturate(ao);",
            "dDiffuse += (1.0 / RT_PATH_PI) * local * saturate(ao);",
            // ResolveHitSurface/ApplyLabPbrTextures extras pass-through + proxy defaults.
            "void ResolveHitSurface(float3 P, uint instancePlusOne, HitAttributesSample attributes,",
            "out float3 f0, out float3 emission, out LabPbrExtras extras)",
            "extras = DefaultLabPbrExtras();",
            "inout float3 emission, out LabPbrExtras extras)",
            "ApplyLabPbrTextures(attributes, footprint, N, albedo, roughness, f0, emission, extras);",
            // 1. Primary opaque hit.
            "ResolveHitSurface(P, primaryInstance, primaryAttributes, surfaceFootprint, N, albedo,",
            "roughness, f0, emission, primaryExtras);",
            // 2. Primary direct NEE keeps its AO'd local diffuse; the primary indirect
            // throughput starts neutral and only the diffuse bucket is scaled after the loop.
            "AddDirectPrimary(P, N, -primary, roughness, primaryExtras.ao, primaryExtras.sss, true,",
            "const float primaryAO = primaryExtras.ao;",
            "float3 throughput = float3(1.0, 1.0, 1.0);",
            "indirectDiffuse *= primaryAO;",
            // 3. Water/glass reflection opaque hit.
            "ResolveHitSurface(Pr, rp.instance, reflectionAttributes, reflectionFootprint, Nr,",
            "albR, roughR, f0R, emR, extrasR);",
            "AddDirect(Pr, Nr, -R, albR, roughR, f0R, extrasR.ao, extrasR.sss, true,",
            // 4. Water/glass transmission opaque hit.
            "ResolveHitSurface(Pt, tp.instance, transmissionAttributes,",
            "transmissionFootprint, Nt, albT, roughT, f0T, emT,",
            "extrasT);",
            "AddDirect(Pt, Nt, -exitDirection, albT, roughT, f0T, extrasT.ao, extrasT.sss,",
            // 5. Secondary opaque radiance (secondary dielectric / exit branches).
            "ResolveHitSurface(H, hit.instance, attributes, footprint, N, albedo, roughness, f0,",
            "emission, extras);",
            "AddDirect(H, N, -direction, albedo, roughness, f0, extras.ao, extras.sss, true, footprint,",
            // 6. Bounce-loop continuation opaque hit.
            "ResolveHitSurface(P, next.instance, bounceAttributes, surfaceFootprint, N, albedo,",
            "roughness, f0, bounceEmission, bounceExtras);",
            "AddDirect(P, N, V, albedo, roughness, f0, bounceExtras.ao, bounceExtras.sss, true,",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing RedstonePBR 1.1.0 shading-extension token: {token}"
            );
        }
        // Definition + five resolve sites: every ResolveHitSurface caller receives extras.
        assert_eq!(shader.matches("ResolveHitSurface(").count(), 6);
        assert_eq!(shader.matches("ApplyLabPbrTextures(").count(), 2);
        assert_eq!(shader.matches("AddDirectPrimary(").count(), 2);
        assert_eq!(shader.matches("SubsurfaceWrappedNdotL(").count(), 3);
        for removed in [
            "texel.ao * lerp(0.90, 1.0, texel.height)",
            "const float wrap = 0.20 * saturate(sss);",
            "float3 throughput = float3(primaryExtras.ao, primaryExtras.ao, primaryExtras.ao);",
        ] {
            assert!(
                !shader.contains(removed),
                "path shader still contains superseded 1.1 AO/SSS shading token: {removed}"
            );
        }
    }

    #[test]
    fn labpbr_primary_ao_scales_only_the_indirect_diffuse_bucket() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        let raygen_start = shader
            .find("[shader(\"raygeneration\")]\nvoid PathTraceRayGen()")
            .expect("PathTraceRayGen definition");
        let closest_start = shader
            .find("[shader(\"closesthit\")]")
            .expect("closest-hit shader");
        assert!(raygen_start < closest_start);
        let raygen = &shader[raygen_start..closest_start];

        // The primary AO reaches the rays only through AddDirectPrimary's local block-light
        // term and the single post-loop indirect-diffuse scaling. It never enters throughput.
        assert_eq!(raygen.matches("primaryExtras.ao").count(), 2);
        assert_eq!(raygen.matches("primaryAO").count(), 2);
        let throughput_init = "float3 throughput = float3(1.0, 1.0, 1.0);";
        assert_eq!(raygen.matches("float3 throughput =").count(), 1);
        assert!(raygen.contains(throughput_init));
        assert!(!raygen.contains("throughput *= primaryAO"));
        assert!(!raygen.contains("throughput = throughput * primaryAO"));
        assert!(!raygen.contains("primaryAO * throughput"));

        let scale_at = raygen
            .find("indirectDiffuse *= primaryAO;")
            .expect("primary AO scaling of indirectDiffuse");
        let diffuse_init = raygen
            .find("float3 indirectDiffuse = float3(0.0, 0.0, 0.0);")
            .expect("indirectDiffuse declaration");
        let firefly_clamp = raygen
            .rfind("const float firefly = max(PathParams.z, 1.0);")
            .expect("post-loop firefly clamp");
        let outputs = raygen
            .find("OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);")
            .expect("indirect diffuse output");
        assert!(diffuse_init < scale_at && scale_at < firefly_clamp && firefly_clamp < outputs);

        // Specular/reflection/transmission buckets keep full throughput; only the diffuse
        // bucket receives the post-loop AO multiply.
        let ao_lines: Vec<&str> = raygen
            .lines()
            .filter(|line| line.contains("*= primaryAO") || line.contains("primaryAO *"))
            .map(str::trim)
            .collect();
        assert_eq!(ao_lines, vec!["indirectDiffuse *= primaryAO;"]);
        for line in raygen.lines().filter(|line| line.contains("primaryAO")) {
            assert!(
                !line.contains("throughput"),
                "primaryAO must not enter throughput: {line}"
            );
        }
        assert!(raygen.contains(
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);"
        ));
        assert!(raygen.contains("bool specularOnly = useWater;"));
        assert!(raygen.contains("if (specularOnly || albedo.r + albedo.g + albedo.b <= 1e-5)"));
        assert!(raygen.contains("if (bounce == 0) firstLobe = lobe;"));

        // Local block light applies its own saturate(ao) in both direct functions; direct sun
        // diffuse/specular lines do not mention AO.
        let add_direct_start = shader
            .find("void AddDirect(")
            .expect("AddDirect definition");
        let add_primary_start = shader
            .find("void AddDirectPrimary(")
            .expect("AddDirectPrimary definition");
        let secondary_start = shader
            .find("// P-022b: bounded secondary dielectric transport")
            .expect("secondary transport section");
        assert!(add_direct_start < add_primary_start && add_primary_start < secondary_start);
        let add_direct = &shader[add_direct_start..add_primary_start];
        let add_primary = &shader[add_primary_start..secondary_start];
        for body in [add_direct, add_primary] {
            assert!(body.contains("saturate(ao)"));
            for line in body.lines() {
                let sun_diffuse = line.contains("sunIrradiance * ndlDiffuse");
                let sun_specular = line.contains("dSpecular += sunIrradiance");
                let sun_albedo_diffuse =
                    line.contains("dDiffuse += albedo") && line.contains("sunIrradiance");
                if sun_diffuse || sun_specular || sun_albedo_diffuse {
                    assert!(
                        !line.contains("ao"),
                        "direct sun term must not be AO-scaled: {line}"
                    );
                }
            }
        }
        assert!(
            add_direct
                .contains("dDiffuse += albedo * (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;")
        );
        assert!(
            add_direct.contains("dDiffuse += albedo * (1.0 / RT_PATH_PI) * local * saturate(ao);")
        );
        assert!(
            add_primary.contains("dDiffuse += (1.0 / RT_PATH_PI) * sunIrradiance * ndlDiffuse;")
        );
        assert!(add_primary.contains("dDiffuse += (1.0 / RT_PATH_PI) * local * saturate(ao);"));
    }

    #[test]
    fn primary_emission_channel_math_preserves_non_emissive_preview_values() {
        assert_eq!(PRIMARY_EMISSION_SCALE, 4.0);
        assert_eq!(PRIMARY_EMISSION_MAX, 64.0);
        // Terrain block-average / LabPBR sidecar and proxy cubes share scalar * albedo * 4,
        // with saturate(albedo) and non-negative emissive, then the channel's HDR clamp.
        assert_eq!(primary_emission_rgb([0.5, 0.25, 1.0], 0.5), [1.0, 0.5, 2.0]);
        assert_eq!(primary_emission_rgb([2.0, -1.0, 0.5], 1.0), [4.0, 0.0, 2.0]);
        assert_eq!(primary_emission_rgb([0.5; 3], -2.0), [0.0; 3]);
        assert_eq!(primary_emission_rgb([1.0; 3], 100.0), [64.0; 3]);
        assert_eq!(
            primary_emission_texel([2.0, 0.0, 0.5]),
            [2.0, 0.0, 0.5, 1.0]
        );
        assert_eq!(
            clamp_primary_emission([f32::NAN, f32::INFINITY, 100.0]),
            [0.0, 0.0, 64.0]
        );

        // Full-primary adds emission to the linear-HDR reconstruction before exposure/ACES/sRGB.
        let radiance = [0.2, 0.3, 0.4];
        assert_eq!(full_primary_add_emission(radiance, [0.0; 3]), radiance);
        assert_eq!(
            full_primary_add_emission(radiance, [1.0, 2.0, 70.0]),
            [1.2, 2.3, 64.4]
        );
        assert_eq!(
            full_primary_add_emission([-1.0, 0.0, 0.0], [0.5; 3]),
            [0.5, 0.5, 0.5]
        );

        // Guided adds an ACES-fitted display-linear emission contribution; zero emission is a
        // bit-exact no-op, finite emissive values are monotonic and roll off below 1.0.
        let display = [0.15, 0.25, 0.35];
        assert_eq!(guided_display_add_emission(display, [0.0; 3]), display);
        let lit = guided_display_add_emission(display, [4.0, 0.0, 0.0]);
        assert!(lit[0] > display[0] + 0.9 && lit[0] < display[0] + 1.0);
        assert_eq!(lit[1], display[1]);
        assert_eq!(lit[2], display[2]);
        assert!(aces_fitted(0.0) == 0.0);
        assert!(aces_fitted(1.0) > 0.7 && aces_fitted(1.0) < 1.0);
        assert!(aces_fitted(4.0) > aces_fitted(1.0) && aces_fitted(4.0) < 1.0);
        assert!(aces_fitted(f32::INFINITY).is_finite());
    }

    #[test]
    fn primary_emission_channel_is_pinned_across_shader_dispatch_native_and_java() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_PRIMARY_EMISSION_MAX 64.0",
            "RWTexture2D<float4> OutPrimaryEmission : register(u10);",
            "OutPrimaryEmission[pix] = zero;",
            "const float3 primaryEmission = min(max(emission, 0.0),",
            "OutPrimaryEmission[pix] = float4(primaryEmission, 1.0);",
            "OutPrimaryEmission[pix] = float4(0.0, 0.0, 0.0, 1.0);",
            "emission = saturate(albedo) * ((float)emissiveCode / 255.0) * 4.0;",
            "emission = saturate(baseAlbedo) * texel.emissive * 4.0;",
            "emission = albedo * max(attributes.emission, 0.0) * RT_PATH_PROXY_EMISSION_SCALE;",
            // The albedo-free RR signal writes stay unchanged.
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing primary-emission token: {token}"
            );
        }
        let lines = shader.lines().map(str::trim_start).collect::<Vec<_>>();
        assert_eq!(
            lines
                .iter()
                .filter(|line| line.starts_with("OutPrimaryEmission[pix] ="))
                .count(),
            3,
            "sky, dielectric entry and opaque/proxy end must each write the emission channel"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.starts_with("OutPrimaryEmission[pix] = zero;"))
                .count(),
            1,
            "sky must write the zero emission sentinel exactly once"
        );

        let dispatch_source = include_str!("path_trace.rs");
        for token in [
            "PATH_TRACE_PRIMARY_EMISSION_UAV",
            "pipeline.primary_emission()",
            "(PATH_TRACE_PRIMARY_EMISSION_UAV, primary_emission),",
        ] {
            assert!(
                dispatch_source.contains(token),
                "path_trace dispatch missing primary-emission token: {token}"
            );
        }
        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub const PATH_TRACE_PRIMARY_EMISSION_UAV: u32 = 10;",
            "pub const PATH_TRACE_UAV_COUNT: u32 = 11;",
            "primary_emission: Option<Texture>,",
            "pub fn primary_emission(&self) -> Option<&Texture>",
            "let primary_emission = created.next();",
            "self.primary_emission = primary_emission;",
            "for _ in 0..6 {",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing primary-emission token: {token}"
            );
        }

        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "fn rt_path_trace_copy_emission(",
            "pub(crate) fn rt_path_trace_copy_emission(",
            "path_trace_emission_copy_extent(",
            "pipeline.primary_emission()",
            "dx12RtPathTraceEmissionCopy",
            "counter!(\"rt.path_trace.emission_copy\").inc();",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing primary-emission token: {token}"
            );
        }
        let exports = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/exports/w4.rs"
        ))
        .expect("read the Rust native W4 exports");
        assert!(exports.contains("Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtPathTraceEmissionCopy"));
        let native_java = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java"
        ))
        .expect("read Dx12Native.java");
        assert!(native_java.contains(
            "public static native boolean dx12RtPathTraceEmissionCopy(long ctx, long emissionTexHandle);"
        ));
        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        for token in [
            "Texture2D<float4> PrimaryEmission : register(t6);",
            "radiance += NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb);",
            "outColor += AcesFitted(NonNeg(PrimaryEmission.Load(int3(p, 0)).rgb));",
            "Dx12Native.dx12RtPathTraceEmissionCopy(ctx, emissionTexture.handle())",
        ] {
            assert!(
                java_pass.contains(token),
                "Java preview missing primary-emission token: {token}"
            );
        }
        assert!(java_pass.contains("primary emission=RGBA16F "));
        assert!(java_pass.contains("History : register(t7);"));
        assert!(!java_pass.contains("History : register(t6);"));
        assert!(!java_pass.contains("History : register(t5);"));
    }

    #[test]
    fn labpbr_raw_sample_probe_is_opt_in_and_reuses_the_shading_sample() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_LABPBR_DEBUG_SHIFT 8u",
            "#define RT_PATH_LABPBR_DEBUG_MASK 0xFFu",
            "#define RT_PATH_LABPBR_DEBUG_RGB 1u",
            "#define RT_PATH_LABPBR_DEBUG_ALPHA 2u",
            "#define RT_PATH_LABPBR_DEBUG_METAL 3u",
            "return (LabPbrAtlasFlags.x >> RT_PATH_LABPBR_DEBUG_SHIFT) & RT_PATH_LABPBR_DEBUG_MASK;",
            "float4 LabPbrSampleSpecularSidecar(HitAttributesSample attributes, float atlasFootprint,",
            "const float4 s = LabPbrSampleSpecularSidecar(attributes, atlasFootprint, specularValid);",
            "if (LabPbrDebugMode() != 0u)",
            "const float4 raw = LabPbrSampleSpecularSidecar(primaryAttributes, surfaceFootprint,",
            "if (debugMode == RT_PATH_LABPBR_DEBUG_ALPHA)",
            "const float4 emissiveRaw = LabPbrSampleEmissiveSidecar(",
            "probe = emissiveValid ? emissiveRaw.rrr : raw.aaa;",
            "else if (debugMode == RT_PATH_LABPBR_DEBUG_METAL) probe = raw.ggg;",
            "else if (debugMode == RT_PATH_LABPBR_DEBUG_RGB) probe = raw.rgb;",
            "emission = probe;",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing LabPBR raw-sample probe token: {token}"
            );
        }
        // The probe must run after ResolveHitSurface and keep the final u10 covered-hit alpha 1:
        // the Java emission-debug preview treats raw alpha < 0.5 as sky. Alpha is therefore
        // read through RGB replication (`alpha` mode), never through the payload's alpha.
        let resolve_at = shader
            .find("ResolveHitSurface(P, primaryInstance, primaryAttributes, surfaceFootprint, N, albedo,")
            .expect("primary ResolveHitSurface call");
        let probe_at = shader
            .find("if (LabPbrDebugMode() != 0u)")
            .expect("LabPBR debug probe");
        let write_at = shader
            .find("OutPrimaryEmission[pix] = float4(primaryEmission, 1.0);")
            .expect("opaque primary emission write");
        assert!(resolve_at < probe_at && probe_at < write_at);
        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        assert!(
            java_pass.contains("if (raw.a < 0.5) return float4(0.012, 0.016, 0.024, 1.0);"),
            "Java emission-debug preview must still treat u10 alpha < 0.5 as the sky sentinel"
        );

        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub const PATH_TRACE_LABPBR_DEBUG_SHIFT: u32 = 8;",
            "pub const PATH_TRACE_LABPBR_DEBUG_MASK: u32 = 0xFF;",
            "pub fn labpbr_debug_mode(value: Option<&str>) -> u32",
            "pub const fn labpbr_flags_with_debug(bound_flags: u32, debug_mode: u32) -> u32",
            "labpbr_debug_mode: u32,",
            "labpbr_debug_mode: PATH_TRACE_LABPBR_DEBUG_NONE,",
            "labpbr_flags_with_debug(flags, self.labpbr_debug_mode)",
            "pub fn set_labpbr_debug_mode(&mut self, mode: u32)",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing LabPBR raw-sample probe token: {token}"
            );
        }
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "std::env::var(\"DX12_PT_LABPBR_DEBUG\")",
            "pipeline.set_labpbr_debug_mode(labpbr_debug_mode);",
            "LabPBR raw `_s` sample probe active: env=DX12_PT_LABPBR_DEBUG",
            "DX12_PT_EMISSION_DEBUG=1",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing LabPBR raw-sample probe token: {token}"
            );
        }
    }

    #[test]
    fn labpbr_emissive_atlas_is_a_separate_rgb_replicated_t14_signal() {
        // Round 23: the sampled `_s` alpha channel measured near-zero at runtime although the
        // uploaded bytes contained the emissive texels. The reliable path is a dedicated t14
        // RGBA8_UNORM atlas whose R/G/B are the `_s` alpha byte replicated; the shader reads
        // `.r` for LabPBR emission and the alpha probe. The old `_s` alpha survives only as the
        // fallback for atlases uploaded without t14, so vanilla packs stay bit-exact.
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "Texture2D<float4> BlockEmissiveAtlas : register(t14);",
            "float4 LabPbrSampleAtlasSidecar(HitAttributesSample attributes, float atlasFootprint,",
            "uint atlasKind, uint boundBit, out bool valid)",
            "if (!attributes.valid || (LabPbrAtlasFlags.x & boundBit) == 0u)",
            "if (atlasKind == RT_PATH_LABPBR_ATLAS_EMISSIVE)",
            "BlockEmissiveAtlas.GetDimensions(0, width, height, mips);",
            "return LabPbrSampleFiltered(attributes.uv, lod, width, height, mips, atlasKind);",
            "return LabPbrSampleAtlasSidecar(attributes, atlasFootprint, RT_PATH_LABPBR_ATLAS_EMISSIVE,",
            "4u, valid);",
            "float rawEmissive = s.a;",
            "if ((LabPbrAtlasFlags.x & 4u) != 0u)",
            "LabPbrSampleEmissiveSidecar(attributes, atlasFootprint, emissiveValid);",
            "if (emissiveValid) rawEmissive = e.r;",
            "result.emissive = (rawEmissive >= 0.9995) ? 0.0 : saturate(rawEmissive);",
            "const float4 emissiveRaw = LabPbrSampleEmissiveSidecar(",
            "probe = emissiveValid ? emissiveRaw.rrr : raw.aaa;",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing LabPBR emissive-atlas token: {token}"
            );
        }
        // The `_s` alpha is the fallback, not the primary source: the emissive sample must be
        // gated by bit 2 and its `.r` channel must overwrite the `_s` alpha when valid.
        let alpha_fallback = shader
            .find("float rawEmissive = s.a;")
            .expect("`_s` alpha fallback");
        let emissive_sample = shader
            .find("if ((LabPbrAtlasFlags.x & 4u) != 0u)")
            .expect("emissive atlas gate");
        let emissive_override = shader
            .find("if (emissiveValid) rawEmissive = e.r;")
            .expect("emissive atlas R override");
        assert!(
            alpha_fallback < emissive_sample && emissive_sample < emissive_override,
            "emissive atlas R must override the `_s` alpha fallback only when bound and valid"
        );
        // The three atlas resources must share one sampler: the sidecar atlas kinds differ only
        // by the `atlasKind` argument, so UV clamp, LOD and filter cannot drift between them.
        assert!(shader.contains(
            "return LabPbrSampleAtlasSidecar(attributes, atlasFootprint, RT_PATH_LABPBR_ATLAS_SPECULAR,"
        ));
        assert_eq!(
            shader
                .matches("LabPbrSampleFiltered(attributes.uv, lod, width, height, mips, atlasKind)")
                .count(),
            1,
            "one shared filtered-sample call serves t12, t13 and t14"
        );
        // The `_s` debug probe's green/RGB modes stay on the `_s` atlas; only alpha mode moves
        // to the t14 emissive atlas.
        assert!(
            shader.contains("else if (debugMode == RT_PATH_LABPBR_DEBUG_METAL) probe = raw.ggg;")
        );
        assert!(
            shader.contains("else if (debugMode == RT_PATH_LABPBR_DEBUG_RGB) probe = raw.rgb;")
        );

        // Descriptor pins: t14 at slot 14, UAV base 15, 26 descriptors per set.
        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub const PATH_TRACE_SRV_COUNT: u32 = 15;",
            "pub const PATH_TRACE_EMISSIVE_SRV: u32 = 14;",
            "pub const PATH_TRACE_UAV_BASE: u32 = PATH_TRACE_SRV_COUNT;",
            "pub const PATH_TRACE_LABPBR_FLAG_EMISSIVE: u32 = 4;",
            "pub fn labpbr_emissive_atlas_from_specular(pixels: &[u8]) -> Vec<u8>",
            "emissive.extend_from_slice(&[alpha, alpha, alpha, 255]);",
            "pub fn labpbr_emissive(&self) -> Option<&Texture>",
            "flags |= PATH_TRACE_LABPBR_FLAG_EMISSIVE;",
            "let emissive_pixels = labpbr_emissive_atlas_from_specular(pixels);",
            "self.labpbr_emissive = Some(emissive_texture);",
            "self.labpbr_emissive = None;",
            "LabPBR emissive atlas uploaded:",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing LabPBR emissive-atlas token: {token}"
            );
        }
        // Dispatch binds t14 from the pipeline's derived texture, next to t12/t13.
        let dispatch_source = include_str!("path_trace.rs");
        assert!(dispatch_source.contains("(PATH_TRACE_EMISSIVE_SRV, pipeline.labpbr_emissive()),"));
        // Native evidence line reports the derived atlas next to `_s`/`_n`.
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in ["emissive=", "t12/t13/t14", "LabPBR emissive atlas checked"] {
            assert!(
                native_state.contains(token),
                "native state missing LabPBR emissive-atlas token: {token}"
            );
        }
    }

    #[test]
    fn nrc_only_signal_mode_is_default_safe_and_explicitly_opt_out() {
        use PathTraceSignalMode::{Full, NrcOnly};

        // Default (unset) and explicit auto/nrc enable the fast path only for the default
        // guided-passthrough consumer.
        for request in [
            None,
            Some(""),
            Some("auto"),
            Some(" AUTO "),
            Some("nrc"),
            Some("nrc-only"),
            Some(" NRC_ONLY "),
            Some("fast"),
        ] {
            assert_eq!(
                path_trace_signal_mode_decision(request, false, false, false, false, false),
                NrcOnly,
                "default-safe NRC-only request: {request:?}"
            );
        }
        // Explicit full/all/off-like and unknown requests keep the previous four-signal behavior
        // even when the passthrough would otherwise be eligible.
        for request in [
            Some("full"),
            Some(" ALL "),
            Some("off"),
            Some("0"),
            Some("false"),
            Some("no"),
            Some("unexpected"),
        ] {
            assert_eq!(
                path_trace_signal_mode_decision(request, false, false, false, false, false),
                Full,
                "opt-out/unknown request must keep full work: {request:?}"
            );
        }
        // Every displayed/diagnostic consumer keeps the full four-signal shader path.
        for (guided, full_primary, rr_allow, debug, labpbr_debug) in [
            (true, false, false, false, false),
            (false, true, false, false, false),
            (false, false, true, false, false),
            (false, false, false, true, false),
            (false, false, false, false, true),
        ] {
            assert_eq!(
                path_trace_signal_mode_decision(
                    Some("nrc"),
                    guided,
                    full_primary,
                    rr_allow,
                    debug,
                    labpbr_debug,
                ),
                Full,
                "consumer guard must fall back to full: \
                 guided={guided} full={full_primary} rr_allow={rr_allow} debug={debug} \
                 labpbr_debug={labpbr_debug}"
            );
        }
        assert_eq!(PATH_TRACE_SIGNAL_MODE_ENV, "DX12_PT_SIGNAL_MODE");
        assert_eq!(Full.label(), "full");
        assert_eq!(NrcOnly.label(), "nrc-only");
        assert!(!Full.is_nrc_only());
        assert!(NrcOnly.is_nrc_only());
    }

    #[test]
    fn nrc_only_shader_preserves_indirect_guides_emission_and_rng_stream() {
        let shader =
            redstone_shaders::source(redstone_shaders::ShaderId::RtPathTrace).replace("\r\n", "\n");
        for token in [
            "#define RT_PATH_SIGNAL_MODE_NRC_ONLY_BIT 0x00010000u",
            "bool NrcOnlySignalMode()",
            "return (LabPbrAtlasFlags.x & RT_PATH_SIGNAL_MODE_NRC_ONLY_BIT) != 0u;",
            "const bool nrcOnly = NrcOnlySignalMode();",
            // Primary direct work is skipped but the two RNG draws are preserved exactly.
            "void SkipDirectPrimaryRng(inout uint rng)",
            "SkipDirectPrimaryRng(rng);",
            "AddDirectPrimary(P, N, -primary, roughness, primaryExtras.ao, primaryExtras.sss, true,",
            // The lobe choice is preserved; specular-first (IndirectSpecular-only) paths stop.
            "const bool chooseSpecular = (Rand(rng) < pSpec);",
            "if (bounce == 0 && nrcOnly && chooseSpecular)",
            // Raw IndirectDiffuse remains the full-estimator write for diffuse-first paths.
            "OutIndirectDiffuse[pix] = float4(indirectDiffuse, firstContinuationDistance);",
            // NRC pair, dedicated guide/legacy alphas and emission remain on every covered path.
            "OutGuideNormal[pix] = float4(primaryGuideNormal, 1.0);",
            "OutGuideAlbedo[pix] = float4(saturate(primaryGuideAlbedo), saturate(primaryGuideRoughness));",
            "OutGuideNormal[pix] = float4(N, 1.0);",
            "OutGuideAlbedo[pix] = float4(saturate(primaryDiffuseAlbedo), saturate(optics.roughness));",
            "OutPrimaryEmission[pix] = float4(primaryEmission, 1.0);",
            "OutPrimaryEmission[pix] = float4(0.0, 0.0, 0.0, 1.0);",
            // NRC-only direct RGB is zero with guide alphas kept for the u6-copy fallback.
            "OutDirectDiffuse[pix] = float4(0.0, 0.0, 0.0, guideLow);",
            "OutDirectSpecular[pix] = float4(0.0, 0.0, 0.0, guideHigh);",
            // Previous full four-signal writes stay intact behind the mode branch.
            "OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);",
            "OutDirectSpecular[pix] = float4(directSpecular, guideHigh);",
            "OutIndirectSpecular[pix] = float4(indirectSpecular, firstContinuationDistance);",
        ] {
            assert!(
                shader.contains(token),
                "path shader missing NRC-only signal-mode token: {token}"
            );
        }
        // Exactly two PCG advances replace AddDirectPrimary's two sun-sample draws; the skipped
        // primary NEE must not accidentally consume a different number of random values.
        let skip_fn_start = shader
            .find("void SkipDirectPrimaryRng(inout uint rng)")
            .expect("SkipDirectPrimaryRng definition");
        let skip_fn_body = &shader[skip_fn_start..];
        let skip_fn_end = skip_fn_body
            .find("\n}\n")
            .expect("SkipDirectPrimaryRng end");
        assert_eq!(
            skip_fn_body[..skip_fn_end]
                .matches("rng = PcgNext(rng);")
                .count(),
            2,
            "skipped primary NEE must advance the RNG exactly two draws"
        );
        // The skipped water/glass primary transport is gated before either reflection or
        // refraction-secondary ray block; the shared water-exit writes still emit guides/emission.
        let water_nrc_skip = shader
            .find("// NRC-only: primary water/glass/ice reflection and transmission rays only feed")
            .expect("NRC-only dielectric transport guard");
        let water_reflection = shader
            .find("float3 R = reflect(primary, N);")
            .expect("full dielectric reflection block");
        assert!(
            water_nrc_skip < water_reflection,
            "NRC-only dielectric transport guard must precede secondary transport"
        );
        // Skipped outputs/writes stay inside mode guards: RR guide writes and IndirectSpecular
        // write are present for full mode but gated off for NRC-only.
        for prefix in [
            "OutRRGuideNormal[pix] =",
            "OutRRGuideDiffuse[pix] =",
            "OutRRGuideSpecular[pix] =",
        ] {
            assert_eq!(
                shader
                    .lines()
                    .filter(|line| line.trim_start().starts_with(prefix))
                    .count(),
                3,
                "full-mode sky/water/opaque RR guide writes must remain: {prefix}"
            );
        }
        assert!(
            shader.matches("if (!nrcOnly)").count() >= 3,
            "sky RR guides, opaque RR guides and NRC-only skip branches must remain guarded"
        );
        let bottom_nrc = shader
            .find("OutDirectDiffuse[pix] = float4(0.0, 0.0, 0.0, guideLow);")
            .expect("NRC-only opaque signal write");
        let bottom_full = shader
            .find("OutDirectDiffuse[pix] = float4(directDiffuse, guideLow);")
            .expect("full opaque direct write");
        assert!(
            bottom_nrc < bottom_full,
            "NRC-only write branch must precede the unchanged full write branch"
        );
    }

    #[test]
    fn nrc_only_mode_is_wired_across_shader_native_java_and_b2_flag() {
        use crate::rtpso::{
            PATH_TRACE_LABPBR_DEBUG_MASK, PATH_TRACE_LABPBR_DEBUG_SHIFT,
            PATH_TRACE_LABPBR_FLAG_EMISSIVE, PATH_TRACE_LABPBR_FLAG_NORMAL,
            PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL, PATH_TRACE_LABPBR_FLAG_SPECULAR,
        };
        let rtpso_source = include_str!("rtpso.rs");
        for token in [
            "pub const PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL: u32 = 1 << 16;",
            "signal_mode_nrc_only: bool,",
            "signal_mode_nrc_only: false,",
            "if self.signal_mode_nrc_only {",
            "flags |= PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL;",
            "pub fn set_signal_mode_nrc_only(&mut self, enabled: bool)",
            "self.signal_mode_nrc_only = enabled;",
        ] {
            assert!(
                rtpso_source.contains(token),
                "rtpso missing NRC-only b2 flag wiring token: {token}"
            );
        }
        assert_eq!(PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL, 0x0001_0000);
        // The new flag must not overlap the LabPBR bound/debug bits it shares in b2.x.
        assert_eq!(
            PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL
                & (PATH_TRACE_LABPBR_FLAG_SPECULAR
                    | PATH_TRACE_LABPBR_FLAG_NORMAL
                    | PATH_TRACE_LABPBR_FLAG_EMISSIVE
                    | (PATH_TRACE_LABPBR_DEBUG_MASK << PATH_TRACE_LABPBR_DEBUG_SHIFT)),
            0
        );
        let native_state = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../native/src/state.rs"
        ))
        .expect("read the Rust native state");
        for token in [
            "static PATH_TRACE_SIGNAL_MODE_LOGGED: AtomicBool = AtomicBool::new(false);",
            "let signal_mode = redstone_rt::path_trace::path_trace_signal_mode_from_env();",
            "pipeline.set_signal_mode_nrc_only(signal_mode.is_nrc_only());",
            "[rt-path-trace] path signal mode={} env={}",
            "signal_mode.label(),",
            "redstone_rt::path_trace::PATH_TRACE_SIGNAL_MODE_ENV,",
        ] {
            assert!(
                native_state.contains(token),
                "native state missing NRC-only signal-mode wiring token: {token}"
            );
        }
        let java_pass = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12PathTracePass.java"
        ))
        .expect("read Dx12PathTracePass.java");
        for token in [
            "static final String SIGNAL_MODE_ENV = \"DX12_PT_SIGNAL_MODE\";",
            "static final String LABPBR_DEBUG_ENV = \"DX12_PT_LABPBR_DEBUG\";",
            "static final int SIGNAL_MODE_REQUEST = signalModeRequest(System.getenv(SIGNAL_MODE_ENV));",
            "static final boolean SIGNAL_MODE_NRC_ONLY = signalModeNrcOnly(SIGNAL_MODE_REQUEST,",
            "case \"nrc\":",
            "case \"full\":",
            "case \"all\":",
            "return !guidedModulation && !fullPrimary && !rrAllow && !debugView && !labpbrDebug;",
            "[rt-path-trace] path signal mode=",
            "(SIGNAL_MODE_NRC_ONLY ? \"nrc-only\" : \"full\")",
            "explicit full or a consumer/eligibility",
            "return forceBypass || (!fullPrimary && !rrAllow);",
            "signalModeLogged = false;",
        ] {
            assert!(
                java_pass.contains(token),
                "Dx12PathTracePass missing NRC-only signal-mode wiring token: {token}"
            );
        }
    }
}
