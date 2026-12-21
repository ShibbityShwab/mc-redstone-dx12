//! The GPU half of the W4.1 RT scene: BLAS/TLAS builds, 4-slot rotation, retire tickets.
//!
//! Ported from the frozen oracle's `accel` unit (`native/src/dx12_rt_scene.cpp:1390-1910`):
//!
//! * **One BLAS per `(section, layer)`**, at most [`BLAS_BUILDS_PER_FRAME`] per frame so a world
//!   load spreads across frames instead of stalling one.
//! * **TLAS rotates over [`TLAS_SLOTS`] slots.** The slot chosen is `active + 1 mod 4`, and its
//!   instance buffer + TLAS + scratch are the ones rewritten; four slots is one more than any
//!   in-flight frame can reference, so a rebuild never overwrites a TLAS a recorded `DispatchRays`
//!   is still traversing. The **water TLAS** is a second, independent 4-slot family and excludes
//!   layer 2 from the main TLAS so water never occludes sun/radiance.
//! * **Retire tickets** gate geometry/scratch release on all three of: `frames_left == 0`, the
//!   queue fence passed the value observed when the resource was retired, and a *newer* TLAS
//!   serial exists. The C++ bug this encodes is CASE-0003: freeing a BLAS that an in-flight
//!   `DispatchRays` still traversed (via the stale TLAS) produced a DRED fault.
//! * BLAS failures are per-section and non-fatal; a TLAS failure keeps the previous slot active,
//!   keeps the scene dirty, counts `tlasFail` and returns an error so Java skips this frame's
//!   dispatch (`dx12_rt_scene.cpp:1862-1880`).
//!
//! Recording stays on the W2 [`CommandContext`] and the DXR-only calls run inside
//! [`ForeignDispatch`]. AS buffers are W2 [`Buffer`]s with
//! [`BufferUsage::RAYTRACING_ACCELERATION`] (created in the AS state, never transitioned); scratch
//! is a `COMMON` UAV buffer. The end-of-list `COMMON` restore never sees an AS buffer because the
//! tracker is not told about it.
//!
//! # Framework lines (the harness greps these; keep the format)
//!
//! ```text
//! rt-shadow BLAS/TLAS built: sections=N built=N tris=N tlasSlot=N instances=N
//! rt-shadow scene: sections=N built=N tris=N tlasSlot=N tlasFail=0
//! rt-shadow scene: no TLAS yet (sections=N, tlasFail=0, waiting for chunk geometry)
//! [rt-water] TLAS rebuild: sections=N tris=N instances=N slot=N z=[lo..hi]
//! ```

#![allow(unsafe_code)] // DXR-only buffer builds + barriers on the open list.

use std::collections::HashMap;
use std::sync::Arc;

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::Device;
use redstone_gpu::cmd::{CommandContext, ForeignDispatch};
use redstone_gpu::contracts::{AS_BYTE_ALIGNMENT, BufferDescription, ContractError};
use redstone_gpu::resource::{Buffer, BufferUsage, MapAccess, ResourceError};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0, D3D12_ELEMENTS_LAYOUT_ARRAY,
    D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
    D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL, D3D12_RAYTRACING_GEOMETRY_DESC,
    D3D12_RAYTRACING_GEOMETRY_DESC_0, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE,
    D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE, D3D12_RAYTRACING_GEOMETRY_FLAGS,
    D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
    ID3D12Device5, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList4,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32B32_FLOAT;
use windows::core::Interface;

use crate::hit_attributes::{
    HIT_ATTRIBUTE_INSTANCE_BYTES, HIT_ATTRIBUTE_PROXY_FACE_COUNT, HIT_ATTRIBUTE_PROXY_FACE_NORMALS,
    HIT_ATTRIBUTE_RECORD_BYTES, HitAttributeInstance, HitAttributeSet, ProxyFaceRecord,
    encode_instance_table,
};
use crate::raw::uav_barrier;
use crate::scene::{
    CpuGeometry, FACE_STRIDE, RtKey, RtScene, SceneBounds, SceneError, SectionUpload,
};

/// BLAS builds per frame (`kBlasBuildsPerFrame`, `dx12_rt_scene.cpp:55`).
pub const BLAS_BUILDS_PER_FRAME: usize = 24;

/// TLAS slot count (`kTlasSlotCount`, `dx12_rt_scene.cpp:61`): one more than any in-flight frame.
pub const TLAS_SLOTS: usize = 4;

/// Retire delay in frames (`kPendingFreeFrames`, `dx12_rt_scene.cpp:58`).
pub const PENDING_FREE_FRAMES: u8 = 8;

/// Vertex stride of the decoded BLAS geometry (`float3`).
pub const BLAS_VERTEX_STRIDE: u64 = 12;

/// Bytes per `D3D12_RAYTRACING_INSTANCE_DESC`.
pub const INSTANCE_DESC_BYTES: usize = 64;

/// `D3D12_RAYTRACING_INSTANCE_FLAG_TRIANGLE_CULL_DISABLE` — Minecraft winding vs DXR.
pub const INSTANCE_FLAG_CULL_DISABLE: u32 = 2;

/// SBT hit-group record index 0: the original closest-hit-only opaque group.
pub const HIT_GROUP_OPAQUE: u32 = 0;

/// SBT hit-group record index 1: the cutout group (AnyHit alpha test + the shared ClosestHit).
pub const HIT_GROUP_CUTOUT: u32 = 1;

/// The SBT hit-group record (`InstanceContributionToHitGroupIndex`) for one section key.
///
/// P-020d: CUTOUT sections (layer 1) select the alpha-tested hit group; SOLID and unknown layers
/// stay on the opaque hit group, and TRANSLUCENT (layer 2) keeps its separate dielectric transport
/// and opaque geometry in the water TLAS (translucent alpha is not part of this change).
pub const fn hit_group_for_key(key: RtKey) -> u32 {
    if key.is_cutout() {
        HIT_GROUP_CUTOUT
    } else {
        HIT_GROUP_OPAQUE
    }
}

/// The BLAS geometry flags for one section key.
///
/// Only CUTOUT geometry drops `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE` so DXR invokes the cutout
/// hit group's AnyHit shader. SOLID geometry keeps the opaque flag (no AnyHit, unchanged fast
/// path); TRANSLUCENT geometry is opaque in the water TLAS.
pub const fn geometry_flags_for_key(key: RtKey) -> D3D12_RAYTRACING_GEOMETRY_FLAGS {
    if key.is_cutout() {
        D3D12_RAYTRACING_GEOMETRY_FLAG_NONE
    } else {
        D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
    }
}

// ---------------------------------------------------------------------------
// Dynamic entity/particle proxy cubes (P-021b)
// ---------------------------------------------------------------------------

/// Floats per captured proxy box record, matching the Java capture layout at `t6`:
/// `(min.xyz, kind)`, `(max.xyz, reserved)`, `(rgb, emission)`, `(prevCentre.xyz, hasPrev)`.
pub const ENTITY_PROXY_FLOATS: usize = 16;
/// Maximum dynamic proxy boxes consumed per frame (mirrors `rtpso::ENTITY_BOX_CAPACITY`).
pub const ENTITY_PROXY_CAPACITY: usize = 64;
/// Proxy kinds written by the Java capture record.
pub const ENTITY_PROXY_KIND_ENTITY: u32 = 0;
/// Dropped item entity proxy.
pub const ENTITY_PROXY_KIND_ITEM: u32 = 1;
/// Particle proxy.
pub const ENTITY_PROXY_KIND_PARTICLE: u32 = 2;
/// Block-entity proxy (chest, sign, bed, banner, campfire, ...; one block-cell AABB each).
pub const ENTITY_PROXY_KIND_BLOCK_ENTITY: u32 = 3;
/// First-person held-item proxy (one AABB per non-empty hand, camera-relative approximation).
pub const ENTITY_PROXY_KIND_HELD_ITEM: u32 = 4;
/// Highest proxy kind the shader understands; larger values clamp to `ENTITY`.
pub const ENTITY_PROXY_KIND_MAX: u32 = ENTITY_PROXY_KIND_HELD_ITEM;
/// `dx12RtBuildScene` calls without an entity-box upload after which the retained proxy cubes
/// expire. While the opt-in path tracer is active Java calls `dx12RtPathTraceSetEntityBoxes`
/// every second rendered frame; this keep-alive window lets the proxies disappear (and tears
/// down their TLAS instances with one rebuild) if the path tracer is turned off at runtime
/// instead of leaving stale boxes in the main TLAS for the rest of the session.
pub const ENTITY_PROXY_STALE_BUILDS: u32 = 90;
/// Dynamic proxy cube faces in cube BLAS order (`-X, +X, -Y, +Y, -Z, +Z`), matching
/// [`crate::hit_attributes::HIT_ATTRIBUTE_PROXY_FACE_NORMALS`].
pub const CUBE_FACES: u32 = 6;
/// Triangles in the shared unit-cube proxy BLAS.
pub const CUBE_TRIANGLES: u32 = 12;
/// Corner positions of the shared unit cube in `[0, 1]^3`, four corners per face, in the same
/// quad expansion order as terrain faces (`QUAD_INDICES`: even triangle `[0,1,2]`, odd `[2,3,0]`).
pub const CUBE_VERTICES: [[f32; 3]; 24] = [
    // -X face (0)
    [0.0, 0.0, 0.0],
    [0.0, 0.0, 1.0],
    [0.0, 1.0, 1.0],
    [0.0, 1.0, 0.0],
    // +X face (1)
    [1.0, 0.0, 0.0],
    [1.0, 0.0, 1.0],
    [1.0, 1.0, 1.0],
    [1.0, 1.0, 0.0],
    // -Y face (2)
    [0.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [1.0, 0.0, 1.0],
    [0.0, 0.0, 1.0],
    // +Y face (3)
    [0.0, 1.0, 0.0],
    [1.0, 1.0, 0.0],
    [1.0, 1.0, 1.0],
    [0.0, 1.0, 1.0],
    // -Z face (4)
    [0.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [1.0, 1.0, 0.0],
    [0.0, 1.0, 0.0],
    // +Z face (5)
    [0.0, 0.0, 1.0],
    [1.0, 0.0, 1.0],
    [1.0, 1.0, 1.0],
    [0.0, 1.0, 1.0],
];
/// `u32` triangle indices of the shared unit cube: six quads of `QUAD_INDICES` (36 indices).
pub const CUBE_INDICES: [u32; 36] = [
    0, 1, 2, 2, 3, 0, // -X
    4, 5, 6, 6, 7, 4, // +X
    8, 9, 10, 10, 11, 8, // -Y
    12, 13, 14, 14, 15, 12, // +Y
    16, 17, 18, 18, 19, 16, // -Z
    20, 21, 22, 22, 23, 20, // +Z
];

/// One validated dynamic entity/particle proxy box (P-021b).
///
/// Parsed from the 16-float Java capture record by [`Self::from_record`]; the fourth word
/// (previous AABB centre + valid flag) is reserved for future motion consumption and ignored by
/// the TLAS instance build. The box becomes one opaque instance of the shared unit-cube BLAS in
/// the main TLAS with the [`cube_instance_transform`] scale+translation transform and six proxy
/// face records in its TLAS slot's hit-attribute snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntityProxy {
    /// World-space AABB minimum.
    pub min: [f32; 3],
    /// World-space AABB maximum (strictly greater than `min` on every axis).
    pub max: [f32; 3],
    /// Proxy kind (`0` entity, `1` item, `2` particle, `3` block entity, `4` held item).
    pub kind: u32,
    /// Linear flat tint colour, clamped to `[0, 1]`.
    pub color: [f32; 3],
    /// Emission strength from the capture record (`0` for entities/items, `0.10` particles,
    /// block-entity block-state light emission / 15, `0` for held items).
    pub emission: f32,
}

impl EntityProxy {
    /// Parse one 16-float capture record. Returns `None` for a short, non-finite, inverted or
    /// degenerate (zero-extent) box so no invalid TLAS instance or hit-attribute record is built.
    #[must_use]
    pub fn from_record(record: &[f32]) -> Option<Self> {
        if record.len() < ENTITY_PROXY_FLOATS {
            return None;
        }
        let min = [record[0], record[1], record[2]];
        let max = [record[4], record[5], record[6]];
        if !min.iter().chain(max.iter()).all(|value| value.is_finite()) {
            return None;
        }
        let extents = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];
        if extents
            .iter()
            .any(|extent| !extent.is_finite() || *extent <= 0.0)
        {
            return None;
        }
        let kind = if record[3].is_finite() {
            (record[3].max(0.0) as u32).min(ENTITY_PROXY_KIND_MAX)
        } else {
            ENTITY_PROXY_KIND_ENTITY
        };
        let color = [
            record[8].clamp(0.0, 1.0),
            record[9].clamp(0.0, 1.0),
            record[10].clamp(0.0, 1.0),
        ];
        let emission = if record[11].is_finite() {
            record[11].clamp(0.0, 64.0)
        } else {
            0.0
        };
        Some(Self {
            min,
            max,
            kind,
            color,
            emission,
        })
    }

    /// AABB extents `max - min`.
    #[must_use]
    pub fn extents(&self) -> [f32; 3] {
        [
            self.max[0] - self.min[0],
            self.max[1] - self.min[1],
            self.max[2] - self.min[2],
        ]
    }

    /// Proxy thickness metadata: the smallest AABB extent in world units.
    #[must_use]
    pub fn thickness(&self) -> f32 {
        let extents = self.extents();
        extents[0].min(extents[1]).min(extents[2])
    }
}

/// Parse up to [`ENTITY_PROXY_CAPACITY`] proxy records from the flat 16-float capture buffer.
///
/// Records that fail [`EntityProxy::from_record`] are dropped (never fabricated); the result
/// keeps the capture order, which is also the TLAS instance order after the terrain instances.
#[must_use]
pub fn parse_entity_proxies(records: &[f32]) -> Vec<EntityProxy> {
    records
        .chunks_exact(ENTITY_PROXY_FLOATS)
        .take(ENTITY_PROXY_CAPACITY)
        .filter_map(EntityProxy::from_record)
        .collect()
}

/// The shared unit-cube BLAS and the upload buffers it was built from.
///
/// Built once per [`AccelScene`] on the first non-empty proxy upload; every proxy box references
/// this single BLAS through its instance transform. The vertex/index upload buffers stay alive
/// with the BLAS for the whole scene lifetime.
#[derive(Debug)]
struct GpuCubeBlas {
    vb: Buffer,
    ib: Buffer,
    blas: Buffer,
}

/// The buffer-description stride for raw-byte buffers (the `BRIDGE_BUFFER_STRIDE` convention).
const RAW_BUFFER_STRIDE: u32 = 1;

/// One built BLAS plus the upload buffers it references.
#[derive(Debug)]
struct GpuSection {
    vb: Buffer,
    ib: Buffer,
    blas: Buffer,
    triangles: u32,
    /// The decoded hit-attribute sidecar this BLAS was built from. Kept beside the BLAS so every
    /// later TLAS rebuild can upload the section's records without touching the CPU scene again.
    attributes: Option<Arc<HitAttributeSet>>,
}

/// One TLAS slot family member (main or water).
#[derive(Debug, Default)]
struct TlasSlot {
    tlas: Option<Buffer>,
    scratch: Option<Buffer>,
    instances: Option<Buffer>,
    instance_capacity: usize,
    instance_count: u32,
    /// Dynamic proxy cube instances contained in this slot's main TLAS (`0` for water slots).
    proxy_instance_count: u32,
    /// Attribute records + instance table rewritten together with this slot's TLAS. Owned by the
    /// slot, so they live exactly as long as the slot's instance buffer and TLAS generation.
    hit_attributes: Option<TlasHitAttributes>,
}

/// One TLAS slot's hit-attribute snapshot: all records of the slot's instances concatenated in
/// `InstanceID` order, plus the per-instance table that locates them.
#[derive(Debug)]
struct TlasHitAttributes {
    data: Buffer,
    data_capacity: u64,
    data_bytes: u64,
    instances: Buffer,
    instance_capacity: usize,
    instance_count: u32,
    face_count: u32,
}

/// A resource set waiting for all three retire conditions.
#[derive(Debug)]
struct PendingFree {
    buffers: Vec<Buffer>,
    frames_left: u8,
    tlas_serial: u64,
}

/// Why a pending RT resource free is still being held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RetireHold {
    /// The retired resource must outlive the submission that referenced it.
    Fence,
    /// The active TLAS may still reference the retired BLAS / scratch / instance buffer.
    TlasSerial,
    /// The fixed frame-age lower bound has not expired yet.
    Frames,
    /// All three conditions hold: the caller may drop the resources.
    None,
}

/// Advance the frame counter and evaluate the three-condition RT retire gate.
///
/// `submitted` is the latest fence value handed out by the device queue fence
/// (`Fence::next_value()`), the Rust equivalent of the frozen oracle's `gCtx.queueFenceValue`.
/// A value one lower would let a completed mid-frame readback fence stand in for the newest
/// frame's submission; the oracle explicitly requires the GPU to have completed every submit
/// issued so far (the oracle's `pfGpuDone < pfSubmitFence` check in `dx12_rt_scene.cpp`).
fn pending_free_hold(
    frames_left: &mut u8,
    completed: u64,
    submitted: u64,
    current_tlas_serial: u64,
    pending_tlas_serial: u64,
) -> RetireHold {
    if *frames_left > 0 {
        *frames_left -= 1;
        return RetireHold::Frames;
    }
    if submitted != 0 && completed < submitted {
        return RetireHold::Fence;
    }
    if current_tlas_serial <= pending_tlas_serial {
        return RetireHold::TlasSerial;
    }
    RetireHold::None
}

/// Evidence counters for the scene/build path (the oracle's `RtStats` + failure counters).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AccelStats {
    /// Distinct section nodes (`rtGetStats().sections`).
    pub nodes: u32,
    /// Registered `(node, layer)` sections.
    pub sections: u32,
    /// Sections whose BLAS exists (`rtGetStats().builtSections`).
    pub built_sections: u32,
    /// Triangles in the built sections.
    pub triangles: u64,
    /// Whether a TLAS is active (`tlas=yes`).
    pub tlas_ready: bool,
    /// Active TLAS slot, or `-1`.
    pub tlas_slot: i32,
    /// TLAS rebuild failures (`tlasFail`).
    pub tlas_failures: u64,
    /// One-shot BLAS build failures.
    pub blas_failures: u64,
    /// BLAS builds recorded.
    pub blas_builds: u64,
    /// Water TLAS active.
    pub water_tlas_ready: bool,
    /// Active water TLAS slot, or `-1`.
    pub water_tlas_slot: i32,
    /// Water TLAS build failures (non-fatal).
    pub water_tlas_failures: u64,
    /// Retired resource sets still held.
    pub pending_frees: usize,
    /// Uploads the scene decoder rejected.
    pub decode_failures: u64,
    /// Uploads the scene decoder accepted.
    pub accepted: u64,
    /// Instances covered by the active main+water hit-attribute snapshots.
    pub hit_attribute_instances: u32,
    /// Face records in the active main+water hit-attribute snapshots.
    pub hit_attribute_faces: u64,
    /// Record bytes in the active main+water hit-attribute snapshots.
    pub hit_attribute_bytes: u64,
    /// Dynamic entity/particle proxy cube instances in the active main TLAS.
    pub entity_proxy_instances: u32,
}

impl AccelStats {
    /// The exact `dx12RtStats` string (`sections=%d built=%d tris=%d tlas=%s`).
    pub fn line(&self) -> String {
        format!(
            "sections={} built={} tris={} tlas={}",
            self.nodes,
            self.built_sections,
            self.triangles,
            if self.tlas_ready { "yes" } else { "no" }
        )
    }
}

/// A build failure the JNI export reports as `false` (never an exception).
#[derive(Debug, thiserror::Error)]
pub enum AccelError {
    /// The device has no DXR support.
    #[error("DXR is unavailable (no ID3D12Device5 / raytracing tier 0)")]
    Unavailable,
    /// `dx12RtBuildScene` was called without an open command list.
    #[error("RT: the command list is not open")]
    NoOpenList,
    /// A buffer could not be created.
    #[error(transparent)]
    Resource(#[from] ResourceError),
    /// A buffer description contract was violated.
    #[error(transparent)]
    Contract(#[from] ContractError),
    /// A W2 device call failed.
    #[error(transparent)]
    Gpu(#[from] redstone_gpu::GpuError),
    /// `GetRaytracingAccelerationStructurePrebuildInfo` returned a zero-sized BLAS.
    #[error("BLAS prebuild info is empty")]
    EmptyBlasPrebuild,
    /// `GetRaytracingAccelerationStructurePrebuildInfo` returned a zero-sized TLAS.
    #[error("TLAS prebuild info is empty")]
    EmptyTlasPrebuild,
    /// Mapping an upload buffer failed.
    #[error("{what} upload mapping failed: {source}")]
    Upload {
        /// `"vertex"`, `"index"` or `"instance"`.
        what: &'static str,
        /// The mapping error.
        source: ResourceError,
    },
    /// A section was queued for a BLAS build but its CPU geometry had already been consumed.
    #[error("RT section node={node} layer={layer} has no CPU geometry to build")]
    NoGeometry {
        /// Section node.
        node: i64,
        /// Section layer.
        layer: i32,
    },
    /// The hit-attribute instance table or record stream exceeds its 32-bit GPU addressing.
    #[error("RT hit attribute snapshots exceed 32-bit face addressing")]
    HitAttributeOverflow,
}

/// A narrow borrowed view of the active TLAS (the manifest's `TlasRef`: W5's NRC may hold it, but
/// must not reach into scene internals).
#[derive(Debug, Clone, Copy)]
pub struct TlasRef<'a> {
    buffer: &'a Buffer,
    instance_count: u32,
}

impl<'a> TlasRef<'a> {
    /// The TLAS resource's GPU virtual address (for a TLAS SRV descriptor).
    pub fn gpu_virtual_address(&self) -> u64 {
        self.buffer.gpu_virtual_address()
    }

    /// The number of instances recorded in the active TLAS.
    pub const fn instance_count(&self) -> u32 {
        self.instance_count
    }

    /// The underlying buffer (read-only; layout is private to this module).
    pub const fn buffer(&self) -> &'a Buffer {
        self.buffer
    }
}

/// Descriptor-ready view of one active TLAS family's hit-attribute snapshot.
///
/// Bind [`Self::data_buffer`] as a structured/byte-address buffer (`HIT_ATTRIBUTE_RECORD_BYTES`
/// = 112 B per record, [`Self::data_bytes`] bytes valid) and [`Self::instance_buffer`] as a
/// structured buffer (`HIT_ATTRIBUTE_INSTANCE_BYTES` = 16 B per instance, [`Self::instance_count`]
/// entries). The instance table is indexed by `InstanceID()` of the **same family** (main or
/// water); each entry gives `first_face` and `face_count` into the data buffer. See
/// [`crate::hit_attributes`] for the record layout and `PrimitiveIndex()` mapping.
#[derive(Debug, Clone, Copy)]
pub struct HitAttributeTableView<'a> {
    data: &'a Buffer,
    instances: &'a Buffer,
    instance_count: u32,
    face_count: u32,
    data_bytes: u64,
}

impl<'a> HitAttributeTableView<'a> {
    /// Bytes per face record (112).
    pub const DATA_STRIDE: u64 = HIT_ATTRIBUTE_RECORD_BYTES as u64;
    /// Bytes per instance-table entry (16).
    pub const INSTANCE_STRIDE: u64 = HIT_ATTRIBUTE_INSTANCE_BYTES as u64;

    const fn new(attributes: &TlasHitAttributes) -> HitAttributeTableView<'_> {
        HitAttributeTableView {
            data: &attributes.data,
            instances: &attributes.instances,
            instance_count: attributes.instance_count,
            face_count: attributes.face_count,
            data_bytes: attributes.data_bytes,
        }
    }

    /// The buffer holding the concatenated 112 B face records (valid prefix: [`Self::data_bytes`]).
    pub const fn data_buffer(&self) -> &'a Buffer {
        self.data
    }

    /// The buffer holding one 16 B [`HitAttributeInstance`] per `InstanceID()`.
    pub const fn instance_buffer(&self) -> &'a Buffer {
        self.instances
    }

    /// Number of instance-table entries (equals the family's active instance count).
    pub const fn instance_count(&self) -> u32 {
        self.instance_count
    }

    /// Number of 112 B face records in the valid prefix of [`Self::data_buffer`].
    pub const fn face_count(&self) -> u32 {
        self.face_count
    }

    /// Valid byte length of the data buffer's record stream (`face_count * 112`).
    pub const fn data_bytes(&self) -> u64 {
        self.data_bytes
    }

    /// Valid byte length of the instance table (`instance_count * 16`).
    pub const fn instance_bytes(&self) -> u64 {
        self.instance_count as u64 * HIT_ATTRIBUTE_INSTANCE_BYTES as u64
    }
}

/// The active hit-attribute snapshot of both TLAS families.
///
/// `main` and `water` are independent: each has its own `InstanceID` space and therefore its own
/// instance table. A `None` family means no active TLAS (or an empty one); consumers keep their
/// explicit block-material fallback when attributes are absent.
#[derive(Debug, Clone, Copy, Default)]
pub struct HitAttributeBinding<'a> {
    /// Active main TLAS snapshot (SOLID/CUTOUT terrain instances followed by the P-021b dynamic
    /// entity/particle proxy cube instances, whose table entries are tagged and own six flat
    /// proxy face records each).
    pub main: Option<HitAttributeTableView<'a>>,
    /// Active water TLAS snapshot (TRANSLUCENT layer).
    pub water: Option<HitAttributeTableView<'a>>,
}

impl HitAttributeBinding<'_> {
    /// Whether either family currently exposes an attribute snapshot.
    pub const fn is_available(&self) -> bool {
        self.main.is_some() || self.water.is_some()
    }
}

/// The process's RT scene owner: CPU registry + GPU acceleration structures.
#[derive(Debug, Default)]
pub struct AccelScene {
    scene: RtScene,
    gpu: HashMap<RtKey, GpuSection>,
    tlas: [TlasSlot; TLAS_SLOTS],
    water_tlas: [TlasSlot; TLAS_SLOTS],
    tlas_active: Option<usize>,
    water_tlas_active: Option<usize>,
    /// Conservative world-space AABB of the active water TLAS family: the union of the full
    /// 16-world-unit cubes of every water instance, in the same convention as the main scene
    /// bounds. `None` when no water family is active (or a bounds input was unavailable), which
    /// makes the path tracer skip every `WaterScene` trace. Kept in step with
    /// `water_tlas_active` inside `rebuild_water_tlas` and cleared by `reset`.
    water_bounds: Option<SceneBounds>,
    tlas_dirty: bool,
    tlas_serial: u64,
    pending: Vec<PendingFree>,
    blas_builds: u64,
    blas_failures: u64,
    tlas_failures: u64,
    water_tlas_failures: u64,
    logged_tlas_ready: bool,
    logged_hit_attributes: bool,
    build_frames: u64,
    water_log_signature: Option<u32>,
    /// Dynamic entity/particle proxy boxes applied from the opt-in path-trace capture; each is a
    /// scaled/translated instance of `cube_blas` in the main TLAS.
    entities: Vec<EntityProxy>,
    /// The shared 12-triangle unit-cube BLAS, built lazily on the first non-empty proxy set and
    /// reused for every proxy instance and TLAS generation.
    cube_blas: Option<GpuCubeBlas>,
    /// The last entity-box content revision handed to [`Self::set_entity_proxies`]. A repeated
    /// call with the same revision is a keep-alive only: no parse, comparison or rebuild.
    entity_upload_revision: u64,
    /// Whether `entity_upload_revision` has been set since the last reset.
    entity_upload_seen: bool,
    /// Proxy geometry generations: incremented every time the retained proxy set changes shape
    /// (never for a keep-alive or a word-3-only update), i.e. exactly when a TLAS rebuild is armed.
    entity_proxy_generation: u64,
    /// `build()` calls since the last entity-box upload (keep-alive / expiry, see
    /// [`ENTITY_PROXY_STALE_BUILDS`]).
    entity_upload_age: u32,
    /// Last proxy instance count reported by the `[rt-path-trace] TLAS entity proxy instances`
    /// evidence line (transition + 600-build cadence; `None` = never logged).
    logged_proxy_instances: Option<u32>,
}

impl AccelScene {
    /// An empty scene with no GPU resources.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register/replace a section from the Java upload contract (worker-thread safe under the
    /// bridge mutex; performs no GPU call).
    pub fn update_section(&mut self, upload: SectionUpload<'_>) -> Result<(), SceneError> {
        let key = upload.key;
        let result = self.scene.update_section(upload);
        match &result {
            Ok(()) => {
                // Replacing a built section must retire the old BLAS/geometry set: an in-flight
                // TLAS may still reference it.
                if let Some(previous) = self.gpu.remove(&key) {
                    self.retire_section(previous);
                }
                self.tlas_dirty = true;
            }
            Err(_) => {
                counter!("rt.scene.upload.rejected").inc();
            }
        }
        result
    }

    /// Remove every layer of `node`; returns whether anything was registered.
    pub fn remove_section(&mut self, node: i64) -> bool {
        let removed = self.scene.remove_section(node);
        if removed.is_empty() {
            return false;
        }
        for key in removed {
            if let Some(previous) = self.gpu.remove(&key) {
                self.retire_section(previous);
            }
        }
        self.tlas_dirty = true;
        true
    }

    /// Clear the scene (world exit / dimension change). The active TLAS slot is dropped and a new
    /// serial invalidates every in-flight reference; the slot resources stay allocated for reuse.
    pub fn reset(&mut self) {
        let removed = self.scene.reset();
        for key in removed {
            if let Some(previous) = self.gpu.remove(&key) {
                self.retire_section(previous);
            }
        }
        self.tlas_active = None;
        self.water_tlas_active = None;
        self.water_bounds = None;
        self.tlas_dirty = true;
        self.tlas_serial += 1;
        // Dynamic proxies belong to the old world: drop the boxes but keep the reusable cube BLAS.
        // Forcing the next upload to be re-applied (flag cleared) guarantees the new world's
        // first capture is never skipped because its revision happens to match the old one.
        self.entities.clear();
        self.entity_upload_seen = false;
        self.entity_upload_age = 0;
        self.entity_proxy_generation = self.entity_proxy_generation.wrapping_add(1);
        counter!("rt.scene.reset").inc();
    }

    /// Replace the scoped dynamic entity/particle proxy boxes (16 floats per box, up to
    /// [`ENTITY_PROXY_CAPACITY`] boxes) from the opt-in path-trace capture.
    ///
    /// `revision` is the native entity-box content revision. A repeated call with the same
    /// revision is a keep-alive only and returns immediately; otherwise the sanitized records are
    /// parsed and compared against the retained proxy set. Only an actual geometry change (box
    /// bounds, kind, colour or emission) replaces the set, bumps the proxy generation and arms
    /// the existing TLAS dirty flag so the next [`Self::build`] rebuilds the main TLAS with one
    /// cube instance per box. A word-3-only update (previous AABB centre / valid flag) leaves the
    /// retained proxies equal and does not arm a rebuild.
    ///
    /// Returns `true` when the retained proxy set changed.
    pub fn set_entity_proxies(&mut self, boxes: &[f32], revision: u64) -> bool {
        // Every call (changed or not) is a keep-alive while the path tracer is active.
        self.entity_upload_age = 0;
        if self.entity_upload_seen && self.entity_upload_revision == revision {
            return false;
        }
        self.entity_upload_seen = true;
        self.entity_upload_revision = revision;
        let next = parse_entity_proxies(boxes);
        if next == self.entities {
            return false;
        }
        let previous = self.entities.len();
        self.entities = next;
        self.entity_proxy_generation = self.entity_proxy_generation.wrapping_add(1);
        // Empty -> empty cannot happen here (both sides would be equal), so any change is a
        // geometry change that needs a new main TLAS generation.
        self.tlas_dirty = true;
        counter!("rt.entity_proxies.applied").inc();
        if previous != self.entities.len() {
            counter!("rt.entity_proxies.count_changed").inc();
        }
        true
    }

    /// Retained dynamic proxy boxes (in capture / TLAS instance order).
    pub fn entity_proxies(&self) -> &[EntityProxy] {
        &self.entities
    }

    /// Number of retained dynamic proxy boxes (0 = no proxy instances in the main TLAS).
    pub fn entity_proxy_count(&self) -> u32 {
        self.entities.len() as u32
    }

    /// Counter bumped on every applied proxy-geometry change (the TLAS dirty-rebuild trigger).
    pub const fn entity_proxy_generation(&self) -> u64 {
        self.entity_proxy_generation
    }

    /// The entity-box content revision last handed to [`Self::set_entity_proxies`].
    pub const fn entity_upload_revision(&self) -> u64 {
        self.entity_upload_revision
    }

    /// Whether the main TLAS is waiting for a rebuild (proxy geometry change or terrain change).
    pub const fn tlas_rebuild_pending(&self) -> bool {
        self.tlas_dirty
    }

    /// Age the retained proxies by one `build()` call and expire them once the keep-alive window
    /// has elapsed without an upload. Pure CPU; called at the start of [`Self::build`].
    fn age_entity_proxies(&mut self) -> bool {
        if self.entities.is_empty() {
            return false;
        }
        if self.entity_upload_age >= ENTITY_PROXY_STALE_BUILDS {
            let expired = self.entities.len() as u32;
            self.entities.clear();
            self.entity_upload_age = 0;
            self.entity_proxy_generation = self.entity_proxy_generation.wrapping_add(1);
            self.tlas_dirty = true;
            evidence(format!(
                "[rt-path-trace] entity proxy boxes expired: dropped={expired} after \
                 {ENTITY_PROXY_STALE_BUILDS} build calls without a dx12RtPathTraceSetEntityBoxes \
                 upload (path trace inactive; main TLAS rebuild armed)"
            ));
            return true;
        }
        self.entity_upload_age += 1;
        false
    }

    /// Current stats (the `dx12RtStats` line and the GPU probe assertions).
    pub fn stats(&self) -> AccelStats {
        let scene = self.scene.counters();
        let built_sections = self.gpu.len() as u32;
        let triangles: u64 = self
            .gpu
            .values()
            .map(|section| u64::from(section.triangles))
            .sum();
        let mut hit_attribute_instances = 0u32;
        let mut hit_attribute_faces = 0u64;
        let mut hit_attribute_bytes = 0u64;
        for (family, active) in [
            (&self.tlas, self.tlas_active),
            (&self.water_tlas, self.water_tlas_active),
        ] {
            if let Some(attributes) = active.and_then(|slot| family[slot].hit_attributes.as_ref()) {
                hit_attribute_instances += attributes.instance_count;
                hit_attribute_faces += u64::from(attributes.face_count);
                hit_attribute_bytes += attributes.data_bytes;
            }
        }
        AccelStats {
            nodes: scene.nodes,
            sections: scene.sections,
            built_sections,
            triangles,
            tlas_ready: self.tlas_active.is_some(),
            tlas_slot: self.tlas_active.map_or(-1, |slot| slot as i32),
            tlas_failures: self.tlas_failures,
            blas_failures: self.blas_failures,
            blas_builds: self.blas_builds,
            water_tlas_ready: self.water_tlas_active.is_some(),
            water_tlas_slot: self.water_tlas_active.map_or(-1, |slot| slot as i32),
            water_tlas_failures: self.water_tlas_failures,
            pending_frees: self.pending.len(),
            decode_failures: u64::from(scene.rejected),
            accepted: u64::from(scene.accepted),
            hit_attribute_instances,
            hit_attribute_faces,
            hit_attribute_bytes,
            entity_proxy_instances: self
                .tlas_active
                .map_or(0, |slot| self.tlas[slot].proxy_instance_count),
        }
    }

    /// The active main TLAS, if any.
    pub fn active_tlas(&self) -> Option<TlasRef<'_>> {
        let slot = self.tlas_active?;
        let entry = &self.tlas[slot];
        let buffer = entry.tlas.as_ref()?;
        Some(TlasRef {
            buffer,
            instance_count: entry.instance_count,
        })
    }

    /// The active water TLAS, if any (future `rtx_reflections` consumer).
    pub fn active_water_tlas(&self) -> Option<TlasRef<'_>> {
        let slot = self.water_tlas_active?;
        let entry = &self.water_tlas[slot];
        let buffer = entry.tlas.as_ref()?;
        Some(TlasRef {
            buffer,
            instance_count: entry.instance_count,
        })
    }

    /// Conservative world-space bounds of the active water TLAS family, if any.
    ///
    /// The union covers the full 16³ section cube of every active water instance (the same
    /// convention as [`Self::bounds`]), so it is a superset of all water/glass/ice geometry.
    /// `None` when the water family is absent/empty (or its bounds could not be established);
    /// callers may then skip `WaterScene` traces entirely. The path tracer forwards these bounds
    /// as root constants and slab-tests secondary rays against them.
    pub fn water_bounds(&self) -> Option<SceneBounds> {
        self.water_tlas_active.and_then(|_| self.water_bounds)
    }

    /// The active main/water hit-attribute snapshots the path-trace pipeline binds next.
    ///
    /// The returned views borrow this scene; their buffers are owned by the active TLAS slots and
    /// are rewritten only when that slot is reused for a newer TLAS generation (the same 4-slot
    /// rotation that protects the instance buffers and TLASes themselves). Dropping the returned
    /// view does nothing; there is no per-dispatch allocation.
    pub fn hit_attribute_binding(&self) -> HitAttributeBinding<'_> {
        HitAttributeBinding {
            main: self.tlas_active.and_then(|slot| {
                self.tlas[slot]
                    .hit_attributes
                    .as_ref()
                    .map(HitAttributeTableView::new)
            }),
            water: self.water_tlas_active.and_then(|slot| {
                self.water_tlas[slot]
                    .hit_attributes
                    .as_ref()
                    .map(HitAttributeTableView::new)
            }),
        }
    }

    /// The CPU hit-attribute sidecar of one registered section (decoded, never re-derived).
    pub fn hit_attributes(&self, key: RtKey) -> Option<&HitAttributeSet> {
        self.scene.hit_attributes(key)
    }

    /// World bounds of the built sections (`rtSceneBounds`).
    pub fn bounds(&self) -> Option<SceneBounds> {
        self.scene.bounds_of(self.gpu.keys().copied())
    }

    // -- LabPBR material data + glass (W4.10) ------------------------------

    /// The scene's material view for the G-buffer's `t5..t9`.
    pub fn material_view(&self) -> crate::materials::MaterialView<'_> {
        self.scene.material_view()
    }

    /// Replace the block table (`dx12RtxMaterialsSet`), reclassifying all glass sections.
    pub fn set_materials(&mut self, block_ids: &[i32], rgb: &[f32], flags: &[i32]) -> bool {
        self.scene.set_materials(block_ids, rgb, flags)
    }

    /// Store one node's 16³ grid (`dx12RtSectionMaterials`), reclassifying its glass section.
    pub fn set_material_grid(&mut self, node: i64, ids: &[i32]) -> bool {
        self.scene.set_material_grid(node, ids)
    }

    /// Block-table rows (`dx12RtxMaterialsCount`).
    pub fn material_table_rows(&self) -> i32 {
        self.scene.material_table_rows()
    }

    /// Nodes with a grid (`dx12RtMaterialSections`).
    pub fn material_sections(&self) -> i32 {
        self.scene.material_sections()
    }

    /// Block id at a world block position (`dx12RtMaterialAt`).
    pub fn material_at(&self, x: i32, y: i32, z: i32) -> i32 {
        self.scene.material_at(x, y, z)
    }

    /// Linear albedo at a world block position (`dx12RtxMaterialAlbedoAt`).
    pub fn material_albedo_at(&self, x: i32, y: i32, z: i32) -> [f32; 4] {
        self.scene.material_albedo_at(x, y, z)
    }

    /// The collected glass triangles (`dx12RtGlassMask`).
    pub fn glass(&self) -> &crate::glass::GlassSet {
        self.scene.glass()
    }

    /// Record this frame's BLAS builds and (when dirty) a new TLAS.
    ///
    /// The caller owns the open list: this records into the context's current list and returns
    /// before any submit. A per-section BLAS failure is logged/counted and skipped; a TLAS failure
    /// is returned so the Java driver skips the frame's dispatch.
    pub fn build(
        &mut self,
        device: &Device,
        context: &mut CommandContext,
    ) -> Result<(), AccelError> {
        let device5 = device.device5().ok_or(AccelError::Unavailable)?;
        if !context.is_open() {
            return Err(AccelError::NoOpenList);
        }
        self.build_frames += 1;
        // Dynamic proxy boxes expire when the opt-in path tracer stops uploading them (see
        // `ENTITY_PROXY_STALE_BUILDS`); expiry arms the same dirty flag as a geometry change.
        self.age_entity_proxies();
        self.flush_retire(device);

        // Phase 1: up to 24 BLAS builds, deterministic order so evidence is reproducible.
        let mut pending_builds: Vec<RtKey> = self
            .scene
            .iter()
            .filter(|section| section.needs_upload() && !self.gpu.contains_key(&section.key))
            .map(|section| section.key)
            .collect();
        pending_builds.sort_unstable();
        pending_builds.truncate(BLAS_BUILDS_PER_FRAME);

        if !pending_builds.is_empty() {
            let guard = ForeignDispatch::begin(context);
            let Some(list) = guard.command_list() else {
                return Err(AccelError::NoOpenList);
            };
            let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(|error| {
                redstone_gpu::GpuError::hresult("cast GraphicsCommandList4", &error)
            })?;
            for key in pending_builds {
                match self.build_one_blas(device, device5, &list4, list, key) {
                    Ok(section) => {
                        self.gpu.insert(key, section);
                        self.tlas_dirty = true;
                        self.blas_builds += 1;
                        counter!("rt.scene.blas.built").inc();
                    }
                    Err(error) => {
                        // Non-fatal by design (degenerate triangle, OOM on one section): the
                        // section keeps its CPU geometry and is retried next frame.
                        self.blas_failures += 1;
                        counter!("rt.scene.blas.failed").inc();
                        diag!(
                            Level::Warn,
                            "[rt-scene] BLAS build failed for node={} layer={}: {error}",
                            key.node,
                            key.layer
                        );
                    }
                }
            }
        }

        // Phase 2: TLAS (only when geometry changed), then the water family.
        if self.tlas_dirty {
            match self.rebuild_tlas(device, device5, context) {
                Ok(()) => {
                    self.tlas_dirty = false;
                }
                Err(error) => {
                    self.tlas_failures += 1;
                    if self.tlas_failures == 1 || self.tlas_failures % 600 == 0 {
                        evidence(format!(
                            "rt-shadow TLAS rebuild FAILED #{}: {error} (keeping stale tlasSlot={}, \
                             gTlasDirty stays true)",
                            self.tlas_failures,
                            self.tlas_active.map_or(-1, |slot| slot as i32)
                        ));
                    }
                    return Err(error);
                }
            }
        }

        self.log_scene();
        Ok(())
    }

    /// Build one BLAS from the section's CPU geometry.
    fn build_one_blas(
        &mut self,
        device: &Device,
        device5: &ID3D12Device5,
        list4: &ID3D12GraphicsCommandList4,
        list: &ID3D12GraphicsCommandList,
        key: RtKey,
    ) -> Result<GpuSection, AccelError> {
        let Some(geometry) = self.scene.take_geometry(key) else {
            return Err(AccelError::NoGeometry {
                node: key.node,
                layer: key.layer,
            });
        };
        let built = self.try_build_blas(device, device5, list4, list, key, &geometry);
        if built.is_err() {
            // The geometry is untouched: put it back so the next frame retries.
            self.scene.restore_geometry(key, geometry);
        }
        built
    }

    fn try_build_blas(
        &mut self,
        device: &Device,
        device5: &ID3D12Device5,
        list4: &ID3D12GraphicsCommandList4,
        list: &ID3D12GraphicsCommandList,
        key: RtKey,
        geometry: &CpuGeometry,
    ) -> Result<GpuSection, AccelError> {
        let attributes = self
            .scene
            .get(key)
            .and_then(|section| section.attributes.clone());
        let vertex_bytes = (geometry.positions.len() * BLAS_VERTEX_STRIDE as usize) as u64;
        let index_bytes = (geometry.indices.len() * std::mem::size_of::<u32>()) as u64;
        let mut vb = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(BLAS_VERTEX_STRIDE as u32, vertex_bytes)?,
        )?;
        {
            let mut mapped = vb
                .map(MapAccess::Write, 0, vertex_bytes)
                .map_err(|source| AccelError::Upload {
                    what: "vertex",
                    source,
                })?;
            write_positions(mapped.as_mut_slice(), &geometry.positions);
        }
        vb.unmap();
        let mut ib = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(4, index_bytes)?,
        )?;
        {
            let mut mapped =
                ib.map(MapAccess::Write, 0, index_bytes)
                    .map_err(|source| AccelError::Upload {
                        what: "index",
                        source,
                    })?;
            write_indices(mapped.as_mut_slice(), &geometry.indices);
        }
        ib.unmap();

        let geometry_desc = blas_geometry(
            vb.gpu_virtual_address(),
            ib.gpu_virtual_address(),
            geometry,
            geometry_flags_for_key(key),
        );
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry_desc,
            },
        };
        let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: the inputs point at a live geometry descriptor and `prebuild` is a correctly
        // sized out-struct.
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild);
        }
        if prebuild.ResultDataMaxSizeInBytes == 0 || prebuild.ScratchDataSizeInBytes == 0 {
            return Err(AccelError::EmptyBlasPrebuild);
        }
        let blas = Buffer::create(
            device,
            BufferUsage::from_raw(BufferUsage::RAYTRACING_ACCELERATION),
            BufferDescription::for_buffer(RAW_BUFFER_STRIDE, prebuild.ResultDataMaxSizeInBytes)?,
        )?;
        let scratch = Buffer::create(
            device,
            BufferUsage::from_raw(BufferUsage::UAV),
            BufferDescription::for_buffer(RAW_BUFFER_STRIDE, prebuild.ScratchDataSizeInBytes)?,
        )?;
        let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            Inputs: inputs,
            DestAccelerationStructureData: blas.gpu_virtual_address(),
            ScratchAccelerationStructureData: scratch.gpu_virtual_address(),
            ..Default::default()
        };
        // SAFETY: the list is open (guarded by the caller), both addresses belong to live buffers,
        // and the geometry descriptor outlives the call.
        unsafe { list4.BuildRaytracingAccelerationStructure(&build, None) };
        // The TLAS build (or a later dispatch) reads the finished BLAS.
        uav_barrier(list, blas.raw());
        // The scratch is dead after the build executes; the TLAS-serial gate keeps it alive until
        // a newer TLAS exists and the queue fence has passed.
        self.retire(vec![scratch]);
        diag!(
            Level::Debug,
            "[rt-scene] BLAS built: node={} layer={} verts={} tris={} blasBytes={}",
            key.node,
            key.layer,
            geometry.positions.len(),
            geometry.indices.len() / 3,
            prebuild.ResultDataMaxSizeInBytes
        );
        Ok(GpuSection {
            vb,
            ib,
            blas,
            triangles: (geometry.indices.len() / 3) as u32,
            attributes,
        })
    }

    /// Rebuild the main TLAS (and then the water TLAS).
    fn rebuild_tlas(
        &mut self,
        device: &Device,
        device5: &ID3D12Device5,
        context: &mut CommandContext,
    ) -> Result<(), AccelError> {
        let mut entries: Vec<(RtKey, u64)> = self
            .gpu
            .iter()
            .filter(|(key, _)| !key.is_water())
            .map(|(key, section)| (*key, section.blas.gpu_virtual_address()))
            .collect();
        entries.sort_unstable_by_key(|(key, _)| *key);
        let proxy_count = self.entities.len();
        if entries.is_empty() && proxy_count == 0 {
            self.tlas_active = None;
            self.tlas_dirty = false;
            self.tlas_serial += 1;
            self.log_proxy_instances(0, 0, -1);
            self.try_rebuild_water_tlas(device, device5, context);
            return Ok(());
        }

        // Dynamic entity/particle proxies share one reusable unit-cube BLAS (6 quads = 12
        // triangles, expanded exactly like terrain quads) built lazily on the first non-empty
        // proxy set and instanced into the main TLAS with a per-AABB scale+translate transform.
        // The cube BLAS is built only when its TLAS is actually about to be rebuilt, so an
        // unchanged proxy set never touches it.
        if proxy_count > 0 && self.cube_blas.is_none() {
            let built = {
                let guard = ForeignDispatch::begin(context);
                let Some(list) = guard.command_list() else {
                    return Err(AccelError::NoOpenList);
                };
                let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(|error| {
                    redstone_gpu::GpuError::hresult("cast GraphicsCommandList4", &error)
                })?;
                self.build_cube_blas(device, device5, &list4, list)?
            };
            self.cube_blas = Some(built);
        }

        let slot = match self.tlas_active {
            Some(active) => (active + 1) % TLAS_SLOTS,
            None => 0,
        };
        let terrain_count = entries.len();
        let instance_count = terrain_count + proxy_count;
        let instance_bytes = instance_count * INSTANCE_DESC_BYTES;
        {
            let guard = ForeignDispatch::begin(context);
            let Some(list) = guard.command_list() else {
                return Err(AccelError::NoOpenList);
            };
            let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(|error| {
                redstone_gpu::GpuError::hresult("cast GraphicsCommandList4", &error)
            })?;

            self.ensure_instances(device, slot, instance_count)?;
            // Descriptors are pure data built before the instance buffer is borrowed mutably:
            // terrain keeps its sorted instance IDs and origin-only identity transforms, then
            // each proxy box follows as an opaque hit-group instance of the shared cube BLAS
            // with the scale+translate transform that maps the unit cube onto its AABB.
            let descriptors: Vec<TlasInstanceDesc> = {
                let cube_address = self
                    .cube_blas
                    .as_ref()
                    .map(|cube| cube.blas.gpu_virtual_address());
                let terrain = entries.iter().enumerate().map(|(index, (key, address))| {
                    let origin = self.scene.get(*key).map_or([0.0f32; 3], |section| {
                        [
                            section.origin[0] as f32,
                            section.origin[1] as f32,
                            section.origin[2] as f32,
                        ]
                    });
                    TlasInstanceDesc {
                        instance_id: index as u32,
                        transform: identity_instance_transform(origin),
                        address: *address,
                        hit_group: hit_group_for_key(*key),
                    }
                });
                let proxies =
                    self.entities
                        .iter()
                        .enumerate()
                        .map(|(index, proxy)| TlasInstanceDesc {
                            instance_id: (terrain_count + index) as u32,
                            transform: cube_instance_transform(proxy.min, proxy.max),
                            address: cube_address
                                .expect("cube BLAS is built before proxy instances"),
                            hit_group: HIT_GROUP_OPAQUE,
                        });
                terrain.chain(proxies).collect()
            };
            {
                let instances = self.tlas[slot].instances.as_mut().expect("instance buffer");
                {
                    let mut mapped = instances
                        .map(MapAccess::Write, 0, instance_bytes as u64)
                        .map_err(|source| AccelError::Upload {
                            what: "instance",
                            source,
                        })?;
                    write_instance_descs_transformed(mapped.as_mut_slice(), &descriptors);
                }
                instances.unmap();
            }
            // Upload the hit-attribute snapshot beside the instance descriptors. It is owned by
            // this TLAS slot and rewritten only when this slot is reused for a newer generation.
            // Proxy instances append six flat proxy face records each (tagged in the instance
            // table) after the terrain record stream; their entries also extend the instance
            // count root constant so the shader reads them instead of treating them as absent.
            upload_tlas_hit_attributes(
                device,
                &mut self.tlas[slot],
                &mut self.pending,
                self.tlas_serial,
                &entries,
                &self.entities,
                &self.gpu,
            )?;

            let inputs = tlas_inputs(
                self.tlas[slot]
                    .instances
                    .as_ref()
                    .expect("instance buffer")
                    .gpu_virtual_address(),
                instance_count as u32,
            );
            let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            // SAFETY: the inputs point at the live instance buffer; `prebuild` is an out-struct.
            unsafe {
                device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild);
            }
            if prebuild.ResultDataMaxSizeInBytes == 0 {
                return Err(AccelError::EmptyTlasPrebuild);
            }
            self.ensure_tlas(device, slot, &prebuild)?;
            let target = &self.tlas[slot];
            let tlas = target.tlas.as_ref().expect("tlas");
            let scratch = target.scratch.as_ref().expect("tlas scratch");
            let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                Inputs: inputs,
                DestAccelerationStructureData: tlas.gpu_virtual_address(),
                ScratchAccelerationStructureData: scratch.gpu_virtual_address(),
                ..Default::default()
            };
            // SAFETY: the list is open, the destination/scratch are live AS/UAV buffers, and the
            // instance buffer recorded above outlives the command.
            unsafe { list4.BuildRaytracingAccelerationStructure(&build, None) };
            uav_barrier(list, tlas.raw());
        }
        self.tlas[slot].instance_count = instance_count as u32;
        self.tlas[slot].proxy_instance_count = proxy_count as u32;
        self.tlas_active = Some(slot);
        self.tlas_dirty = false;
        self.tlas_serial += 1;
        counter!("rt.scene.tlas.built").inc();
        self.log_proxy_instances(proxy_count as u32, terrain_count as u32, slot as i32);
        self.try_rebuild_water_tlas(device, device5, context);
        Ok(())
    }

    /// Evidence line for the dynamic proxy instances in the main TLAS (first appearance, any
    /// switch between empty/non-empty, and every 600 builds while proxies are present).
    fn log_proxy_instances(&mut self, proxies: u32, terrain: u32, slot: i32) {
        let should_log = match self.logged_proxy_instances {
            None => proxies > 0,
            Some(previous) => {
                (previous == 0) != (proxies == 0) || (proxies > 0 && self.build_frames % 600 == 0)
            }
        };
        if should_log {
            evidence(format!(
                "[rt-path-trace] TLAS entity proxy instances: proxies={proxies} \
                 terrainInstances={terrain} totalInstances={} tlasSlot={slot} proxyTris={} \
                 hitGroup=opaque (shared {CUBE_TRIANGLES}-tri unit-cube BLAS, per-AABB \
                 scale+translate transforms; traced by primary/shadow/GI/reflection rays; flat \
                 tinted proxy payload in hit attributes t7/t8)",
                proxies + terrain,
                proxies * CUBE_TRIANGLES
            ));
        }
        self.logged_proxy_instances = Some(proxies);
    }

    /// Build the shared unit-cube BLAS used by every dynamic entity/particle proxy instance.
    ///
    /// Geometry: [`CUBE_VERTICES`] (24 positions, four per face) and [`CUBE_INDICES`] (six quads
    /// expanded exactly like terrain, 12 triangles). Flags: `D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE`
    /// so proxies never reach the cutout AnyHit shader and always use the SOLID hit group. Failure
    /// is a TLAS failure (previous slot stays active, the scene stays dirty and retries next
    /// frame); the scratch is retired through the existing gate.
    fn build_cube_blas(
        &mut self,
        device: &Device,
        device5: &ID3D12Device5,
        list4: &ID3D12GraphicsCommandList4,
        list: &ID3D12GraphicsCommandList,
    ) -> Result<GpuCubeBlas, AccelError> {
        let geometry = CpuGeometry {
            positions: CUBE_VERTICES.to_vec(),
            indices: CUBE_INDICES.to_vec(),
        };
        let vertex_bytes = (geometry.positions.len() * BLAS_VERTEX_STRIDE as usize) as u64;
        let index_bytes = (geometry.indices.len() * std::mem::size_of::<u32>()) as u64;
        let mut vb = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(BLAS_VERTEX_STRIDE as u32, vertex_bytes)?,
        )?;
        {
            let mut mapped = vb
                .map(MapAccess::Write, 0, vertex_bytes)
                .map_err(|source| AccelError::Upload {
                    what: "cube vertex",
                    source,
                })?;
            write_positions(mapped.as_mut_slice(), &geometry.positions);
        }
        vb.unmap();
        let mut ib = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(4, index_bytes)?,
        )?;
        {
            let mut mapped =
                ib.map(MapAccess::Write, 0, index_bytes)
                    .map_err(|source| AccelError::Upload {
                        what: "cube index",
                        source,
                    })?;
            write_indices(mapped.as_mut_slice(), &geometry.indices);
        }
        ib.unmap();

        let geometry_desc = blas_geometry(
            vb.gpu_virtual_address(),
            ib.gpu_virtual_address(),
            &geometry,
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE,
        );
        let inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
            NumDescs: 1,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: &geometry_desc,
            },
        };
        let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: the inputs point at a live geometry descriptor and `prebuild` is a correctly
        // sized out-struct.
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild);
        }
        if prebuild.ResultDataMaxSizeInBytes == 0 || prebuild.ScratchDataSizeInBytes == 0 {
            return Err(AccelError::EmptyBlasPrebuild);
        }
        let blas = Buffer::create(
            device,
            BufferUsage::from_raw(BufferUsage::RAYTRACING_ACCELERATION),
            BufferDescription::for_buffer(RAW_BUFFER_STRIDE, prebuild.ResultDataMaxSizeInBytes)?,
        )?;
        let scratch = Buffer::create(
            device,
            BufferUsage::from_raw(BufferUsage::UAV),
            BufferDescription::for_buffer(RAW_BUFFER_STRIDE, prebuild.ScratchDataSizeInBytes)?,
        )?;
        let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            Inputs: inputs,
            DestAccelerationStructureData: blas.gpu_virtual_address(),
            ScratchAccelerationStructureData: scratch.gpu_virtual_address(),
            ..Default::default()
        };
        // SAFETY: the list is open (guarded by the caller), both addresses belong to live buffers,
        // and the geometry descriptor outlives the call.
        unsafe { list4.BuildRaytracingAccelerationStructure(&build, None) };
        uav_barrier(list, blas.raw());
        // The scratch is dead after the build executes; the TLAS-serial gate keeps it alive until
        // a newer TLAS exists and the queue fence has passed.
        self.retire(vec![scratch]);
        evidence(format!(
            "[rt-path-trace] entity proxy cube BLAS built: faces={CUBE_FACES} \
             tris={CUBE_TRIANGLES} verts={} blasBytes={} (shared by every proxy instance)",
            geometry.positions.len(),
            prebuild.ResultDataMaxSizeInBytes
        ));
        Ok(GpuCubeBlas { vb, ib, blas })
    }

    /// Build the water TLAS and fold a failure into its own counter (the main TLAS stays active).
    fn try_rebuild_water_tlas(
        &mut self,
        device: &Device,
        device5: &ID3D12Device5,
        context: &mut CommandContext,
    ) {
        if let Err(error) = self.rebuild_water_tlas(device, device5, context) {
            self.water_tlas_failures += 1;
            if self.water_tlas_failures == 1 {
                evidence(format!("rt-water TLAS build FAILED: {error}"));
            }
        }
    }

    /// Grow/create the slot's instance buffer (old buffers are retired, never reset in place).
    fn ensure_instances(
        &mut self,
        device: &Device,
        slot: usize,
        count: usize,
    ) -> Result<(), AccelError> {
        let needed = count.max(1);
        if self.tlas[slot].instances.is_some() && self.tlas[slot].instance_capacity >= needed {
            return Ok(());
        }
        let mut capacity = self.tlas[slot].instance_capacity.max(256);
        while capacity < needed {
            capacity *= 2;
        }
        let buffer = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(
                INSTANCE_DESC_BYTES as u32,
                (capacity * INSTANCE_DESC_BYTES) as u64,
            )?,
        )?;
        if let Some(previous) = self.tlas[slot].instances.replace(buffer) {
            self.retire(vec![previous]);
        }
        self.tlas[slot].instance_capacity = capacity;
        Ok(())
    }

    /// Grow/create the slot's TLAS + scratch.
    fn ensure_tlas(
        &mut self,
        device: &Device,
        slot: usize,
        prebuild: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    ) -> Result<(), AccelError> {
        let needs_tlas = match &self.tlas[slot].tlas {
            Some(tlas) => tlas.size() < prebuild.ResultDataMaxSizeInBytes,
            None => true,
        };
        if needs_tlas {
            let tlas = Buffer::create(
                device,
                BufferUsage::from_raw(BufferUsage::RAYTRACING_ACCELERATION),
                BufferDescription::for_buffer(
                    RAW_BUFFER_STRIDE,
                    prebuild.ResultDataMaxSizeInBytes,
                )?,
            )?;
            if let Some(previous) = self.tlas[slot].tlas.replace(tlas) {
                self.retire(vec![previous]);
            }
        }
        let needs_scratch = match &self.tlas[slot].scratch {
            Some(scratch) => scratch.size() < prebuild.ScratchDataSizeInBytes,
            None => true,
        };
        if needs_scratch {
            let scratch = Buffer::create(
                device,
                BufferUsage::from_raw(BufferUsage::UAV),
                BufferDescription::for_buffer(RAW_BUFFER_STRIDE, prebuild.ScratchDataSizeInBytes)?,
            )?;
            if let Some(previous) = self.tlas[slot].scratch.replace(scratch) {
                self.retire(vec![previous]);
            }
        }
        Ok(())
    }

    /// The water TLAS: a second 4-slot family over layer-2 sections only.
    fn rebuild_water_tlas(
        &mut self,
        device: &Device,
        device5: &ID3D12Device5,
        context: &mut CommandContext,
    ) -> Result<(), AccelError> {
        let mut entries: Vec<(RtKey, u64)> = self
            .gpu
            .iter()
            .filter(|(key, _)| key.is_water())
            .map(|(key, section)| (*key, section.blas.gpu_virtual_address()))
            .collect();
        entries.sort_unstable_by_key(|(key, _)| *key);
        if entries.is_empty() {
            self.water_tlas_active = None;
            self.water_bounds = None;
            return Ok(());
        }
        let slot = match self.water_tlas_active {
            Some(active) => (active + 1) % TLAS_SLOTS,
            None => 0,
        };
        let instance_count = entries.len() as u32;
        let instance_bytes = entries.len() * INSTANCE_DESC_BYTES;
        {
            let guard = ForeignDispatch::begin(context);
            let Some(list) = guard.command_list() else {
                return Err(AccelError::NoOpenList);
            };
            let list4: ID3D12GraphicsCommandList4 = list.cast().map_err(|error| {
                redstone_gpu::GpuError::hresult("cast GraphicsCommandList4", &error)
            })?;

            self.ensure_water_instances(device, slot, entries.len())?;
            let descriptors: Vec<(u32, [f32; 3], u64, u32)> = entries
                .iter()
                .enumerate()
                .map(|(index, (key, address))| {
                    let origin = self.scene.get(*key).map_or([0.0f32; 3], |section| {
                        [
                            section.origin[0] as f32,
                            section.origin[1] as f32,
                            section.origin[2] as f32,
                        ]
                    });
                    (index as u32, origin, *address, hit_group_for_key(*key))
                })
                .collect();
            {
                let instances = self.water_tlas[slot]
                    .instances
                    .as_mut()
                    .expect("water instance buffer");
                {
                    let mut mapped = instances
                        .map(MapAccess::Write, 0, instance_bytes as u64)
                        .map_err(|source| AccelError::Upload {
                            what: "instance",
                            source,
                        })?;
                    write_instance_descs(mapped.as_mut_slice(), &descriptors);
                }
                instances.unmap();
            }
            upload_tlas_hit_attributes(
                device,
                &mut self.water_tlas[slot],
                &mut self.pending,
                self.tlas_serial,
                &entries,
                &[],
                &self.gpu,
            )?;

            let inputs = tlas_inputs(
                self.water_tlas[slot]
                    .instances
                    .as_ref()
                    .expect("water instance buffer")
                    .gpu_virtual_address(),
                instance_count,
            );
            let mut prebuild = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
            // SAFETY: as for the main TLAS query.
            unsafe {
                device5.GetRaytracingAccelerationStructurePrebuildInfo(&inputs, &mut prebuild);
            }
            if prebuild.ResultDataMaxSizeInBytes == 0 {
                return Err(AccelError::EmptyTlasPrebuild);
            }
            self.ensure_water_tlas(device, slot, &prebuild)?;
            let target = &self.water_tlas[slot];
            let tlas = target.tlas.as_ref().expect("water tlas");
            let scratch = target.scratch.as_ref().expect("water tlas scratch");
            let build = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                Inputs: inputs,
                DestAccelerationStructureData: tlas.gpu_virtual_address(),
                ScratchAccelerationStructureData: scratch.gpu_virtual_address(),
                ..Default::default()
            };
            // SAFETY: as for the main TLAS build.
            unsafe { list4.BuildRaytracingAccelerationStructure(&build, None) };
            uav_barrier(list, tlas.raw());
        }
        self.water_tlas[slot].instance_count = instance_count;
        self.water_tlas_active = Some(slot);
        self.water_bounds = water_family_bounds(&self.scene, entries.iter().map(|(key, _)| *key));
        if self.water_log_signature != Some(instance_count) {
            self.water_log_signature = Some(instance_count);
            let mut z_lo = f32::MAX;
            let mut z_hi = f32::MIN;
            for (key, _) in &entries {
                if let Some(section) = self.scene.get(*key) {
                    z_lo = z_lo.min(section.origin[2] as f32);
                    z_hi = z_hi.max(section.origin[2] as f32);
                }
            }
            let water_tris: u64 = entries
                .iter()
                .filter_map(|(key, _)| self.gpu.get(key))
                .map(|section| u64::from(section.triangles))
                .sum();
            evidence(format!(
                "[rt-water] TLAS rebuild: sections={} tris={} instances={} slot={} z=[{:.0}..{:.0}]",
                entries.len(),
                water_tris,
                instance_count,
                slot,
                z_lo,
                z_hi
            ));
        }
        Ok(())
    }

    fn ensure_water_instances(
        &mut self,
        device: &Device,
        slot: usize,
        count: usize,
    ) -> Result<(), AccelError> {
        let needed = count.max(1);
        if self.water_tlas[slot].instances.is_some()
            && self.water_tlas[slot].instance_capacity >= needed
        {
            return Ok(());
        }
        let mut capacity = self.water_tlas[slot].instance_capacity.max(256);
        while capacity < needed {
            capacity *= 2;
        }
        let buffer = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(
                INSTANCE_DESC_BYTES as u32,
                (capacity * INSTANCE_DESC_BYTES) as u64,
            )?,
        )?;
        if let Some(previous) = self.water_tlas[slot].instances.replace(buffer) {
            self.retire(vec![previous]);
        }
        self.water_tlas[slot].instance_capacity = capacity;
        Ok(())
    }

    fn ensure_water_tlas(
        &mut self,
        device: &Device,
        slot: usize,
        prebuild: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
    ) -> Result<(), AccelError> {
        let needs_tlas = match &self.water_tlas[slot].tlas {
            Some(tlas) => tlas.size() < prebuild.ResultDataMaxSizeInBytes,
            None => true,
        };
        if needs_tlas {
            let tlas = Buffer::create(
                device,
                BufferUsage::from_raw(BufferUsage::RAYTRACING_ACCELERATION),
                BufferDescription::for_buffer(
                    RAW_BUFFER_STRIDE,
                    prebuild.ResultDataMaxSizeInBytes,
                )?,
            )?;
            if let Some(previous) = self.water_tlas[slot].tlas.replace(tlas) {
                self.retire(vec![previous]);
            }
        }
        let needs_scratch = match &self.water_tlas[slot].scratch {
            Some(scratch) => scratch.size() < prebuild.ScratchDataSizeInBytes,
            None => true,
        };
        if needs_scratch {
            let scratch = Buffer::create(
                device,
                BufferUsage::from_raw(BufferUsage::UAV),
                BufferDescription::for_buffer(RAW_BUFFER_STRIDE, prebuild.ScratchDataSizeInBytes)?,
            )?;
            if let Some(previous) = self.water_tlas[slot].scratch.replace(scratch) {
                self.retire(vec![previous]);
            }
        }
        Ok(())
    }

    /// Queue a resource set for the three-condition retire gate.
    fn retire(&mut self, buffers: Vec<Buffer>) {
        self.pending.push(PendingFree {
            buffers,
            frames_left: PENDING_FREE_FRAMES,
            tlas_serial: self.tlas_serial,
        });
    }

    fn retire_section(&mut self, section: GpuSection) {
        self.retire(vec![section.vb, section.ib, section.blas]);
    }

    /// Release retired sets that satisfy frames + fence + newer-TLAS, counting what is held.
    ///
    /// The fence target is the latest value handed out by the device queue fence, not the
    /// previous one. Mid-frame readbacks (`rt::stats::read_rows` / `mask_stats`) submit their
    /// own short command lists on the same queue and interleave fence values between the
    /// frame's submissions, so `next_value() - 1` can be a finished readback while the newest
    /// frame is still in flight. The frozen oracle's `flushPendingFrees` checks
    /// `gCtx.queueFenceValue` directly (`pfGpuDone < pfSubmitFence`); this is the same check.
    fn flush_retire(&mut self, device: &Device) {
        let completed = device.fence().get_completed();
        let submitted = device.fence().next_value();
        let serial = self.tlas_serial;
        let mut held_fence = 0usize;
        let mut held_tlas = 0usize;
        self.pending.retain_mut(|pending| {
            match pending_free_hold(
                &mut pending.frames_left,
                completed,
                submitted,
                serial,
                pending.tlas_serial,
            ) {
                RetireHold::None => false,
                RetireHold::Frames => true,
                RetireHold::Fence => {
                    held_fence += 1;
                    true
                }
                RetireHold::TlasSerial => {
                    held_tlas += 1;
                    true
                }
            }
        });
        if (held_fence > 0 || held_tlas > 0) && self.build_frames % 600 == 0 {
            evidence(format!(
                "[rt-shadow] pending-free held: fence={held_fence} tlas={held_tlas} \
                 gpuDone={completed} submit={submitted} tlasSerial={serial} pending={}",
                self.pending.len()
            ));
        }
    }

    /// The exact oracle scene-evidence cadence.
    fn log_scene(&mut self) {
        let stats = self.stats();
        if stats.tlas_ready {
            if !self.logged_tlas_ready {
                self.logged_tlas_ready = true;
                evidence(format!(
                    "rt-shadow BLAS/TLAS built: sections={} built={} tris={} tlasSlot={} instances={}",
                    stats.sections,
                    stats.built_sections,
                    stats.triangles,
                    stats.tlas_slot,
                    stats.built_sections
                ));
            } else if self.build_frames % 600 == 0 {
                evidence(format!(
                    "rt-shadow scene: sections={} built={} tris={} tlasSlot={} tlasFail={}",
                    stats.sections,
                    stats.built_sections,
                    stats.triangles,
                    stats.tlas_slot,
                    stats.tlas_failures
                ));
            }
        } else if self.build_frames % 600 == 0 {
            evidence(format!(
                "rt-shadow scene: no TLAS yet (sections={}, tlasFail={}, waiting for chunk geometry)",
                stats.sections, stats.tlas_failures
            ));
        }
        if !self.logged_hit_attributes {
            let uploaded = {
                let binding = self.hit_attribute_binding();
                binding
                    .main
                    .map(|snapshot| ("main", snapshot))
                    .or_else(|| binding.water.map(|snapshot| ("water", snapshot)))
                    .filter(|(_, snapshot)| snapshot.face_count() > 0)
                    .map(|(family, snapshot)| {
                        format!(
                            "[rt-hit-attr] uploaded: family={family} instances={} faces={} \
                             bytes={} recordStride={} instanceStride={}",
                            snapshot.instance_count(),
                            snapshot.face_count(),
                            snapshot.data_bytes(),
                            HitAttributeTableView::DATA_STRIDE,
                            HitAttributeTableView::INSTANCE_STRIDE
                        )
                    })
            };
            if let Some(line) = uploaded {
                self.logged_hit_attributes = true;
                evidence(line);
            }
        }
    }
}

/// Conservative union of the water instances' section cubes.
///
/// Returns `None` when there are no instances or when any instance's CPU section is missing (in
/// that case the bounds cannot be proven to cover the family and the path tracer must skip
/// `WaterScene` entirely). Section bounds use the same full-cube convention as
/// [`RtScene::bounds_of`] / [`AccelScene::bounds`], so the union is a superset of the water
/// geometry rather than a tighter mesh AABB.
fn water_family_bounds(
    scene: &RtScene,
    keys: impl Iterator<Item = RtKey> + Clone,
) -> Option<SceneBounds> {
    if !keys.clone().all(|key| scene.get(key).is_some()) {
        return None;
    }
    scene.bounds_of(keys)
}

/// Build the per-instance table for one TLAS rebuild and return the total face count.
///
/// Entries follow the caller's sorted instance order, so table index == `InstanceID()`.
/// An instance without a sidecar gets `face_count == 0` (explicit "attributes absent").
fn build_hit_attribute_table(
    attribute_sets: &[Option<Arc<HitAttributeSet>>],
) -> Result<(Vec<HitAttributeInstance>, u64), AccelError> {
    let mut table = Vec::with_capacity(attribute_sets.len());
    let mut first_face = 0u64;
    for set in attribute_sets {
        let face_count = set.as_ref().map_or(0usize, |set| set.len());
        let face_count = u32::try_from(face_count).map_err(|_| AccelError::HitAttributeOverflow)?;
        table.push(HitAttributeInstance::new(
            u32::try_from(first_face).map_err(|_| AccelError::HitAttributeOverflow)?,
            face_count,
        ));
        first_face = first_face
            .checked_add(u64::from(face_count))
            .ok_or(AccelError::HitAttributeOverflow)?;
    }
    if first_face > u64::from(u32::MAX) {
        return Err(AccelError::HitAttributeOverflow);
    }
    Ok((table, first_face))
}

/// Ensure the slot owns attribute buffers large enough for `data_bytes` records and
/// `instance_count` table entries. Grown buffers replace the old ones through the retire gate.
fn ensure_tlas_hit_attribute_storage(
    device: &Device,
    slot: &mut TlasSlot,
    pending: &mut Vec<PendingFree>,
    tlas_serial: u64,
    data_bytes: u64,
    instance_count: usize,
) -> Result<(), AccelError> {
    const MIN_DATA_CAPACITY: u64 = 4096;
    const MIN_INSTANCE_CAPACITY: usize = 16;

    fn grown_capacity(current: u64, minimum: u64, needed: u64) -> u64 {
        let mut capacity = current.max(minimum);
        while capacity < needed {
            capacity = capacity.saturating_mul(2);
        }
        capacity
    }

    if slot.hit_attributes.is_none() {
        let data_capacity = grown_capacity(0, MIN_DATA_CAPACITY, data_bytes);
        let instance_capacity =
            grown_capacity(0, MIN_INSTANCE_CAPACITY as u64, instance_count as u64) as usize;
        let data = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(RAW_BUFFER_STRIDE, data_capacity)?,
        )?;
        let instances = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(
                HIT_ATTRIBUTE_INSTANCE_BYTES as u32,
                instance_capacity as u64 * HIT_ATTRIBUTE_INSTANCE_BYTES as u64,
            )?,
        )?;
        slot.hit_attributes = Some(TlasHitAttributes {
            data,
            data_capacity,
            data_bytes: 0,
            instances,
            instance_capacity,
            instance_count: 0,
            face_count: 0,
        });
    }
    let attributes = slot
        .hit_attributes
        .as_mut()
        .expect("hit attribute storage was just created");
    if attributes.data_capacity < data_bytes {
        let capacity = grown_capacity(attributes.data_capacity, MIN_DATA_CAPACITY, data_bytes);
        let data = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(RAW_BUFFER_STRIDE, capacity)?,
        )?;
        let previous = std::mem::replace(&mut attributes.data, data);
        attributes.data_capacity = capacity;
        pending.push(PendingFree {
            buffers: vec![previous],
            frames_left: PENDING_FREE_FRAMES,
            tlas_serial,
        });
    }
    if attributes.instance_capacity < instance_count {
        let capacity = grown_capacity(
            attributes.instance_capacity as u64,
            MIN_INSTANCE_CAPACITY as u64,
            instance_count as u64,
        ) as usize;
        let instances = Buffer::create(
            device,
            BufferUsage::UPLOAD,
            BufferDescription::for_buffer(
                HIT_ATTRIBUTE_INSTANCE_BYTES as u32,
                capacity as u64 * HIT_ATTRIBUTE_INSTANCE_BYTES as u64,
            )?,
        )?;
        let previous = std::mem::replace(&mut attributes.instances, instances);
        attributes.instance_capacity = capacity;
        pending.push(PendingFree {
            buffers: vec![previous],
            frames_left: PENDING_FREE_FRAMES,
            tlas_serial,
        });
    }
    attributes.data_bytes = data_bytes;
    attributes.instance_count =
        u32::try_from(instance_count).map_err(|_| AccelError::HitAttributeOverflow)?;
    attributes.face_count = u32::try_from(data_bytes / HIT_ATTRIBUTE_RECORD_BYTES as u64)
        .map_err(|_| AccelError::HitAttributeOverflow)?;
    Ok(())
}

/// Build the hit-attribute payload of the dynamic proxy instances that follows the terrain
/// records starting at `terrain_faces`.
///
/// Returns `(instance_entries, face_records, total_faces)`:
/// * one [`HitAttributeInstance::proxy`] entry per box, in `proxies` order, with
///   `first_face = terrain_faces + box_index * 6`, `face_count = 6`, the proxy tag in
///   `reserved[0]` and the box index in `reserved[1]`;
/// * six [`ProxyFaceRecord`]s per box in cube BLAS face order (`-X, +X, -Y, +Y, -Z, +Z`) carrying
///   the box colour, emission, kind and thickness and the world-axis face normal;
/// * `terrain_faces + proxies.len() * 6`.
fn build_proxy_attribute_payload(
    proxies: &[EntityProxy],
    terrain_faces: u64,
) -> Result<(Vec<HitAttributeInstance>, Vec<ProxyFaceRecord>, u64), AccelError> {
    let mut entries = Vec::with_capacity(proxies.len());
    let mut records = Vec::with_capacity(proxies.len() * HIT_ATTRIBUTE_PROXY_FACE_COUNT as usize);
    for (index, proxy) in proxies.iter().enumerate() {
        let first_face = terrain_faces
            .checked_add(records.len() as u64)
            .ok_or(AccelError::HitAttributeOverflow)?;
        let first_face = u32::try_from(first_face).map_err(|_| AccelError::HitAttributeOverflow)?;
        let box_index = u32::try_from(index).map_err(|_| AccelError::HitAttributeOverflow)?;
        entries.push(HitAttributeInstance::proxy(first_face, box_index));
        let thickness = proxy.thickness();
        for normal in HIT_ATTRIBUTE_PROXY_FACE_NORMALS {
            records.push(ProxyFaceRecord {
                color: proxy.color,
                emission: proxy.emission,
                normal,
                kind: proxy.kind,
                thickness,
            });
        }
    }
    let total_faces = terrain_faces
        .checked_add(records.len() as u64)
        .ok_or(AccelError::HitAttributeOverflow)?;
    Ok((entries, records, total_faces))
}

/// Upload one TLAS slot's hit-attribute snapshot (record stream + instance table).
///
/// Terrain instances keep their decoded face records in sorted `RtKey` order. Dynamic proxy cube
/// instances (`proxies`, main TLAS only, already in the same order as the instance descriptors
/// that follow the terrain instances) each append six [`ProxyFaceRecord`]s after the terrain
/// stream and get an instance-table entry tagged with
/// [`crate::hit_attributes::HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`]. The table is the shader's
/// `InstanceID + 1 -> (first_face, face_count)` map, so extending it with the proxy entries is
/// what makes the shader's main-instance count cover the proxy instances.
fn upload_tlas_hit_attributes(
    device: &Device,
    slot: &mut TlasSlot,
    pending: &mut Vec<PendingFree>,
    tlas_serial: u64,
    entries: &[(RtKey, u64)],
    proxies: &[EntityProxy],
    gpu: &HashMap<RtKey, GpuSection>,
) -> Result<u64, AccelError> {
    let attribute_sets: Vec<Option<Arc<HitAttributeSet>>> = entries
        .iter()
        .map(|(key, _)| gpu.get(key).and_then(|section| section.attributes.clone()))
        .collect();
    let (mut instance_table, terrain_faces) = build_hit_attribute_table(&attribute_sets)?;
    // Append one proxy instance entry + six face records per captured proxy box. `terrain_faces`
    // is the record offset where the proxy records start.
    let (proxy_entries, proxy_records, total_faces) =
        build_proxy_attribute_payload(proxies, terrain_faces)?;
    instance_table.extend(proxy_entries);
    let total_bytes = total_faces
        .checked_mul(HIT_ATTRIBUTE_RECORD_BYTES as u64)
        .ok_or(AccelError::HitAttributeOverflow)?;
    ensure_tlas_hit_attribute_storage(
        device,
        slot,
        pending,
        tlas_serial,
        total_bytes,
        instance_table.len(),
    )?;
    let attributes = slot
        .hit_attributes
        .as_mut()
        .expect("hit attribute storage was just ensured");
    let data_bytes = attributes.data_bytes;
    if data_bytes > 0 {
        {
            let mut mapped = attributes
                .data
                .map(MapAccess::Write, 0, data_bytes)
                .map_err(|source| AccelError::Upload {
                    what: "hit-attribute",
                    source,
                })?;
            let out = mapped.as_mut_slice();
            let mut offset = 0usize;
            for set in attribute_sets.iter().flatten() {
                let end = offset + set.byte_len();
                set.write_bytes(&mut out[offset..end]);
                offset = end;
            }
            for record in &proxy_records {
                record.encode(&mut out[offset..offset + HIT_ATTRIBUTE_RECORD_BYTES]);
                offset += HIT_ATTRIBUTE_RECORD_BYTES;
            }
            debug_assert_eq!(offset, out.len());
        }
        attributes.data.unmap();
    }
    {
        let instance_bytes = instance_table.len() * HIT_ATTRIBUTE_INSTANCE_BYTES;
        let mut mapped = attributes
            .instances
            .map(MapAccess::Write, 0, instance_bytes as u64)
            .map_err(|source| AccelError::Upload {
                what: "hit-attribute-instance",
                source,
            })?;
        encode_instance_table(&instance_table, mapped.as_mut_slice());
    }
    attributes.instances.unmap();
    Ok(total_faces)
}

/// Six `float3` positions as little-endian bytes.
fn write_positions(bytes: &mut [u8], positions: &[[f32; 3]]) {
    debug_assert_eq!(bytes.len(), positions.len() * BLAS_VERTEX_STRIDE as usize);
    for (index, position) in positions.iter().enumerate() {
        let base = index * BLAS_VERTEX_STRIDE as usize;
        for (axis, value) in position.iter().enumerate() {
            let offset = base + axis * 4;
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

/// `u32` indices as little-endian bytes.
fn write_indices(bytes: &mut [u8], indices: &[u32]) {
    debug_assert_eq!(bytes.len(), indices.len() * 4);
    for (index, value) in indices.iter().enumerate() {
        let offset = index * 4;
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
}

/// One TLAS instance descriptor: instance ID, row-major 3x4 affine transform, BLAS address and
/// `InstanceContributionToHitGroupIndex`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TlasInstanceDesc {
    /// Explicit `InstanceID()` (24-bit field). Terrain keeps its sorted index; dynamic proxy
    /// cubes follow the terrain instances so the hit-attribute instance table lines up.
    pub instance_id: u32,
    /// Row-major 3x4 affine transform: translation in columns `[0][3]`, `[1][3]`, `[2][3]`.
    pub transform: [f32; 12],
    /// BLAS GPU virtual address.
    pub address: u64,
    /// SBT hit-group record selected through `InstanceContributionToHitGroupIndex`.
    pub hit_group: u32,
}

/// Translation-only identity-rotation transform for a terrain section origin.
#[must_use]
pub const fn identity_instance_transform(origin: [f32; 3]) -> [f32; 12] {
    [
        1.0, 0.0, 0.0, origin[0], //
        0.0, 1.0, 0.0, origin[1], //
        0.0, 0.0, 1.0, origin[2],
    ]
}

/// Scale+translate transform mapping the shared unit cube `[0, 1]^3` (see [`CUBE_VERTICES`])
/// onto the world AABB `[min, max]`: row-major `sx,0,0,min.x / 0,sy,0,min.y / 0,0,sz,min.z`.
///
/// No rotation is involved, so the six cube-face normals in
/// [`crate::hit_attributes::HIT_ATTRIBUTE_PROXY_FACE_NORMALS`] are also the world-space normals of
/// the proxy box faces.
#[must_use]
pub const fn cube_instance_transform(min: [f32; 3], max: [f32; 3]) -> [f32; 12] {
    [
        max[0] - min[0],
        0.0,
        0.0,
        min[0],
        0.0,
        max[1] - min[1],
        0.0,
        min[1],
        0.0,
        0.0,
        max[2] - min[2],
        min[2],
    ]
}

/// Write a translated-identity instance descriptor per `(instance_id, world_origin, address,
/// hit_group)` tuple (the terrain form used by the existing tests and water TLAS).
fn write_instance_descs(bytes: &mut [u8], entries: &[(u32, [f32; 3], u64, u32)]) {
    debug_assert_eq!(bytes.len(), entries.len() * INSTANCE_DESC_BYTES);
    let transformed: Vec<TlasInstanceDesc> = entries
        .iter()
        .map(
            |(instance_id, origin, address, hit_group)| TlasInstanceDesc {
                instance_id: *instance_id,
                transform: identity_instance_transform(*origin),
                address: *address,
                hit_group: *hit_group,
            },
        )
        .collect();
    write_instance_descs_transformed(bytes, &transformed);
}

/// One `D3D12_RAYTRACING_INSTANCE_DESC` per [`TlasInstanceDesc`].
///
/// The 3x4 transform is row-major with the translation in `[0][3]`, `[1][3]`, `[2][3]`; the two
/// bitfield words are `InstanceID:24 | InstanceMask:8` and
/// `InstanceContributionToHitGroupIndex:24 | Flags:8`. Culling is disabled because Minecraft's
/// winding is not DXR's front-face convention (`dx12_rt_scene.cpp:1706-1707`).
fn write_instance_descs_transformed(bytes: &mut [u8], entries: &[TlasInstanceDesc]) {
    debug_assert_eq!(bytes.len(), entries.len() * INSTANCE_DESC_BYTES);
    for (instance, entry) in entries.iter().enumerate() {
        let base = instance * INSTANCE_DESC_BYTES;
        for (index, value) in entry.transform.iter().enumerate() {
            let offset = base + index * 4;
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let word1 = (entry.instance_id & 0x00FF_FFFF) | (0xFF << 24);
        let word2 = (entry.hit_group & 0x00FF_FFFF) | (INSTANCE_FLAG_CULL_DISABLE << 24);
        bytes[base + 48..base + 52].copy_from_slice(&word1.to_le_bytes());
        bytes[base + 52..base + 56].copy_from_slice(&word2.to_le_bytes());
        bytes[base + 56..base + 64].copy_from_slice(&entry.address.to_le_bytes());
    }
}

/// The BLAS triangle geometry for one decoded section.
fn blas_geometry(
    vertex_address: u64,
    index_address: u64,
    geometry: &CpuGeometry,
    flags: D3D12_RAYTRACING_GEOMETRY_FLAGS,
) -> D3D12_RAYTRACING_GEOMETRY_DESC {
    D3D12_RAYTRACING_GEOMETRY_DESC {
        Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES,
        Flags: flags,
        Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 {
            Triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: geometry.indices.len() as u32,
                VertexCount: geometry.positions.len() as u32,
                IndexBuffer: index_address,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: vertex_address,
                    StrideInBytes: BLAS_VERTEX_STRIDE,
                },
            },
        },
    }
}

/// The TLAS inputs over one instance buffer.
fn tlas_inputs(
    instance_address: u64,
    instance_count: u32,
) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL,
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE,
        NumDescs: instance_count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
            InstanceDescs: instance_address,
        },
    }
}

// The frozen oracle's numbers stay compile-time pinned even when a layer only reads them through
// `stats()`/`RT.md`.
const _: () = {
    assert!(AS_BYTE_ALIGNMENT == 256);
    assert!(FACE_STRIDE == 32);
    assert!(BLAS_BUILDS_PER_FRAME == 24);
    assert!(TLAS_SLOTS == 4);
    assert!(ENTITY_PROXY_CAPACITY as u32 == crate::rtpso::ENTITY_BOX_CAPACITY);
    assert!(ENTITY_PROXY_FLOATS as u32 == crate::rtpso::ENTITY_BOX_FLOATS);
    assert!(CUBE_FACES as usize == HIT_ATTRIBUTE_PROXY_FACE_NORMALS.len());
    assert!(CUBE_FACES as usize * 4 == CUBE_VERTICES.len());
    assert!(CUBE_TRIANGLES as usize * 3 == CUBE_INDICES.len());
    assert!(CUBE_TRIANGLES == CUBE_FACES * 2);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hit_attributes::HIT_ATTRIBUTE_PROXY_INSTANCE_TAG;

    #[test]
    fn retire_gate_requires_every_submitted_fence_and_a_newer_tlas() {
        // The frame-age lower bound is consumed one build call at a time.
        let mut frames = 2u8;
        assert_eq!(
            pending_free_hold(&mut frames, 100, 100, 5, 4),
            RetireHold::Frames
        );
        assert_eq!(frames, 1);
        assert_eq!(
            pending_free_hold(&mut frames, 100, 100, 5, 4),
            RetireHold::Frames
        );
        assert_eq!(frames, 0);
        // `completed == submitted - 1` is the regression this gate exists to reject: a finished
        // mid-frame readback fence must not stand in for the newest (still in-flight) frame.
        assert_eq!(
            pending_free_hold(&mut frames, 99, 100, 5, 4),
            RetireHold::Fence
        );
        // The active TLAS generation must be newer than the one current at retirement.
        assert_eq!(
            pending_free_hold(&mut frames, 100, 100, 4, 4),
            RetireHold::TlasSerial
        );
        assert_eq!(
            pending_free_hold(&mut frames, 100, 100, 3, 4),
            RetireHold::TlasSerial
        );
        // Only all three conditions together release the retired resources.
        assert_eq!(
            pending_free_hold(&mut frames, 100, 100, 5, 4),
            RetireHold::None
        );
        // Zero is the "no submission yet" sentinel; without a handed-out fence the fence check
        // is skipped, but the TLAS-generation check still applies.
        let mut fresh = 0u8;
        assert_eq!(pending_free_hold(&mut fresh, 0, 0, 5, 4), RetireHold::None);
        assert_eq!(
            pending_free_hold(&mut fresh, 0, 0, 4, 4),
            RetireHold::TlasSerial
        );
    }

    #[test]
    fn instance_descriptors_are_64_byte_translated_identity_transforms() {
        let entries = [
            (
                0u32,
                [16.0f32, 32.0, 48.0],
                0x0000_1111_2222_3330u64,
                HIT_GROUP_OPAQUE,
            ),
            (
                7u32,
                [-16.0, 0.0, 16.0],
                0x0000_4444_5555_6660u64,
                HIT_GROUP_CUTOUT,
            ),
        ];
        let mut bytes = [0u8; INSTANCE_DESC_BYTES * 2];
        write_instance_descs(&mut bytes, &entries);
        assert_eq!(bytes.len(), 128);
        let float_at = |offset: usize| {
            f32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        for (instance, (instance_id, origin, address, hit_group)) in entries.iter().enumerate() {
            let base = instance * INSTANCE_DESC_BYTES;
            assert_eq!(float_at(base), 1.0);
            assert_eq!(float_at(base + 4), 0.0);
            assert_eq!(float_at(base + 12), origin[0]);
            assert_eq!(float_at(base + 16), 0.0);
            assert_eq!(float_at(base + 20), 1.0);
            assert_eq!(float_at(base + 28), origin[1]);
            assert_eq!(float_at(base + 40), 1.0);
            assert_eq!(float_at(base + 44), origin[2]);
            let word1 = u32::from_le_bytes([
                bytes[base + 48],
                bytes[base + 49],
                bytes[base + 50],
                bytes[base + 51],
            ]);
            let word2 = u32::from_le_bytes([
                bytes[base + 52],
                bytes[base + 53],
                bytes[base + 54],
                bytes[base + 55],
            ]);
            assert_eq!(word1 & 0x00FF_FFFF, *instance_id);
            assert_eq!(word1 >> 24, 0xFF, "instance mask");
            assert_eq!(
                word2 & 0x00FF_FFFF,
                *hit_group,
                "InstanceContributionToHitGroupIndex"
            );
            assert_eq!(word2 >> 24, INSTANCE_FLAG_CULL_DISABLE);
            let observed = u64::from_le_bytes([
                bytes[base + 56],
                bytes[base + 57],
                bytes[base + 58],
                bytes[base + 59],
                bytes[base + 60],
                bytes[base + 61],
                bytes[base + 62],
                bytes[base + 63],
            ]);
            assert_eq!(observed, *address);
        }
    }

    #[test]
    fn cutout_sections_select_the_cutout_hit_group_and_non_opaque_blas_geometry() {
        // P-020d: section layer -> SBT hit-group contribution and BLAS geometry flag.
        let solid = RtKey::new(1, crate::scene::LAYER_SOLID);
        let cutout = RtKey::new(1, crate::scene::LAYER_CUTOUT);
        let water = RtKey::new(1, crate::scene::LAYER_TRANSLUCENT);
        assert_eq!(hit_group_for_key(solid), HIT_GROUP_OPAQUE);
        assert_eq!(hit_group_for_key(cutout), HIT_GROUP_CUTOUT);
        assert_eq!(
            hit_group_for_key(water),
            HIT_GROUP_OPAQUE,
            "translucent transport keeps the original hit group"
        );
        assert_eq!(
            geometry_flags_for_key(solid),
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
        );
        assert_eq!(
            geometry_flags_for_key(cutout),
            D3D12_RAYTRACING_GEOMETRY_FLAG_NONE
        );
        assert_eq!(
            geometry_flags_for_key(water),
            D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE
        );

        // The descriptor's 24-bit contribution field reaches word2 [55:52] (bytes 52..56) without
        // disturbing the cull-disable flag byte or the 64 B instance layout.
        let mut bytes = [0u8; INSTANCE_DESC_BYTES];
        write_instance_descs(
            &mut bytes,
            &[(3, [1.0, 2.0, 3.0], 0x1000, HIT_GROUP_CUTOUT)],
        );
        let word2 = u32::from_le_bytes([bytes[52], bytes[53], bytes[54], bytes[55]]);
        assert_eq!(word2 & 0x00FF_FFFF, HIT_GROUP_CUTOUT);
        assert_eq!(word2 >> 24, INSTANCE_FLAG_CULL_DISABLE);
        let word1 = u32::from_le_bytes([bytes[48], bytes[49], bytes[50], bytes[51]]);
        assert_eq!(word1 & 0x00FF_FFFF, 3);
        assert_eq!(word1 >> 24, 0xFF);
        assert_eq!(
            u64::from_le_bytes([
                bytes[56], bytes[57], bytes[58], bytes[59], bytes[60], bytes[61], bytes[62],
                bytes[63]
            ]),
            0x1000
        );
    }

    #[test]
    fn blas_geometry_is_opaque_only_for_non_cutout_sections() {
        let geometry = CpuGeometry {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            indices: vec![0, 1, 2],
        };
        let solid = blas_geometry(
            0x1000,
            0x2000,
            &geometry,
            geometry_flags_for_key(RtKey::new(1, crate::scene::LAYER_SOLID)),
        );
        let cutout = blas_geometry(
            0x1000,
            0x2000,
            &geometry,
            geometry_flags_for_key(RtKey::new(1, crate::scene::LAYER_CUTOUT)),
        );
        assert_eq!(solid.Flags, D3D12_RAYTRACING_GEOMETRY_FLAG_OPAQUE);
        assert_eq!(cutout.Flags, D3D12_RAYTRACING_GEOMETRY_FLAG_NONE);
        assert_eq!(solid.Type, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES);
        assert_eq!(cutout.Type, D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES);
    }

    #[test]
    fn positions_and_indices_are_little_endian_and_tightly_packed() {
        let positions = [[1.0f32, 2.0, 3.0], [-1.0, -2.0, -3.0]];
        let mut bytes = [0u8; 24];
        write_positions(&mut bytes, &positions);
        assert_eq!(
            f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            1.0
        );
        assert_eq!(
            f32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            -3.0
        );
        let indices = [0u32, 1, 2, 2, 3, 0];
        let mut bytes = [0u8; 24];
        write_indices(&mut bytes, &indices);
        assert_eq!(
            u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            0
        );
        assert_eq!(
            u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
            0
        );
        assert_eq!(
            u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            2
        );
    }

    #[test]
    fn a_fresh_scene_reports_zero_stats_and_no_tlas() {
        let scene = AccelScene::new();
        let stats = scene.stats();
        assert_eq!(stats.nodes, 0);
        assert_eq!(stats.sections, 0);
        assert_eq!(stats.built_sections, 0);
        assert_eq!(stats.triangles, 0);
        assert!(!stats.tlas_ready);
        assert_eq!(stats.tlas_slot, -1, "no active slot until a TLAS is built");
        assert_eq!(stats.tlas_failures, 0);
        assert_eq!(stats.decode_failures, 0);
        assert_eq!(
            stats.line(),
            "sections=0 built=0 tris=0 tlas=no",
            "the dx12RtStats contract"
        );
        assert!(scene.active_tlas().is_none());
        assert!(scene.bounds().is_none());
    }

    #[test]
    fn uploads_register_geometry_and_arm_the_tlas_rebuild() {
        let bytes = synthetic_section(3);
        let mut scene = AccelScene::new();
        scene
            .update_section(upload(RtKey::new(5, 0), &bytes))
            .expect("upload");
        let stats = scene.stats();
        assert_eq!(stats.nodes, 1);
        assert_eq!(stats.sections, 1);
        assert_eq!(stats.built_sections, 0, "no GPU build yet");
        assert_eq!(stats.accepted, 1);
        assert_eq!(stats.line(), "sections=1 built=0 tris=0 tlas=no");
        // Removing the node retires nothing yet (nothing was built) and clears the registry.
        assert!(scene.remove_section(5));
        assert_eq!(scene.stats().sections, 0);
        assert!(!scene.remove_section(5), "a second remove is a no-op");
    }

    #[test]
    fn water_and_main_instances_are_separated_by_the_scene_key() {
        // The split is a key-level rule; the GPU build filters on it (a water section never enters
        // the main TLAS instance list because `key.is_water()` is checked there).
        assert!(!RtKey::new(1, 0).is_water());
        assert!(!RtKey::new(1, 1).is_water());
        assert!(RtKey::new(1, 2).is_water());
        assert!(RtKey::new(1, 1).is_cutout());
        assert!(!RtKey::new(1, 0).is_cutout());
        assert!(!RtKey::new(1, 2).is_cutout());
    }

    #[test]
    fn hit_attribute_snapshot_views_are_absent_until_a_gpu_tlas_exists() {
        let bytes = synthetic_section(3);
        let key = RtKey::new(5, 0);
        let mut scene = AccelScene::new();
        let binding = scene.hit_attribute_binding();
        assert!(binding.main.is_none());
        assert!(binding.water.is_none());
        assert!(!binding.is_available());

        // CPU upload decodes the sidecar immediately; the GPU snapshot only exists after a build.
        scene.update_section(upload(key, &bytes)).expect("upload");
        let attributes = scene.hit_attributes(key).expect("CPU sidecar after upload");
        assert_eq!(attributes.len(), 3);
        assert_eq!(attributes.triangle_count(), 6);
        let binding = scene.hit_attribute_binding();
        assert!(binding.main.is_none());
        assert!(binding.water.is_none());
        assert_eq!(scene.stats().hit_attribute_faces, 0);
        assert_eq!(scene.stats().hit_attribute_instances, 0);
        assert_eq!(scene.stats().hit_attribute_bytes, 0);

        assert!(scene.remove_section(5));
        assert!(scene.hit_attributes(key).is_none());
        scene.reset();
        assert!(scene.hit_attribute_binding().main.is_none());
        assert!(scene.hit_attribute_binding().water.is_none());
    }

    #[test]
    fn hit_attribute_table_offsets_follow_instance_order_and_mark_absent_sets() {
        use crate::hit_attributes::FaceAttributes;

        let face = FaceAttributes {
            uv: [[0.0, 0.0]; 4],
            lightmap: [[0.0, 0.0]; 4],
            brightness: [1.0; 4],
            rgb: [1.0, 0.5, 0.25],
            normal: [0.0, 1.0, 0.0],
        };
        let two = Arc::new(HitAttributeSet::from_faces(vec![face, face]));
        let three = Arc::new(HitAttributeSet::from_faces(vec![face, face, face]));
        let (table, total_faces) =
            build_hit_attribute_table(&[Some(two), None, Some(three)]).expect("table");
        assert_eq!(total_faces, 5);
        assert_eq!(
            table,
            vec![
                HitAttributeInstance::new(0, 2),
                HitAttributeInstance::new(2, 0),
                HitAttributeInstance::new(2, 3),
            ]
        );
        let (empty, total) = build_hit_attribute_table(&[]).expect("empty table");
        assert!(empty.is_empty());
        assert_eq!(total, 0);
    }

    #[test]
    fn reset_drops_both_tlas_families() {
        let mut scene = AccelScene::new();
        scene.tlas_active = Some(0);
        scene.water_tlas_active = Some(0);
        scene.water_bounds = Some(SceneBounds {
            lower: [0.0, 0.0, 0.0],
            upper: [16.0, 16.0, 16.0],
        });
        assert!(scene.water_bounds().is_some());
        scene.reset();
        assert!(scene.tlas_active.is_none());
        assert!(
            scene.water_tlas_active.is_none(),
            "reset must not leave a water TLAS (or its attribute snapshot) active"
        );
        assert!(
            scene.water_bounds().is_none(),
            "reset must clear the conservative water-family bounds with the water TLAS"
        );
        assert!(scene.hit_attribute_binding().main.is_none());
        assert!(scene.hit_attribute_binding().water.is_none());
    }

    #[test]
    fn water_family_bounds_cover_every_section_cube_and_fail_closed() {
        let solid = synthetic_section(3);
        let water = synthetic_section(3);
        let mut rt_scene = RtScene::new();
        // A water section needs its node's SOLID palette cached first.
        rt_scene
            .update_section(upload(RtKey::new(5, 0), &solid))
            .expect("solid upload");
        let mut water_a = upload(RtKey::new(5, 2), &water);
        water_a.cx = 2;
        water_a.cy = -1;
        water_a.cz = 0;
        rt_scene.update_section(water_a).expect("water upload");
        let key_a = RtKey::new(5, 2);
        let bounds = water_family_bounds(&rt_scene, [key_a].into_iter()).expect("water bounds");
        // Full 16-world-unit section cube: a superset of the water geometry.
        assert_eq!(bounds.lower, [32.0, -16.0, 0.0]);
        assert_eq!(bounds.upper, [48.0, 0.0, 16.0]);

        // A second water section widens the union on every differing axis.
        rt_scene
            .update_section(upload(RtKey::new(6, 0), &solid))
            .expect("second node solid palette");
        let mut water_b = upload(RtKey::new(6, 2), &water);
        water_b.cx = 0;
        water_b.cy = 1;
        water_b.cz = 2;
        rt_scene
            .update_section(water_b)
            .expect("second water upload");
        let key_b = RtKey::new(6, 2);
        let union =
            water_family_bounds(&rt_scene, [key_a, key_b].into_iter()).expect("union water bounds");
        assert_eq!(union.lower, [0.0, -16.0, 0.0]);
        assert_eq!(union.upper, [48.0, 32.0, 48.0]);

        // Empty input or any missing section => unavailable bounds (fail closed: skip traces).
        assert!(water_family_bounds(&rt_scene, std::iter::empty()).is_none());
        assert!(water_family_bounds(&rt_scene, [key_a, RtKey::new(9, 2)].into_iter()).is_none());
        let mut scene = AccelScene::new();
        assert!(scene.water_bounds().is_none(), "no active water TLAS yet");
        scene.water_tlas_active = Some(0);
        scene.water_bounds = Some(union);
        assert_eq!(scene.water_bounds(), Some(union));
        scene.water_tlas_active = None;
        assert!(
            scene.water_bounds().is_none(),
            "inactive water TLAS must not report stale bounds"
        );
    }

    /// A synthetic packed section with `faces` records + one palette entry (the same shape the
    /// scene tests use).
    fn synthetic_section(faces: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; faces * FACE_STRIDE + 128];
        let palette_start = faces * FACE_STRIDE;
        for face in 0..faces {
            let offset = face * FACE_STRIDE;
            let base = u32::from(7u8 + (face % 2) as u8) | (7u32 << 8) | (7u32 << 16);
            bytes[offset..offset + 4].copy_from_slice(&base.to_le_bytes());
            bytes[offset + 4..offset + 8].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            bytes[offset + 20..offset + 24].copy_from_slice(&0u32.to_le_bytes());
        }
        let corners = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        for (corner, xyz) in corners.into_iter().enumerate() {
            let base = palette_start + corner * 32;
            for (axis, value) in xyz.into_iter().enumerate() {
                let offset = base + axis * 4;
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            bytes[base + 20..base + 24].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        bytes
    }

    fn upload<'a>(key: RtKey, bytes: &'a [u8]) -> SectionUpload<'a> {
        SectionUpload {
            key,
            cx: 0,
            cy: 0,
            cz: 0,
            vertex_bytes: bytes,
            vertex_stride: 32,
            vertex_count: (bytes.len() / 32) as i32,
            index_bytes: &[0, 0, 0, 0, 0, 0],
            index_count: 3,
            index32: false,
        }
    }

    /// One 16-float entity-box capture record in the Java/native layout:
    /// `(min.xyz, kind)`, `(max.xyz, 0)`, `(rgb, emission)`, `(prevCentre.xyz, hasPrev)`.
    fn box_record(
        min: [f32; 3],
        max: [f32; 3],
        kind: f32,
        color: [f32; 3],
        emission: f32,
        previous: [f32; 4],
    ) -> [f32; 16] {
        [
            min[0],
            min[1],
            min[2],
            kind,
            max[0],
            max[1],
            max[2],
            0.0,
            color[0],
            color[1],
            color[2],
            emission,
            previous[0],
            previous[1],
            previous[2],
            previous[3],
        ]
    }

    fn flat(records: &[[f32; 16]]) -> Vec<f32> {
        records.iter().flatten().copied().collect()
    }

    fn sample_box() -> [f32; 16] {
        box_record(
            [6.0, 5.0, 8.0],
            [7.0, 6.0, 9.0],
            ENTITY_PROXY_KIND_PARTICLE as f32,
            [0.10, 0.20, 1.00],
            0.10,
            [0.0; 4],
        )
    }

    #[test]
    fn entity_proxy_records_parse_only_valid_boxes_and_clamp_the_payload() {
        let proxy = EntityProxy::from_record(&sample_box()).expect("valid proxy box");
        assert_eq!(proxy.min, [6.0, 5.0, 8.0]);
        assert_eq!(proxy.max, [7.0, 6.0, 9.0]);
        assert_eq!(proxy.extents(), [1.0, 1.0, 1.0]);
        assert_eq!(proxy.thickness(), 1.0);
        assert_eq!(proxy.kind, ENTITY_PROXY_KIND_PARTICLE);
        assert_eq!(proxy.color, [0.10, 0.20, 1.00]);
        assert_eq!(proxy.emission, 0.10);

        // Short records, non-finite bounds, inverted and zero-extent boxes are rejected so no
        // degenerate instance is ever built.
        assert!(EntityProxy::from_record(&[0.0; 15]).is_none());
        let mut non_finite = sample_box();
        non_finite[0] = f32::NAN;
        assert!(EntityProxy::from_record(&non_finite).is_none());
        let mut nan_max = sample_box();
        nan_max[5] = f32::INFINITY;
        assert!(EntityProxy::from_record(&nan_max).is_none());
        let inverted = box_record(
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 1.0],
            0.0,
            [1.0; 3],
            0.0,
            [0.0; 4],
        );
        assert!(EntityProxy::from_record(&inverted).is_none());
        let degenerate = box_record(
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            0.0,
            [1.0; 3],
            0.0,
            [0.0; 4],
        );
        assert!(EntityProxy::from_record(&degenerate).is_none());

        // Kind, colour and emission are sanitized: kind clamps to the known range, colour to
        // [0, 1], emission to a finite non-negative value; a non-finite kind falls back to entity.
        let wild = box_record(
            [-1.0, -2.0, -3.0],
            [4.0, 5.0, 6.0],
            99.0,
            [-0.5, 2.0, 0.5],
            1.0e9,
            [0.0; 4],
        );
        let clamped = EntityProxy::from_record(&wild).expect("clamped proxy");
        assert_eq!(clamped.kind, ENTITY_PROXY_KIND_MAX);
        assert_eq!(clamped.color, [0.0, 1.0, 0.5]);
        assert_eq!(clamped.emission, 64.0);
        assert_eq!(clamped.thickness(), 5.0);
        let mut bad_kind = sample_box();
        bad_kind[3] = f32::NAN;
        bad_kind[11] = f32::NAN;
        let fallback = EntityProxy::from_record(&bad_kind).expect("fallback proxy");
        assert_eq!(fallback.kind, ENTITY_PROXY_KIND_ENTITY);
        assert_eq!(fallback.emission, 0.0);

        // The flat parser caps at the shared capacity and preserves order, dropping invalid
        // records.
        let mut records: Vec<[f32; 16]> = (0..(ENTITY_PROXY_CAPACITY + 8))
            .map(|index| {
                let x = index as f32;
                box_record(
                    [x, 0.0, 0.0],
                    [x + 0.5, 1.0, 1.0],
                    0.0,
                    [1.0; 3],
                    0.0,
                    [0.0; 4],
                )
            })
            .collect();
        records[1] = [f32::NAN; 16];
        let parsed = parse_entity_proxies(&flat(&records));
        assert_eq!(parsed.len(), ENTITY_PROXY_CAPACITY - 1);
        assert_eq!(parsed[0].min[0], 0.0);
        assert_eq!(
            parsed[1].min[0], 2.0,
            "the invalid record at index 1 is dropped"
        );
        assert_eq!(
            parsed.last().expect("last").min[0],
            (ENTITY_PROXY_CAPACITY - 1) as f32
        );
    }

    #[test]
    fn entity_proxy_capacity_and_kind_codes_cover_block_entities_and_held_items() {
        assert_eq!(ENTITY_PROXY_CAPACITY, 64);
        assert_eq!(
            ENTITY_PROXY_CAPACITY as u32,
            crate::rtpso::ENTITY_BOX_CAPACITY
        );
        assert_eq!(ENTITY_PROXY_KIND_MAX, 4);
        assert_eq!(ENTITY_PROXY_KIND_BLOCK_ENTITY, 3);
        assert_eq!(ENTITY_PROXY_KIND_HELD_ITEM, 4);

        // The two new capture kinds survive the record parser unchanged and do not fall into the
        // legacy entity/particle buckets.
        for kind in [ENTITY_PROXY_KIND_BLOCK_ENTITY, ENTITY_PROXY_KIND_HELD_ITEM] {
            let record = box_record(
                [1.0, 2.0, 3.0],
                [2.0, 3.0, 4.0],
                kind as f32,
                [0.5, 0.4, 0.3],
                0.2,
                [0.0; 4],
            );
            let proxy = EntityProxy::from_record(&record).expect("new proxy kind");
            assert_eq!(proxy.kind, kind);
            assert_eq!(proxy.emission, 0.2);
        }

        // All 64 slots are usable in capture order; a 65th record is dropped, never wrapped.
        let records: Vec<[f32; 16]> = (0..(ENTITY_PROXY_CAPACITY + 1))
            .map(|index| {
                let x = index as f32;
                box_record(
                    [x, 0.0, 0.0],
                    [x + 0.5, 1.0, 1.0],
                    (index % 5) as f32,
                    [1.0; 3],
                    0.0,
                    [0.0; 4],
                )
            })
            .collect();
        let parsed = parse_entity_proxies(&flat(&records));
        assert_eq!(parsed.len(), ENTITY_PROXY_CAPACITY);
        assert_eq!(parsed[63].min[0], 63.0);
        assert_eq!(parsed[63].kind, ENTITY_PROXY_KIND_BLOCK_ENTITY);
        assert!(parsed.iter().all(|proxy| proxy.min[0] < 64.0));
    }

    #[test]
    fn cube_instance_transform_maps_the_unit_cube_onto_the_proxy_aabb() {
        let min = [-1.0f32, 2.0, 3.0];
        let max = [1.0, 4.0, 7.0];
        let transform = cube_instance_transform(min, max);
        assert_eq!(
            transform,
            [2.0, 0.0, 0.0, -1.0, 0.0, 2.0, 0.0, 2.0, 0.0, 0.0, 4.0, 3.0]
        );
        let map = |point: [f32; 3]| {
            [
                transform[0] * point[0]
                    + transform[1] * point[1]
                    + transform[2] * point[2]
                    + transform[3],
                transform[4] * point[0]
                    + transform[5] * point[1]
                    + transform[6] * point[2]
                    + transform[7],
                transform[8] * point[0]
                    + transform[9] * point[1]
                    + transform[10] * point[2]
                    + transform[11],
            ]
        };
        // The eight corners of the unit cube map exactly onto the eight AABB corners.
        let mut corners = Vec::new();
        for x in [0.0f32, 1.0] {
            for y in [0.0f32, 1.0] {
                for z in [0.0f32, 1.0] {
                    corners.push(map([x, y, z]));
                }
            }
        }
        for corner in &corners {
            assert!(corner[0] == min[0] || corner[0] == max[0]);
            assert!(corner[1] == min[1] || corner[1] == max[1]);
            assert!(corner[2] == min[2] || corner[2] == max[2]);
        }
        for (axis, extent) in [2.0f32, 2.0, 4.0].into_iter().enumerate() {
            let lo = corners.iter().map(|c| c[axis]).fold(f32::MAX, f32::min);
            let hi = corners.iter().map(|c| c[axis]).fold(f32::MIN, f32::max);
            assert_eq!((lo, hi), (min[axis], min[axis] + extent));
        }
        // No rotation: the linear part is diagonal, so the six cube-face normals stay world-axis.
        for (index, value) in transform.iter().enumerate() {
            let row = index / 4;
            let column = index % 4;
            if column < 3 && row != column {
                assert_eq!(*value, 0.0, "transform[{index}] must be zero (no rotation)");
            }
        }
        assert_eq!(
            identity_instance_transform([16.0, 32.0, 48.0]),
            [
                1.0, 0.0, 0.0, 16.0, 0.0, 1.0, 0.0, 32.0, 0.0, 0.0, 1.0, 48.0
            ]
        );
    }

    #[test]
    fn cube_mesh_is_twelve_unit_triangles_with_six_quad_faces() {
        assert_eq!(CUBE_FACES, 6);
        assert_eq!(CUBE_TRIANGLES, 12);
        assert_eq!(CUBE_VERTICES.len(), 24);
        assert_eq!(CUBE_INDICES.len(), 36);
        for index in CUBE_INDICES {
            assert!((index as usize) < CUBE_VERTICES.len());
        }
        for vertex in CUBE_VERTICES {
            for axis in vertex {
                assert!(axis == 0.0 || axis == 1.0, "unit cube corner");
            }
        }
        // Each face is one of the six axis-aligned planes, in HIT_ATTRIBUTE_PROXY_FACE_NORMALS
        // order (-X, +X, -Y, +Y, -Z, +Z): the face's four corners share the plane coordinate.
        for (face, normal) in HIT_ATTRIBUTE_PROXY_FACE_NORMALS.iter().enumerate() {
            let axis = normal.iter().position(|value| *value != 0.0).expect("axis");
            let plane = if normal[axis] > 0.0 { 1.0 } else { 0.0 };
            for corner in 0..4 {
                let vertex = CUBE_VERTICES[face * 4 + corner];
                assert_eq!(
                    vertex[axis], plane,
                    "face {face} corner {corner} on its plane"
                );
            }
            // The two triangles of the quad reference corners [0,1,2] and [2,3,0].
            let vertex_base = (face * 4) as u32;
            let expected = [
                vertex_base,
                vertex_base + 1,
                vertex_base + 2,
                vertex_base + 2,
                vertex_base + 3,
                vertex_base,
            ];
            assert_eq!(&CUBE_INDICES[face * 6..face * 6 + 6], &expected);
        }
    }

    #[test]
    fn tlased_proxy_instances_follow_terrain_with_the_solid_hit_group_and_contiguous_ids() {
        // Terrain descriptors keep the existing per-key hit group; proxy cubes select the SOLID
        // opaque hit group (SBT contribution 0: ClosestHit only, no cutout AnyHit).
        let solid = RtKey::new(1, crate::scene::LAYER_SOLID);
        let cutout = RtKey::new(2, crate::scene::LAYER_CUTOUT);
        assert_eq!(HIT_GROUP_OPAQUE, 0);
        assert_eq!(HIT_GROUP_CUTOUT, 1);
        assert_eq!(crate::dxr::rtpso::PATH_TRACE_HIT_GROUP_RECORDS, 2);
        assert_eq!(hit_group_for_key(solid), HIT_GROUP_OPAQUE);
        assert_eq!(hit_group_for_key(cutout), HIT_GROUP_CUTOUT);

        let descriptors = [
            TlasInstanceDesc {
                instance_id: 0,
                transform: identity_instance_transform([16.0, 0.0, 0.0]),
                address: 0x1000,
                hit_group: hit_group_for_key(solid),
            },
            TlasInstanceDesc {
                instance_id: 1,
                transform: identity_instance_transform([32.0, 0.0, 0.0]),
                address: 0x2000,
                hit_group: hit_group_for_key(cutout),
            },
            TlasInstanceDesc {
                instance_id: 2,
                transform: cube_instance_transform([6.0, 5.0, 8.0], [7.0, 6.0, 9.0]),
                address: 0x9000,
                hit_group: HIT_GROUP_OPAQUE,
            },
            TlasInstanceDesc {
                instance_id: 3,
                transform: cube_instance_transform([0.0, 0.0, 0.0], [2.0, 1.0, 4.0]),
                address: 0x9000,
                hit_group: HIT_GROUP_OPAQUE,
            },
        ];
        let mut bytes = vec![0u8; descriptors.len() * INSTANCE_DESC_BYTES];
        write_instance_descs_transformed(&mut bytes, &descriptors);
        let f32_at = |offset: usize| {
            f32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
        };
        let u32_at = |offset: usize| {
            u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"))
        };
        let u64_at = |offset: usize| {
            u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8 bytes"))
        };
        for (slot, descriptor) in descriptors.iter().enumerate() {
            let base = slot * INSTANCE_DESC_BYTES;
            for (index, value) in descriptor.transform.iter().enumerate() {
                assert_eq!(
                    f32_at(base + index * 4),
                    *value,
                    "slot {slot} transform {index}"
                );
            }
            assert_eq!(u32_at(base + 48) & 0x00FF_FFFF, descriptor.instance_id);
            assert_eq!(u32_at(base + 48) >> 24, 0xFF, "instance mask");
            assert_eq!(u32_at(base + 52) & 0x00FF_FFFF, descriptor.hit_group);
            assert_eq!(u32_at(base + 52) >> 24, INSTANCE_FLAG_CULL_DISABLE);
            assert_eq!(u64_at(base + 56), descriptor.address);
        }
        // Proxy instances: scale+translate transform, the shared cube BLAS address and the
        // opaque SBT contribution (0) — never the cutout group.
        for slot in 2..4 {
            let base = slot * INSTANCE_DESC_BYTES;
            assert_eq!(u32_at(base + 52) & 0x00FF_FFFF, HIT_GROUP_OPAQUE);
            assert_eq!(u64_at(base + 56), 0x9000);
            let sx = f32_at(base);
            let sy = f32_at(base + 20);
            let sz = f32_at(base + 40);
            assert!(sx > 0.0 && sy > 0.0 && sz > 0.0);
            assert_eq!(f32_at(base + 4), 0.0);
            assert_eq!(f32_at(base + 16), 0.0);
        }
        assert_eq!(f32_at(2 * INSTANCE_DESC_BYTES + 12), 6.0);
        assert_eq!(f32_at(3 * INSTANCE_DESC_BYTES + 12), 0.0);
        assert_eq!(f32_at(3 * INSTANCE_DESC_BYTES + 40), 4.0);
    }

    #[test]
    fn proxy_hit_attribute_payload_maps_each_instance_to_six_tagged_face_records() {
        // Two proxies after 29 terrain faces: records [29..35) and [35..41); the instance table
        // entries carry the proxy tag so the shader classifies the hits as proxies, and each face
        // record carries colour/emission/kind/thickness plus the matching cube face normal.
        let first = EntityProxy::from_record(&sample_box()).expect("first proxy");
        let second = EntityProxy::from_record(&box_record(
            [-2.0, 0.0, 4.0],
            [0.0, 3.0, 5.0],
            ENTITY_PROXY_KIND_ITEM as f32,
            [0.80, 0.72, 0.46],
            0.0,
            [0.0; 4],
        ))
        .expect("second proxy");
        let (entries, records, total) =
            build_proxy_attribute_payload(&[first, second], 29).expect("payload");
        assert_eq!(total, 29 + 2 * 6);
        assert_eq!(entries.len(), 2);
        assert_eq!(records.len(), 12);
        assert_eq!(entries[0].first_face, 29);
        assert_eq!(entries[0].face_count, 6);
        assert_eq!(entries[0].reserved, [HIT_ATTRIBUTE_PROXY_INSTANCE_TAG, 0]);
        assert!(entries[0].is_proxy());
        assert_eq!(entries[1].first_face, 35);
        assert_eq!(entries[1].face_count, 6);
        assert_eq!(entries[1].reserved, [HIT_ATTRIBUTE_PROXY_INSTANCE_TAG, 1]);
        for (index, record) in records.iter().enumerate() {
            let box_index = index / 6;
            let face = index % 6;
            let proxy = [first, second][box_index];
            assert_eq!(record.color, proxy.color);
            assert_eq!(record.emission, proxy.emission);
            assert_eq!(record.kind, proxy.kind);
            assert_eq!(record.thickness, proxy.thickness());
            assert_eq!(record.normal, HIT_ATTRIBUTE_PROXY_FACE_NORMALS[face]);
        }
        // Encoding each record yields the exact 112 B layout the shader reads; the six face
        // records of one proxy differ only in the normal row's xyz words.
        let mut encoded: Vec<u8> = Vec::new();
        for record in &records[..6] {
            let mut bytes = [0u8; HIT_ATTRIBUTE_RECORD_BYTES];
            record.encode(&mut bytes);
            encoded.extend_from_slice(&bytes);
        }
        assert_eq!(encoded.len(), 6 * 112);
        for face in 0..6 {
            let base = face * 112;
            let read = |offset: usize| {
                f32::from_le_bytes(
                    encoded[base + offset..base + offset + 4]
                        .try_into()
                        .unwrap(),
                )
            };
            assert_eq!(read(0), first.thickness());
            assert_eq!(read(80), first.color[0]);
            assert_eq!(read(92), first.emission);
            assert_eq!(read(108), first.kind as f32);
            assert_eq!(
                [read(96), read(100), read(104)],
                HIT_ATTRIBUTE_PROXY_FACE_NORMALS[face]
            );
        }
        // Empty proxy set: no extra entries, no records, total faces unchanged.
        let (entries, records, total) =
            build_proxy_attribute_payload(&[], 29).expect("empty payload");
        assert!(entries.is_empty());
        assert!(records.is_empty());
        assert_eq!(total, 29);
    }

    #[test]
    fn entity_proxy_revision_rebuild_dirty_and_expiry_are_change_driven() {
        let mut scene = AccelScene::new();
        assert_eq!(scene.entity_proxy_count(), 0);
        assert_eq!(scene.entity_proxy_generation(), 0);
        assert!(!scene.tlas_rebuild_pending());
        assert!(
            !scene.set_entity_proxies(&[], 0),
            "empty -> empty is not a change"
        );
        assert!(!scene.tlas_rebuild_pending());

        let one = flat(&[sample_box()]);
        assert!(scene.set_entity_proxies(&one, 1), "first box is a change");
        assert_eq!(scene.entity_proxy_count(), 1);
        assert_eq!(scene.entity_proxy_generation(), 1);
        assert!(
            scene.tlas_rebuild_pending(),
            "a geometry change arms the TLAS rebuild"
        );
        assert_eq!(scene.entity_upload_revision(), 1);

        // Simulate a completed TLAS rebuild: the dirty flag clears, then repeated keep-alive
        // uploads with the same revision stay clean (no parse, no rebuild).
        scene.tlas_dirty = false;
        assert!(!scene.set_entity_proxies(&one, 1));
        assert!(!scene.tlas_rebuild_pending());
        assert_eq!(scene.entity_proxy_generation(), 1);

        // A new revision that only changes word3 (previous AABB centre / valid flag) parses to an
        // identical proxy set: no rebuild is armed, but the revision is recorded.
        let mut moved_metadata = sample_box();
        moved_metadata[12] = 6.5;
        moved_metadata[13] = 5.5;
        moved_metadata[14] = 8.5;
        moved_metadata[15] = 1.0;
        assert!(!scene.set_entity_proxies(&flat(&[moved_metadata]), 2));
        assert_eq!(scene.entity_upload_revision(), 2);
        assert!(!scene.tlas_rebuild_pending());
        assert_eq!(scene.entity_proxy_generation(), 1);

        // A real bounds change under a new revision replaces the proxy set and arms the rebuild.
        let moved = box_record(
            [6.0, 5.0, 8.0],
            [7.0, 6.5, 9.0],
            ENTITY_PROXY_KIND_PARTICLE as f32,
            [0.10, 0.20, 1.00],
            0.10,
            [0.0; 4],
        );
        assert!(scene.set_entity_proxies(&flat(&[moved]), 3));
        assert_eq!(scene.entity_proxy_generation(), 2);
        assert!(scene.tlas_rebuild_pending());
        assert_eq!(scene.entity_proxies()[0].max[1], 6.5);

        // A colour-only change also changes the shader payload of the TLAS slot snapshot, so it
        // must arm a rebuild.
        scene.tlas_dirty = false;
        let recoloured = box_record(
            [6.0, 5.0, 8.0],
            [7.0, 6.5, 9.0],
            ENTITY_PROXY_KIND_PARTICLE as f32,
            [0.90, 0.20, 0.10],
            0.10,
            [0.0; 4],
        );
        assert!(scene.set_entity_proxies(&flat(&[recoloured]), 4));
        assert!(scene.tlas_rebuild_pending());
        assert_eq!(scene.entity_proxy_generation(), 3);
        scene.tlas_dirty = false;

        // An empty upload under a new revision clears every proxy and arms one rebuild; repeating
        // the empty upload with the same revision stays clean.
        assert!(scene.set_entity_proxies(&[], 5));
        assert_eq!(scene.entity_proxy_count(), 0);
        assert_eq!(scene.entity_proxy_generation(), 4);
        assert!(scene.tlas_rebuild_pending());
        scene.tlas_dirty = false;
        assert!(!scene.set_entity_proxies(&[], 5));
        assert!(!scene.tlas_rebuild_pending());
        assert_eq!(scene.entity_proxy_generation(), 4);

        // Keep-alive age: with proxies retained, each build call ages them; a fresh upload resets
        // the age; without one the boxes expire after ENTITY_PROXY_STALE_BUILDS builds and arm a
        // rebuild that removes their instances from the main TLAS.
        assert!(scene.set_entity_proxies(&one, 6));
        assert_eq!(scene.entity_proxy_count(), 1);
        scene.tlas_dirty = false;
        for _ in 0..60 {
            assert!(
                !scene.age_entity_proxies(),
                "still inside the keep-alive window"
            );
        }
        // A repeated upload (same revision) is a keep-alive: it resets the age without a rebuild.
        assert!(!scene.set_entity_proxies(&one, 6));
        assert!(!scene.tlas_rebuild_pending());
        for _ in 0..ENTITY_PROXY_STALE_BUILDS {
            assert!(
                !scene.age_entity_proxies(),
                "still inside the keep-alive window"
            );
        }
        assert_eq!(
            scene.entity_proxy_count(),
            1,
            "not expired before the limit"
        );
        assert!(scene.age_entity_proxies(), "expires at the limit");
        assert_eq!(scene.entity_proxy_count(), 0);
        assert!(
            scene.tlas_rebuild_pending(),
            "expiry arms the removing rebuild"
        );
        assert_eq!(scene.entity_proxy_generation(), 6);
        assert!(!scene.age_entity_proxies(), "nothing left to expire");
    }
}
