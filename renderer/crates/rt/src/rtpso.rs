//! W4.2–W4.5 RTPSOs: the authored sun-cone mask, RTGI radiance and water reflections pipelines.
//!
//! `PORTING-MANIFEST-rt.md` §2C requires **three independent state objects** so `rt_lighting=0` /
//! `rtx_reflections=0` keep the legacy mask command stream byte-identical. This module owns all
//! three, sharing one resolver (build-time artifact → runtime DXC fallback), one root-signature
//! serializer and one SBT/descriptor-ring builder:
//!
//! | pipeline | root signature | descriptors/set | exports | payload |
//! |---|---|---|---|---|
//! | mask | `b0` CBV + `t0` + `t1` + `u0` | 3 | `RayGen`/`ClosestHit`/`Miss` | 4 B |
//! | radiance | `b0` + `t0` + `t1` + `u0,u1` + `t2,t3` | 6 | `RadianceRayGen`/… | 4 B |
//! | reflections | `b0` + `t0` + `t1` + `t2,t3` + `u0` | 5 | `ReflectionRayGen`/… | 8 B |
//! | surface class | `b0` + `t0` + `t1` + `t2` + `u0` | 4 | `RayGen`/`ClosestHit`/`Miss` | 4 B |
//!
//! The oracle's parameters are kept one-for-one (including the separate `t0`/`t1` tables and the
//! two-descriptor `u0,u1` / `t2,t3` ranges); W2 has no global-root-signature plan, so the
//! signatures are serialized here. Each pipeline owns its 64-byte SBT and a descriptor heap with
//! [`HEAP_SETS`] ring sets (keyed by the command context's ring slot) so a per-frame descriptor
//! rewrite cannot land under an in-flight `DispatchRays`.
//!
//! # Shader source and define sets
//!
//! `resolve` prefers the build-time artifact whose define-set key matches the request and falls
//! back to the in-process DXC compile with the same `-D` arguments. The radiance library carries
//! `RT_LIGHT_MAX=8`/`RT_SKY_DEPTH_EPS=3e-4` on top of the sun-cone defines; reflections is
//! define-free.

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use redstone_diag::evidence;
use redstone_gpu::Device;
use redstone_gpu::GpuFormat;
use redstone_gpu::cmd::CommandContext;
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::resource::{
    Buffer, BufferUsage, MapAccess, ResourceUse, Texture, TextureDescription, TextureUsage,
};
use redstone_shaders::{ShaderId, SunConeDefines};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
    D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_ROOT_CONSTANTS, D3D12_ROOT_DESCRIPTOR,
    D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0,
    D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS, D3D12_ROOT_PARAMETER_TYPE_CBV,
    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
    D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_VISIBILITY_ALL, D3D12SerializeRootSignature,
    ID3D12RootSignature, ID3D12StateObject,
};
use windows::core::Interface;

use crate::dxr::gpu::{create_state_object, create_state_object_with_cutout, shader_identifier};
use crate::dxr::rtpso::{self, SbtPlan};
use crate::dxr::{DxcRuntime, DxrError, TARGET_PROFILE};

/// Descriptor sets in every RT heap (one per in-flight uniform-ring frame).
pub const HEAP_SETS: u32 = redstone_shaders::UNIFORM_FRAMES;

/// Old pipelines kept alive after a live recompile (the oracle's retired-pipeline depth).
pub const RETIRE_DEPTH: usize = 8;

/// Mask: descriptors per set (`t0`, `t1`, `u0`).
pub const MASK_DESCRIPTORS: u32 = 3;
/// Radiance: descriptors per set (`t0`, `t1`, `u0`, `u1`, `t2`, `t3`).
pub const RADIANCE_DESCRIPTORS: u32 = 6;
/// Reflections: descriptors per set (`t0`, `t1`, `t2`, `t3`, `u0`).
pub const REFLECTION_DESCRIPTORS: u32 = 5;
/// Surface class: descriptors per set (`t0` depth, `t1` main TLAS, `t2` water TLAS, `u0` class).
pub const SURFACE_CLASS_DESCRIPTORS: u32 = 4;
/// Path-tracing prototype SRVs (`t0` main TLAS including the P-021b dynamic entity/particle
/// proxy cube instances, `t1` water TLAS, `t2` proxy materials,
/// `t3,t4` lights/grid, `t5` packed LabPBR material lookup buffer, `t6` entity-proxy diagnostic
/// mirror (not read by the shader), `t7,t8` main hit-attribute records/instance table (including
/// the tagged proxy face records), `t9,t10` water hit-attribute records/instance table, `t11`
/// Minecraft block atlas `Texture2D<float4>`, `t12` per-texel LabPBR `_s` specular/roughness
/// atlas, `t13` LabPBR `_n` normal atlas, `t14` LabPBR emissive atlas (the `_s` alpha byte
/// replicated into RGB; bound flag is `LabPbrAtlasFlags.x` bit 2)).
pub const PATH_TRACE_SRV_COUNT: u32 = 15;
/// First descriptor slot of the path-trace UAVs (`u0..u3` RR signals, `u4..u5` NRC guides,
/// `u6` dedicated primary preview guide, `u7..u9` path-primary RR guides, `u10` additive
/// linear-HDR primary emission).
pub const PATH_TRACE_UAV_BASE: u32 = PATH_TRACE_SRV_COUNT;
/// HLSL register / UAV-table offset of the NRC path-primary normal guide (`u4`).
pub const PATH_TRACE_GUIDE_NORMAL_UAV: u32 = 4;
/// HLSL register / UAV-table offset of the NRC path-primary albedo/roughness guide (`u5`).
pub const PATH_TRACE_GUIDE_ALBEDO_UAV: u32 = 5;
/// HLSL register / UAV-table offset of the dedicated RGBA8_UNORM first-bounce preview guide
/// (`u6`): `rgb` = linear diffuse albedo, `a` = `128 | F0_7` on a covered primary hit, zero =
/// sky/uncovered. Written by the raygen, never touched by RR, copied to the Java preview target
/// by `dx12RtPathTraceGuideCopy`.
pub const PATH_TRACE_GUIDE_PRIMARY_UAV: u32 = 6;
/// HLSL register / UAV-table offset of the path-primary RR normals guide (`u7`), RGBA16F:
/// `RG` = octahedral primary shading normal in `[0,1]`, `B` = linear primary roughness,
/// `A` = AMD-normalised material type (`0` opaque/proxy, `1/3` foliage/cutout, `2/3` water).
/// Sky writes the same neutral guide as the shared G-buffer (up normal, roughness 1, type 0).
pub const PATH_TRACE_RR_GUIDE_NORMAL_UAV: u32 = 7;
/// HLSL register / UAV-table offset of the path-primary RR diffuse-albedo guide (`u8`),
/// RGBA16F: `RGB` = `sqrt(linear diffuse albedo)` for the default FFX albedo encoding,
/// `A` = 1. The path shader's own first-interface diffuse reflectance feeds this (water/glass
/// writes `sqrt(1-F)`); sky writes the neutral white guide.
pub const PATH_TRACE_RR_GUIDE_DIFFUSE_UAV: u32 = 8;
/// HLSL register / UAV-table offset of the path-primary RR specular-albedo guide (`u9`),
/// RGBA16F: `RGB` = `sqrt(saturate(primary specular F0))` FULL RGB (coloured LabPBR metal F0;
/// water/glass/ice replicate the interface Fresnel F), `A` = 1. Sky writes `sqrt(0.02)`,
/// matching the shared raster guide's sky specification. The same texture is the source of the
/// optional preview copy `dx12RtPathTraceSpecularGuideCopy`; RR only reads it.
pub const PATH_TRACE_RR_GUIDE_SPECULAR_UAV: u32 = 9;
/// HLSL register / UAV-table offset of the dedicated RGBA16F additive primary-emission channel
/// (`u10`): `rgb` = linear-HDR primary emission clamped to `[0, 64]`, `a` = 1 on a covered
/// primary hit, zero on sky. Written by the raygen, never touched by RR/NRC/FSR4/FG, copied to
/// the Java preview target by `dx12RtPathTraceEmissionCopy`.
pub const PATH_TRACE_PRIMARY_EMISSION_UAV: u32 = 10;
/// UAVs per path-trace descriptor set: four RR signals (`u0..u3`), the two NRC bridge guides
/// (`u4..u5`, F-013-A path-primary guide hand-off), the dedicated preview guide (`u6`) and the
/// three path-primary RR guides (`u7..u9`), plus the additive primary-emission channel (`u10`).
pub const PATH_TRACE_UAV_COUNT: u32 = 11;
/// Descriptor slots of the path-trace hit-attribute SRV pair per TLAS family. The slot index in
/// one descriptor set equals the HLSL shader register (`t7..t10`).
pub const PATH_TRACE_MAIN_ATTRIBUTE_DATA: u32 = 7;
/// Main hit-attribute instance table (`t8`).
pub const PATH_TRACE_MAIN_ATTRIBUTE_INSTANCES: u32 = 8;
/// Water hit-attribute record stream (`t9`).
pub const PATH_TRACE_WATER_ATTRIBUTE_DATA: u32 = 9;
/// Water hit-attribute instance table (`t10`).
pub const PATH_TRACE_WATER_ATTRIBUTE_INSTANCES: u32 = 10;
/// Minecraft block atlas SRV (`t11`), a `Texture2D<float4>` supplied by the Java adapter from
/// `Dx12GpuTextureView.handle()` and copied from the view's CPU-readable descriptor mirror.
pub const PATH_TRACE_ATLAS_SRV: u32 = 11;
/// LabPBR `_s` sidecar atlas SRV (`t12`), owned and uploaded by the path-trace pipeline.
pub const PATH_TRACE_SPECULAR_SRV: u32 = 12;
/// LabPBR `_n` sidecar atlas SRV (`t13`), owned and uploaded by the path-trace pipeline.
pub const PATH_TRACE_NORMAL_SRV: u32 = 13;
/// LabPBR emissive atlas SRV (`t14`), owned and uploaded by the path-trace pipeline. Derived from
/// the `_s` alpha byte with the value replicated into `R` (and `G`/`B`) of a separate RGBA8_UNORM
/// texture, because the sampled `_s` `.a` channel measured near-zero at runtime while `R`/`G`
/// sampled correctly. `A` is written as 255 and never read.
pub const PATH_TRACE_EMISSIVE_SRV: u32 = 14;
/// Path-tracing prototype: descriptors per set (15 SRVs `t0..t14` + 11 UAVs `u0..u10`).
pub const PATH_TRACE_DESCRIPTORS: u32 = PATH_TRACE_UAV_BASE + PATH_TRACE_UAV_COUNT;

/// Default 2048x2048 LabPBR sidecar atlas dimensions used by fixture tests (the runtime upload
/// sizes itself from the transmitted atlas width/height, e.g. 4096x4096 for the production pack).
pub const PATH_TRACE_LABPBR_ATLAS_WIDTH: u32 = 2048;
pub const PATH_TRACE_LABPBR_ATLAS_HEIGHT: u32 = 2048;
/// RGBA8 byte size of one default-fixture 2048x2048 sidecar atlas.
pub const PATH_TRACE_LABPBR_ATLAS_BYTES: u64 =
    PATH_TRACE_LABPBR_ATLAS_WIDTH as u64 * PATH_TRACE_LABPBR_ATLAS_HEIGHT as u64 * 4;
/// RGBA8 byte size of a default-fixture 2048x2048 emissive atlas derived from `_s` alpha.
pub const PATH_TRACE_LABPBR_EMISSIVE_ATLAS_BYTES: u64 = PATH_TRACE_LABPBR_ATLAS_BYTES;

/// RGBA8 byte count for an atlas of `width` x `height` texels. Uses widened `u64` arithmetic and
/// returns `None` for an empty or overflowing size instead of truncating.
pub fn labpbr_rgba8_atlas_bytes(width: u32, height: u32) -> Option<u64> {
    if width == 0 || height == 0 {
        return None;
    }
    u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|texels| texels.checked_mul(4))
}
/// Bytes per path-trace hit-attribute record (mirrors `HIT_ATTRIBUTE_RECORD_BYTES`).
pub const PATH_TRACE_ATTRIBUTE_RECORD_STRIDE: u32 =
    crate::hit_attributes::HIT_ATTRIBUTE_RECORD_BYTES as u32;
/// Bytes per path-trace hit-attribute instance-table entry.
pub const PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE: u32 =
    crate::hit_attributes::HIT_ATTRIBUTE_INSTANCE_BYTES as u32;

/// The authored mask's payload (`struct ShadowPayload { float visible; }`).
pub const MASK_PAYLOAD_BYTES: u32 = 4;
/// The radiance library's payload (`struct ShadowPayload { float visible; }`).
pub const RADIANCE_PAYLOAD_BYTES: u32 = 4;
/// The reflections payload (`struct ReflectionPayload { float hit, t; }`).
pub const REFLECTION_PAYLOAD_BYTES: u32 = 8;
/// The surface-class payload (`struct SurfaceClassPayload { float hit; }`).
pub const SURFACE_CLASS_PAYLOAD_BYTES: u32 = 4;
/// The path-tracing payload: `instance_plus_one`, `primitive_index`, `barycentrics.xy`, `t`,
/// reserved (24 bytes, inside DXR's 32-byte payload budget).
pub const PATH_TRACE_PAYLOAD_BYTES: u32 = 24;
/// `BuiltInTriangleIntersectionAttributes` (two floats).
pub const ATTRIBUTE_BYTES: u32 = 8;

/// `RT_LIGHT_MAX` baked into the radiance artifact.
pub const LIGHT_MAX: u32 = 8;
/// `kRtxMaxLights` (`native/src/rtx_lights.h:20`).
pub const RTX_MAX_LIGHTS: u32 = 256;
/// `kRtxGridCells³` (`16³`).
pub const LIGHT_GRID_CELLS: u32 = 4096;
/// `kRtxCellCap` (`native/src/rtx_lights.h:64`).
pub const LIGHT_CELL_CAP: u32 = 24;
/// The shader's `RT_GRID_INDEX_BASE` (`RT_GRID_CELLS` = 16³).
pub const LIGHT_GRID_INDEX_BASE: u32 = 4096;
/// `LightData`: 2 float4 per light (`kLightDataFloats` = 2048 floats = 8 KiB).
pub const LIGHT_DATA_BYTES: u64 = (RTX_MAX_LIGHTS as u64) * 2 * 16;
/// `LightGrid`: counts + candidate indices (`kRadGridUints` × 4 B = 400 KiB).
pub const LIGHT_GRID_UINTS: u32 = LIGHT_GRID_INDEX_BASE + LIGHT_GRID_CELLS * LIGHT_CELL_CAP;
/// `LightGrid` size in bytes.
pub const LIGHT_GRID_BYTES: u64 = LIGHT_GRID_UINTS as u64 * 4;

/// Root parameter indices, in the oracle's declaration order.
pub const MASK_ROOT_UNIFORMS: u32 = 0;
/// Mask `t0`.
pub const MASK_ROOT_DEPTH: u32 = 1;
/// Mask `t1`.
pub const MASK_ROOT_TLAS: u32 = 2;
/// Mask `u0`.
pub const MASK_ROOT_OUTPUT: u32 = 3;

/// Radiance `b0`.
pub const RADIANCE_ROOT_UNIFORMS: u32 = 0;
/// Radiance `t0`.
pub const RADIANCE_ROOT_DEPTH: u32 = 1;
/// Radiance `t1`.
pub const RADIANCE_ROOT_TLAS: u32 = 2;
/// Radiance `u0,u1`.
pub const RADIANCE_ROOT_OUTPUTS: u32 = 3;
/// Radiance `t2,t3`.
pub const RADIANCE_ROOT_LIGHTS: u32 = 4;

/// Reflections `b0`.
pub const REFLECTION_ROOT_UNIFORMS: u32 = 0;
/// Reflections `t0`.
pub const REFLECTION_ROOT_DEPTH: u32 = 1;
/// Reflections `t1`.
pub const REFLECTION_ROOT_TLAS: u32 = 2;
/// Reflections `t2,t3`.
pub const REFLECTION_ROOT_INPUTS: u32 = 3;
/// Reflections `u0`.
pub const REFLECTION_ROOT_OUTPUT: u32 = 4;

/// Surface class `b0`.
pub const SURFACE_CLASS_ROOT_UNIFORMS: u32 = 0;
/// Surface class `t0`.
pub const SURFACE_CLASS_ROOT_DEPTH: u32 = 1;
/// Surface class `t1` (main TLAS).
pub const SURFACE_CLASS_ROOT_TLAS: u32 = 2;
/// Surface class `t2` (water TLAS).
pub const SURFACE_CLASS_ROOT_WATER_TLAS: u32 = 3;
/// Surface class `u0`.
pub const SURFACE_CLASS_ROOT_OUTPUT: u32 = 4;

/// Path-trace `b0` (`PathTraceConstants`).
pub const PATH_TRACE_ROOT_UNIFORMS: u32 = 0;
/// Path-trace `t0..t14` (main TLAS, water TLAS, proxy materials, light data, light grid, LabPBR
/// material data, scoped dynamic entity/particle proxies, main/water hit-attribute record stream
/// and instance table SRVs, the Minecraft block atlas, the LabPBR `_s`/`_n` sidecar atlases and
/// the LabPBR emissive atlas).
pub const PATH_TRACE_ROOT_SRVS: u32 = 1;
/// Path-trace `u0..u10` (four RR signals, NRC guides, dedicated preview guide, RR guides and
/// the additive linear-HDR primary-emission channel).
pub const PATH_TRACE_ROOT_UAVS: u32 = 2;
/// Path-trace root constants `b1` (`uint4`: main/water hit-attribute instance counts and the
/// atlas availability/encoding flags).
pub const PATH_TRACE_ROOT_ATTRIBUTE_COUNTS: u32 = 3;
/// DWORDs in the path-trace root-constant block (`uint4` = main count, water count, atlas bound,
/// atlas hardware-linearized-on-read flag).
pub const PATH_TRACE_ATTRIBUTE_COUNT_DWORDS: u32 = 4;
/// Path-trace root constants `b2` (`uint4`: LabPBR sidecar atlas bound flags in x).
pub const PATH_TRACE_ROOT_LABPBR_FLAGS: u32 = 4;
/// DWORDs in the LabPBR sidecar flag root-constant block.
pub const PATH_TRACE_LABPBR_FLAG_DWORDS: u32 = 4;
/// `LabPbrAtlasFlags.x` bit 0: the `t12` specular/roughness sidecar atlas is bound.
pub const PATH_TRACE_LABPBR_FLAG_SPECULAR: u32 = 1;
/// `LabPbrAtlasFlags.x` bit 1: the `t13` normal sidecar atlas is bound.
pub const PATH_TRACE_LABPBR_FLAG_NORMAL: u32 = 2;
/// `LabPbrAtlasFlags.x` bit 2: the `t14` emissive atlas (derived from `_s` alpha) is bound.
/// When set the shader reads primary emission from the emissive atlas `R` channel and only falls
/// back to the `_s` alpha channel when this bit is clear (older/unbound atlases).
pub const PATH_TRACE_LABPBR_FLAG_EMISSIVE: u32 = 4;
/// `LabPbrAtlasFlags.x` shift of the opt-in raw `_s` sample probe mode (bits 8..15).
pub const PATH_TRACE_LABPBR_DEBUG_SHIFT: u32 = 8;
/// Mask of the raw `_s` sample probe mode in `LabPbrAtlasFlags.x`.
pub const PATH_TRACE_LABPBR_DEBUG_MASK: u32 = 0xFF;
/// `LabPbrAtlasFlags.x` bit 16: the raygen runs the NRC-only signal work mode (raw
/// `IndirectDiffuse` + NRC guides `u4`/`u5` + dedicated guide `u6` + emission `u10` only). Bit 16
/// was reserved before this flag; no root-constant, texture, buffer, or ABI layout changes.
pub const PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL: u32 = 1 << 16;
/// Probe off: default emission path, byte-for-byte unchanged.
pub const PATH_TRACE_LABPBR_DEBUG_NONE: u32 = 0;
/// Probe writes the raw `_s` sample RGB into the primary emission channel.
pub const PATH_TRACE_LABPBR_DEBUG_RGB: u32 = 1;
/// Probe replicates the raw `_s` alpha (LabPBR emissive) into RGB.
pub const PATH_TRACE_LABPBR_DEBUG_ALPHA: u32 = 2;
/// Probe replicates the raw `_s` green (dielectric F0 / metal id) into RGB.
pub const PATH_TRACE_LABPBR_DEBUG_METAL: u32 = 3;

/// Parse the opt-in `DX12_PT_LABPBR_DEBUG` value. `None`/empty/`0` is off; `1`/`rgb` selects the
/// raw RGB probe, `alpha`/`a` replicates the sampled alpha, `metal`/`g` replicates the sampled
/// green. Anything else is off (fail closed: default preview/emission behavior is unchanged).
pub fn labpbr_debug_mode(value: Option<&str>) -> u32 {
    let Some(value) = value else {
        return PATH_TRACE_LABPBR_DEBUG_NONE;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "rgb" => PATH_TRACE_LABPBR_DEBUG_RGB,
        "alpha" | "a" => PATH_TRACE_LABPBR_DEBUG_ALPHA,
        "metal" | "g" => PATH_TRACE_LABPBR_DEBUG_METAL,
        _ => PATH_TRACE_LABPBR_DEBUG_NONE,
    }
}

/// Human-readable probe mode name for the one-shot native evidence line.
pub const fn labpbr_debug_mode_name(mode: u32) -> &'static str {
    match mode {
        PATH_TRACE_LABPBR_DEBUG_RGB => "rgb",
        PATH_TRACE_LABPBR_DEBUG_ALPHA => "alpha",
        PATH_TRACE_LABPBR_DEBUG_METAL => "metal",
        _ => "off",
    }
}

/// Combine the LabPBR sidecar bound bits with a raw-probe mode in bits 8..15.
pub const fn labpbr_flags_with_debug(bound_flags: u32, debug_mode: u32) -> u32 {
    (bound_flags & !(PATH_TRACE_LABPBR_DEBUG_MASK << PATH_TRACE_LABPBR_DEBUG_SHIFT))
        | ((debug_mode & PATH_TRACE_LABPBR_DEBUG_MASK) << PATH_TRACE_LABPBR_DEBUG_SHIFT)
}
/// Path-trace root constants `b3` (`float4` min + `float4` max): the conservative world-space
/// water-family AABB (`WaterBoundsMin.xyz` / `WaterBoundsMax.xyz`) and its availability flag
/// (`WaterBoundsMin.w == 1` only when the water family has instances and the bounds exist).
pub const PATH_TRACE_ROOT_WATER_BOUNDS: u32 = 5;
/// DWORDs in the water-family bounds root-constant block (two `float4`).
pub const PATH_TRACE_WATER_BOUNDS_DWORDS: u32 = 8;

/// Maximum per-instance proxy materials the prototype's fixed upload buffer can carry.
pub const PATH_TRACE_MATERIAL_CAPACITY: usize = 4096;
/// Bytes per proxy material row (`float4`: rgb albedo, w roughness).
pub const PATH_TRACE_MATERIAL_STRIDE: u64 = 16;
/// Bytes of one proxy-material buffer.
pub const PATH_TRACE_MATERIAL_BYTES: u64 =
    PATH_TRACE_MATERIAL_CAPACITY as u64 * PATH_TRACE_MATERIAL_STRIDE;
/// Header words in the packed per-hit LabPBR lookup buffer bound at `t5`.
pub const PATH_TRACE_MATERIAL_HEADER_WORDS: usize = 12;
/// Bytes of the empty LabPBR lookup header.
pub const PATH_TRACE_MATERIAL_HEADER_BYTES: u64 = PATH_TRACE_MATERIAL_HEADER_WORDS as u64 * 4;
/// Scoped dynamic proxy capacity (Java uploads at most this many AABBs: entities, dropped
/// items, particles, block entities and first-person held items share the 64 slots).
pub const ENTITY_BOX_CAPACITY: u32 = 64;
/// Floats per proxy box (min/kind, max/reserved, rgb/emission, reserved).
pub const ENTITY_BOX_FLOATS: u32 = 16;
/// Floats in the entity proxy buffer (header float4 plus all boxes).
pub const ENTITY_BOX_BUFFER_FLOATS: usize =
    4 + ENTITY_BOX_CAPACITY as usize * ENTITY_BOX_FLOATS as usize;
/// Bytes of the entity proxy buffer bound at `t6`.
pub const ENTITY_BOX_BUFFER_BYTES: u64 = ENTITY_BOX_BUFFER_FLOATS as u64 * 4;
/// Persistent buffers cycled by the path-trace LabPBR lookup ring.
///
/// A revision change rotates to the next slot instead of replacing one shared buffer. A slot is
/// only rewritten after its recorded retire fence has completed, so an earlier frame's
/// `DispatchRays` can still read the slot (and its descriptor-set SRV) it was recorded against
/// while the next revision is uploaded.
pub const PATH_TRACE_MATERIAL_RING: usize = 3;
/// Bound on the per-slot fence wait before a ring slot is rewritten (never a full-queue drain).
/// A timeout leaves the previous snapshot active and returns an error to the caller.
pub const PATH_TRACE_MATERIAL_RING_WAIT: std::time::Duration =
    std::time::Duration::from_millis(250);

/// Per-descriptor-set cache of the last upload key written into that set's buffers.
///
/// Each descriptor ring set has its own copy of the light/grid/entity buffers (an earlier
/// in-flight `DispatchRays` may still read the set it was recorded against), so a key is only
/// valid for the set it was uploaded to. Rotating to another set misses once and then hits.
#[derive(Debug, Clone)]
struct PerSetUploadKeys<K: Copy + PartialEq> {
    slots: [Option<K>; LIGHT_SETS],
}

impl<K: Copy + PartialEq> PerSetUploadKeys<K> {
    fn new() -> Self {
        Self {
            slots: [None; LIGHT_SETS],
        }
    }

    /// Whether `set` still holds content uploaded under `key`.
    fn should_upload(&self, set: u32, key: K) -> bool {
        self.slots[set as usize % LIGHT_SETS] != Some(key)
    }

    /// Record a successful upload of `key` into `set`.
    fn record(&mut self, set: u32, key: K) {
        self.slots[set as usize % LIGHT_SETS] = Some(key);
    }

    /// Forget what `set` holds (an uncached write or a failed upload).
    fn invalidate(&mut self, set: u32) {
        self.slots[set as usize % LIGHT_SETS] = None;
    }

    #[cfg(test)]
    fn cached(&self, set: u32) -> Option<K> {
        self.slots[set as usize % LIGHT_SETS]
    }
}

/// Cache key for one entity-box upload.
///
/// The revision comes from the native entity-box store and changes only when its sanitized
/// content changes; the box count is included so a length change always invalidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityBoxUploadKey {
    /// Native entity-box content revision.
    pub revision: u64,
    /// Boxes carried by the upload (after capacity clamping).
    pub count: usize,
}

impl EntityBoxUploadKey {
    /// Build a key for `revision` with `boxes` box records (16 floats each).
    pub fn new(revision: u64, boxes: &[f32]) -> Self {
        Self {
            revision,
            count: (boxes.len() / ENTITY_BOX_FLOATS as usize).min(ENTITY_BOX_CAPACITY as usize),
        }
    }
}

/// Per-slot bookkeeping of the path-trace material upload ring.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct MaterialUploadSlotState {
    /// Allocated buffer capacity in `u32` words.
    capacity_words: usize,
    /// Device queue-fence value that must complete before this slot can be rewritten.
    retire_fence: u64,
}

/// The decision for one material-snapshot upload, computed without touching the GPU.
///
/// [`MaterialUploadRingState::commit_upload`] applies it only after the wait, optional growth and
/// the mapped write have succeeded, so a failed upload leaves the previous snapshot active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaterialUploadPlan {
    /// Ring slot to write.
    pub slot: usize,
    /// Fence value to wait for before touching the slot (0 = never used).
    pub wait_fence: u64,
    /// New capacity in words when the slot's buffer must be replaced.
    pub grow_to_words: Option<usize>,
    /// Queue-fence value recorded for every slot that is no longer active.
    pub retire_fence: u64,
}

/// Pure CPU bookkeeping for the path-trace material upload ring.
///
/// The GPU buffers live in [`PathTracePipeline`]; this type owns the rotation, the retire-fence
/// bookkeeping and the content key (revision + packed word count), and is unit-tested without a
/// device. The correctness argument for the fence values:
///
/// * an upload rotates from the active slot to the next slot; it waits only for the fence
///   recorded when that next slot was last rotated away from, never the whole queue;
/// * at commit, the slot being rotated away from records `retire = max(retire, next_value)`.
///   With a three-slot ring it is reused only after two further uploads, so a wait on its retire
///   fence is two submissions old rather than the newest submission (never a queue drain);
/// * this relies on the renderer's recording order: a frame's `DispatchRays` is submitted before
///   the next frame's upload runs (one open path-trace dispatch per recorded frame). Under that
///   invariant `next_value` at the switch covers every submission that read the old slot;
/// * unpublished slots (a fresh ring, or the empty header) never record or require a wait;
/// * a cleared store stops binding ring slots and returns the zeroed header buffer, so clearing
///   needs no wait and no allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialUploadRingState {
    active: usize,
    slots: [MaterialUploadSlotState; PATH_TRACE_MATERIAL_RING],
    /// Whether a slot has ever been bound by a committed upload.
    published: [bool; PATH_TRACE_MATERIAL_RING],
    has_data: bool,
    revision: u64,
    words: usize,
    uploads: u64,
    clears: u64,
}

impl Default for MaterialUploadRingState {
    fn default() -> Self {
        Self {
            // The first upload rotates to slot 0.
            active: PATH_TRACE_MATERIAL_RING - 1,
            slots: [MaterialUploadSlotState {
                capacity_words: PATH_TRACE_MATERIAL_HEADER_WORDS,
                retire_fence: 0,
            }; PATH_TRACE_MATERIAL_RING],
            published: [false; PATH_TRACE_MATERIAL_RING],
            has_data: false,
            revision: 0,
            words: 0,
            uploads: 0,
            clears: 0,
        }
    }
}

impl MaterialUploadRingState {
    /// A fresh ring whose slots hold the zeroed header-sized buffers.
    pub fn new() -> Self {
        Self::default()
    }

    /// The slot currently bound by [`PathTracePipeline::material_data`].
    pub const fn active_slot(&self) -> usize {
        self.active
    }

    /// Whether a ring slot (rather than the zeroed empty header) is currently bound.
    pub const fn has_data(&self) -> bool {
        self.has_data
    }

    /// Revision of the snapshot last committed to the ring.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Packed word count of the snapshot last committed to the ring.
    pub const fn words(&self) -> usize {
        self.words
    }

    /// Allocated capacity of a slot in `u32` words.
    pub fn slot_capacity_words(&self, slot: usize) -> usize {
        self.slots[slot % PATH_TRACE_MATERIAL_RING].capacity_words
    }

    /// Retire fence currently recorded for a slot.
    pub fn slot_retire_fence(&self, slot: usize) -> u64 {
        self.slots[slot % PATH_TRACE_MATERIAL_RING].retire_fence
    }

    /// Number of commits so far.
    pub const fn upload_count(&self) -> u64 {
        self.uploads
    }

    /// Number of clear transitions so far.
    pub const fn clear_count(&self) -> u64 {
        self.clears
    }

    /// Whether a usable snapshot with this revision and packed size must be uploaded.
    pub const fn needs_upload(&self, revision: u64, words: usize) -> bool {
        !self.has_data || self.revision != revision || self.words != words
    }

    /// Plan the next upload: rotate to the next slot, report the fence to wait for and the
    /// capacity to grow to (at most doubling, or the required size when that is larger).
    ///
    /// Pure: does not change the ring. Call [`Self::commit_upload`] after the write succeeds.
    pub fn plan_upload(&self, next_fence_value: u64, required_words: usize) -> MaterialUploadPlan {
        let slot = (self.active + 1) % PATH_TRACE_MATERIAL_RING;
        let capacity_words = self.slots[slot].capacity_words;
        let grow_to_words = (capacity_words < required_words)
            .then(|| required_words.max(capacity_words.max(PATH_TRACE_MATERIAL_HEADER_WORDS) * 2));
        MaterialUploadPlan {
            slot,
            wait_fence: self.slots[slot].retire_fence,
            grow_to_words,
            retire_fence: next_fence_value,
        }
    }

    /// Apply a successful upload. The slot being rotated away from records `retire_fence` (when
    /// it was ever published), so it cannot be reused while a frame that could have read it is
    /// still in flight.
    pub fn commit_upload(&mut self, plan: MaterialUploadPlan, revision: u64, words: usize) {
        if self.published[self.active] {
            let old = &mut self.slots[self.active];
            old.retire_fence = old.retire_fence.max(plan.retire_fence);
        }
        self.published[plan.slot] = true;
        let slot = &mut self.slots[plan.slot];
        if let Some(capacity) = plan.grow_to_words {
            slot.capacity_words = capacity;
        }
        slot.capacity_words = slot.capacity_words.max(words);
        self.active = plan.slot;
        self.has_data = true;
        self.revision = revision;
        self.words = words;
        self.uploads = self.uploads.saturating_add(1);
    }

    /// Drop the bound snapshot (the zeroed empty header is bound from now on). Returns whether
    /// anything changed; never waits and never allocates.
    pub fn clear(&mut self) -> bool {
        if !self.has_data {
            return false;
        }
        self.has_data = false;
        self.revision = 0;
        self.words = 0;
        self.clears = self.clears.saturating_add(1);
        true
    }
}

/// `rt_sun_angle` / `rt_samples`, clamped exactly like the oracle's `clampSunCone`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunConeConfig {
    /// Cone half-angle in degrees: `0` degrades to hard point-sun shadows, max 45.
    pub angle_deg: f32,
    /// Rays per pixel, `1..=8`.
    pub samples: u32,
    /// Whether the per-frame pattern advance is compiled out.
    pub static_pattern: bool,
}

impl Default for SunConeConfig {
    fn default() -> Self {
        // The shipped profile (`AGENTS.md` §4): rt_sun_angle=0.267, rt_samples=4.
        Self {
            angle_deg: 0.267,
            samples: 4,
            static_pattern: false,
        }
    }
}

impl SunConeConfig {
    /// Clamp like `clampSunCone` (`dx12_rt_scene.cpp:291-300`): NaN/negative angle → 0,
    /// angle ≤ 45, samples 1..=8.
    pub fn clamped(angle_deg: f32, samples: i32) -> Self {
        let angle = if angle_deg >= 0.0 {
            angle_deg.min(45.0)
        } else {
            0.0
        };
        Self {
            angle_deg: angle,
            samples: samples.clamp(1, 8) as u32,
            static_pattern: false,
        }
    }

    /// The canonical define-set key for the artifact lookup/runtime compile.
    pub fn defines(&self) -> SunConeDefines {
        SunConeDefines::new(self.samples, self.angle_deg, self.static_pattern)
    }

    /// `"%.2f"`, the oracle's evidence formatting.
    pub fn angle_text(&self) -> String {
        format!("{:.2}", self.angle_deg)
    }

    /// Whether two configs compile the same DXIL.
    pub fn same_shader(&self, other: &Self) -> bool {
        self.defines() == other.defines()
    }
}

/// Where a pipeline's DXIL came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedShader {
    /// The DXIL container.
    pub dxil: Vec<u8>,
    /// Provenance for the evidence line.
    pub note: String,
    /// Source SHA-256 (hex) from the catalog.
    pub source_sha256: String,
}

/// Load a catalogued RT library: the build-time artifact when one matches `sun_cone`, else the
/// runtime DXC compile with the same define set (including each shader's extra defines).
pub fn resolve(id: ShaderId, sun_cone: Option<SunConeDefines>) -> Result<ResolvedShader, DxrError> {
    let source_sha256 = redstone_shaders::source_sha256(id).to_owned();
    let short_sha = source_sha256.chars().take(16).collect::<String>();
    if let Some(artifact) = redstone_shaders::find_artifact(id, sun_cone) {
        return Ok(ResolvedShader {
            dxil: artifact.bytes.to_vec(),
            note: format!(
                "build-time dxc {} ({} B) sha256:{short_sha}",
                artifact.dxc,
                artifact.bytes.len()
            ),
            source_sha256,
        });
    }
    let dxc = DxcRuntime::discover()?;
    let defines = redstone_shaders::artifacts::runtime_defines(id, sun_cone);
    let library =
        dxc.compile_with_defines(redstone_shaders::source(id), TARGET_PROFILE, &defines)?;
    let note = format!(
        "runtime dxc {} path=\"{}\" defines=[{}] sha256:{short_sha}",
        dxc.version_text(),
        dxc.location().display(),
        defines.join(",")
    );
    Ok(ResolvedShader {
        dxil: library.dxil,
        note,
        source_sha256,
    })
}

/// The DXC target for the W4.7/W4.8 compute passes (`build.rs` compiles the same profile).
pub const COMPUTE_TARGET: &str = "cs_6_0";

/// The single entry point every compute artifact in this crate exports (`-E CSMain`).
pub const COMPUTE_ENTRY: &str = "CSMain";

/// Load a catalogued **compute** shader: build-time `cs_6_0` artifact first, else a runtime DXC
/// compile with the same target and entry point.
///
/// This is [`resolve`]'s compute sibling because a compute target needs `-E CSMain`: compiling a
/// `cs_6_0` source with `lib_6_3` (what [`resolve`] uses for RT libraries) fails in DXC.
pub fn resolve_compute(id: ShaderId) -> Result<ResolvedShader, DxrError> {
    let source_sha256 = redstone_shaders::source_sha256(id).to_owned();
    let short_sha = source_sha256.chars().take(16).collect::<String>();
    if let Some(artifact) = redstone_shaders::find_artifact(id, None) {
        return Ok(ResolvedShader {
            dxil: artifact.bytes.to_vec(),
            note: format!(
                "build-time dxc {} ({} B) sha256:{short_sha}",
                artifact.dxc,
                artifact.bytes.len()
            ),
            source_sha256,
        });
    }
    let dxc = DxcRuntime::discover()?;
    let defines = redstone_shaders::artifacts::runtime_defines(id, None);
    let compiled = dxc.compile_with_defines_entry(
        redstone_shaders::source(id),
        COMPUTE_TARGET,
        &defines,
        Some(COMPUTE_ENTRY),
    )?;
    let note = format!(
        "runtime dxc {} path=\"{}\" target={COMPUTE_TARGET} entry={COMPUTE_ENTRY} defines=[{}] \
         sha256:{short_sha}",
        dxc.version_text(),
        dxc.location().display(),
        defines.join(",")
    );
    Ok(ResolvedShader {
        dxil: compiled.dxil,
        note,
        source_sha256,
    })
}

/// One descriptor range of a root table.
#[derive(Clone, Copy)]
struct RangeSpec {
    kind: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_RANGE_TYPE,
    base_register: u32,
    count: u32,
}

const SRV: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_RANGE_TYPE =
    D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
const UAV: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_RANGE_TYPE =
    D3D12_DESCRIPTOR_RANGE_TYPE_UAV;

/// One root parameter (the oracle builds every table from one range).
#[derive(Clone, Copy)]
enum ParamSpec {
    /// A root CBV (`SetComputeRootConstantBufferView`).
    Cbv(u32),
    /// Root 32-bit constants (`SetComputeRoot32BitConstants`), register and DWORD count.
    Constants { register: u32, count: u32 },
    /// A descriptor table.
    Table(&'static [RangeSpec]),
}

const MASK_PARAMS: &[ParamSpec] = &[
    ParamSpec::Cbv(0),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 0,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 1,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: UAV,
        base_register: 0,
        count: 1,
    }]),
];

const RADIANCE_PARAMS: &[ParamSpec] = &[
    ParamSpec::Cbv(0),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 0,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 1,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: UAV,
        base_register: 0,
        count: 2,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 2,
        count: 2,
    }]),
];

const REFLECTION_PARAMS: &[ParamSpec] = &[
    ParamSpec::Cbv(0),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 0,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 1,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 2,
        count: 2,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: UAV,
        base_register: 0,
        count: 1,
    }]),
];

const SURFACE_CLASS_PARAMS: &[ParamSpec] = &[
    ParamSpec::Cbv(0),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 0,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 1,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 2,
        count: 1,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: UAV,
        base_register: 0,
        count: 1,
    }]),
];

const PATH_TRACE_PARAMS: &[ParamSpec] = &[
    ParamSpec::Cbv(0),
    ParamSpec::Table(&[RangeSpec {
        kind: SRV,
        base_register: 0,
        count: PATH_TRACE_SRV_COUNT,
    }]),
    ParamSpec::Table(&[RangeSpec {
        kind: UAV,
        base_register: 0,
        count: PATH_TRACE_UAV_COUNT,
    }]),
    ParamSpec::Constants {
        register: 1,
        count: PATH_TRACE_ATTRIBUTE_COUNT_DWORDS,
    },
    ParamSpec::Constants {
        register: 2,
        count: PATH_TRACE_LABPBR_FLAG_DWORDS,
    },
    ParamSpec::Constants {
        register: 3,
        count: PATH_TRACE_WATER_BOUNDS_DWORDS,
    },
];

fn range_to_d3d12(spec: RangeSpec) -> D3D12_DESCRIPTOR_RANGE {
    D3D12_DESCRIPTOR_RANGE {
        RangeType: spec.kind,
        NumDescriptors: spec.count,
        BaseShaderRegister: spec.base_register,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }
}

fn cbv_parameter(register: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR {
                ShaderRegister: register,
                RegisterSpace: 0,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn table_parameter(ranges: &[D3D12_DESCRIPTOR_RANGE]) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: ranges.len() as u32,
                pDescriptorRanges: ranges.as_ptr(),
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn root_constants_parameter(register: u32, count: u32) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS {
                ShaderRegister: register,
                RegisterSpace: 0,
                Num32BitValues: count,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// Serialize and create one global root signature (no static samplers, flags NONE).
fn create_root_signature(
    device: &Device,
    params: &[ParamSpec],
) -> Result<ID3D12RootSignature, DxrError> {
    let tables: Vec<Vec<D3D12_DESCRIPTOR_RANGE>> = params
        .iter()
        .filter_map(|param| match param {
            ParamSpec::Table(specs) => Some(specs.iter().copied().map(range_to_d3d12).collect()),
            ParamSpec::Cbv(_) | ParamSpec::Constants { .. } => None,
        })
        .collect();
    let mut parameters: Vec<D3D12_ROOT_PARAMETER> = Vec::with_capacity(params.len());
    let mut table_index = 0usize;
    for param in params {
        match param {
            ParamSpec::Cbv(register) => parameters.push(cbv_parameter(*register)),
            ParamSpec::Constants { register, count } => {
                parameters.push(root_constants_parameter(*register, *count));
            }
            ParamSpec::Table(_) => {
                let ranges = &tables[table_index];
                table_index += 1;
                parameters.push(table_parameter(ranges));
            }
        }
    }
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: parameters.len() as u32,
        pParameters: parameters.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let mut blob: Option<ID3DBlob> = None;
    let mut error_blob: Option<ID3DBlob> = None;
    // SAFETY: `desc` and the arrays/tables it points at outlive the call; both out blobs are owned
    // references dropped at the end of this function.
    unsafe {
        D3D12SerializeRootSignature(
            &desc,
            D3D_ROOT_SIGNATURE_VERSION_1_0,
            &mut blob,
            Some(&mut error_blob),
        )
    }
    .map_err(|error| DxrError::MaskRootSignature {
        hr: error.code().0 as u32,
        detail: blob_text(error_blob.as_ref()),
    })?;
    let Some(blob) = blob else {
        return Err(DxrError::MaskRootSignature {
            hr: 0,
            detail: "serialiser returned no blob".to_owned(),
        });
    };
    // SAFETY: the blob owns its bytes until it is dropped after this call.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `bytes` is a valid serialized root signature and the device is live.
    unsafe { device.raw_device().CreateRootSignature(0, bytes) }.map_err(|error| {
        DxrError::MaskRootSignatureCreate {
            hr: error.code().0 as u32,
        }
    })
}

/// The oracle's serializer error blob text, prefixed with a newline.
fn blob_text(blob: Option<&ID3DBlob>) -> String {
    let Some(blob) = blob else {
        return String::new();
    };
    // SAFETY: the blob is alive for this call and the slice is read only while borrowed.
    let bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    let text = String::from_utf8_lossy(bytes).trim().to_owned();
    if text.is_empty() {
        String::new()
    } else {
        format!("\n{text}")
    }
}

/// Everything an RT pipeline shares: state object, SBT, descriptor heap and provenance.
struct PipelineParts {
    state: ID3D12StateObject,
    sbt: Buffer,
    sbt_layout: SbtPlan,
    heap: DescriptorHeap,
    provenance: String,
    source_sha256: String,
    dxil_bytes: usize,
}

#[allow(clippy::too_many_arguments)]
fn build_parts(
    device: &Device,
    ray_gen: &'static str,
    payload_bytes: u32,
    attribute_bytes: u32,
    resolved: ResolvedShader,
    root: &ID3D12RootSignature,
    descriptors_per_set: u32,
) -> Result<PipelineParts, DxrError> {
    build_parts_with_hit_groups(
        device,
        ray_gen,
        payload_bytes,
        attribute_bytes,
        resolved,
        root,
        descriptors_per_set,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_parts_with_hit_groups(
    device: &Device,
    ray_gen: &'static str,
    payload_bytes: u32,
    attribute_bytes: u32,
    resolved: ResolvedShader,
    root: &ID3D12RootSignature,
    descriptors_per_set: u32,
    cutout_hit_group: bool,
) -> Result<PipelineParts, DxrError> {
    let device5 = device.device5().ok_or(DxrError::Unavailable {
        tier: device.caps().raytracing_tier,
        device5: device.caps().device5,
    })?;
    let state = if cutout_hit_group {
        create_state_object_with_cutout(
            device5,
            &resolved.dxil,
            root,
            payload_bytes,
            attribute_bytes,
            ray_gen,
        )?
    } else {
        create_state_object(
            device5,
            &resolved.dxil,
            root,
            payload_bytes,
            attribute_bytes,
            ray_gen,
        )?
    };
    let properties: windows::Win32::Graphics::Direct3D12::ID3D12StateObjectProperties =
        state.cast().map_err(|error| {
            redstone_gpu::GpuError::hresult("cast ID3D12StateObjectProperties", &error)
        })?;
    let mut identifiers = Vec::with_capacity(4);
    identifiers.push(shader_identifier(&properties, ray_gen)?);
    identifiers.push(shader_identifier(&properties, rtpso::MISS)?);
    identifiers.push(shader_identifier(&properties, rtpso::HIT_GROUP)?);
    if cutout_hit_group {
        identifiers.push(shader_identifier(&properties, rtpso::CUTOUT_HIT_GROUP)?);
    }
    let sbt_bytes = SbtPlan::bytes_for_hit_groups(if cutout_hit_group {
        rtpso::PATH_TRACE_HIT_GROUP_RECORDS
    } else {
        1
    });
    let mut sbt = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, sbt_bytes)?,
    )?;
    let sbt_layout = SbtPlan::build_hit_groups(sbt.gpu_virtual_address(), &identifiers)?;
    debug_assert_eq!(sbt_layout.image.len() as u64, sbt_bytes);
    {
        let mut mapped = sbt.map(MapAccess::Write, 0, sbt_bytes)?;
        mapped.as_mut_slice().copy_from_slice(&sbt_layout.image);
    }
    sbt.unmap();
    let heap = DescriptorHeap::create(
        device,
        DescriptorHeapType::CbvSrvUav,
        descriptors_per_set * HEAP_SETS,
        true,
    )?;
    Ok(PipelineParts {
        state,
        sbt,
        sbt_layout,
        heap,
        provenance: resolved.note,
        source_sha256: resolved.source_sha256,
        dxil_bytes: resolved.dxil.len(),
    })
}

/// Which descriptor set the current command-context ring slot uses.
pub fn descriptor_set(context: &redstone_gpu::cmd::CommandContext) -> u32 {
    (context.current_slot() as u32) % HEAP_SETS
}

/// The heap slot of `descriptor` in `set` (rings wrap).
pub fn heap_slot(set: u32, descriptor: u32, descriptors_per_set: u32) -> HeapSlot {
    HeapSlot::new(set % HEAP_SETS * descriptors_per_set + descriptor % descriptors_per_set)
}

/// The authored sun-cone mask pipeline.
pub struct MaskPipeline {
    config: SunConeConfig,
    root: ID3D12RootSignature,
    parts: PipelineParts,
}

impl std::fmt::Debug for MaskPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MaskPipeline")
            .field("config", &self.config)
            .field("dxil_bytes", &self.parts.dxil_bytes)
            .field("provenance", &self.parts.provenance)
            .finish_non_exhaustive()
    }
}

impl MaskPipeline {
    /// Resolve the shader, create the root signature/RTPSO/SBT/heap, and log the ready line.
    pub fn create(device: &Device, config: SunConeConfig) -> Result<Self, DxrError> {
        let resolved = resolve(ShaderId::RtSunConeShadow, Some(config.defines()))?;
        let root = create_root_signature(device, MASK_PARAMS)?;
        let parts = build_parts(
            device,
            rtpso::RAYGEN,
            MASK_PAYLOAD_BYTES,
            ATTRIBUTE_BYTES,
            resolved,
            &root,
            MASK_DESCRIPTORS,
        )?;
        evidence(format!(
            "rt-shadow RTPSO ready: shader=authored-hlsl spp={} sunAngle={}deg DXIL={} B \
             payload={} B rootSig=b0/t0/t1/u0 note={} heap={}",
            config.samples,
            config.angle_text(),
            parts.dxil_bytes,
            MASK_PAYLOAD_BYTES,
            parts.provenance,
            parts.heap.slots()
        ));
        Ok(Self {
            config,
            root,
            parts,
        })
    }

    /// The config this pipeline was compiled for.
    pub const fn config(&self) -> SunConeConfig {
        self.config
    }

    /// Compiler/source provenance for status lines.
    pub fn provenance(&self) -> &str {
        &self.parts.provenance
    }

    /// The source SHA-256 the pipeline was built from.
    pub fn source_sha256(&self) -> &str {
        &self.parts.source_sha256
    }

    /// DXIL container size.
    pub const fn dxil_bytes(&self) -> usize {
        self.parts.dxil_bytes
    }

    /// The state object for `SetPipelineState1`.
    pub fn state(&self) -> &ID3D12StateObject {
        &self.parts.state
    }

    /// The global root signature for `SetComputeRootSignature`.
    pub fn root(&self) -> &ID3D12RootSignature {
        &self.root
    }

    /// The SBT's GPU address (64-byte-aligned; the buffer is 192 B).
    pub fn sbt_address(&self) -> u64 {
        self.parts.sbt.gpu_virtual_address()
    }

    /// The three one-record tables.
    pub const fn sbt_layout(&self) -> &SbtPlan {
        &self.parts.sbt_layout
    }

    /// The descriptor heap (3 sets × 3 descriptors).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.parts.heap
    }
}

/// The RTGI radiance pipeline (shadowed + unshadowed reference targets).
pub struct RadiancePipeline {
    config: SunConeConfig,
    root: ID3D12RootSignature,
    parts: PipelineParts,
    /// `StructuredBuffer<float4> LightData`, one UPLOAD buffer per descriptor ring set.
    ///
    /// Per-set buffers (the oracle's `gLightBuf[slot]`) matter because the upload is rewritten
    /// every frame while an earlier frame's `DispatchRays` can still read the previous slot.
    lights: [Buffer; LIGHT_SETS],
    /// `StructuredBuffer<uint> LightGrid`, one UPLOAD buffer per descriptor ring set.
    grid: [Buffer; LIGHT_SETS],
    /// Lights in the most recent upload (evidence / `PassParams.w` parity).
    light_count: u32,
    /// `(light, cell)` entries in the most recent grid (`gridStored`).
    grid_stored: u32,
}

/// Descriptor ring sets the radiance pipeline keeps light buffers for.
pub const LIGHT_SETS: usize = 3;

impl std::fmt::Debug for RadiancePipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RadiancePipeline")
            .field("config", &self.config)
            .field("dxil_bytes", &self.parts.dxil_bytes)
            .finish_non_exhaustive()
    }
}

impl RadiancePipeline {
    /// Resolve `rt_lighting.hlsl`, create the root signature/RTPSO/SBT/heap, and the (empty) light
    /// buffers the shader reads unconditionally.
    pub fn create(device: &Device, config: SunConeConfig) -> Result<Self, DxrError> {
        let resolved = resolve(ShaderId::RtLighting, Some(config.defines()))?;
        let root = create_root_signature(device, RADIANCE_PARAMS)?;
        let parts = build_parts(
            device,
            "RadianceRayGen",
            RADIANCE_PAYLOAD_BYTES,
            ATTRIBUTE_BYTES,
            resolved,
            &root,
            RADIANCE_DESCRIPTORS,
        )?;
        let lights = [
            zeroed_buffer(device, LIGHT_DATA_BYTES)?,
            zeroed_buffer(device, LIGHT_DATA_BYTES)?,
            zeroed_buffer(device, LIGHT_DATA_BYTES)?,
        ];
        let grid = [
            zeroed_buffer(device, LIGHT_GRID_BYTES)?,
            zeroed_buffer(device, LIGHT_GRID_BYTES)?,
            zeroed_buffer(device, LIGHT_GRID_BYTES)?,
        ];
        evidence(format!(
            "[rt-lighting] radiance RTPSO ready: shader=authored-hlsl spp={} sunAngle={}deg \
             DXIL={}B payload={}B rootSig=b0/t0/t1/u0,u1/t2,t3 note={} heap={} lights=0/{} \
             gridUints={LIGHT_GRID_UINTS}",
            config.samples,
            config.angle_text(),
            parts.dxil_bytes,
            RADIANCE_PAYLOAD_BYTES,
            parts.provenance,
            parts.heap.slots(),
            RTX_MAX_LIGHTS
        ));
        Ok(Self {
            config,
            root,
            parts,
            lights,
            grid,
            light_count: 0,
            grid_stored: 0,
        })
    }

    /// The sun-cone config this pipeline was compiled for.
    pub const fn config(&self) -> SunConeConfig {
        self.config
    }

    /// Compiler/source provenance.
    pub fn provenance(&self) -> &str {
        &self.parts.provenance
    }

    /// DXIL container size.
    pub const fn dxil_bytes(&self) -> usize {
        self.parts.dxil_bytes
    }

    /// The state object for `SetPipelineState1`.
    pub fn state(&self) -> &ID3D12StateObject {
        &self.parts.state
    }

    /// The global root signature.
    pub fn root(&self) -> &ID3D12RootSignature {
        &self.root
    }

    /// The SBT layout.
    pub const fn sbt_layout(&self) -> &SbtPlan {
        &self.parts.sbt_layout
    }

    /// The descriptor heap (3 sets × 6 descriptors).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.parts.heap
    }

    /// `StructuredBuffer<float4> LightData` for descriptor set `set`.
    pub fn lights(&self, set: u32) -> &Buffer {
        &self.lights[set as usize % LIGHT_SETS]
    }

    /// `StructuredBuffer<uint> LightGrid` for descriptor set `set`.
    pub fn grid(&self, set: u32) -> &Buffer {
        &self.grid[set as usize % LIGHT_SETS]
    }

    /// Lights in the most recent upload.
    pub const fn light_count(&self) -> u32 {
        self.light_count
    }

    /// `(light, cell)` entries in the most recent grid.
    pub const fn grid_stored(&self) -> u32 {
        self.grid_stored
    }

    /// Write one frame's packed light list + candidate grid into set `set`'s UPLOAD buffers.
    ///
    /// An empty payload leaves the zeroed buffers bound and reports `lights=0`; the shader then
    /// reads `PassParams.w = 0` and skips the light loop.
    pub fn upload_lights(
        &mut self,
        set: u32,
        payload: &crate::lights::LightPayload,
    ) -> Result<(), DxrError> {
        if payload.count == 0 || payload.data.is_empty() || payload.grid.is_empty() {
            self.light_count = 0;
            self.grid_stored = 0;
            return Ok(());
        }
        let index = set as usize % LIGHT_SETS;
        {
            let mut mapped =
                self.lights[index].map(MapAccess::Write, 0, (payload.data.len() * 4) as u64)?;
            let bytes = mapped.as_mut_slice();
            for (word, value) in bytes.chunks_exact_mut(4).zip(&payload.data) {
                word.copy_from_slice(&value.to_le_bytes());
            }
        }
        self.lights[index].unmap();
        {
            let mut mapped =
                self.grid[index].map(MapAccess::Write, 0, (payload.grid.len() * 4) as u64)?;
            let bytes = mapped.as_mut_slice();
            for (word, value) in bytes.chunks_exact_mut(4).zip(&payload.grid) {
                word.copy_from_slice(&value.to_le_bytes());
            }
        }
        self.grid[index].unmap();
        self.light_count = payload.count;
        self.grid_stored = payload.stored;
        Ok(())
    }
}

/// The water-reflection pipeline.
pub struct ReflectionPipeline {
    root: ID3D12RootSignature,
    parts: PipelineParts,
}

impl std::fmt::Debug for ReflectionPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReflectionPipeline")
            .field("dxil_bytes", &self.parts.dxil_bytes)
            .field("provenance", &self.parts.provenance)
            .finish_non_exhaustive()
    }
}

impl ReflectionPipeline {
    /// Resolve `rt_reflections.hlsl` (define-free), create the root signature/RTPSO/SBT/heap.
    pub fn create(device: &Device) -> Result<Self, DxrError> {
        let resolved = resolve(ShaderId::RtReflections, None)?;
        let root = create_root_signature(device, REFLECTION_PARAMS)?;
        let parts = build_parts(
            device,
            "ReflectionRayGen",
            REFLECTION_PAYLOAD_BYTES,
            ATTRIBUTE_BYTES,
            resolved,
            &root,
            REFLECTION_DESCRIPTORS,
        )?;
        evidence(format!(
            "[rt-reflection] RTPSO ready: shader=authored-hlsl DXIL={}B payload={}B \
             rootSig=b0/t0/t1/t2,t3/u0 note={} heap={}",
            parts.dxil_bytes,
            REFLECTION_PAYLOAD_BYTES,
            parts.provenance,
            parts.heap.slots()
        ));
        Ok(Self { root, parts })
    }

    /// Compiler/source provenance.
    pub fn provenance(&self) -> &str {
        &self.parts.provenance
    }

    /// DXIL container size.
    pub const fn dxil_bytes(&self) -> usize {
        self.parts.dxil_bytes
    }

    /// The state object for `SetPipelineState1`.
    pub fn state(&self) -> &ID3D12StateObject {
        &self.parts.state
    }

    /// The global root signature.
    pub fn root(&self) -> &ID3D12RootSignature {
        &self.root
    }

    /// The SBT layout.
    pub const fn sbt_layout(&self) -> &SbtPlan {
        &self.parts.sbt_layout
    }

    /// The descriptor heap (3 sets × 5 descriptors).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.parts.heap
    }
}

/// An UPLOAD buffer zeroed through its mapping (light tables before W4.10 fills them).
fn zeroed_buffer(device: &Device, bytes: u64) -> Result<Buffer, DxrError> {
    let mut buffer = Buffer::create(
        device,
        BufferUsage::UPLOAD,
        BufferDescription::for_buffer(1, bytes)?,
    )?;
    {
        let mut mapped = buffer.map(MapAccess::Write, 0, bytes)?;
        mapped.as_mut_slice().fill(0);
    }
    buffer.unmap();
    Ok(buffer)
}

/// The true surface-class mask pipeline (`rt_surface_class.hlsl`).
///
/// A Rust-owned library with no C++ oracle: one primary-coverage ray for the reversed-Z far band
/// that a depth epsilon cannot classify (sky/cloud vs far terrain). It exports the same
/// `RayGen`/`ClosestHit`/`Miss` names as the mask library, so it reuses the shared RTPSO/SBT
/// builder unchanged.
pub struct SurfaceClassPipeline {
    root: ID3D12RootSignature,
    parts: PipelineParts,
}

/// What [`PathTracePipeline::ensure_path_guides`] must do for the requested render size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathGuideTextureAction {
    /// Every guide texture in the group already exists at the requested size.
    Reuse,
    /// The group is missing or its size changed: (re)create the group together.
    Create,
}

/// Decide whether the path-primary guide textures need (re)creating. A same-size request
/// reuses the group; anything else creates a fresh set (the old set is only dropped after every
/// new texture was created successfully, and in-flight command lists keep their own resource
/// references, so a resize needs no extra device wait).
pub fn path_guide_texture_action(
    existing: Option<(u32, u32)>,
    width: u32,
    height: u32,
) -> PathGuideTextureAction {
    match existing {
        Some((w, h)) if w == width && h == height => PathGuideTextureAction::Reuse,
        _ => PathGuideTextureAction::Create,
    }
}

/// Count the alpha byte classes of a tightly packed RGBA8 LabPBR `_s` sidecar atlas:
/// `(alpha == 0, alpha in 1..=254, alpha == 255)`. LabPBR 1.3 uses alpha as emissive radiance
/// with 255 as the ignore/no-emission sentinel, so the middle count is the number of texels
/// that can produce primary emission. Pure helper for the upload breadcrumb and unit tests.
pub fn labpbr_specular_alpha_counts(pixels: &[u8]) -> (u64, u64, u64) {
    let mut zero = 0u64;
    let mut emissive = 0u64;
    let mut sentinel = 0u64;
    for alpha in pixels.iter().skip(3).step_by(4) {
        match *alpha {
            0 => zero += 1,
            255 => sentinel += 1,
            _ => emissive += 1,
        }
    }
    (zero, emissive, sentinel)
}

/// Build the tightly packed RGBA8 emissive atlas from a tightly packed RGBA8 LabPBR `_s` atlas.
///
/// The output has the same texel count and layout. Every texel becomes
/// `(alpha, alpha, alpha, 255)`: the LabPBR emissive byte is replicated into `R`/`G`/`B` of a
/// separate RGBA8_UNORM texture and `A` is a neutral 255 that the shader never reads. This keeps
/// the emissive signal on the same RGB sample path that runtime probes proved works for the `_s`
/// atlas, instead of the sampled `.a` channel that measured near-zero despite correct uploaded
/// bytes. `alpha == 0` (no emission) and `alpha == 255` (LabPBR ignore sentinel) are copied
/// verbatim so the shader's existing decode stays exact. `pixels.len()` must be a multiple of 4;
/// a trailing partial texel is ignored.
pub fn labpbr_emissive_atlas_from_specular(pixels: &[u8]) -> Vec<u8> {
    let mut emissive = Vec::with_capacity(pixels.len());
    for texel in pixels.chunks_exact(4) {
        let alpha = texel[3];
        emissive.extend_from_slice(&[alpha, alpha, alpha, 255]);
    }
    emissive
}

/// The offscreen path-tracing prototype pipeline.
///
/// Construction is explicit — no production code calls [`Self::create`] yet — so the shipped
/// default never compiles or dispatches it. It owns three descriptor-ring sets of fixed-size
/// UPLOAD buffers for proxy materials, light data and the light grid, mirroring
/// [`RadiancePipeline`]'s per-set lifetime rule.
pub struct PathTracePipeline {
    root: ID3D12RootSignature,
    parts: PipelineParts,
    materials: [Buffer; LIGHT_SETS],
    lights: [Buffer; LIGHT_SETS],
    grid: [Buffer; LIGHT_SETS],
    /// Packed LabPBR block-albedo lookup ring (header + table/hash/grids/section-hash/flags
    /// words), bound at `t5`. A revision change writes the next slot after its retire fence
    /// completes; the previous slots stay intact for in-flight frames.
    material_buffers: [Buffer; PATH_TRACE_MATERIAL_RING],
    /// Zeroed header bound at `t5` while the store is empty/unusable.
    material_empty: Buffer,
    material_ring: MaterialUploadRingState,
    /// Scoped dynamic entity/particle AABB proxy buffer, one per descriptor ring set (`t6`).
    /// Since P-021b this is only the diagnostic mirror of the capture: the shader no longer reads
    /// `t6`, because the boxes are main-TLAS instances of the shared unit-cube BLAS described by
    /// the hit-attribute instance table (`t8`) and proxy face records (`t7`).
    entity_boxes: [Buffer; LIGHT_SETS],
    /// Last light/grid key successfully written into each descriptor set's buffers.
    light_uploaded: PerSetUploadKeys<crate::lights::LightGridKey>,
    /// Last entity-box key successfully written into each descriptor set's buffer.
    entity_uploaded: PerSetUploadKeys<EntityBoxUploadKey>,
    /// Zeroed 112 B hit-attribute record bound at `t7`/`t9` when a family has no snapshot.
    attribute_empty_data: Buffer,
    /// Zeroed 16 B hit-attribute instance entry bound at `t8`/`t10` when a family has no snapshot.
    attribute_empty_instances: Buffer,
    /// Optional LabPBR `_s` sidecar atlas (`t12`), an RGBA8_UNORM 2048x2048 texture uploaded once
    /// per atlas rebuild by [`Self::upload_labpbr_atlas`].
    labpbr_specular: Option<Texture>,
    /// Upload buffer that backs the in-flight copy into `labpbr_specular`; kept alive until the
    /// next upload (atlas rebuilds happen only on resource reload, after earlier frames retired).
    labpbr_specular_upload: Option<Buffer>,
    /// Optional LabPBR `_n` sidecar atlas (`t13`), same contract as `labpbr_specular`.
    labpbr_normal: Option<Texture>,
    /// Upload buffer backing the in-flight copy into `labpbr_normal`.
    labpbr_normal_upload: Option<Buffer>,
    /// Optional LabPBR emissive atlas (`t14`): RGBA8_UNORM, same dimensions/layout as
    /// `labpbr_specular`, with each texel's `_s` alpha byte replicated into `R`/`G`/`B` and
    /// `A = 255`. Derived from the same `_s` upload by [`Self::upload_labpbr_atlas`]; always
    /// present/absent together with `labpbr_specular`.
    labpbr_emissive: Option<Texture>,
    /// Upload buffer backing the in-flight copy into `labpbr_emissive`.
    labpbr_emissive_upload: Option<Buffer>,
    /// Generation of the sidecar atlas pair last uploaded (0 = none pending/bound).
    labpbr_generation: u64,
    /// Opt-in raw `_s` sample probe mode (`DX12_PT_LABPBR_DEBUG`, 0 = off). Packed into
    /// `LabPbrAtlasFlags.x` bits 8..15 by [`Self::labpbr_flags`]; never changes default shading.
    labpbr_debug_mode: u32,
    /// True when `state.rs` selected the NRC-only signal work mode for the default passthrough
    /// (`DX12_PT_SIGNAL_MODE=auto|nrc`, with guided modulation/full-primary/debug views/RR_ALLOW
    /// off). Packed into `LabPbrAtlasFlags.x` bit 16 by [`Self::labpbr_flags`].
    signal_mode_nrc_only: bool,
    /// NRC path-primary guide textures (`u4` normal+a, `u5` albedo+roughness), RGBA16F at the
    /// path-trace render size. Persist across frames and are rewritten by every `PathTraceRayGen`
    /// dispatch; recreated only on a render-size change. Kept alive across the three descriptor
    /// ring sets (each set's descriptors are rewritten on its next dispatch before use).
    guide_normal: Option<Texture>,
    guide_albedo: Option<Texture>,
    /// Dedicated full-resolution first-bounce preview guide (`u6`, RGBA8_UNORM): `rgb` = linear
    /// diffuse albedo, `a` = `128 | F0_7` on a covered primary hit, zero = sky/uncovered. Owned
    /// and persisted exactly like the NRC pair; never touched by RR. The native
    /// `dx12RtPathTraceGuideCopy` export copies it into the Java preview target after RR.
    guide_primary: Option<Texture>,
    /// Path-primary guides consumed by the four-signal RR dispatch (`u7..u9`), RGBA16F and at
    /// the same render size as the NRC pair. `u7` is the RR normals layout (octa RG, linear
    /// roughness B, normalised material type A), `u8`/`u9` are sqrt-encoded diffuse/specular
    /// albedo. They are written by every raygen dispatch and recreated only on a size change.
    rr_guide_normal: Option<Texture>,
    rr_guide_diffuse: Option<Texture>,
    rr_guide_specular: Option<Texture>,
    /// Dedicated full-resolution linear-HDR primary emission (`u10`, RGBA16F): `rgb` = terrain
    /// `LoadMaterial`/LabPBR or proxy primary emission clamped to `[0,64]`, `a` = 1 on a covered
    /// primary hit, zero on sky. Persisted exactly like the guides and never touched by RR; the
    /// native `dx12RtPathTraceEmissionCopy` export copies it into the Java preview target.
    primary_emission: Option<Texture>,
    material_count: u32,
    light_count: u32,
    grid_stored: u32,
}

impl std::fmt::Debug for PathTracePipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PathTracePipeline")
            .field("dxil_bytes", &self.parts.dxil_bytes)
            .field("provenance", &self.parts.provenance)
            .finish_non_exhaustive()
    }
}

impl PathTracePipeline {
    /// Resolve `rt_path_trace.hlsl`, create the root signature/RTPSO/SBT/heap and zeroed per-set
    /// material/light buffers. Offscreen only: the client never calls this in the prototype.
    pub fn create(device: &Device) -> Result<Self, DxrError> {
        let resolved = resolve(ShaderId::RtPathTrace, None)?;
        let root = create_root_signature(device, PATH_TRACE_PARAMS)?;
        let parts = build_parts_with_hit_groups(
            device,
            "PathTraceRayGen",
            PATH_TRACE_PAYLOAD_BYTES,
            ATTRIBUTE_BYTES,
            resolved,
            &root,
            PATH_TRACE_DESCRIPTORS,
            true,
        )?;
        let materials = [
            zeroed_buffer(device, PATH_TRACE_MATERIAL_BYTES)?,
            zeroed_buffer(device, PATH_TRACE_MATERIAL_BYTES)?,
            zeroed_buffer(device, PATH_TRACE_MATERIAL_BYTES)?,
        ];
        let lights = [
            zeroed_buffer(device, LIGHT_DATA_BYTES)?,
            zeroed_buffer(device, LIGHT_DATA_BYTES)?,
            zeroed_buffer(device, LIGHT_DATA_BYTES)?,
        ];
        let grid = [
            zeroed_buffer(device, LIGHT_GRID_BYTES)?,
            zeroed_buffer(device, LIGHT_GRID_BYTES)?,
            zeroed_buffer(device, LIGHT_GRID_BYTES)?,
        ];
        let material_buffers = [
            zeroed_buffer(device, PATH_TRACE_MATERIAL_HEADER_BYTES)?,
            zeroed_buffer(device, PATH_TRACE_MATERIAL_HEADER_BYTES)?,
            zeroed_buffer(device, PATH_TRACE_MATERIAL_HEADER_BYTES)?,
        ];
        let material_empty = zeroed_buffer(device, PATH_TRACE_MATERIAL_HEADER_BYTES)?;
        let entity_boxes = [
            zeroed_buffer(device, ENTITY_BOX_BUFFER_BYTES)?,
            zeroed_buffer(device, ENTITY_BOX_BUFFER_BYTES)?,
            zeroed_buffer(device, ENTITY_BOX_BUFFER_BYTES)?,
        ];
        let attribute_empty_data =
            zeroed_buffer(device, u64::from(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE))?;
        let attribute_empty_instances =
            zeroed_buffer(device, u64::from(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE))?;
        evidence(format!(
            "[rt-path-trace] RTPSO ready: shader=authored-hlsl DXIL={}B payload={}B \
             rootSig=b0/t0..t14/u0..u10/b1/b2/b3 hitGroups=opaque,cutout cutoutAlphaCutoff=0.5 \
             note={} heap={} materialCapacity={} materialSets={} \
             (opt-in client path; rt_path_trace=1)",
            parts.dxil_bytes,
            PATH_TRACE_PAYLOAD_BYTES,
            parts.provenance,
            parts.heap.slots(),
            PATH_TRACE_MATERIAL_CAPACITY,
            LIGHT_SETS
        ));
        Ok(Self {
            root,
            parts,
            materials,
            lights,
            grid,
            material_buffers,
            material_empty,
            material_ring: MaterialUploadRingState::new(),
            entity_boxes,
            light_uploaded: PerSetUploadKeys::new(),
            entity_uploaded: PerSetUploadKeys::new(),
            attribute_empty_data,
            attribute_empty_instances,
            labpbr_specular: None,
            labpbr_specular_upload: None,
            labpbr_normal: None,
            labpbr_normal_upload: None,
            labpbr_emissive: None,
            labpbr_emissive_upload: None,
            labpbr_generation: 0,
            labpbr_debug_mode: PATH_TRACE_LABPBR_DEBUG_NONE,
            signal_mode_nrc_only: false,
            guide_normal: None,
            guide_albedo: None,
            guide_primary: None,
            rr_guide_normal: None,
            rr_guide_diffuse: None,
            rr_guide_specular: None,
            primary_emission: None,
            material_count: 0,
            light_count: 0,
            grid_stored: 0,
        })
    }

    /// Compiler/source provenance.
    pub fn provenance(&self) -> &str {
        &self.parts.provenance
    }

    /// Source SHA-256.
    pub fn source_sha256(&self) -> &str {
        &self.parts.source_sha256
    }

    /// DXIL container size.
    pub const fn dxil_bytes(&self) -> usize {
        self.parts.dxil_bytes
    }

    /// The state object for `SetPipelineState1`.
    pub fn state(&self) -> &ID3D12StateObject {
        &self.parts.state
    }

    /// The global root signature.
    pub fn root(&self) -> &ID3D12RootSignature {
        &self.root
    }

    /// The SBT layout.
    pub const fn sbt_layout(&self) -> &SbtPlan {
        &self.parts.sbt_layout
    }

    /// Descriptor heap (three sets x sixteen descriptors).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.parts.heap
    }

    /// Proxy-material structured buffer for descriptor set `set` (`t2`).
    pub fn materials(&self, set: u32) -> &Buffer {
        &self.materials[set as usize % LIGHT_SETS]
    }

    /// `LightData` structured buffer for descriptor set `set` (`t3`).
    pub fn lights(&self, set: u32) -> &Buffer {
        &self.lights[set as usize % LIGHT_SETS]
    }

    /// `LightGrid` structured buffer for descriptor set `set` (`t4`).
    pub fn grid(&self, set: u32) -> &Buffer {
        &self.grid[set as usize % LIGHT_SETS]
    }

    /// Packed LabPBR lookup buffer bound at `t5`: the ring slot of the latest uploaded snapshot,
    /// or the zeroed empty header while the store is empty/unusable.
    pub fn material_data(&self) -> &Buffer {
        if self.material_ring.has_data() {
            &self.material_buffers[self.material_ring.active_slot()]
        } else {
            &self.material_empty
        }
    }

    /// Scoped dynamic entity/particle proxy buffer for descriptor set `set` (`t6`).
    pub fn entity_boxes(&self, set: u32) -> &Buffer {
        &self.entity_boxes[set as usize % LIGHT_SETS]
    }

    /// Zeroed 112 B record bound as the hit-attribute data SRV when a family has no snapshot.
    pub fn attribute_data_fallback(&self) -> &Buffer {
        &self.attribute_empty_data
    }

    /// Zeroed 16 B instance entry bound as the hit-attribute instance-table SRV when a family
    /// has no snapshot. The root-constant instance count is zero in that case, so the shader
    /// never reads it (explicit block-material fallback).
    pub fn attribute_instances_fallback(&self) -> &Buffer {
        &self.attribute_empty_instances
    }

    /// LabPBR `_s` sidecar atlas bound at `t12`, or `None` when no specular sidecar exists.
    pub fn labpbr_specular(&self) -> Option<&Texture> {
        self.labpbr_specular.as_ref()
    }

    /// LabPBR `_n` sidecar atlas bound at `t13`, or `None` when no normal sidecar exists.
    pub fn labpbr_normal(&self) -> Option<&Texture> {
        self.labpbr_normal.as_ref()
    }

    /// LabPBR emissive atlas bound at `t14` (the `_s` alpha byte replicated into RGB of a
    /// separate RGBA8_UNORM texture), or `None` when no `_s` sidecar exists.
    pub fn labpbr_emissive(&self) -> Option<&Texture> {
        self.labpbr_emissive.as_ref()
    }

    /// The NRC path-primary guide pair `(normal+a, albedo+roughness)` bound at `u4`/`u5`, or
    /// `None` before the first successful [`Self::ensure_path_guides`]. Both textures are written
    /// by every path-trace dispatch and handed to the bridge NRC frame by `state.rs`.
    pub fn path_guides(&self) -> Option<(&Texture, &Texture)> {
        match (&self.guide_normal, &self.guide_albedo) {
            (Some(normal), Some(albedo)) => Some((normal, albedo)),
            _ => None,
        }
    }

    /// The dedicated RGBA8_UNORM first-bounce preview guide (`u6`), or `None` before the first
    /// successful [`Self::ensure_path_guides`]. Handed to the Java preview by
    /// `state.rs::Bridge::rt_path_trace_copy_guide` (`dx12RtPathTraceGuideCopy`); it is never
    /// read or written by RR, so its coverage does not depend on alpha preservation.
    pub fn primary_guide(&self) -> Option<&Texture> {
        self.guide_primary.as_ref()
    }

    /// The dedicated RGBA16F additive primary-emission channel (`u10`), or `None` before the
    /// first successful [`Self::ensure_path_guides`]. Handed to the Java preview by
    /// `state.rs::Bridge::rt_path_trace_copy_emission` (`dx12RtPathTraceEmissionCopy`); it is
    /// linear-HDR scene radiance and is never read or written by RR/NRC/FSR4/FG.
    pub fn primary_emission(&self) -> Option<&Texture> {
        self.primary_emission.as_ref()
    }

    /// The three path-primary RR guides `(normals, diffuse_albedo, specular_albedo)` bound at
    /// `u7..u9`, or `None` before the first successful [`Self::ensure_path_guides`]. The state
    /// handoff uses them in place of the shared G-buffer's normals/albedo views while keeping
    /// the G-buffer's linear depth and motion vectors; a missing or size-mismatched set falls
    /// back to the raster guides in `redstone_ffx::rayregen::dispatch_path_trace`.
    pub fn path_rr_guides(&self) -> Option<(&Texture, &Texture, &Texture)> {
        match (
            &self.rr_guide_normal,
            &self.rr_guide_diffuse,
            &self.rr_guide_specular,
        ) {
            (Some(normal), Some(diffuse), Some(specular)) => Some((normal, diffuse, specular)),
            _ => None,
        }
    }

    /// The path-primary RR specular-albedo guide (`u9`, RGBA16F sqrt-encoded FULL RGB F0), or
    /// `None` before the first successful [`Self::ensure_path_guides`]. It is the source of the
    /// optional Java preview copy `dx12RtPathTraceSpecularGuideCopy` (full-primary/guided
    /// coloured F0); RR only reads the texture, so the copy is the raygen's unfiltered guide.
    pub fn path_rr_specular_guide(&self) -> Option<&Texture> {
        self.rr_guide_specular.as_ref()
    }

    /// Ensure the two RGBA16F NRC path-primary guide textures, the dedicated RGBA8_UNORM
    /// preview guide, the three RGBA16F RR path-primary guides (`u7..u9`) and the RGBA16F
    /// additive primary-emission channel (`u10`) exist at `width x height`.
    ///
    /// The seven textures are allocated lazily on the first dispatch and recreated together only
    /// when the render size changes or one group is missing. All new textures are created before
    /// any old one is replaced, and no device wait is added: an in-flight command list holds its
    /// own reference to the previous textures, and every descriptor ring set is rewritten for
    /// the current textures before its next dispatch.
    pub fn ensure_path_guides(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
    ) -> Result<(), DxrError> {
        let existing = self
            .guide_normal
            .as_ref()
            .zip(self.guide_albedo.as_ref())
            .zip(self.guide_primary.as_ref())
            .zip(self.rr_guide_normal.as_ref())
            .zip(self.rr_guide_diffuse.as_ref())
            .zip(self.rr_guide_specular.as_ref())
            .map(
                |(((((normal, _), primary), rr_normal), rr_diffuse), rr_specular)| {
                    (
                        (normal.description().width(), normal.description().height()),
                        (
                            primary.description().width(),
                            primary.description().height(),
                        ),
                        (
                            rr_normal.description().width(),
                            rr_normal.description().height(),
                        ),
                        (
                            rr_diffuse.description().width(),
                            rr_diffuse.description().height(),
                        ),
                        (
                            rr_specular.description().width(),
                            rr_specular.description().height(),
                        ),
                    )
                },
            );
        let existing_pair = existing.map(|(pair, _, _, _, _)| pair);
        let existing_primary = existing.map(|(_, primary, _, _, _)| primary);
        let existing_rr = existing.and_then(|(_, _, normal, diffuse, specular)| {
            (normal == diffuse && diffuse == specular).then_some(normal)
        });
        let existing_emission = self.primary_emission.as_ref().map(|texture| {
            (
                texture.description().width(),
                texture.description().height(),
            )
        });
        if path_guide_texture_action(existing_pair, width, height) == PathGuideTextureAction::Reuse
            && existing_primary == Some((width, height))
            && path_guide_texture_action(existing_rr, width, height)
                == PathGuideTextureAction::Reuse
            && existing_emission == Some((width, height))
        {
            return Ok(());
        }
        let format = GpuFormat::try_new(crate::stats::RGBA16F_ORDINAL)?;
        let usage = TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING | TextureUsage::UAV);
        // Six RGBA16F textures: the u4/u5 NRC pair, the u7..u9 RR trio and the u10 emission.
        let mut created = Vec::with_capacity(6);
        for _ in 0..6 {
            let description =
                TextureDescription::texture_2d(format, width, height)?.with_usage(usage)?;
            created.push(Texture::create(device, &description)?);
        }
        let mut created = created.into_iter();
        let normal = created.next();
        let albedo = created.next();
        let rr_normal = created.next();
        let rr_diffuse = created.next();
        let rr_specular = created.next();
        let primary_emission = created.next();
        // The dedicated guide is RGBA8_UNORM (ordinal 6, the same format as the block atlas).
        let primary = Texture::create(
            device,
            &TextureDescription::texture_2d(GpuFormat::try_new(6)?, width, height)?
                .with_usage(usage)?,
        )?;
        let primary_new = existing_primary != Some((width, height));
        let pair_new = existing_pair != Some((width, height));
        let rr_new = existing_rr != Some((width, height));
        self.guide_normal = normal;
        self.guide_albedo = albedo;
        self.guide_primary = Some(primary);
        self.rr_guide_normal = rr_normal;
        self.rr_guide_diffuse = rr_diffuse;
        self.rr_guide_specular = rr_specular;
        self.primary_emission = primary_emission;
        let emission_new = existing_emission != Some((width, height));
        evidence(format!(
            "[rt-path-trace] path-primary guide textures ready: {}x{} RGBA16F pair (u4 normal+a, \
             u5 albedo+roughness) new={} + dedicated RGBA8_UNORM preview guide (u6 diffuseAlbedo+\
             F0|0x80 coverage, zero=sky) new={} + render-size-matched RR guides (u7 normals octa RG+\
             roughness+material type, u8 sqrt diffuse, u9 sqrt specular; RGBA16F) new={} + \
             additive primary emission (u10 RGB linear HDR clamped to 64, alpha covered; \
             RGBA16F) new={}; \
             persistent, rewritten every dispatch, all 3 ring sets re-bound per dispatch",
            width, height, pair_new, primary_new, rr_new, emission_new
        ));
        Ok(())
    }

    /// Generation of the last sidecar atlas upload; matches the JNI bridge's pending generation
    /// once the pair has been uploaded into this pipeline.
    pub const fn labpbr_generation(&self) -> u64 {
        self.labpbr_generation
    }

    /// `LabPbrAtlasFlags.x` root-constant bits: bit 0 = `t12` `_s` bound, bit 1 = `t13` `_n`
    /// bound, bit 2 = `t14` emissive atlas bound, bits 8..15 = opt-in raw sample probe mode
    /// (0 = off), bit 16 = NRC-only signal work mode.
    pub fn labpbr_flags(&self) -> u32 {
        let mut flags = 0u32;
        if self.labpbr_specular.is_some() {
            flags |= PATH_TRACE_LABPBR_FLAG_SPECULAR;
        }
        if self.labpbr_normal.is_some() {
            flags |= PATH_TRACE_LABPBR_FLAG_NORMAL;
        }
        if self.labpbr_emissive.is_some() {
            flags |= PATH_TRACE_LABPBR_FLAG_EMISSIVE;
        }
        if self.signal_mode_nrc_only {
            flags |= PATH_TRACE_LABPBR_FLAG_NRC_ONLY_SIGNAL;
        }
        labpbr_flags_with_debug(flags, self.labpbr_debug_mode)
    }

    /// Select the opt-in raw `_s` sample probe (`DX12_PT_LABPBR_DEBUG`). 0 (the default) leaves
    /// the shader's emission path unchanged; 1/2/3 select RGB / alpha / green replication.
    pub fn set_labpbr_debug_mode(&mut self, mode: u32) {
        self.labpbr_debug_mode = mode & PATH_TRACE_LABPBR_DEBUG_MASK;
    }

    /// Select the NRC-only signal work mode (packed into `LabPbrAtlasFlags.x` bit 16). The caller
    /// (`state.rs`) is responsible for the safe-passthrough eligibility decision; false keeps the
    /// previous four-signal shader behavior.
    pub fn set_signal_mode_nrc_only(&mut self, enabled: bool) {
        self.signal_mode_nrc_only = enabled;
    }

    /// Create one linear RGBA8_UNORM texture, upload `pixels` into it through an UPLOAD buffer
    /// and leave it in `SHADER_RESOURCE` state. The upload buffer is returned so the caller can
    /// keep the copy source alive for the command list.
    fn upload_labpbr_texture(
        device: &Device,
        context: &mut CommandContext,
        width: u32,
        height: u32,
        pixels: &[u8],
    ) -> Result<(Texture, Buffer), DxrError> {
        // Ordinal 6 is RGBA8_UNORM in the GpuFormat table (same format as the block atlas).
        let description = TextureDescription::texture_2d(GpuFormat::try_new(6)?, width, height)?
            .with_usage(TextureUsage::from_raw(TextureUsage::TEXTURE_BINDING))?;
        let texture = Texture::create(device, &description)?;
        let mut upload = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(1, pixels.len() as u64)?,
        )?;
        {
            let mut mapped = upload.map(MapAccess::Write, 0, pixels.len() as u64)?;
            mapped.as_mut_slice().copy_from_slice(pixels);
        }
        upload.unmap();
        context.copy_buffer_to_texture(
            device,
            &mut upload,
            0,
            width,
            height,
            &texture,
            0,
            0,
            0,
            0,
            width,
            height,
        )?;
        context.transition_texture(&texture, ResourceUse::ShaderRead)?;
        Ok((texture, upload))
    }

    /// Upload one LabPBR sidecar atlas (`_s` when `normal` is false, `_n` when true) as a
    /// linear RGBA8_UNORM texture and record `generation` as the pair's uploaded generation.
    ///
    /// The source is the tightly packed RGBA8 row-major atlas built by the Java adapter; `pixels`
    /// must be exactly `width * height * 4` bytes. The copy is recorded on `context` (the open
    /// path-trace command list) and the texture is left in `SHADER_RESOURCE` state. A `None`
    /// pixel slice unbinds that atlas. Upload buffers are retained with the texture so the copy
    /// source outlives the command list; a later rebuild replaces them only after earlier frames
    /// have retired (atlas rebuilds occur on resource reload, not per frame).
    ///
    /// Uploading `_s` (`normal == false`) additionally derives and uploads the dedicated
    /// emissive atlas (`t14`): the `_s` alpha byte replicated into `R`/`G`/`B` of a separate
    /// RGBA8_UNORM texture with `A = 255`. The shader reads emissive from that atlas's `R`
    /// channel, avoiding the sampled `_s` alpha path that runtime probes measured near-zero.
    /// Unbinding `_s` unbinds the emissive atlas too.
    #[allow(clippy::too_many_arguments)]
    pub fn upload_labpbr_atlas(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
        normal: bool,
        width: u32,
        height: u32,
        pixels: Option<&[u8]>,
        generation: u64,
    ) -> Result<(), DxrError> {
        let slot = if normal {
            &mut self.labpbr_normal
        } else {
            &mut self.labpbr_specular
        };
        let upload_slot = if normal {
            &mut self.labpbr_normal_upload
        } else {
            &mut self.labpbr_specular_upload
        };
        let Some(pixels) = pixels else {
            *slot = None;
            *upload_slot = None;
            if !normal {
                self.labpbr_emissive = None;
                self.labpbr_emissive_upload = None;
            }
            self.labpbr_generation = generation;
            return Ok(());
        };
        let atlas_bytes =
            labpbr_rgba8_atlas_bytes(width, height).ok_or_else(|| DxrError::MaskDispatch {
                reason: format!("LabPBR sidecar atlas size {width}x{height} is empty/overflowing"),
            })?;
        let expected = usize::try_from(atlas_bytes).map_err(|_| DxrError::MaskDispatch {
            reason: format!("LabPBR sidecar atlas size {width}x{height} is empty/overflowing"),
        })?;
        if pixels.len() != expected {
            return Err(DxrError::MaskDispatch {
                reason: format!(
                    "LabPBR sidecar atlas has {} bytes, expected {expected} for {width}x{height} RGBA8",
                    pixels.len()
                ),
            });
        }
        if !normal {
            // One-shot runtime breadcrumb for the LabPBR 1.3 emissive channel: alpha 1..254 is
            // emissive radiance, 255 is the ignore sentinel and 0 is the neutral fill. A
            // synthetic A=100 pack must report a non-zero emissiveAlpha count here; if it does
            // not, the atlas bytes (not the shader/copy) are where the emission is lost.
            let (zero, emissive, sentinel) = labpbr_specular_alpha_counts(pixels);
            evidence(format!(
                "[rt-path-trace] LabPBR _s atlas uploaded: {width}x{height} alpha0={zero} \
                 emissive(1..254)={emissive} sentinel255={sentinel} \
                 (LabPBR A = emissive; 255 = ignored)"
            ));
        }
        let (texture, upload) =
            Self::upload_labpbr_texture(device, context, width, height, pixels)?;
        *slot = Some(texture);
        *upload_slot = Some(upload);
        if !normal {
            // The emissive atlas is derived from the same validated `_s` bytes and uploaded on
            // the same command list immediately after `_s`; its R/G/B all carry the alpha byte
            // so it never depends on the sampled `.a` channel (and survives a channel-specific
            // R/G/B loss on any one of the replicated channels).
            let emissive_pixels = labpbr_emissive_atlas_from_specular(pixels);
            let (emissive_texture, emissive_upload) =
                Self::upload_labpbr_texture(device, context, width, height, &emissive_pixels)?;
            self.labpbr_emissive = Some(emissive_texture);
            self.labpbr_emissive_upload = Some(emissive_upload);
            evidence(format!(
                "[rt-path-trace] LabPBR emissive atlas uploaded: {width}x{height} RGBA8_UNORM \
                 t14 (R=G=B=_s alpha, A=255; separate texture sampled via .r, {atlas_bytes} bytes)",
            ));
        }
        self.labpbr_generation = generation;
        Ok(())
    }

    /// Write the entity-box buffer for ring set `index` directly through its mapped memory.
    ///
    /// The flat input has 16 floats per box in the shader layout; extra boxes are dropped and
    /// non-finite floats become zero. The whole buffer is zero-filled first so a smaller upload
    /// cannot expose stale boxes and the count header is zero when the input is empty.
    fn write_entity_boxes(
        &mut self,
        index: usize,
        boxes: &[f32],
        count: usize,
    ) -> Result<(), DxrError> {
        let buffer = &mut self.entity_boxes[index];
        {
            let mut mapped = buffer.map(MapAccess::Write, 0, ENTITY_BOX_BUFFER_BYTES)?;
            let bytes = mapped.as_mut_slice();
            bytes.fill(0);
            bytes[0..4].copy_from_slice(&(count as f32).to_le_bytes());
            let copy_floats = count * ENTITY_BOX_FLOATS as usize;
            for (slot, source) in boxes.iter().take(copy_floats).enumerate() {
                let value = if source.is_finite() { *source } else { 0.0 };
                let offset = (4 + slot) * 4;
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        buffer.unmap();
        redstone_diag::counter!("rt.entity_boxes.uploads").inc();
        redstone_diag::counter!("rt.entity_boxes.uploaded_bytes").add(ENTITY_BOX_BUFFER_BYTES);
        Ok(())
    }

    /// Upload up to [`ENTITY_BOX_CAPACITY`] proxy boxes into the current ring set's `t6` buffer.
    ///
    /// This uncached entry point writes unconditionally (and invalidates the set's cache key), so
    /// direct callers always observe their input. The frame path uses
    /// [`Self::upload_entity_boxes_cached`].
    pub fn upload_entity_boxes(&mut self, set: u32, boxes: &[f32]) -> Result<usize, DxrError> {
        let index = set as usize % LIGHT_SETS;
        let count = (boxes.len() / ENTITY_BOX_FLOATS as usize).min(ENTITY_BOX_CAPACITY as usize);
        self.entity_uploaded.invalidate(set);
        self.write_entity_boxes(index, boxes, count)?;
        Ok(count)
    }

    /// Upload the entity boxes only when `key` differs from what ring set `set` already holds.
    ///
    /// An empty input still writes once per set (count header zero, stale boxes cleared), then
    /// subsequent unchanged empty frames skip the allocation-free map-free fast path.
    pub fn upload_entity_boxes_cached(
        &mut self,
        set: u32,
        boxes: &[f32],
        key: EntityBoxUploadKey,
    ) -> Result<usize, DxrError> {
        let count = (boxes.len() / ENTITY_BOX_FLOATS as usize).min(ENTITY_BOX_CAPACITY as usize);
        let key = EntityBoxUploadKey {
            revision: key.revision,
            count,
        };
        if !self.entity_uploaded.should_upload(set, key) {
            redstone_diag::counter!("rt.entity_boxes.skipped").inc();
            return Ok(count);
        }
        let index = set as usize % LIGHT_SETS;
        self.write_entity_boxes(index, boxes, count)?;
        self.entity_uploaded.record(set, key);
        Ok(count)
    }

    /// Rebuild the packed LabPBR lookup buffer from the current material-store snapshot.
    ///
    /// The shader reads the 12-word header (counts and word offsets) followed by the raw table,
    /// table-hash, flags, grids and section-hash words. Nothing is rebuilt when the revision and
    /// packed word count are unchanged.
    ///
    /// A changed snapshot is written into the next slot of a three-buffer ring. Before a slot is
    /// rewritten (or its buffer replaced with a larger one) the method waits only for that
    /// slot's recorded retire fence — never `device.wait_idle` — so an earlier frame's
    /// `DispatchRays` may still read the slot and descriptor SRV it was recorded against. An
    /// unusable view binds the zeroed empty header without waiting or allocating.
    pub fn upload_material_snapshot(
        &mut self,
        device: &Device,
        view: Option<&crate::materials::MaterialView<'_>>,
    ) -> Result<(), DxrError> {
        let Some(view) = view.filter(|view| view.is_usable()) else {
            self.material_ring.clear();
            return Ok(());
        };
        let total_words = PATH_TRACE_MATERIAL_HEADER_WORDS
            + view.table.len()
            + view.table_hash.len()
            + view.flags.len()
            + view.grids.len()
            + view.section_hash.len();
        if !self.material_ring.needs_upload(view.revision, total_words) {
            return Ok(());
        }
        let total_words_u32 = u32::try_from(total_words).map_err(|_| DxrError::MaskDispatch {
            reason: format!("path-trace material snapshot of {total_words} words exceeds u32"),
        })?;
        let plan = self
            .material_ring
            .plan_upload(device.fence().next_value(), total_words);
        if plan.wait_fence != 0 {
            // Bounded per-slot wait; a timeout keeps the previous snapshot active.
            device
                .fence()
                .wait(plan.wait_fence, Some(PATH_TRACE_MATERIAL_RING_WAIT))?;
            redstone_diag::counter!("rt.material.path_trace.ring_wait").inc();
        }
        let needed_bytes = (total_words as u64) * 4;
        if let Some(capacity_words) = plan.grow_to_words {
            let next = Buffer::create(
                device,
                BufferUsage::UPLOAD,
                BufferDescription::for_buffer(4, (capacity_words as u64) * 4)?,
            )?;
            // The old buffer was last bound before `plan.wait_fence`; that fence has completed.
            self.material_buffers[plan.slot] = next;
        }
        let header = PATH_TRACE_MATERIAL_HEADER_WORDS as u32;
        let table_offset = header;
        let table_hash_offset = table_offset + view.table.len() as u32;
        let flags_offset = table_hash_offset + view.table_hash.len() as u32;
        let grids_offset = flags_offset + view.flags.len() as u32;
        let section_hash_offset = grids_offset + view.grids.len() as u32;
        let packed_words = section_hash_offset + view.section_hash.len() as u32;
        debug_assert_eq!(packed_words, total_words_u32);
        let mut words = Vec::with_capacity(packed_words as usize);
        words.extend_from_slice(&[
            view.table_rows,
            view.table_hash_slots,
            view.section_hash_slots,
            view.grid_sections,
            table_offset,
            table_hash_offset,
            grids_offset,
            section_hash_offset,
            flags_offset,
            view.flag_count,
            0,
            0,
        ]);
        words.extend_from_slice(view.table);
        words.extend_from_slice(view.table_hash);
        words.extend_from_slice(view.flags);
        words.extend_from_slice(view.grids);
        words.extend_from_slice(view.section_hash);
        debug_assert_eq!(words.len(), total_words);
        let buffer = &mut self.material_buffers[plan.slot];
        {
            let mut mapped = buffer.map(MapAccess::Write, 0, needed_bytes)?;
            for (destination, word) in mapped.as_mut_slice().chunks_exact_mut(4).zip(&words) {
                destination.copy_from_slice(&word.to_le_bytes());
            }
        }
        buffer.unmap();
        self.material_ring
            .commit_upload(plan, view.revision, total_words);
        redstone_diag::counter!("rt.material.path_trace.upload").inc();
        evidence(format!(
            "[rt-materials] path-trace lookup uploaded rows={} tableHashSlots={} gridSections={} \
             flagRows={} glassRows={} ringSlot={} words={} waitFence={} \
             (block albedo + sidecar-flag roughness/F0; no texture maps; persistent upload ring)",
            view.table_rows,
            view.table_hash_slots,
            view.grid_sections,
            view.flag_count,
            view.glass_rows,
            plan.slot,
            total_words_u32,
            plan.wait_fence,
        ));
        Ok(())
    }

    /// Materials in the latest upload; copy into `PathTraceConstants::counts.x`.
    pub const fn material_count(&self) -> u32 {
        self.material_count
    }

    /// Lights in the most recent upload; copy into `PathTraceConstants::counts.y`.
    pub const fn light_count(&self) -> u32 {
        self.light_count
    }

    /// `(light, cell)` entries in the most recent grid.
    pub const fn grid_stored(&self) -> u32 {
        self.grid_stored
    }

    /// Upload proxy materials for set `set`: `float4(rgb albedo, roughness)` per TLAS instance.
    ///
    /// An empty slice sets the count to zero so the shader uses its default material. The
    /// constants block's `counts.x` must match [`Self::material_count`] at dispatch time.
    pub fn upload_materials(&mut self, set: u32, materials: &[[f32; 4]]) -> Result<(), DxrError> {
        let index = set as usize % LIGHT_SETS;
        let count = materials.len().min(PATH_TRACE_MATERIAL_CAPACITY);
        if count == 0 {
            self.material_count = 0;
            return Ok(());
        }
        {
            let mut mapped = self.materials[index].map(
                MapAccess::Write,
                0,
                (count * PATH_TRACE_MATERIAL_STRIDE as usize) as u64,
            )?;
            let bytes = mapped.as_mut_slice();
            for (row, material) in materials.iter().take(count).enumerate() {
                for (channel, value) in material.iter().enumerate() {
                    let offset = row * 16 + channel * 4;
                    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
        }
        self.materials[index].unmap();
        self.material_count = count as u32;
        Ok(())
    }

    /// Write the packed light list + candidate grid into ring set `index`'s UPLOAD buffers.
    fn write_light_payload(
        &mut self,
        index: usize,
        payload: &crate::lights::LightPayload,
    ) -> Result<(), DxrError> {
        {
            let mut mapped =
                self.lights[index].map(MapAccess::Write, 0, (payload.data.len() * 4) as u64)?;
            let bytes = mapped.as_mut_slice();
            for (word, value) in bytes.chunks_exact_mut(4).zip(&payload.data) {
                word.copy_from_slice(&value.to_le_bytes());
            }
        }
        self.lights[index].unmap();
        {
            let mut mapped =
                self.grid[index].map(MapAccess::Write, 0, (payload.grid.len() * 4) as u64)?;
            let bytes = mapped.as_mut_slice();
            for (word, value) in bytes.chunks_exact_mut(4).zip(&payload.grid) {
                word.copy_from_slice(&value.to_le_bytes());
            }
        }
        self.grid[index].unmap();
        redstone_diag::counter!("rt.lights.uploads").inc();
        redstone_diag::counter!("rt.lights.uploaded_bytes")
            .add(((payload.data.len() + payload.grid.len()) * 4) as u64);
        Ok(())
    }

    /// Write one frame's packed light list + candidate grid into set `set`'s UPLOAD buffers.
    ///
    /// This uncached entry point writes unconditionally (and invalidates the set's cache key);
    /// mirrors [`RadiancePipeline::upload_lights`]. The constants block's `counts.y` must match
    /// [`Self::light_count`] at dispatch time.
    pub fn upload_lights(
        &mut self,
        set: u32,
        payload: &crate::lights::LightPayload,
    ) -> Result<(), DxrError> {
        if payload.count == 0 || payload.data.is_empty() || payload.grid.is_empty() {
            self.light_count = 0;
            self.grid_stored = 0;
            redstone_diag::counter!("rt.lights.skipped").inc();
            return Ok(());
        }
        let index = set as usize % LIGHT_SETS;
        self.light_uploaded.invalidate(set);
        self.write_light_payload(index, payload)?;
        self.light_count = payload.count;
        self.grid_stored = payload.stored;
        Ok(())
    }

    /// Upload the light payload only when `key` differs from what ring set `set` already holds.
    ///
    /// `key = None` (or an empty payload) is the zero-light fast path: no map, no key comparison
    /// beyond resetting the evidence counts. The shader reads `Counts.y = 0` and returns before
    /// touching either buffer, so earlier in-flight contents are never observed.
    pub fn upload_lights_cached(
        &mut self,
        set: u32,
        payload: &crate::lights::LightPayload,
        key: Option<crate::lights::LightGridKey>,
    ) -> Result<(), DxrError> {
        if payload.count == 0 || payload.data.is_empty() || payload.grid.is_empty() || key.is_none()
        {
            self.light_count = 0;
            self.grid_stored = 0;
            redstone_diag::counter!("rt.lights.zero").inc();
            redstone_diag::counter!("rt.lights.skipped").inc();
            return Ok(());
        }
        let key = key.expect("checked above");
        if !self.light_uploaded.should_upload(set, key) {
            self.light_count = payload.count;
            self.grid_stored = payload.stored;
            redstone_diag::counter!("rt.lights.skipped").inc();
            return Ok(());
        }
        let index = set as usize % LIGHT_SETS;
        self.write_light_payload(index, payload)?;
        self.light_uploaded.record(set, key);
        self.light_count = payload.count;
        self.grid_stored = payload.stored;
        Ok(())
    }
}

impl std::fmt::Debug for SurfaceClassPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SurfaceClassPipeline")
            .field("dxil_bytes", &self.parts.dxil_bytes)
            .field("provenance", &self.parts.provenance)
            .finish_non_exhaustive()
    }
}

impl SurfaceClassPipeline {
    /// Resolve `rt_surface_class.hlsl` (define-free), create the root signature/RTPSO/SBT/heap.
    pub fn create(device: &Device) -> Result<Self, DxrError> {
        let resolved = resolve(ShaderId::RtSurfaceClass, None)?;
        let root = create_root_signature(device, SURFACE_CLASS_PARAMS)?;
        let parts = build_parts(
            device,
            "RayGen",
            SURFACE_CLASS_PAYLOAD_BYTES,
            ATTRIBUTE_BYTES,
            resolved,
            &root,
            SURFACE_CLASS_DESCRIPTORS,
        )?;
        evidence(format!(
            "[rt-surface-class] RTPSO ready: shader=authored-hlsl DXIL={}B payload={}B \
             rootSig=b0/t0/t1/t2/u0 note={} heap={}",
            parts.dxil_bytes,
            SURFACE_CLASS_PAYLOAD_BYTES,
            parts.provenance,
            parts.heap.slots()
        ));
        Ok(Self { root, parts })
    }

    /// Compiler/source provenance.
    pub fn provenance(&self) -> &str {
        &self.parts.provenance
    }

    /// The source SHA-256 the pipeline was built from.
    pub fn source_sha256(&self) -> &str {
        &self.parts.source_sha256
    }

    /// DXIL container size.
    pub const fn dxil_bytes(&self) -> usize {
        self.parts.dxil_bytes
    }

    /// The state object for `SetPipelineState1`.
    pub fn state(&self) -> &ID3D12StateObject {
        &self.parts.state
    }

    /// The global root signature.
    pub fn root(&self) -> &ID3D12RootSignature {
        &self.root
    }

    /// The SBT layout.
    pub const fn sbt_layout(&self) -> &SbtPlan {
        &self.parts.sbt_layout
    }

    /// The descriptor heap (3 sets × 4 descriptors).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.parts.heap
    }
}

/// The radiance library's extra define arguments (part of its artifact key).
pub fn radiance_extra_defines() -> [String; 2] {
    [
        format!("-DRT_LIGHT_MAX={LIGHT_MAX}"),
        "-DRT_SKY_DEPTH_EPS=3e-4".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sun_cone_clamp_matches_the_oracle() {
        assert_eq!(
            SunConeConfig::clamped(1.5, 2),
            SunConeConfig {
                angle_deg: 1.5,
                samples: 2,
                static_pattern: false,
            }
        );
        assert_eq!(SunConeConfig::clamped(-3.0, 99).angle_deg, 0.0);
        assert_eq!(SunConeConfig::clamped(f32::NAN, 4).angle_deg, 0.0);
        assert_eq!(SunConeConfig::clamped(100.0, 4).angle_deg, 45.0);
        assert_eq!(SunConeConfig::clamped(0.267, 0).samples, 1);
        assert_eq!(SunConeConfig::clamped(0.267, 12).samples, 8);
        assert_eq!(SunConeConfig::clamped(0.267, 4).angle_text(), "0.27");
    }

    #[test]
    fn the_define_key_round_trips_through_the_shipped_config() {
        let config = SunConeConfig::default();
        assert_eq!(config.defines(), SunConeDefines::new(4, 0.267, false));
        assert!(config.same_shader(&SunConeConfig::clamped(0.267, 4)));
        assert!(!config.same_shader(&SunConeConfig::clamped(1.5, 4)));
        assert!(!config.same_shader(&SunConeConfig::clamped(0.267, 2)));
        assert_eq!(
            config.defines().define_arguments(),
            [
                "-DRT_SUN_CONE_SAMPLES=4",
                "-DRT_SUN_ANGLE_DEG=0.2670",
                "-DRT_SUN_DYNAMIC_PATTERN=1",
            ]
        );
    }

    #[test]
    fn the_descriptor_rings_never_overlap() {
        assert_eq!(HEAP_SETS, 3);
        assert_eq!(MASK_DESCRIPTORS, 3);
        assert_eq!(RADIANCE_DESCRIPTORS, 6);
        assert_eq!(REFLECTION_DESCRIPTORS, 5);
        assert_eq!(PATH_TRACE_DESCRIPTORS, 26);
        for per_set in [
            MASK_DESCRIPTORS,
            RADIANCE_DESCRIPTORS,
            REFLECTION_DESCRIPTORS,
            PATH_TRACE_DESCRIPTORS,
        ] {
            let mut slots = Vec::new();
            for set in 0..HEAP_SETS {
                for descriptor in 0..per_set {
                    slots.push(heap_slot(set, descriptor, per_set).index());
                }
            }
            slots.sort_unstable();
            assert_eq!(slots, (0..per_set * HEAP_SETS).collect::<Vec<_>>());
            // A fourth frame wraps onto the first set, exactly like the oracle's ring.
            assert_eq!(heap_slot(3, 0, per_set).index(), 0);
        }
    }

    #[test]
    fn the_root_parameter_order_is_the_oracle_contract() {
        assert_eq!(MASK_ROOT_UNIFORMS, 0);
        assert_eq!(MASK_ROOT_DEPTH, 1);
        assert_eq!(MASK_ROOT_TLAS, 2);
        assert_eq!(MASK_ROOT_OUTPUT, 3);
        assert_eq!(RADIANCE_ROOT_UNIFORMS, 0);
        assert_eq!(RADIANCE_ROOT_DEPTH, 1);
        assert_eq!(RADIANCE_ROOT_TLAS, 2);
        assert_eq!(RADIANCE_ROOT_OUTPUTS, 3);
        assert_eq!(RADIANCE_ROOT_LIGHTS, 4);
        assert_eq!(REFLECTION_ROOT_UNIFORMS, 0);
        assert_eq!(REFLECTION_ROOT_DEPTH, 1);
        assert_eq!(REFLECTION_ROOT_TLAS, 2);
        assert_eq!(REFLECTION_ROOT_INPUTS, 3);
        assert_eq!(REFLECTION_ROOT_OUTPUT, 4);
        assert_eq!(PATH_TRACE_ROOT_UNIFORMS, 0);
        assert_eq!(PATH_TRACE_ROOT_SRVS, 1);
        assert_eq!(PATH_TRACE_ROOT_UAVS, 2);
        assert_eq!(PATH_TRACE_ROOT_ATTRIBUTE_COUNTS, 3);
        assert_eq!(PATH_TRACE_ROOT_LABPBR_FLAGS, 4);
        assert_eq!(RETIRE_DEPTH, 8);
    }

    #[test]
    fn the_light_grid_constants_match_the_shader() {
        // `RT_GRID_INDEX_BASE = RT_GRID_CELLS` = 16³, `kRtxCellCap = 24`, 256 lights.
        assert_eq!(LIGHT_GRID_INDEX_BASE, 4096);
        assert_eq!(LIGHT_GRID_UINTS, 4096 + 4096 * 24);
        assert_eq!(LIGHT_GRID_BYTES, 409_600);
        assert_eq!(LIGHT_DATA_BYTES, 8192);
        assert_eq!(RTX_MAX_LIGHTS, 256);
        assert_eq!(LIGHT_MAX, 8);
        assert_eq!(
            radiance_extra_defines(),
            [
                "-DRT_LIGHT_MAX=8".to_owned(),
                "-DRT_SKY_DEPTH_EPS=3e-4".to_owned(),
            ]
        );
    }

    #[test]
    fn per_set_upload_keys_skip_only_the_set_that_already_holds_the_key() {
        let mut keys = PerSetUploadKeys::<u64>::new();
        assert_eq!(LIGHT_SETS, 3, "three descriptor ring sets");
        assert!(keys.should_upload(0, 10));
        assert!(keys.should_upload(1, 10));
        assert!(keys.should_upload(2, 10));
        keys.record(0, 10);
        assert!(!keys.should_upload(0, 10), "same set and same key skips");
        assert!(
            keys.should_upload(1, 10),
            "an untouched set must still receive the upload"
        );
        assert!(
            keys.should_upload(0, 11),
            "a revision change invalidates the set"
        );
        keys.record(1, 10);
        keys.record(2, 10);
        assert!(!keys.should_upload(2, 10));
        // A new revision goes to each set once, then the next cycle hits all three.
        for set in 0..LIGHT_SETS as u32 {
            assert!(keys.should_upload(set, 12));
            keys.record(set, 12);
        }
        for set in 0..LIGHT_SETS as u32 {
            assert!(!keys.should_upload(set, 12));
        }
        // Set selection wraps modulo the ring size, matching the buffer indexing.
        assert_eq!(keys.cached(3), keys.cached(0));
        keys.invalidate(0);
        assert!(keys.should_upload(0, 12));
        assert_eq!(keys.cached(0), None);
        assert!(
            !keys.should_upload(1, 12),
            "invalidating one set leaves the others"
        );
    }

    #[test]
    fn entity_box_upload_keys_track_revision_count_and_capacity() {
        let empty = EntityBoxUploadKey::new(0, &[]);
        assert_eq!(empty.count, 0);
        assert_ne!(empty, EntityBoxUploadKey::new(1, &[]), "revision change");
        let one = EntityBoxUploadKey::new(0, &[0.0; 16]);
        assert_eq!(one.count, 1);
        assert_ne!(empty, one, "box count change");
        assert_ne!(
            one,
            EntityBoxUploadKey::new(1, &[0.0; 16]),
            "revision change"
        );
        assert_eq!(ENTITY_BOX_CAPACITY, 64);
        assert_eq!(
            ENTITY_BOX_BUFFER_BYTES,
            (4 + ENTITY_BOX_CAPACITY as u64 * ENTITY_BOX_FLOATS as u64) * 4
        );
        let full = EntityBoxUploadKey::new(3, &vec![0.0; 64 * 16]);
        assert_eq!(full.count, 64);
        let over = EntityBoxUploadKey::new(3, &vec![0.0; 80 * 16]);
        assert_eq!(over, full, "keys are clamped to the proxy capacity");
    }

    #[test]
    fn payload_sizes_match_the_shader_structs() {
        assert_eq!(MASK_PAYLOAD_BYTES, 4, "ShadowPayload is one float");
        assert_eq!(RADIANCE_PAYLOAD_BYTES, 4, "ShadowPayload is one float");
        assert_eq!(REFLECTION_PAYLOAD_BYTES, 8, "ReflectionPayload is hit + t");
        assert_eq!(
            PATH_TRACE_PAYLOAD_BYTES, 24,
            "PathPayload is instance_plus_one + primitive_index + barycentrics + t + reserved"
        );
        assert!(
            PATH_TRACE_PAYLOAD_BYTES <= 32,
            "DXR payloads are limited to 32 bytes"
        );
        assert_eq!(PATH_TRACE_MATERIAL_STRIDE, 16);
        assert_eq!(PATH_TRACE_MATERIAL_BYTES, 65_536);
        assert_eq!(ATTRIBUTE_BYTES, 8, "float2 barycentrics");
    }

    #[test]
    fn path_trace_hit_attribute_descriptors_and_root_constants_are_pinned() {
        assert_eq!(PATH_TRACE_SRV_COUNT, 15);
        assert_eq!(PATH_TRACE_UAV_BASE, 15);
        assert_eq!(PATH_TRACE_UAV_COUNT, 11);
        assert_eq!(PATH_TRACE_DESCRIPTORS, 26);
        assert_eq!(PATH_TRACE_GUIDE_NORMAL_UAV, 4);
        assert_eq!(PATH_TRACE_GUIDE_ALBEDO_UAV, 5);
        assert_eq!(PATH_TRACE_GUIDE_PRIMARY_UAV, 6);
        assert_eq!(PATH_TRACE_RR_GUIDE_NORMAL_UAV, 7);
        assert_eq!(PATH_TRACE_RR_GUIDE_DIFFUSE_UAV, 8);
        assert_eq!(PATH_TRACE_RR_GUIDE_SPECULAR_UAV, 9);
        assert_eq!(PATH_TRACE_PRIMARY_EMISSION_UAV, 10);
        assert_eq!(PATH_TRACE_MAIN_ATTRIBUTE_DATA, 7);
        assert_eq!(PATH_TRACE_MAIN_ATTRIBUTE_INSTANCES, 8);
        assert_eq!(PATH_TRACE_WATER_ATTRIBUTE_DATA, 9);
        assert_eq!(PATH_TRACE_WATER_ATTRIBUTE_INSTANCES, 10);
        assert_eq!(PATH_TRACE_ATLAS_SRV, 11);
        assert_eq!(PATH_TRACE_SPECULAR_SRV, 12);
        assert_eq!(PATH_TRACE_NORMAL_SRV, 13);
        assert_eq!(PATH_TRACE_EMISSIVE_SRV, 14);
        assert_eq!(PATH_TRACE_ATTRIBUTE_RECORD_STRIDE, 112);
        assert_eq!(PATH_TRACE_ATTRIBUTE_INSTANCE_STRIDE, 16);
        assert_eq!(PATH_TRACE_ATTRIBUTE_COUNT_DWORDS, 4);
        assert_eq!(PATH_TRACE_LABPBR_FLAG_DWORDS, 4);
        assert_eq!(PATH_TRACE_LABPBR_ATLAS_WIDTH, 2048);
        assert_eq!(PATH_TRACE_LABPBR_ATLAS_HEIGHT, 2048);
        assert_eq!(PATH_TRACE_LABPBR_ATLAS_BYTES, 16 * 1024 * 1024);
        assert_eq!(PATH_TRACE_LABPBR_FLAG_SPECULAR, 1);
        assert_eq!(PATH_TRACE_LABPBR_FLAG_NORMAL, 2);
        assert_eq!(PATH_TRACE_LABPBR_FLAG_EMISSIVE, 4);
        assert_eq!(PATH_TRACE_ROOT_WATER_BOUNDS, 5);
        assert_eq!(PATH_TRACE_WATER_BOUNDS_DWORDS, 8);

        // Root parameter 1 is one SRV table t0..t14 covering the TLASes, materials, lights/grid,
        // LabPBR lookup, entity proxies, the two hit-attribute pairs, the block atlas and the
        // two LabPBR sidecar atlases plus the derived emissive atlas.
        match PATH_TRACE_PARAMS[PATH_TRACE_ROOT_SRVS as usize] {
            ParamSpec::Table(ranges) => {
                assert_eq!(ranges.len(), 1);
                assert_eq!(ranges[0].base_register, 0);
                assert_eq!(ranges[0].count, PATH_TRACE_SRV_COUNT);
            }
            _ => panic!("path-trace SRV root parameter must be a descriptor table"),
        }
        // Root parameter 2 is the u0..u10 UAV table, starting at descriptor slot 15.
        match PATH_TRACE_PARAMS[PATH_TRACE_ROOT_UAVS as usize] {
            ParamSpec::Table(ranges) => {
                assert_eq!(ranges.len(), 1);
                assert_eq!(ranges[0].base_register, 0);
                assert_eq!(ranges[0].count, PATH_TRACE_UAV_COUNT);
            }
            _ => panic!("path-trace UAV root parameter must be a descriptor table"),
        }
        assert_eq!(
            PATH_TRACE_UAV_BASE + PATH_TRACE_UAV_COUNT,
            PATH_TRACE_DESCRIPTORS,
            "eleven UAV descriptors (u0..u3 RR signals + u4/u5 NRC guides + u6 primary guide + \
             u7..u9 path-primary RR guides + u10 primary emission) must fill the set \
             exactly after the 15 SRVs"
        );
        // Root parameter 3 carries the main/water attribute instance counts plus the atlas
        // availability/encoding flags as uint4 root constants in b1. The counts are what let the
        // shader fall back without an SRV read when a family has no snapshot and keep its
        // instance-table indexing in bounds otherwise; the atlas flags gate the t11 sample.
        match PATH_TRACE_PARAMS[PATH_TRACE_ROOT_ATTRIBUTE_COUNTS as usize] {
            ParamSpec::Constants { register, count } => {
                assert_eq!(register, 1);
                assert_eq!(count, PATH_TRACE_ATTRIBUTE_COUNT_DWORDS);
            }
            _ => panic!("path-trace attribute counts must be root constants"),
        }
        // Root parameter 4 carries the LabPBR sidecar bound flags as uint4 root constants in b2.
        match PATH_TRACE_PARAMS[PATH_TRACE_ROOT_LABPBR_FLAGS as usize] {
            ParamSpec::Constants { register, count } => {
                assert_eq!(register, 2);
                assert_eq!(count, PATH_TRACE_LABPBR_FLAG_DWORDS);
            }
            _ => panic!("path-trace LabPBR flags must be root constants"),
        }
        // Root parameter 5 carries the conservative water-family AABB as two float4 root
        // constants in b3: min.xyz + availability flag, max.xyz + reserved.
        match PATH_TRACE_PARAMS[PATH_TRACE_ROOT_WATER_BOUNDS as usize] {
            ParamSpec::Constants { register, count } => {
                assert_eq!(register, 3);
                assert_eq!(count, PATH_TRACE_WATER_BOUNDS_DWORDS);
            }
            _ => panic!("path-trace water bounds must be root constants"),
        }
        assert_eq!(PATH_TRACE_PARAMS.len(), 6);
    }

    #[test]
    fn path_guide_textures_are_reused_only_at_the_same_render_size() {
        assert_eq!(
            path_guide_texture_action(None, 2560, 1440),
            PathGuideTextureAction::Create,
            "the first dispatch allocates the pair"
        );
        assert_eq!(
            path_guide_texture_action(Some((2560, 1440)), 2560, 1440),
            PathGuideTextureAction::Reuse,
            "a same-size frame must not recreate the persistent guide textures"
        );
        for size in [(1920, 1080), (1280, 720), (3840, 2160)] {
            assert_eq!(
                path_guide_texture_action(Some((2560, 1440)), size.0, size.1),
                PathGuideTextureAction::Create,
                "a render-size change must recreate the pair at the new size"
            );
        }
    }

    #[test]
    fn material_upload_ring_rotates_and_waits_only_for_the_reused_slot() {
        let mut ring = MaterialUploadRingState::new();
        assert_eq!(ring.active_slot(), PATH_TRACE_MATERIAL_RING - 1);
        assert!(!ring.has_data());
        assert!(ring.needs_upload(1, 100));
        for slot in 0..PATH_TRACE_MATERIAL_RING {
            assert_eq!(ring.slot_retire_fence(slot), 0);
            assert_eq!(
                ring.slot_capacity_words(slot),
                PATH_TRACE_MATERIAL_HEADER_WORDS
            );
        }

        // First upload: slot 0 has never been used, so there is nothing to wait for.
        let first = ring.plan_upload(0, 100);
        assert_eq!(first.slot, 0);
        assert_eq!(first.wait_fence, 0);
        assert_eq!(first.grow_to_words, Some(100));
        ring.commit_upload(first, 1, 100);
        assert_eq!(ring.active_slot(), 0);
        assert!(ring.has_data());
        assert_eq!(ring.revision(), 1);
        assert_eq!(ring.words(), 100);
        assert_eq!(ring.slot_capacity_words(0), 100);
        assert_eq!(ring.upload_count(), 1);
        assert!(!ring.needs_upload(1, 100));
        assert!(ring.needs_upload(2, 100), "revision changed");
        assert!(ring.needs_upload(1, 101), "packed shape changed");

        // Each rotation waits for the slot's last retire fence, never the newest submission.
        let second = ring.plan_upload(10, 100);
        assert_eq!(second.slot, 1);
        assert_eq!(second.wait_fence, 0);
        assert_eq!(second.grow_to_words, Some(100));
        ring.commit_upload(second, 2, 100);
        assert_eq!(ring.slot_retire_fence(0), 10);
        assert_eq!(
            ring.slot_retire_fence(2),
            0,
            "unpublished slots are never retired"
        );

        let third = ring.plan_upload(20, 100);
        assert_eq!(third.slot, 2);
        assert_eq!(third.wait_fence, 0);
        ring.commit_upload(third, 3, 100);
        assert_eq!(
            ring.slot_retire_fence(0),
            10,
            "slot 0 is not bumped by later uploads"
        );
        assert_eq!(ring.slot_retire_fence(1), 20);

        // Back to slot 0: its fence is 10 (recorded when it was rotated away from), not the
        // current 30, and no growth is needed because the 100-word capacity already fits.
        let fourth = ring.plan_upload(30, 100);
        assert_eq!(fourth.slot, 0);
        assert_eq!(fourth.wait_fence, 10);
        assert_eq!(fourth.grow_to_words, None);
        ring.commit_upload(fourth, 4, 100);
        assert_eq!(ring.active_slot(), 0);
        assert_eq!(
            ring.slot_retire_fence(0),
            10,
            "the active slot is not retired yet"
        );
        assert_eq!(ring.slot_retire_fence(1), 20);
        assert_eq!(ring.slot_retire_fence(2), 30);
        assert_eq!(ring.upload_count(), 4);
    }

    #[test]
    fn material_upload_ring_grows_geometrically_and_never_shrinks() {
        let mut ring = MaterialUploadRingState::new();
        for (fence, slot, required, expected) in [
            (1, 0, 50, 50),
            (2, 1, 60, 60),
            (3, 2, 60, 60),
            (4, 0, 120, 120),
            (5, 1, 200, 200),
            (6, 2, 500, 500),
            (7, 0, 130, 240),
            (8, 1, 200, 200),
        ] {
            let capacity_before = ring.slot_capacity_words(slot);
            let expected_grow = (capacity_before < required)
                .then(|| required.max(capacity_before.max(PATH_TRACE_MATERIAL_HEADER_WORDS) * 2));
            let plan = ring.plan_upload(fence, required);
            assert_eq!(plan.slot, slot);
            assert_eq!(
                plan.grow_to_words, expected_grow,
                "required={required} slot={slot}"
            );
            ring.commit_upload(plan, fence, required);
            assert_eq!(
                ring.slot_capacity_words(slot),
                expected,
                "required={required} slot={slot}"
            );
            assert!(ring.slot_capacity_words(slot) >= required);
        }
        // Equal-to-capacity requests never reallocate.
        let equal = ring.plan_upload(9, ring.slot_capacity_words(2));
        assert_eq!(equal.slot, 2);
        assert_eq!(equal.grow_to_words, None);
    }

    #[test]
    fn material_upload_ring_clear_is_wait_free_and_does_not_retire_slots() {
        let mut ring = MaterialUploadRingState::new();
        let plan = ring.plan_upload(5, 20);
        ring.commit_upload(plan, 9, 20);
        assert_eq!(ring.upload_count(), 1);
        assert!(ring.clear());
        assert!(!ring.has_data());
        assert!(!ring.clear(), "clearing an already empty ring is a no-op");
        assert_eq!(ring.clear_count(), 1);
        assert_eq!(ring.revision(), 0);
        assert_eq!(ring.words(), 0);
        assert_eq!(ring.slot_retire_fence(0), 0, "clear does not touch fences");
        assert!(ring.needs_upload(9, 20), "a cleared ring always re-uploads");
        assert_eq!(ring.upload_count(), 1, "clear is not an upload");

        let again = ring.plan_upload(7, 20);
        assert_eq!(again.slot, 1);
        assert_eq!(again.wait_fence, 0);
        assert_eq!(
            again.grow_to_words,
            Some(24),
            "slot 1 grows from the 12-word header by doubling"
        );
        ring.commit_upload(again, 9, 20);
        assert_eq!(ring.active_slot(), 1);
        assert_eq!(ring.slot_retire_fence(0), 7);
    }

    #[test]
    fn material_upload_ring_plan_without_commit_changes_nothing() {
        let mut ring = MaterialUploadRingState::new();
        let first = ring.plan_upload(3, 40);
        ring.commit_upload(first, 1, 40);
        let before = ring.clone();
        let failed = ring.plan_upload(10, 4_000);
        assert_eq!(failed.slot, 1);
        assert!(failed.grow_to_words.is_some());
        assert_eq!(
            ring, before,
            "a failed upload leaves the active snapshot intact"
        );
        // Retrying the plan after a successful wait/allocation produces the same decision.
        assert_eq!(ring.plan_upload(10, 4_000), failed);
    }

    #[test]
    fn labpbr_specular_alpha_counts_split_emissive_from_sentinel_and_neutral() {
        // Tightly packed RGBA8: R,G,B are the LabPBR material channels; alpha is emissive.
        let pixels = [
            120, 128, 0, 100, // emissive A=100 -> emissive bucket
            120, 128, 0, 0, // neutral fill / no emission
            120, 128, 0, 255, // LabPBR ignore sentinel
            120, 128, 0, 1, // lowest meaningful emissive value
            120, 128, 0, 254, // highest non-sentinel emissive value
        ];
        assert_eq!(labpbr_specular_alpha_counts(&pixels), (1, 3, 1));
        assert_eq!(labpbr_specular_alpha_counts(&[]), (0, 0, 0));
        // A synthetic all-A=100 atlas is entirely emissive; an A=0 atlas is entirely neutral.
        let all100 = vec![120u8, 128, 0, 100].repeat(16);
        assert_eq!(labpbr_specular_alpha_counts(&all100), (0, 16, 0));
        let all0 = vec![120u8, 128, 0, 0].repeat(16);
        assert_eq!(labpbr_specular_alpha_counts(&all0), (16, 0, 0));
    }

    #[test]
    fn labpbr_emissive_atlas_replicates_alpha_into_rgb_and_never_reads_its_own_alpha() {
        // Source `_s` RGBA8: R/G/B are unrelated material channels; alpha is the emissive byte.
        let specular = [
            120, 128, 64, 100, // A=100 -> RGB=(100,100,100), A=255
            10, 20, 30, 0, // A=0 (no emission) -> RGB=(0,0,0), A=255
            200, 229, 1, 255, // A=255 (LabPBR ignore sentinel) -> RGB=(255,255,255), A=255
            0, 230, 65, 1, // lowest meaningful emissive value, verbatim
        ];
        let emissive = labpbr_emissive_atlas_from_specular(&specular);
        assert_eq!(emissive.len(), specular.len());
        assert_eq!(
            &emissive[0..4],
            &[100, 100, 100, 255],
            "the alpha byte drives every sampled RGB channel of the emissive atlas"
        );
        assert_eq!(&emissive[4..8], &[0, 0, 0, 255]);
        assert_eq!(&emissive[8..12], &[255, 255, 255, 255]);
        assert_eq!(&emissive[12..16], &[1, 1, 1, 255]);
        // A synthetic all-A=100 `_s` atlas yields a uniformly emissive atlas whose R channel
        // holds 100/255 regardless of the source R/G/B material bytes.
        let all100 = vec![120u8, 128, 0, 100].repeat(64);
        let derived = labpbr_emissive_atlas_from_specular(&all100);
        assert_eq!(derived.len(), all100.len());
        for texel in derived.chunks_exact(4) {
            assert_eq!(texel, &[100, 100, 100, 255]);
        }
        // A neutral (A=0) atlas stays dark and never inherits the source RGB channels.
        let all0 = vec![120u8, 128, 0, 0].repeat(64);
        let dark = labpbr_emissive_atlas_from_specular(&all0);
        for texel in dark.chunks_exact(4) {
            assert_eq!(texel, &[0, 0, 0, 255]);
        }
        // Degenerate inputs never panic and never fabricate texels.
        assert!(labpbr_emissive_atlas_from_specular(&[]).is_empty());
        assert_eq!(
            labpbr_emissive_atlas_from_specular(&[9, 9, 9]),
            Vec::<u8>::new(),
            "a trailing partial texel is ignored"
        );
    }

    #[test]
    fn labpbr_debug_probe_env_parse_and_flag_packing_are_opt_in() {
        assert_eq!(labpbr_debug_mode(None), PATH_TRACE_LABPBR_DEBUG_NONE);
        for off in ["", "0", "off", "no", "2", "bogus"] {
            assert_eq!(
                labpbr_debug_mode(Some(off)),
                PATH_TRACE_LABPBR_DEBUG_NONE,
                "{off}"
            );
        }
        for rgb in ["1", "rgb", " RGB "] {
            assert_eq!(
                labpbr_debug_mode(Some(rgb)),
                PATH_TRACE_LABPBR_DEBUG_RGB,
                "{rgb}"
            );
        }
        for alpha in ["alpha", "A", " Alpha "] {
            assert_eq!(
                labpbr_debug_mode(Some(alpha)),
                PATH_TRACE_LABPBR_DEBUG_ALPHA,
                "{alpha}"
            );
        }
        for metal in ["metal", "g", "G"] {
            assert_eq!(
                labpbr_debug_mode(Some(metal)),
                PATH_TRACE_LABPBR_DEBUG_METAL,
                "{metal}"
            );
        }
        assert_eq!(labpbr_debug_mode_name(PATH_TRACE_LABPBR_DEBUG_RGB), "rgb");
        assert_eq!(
            labpbr_debug_mode_name(PATH_TRACE_LABPBR_DEBUG_ALPHA),
            "alpha"
        );
        assert_eq!(
            labpbr_debug_mode_name(PATH_TRACE_LABPBR_DEBUG_METAL),
            "metal"
        );
        assert_eq!(labpbr_debug_mode_name(99), "off");
        // Off leaves the bound bits untouched; a mode occupies only bits 8..15.
        assert_eq!(labpbr_flags_with_debug(3, 0), 3);
        assert_eq!(labpbr_flags_with_debug(3, 1), 3 | (1 << 8));
        assert_eq!(labpbr_flags_with_debug(1, 2), 1 | (2 << 8));
        assert_eq!(labpbr_flags_with_debug(3, 3), 3 | (3 << 8));
        assert_eq!(
            labpbr_flags_with_debug(3, 0x1FF),
            3 | (0xFF << 8),
            "mode is bounded to its byte"
        );
    }
}
