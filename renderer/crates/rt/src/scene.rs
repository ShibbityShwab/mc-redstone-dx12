//! The CPU half of the W4.1 RT scene: the Java upload contract and the 26.4 packed decode.
//!
//! This module owns **no GPU object**. A chunk-worker thread calls
//! [`RtScene::update_section`] with the raw bytes the Java `Dx12RtScene.uploadSection` has; the
//! decoder turns the 26.4 *packed face* stream into `float3` vertices + `u32` quad indices and the
//! section's world origin, and the render thread's build step ([`crate::accel`]) uploads it into a
//! BLAS. That split is deliberate: the oracle allocated the vertex/index buffers from the worker
//! thread (`dx12_rt_scene.cpp:1216-1243`), while the Rust bridge holds one process-wide mutex, so
//! decode-on-upload and allocate-on-build keeps the lock hold short and every D3D12 call on the
//! render thread.
//!
//! # The Java contract (frozen, do not "improve")
//!
//! ```text
//! dx12RtUpdateSection(node, layer, cx, cy, cz, vertexBuffer, vertexStride, vertexCount,
//!                     indexBuffer, indexCount, index32)
//! ```
//!
//! * `vertexBuffer` is a direct `ByteBuffer` holding the packed terrain stream, **not** a vertex
//!   array. `vertexStride` is `ChunkSectionLayer.vertexBufferFaceSize()` = 32 B per face record
//!   for SOLID/CUTOUT, and `vertexCount` is `packedBytes / 32` — an upper bound that also counts
//!   the trailing baked palette (`Dx12RtScene.java:214-234`). The real face count is recovered by
//!   [`crate::packed_vertex::scan_face_count`]; `vertexCount` is never used as one.
//! * `indexBuffer` is a shared 6-byte placeholder and its contents are never read (the decoders
//!   synthesise the quad indices); only a non-null buffer with `indexCount >= 3` is required.
//! * `layer` is `ChunkSectionLayer.ordinal()`: 0 SOLID, 1 CUTOUT, 2 TRANSLUCENT. Only 2 is special:
//!   its stream carries faces only and must be decoded with the node's cached SOLID palette
//!   (`dx12_rt_scene.cpp:1081-1100`).
//! * `node` is `SectionPos.asLong()`; `(node, layer)` is the scene key and the world origin is
//!   `(cx, cy, cz) * 16`.
//!
//! # Evidence and failure rules (ported from the oracle)
//!
//! The first accepted section logs its decoded shape **and** the bounds the old broken
//! "reinterpret the packed bytes as float3 at 32 B stride" read would have produced
//! (`dx12_rt_scene.cpp:1163-1211`); the two lines together are the mechanism proof of
//! `VERTEX-DECODE.md`. A missing palette, a non-face stream, a bad baked index or < 99 % of
//! corners outside `[-1, 17]³` is a rejection with a typed reason, never a fallback.

use std::collections::HashMap;
use std::sync::Arc;

use crate::glass::GlassSet;
use crate::hit_attributes::HitAttributeSet;
use crate::materials::{MaterialStore, MaterialView};
use crate::packed_vertex::{self, DecodeError};

/// Bytes per packed terrain face record (the oracle's live face stride).
pub const FACE_STRIDE: usize = packed_vertex::FACE_STRIDE;

/// World units per chunk section.
pub const SECTION_WORLD_SIZE: i32 = 16;

/// The SOLID layer ordinal (`ChunkSectionLayer.SOLID.ordinal()`).
pub const LAYER_SOLID: i32 = 0;

/// The CUTOUT layer ordinal (`ChunkSectionLayer.CUTOUT.ordinal()`): alpha-tested terrain/leaves.
pub const LAYER_CUTOUT: i32 = 1;

/// The TRANSLUCENT layer ordinal (`ChunkSectionLayer.TRANSLUCENT.ordinal()`).
pub const LAYER_TRANSLUCENT: i32 = 2;

/// One scene key: a section node plus its render layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RtKey {
    /// `SectionPos.asLong()`.
    pub node: i64,
    /// `ChunkSectionLayer.ordinal()`.
    pub layer: i32,
}

impl RtKey {
    /// A key for `node` and `layer`.
    pub const fn new(node: i64, layer: i32) -> Self {
        Self { node, layer }
    }

    /// Whether this key is the TRANSLUCENT (water) layer.
    pub const fn is_water(self) -> bool {
        self.layer == LAYER_TRANSLUCENT
    }

    /// Whether this key is the CUTOUT (alpha-tested) layer (P-020d).
    ///
    /// Java uploads `ChunkSectionLayer.ordinal()` as the layer: 0 SOLID, 1 CUTOUT, 2 TRANSLUCENT.
    /// A CUTOUT section's faces must stay alpha-tested in the ray tracer; SOLID faces remain fully
    /// opaque and TRANSLUCENT faces keep their separate dielectric transport (not this test).
    pub const fn is_cutout(self) -> bool {
        self.layer == LAYER_CUTOUT
    }

    /// Whether this key is SOLID (fully opaque, never alpha-tested).
    pub const fn is_solid(self) -> bool {
        self.layer == LAYER_SOLID
    }
}

/// One `dx12RtUpdateSection` call, already bounded by the JNI layer.
///
/// [`Self::vertex_bytes`] is exactly `min(stride * count, direct-buffer capacity)`, the byte range
/// the frozen bridge hands the decoder (`jni_bridge_p68.cpp:48-51`). [`Self::index_bytes`] is
/// carried for the ABI's non-null check and is otherwise ignored.
#[derive(Debug, Clone, Copy)]
pub struct SectionUpload<'a> {
    /// Scene key.
    pub key: RtKey,
    /// Section x (block coordinates / 16).
    pub cx: i32,
    /// Section y.
    pub cy: i32,
    /// Section z.
    pub cz: i32,
    /// The packed terrain bytes.
    pub vertex_bytes: &'a [u8],
    /// The Java-provided stride (32 in 26.4).
    pub vertex_stride: i32,
    /// The Java-provided record-count upper bound.
    pub vertex_count: i32,
    /// The placeholder index bytes (never decoded).
    pub index_bytes: &'a [u8],
    /// Java's index count (>= 3).
    pub index_count: i32,
    /// Java's index width flag.
    pub index32: bool,
}

impl SectionUpload<'_> {
    /// The section's world origin (`(cx, cy, cz) * 16`).
    pub const fn origin(&self) -> [i32; 3] {
        [
            self.cx * SECTION_WORLD_SIZE,
            self.cy * SECTION_WORLD_SIZE,
            self.cz * SECTION_WORLD_SIZE,
        ]
    }
}

/// Decoded CPU geometry for one section, uploaded to a BLAS on the render thread.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuGeometry {
    /// Tightly packed `float3` positions (stride 12).
    pub positions: Vec<[f32; 3]>,
    /// `u32` quad indices (two triangles per face).
    pub indices: Vec<u32>,
}

/// One registered section (CPU state; GPU state is [`crate::accel`]'s).
#[derive(Debug, Clone)]
pub struct RtSection {
    /// Scene key.
    pub key: RtKey,
    /// Section origin in world blocks.
    pub origin: [i32; 3],
    /// Packed face records recovered from the stream.
    pub faces: u32,
    /// Decoded triangles (two per face).
    pub triangles: u32,
    /// Native-owned per-face hit attributes from the same packed stream (P-020b).
    ///
    /// Retained independently of [`Self::geometry`]: taking the geometry for a BLAS upload (or
    /// restoring it after a failed build) never drops or re-decodes the attribute sidecar. The
    /// accel layer keeps the same `Arc` beside the built BLAS and uploads it into the per-TLAS-slot
    /// attribute snapshot.
    pub attributes: Option<Arc<HitAttributeSet>>,
    /// Decoded geometry, or `None` once the build step has uploaded it.
    pub geometry: Option<CpuGeometry>,
    /// Layer-2 geometry kept for glass classification after the BLAS upload.
    ///
    /// The material grid for a node can arrive *after* the translucent section (Java calls
    /// `uploadMaterialGrid` after `dx12RtUpdateSection`), so the classifier needs the CPU positions
    /// even though the build step has taken `geometry`. Only water sections keep this copy.
    pub glass_source: Option<CpuGeometry>,
    /// Bumped on every successful upload (the build step can log changes).
    pub revision: u64,
}

impl RtSection {
    /// Whether the geometry is still waiting for a BLAS upload.
    pub const fn needs_upload(&self) -> bool {
        self.geometry.is_some()
    }
}

/// Axis-aligned world bounds of the built sections.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneBounds {
    /// Component-wise minimum.
    pub lower: [f32; 3],
    /// Component-wise maximum.
    pub upper: [f32; 3],
}

/// CPU scene counters the build step folds into its statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SceneCounters {
    /// Distinct section nodes.
    pub nodes: u32,
    /// Registered `(node, layer)` sections.
    pub sections: u32,
    /// Successfully decoded uploads.
    pub accepted: u32,
    /// Rejected uploads (decode/stride/palette failures).
    pub rejected: u32,
    /// Total decoded triangles in the registered sections.
    pub triangles: u64,
}

/// A rejected `dx12RtUpdateSection` upload.
#[derive(Debug, thiserror::Error)]
pub enum SceneError {
    /// The oracle's "RT section 几何为空" branch: no bytes, or fewer than 3 records/indices.
    #[error(
        "RT section geometry is empty (bytes={bytes}, vertexCount={vertex_count}, indexCount={index_count})"
    )]
    EmptyGeometry {
        /// Bytes handed to the decoder.
        bytes: usize,
        /// Java's record-count upper bound.
        vertex_count: i32,
        /// Java's index count.
        index_count: i32,
    },
    /// The oracle's "RT section 顶点 stride 过小" branch.
    #[error("RT section vertex stride {stride} is smaller than 12")]
    StrideTooSmall {
        /// Java's stride.
        stride: i32,
    },
    /// A TRANSLUCENT upload arrived before its node's SOLID palette was captured.
    #[error("RT water section (node {node}) has no baked-quad palette yet")]
    WaterWithoutPalette {
        /// The node whose palette is missing.
        node: i64,
    },
    /// The bytes are not a decodable 26.4 packed terrain stream.
    #[error("RT section is not the packed 26.4 terrain format: {source}")]
    Decode {
        /// The decoder's typed rejection.
        #[from]
        source: DecodeError,
    },
}

/// The CPU RT scene: registered sections plus the per-node baked-quad palette cache.
#[derive(Debug, Default)]
pub struct RtScene {
    sections: HashMap<RtKey, RtSection>,
    /// Trailing baked palette of each node's SOLID/CUTOUT stream, for its TRANSLUCENT layer.
    palettes: HashMap<i64, Vec<u8>>,
    counters: SceneCounters,
    revision: u64,
    logged_first_geometry: bool,
    /// LabPBR block table + per-node 16³ grids (`dx12RtxMaterialsSet`/`dx12RtSectionMaterials`).
    materials: MaterialStore,
    /// World-space GLASS triangles classified from the material grid (W4.6 transport, W4.10 data).
    glass: GlassSet,
    /// One-shot latch for the glass-collection evidence line.
    logged_glass: bool,
}

impl RtScene {
    /// An empty scene.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register or replace one section, decoding the packed stream.
    ///
    /// # Errors
    ///
    /// Every rejection is a [`SceneError`]; in particular a water section without a cached palette
    /// is rejected instead of approximated (`AGENTS.md` §6 hazard: a palette-less water BLAS was
    /// interpreting face bytes as vertices).
    pub fn update_section(&mut self, upload: SectionUpload<'_>) -> Result<(), SceneError> {
        if upload.vertex_bytes.is_empty() || upload.vertex_count < 3 || upload.index_count < 3 {
            self.counters.rejected += 1;
            return Err(SceneError::EmptyGeometry {
                bytes: upload.vertex_bytes.len(),
                vertex_count: upload.vertex_count,
                index_count: upload.index_count,
            });
        }
        if upload.vertex_stride < 12 {
            self.counters.rejected += 1;
            return Err(SceneError::StrideTooSmall {
                stride: upload.vertex_stride,
            });
        }

        let water = upload.key.is_water();
        let mut spliced: Vec<u8>;
        let decode_bytes: &[u8] = if water {
            let Some(palette) = self.palettes.get(&upload.key.node) else {
                self.counters.rejected += 1;
                return Err(SceneError::WaterWithoutPalette {
                    node: upload.key.node,
                });
            };
            spliced = Vec::with_capacity(upload.vertex_bytes.len() + palette.len());
            spliced.extend_from_slice(upload.vertex_bytes);
            spliced.extend_from_slice(palette);
            &spliced
        } else {
            upload.vertex_bytes
        };

        let decoded = match packed_vertex::decode_section(decode_bytes) {
            Ok(decoded) => decoded,
            Err(source) => {
                self.counters.rejected += 1;
                return Err(SceneError::Decode { source });
            }
        };

        if !water {
            // Cache this node's trailing palette for the TRANSLUCENT upload that follows.
            let face_bytes = decoded.faces * FACE_STRIDE;
            if upload.vertex_bytes.len() > face_bytes {
                self.palettes
                    .insert(upload.key.node, upload.vertex_bytes[face_bytes..].to_vec());
            }
        }

        if !self.logged_first_geometry {
            self.logged_first_geometry = true;
            self.log_first_geometry(&upload, &decoded);
        }

        let origin = upload.origin();
        let triangle_count = decoded.triangle_count() as u32;
        let attributes = Arc::new(HitAttributeSet::from_decoded(&decoded));
        let geometry = CpuGeometry {
            positions: decoded.positions,
            indices: decoded.indices,
        };
        let glass_source = water.then(|| geometry.clone());
        self.revision += 1;
        self.counters.accepted += 1;
        self.sections.insert(
            upload.key,
            RtSection {
                key: upload.key,
                origin,
                faces: decoded.faces as u32,
                triangles: triangle_count,
                attributes: Some(attributes),
                geometry: Some(geometry),
                glass_source,
                revision: self.revision,
            },
        );
        if water {
            self.reclassify_glass(upload.key.node);
        }
        self.refresh_counters();
        Ok(())
    }

    /// Remove every layer of `node`; returns the removed keys in stable order.
    pub fn remove_section(&mut self, node: i64) -> Vec<RtKey> {
        let mut removed: Vec<RtKey> = self
            .sections
            .keys()
            .copied()
            .filter(|key| key.node == node)
            .collect();
        removed.sort_unstable();
        for key in &removed {
            self.sections.remove(key);
            self.glass.remove_section(key.node);
        }
        if !removed.is_empty() {
            self.revision += 1;
            self.refresh_counters();
        }
        removed
    }

    /// Clear the whole scene (world exit / dimension change); returns the removed keys.
    pub fn reset(&mut self) -> Vec<RtKey> {
        let mut removed: Vec<RtKey> = self.sections.keys().copied().collect();
        removed.sort_unstable();
        self.sections.clear();
        self.palettes.clear();
        self.glass.clear();
        self.materials.clear();
        self.counters = SceneCounters::default();
        self.revision += 1;
        removed
    }

    // -- LabPBR material data (W4.10) --------------------------------------

    /// `dx12RtxMaterialsSet`: replace the block table and reclassify the glass set.
    ///
    /// Java calls this once per session when `rt_lighting=1` or `rtx_lights=1`; the rows are
    /// `(blockId, linear rgb, sidecar flags)`.
    pub fn set_materials(&mut self, block_ids: &[i32], rgb: &[f32], flags: &[i32]) -> bool {
        if !self.materials.set_table(block_ids, rgb, flags) {
            return false;
        }
        let normal = self
            .materials
            .snapshot()
            .flags
            .iter()
            .filter(|flags| **flags & crate::materials::FLAG_NORMAL != 0)
            .count();
        let specular = self
            .materials
            .snapshot()
            .flags
            .iter()
            .filter(|flags| **flags & crate::materials::FLAG_SPECULAR != 0)
            .count();
        redstone_diag::evidence(format!(
            "[rt-materials] table uploaded: entries={} labpbr_n={normal} labpbr_s={specular} \
             glass={}",
            self.materials.table_rows(),
            self.materials.glass_rows()
        ));
        self.reclassify_all_water();
        true
    }

    /// `dx12RtSectionMaterials`: store one node's 16³ block-id grid and reclassify its glass.
    pub fn set_material_grid(&mut self, node: i64, ids: &[i32]) -> bool {
        if !self.materials.set_grid(node, ids) {
            return false;
        }
        self.materials.log_grid_self_check(node);
        let sections = self.materials.section_count();
        redstone_diag::evidence(format!(
            "[rt-materials] section grids: {sections} (node={node})"
        ));
        self.reclassify_glass(node);
        true
    }

    /// `dx12RtxMaterialsCount`: block-table rows.
    pub fn material_table_rows(&self) -> i32 {
        self.materials.table_rows() as i32
    }

    /// `dx12RtMaterialSections`: nodes with a material grid.
    pub fn material_sections(&self) -> i32 {
        self.materials.section_count() as i32
    }

    /// `dx12RtMaterialAt`: block id at a world block position (0 = air/unknown).
    pub fn material_at(&self, x: i32, y: i32, z: i32) -> i32 {
        self.materials.material_at(x, y, z)
    }

    /// `dx12RtxMaterialAlbedoAt`: `[r,g,b,found]` at a world block position.
    pub fn material_albedo_at(&self, x: i32, y: i32, z: i32) -> [f32; 4] {
        self.materials.albedo_at(x, y, z)
    }

    /// The G-buffer's `t5..t9` view.
    pub fn material_view(&self) -> MaterialView<'_> {
        self.materials.view()
    }

    /// The collected glass triangles (the `dx12RtGlassMask` raster input).
    pub const fn glass(&self) -> &GlassSet {
        &self.glass
    }

    /// Reclassify one node's translucent section against the current material grid.
    fn reclassify_glass(&mut self, node: i64) {
        let triangles = self.collect_glass(node);
        let count = triangles.len() / 9;
        self.glass.replace_section(node, &triangles);
        if count > 0 && !self.logged_glass {
            self.logged_glass = true;
            redstone_diag::evidence(format!(
                "[rt-glass] collected: triangles={} sections={} glassRows={} (node={node})",
                self.glass.triangle_count(),
                self.glass.section_count(),
                self.materials.glass_rows(),
            ));
        }
    }

    /// Reclassify every registered translucent section (after a table/flag change).
    fn reclassify_all_water(&mut self) {
        let nodes: Vec<i64> = self
            .sections
            .keys()
            .filter(|key| key.is_water())
            .map(|key| key.node)
            .collect();
        for node in nodes {
            self.reclassify_glass(node);
        }
    }

    /// Build the world-space GLASS triangles of one node (`rtxCollectGlassTriangles`).
    ///
    /// The material grid is indexed by the face's *base* corner (the oracle's `i0` of each index
    /// triple); the port evaluates one cell per quad, so both triangles of a glass face are
    /// collected together. Positions in the decoded stream are section-local, so the section origin
    /// is added exactly like the oracle's `ox/oy/oz`.
    fn collect_glass(&self, node: i64) -> Vec<f32> {
        let key = RtKey::new(node, LAYER_TRANSLUCENT);
        let Some(section) = self.sections.get(&key) else {
            return Vec::new();
        };
        let Some(source) = section.glass_source.as_ref() else {
            return Vec::new();
        };
        let Some(grid) = self.materials.grid(node) else {
            return Vec::new();
        };
        if self.materials.glass_rows() == 0 {
            return Vec::new();
        }
        let origin = section.origin.map(|value| value as f32);
        let mut triangles = Vec::new();
        for face in source.indices.chunks_exact(6) {
            let Some(&base_index) = face.first() else {
                continue;
            };
            let Some(base) = source.positions.get(base_index as usize) else {
                continue;
            };
            let lx = base[0].floor() as i32;
            let ly = base[1].floor() as i32;
            let lz = base[2].floor() as i32;
            if !(0..16).contains(&lx) || !(0..16).contains(&ly) || !(0..16).contains(&lz) {
                continue;
            }
            let cell = grid[((ly * 16 + lz) * 16 + lx) as usize];
            if cell == 0 || !self.materials.is_glass(cell) {
                continue;
            }
            for &index in face {
                let Some(position) = source.positions.get(index as usize) else {
                    triangles.extend_from_slice(&[0.0; 3]);
                    continue;
                };
                triangles.extend_from_slice(&[
                    position[0] + origin[0],
                    position[1] + origin[1],
                    position[2] + origin[2],
                ]);
            }
        }
        triangles
    }

    /// Registered section count.
    pub fn len(&self) -> usize {
        self.sections.len()
    }

    /// Whether no section is registered.
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    /// One section by key.
    pub fn get(&self, key: RtKey) -> Option<&RtSection> {
        self.sections.get(&key)
    }

    /// The native-owned per-face hit attribute sidecar of one registered section.
    ///
    /// `None` means the section does not exist (or was registered without attributes); this is the
    /// explicit "attributes absent" signal, never a fabricated fallback.
    pub fn hit_attributes(&self, key: RtKey) -> Option<&HitAttributeSet> {
        self.sections.get(&key)?.attributes.as_deref()
    }

    /// Number of registered sections that carry a hit-attribute sidecar.
    pub fn sections_with_hit_attributes(&self) -> usize {
        self.sections
            .values()
            .filter(|section| section.attributes.is_some())
            .count()
    }

    /// Total face records across all registered hit-attribute sidecars.
    pub fn hit_attribute_faces(&self) -> usize {
        self.sections
            .values()
            .filter_map(|section| section.attributes.as_deref())
            .map(HitAttributeSet::len)
            .sum()
    }

    /// Iterate the registered sections in unspecified order (the build step sorts as needed).
    pub fn iter(&self) -> impl Iterator<Item = &RtSection> {
        self.sections.values()
    }

    /// Take a section's CPU geometry for upload; the section stays registered without geometry
    /// until [`Self::restore_geometry`] puts it back on a build failure.
    pub fn take_geometry(&mut self, key: RtKey) -> Option<CpuGeometry> {
        self.sections.get_mut(&key)?.geometry.take()
    }

    /// Put geometry back after a failed BLAS build so the next frame retries.
    pub fn restore_geometry(&mut self, key: RtKey, geometry: CpuGeometry) {
        if let Some(section) = self.sections.get_mut(&key) {
            section.geometry = Some(geometry);
        }
    }

    /// The current revision (bumped by every change).
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// CPU counters.
    pub const fn counters(&self) -> SceneCounters {
        self.counters
    }

    /// Number of registered nodes.
    pub fn node_count(&self) -> usize {
        let mut nodes: Vec<i64> = self.sections.keys().map(|key| key.node).collect();
        nodes.sort_unstable();
        nodes.dedup();
        nodes.len()
    }

    /// Bounds over the sections whose GPU BLAS exists (`built`), like the oracle's
    /// `rtSceneBounds` (`dx12_rt_scene.cpp:1341-1363`).
    pub fn bounds_of(&self, built: impl Iterator<Item = RtKey>) -> Option<SceneBounds> {
        let mut lower = [f32::MAX; 3];
        let mut upper = [f32::MIN; 3];
        let mut any = false;
        for key in built {
            let Some(section) = self.sections.get(&key) else {
                continue;
            };
            let lo = [
                section.origin[0] as f32,
                section.origin[1] as f32,
                section.origin[2] as f32,
            ];
            let hi = [
                lo[0] + SECTION_WORLD_SIZE as f32,
                lo[1] + SECTION_WORLD_SIZE as f32,
                lo[2] + SECTION_WORLD_SIZE as f32,
            ];
            for axis in 0..3 {
                lower[axis] = lower[axis].min(lo[axis]);
                upper[axis] = upper[axis].max(hi[axis]);
            }
            any = true;
        }
        any.then_some(SceneBounds { lower, upper })
    }

    fn refresh_counters(&mut self) {
        self.counters.nodes = self.node_count() as u32;
        self.counters.sections = self.sections.len() as u32;
        self.counters.triangles = self
            .sections
            .values()
            .map(|section| u64::from(section.triangles))
            .sum();
    }

    /// The oracle's first-geometry evidence (`dx12_rt_scene.cpp:1194-1211`), including the bounds
    /// the old broken float3 reinterpretation would have produced.
    fn log_first_geometry(
        &self,
        upload: &SectionUpload<'_>,
        decoded: &packed_vertex::DecodedSection,
    ) {
        let old = misread_bounds(upload.vertex_bytes, upload.vertex_count as usize);
        redstone_diag::evidence(format!(
            "rt-shadow geometry #1: section=({},{},{}) javaVerts={} javaStride={} faces={} \
             verts={} idx={} inRange={:.2}",
            upload.cx,
            upload.cy,
            upload.cz,
            upload.vertex_count,
            upload.vertex_stride,
            decoded.faces,
            decoded.positions.len(),
            decoded.indices.len(),
            decoded.in_range
        ));
        redstone_diag::evidence(format!(
            "rt-shadow geometry #1 bounds lo=({:.2},{:.2},{:.2}) hi=({:.2},{:.2},{:.2}) | \
             OLD-float3-read verts={} lo=({:.3},{:.3},{:.3}) hi=({:.3},{:.3},{:.3}) nonFinite={}",
            decoded.bounds.lo[0],
            decoded.bounds.lo[1],
            decoded.bounds.lo[2],
            decoded.bounds.hi[0],
            decoded.bounds.hi[1],
            decoded.bounds.hi[2],
            old.vertices,
            old.lo[0],
            old.lo[1],
            old.lo[2],
            old.hi[0],
            old.hi[1],
            old.hi[2],
            old.non_finite
        ));
        redstone_diag::counter!("rt.scene.decode.ok").inc();
    }
}

/// The bounds of the *old broken* interpretation: the packed bytes read as `float3` at 32 B
/// stride (`dx12_rt_scene.cpp:1163-1182`). Kept as evidence and as a regression guard.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MisreadBounds {
    /// Vertex records considered.
    pub vertices: usize,
    /// Component-wise minimum of the finite values.
    pub lo: [f32; 3],
    /// Component-wise maximum of the finite values.
    pub hi: [f32; 3],
    /// Non-finite components skipped.
    pub non_finite: usize,
}

/// Compute [`MisreadBounds`] from a packed stream.
pub fn misread_bounds(bytes: &[u8], vertex_count: usize) -> MisreadBounds {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    let mut non_finite = 0usize;
    let vertices = vertex_count.min(bytes.len() / FACE_STRIDE);
    for index in 0..vertices {
        for axis in 0..3 {
            let offset = index * FACE_STRIDE + axis * 4;
            let value = f32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]);
            if !value.is_finite() || value.abs() > 3.0e38 {
                non_finite += 1;
                continue;
            }
            lo[axis] = lo[axis].min(value);
            hi[axis] = hi[axis].max(value);
        }
    }
    if vertices == 0 {
        lo = [0.0; 3];
        hi = [0.0; 3];
    }
    MisreadBounds {
        vertices,
        lo,
        hi,
        non_finite,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packed_vertex::{
        BAKED_QUAD_STRIDE, CORNER_STRIDE, CORNERS_PER_FACE, INDICES_PER_FACE,
    };

    fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_f32(bytes: &mut [u8], offset: usize, value: f32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// One packed face record: base position + palette index, opaque other words.
    fn write_face(bytes: &mut [u8], face: usize, base: [u8; 3], baked: u32) {
        let offset = face * FACE_STRIDE;
        let packed = u32::from(base[0]) | (u32::from(base[1]) << 8) | (u32::from(base[2]) << 16);
        write_u32(bytes, offset, packed);
        write_u32(bytes, offset + 4, 0xFFFF_FFFF);
        write_u32(bytes, offset + 8, 0xFFFF_FFFF);
        write_u32(bytes, offset + 12, 0);
        write_u32(bytes, offset + 16, 0);
        write_u32(bytes, offset + 20, baked);
    }

    /// A palette entry covering the unit cube corner `(0, 0, 0)..(1, 1, 1)`.
    fn write_palette_entry(
        bytes: &mut [u8],
        palette_start: usize,
        quad: usize,
        offsets: [[f32; 3]; 4],
    ) {
        for (corner, offset) in offsets.into_iter().enumerate() {
            let base = palette_start + quad * BAKED_QUAD_STRIDE + corner * CORNER_STRIDE;
            for (axis, value) in offset.into_iter().enumerate() {
                write_f32(bytes, base + axis * 4, value);
            }
            write_u32(bytes, base + 20, 0xFFFF_FFFF);
        }
    }

    /// A synthetic packed section with `faces` records and one palette entry:
    /// a 1x1x1 cube at block `(1, 0, 11)` (the captured fixture's first block).
    fn synthetic_section(faces: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; faces * FACE_STRIDE + BAKED_QUAD_STRIDE];
        for face in 0..faces {
            // Walk the base slightly so no two faces coincide; still inside the range.
            write_face(
                &mut bytes,
                face,
                [7 + (face % 2) as u8, 7, 7 + (face / 2) as u8],
                0,
            );
        }
        let palette_start = faces * FACE_STRIDE;
        write_palette_entry(
            &mut bytes,
            palette_start,
            0,
            [
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
        );
        bytes
    }

    fn upload<'a>(key: RtKey, bytes: &'a [u8], cx: i32, cy: i32, cz: i32) -> SectionUpload<'a> {
        SectionUpload {
            key,
            cx,
            cy,
            cz,
            vertex_bytes: bytes,
            vertex_stride: 32,
            vertex_count: (bytes.len() / 32) as i32,
            index_bytes: &[0, 0, 0, 0, 0, 0],
            index_count: 3,
            index32: false,
        }
    }

    #[test]
    fn a_synthetic_packed_section_uploads_with_the_decoded_shape() {
        let bytes = synthetic_section(4);
        let mut scene = RtScene::new();
        scene
            .update_section(upload(RtKey::new(42, 0), &bytes, 2, 3, 4))
            .expect("synthetic section");
        assert_eq!(scene.len(), 1);
        let section = scene.get(RtKey::new(42, 0)).expect("registered");
        assert_eq!(section.faces, 4);
        assert_eq!(section.triangles, 4 * 2);
        assert_eq!(section.origin, [32, 48, 64]);
        let geometry = section.geometry.as_ref().expect("geometry");
        assert_eq!(geometry.positions.len(), 4 * CORNERS_PER_FACE);
        assert_eq!(geometry.indices.len(), 4 * INDICES_PER_FACE);
        let counters = scene.counters();
        assert_eq!(counters.sections, 1);
        assert_eq!(counters.nodes, 1);
        assert_eq!(counters.triangles, 8);
        assert_eq!(counters.accepted, 1);
    }

    #[test]
    fn the_captured_26_4_fixture_decodes_through_the_scene_contract() {
        // The same 1696 B capture the packed-vertex tests replay (29 faces, 6 palette entries).
        let bytes = crate::packed_vertex::tests::fixture_section_bytes();
        let mut scene = RtScene::new();
        scene
            .update_section(upload(RtKey::new(7, 1), &bytes, 0, 0, 0))
            .expect("captured section");
        let section = scene.get(RtKey::new(7, 1)).expect("registered");
        assert_eq!(section.faces, 29);
        assert_eq!(section.triangles, 58);
        let geometry = section.geometry.as_ref().expect("geometry");
        assert_eq!(geometry.positions.len(), 29 * 4);
        assert_eq!(geometry.indices.len(), 29 * 6);
        // The capture is the six faces of block (1, 0, 11): section-local, inside [0, 12].
        for position in &geometry.positions {
            for value in position {
                assert!(
                    (-1.0..=17.0).contains(value),
                    "decoded position {value} leaves the section"
                );
            }
        }
    }

    #[test]
    fn a_water_upload_needs_the_nodes_cached_solid_palette() {
        let full = synthetic_section(3);
        let face_bytes = 3 * FACE_STRIDE;
        let faces = &full[..face_bytes];
        let mut scene = RtScene::new();
        let water_key = RtKey::new(7, LAYER_TRANSLUCENT);
        assert!(matches!(
            scene.update_section(upload(water_key, faces, 0, 0, 0)),
            Err(SceneError::WaterWithoutPalette { node: 7 })
        ));
        // Uploading the SOLID layer caches the palette, after which the face-only water stream
        // decodes against it (the oracle's splice).
        scene
            .update_section(upload(RtKey::new(7, 0), &full, 0, 0, 0))
            .expect("solid section caches the palette");
        scene
            .update_section(upload(water_key, faces, 0, 0, 0))
            .expect("water section decodes with the cached palette");
        assert_eq!(scene.len(), 2);
        assert_eq!(
            scene.get(water_key).expect("water").triangles,
            3 * 2,
            "the water stream has faces only; the palette comes from the cache"
        );
    }

    #[test]
    fn cutout_classification_comes_from_the_section_layer_only() {
        // P-020d: the per-section layer ordinal is the only classifier. SOLID (0) is never
        // alpha-tested, CUTOUT (1) always uses the cutout hit group, and TRANSLUCENT (2) keeps
        // its separate dielectric transport and is never classified as cutout.
        let solid = RtKey::new(7, LAYER_SOLID);
        let cutout = RtKey::new(7, LAYER_CUTOUT);
        let water = RtKey::new(7, LAYER_TRANSLUCENT);
        assert!(solid.is_solid() && !solid.is_cutout() && !solid.is_water());
        assert!(cutout.is_cutout() && !cutout.is_solid() && !cutout.is_water());
        assert!(water.is_water() && !water.is_cutout() && !water.is_solid());
        assert_eq!(LAYER_SOLID, 0);
        assert_eq!(LAYER_CUTOUT, 1);
        assert_eq!(LAYER_TRANSLUCENT, 2);
        // An unknown layer is neither solid nor cutout nor water: it stays opaque in the main
        // TLAS (the pre-P-020d behavior), never silently alpha-tested.
        let unknown = RtKey::new(7, 3);
        assert!(!unknown.is_solid() && !unknown.is_cutout() && !unknown.is_water());
    }

    #[test]
    fn material_grids_classify_translucent_glass_and_answer_lookups() {
        let solid = synthetic_section(4);
        let face_bytes = 4 * FACE_STRIDE;
        let mut scene = RtScene::new();
        scene
            .update_section(upload(RtKey::new(0, 0), &solid, 0, 0, 0))
            .expect("solid caches the palette");
        // The Java order: material grids can arrive AFTER the section upload.
        scene
            .update_section(upload(
                RtKey::new(0, LAYER_TRANSLUCENT),
                &solid[..face_bytes],
                0,
                0,
                0,
            ))
            .expect("water section");
        assert_eq!(scene.glass().triangle_count(), 0, "no grid yet");

        // Two table rows: a glass block and an opaque block.
        assert!(scene.set_materials(
            &[0x1234, 0x5678],
            &[0.25, 0.5, 0.75, 0.1, 0.2, 0.3],
            &[crate::materials::FLAG_GLASS as i32, 0]
        ));
        assert_eq!(scene.material_table_rows(), 2);
        assert_eq!(scene.material_sections(), 0);
        // A grid whose (0,0,0) cell (the synthetic cube's cell) is the glass block.
        let mut ids = vec![0i32; crate::materials::GRID_CELLS];
        ids[0] = 0x1234;
        assert!(scene.set_material_grid(0, &ids));
        assert_eq!(scene.material_sections(), 1);
        assert_eq!(scene.material_at(0, 0, 0), 0x1234);
        assert_eq!(scene.material_at(15, 15, 15), 0);
        assert_eq!(scene.material_albedo_at(0, 0, 0), [0.25, 0.5, 0.75, 1.0]);
        assert_eq!(scene.material_albedo_at(1, 0, 0), [0.0; 4]);

        // Four faces * two triangles = eight glass triangles, world-space at the origin.
        assert_eq!(scene.glass().triangle_count(), 8);
        assert_eq!(scene.glass().section_count(), 1);
        let view_proj = [
            1.0, 0.0, 0.0, -1.0, //
            0.0, 1.0, 0.0, -1.0, //
            0.0, 0.0, 1.0, 0.0, //
            0.0, 0.0, 0.0, 1.0,
        ];
        assert!(
            scene.glass().rasterize(&view_proj, 16, 16) > 0,
            "glass coverage must be non-zero"
        );

        // Dropping the glass flag reclassifies: no glass ids -> no glass triangles.
        assert!(scene.set_materials(
            &[0x1234, 0x5678],
            &[0.25, 0.5, 0.75, 0.1, 0.2, 0.3],
            &[0, 0]
        ));
        assert_eq!(scene.glass().triangle_count(), 0);
        // Removing the section drops its glass section too.
        scene.remove_section(0);
        assert_eq!(scene.glass().section_count(), 0);
        // A grid without geometry is harmless; a short grid is rejected.
        assert!(scene.set_material_grid(1, &ids));
        assert!(!scene.set_material_grid(2, &[1, 2, 3]));
        assert_eq!(scene.material_sections(), 2);
        scene.reset();
        assert_eq!(scene.material_sections(), 0);
        assert_eq!(scene.material_table_rows(), 0);
    }

    #[test]
    fn remove_section_drops_every_layer_of_the_node_only() {
        let bytes = synthetic_section(2);
        let mut scene = RtScene::new();
        scene
            .update_section(upload(RtKey::new(9, 0), &bytes, 0, 0, 0))
            .expect("solid");
        scene
            .update_section(upload(RtKey::new(9, 1), &bytes, 0, 0, 0))
            .expect("cutout");
        scene
            .update_section(upload(RtKey::new(10, 0), &bytes, 1, 0, 0))
            .expect("other node");
        let removed = scene.remove_section(9);
        assert_eq!(removed, vec![RtKey::new(9, 0), RtKey::new(9, 1)]);
        assert_eq!(scene.len(), 1);
        assert!(scene.get(RtKey::new(10, 0)).is_some());
        assert!(
            scene.remove_section(9).is_empty(),
            "second remove is a no-op"
        );
    }

    #[test]
    fn reset_clears_sections_and_palettes() {
        // Three face records so the follow-up water upload passes the `vertexCount < 3` gate and
        // reaches the palette check this test is about.
        let bytes = synthetic_section(3);
        let mut scene = RtScene::new();
        scene
            .update_section(upload(RtKey::new(1, 0), &bytes, 0, 0, 0))
            .expect("section");
        let revision = scene.revision();
        let removed = scene.reset();
        assert_eq!(removed, vec![RtKey::new(1, 0)]);
        assert!(scene.is_empty());
        assert!(scene.revision() > revision);
        assert_eq!(scene.counters(), SceneCounters::default());
        // The palette cache is gone too: a water upload cannot resurrect it.
        let face_bytes = 3 * FACE_STRIDE;
        assert!(matches!(
            scene.update_section(upload(
                RtKey::new(1, LAYER_TRANSLUCENT),
                &bytes[..face_bytes],
                0,
                0,
                0
            )),
            Err(SceneError::WaterWithoutPalette { .. })
        ));
    }

    #[test]
    fn empty_short_and_bad_stride_uploads_are_typed_rejections() {
        let mut scene = RtScene::new();
        let empty: [u8; 0] = [];
        assert!(matches!(
            scene.update_section(upload(RtKey::new(1, 0), &empty, 0, 0, 0)),
            Err(SceneError::EmptyGeometry { .. })
        ));
        let bytes = synthetic_section(3);
        let mut bad_stride = upload(RtKey::new(1, 0), &bytes, 0, 0, 0);
        bad_stride.vertex_stride = 8;
        assert!(matches!(
            scene.update_section(bad_stride),
            Err(SceneError::StrideTooSmall { stride: 8 })
        ));
        let mut too_few_indices = upload(RtKey::new(1, 0), &bytes, 0, 0, 0);
        too_few_indices.index_count = 2;
        assert!(matches!(
            scene.update_section(too_few_indices),
            Err(SceneError::EmptyGeometry { index_count: 2, .. })
        ));
        // A stream that is all 0xFF is not a face record (bits 24..31 set).
        let garbage = vec![0xFFu8; FACE_STRIDE * 3 + BAKED_QUAD_STRIDE];
        assert!(matches!(
            scene.update_section(upload(RtKey::new(2, 0), &garbage, 0, 0, 0)),
            Err(SceneError::Decode { .. })
        ));
        // No section was registered and the rejection counter moved.
        assert!(scene.is_empty());
        assert_eq!(scene.counters().rejected, 4);
    }

    #[test]
    fn bounds_are_origin_plus_sixteen_and_only_cover_built_keys() {
        let bytes = synthetic_section(1);
        let mut scene = RtScene::new();
        scene
            .update_section(upload(RtKey::new(1, 0), &bytes, 0, 0, 0))
            .expect("section");
        scene
            .update_section(upload(RtKey::new(2, 0), &bytes, 2, -1, 3))
            .expect("section");
        assert!(scene.bounds_of(std::iter::empty()).is_none());
        let bounds = scene
            .bounds_of([RtKey::new(1, 0), RtKey::new(2, 0)].into_iter())
            .expect("bounds");
        assert_eq!(bounds.lower, [0.0, -16.0, 0.0]);
        assert_eq!(bounds.upper, [48.0, 16.0, 64.0]);
    }

    #[test]
    fn take_and_restore_geometry_survive_a_failed_build() {
        let bytes = synthetic_section(2);
        let mut scene = RtScene::new();
        let key = RtKey::new(3, 0);
        scene
            .update_section(upload(key, &bytes, 0, 0, 0))
            .expect("section");
        let geometry = scene.take_geometry(key).expect("geometry");
        assert!(scene.get(key).expect("section").geometry.is_none());
        assert!(scene.take_geometry(key).is_none());
        scene.restore_geometry(key, geometry);
        assert!(scene.get(key).expect("section").needs_upload());
    }

    #[test]
    fn the_old_float3_misread_is_astronomical_not_section_local() {
        // The evidence helper must reproduce the hazard: the same bytes as float3 at 32 B stride
        // are nothing like block coordinates. This is the regression the decoder closed.
        let bytes = crate::packed_vertex::tests::fixture_section_bytes();
        let old = misread_bounds(&bytes, bytes.len() / 32);
        let magnitude = old
            .lo
            .iter()
            .chain(old.hi.iter())
            .fold(0.0f32, |acc, value| acc.max(value.abs()));
        assert!(
            magnitude > 1.0e3,
            "the old read should produce astronomical values, got {magnitude}"
        );
        assert_eq!(old.vertices, bytes.len() / 32);
    }

    #[test]
    fn zero_bytes_produce_zero_bounds() {
        let bounds = misread_bounds(&[], 0);
        assert_eq!(bounds.vertices, 0);
        assert_eq!(bounds.lo, [0.0; 3]);
        assert_eq!(bounds.hi, [0.0; 3]);
    }
}
