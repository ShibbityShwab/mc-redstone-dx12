//! W4.2 `rtpso`: the authored sun-cone mask pipeline, its global root signature and provenance.
//!
//! The oracle builds three **independent** RTPSOs so `rt_lighting=0`/`rtx_reflections=0` keep the
//! legacy mask command stream byte-identical (`PORTING-MANIFEST-rt.md` §2C). This module owns the
//! first one: the sun-cone mask.
//!
//! # Root signature (oracle `dx12_rt_scene.cpp:620-668`)
//!
//! ```text
//! b0 : root CBV                 (ShaderPackUniforms; 336-byte prefix is what the mask reads)
//! t0 : SRV descriptor table     (scene depth, Texture2D<float>)
//! t1 : SRV descriptor table     (the TLAS; `RaytracingAccelerationStructure`)
//! u0 : UAV descriptor table     (RGBA16F visibility mask)
//! ```
//!
//! The oracle uses four root parameters with one range each. The W2 `RootSignaturePlan` merges the
//! two SRVs into one table and adds static samplers the mask does not use, so the port serialises
//! the oracle's four-parameter layout directly. This is the documented "no global-root-signature
//! builder in W2" gap (`RT.md` §10).
//!
//! # Shader source and define-set key
//!
//! The DXIL comes from `redstone-shaders`' build-time artifact when the request matches the
//! shipped profile (`spp=4`, `angle=0.2670°`, dynamic pattern). Any other `rt_samples` /
//! `rt_sun_angle` value misses the artifact table and is compiled in-process by
//! [`DxcRuntime`] with the same `-D` set — the diagnostic/live-tuning fallback. Both paths log
//! their provenance (compiler version, source SHA-256 prefix) in the `RTPSO ready` line.
//!
//! # Resource lifetime
//!
//! The pipeline owns its SBT (UPLOAD, 192 B), descriptor heap (3 sets × 3 descriptors, rotated by
//! the command context's ring slot so a rewrite cannot land under an in-flight dispatch) and state
//! object. Rebuilding for a live `rt_sun_angle`/`rt_samples` change retires the old pipeline; the
//! caller keeps it alive for [`RETIRE_DEPTH`] frames (the oracle's `gRetiredPipelines` ring).

#![allow(unsafe_code)] // DXR-only COM calls; every `unsafe` block carries a SAFETY note.

use redstone_diag::evidence;
use redstone_gpu::Device;
use redstone_gpu::contracts::BufferDescription;
use redstone_gpu::heap::{DescriptorHeap, DescriptorHeapType, HeapSlot};
use redstone_gpu::resource::{Buffer, BufferUsage, MapAccess};
use redstone_shaders::{ShaderId, SunConeDefines};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::{
    D3D_ROOT_SIGNATURE_VERSION_1_0, D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
    D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_ROOT_DESCRIPTOR, D3D12_ROOT_DESCRIPTOR_TABLE,
    D3D12_ROOT_PARAMETER, D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_CBV,
    D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
    D3D12_ROOT_SIGNATURE_FLAG_NONE, D3D12_SHADER_VISIBILITY_ALL, D3D12SerializeRootSignature,
    ID3D12RootSignature, ID3D12StateObject, ID3D12StateObjectProperties,
};
use windows::core::Interface;

use crate::dxr::gpu::{create_state_object, shader_identifier};
use crate::dxr::rtpso::{self, SbtPlan};
use crate::dxr::{DxcRuntime, DxrError, TARGET_PROFILE};

/// Descriptor sets in the mask heap (one per in-flight uniform-ring frame).
pub const HEAP_SETS: u32 = redstone_shaders::UNIFORM_FRAMES;

/// Descriptors per set: t0 depth, t1 TLAS, u0 output.
pub const DESCRIPTORS_PER_SET: u32 = 3;

/// Descriptors in the mask heap.
pub const HEAP_DESCRIPTORS: u32 = HEAP_SETS * DESCRIPTORS_PER_SET;

/// Old pipelines kept alive after a live recompile (the oracle's ring depth).
pub const RETIRE_DEPTH: usize = 8;

/// The authored mask's payload (`struct ShadowPayload { float visible; }`).
pub const MASK_PAYLOAD_BYTES: u32 = 4;

/// `BuiltInTriangleIntersectionAttributes` (two floats).
pub const MASK_ATTRIBUTE_BYTES: u32 = 8;

/// Root parameter indices, in the oracle's declaration order.
pub const ROOT_UNIFORMS: u32 = 0;
/// `t0` descriptor table.
pub const ROOT_DEPTH: u32 = 1;
/// `t1` descriptor table.
pub const ROOT_TLAS: u32 = 2;
/// `u0` descriptor table.
pub const ROOT_OUTPUT: u32 = 3;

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
    /// Provenance for the evidence line (`build-time dxc … sha256:…` / `runtime dxc …`).
    pub note: String,
    /// Source SHA-256 (hex) from the catalog.
    pub source_sha256: String,
}

/// Load a catalogued RT library: the build-time artifact when one matches `sun_cone`, else the
/// runtime DXC compile with the same define set.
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
    let defines: Vec<String> = sun_cone
        .map(|key| key.define_arguments())
        .unwrap_or_default();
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

/// The mask's global root signature (`b0` CBV, `t0`/`t1`/`u0` tables, no samplers).
#[derive(Debug)]
pub struct MaskRootSignature {
    raw: ID3D12RootSignature,
}

impl MaskRootSignature {
    /// Serialise and create the oracle's four-parameter signature.
    pub fn create(device: &Device) -> Result<Self, DxrError> {
        let ranges = [
            descriptor_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0),
            descriptor_range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 1),
            descriptor_range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0),
        ];
        let parameters = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Descriptor: D3D12_ROOT_DESCRIPTOR {
                        ShaderRegister: 0,
                        RegisterSpace: 0,
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
            table_parameter(&ranges[0]),
            table_parameter(&ranges[1]),
            table_parameter(&ranges[2]),
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let mut blob: Option<ID3DBlob> = None;
        let mut error_blob: Option<ID3DBlob> = None;
        // SAFETY: `desc` and every array it points at outlive the call; both out blobs are owned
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
        // SAFETY: `bytes` is a valid serialised root signature and the device is live.
        // SAFETY: `raw_device()` is the live `ID3D12Device`.
        let raw =
            unsafe { device.raw_device().CreateRootSignature(0, bytes) }.map_err(|error| {
                DxrError::MaskRootSignatureCreate {
                    hr: error.code().0 as u32,
                }
            })?;
        Ok(Self { raw })
    }

    /// The raw signature for `SetComputeRootSignature`.
    pub fn raw(&self) -> &ID3D12RootSignature {
        &self.raw
    }
}

fn descriptor_range(
    kind: windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_RANGE_TYPE,
    register: u32,
) -> D3D12_DESCRIPTOR_RANGE {
    D3D12_DESCRIPTOR_RANGE {
        RangeType: kind,
        NumDescriptors: 1,
        BaseShaderRegister: register,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }
}

fn table_parameter(range: &D3D12_DESCRIPTOR_RANGE) -> D3D12_ROOT_PARAMETER {
    D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                NumDescriptorRanges: 1,
                pDescriptorRanges: range,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

/// The oracle's serialiser error blob text, prefixed with a newline.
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

/// The authored sun-cone mask pipeline: state object, SBT, descriptors and provenance.
pub struct MaskPipeline {
    config: SunConeConfig,
    root: MaskRootSignature,
    state: ID3D12StateObject,
    sbt: Buffer,
    sbt_layout: SbtPlan,
    heap: DescriptorHeap,
    provenance: String,
    source_sha256: String,
    dxil_bytes: usize,
}

impl std::fmt::Debug for MaskPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MaskPipeline")
            .field("config", &self.config)
            .field("dxil_bytes", &self.dxil_bytes)
            .field("provenance", &self.provenance)
            .finish_non_exhaustive()
    }
}

impl MaskPipeline {
    /// Resolve the shader, create the root signature/RTPSO/SBT/heap, and log the ready line.
    ///
    /// The ready line keeps the oracle's field order and adds the source hash + heap size:
    /// `rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg DXIL=… B payload=4 B
    /// rootSig=b0/t0/t1/u0 note=… sha256:… heap=9`.
    pub fn create(device: &Device, config: SunConeConfig) -> Result<Self, DxrError> {
        let resolved = resolve(ShaderId::RtSunConeShadow, Some(config.defines()))?;
        Self::create_resolved(device, config, resolved)
    }

    /// Create the root signature/RTPSO/SBT/heap from already-resolved DXIL.
    fn create_resolved(
        device: &Device,
        config: SunConeConfig,
        resolved: ResolvedShader,
    ) -> Result<Self, DxrError> {
        let device5 = device.device5().ok_or(DxrError::Unavailable {
            tier: device.caps().raytracing_tier,
            device5: device.caps().device5,
        })?;
        let root = MaskRootSignature::create(device)?;
        let state = create_state_object(
            device5,
            &resolved.dxil,
            root.raw(),
            MASK_PAYLOAD_BYTES,
            MASK_ATTRIBUTE_BYTES,
        )?;
        let properties: ID3D12StateObjectProperties = state.cast().map_err(|error| {
            redstone_gpu::GpuError::hresult("cast ID3D12StateObjectProperties", &error)
        })?;
        let identifiers = [
            shader_identifier(&properties, rtpso::RAYGEN)?,
            shader_identifier(&properties, rtpso::MISS)?,
            shader_identifier(&properties, rtpso::HIT_GROUP)?,
        ];
        let mut sbt = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(1, rtpso::SBT_BYTES)?,
        )?;
        let sbt_layout = SbtPlan::build(sbt.gpu_virtual_address(), identifiers)?;
        {
            let mut mapped = sbt.map(MapAccess::Write, 0, rtpso::SBT_BYTES)?;
            mapped.as_mut_slice().copy_from_slice(&sbt_layout.image);
        }
        sbt.unmap();
        let heap = DescriptorHeap::create(
            device,
            DescriptorHeapType::CbvSrvUav,
            HEAP_DESCRIPTORS,
            true,
        )?;
        evidence(format!(
            "rt-shadow RTPSO ready: shader=authored-hlsl spp={} sunAngle={}deg DXIL={} B \
             payload={} B rootSig=b0/t0/t1/u0 note={} heap={}",
            config.samples,
            config.angle_text(),
            resolved.dxil.len(),
            MASK_PAYLOAD_BYTES,
            resolved.note,
            HEAP_DESCRIPTORS
        ));
        Ok(Self {
            config,
            root,
            state,
            sbt,
            sbt_layout,
            heap,
            provenance: resolved.note,
            source_sha256: resolved.source_sha256,
            dxil_bytes: resolved.dxil.len(),
        })
    }

    /// The config this pipeline was compiled for.
    pub const fn config(&self) -> SunConeConfig {
        self.config
    }

    /// Compiler/source provenance for status lines.
    pub fn provenance(&self) -> &str {
        &self.provenance
    }

    /// The source SHA-256 the pipeline was built from.
    pub fn source_sha256(&self) -> &str {
        &self.source_sha256
    }

    /// DXIL container size.
    pub const fn dxil_bytes(&self) -> usize {
        self.dxil_bytes
    }

    /// The state object for `SetPipelineState1`.
    pub fn state(&self) -> &ID3D12StateObject {
        &self.state
    }

    /// The global root signature for `SetComputeRootSignature`.
    pub fn root(&self) -> &ID3D12RootSignature {
        self.root.raw()
    }

    /// The SBT's GPU address (64-byte-aligned; the buffer is 192 B).
    pub fn sbt_address(&self) -> u64 {
        self.sbt.gpu_virtual_address()
    }

    /// The three one-record tables.
    pub const fn sbt_layout(&self) -> &SbtPlan {
        &self.sbt_layout
    }

    /// The descriptor heap (3 sets × 3 descriptors).
    pub const fn heap(&self) -> &DescriptorHeap {
        &self.heap
    }

    /// Which descriptor set the current command-context ring slot uses.
    pub fn descriptor_set(context: &redstone_gpu::cmd::CommandContext) -> u32 {
        (context.current_slot() as u32) % HEAP_SETS
    }

    /// The heap slot of `descriptor` (0 depth, 1 TLAS, 2 output) in `set`.
    pub fn heap_slot(set: u32, descriptor: u32) -> HeapSlot {
        HeapSlot::new(set % HEAP_SETS * DESCRIPTORS_PER_SET + descriptor % DESCRIPTORS_PER_SET)
    }
}

/// Helper so the module's `windows` import stays the single source of the range type.
pub type DescriptorRangeType = windows::Win32::Graphics::Direct3D12::D3D12_DESCRIPTOR_RANGE_TYPE;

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
    fn the_descriptor_ring_covers_three_frames_without_overlap() {
        assert_eq!(HEAP_SETS, 3);
        assert_eq!(DESCRIPTORS_PER_SET, 3);
        assert_eq!(HEAP_DESCRIPTORS, 9);
        let mut slots = Vec::new();
        for set in 0..HEAP_SETS {
            for descriptor in 0..DESCRIPTORS_PER_SET {
                slots.push(MaskPipeline::heap_slot(set, descriptor).index());
            }
        }
        slots.sort_unstable();
        assert_eq!(slots, (0..9).collect::<Vec<_>>());
        // A fourth frame wraps onto the first set, exactly like the oracle's 3-slot ring.
        assert_eq!(MaskPipeline::heap_slot(3, 0).index(), 0);
    }

    #[test]
    fn the_root_parameter_order_is_the_oracle_contract() {
        assert_eq!(ROOT_UNIFORMS, 0);
        assert_eq!(ROOT_DEPTH, 1);
        assert_eq!(ROOT_TLAS, 2);
        assert_eq!(ROOT_OUTPUT, 3);
        assert_eq!(RETIRE_DEPTH, 8);
    }
}
