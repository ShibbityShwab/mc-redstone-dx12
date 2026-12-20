//! RTPSO/SBT layout constants and the pure builders the DXR smoke path needs (W4.0).
//!
//! Everything here is CPU-only: names, sizes, the global root-signature plan, the two-triangle
//! scene, the shader-table image and the TLAS instance bitfields. The device calls live in
//! [`super::gpu`]; keeping the layout types separate is what makes the 64-byte SBT-start hazard
//! (`AGENTS.md` §6, `id=1161`) and the descriptor-identity contract testable without a GPU.
//!
//! # SBT contract
//!
//! DXR requires each table's **start** address to be 64-byte aligned; the record stride only has
//! to be a multiple of 32 B. The frozen oracle padded every record to 64 B
//! (`native/src/dx12_rt_scene.cpp:71`) and the shipped bug that this prevents is a miss table at
//! `base + 32` (`ERROR 1161`, 5 658 times per session). The W2 contract types
//! (`ShaderTableLayout::pack`) already encode the alignment; the smoke uses a 64 B stride so the
//! compact `+0 / +64 / +128` layout is also the minimum spanning layout.

use redstone_gpu::contracts::{
    ContractError, SBT_SHADER_IDENTIFIER_BYTES, SbtAddress, SbtRecordStride, ShaderTableLayout,
};
use redstone_gpu::pipeline::{ComputeRootPlan, PipelineError};

/// The RTPSO export names, in the oracle's library-export order
/// (`native/src/dx12_raytracing.cpp:301-305`).
pub const EXPORTS: [&str; 3] = [RAYGEN, CLOSEST_HIT, MISS];

/// The exports the ray-tracing shader config is associated with, hit group included
/// (`native/src/dx12_raytracing.cpp:323`).
pub const ASSOCIATED_EXPORTS: [&str; 4] = [RAYGEN, CLOSEST_HIT, MISS, HIT_GROUP];

/// Ray-generation export.
pub const RAYGEN: &str = "RayGen";
/// Closest-hit export (the hit group's `ClosestHitShaderImport`).
pub const CLOSEST_HIT: &str = "ClosestHit";
/// Miss export.
pub const MISS: &str = "Miss";
/// Hit-group export (`D3D12_HIT_GROUP_TYPE_TRIANGLES`).
pub const HIT_GROUP: &str = "HitGroup";

/// Cutout AnyHit export (P-020d): alpha-tests a CUTOUT terrain hit against the block atlas.
pub const CUTOUT_ANY_HIT: &str = "CutoutAnyHit";

/// Cutout hit-group export (`D3D12_HIT_GROUP_TYPE_TRIANGLES`): uses `CutoutAnyHit` + `ClosestHit`.
pub const CUTOUT_HIT_GROUP: &str = "CutoutHitGroup";

/// Hit-group records in the path-trace SBT: opaque group at contribution 0, cutout group at 1.
pub const PATH_TRACE_HIT_GROUP_RECORDS: u32 = 2;

/// `Payload` bytes: `{ uint code; uint instance; }`.
pub const PAYLOAD_BYTES: u32 = 8;

/// `BuiltInTriangleIntersectionAttributes` bytes: `float2` barycentrics.
pub const ATTRIBUTE_BYTES: u32 = 8;

/// `D3D12_RAYTRACING_PIPELINE_CONFIG::MaxTraceRecursionDepth`.
///
/// One level: the raygeneration shader casts the only ray. A closest-hit shader that casts
/// secondary rays would need a deeper value; the smoke deliberately does not.
pub const MAX_TRACE_RECURSION: u32 = 1;

/// One record in each of the raygen, miss and hit-group tables.
pub const RECORDS_PER_TABLE: u32 = 3;

/// Record stride of the smoke SBT: the oracle's `kSbtRecordStride` (`dx12_rt_scene.cpp:71`).
pub const SMOKE_SBT_STRIDE: u32 = 64;

/// Bytes of the SBT upload image: three 64-byte records.
pub const SBT_BYTES: u64 = SMOKE_SBT_STRIDE as u64 * RECORDS_PER_TABLE as u64;

/// [`SBT_BYTES`] as a `usize` for the fixed-size upload image.
pub const SBT_BYTES_USIZE: usize = SBT_BYTES as usize;

/// Bytes of one unpadded shader identifier (`D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES`).
pub const IDENTIFIER_BYTES: usize = SBT_SHADER_IDENTIFIER_BYTES as usize;

/// Descriptor-heap slot holding the TLAS SRV (`t0`).
pub const HEAP_SLOT_TLAS: u32 = 0;

/// Descriptor-heap slot holding the output buffer UAV (`u0`).
pub const HEAP_SLOT_OUTPUT: u32 = 1;

/// Slots the smoke's private shader-visible heap has.
pub const HEAP_SLOTS: u32 = 2;

/// Root parameter index of the merged SRV/UAV descriptor table.
///
/// The W2 [`ComputeRootPlan`] merges the SRV range and the UAV range into one table with the UAV
/// range starting at table offset `srv_count` (`pipeline.rs:1538-1559`), so binding the table at
/// [`HEAP_SLOT_TLAS`] resolves `t0` to slot 0 and `u0` to slot 1. The frozen oracle used two
/// separate tables; a global root signature has no such requirement, and one table means one
/// `SetComputeRootDescriptorTable` call cannot be half-applied.
pub const DESCRIPTOR_TABLE_PARAMETER: u32 = 0;

/// Build the smoke's global root-signature plan: one `t0` SRV + one `u0` UAV, no constants.
///
/// `D3D12SerializeRootSignature` does not distinguish a "global" signature from a compute one,
/// and `RootSignature::create_compute` is the W2 path that serialises with
/// `D3D12_ROOT_SIGNATURE_FLAG_NONE` — exactly the flag the oracle uses for the RT signatures
/// (`native/src/dx12_raytracing.cpp:278`).
pub fn root_plan() -> Result<ComputeRootPlan, PipelineError> {
    ComputeRootPlan::new(1, 1, 0)
}

/// The two triangles of the smoke quad, as `float3` positions (stride 12).
///
/// The quad spans `x ∈ [-16, 16]`, `y ∈ [-16, 0]` in the `z = 0` plane. Winding is irrelevant:
/// the TLAS instance sets `D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE` (the oracle's
/// choice for Minecraft terrain too, `dx12_rt_scene.cpp:1707`), because the CPU-side hit model
/// must not depend on the DXR front-face convention.
pub fn quad_vertices() -> [[f32; 3]; 6] {
    let l = super::QUAD_HALF_EXTENT;
    [
        [-l, 0.0, 0.0],
        [l, 0.0, 0.0],
        [l, -l, 0.0],
        [-l, 0.0, 0.0],
        [l, -l, 0.0],
        [-l, -l, 0.0],
    ]
}

/// Row-major 3x4 identity transform of the smoke TLAS instance.
pub const IDENTITY_TRANSFORM: [f32; 12] = [
    1.0, 0.0, 0.0, 0.0, // row 0
    0.0, 1.0, 0.0, 0.0, // row 1
    0.0, 0.0, 1.0, 0.0, // row 2
];

/// Pack `D3D12_RAYTRACING_INSTANCE_DESC`'s two 32-bit bitfield words.
///
/// The `windows` bindings expose the C bitfields as `_bitfield1`/`_bitfield2`, so the packing is
/// explicit: `InstanceID:24 | InstanceMask:8`, then
/// `InstanceContributionToHitGroupIndex:24 | Flags:8`.
pub const fn instance_desc_words(
    instance_id: u32,
    instance_mask: u8,
    contribution_to_hit_group: u32,
    flags: u32,
) -> (u32, u32) {
    let word1 = (instance_id & 0x00FF_FFFF) | ((instance_mask as u32) << 24);
    let word2 = (contribution_to_hit_group & 0x00FF_FFFF) | ((flags & 0xFF) << 24);
    (word1, word2)
}

/// `D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE` (`0x2`).
pub const INSTANCE_FLAG_CULL_DISABLE: u32 = 2;

/// The smoke instance's bitfield words: instance id 0, mask 0xFF, hit-group 0, cull disabled.
pub const SMOKE_INSTANCE_WORDS: (u32, u32) =
    instance_desc_words(0, 0xFF, 0, INSTANCE_FLAG_CULL_DISABLE);

/// The packed shader-table upload image plus the layout the dispatch descriptor uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SbtPlan {
    /// Validated `(raygen, miss, hit-group)` table layout at the buffer's GPU virtual address.
    pub layout: ShaderTableLayout,
    /// The upload bytes: zero-padded 64-byte records, identifier in the first 32 bytes.
    pub image: Vec<u8>,
}

impl SbtPlan {
    /// Lay out and fill the three tables at `base`.
    ///
    /// `base` is the upload buffer's `GetGPUVirtualAddress`; it must be 64-byte aligned or the
    /// W2 [`SbtAddress`] contract rejects it before a dispatch can raise `ERROR 1161`.
    pub fn build(
        base: u64,
        identifiers: [[u8; IDENTIFIER_BYTES]; 3],
    ) -> Result<Self, ContractError> {
        Self::build_hit_groups(base, &identifiers)
    }

    /// Lay out and fill the three tables with a variable number of hit-group records.
    ///
    /// `identifiers[0]` is the raygen, `identifiers[1]` the miss, and `identifiers[2..]` are the
    /// hit groups in `InstanceContributionToHitGroupIndex` order. Every hit group is one
    /// 64-byte record; its start stays 64-byte aligned because the previous table is padded to
    /// the same boundary.
    pub fn build_hit_groups(
        base: u64,
        identifiers: &[[u8; IDENTIFIER_BYTES]],
    ) -> Result<Self, ContractError> {
        assert!(
            identifiers.len() >= 3,
            "an SBT needs a raygen, a miss and at least one hit group"
        );
        let hit_group_records =
            u32::try_from(identifiers.len() - 2).expect("SBT hit-group record count fits in u32");
        let layout = ShaderTableLayout::pack(
            SbtAddress::try_new(base)?,
            SbtRecordStride::try_new(SMOKE_SBT_STRIDE)?,
            1,
            1,
            hit_group_records,
        )?;
        let total_bytes = SMOKE_SBT_STRIDE as usize * identifiers.len();
        let mut image = vec![0u8; total_bytes];
        let raygen_offset = (layout.raygen().start().get() - base) as usize;
        image[raygen_offset..raygen_offset + IDENTIFIER_BYTES].copy_from_slice(&identifiers[0]);
        let miss_offset = (layout.miss().start().get() - base) as usize;
        image[miss_offset..miss_offset + IDENTIFIER_BYTES].copy_from_slice(&identifiers[1]);
        for (index, identifier) in identifiers[2..].iter().enumerate() {
            let address = layout
                .hit_group()
                .record_address(index as u32)
                .expect("hit-group record index is within the packed table");
            let offset = (address - base) as usize;
            image[offset..offset + IDENTIFIER_BYTES].copy_from_slice(identifier);
        }
        Ok(Self { layout, image })
    }

    /// Bytes in the SBT upload image for `hit_group_records` hit-group records.
    pub const fn bytes_for_hit_groups(hit_group_records: u32) -> u64 {
        SMOKE_SBT_STRIDE as u64 * (2 + hit_group_records as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redstone_gpu::contracts::SBT_TABLE_START_ALIGNMENT;

    fn identifiers() -> [[u8; IDENTIFIER_BYTES]; 3] {
        // Three distinct sentinel identifiers so the image offsets are provable.
        [
            [0x11; IDENTIFIER_BYTES],
            [0x22; IDENTIFIER_BYTES],
            [0x33; IDENTIFIER_BYTES],
        ]
    }

    #[test]
    fn the_sbt_is_three_64_byte_records_with_aligned_starts() {
        let base = 0x1_0000_0000;
        let plan = SbtPlan::build(base, identifiers()).expect("layout");
        assert_eq!(SBT_BYTES, 192);
        assert_eq!(plan.image.len(), 192);
        // The raygen record starts at the base; miss and hit-group at +64 / +128.
        assert_eq!(plan.layout.raygen().start().get() - base, 0);
        assert_eq!(plan.layout.miss().start().get() - base, 64);
        assert_eq!(plan.layout.hit_group().start().get() - base, 128);
        for table in [
            plan.layout.raygen(),
            plan.layout.miss(),
            plan.layout.hit_group(),
        ] {
            assert_eq!(table.start().get() % SBT_TABLE_START_ALIGNMENT, 0);
            assert_eq!(table.record_stride().get(), SMOKE_SBT_STRIDE);
            assert_eq!(table.record_count(), 1);
            assert_eq!(table.size_in_bytes(), u64::from(SMOKE_SBT_STRIDE));
        }
        // The identifiers sit at the head of each record, the 32-byte tail is zero.
        let assert_region = |range: std::ops::Range<usize>, value: u8| {
            assert!(
                plan.image[range.clone()].iter().all(|byte| *byte == value),
                "bytes {range:?} should all be {value:#04X}"
            );
        };
        assert_region(0..32, 0x11);
        assert_region(32..64, 0x00);
        assert_region(64..96, 0x22);
        assert_region(96..128, 0x00);
        assert_region(128..160, 0x33);
        assert_region(160..192, 0x00);
    }

    #[test]
    fn the_path_trace_sbt_has_opaque_and_cutout_hit_group_records() {
        let base = 0x1_0000_0000;
        let identifiers = [
            [0x11; IDENTIFIER_BYTES],
            [0x22; IDENTIFIER_BYTES],
            [0x33; IDENTIFIER_BYTES],
            [0x44; IDENTIFIER_BYTES],
        ];
        let plan = SbtPlan::build_hit_groups(base, &identifiers).expect("layout");
        assert_eq!(PATH_TRACE_HIT_GROUP_RECORDS, 2);
        assert_eq!(
            SbtPlan::bytes_for_hit_groups(PATH_TRACE_HIT_GROUP_RECORDS),
            256
        );
        assert_eq!(plan.image.len(), 256);
        assert_eq!(plan.layout.raygen().start().get() - base, 0);
        assert_eq!(plan.layout.miss().start().get() - base, 64);
        assert_eq!(plan.layout.hit_group().start().get() - base, 128);
        assert_eq!(plan.layout.hit_group().record_count(), 2);
        assert_eq!(plan.layout.hit_group().size_in_bytes(), 128);
        for table in [
            plan.layout.raygen(),
            plan.layout.miss(),
            plan.layout.hit_group(),
        ] {
            assert_eq!(table.start().get() % SBT_TABLE_START_ALIGNMENT, 0);
            assert_eq!(table.record_stride().get(), SMOKE_SBT_STRIDE);
        }
        // Contribution 0 (opaque) is at +128, contribution 1 (cutout) is at +192.
        assert_eq!(plan.image[128..160], [0x33; 32]);
        assert_eq!(plan.image[160..192], [0x00; 32]);
        assert_eq!(plan.image[192..224], [0x44; 32]);
        assert_eq!(plan.image[224..256], [0x00; 32]);
    }

    #[test]
    fn the_cutout_exports_are_named_for_the_path_trace_state_object() {
        assert_eq!(CUTOUT_ANY_HIT, "CutoutAnyHit");
        assert_eq!(CUTOUT_HIT_GROUP, "CutoutHitGroup");
        assert_ne!(CUTOUT_HIT_GROUP, HIT_GROUP);
        assert_ne!(CUTOUT_ANY_HIT, CLOSEST_HIT);
    }

    #[test]
    fn a_misaligned_sbt_base_is_rejected_not_dispatched() {
        let error = SbtPlan::build(0x1_0000_0020, identifiers()).expect_err("misaligned base");
        assert!(matches!(error, ContractError::MisalignedSbtAddress { .. }));
    }

    #[test]
    fn a_32_byte_stride_still_produces_64_byte_aligned_starts() {
        // The contract's whole point: a 32-byte stride is legal because `pack` aligns each *start*
        // to 64 B. This proves the W2 helper (not the smoke's 64-byte choice) is what makes it
        // safe, so a future pipeline may use the compact stride deliberately.
        let base = 0x2_0000_0000;
        let layout = ShaderTableLayout::pack(
            SbtAddress::try_new(base).expect("base"),
            SbtRecordStride::try_new(32).expect("stride"),
            1,
            1,
            1,
        )
        .expect("layout");
        assert_eq!(layout.raygen().start().get(), base);
        assert_eq!(layout.miss().start().get(), base + 64);
        assert_eq!(layout.hit_group().start().get(), base + 128);
    }

    #[test]
    fn the_root_plan_has_one_table_with_t0_then_u0() {
        let plan = root_plan().expect("plan");
        assert_eq!(plan.srv_count(), 1);
        assert_eq!(plan.uav_count(), 1);
        assert_eq!(plan.const_count(), 0);
        assert_eq!(plan.descriptors_per_slot(), 2);
        let layout = plan.layout();
        // One merged descriptor table at root parameter 0; the UAV range starts at table slot 1.
        assert_eq!(layout.srv_table, Some(DESCRIPTOR_TABLE_PARAMETER));
        assert_eq!(layout.uav_table, None);
        assert_eq!(layout.cbv_count, 0);
        assert_eq!(layout.root_constants, None);
        assert_eq!(HEAP_SLOTS, 2);
        assert_eq!(HEAP_SLOT_TLAS, 0);
        assert_eq!(HEAP_SLOT_OUTPUT, 1);
    }

    #[test]
    fn the_instance_bitfields_match_the_d3d12_layout() {
        let (word1, word2) = SMOKE_INSTANCE_WORDS;
        assert_eq!(word1 & 0x00FF_FFFF, 0);
        assert_eq!(word1 >> 24, 0xFF);
        assert_eq!(word2 & 0x00FF_FFFF, 0);
        assert_eq!(word2 >> 24, INSTANCE_FLAG_CULL_DISABLE);
        // A non-zero id/contribution must not bleed into the neighbouring fields.
        let (word1, word2) = instance_desc_words(0xAB_CDEF, 0x7F, 0x12_3456, 0x2);
        assert_eq!(word1 & 0x00FF_FFFF, 0xAB_CDEF);
        assert_eq!(word1 >> 24, 0x7F);
        assert_eq!(word2 & 0x00FF_FFFF, 0x12_3456);
        assert_eq!(word2 >> 24, 0x02);
    }

    #[test]
    fn the_payload_and_attribute_sizes_are_the_shader_struct_sizes() {
        assert_eq!(PAYLOAD_BYTES, 2 * 4, "two u32 payload fields");
        assert_eq!(ATTRIBUTE_BYTES, 2 * 4, "float2 barycentrics");
        assert_eq!(MAX_TRACE_RECURSION, 1);
    }

    #[test]
    fn the_export_names_are_the_oracle_names() {
        assert_eq!(EXPORTS, ["RayGen", "ClosestHit", "Miss"]);
        assert_eq!(
            ASSOCIATED_EXPORTS,
            ["RayGen", "ClosestHit", "Miss", "HitGroup"]
        );
    }
}
