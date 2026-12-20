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
    HIT_ATTRIBUTE_INSTANCE_BYTES, HIT_ATTRIBUTE_RECORD_BYTES, HitAttributeInstance,
    HitAttributeSet, encode_instance_table,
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
    /// Active main TLAS snapshot (SOLID/CUTOUT, plus any future non-water instances).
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
        self.tlas_dirty = true;
        self.tlas_serial += 1;
        counter!("rt.scene.reset").inc();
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
        if entries.is_empty() {
            self.tlas_active = None;
            self.tlas_dirty = false;
            self.tlas_serial += 1;
            self.try_rebuild_water_tlas(device, device5, context);
            return Ok(());
        }

        let slot = match self.tlas_active {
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

            self.ensure_instances(device, slot, entries.len())?;
            // Origins are read before the instance buffer is borrowed mutably: the descriptor
            // bytes are pure data, the buffer write is the only GPU-adjacent step.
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
                let instances = self.tlas[slot].instances.as_mut().expect("instance buffer");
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
            // Upload the hit-attribute snapshot beside the instance descriptors. It is owned by
            // this TLAS slot and rewritten only when this slot is reused for a newer generation.
            upload_tlas_hit_attributes(
                device,
                &mut self.tlas[slot],
                &mut self.pending,
                self.tlas_serial,
                &entries,
                &self.gpu,
            )?;

            let inputs = tlas_inputs(
                self.tlas[slot]
                    .instances
                    .as_ref()
                    .expect("instance buffer")
                    .gpu_virtual_address(),
                instance_count,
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
        self.tlas[slot].instance_count = instance_count;
        self.tlas_active = Some(slot);
        self.tlas_dirty = false;
        self.tlas_serial += 1;
        counter!("rt.scene.tlas.built").inc();
        self.try_rebuild_water_tlas(device, device5, context);
        Ok(())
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

/// Upload one TLAS slot's hit-attribute snapshot (record stream + instance table).
fn upload_tlas_hit_attributes(
    device: &Device,
    slot: &mut TlasSlot,
    pending: &mut Vec<PendingFree>,
    tlas_serial: u64,
    entries: &[(RtKey, u64)],
    gpu: &HashMap<RtKey, GpuSection>,
) -> Result<u64, AccelError> {
    let attribute_sets: Vec<Option<Arc<HitAttributeSet>>> = entries
        .iter()
        .map(|(key, _)| gpu.get(key).and_then(|section| section.attributes.clone()))
        .collect();
    let (instance_table, total_faces) = build_hit_attribute_table(&attribute_sets)?;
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

/// One `D3D12_RAYTRACING_INSTANCE_DESC` per `(instance_id, world_origin, blas_address, hit_group)`.
///
/// The 3x4 transform is row-major with the translation in `[0][3]`, `[1][3]`, `[2][3]`; the two
/// bitfield words are `InstanceID:24 | InstanceMask:8` and
/// `InstanceContributionToHitGroupIndex:24 | Flags:8`. Culling is disabled because Minecraft's
/// winding is not DXR's front-face convention (`dx12_rt_scene.cpp:1706-1707`).
fn write_instance_descs(bytes: &mut [u8], entries: &[(u32, [f32; 3], u64, u32)]) {
    debug_assert_eq!(bytes.len(), entries.len() * INSTANCE_DESC_BYTES);
    for (instance, (instance_id, origin, address, hit_group)) in entries.iter().enumerate() {
        let base = instance * INSTANCE_DESC_BYTES;
        let transform = [
            1.0f32, 0.0, 0.0, origin[0], //
            0.0, 1.0, 0.0, origin[1], //
            0.0, 0.0, 1.0, origin[2],
        ];
        for (index, value) in transform.iter().enumerate() {
            let offset = base + index * 4;
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let word1 = (instance_id & 0x00FF_FFFF) | (0xFF << 24);
        let word2 = (hit_group & 0x00FF_FFFF) | (INSTANCE_FLAG_CULL_DISABLE << 24);
        bytes[base + 48..base + 52].copy_from_slice(&word1.to_le_bytes());
        bytes[base + 52..base + 56].copy_from_slice(&word2.to_le_bytes());
        bytes[base + 56..base + 64].copy_from_slice(&address.to_le_bytes());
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
};

#[cfg(test)]
mod tests {
    use super::*;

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
        scene.reset();
        assert!(scene.tlas_active.is_none());
        assert!(
            scene.water_tlas_active.is_none(),
            "reset must not leave a water TLAS (or its attribute snapshot) active"
        );
        assert!(scene.hit_attribute_binding().main.is_none());
        assert!(scene.hit_attribute_binding().water.is_none());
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
}
