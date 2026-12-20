//! Native-owned per-face terrain **hit attributes**: the CPU sidecar and GPU wire layout for
//! everything Minecraft 26.4's packed terrain stream carries besides positions (P-020b).
//!
//! The decoded values come from [`crate::packed_vertex`]: per-face RGB/tint, four per-corner
//! brightness bytes, four per-corner 16-bit light-map coordinates, four per-corner atlas UVs, and
//! the geometric face normal computed from the four decoded corners (Newell, f64 accumulation ->
//! f32). This module turns one [`crate::packed_vertex::DecodedSection`] into a contiguous,
//! GPU-ready record stream and pins the mapping from DXR's `PrimitiveIndex()` to the face record
//! and its three corners.
//!
//! # Why a sidecar
//!
//! A DXR closest-hit shader receives only `BuiltInTriangleIntersectionAttributes` (two
//! barycentrics), the primitive index and the instance ID. DXR does not interpolate arbitrary
//! per-vertex channels from the BLAS. The 12 B `float3` BLAS stays untouched; hit attributes live
//! in a parallel structured buffer that the path-trace pipeline binds later. This module owns the
//! record layout and the CPU interpolation oracle; [`crate::accel`] owns the per-TLAS-slot GPU
//! snapshots (attribute records + instance table) and the lifetime gate that keeps them alive.
//!
//! # Face record — 112 B, seven rows of four little-endian `f32`s
//!
//! | Offset | Bytes | Row | Meaning |
//! |---|---|---|---|
//! | 0 | 16 | `uv01` | `u0, v0, u1, v1` (atlas UVs, corners 0/1) |
//! | 16 | 16 | `uv23` | `u2, v2, u3, v3` |
//! | 32 | 16 | `lightmap01` | normalized `(x, y)` of corners 0/1 (`low byte / 255`, `high byte / 255`) |
//! | 48 | 16 | `lightmap23` | normalized `(x, y)` of corners 2/3 |
//! | 64 | 16 | `brightness` | four per-corner brightness values (`byte / 255`) |
//! | 80 | 16 | `rgb` | `r, g, b` (`byte / 255`), fourth float reserved and written as 0 |
//! | 96 | 16 | `normal` | geometric face normal `(x, y, z)`, fourth float reserved and written as 0 |
//!
//! The record is exactly [`HIT_ATTRIBUTE_RECORD_BYTES`] = 112 B, so the shader can mirror it as
//! seven `float4`s (a `struct` with `float4` fields is 16 B aligned and has no hidden padding).
//! RGB and the normal are per-face constants (26.4 carries one tint byte triple and no normal per
//! face; the normal is derived from the four corner positions). UV, light-map and brightness are
//! per-corner and are interpolated by the shader with the hit barycentrics. The bit meaning is
//! taken verbatim from `packed_vertex` (`rgb_unorm`, `brightness_unorm`, `lightmap_unorm`); this
//! module performs no gamma conversion, UV flip or atlas-rect resampling.
//!
//! # Triangle mapping
//!
//! `packed_vertex::QUAD_INDICES` expands each face into two triangles `(0, 1, 2)` and `(2, 3, 0)`.
//! The BLAS has one triangle geometry per section, built from exactly those indices, so
//! `PrimitiveIndex()` `p` is the triangle index within the section BLAS:
//!
//! ```text
//! face(p)               = p >> 1
//! triangle_in_face(p)   = p & 1           // 0 = even = corners [0, 1, 2]
//!                                          // 1 = odd  = corners [2, 3, 0]
//! corners(p)            = even ? [0, 1, 2] : [2, 3, 0]
//! ```
//!
//! DXR barycentrics are `(b1, b2)`: the weights of corners `[c0, c1, c2]` are
//! `(1 - b1 - b2, b1, b2)`. [`HitAttributeSet::interpolate`] is the CPU oracle for that shader
//! arithmetic and [`primitive_vertex_indices`] pins the same mapping back to the decoded global
//! vertex indices.
//!
//! # Instance table — 16 B per TLAS instance
//!
//! The per-slot attribute snapshot concatenates all sections' records in the TLAS instance order
//! (sorted [`crate::scene::RtKey`]). The instance table (one entry per `InstanceID()`, in the same
//! order as the instance descriptors) says where that instance's records start:
//!
//! | Offset | Type | Field | Meaning |
//! |---|---|---|---|
//! | 0 | `u32` | `first_face` | index of the instance's first 112 B record in the snapshot data buffer |
//! | 4 | `u32` | `face_count` | number of records owned by this instance (`0` = no attributes; fallback) |
//! | 8 | `u32` | reserved | zero for terrain; [`HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`] for a proxy cube |
//! | 12 | `u32` | reserved | zero for terrain; proxy box index for a proxy cube |
//!
//! Shader lookup: `record = first_face + (PrimitiveIndex() >> 1)` (guarded by `first_face +
//! (primitive >> 1) < first_face + face_count`). Main and water TLASes have independent instance
//! ID spaces, so each family gets its own table and its own data snapshot.
//!
//! # No fallback confusion
//!
//! Every section decoded through [`crate::scene::RtScene`] has a sidecar (`Some`); an absent
//! sidecar or a `face_count == 0` table entry is explicit ("attributes absent"), never fabricated
//! from block averages. Consumers must keep the documented block-material fallback when absent.
//!
//! # Dynamic proxy cubes (P-021b)
//!
//! Scoped dynamic entity/particle boxes are instanced into the main TLAS as scaled/translated
//! copies of one shared 12-triangle unit-cube BLAS (see [`crate::accel`]). Their instance-table
//! entries set `reserved[0] = HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`, `reserved[1]` = box index and
//! `face_count = HIT_ATTRIBUTE_PROXY_FACE_COUNT` (6). Each proxy owns six [`ProxyFaceRecord`]s
//! appended after the terrain record stream; the record keeps the same 112 B size but reuses the
//! reserved fourth floats to carry the flat proxy payload (see [`ProxyFaceRecord::encode`] and the
//! `Proxy` section of `rt_path_trace.hlsl`). Terrain records are unchanged.

#![forbid(unsafe_code)]

use crate::packed_vertex::{CORNERS_PER_FACE, DecodedSection, QUAD_INDICES};

/// Bytes in one GPU attribute record (seven `float4` rows).
pub const HIT_ATTRIBUTE_RECORD_BYTES: usize = 112;

/// [`HIT_ATTRIBUTE_RECORD_BYTES`] as the `u64` used by GPU buffer views.
pub const HIT_ATTRIBUTE_RECORD_BYTES_U64: u64 = HIT_ATTRIBUTE_RECORD_BYTES as u64;

/// Byte offset of the `uv01` row (corners 0/1).
pub const RECORD_UV01_OFFSET: usize = 0;

/// Byte offset of the `uv23` row (corners 2/3).
pub const RECORD_UV23_OFFSET: usize = 16;

/// Byte offset of the `lightmap01` row (corners 0/1, normalized x/y).
pub const RECORD_LIGHTMAP01_OFFSET: usize = 32;

/// Byte offset of the `lightmap23` row (corners 2/3, normalized x/y).
pub const RECORD_LIGHTMAP23_OFFSET: usize = 48;

/// Byte offset of the four per-corner brightness values.
pub const RECORD_BRIGHTNESS_OFFSET: usize = 64;

/// Byte offset of the per-face RGB row (`r, g, b`, reserved).
pub const RECORD_RGB_OFFSET: usize = 80;

/// Byte offset of the per-face geometric normal row (`x, y, z`, reserved).
pub const RECORD_NORMAL_OFFSET: usize = 96;

/// Bytes in one instance-table entry (`first_face`, `face_count`, two reserved words).
pub const HIT_ATTRIBUTE_INSTANCE_BYTES: usize = 16;

/// `HitAttributeInstance::reserved[0]` tag marking a dynamic proxy cube instance (P-021b).
///
/// Dynamic entity/particle proxy cubes are instances of the shared unit-cube BLAS in the main
/// TLAS and ride the same per-slot hit-attribute snapshot as terrain. Their instance-table entry
/// carries this tag in `reserved[0]` (terrain entries keep 0) and the box index in `reserved[1]`,
/// so the shader can tell a proxy hit from a terrain hit without another descriptor or root
/// constant. The little-endian bytes spell ASCII `PRXY` (`0x59, 0x58, 0x52, 0x50`) and the value
/// is mirrored by `RT_PATH_PROXY_INSTANCE_TAG` in `rt_path_trace.hlsl` (pinned by a CPU
/// source-contract test).
pub const HIT_ATTRIBUTE_PROXY_INSTANCE_TAG: u32 = 0x5958_5250;

/// Face records owned by one proxy cube instance: one per cube face. The shared unit-cube BLAS is
/// six quads (twelve triangles) expanded exactly like terrain quads, so `PrimitiveIndex() >> 1`
/// selects one of these six records.
pub const HIT_ATTRIBUTE_PROXY_FACE_COUNT: u32 = 6;

/// World-axis geometric normal of each proxy cube face, in cube BLAS face order:
/// `-X, +X, -Y, +Y, -Z, +Z` (see `accel::CUBE_VERTICES` / `CUBE_INDICES`). A proxy instance only
/// scales and translates the unit cube (never rotates it), so these stay world-space normals.
pub const HIT_ATTRIBUTE_PROXY_FACE_NORMALS: [[f32; 3]; HIT_ATTRIBUTE_PROXY_FACE_COUNT as usize] = [
    [-1.0, 0.0, 0.0],
    [1.0, 0.0, 0.0],
    [0.0, -1.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, 0.0, -1.0],
    [0.0, 0.0, 1.0],
];

/// [`HIT_ATTRIBUTE_INSTANCE_BYTES`] as the `u64` used by GPU buffer views.
pub const HIT_ATTRIBUTE_INSTANCE_BYTES_U64: u64 = HIT_ATTRIBUTE_INSTANCE_BYTES as u64;

/// Faces per decoded quad / attribute record.
pub const CORNERS_PER_RECORD: usize = CORNERS_PER_FACE;

/// DXR primitives (triangles) per attribute record.
pub const PRIMITIVES_PER_FACE: u32 = 2;

/// Corner indices inside a face for the even and odd triangles, in DXR attribute order.
pub const TRIANGLE_CORNERS: [[usize; 3]; 2] = [[0, 1, 2], [2, 3, 0]];

/// The face index owning a DXR `PrimitiveIndex()`: `primitive >> 1`.
#[must_use]
pub const fn face_for_primitive(primitive: u32) -> u32 {
    primitive >> 1
}

/// Which triangle of its face a DXR `PrimitiveIndex()` is: `0` even, `1` odd.
#[must_use]
pub const fn triangle_in_face(primitive: u32) -> u32 {
    primitive & 1
}

/// The three face-local corners a DXR `PrimitiveIndex()` interpolates, in barycentric order.
///
/// Even primitives use `[0, 1, 2]`, odd primitives use `[2, 3, 0]`, exactly the expansion in
/// [`QUAD_INDICES`].
#[must_use]
pub const fn triangle_corners(primitive: u32) -> [usize; 3] {
    TRIANGLE_CORNERS[(primitive & 1) as usize]
}

/// The three global decoded-vertex indices a DXR `PrimitiveIndex()` covers (`face * 4 + corner`).
///
/// For every primitive `p`, this equals `decoded.indices[3p..3p + 3]`.
#[must_use]
pub const fn primitive_vertex_indices(primitive: u32) -> [u32; 3] {
    let base = face_for_primitive(primitive) * CORNERS_PER_FACE as u32;
    let corners = triangle_corners(primitive);
    [
        base + corners[0] as u32,
        base + corners[1] as u32,
        base + corners[2] as u32,
    ]
}

/// DXR barycentrics `(b1, b2)` -> the three weights of the triangle's ordered corners.
///
/// The first corner (from [`triangle_corners`]) has weight `1 - b1 - b2`; the second has `b1`;
/// the third has `b2`.
#[must_use]
pub const fn barycentric_weights(barycentrics: [f32; 2]) -> [f32; 3] {
    [
        1.0 - barycentrics[0] - barycentrics[1],
        barycentrics[0],
        barycentrics[1],
    ]
}

/// One face's shader-ready hit attributes: four UVs, four light-map pairs, four brightness values,
/// a per-face RGB tint, and the geometric face normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaceAttributes {
    /// Atlas UVs `(u, v)` for corners 0..3, verbatim from the baked palette.
    pub uv: [[f32; 2]; CORNERS_PER_RECORD],
    /// Normalized light-map `(x, y)` pairs for corners 0..3 (`low byte / 255`, `high byte / 255`).
    pub lightmap: [[f32; 2]; CORNERS_PER_RECORD],
    /// Per-corner brightness (`byte / 255`), corner 0 first.
    pub brightness: [f32; CORNERS_PER_RECORD],
    /// Per-face RGB tint (`byte / 255`).
    pub rgb: [f32; 3],
    /// Per-face geometric normal (unit length, or `[0, 0, 0]` for a degenerate quad).
    pub normal: [f32; 3],
}

impl FaceAttributes {
    /// Build the shader-ready attributes of one decoded face.
    ///
    /// Returns `None` when `face` is outside any of the parallel `DecodedSection` attribute
    /// vectors (never happens for a decoded section, whose vectors all have `faces` entries).
    #[must_use]
    pub fn from_decoded(face: usize, decoded: &DecodedSection) -> Option<Self> {
        let rgb = *decoded.rgb.get(face)?;
        let brightness = *decoded.brightness.get(face)?;
        let lightmap = *decoded.lightmap.get(face)?;
        let uvs = *decoded.uvs.get(face)?;
        let normal = *decoded.normals.get(face)?;
        Some(Self {
            uv: uvs,
            lightmap: lightmap.map(|coord| {
                [
                    f32::from(coord as u8) / 255.0,
                    f32::from((coord >> 8) as u8) / 255.0,
                ]
            }),
            brightness: brightness.map(|byte| f32::from(byte) / 255.0),
            rgb: rgb.map(|byte| f32::from(byte) / 255.0),
            normal,
        })
    }

    /// Write this face as one [`HIT_ATTRIBUTE_RECORD_BYTES`]-byte little-endian record.
    ///
    /// `out` must hold at least [`HIT_ATTRIBUTE_RECORD_BYTES`] bytes; only that prefix is written.
    /// Reserved fourth floats are written as `0.0`.
    pub fn encode(&self, out: &mut [u8]) {
        assert!(
            out.len() >= HIT_ATTRIBUTE_RECORD_BYTES,
            "hit attribute record needs {HIT_ATTRIBUTE_RECORD_BYTES} bytes, got {}",
            out.len()
        );
        for corner in 0..CORNERS_PER_RECORD {
            let uv_offset = corner * 8;
            write_f32(out, uv_offset, self.uv[corner][0]);
            write_f32(out, uv_offset + 4, self.uv[corner][1]);
            let light_offset = RECORD_LIGHTMAP01_OFFSET + corner * 8;
            write_f32(out, light_offset, self.lightmap[corner][0]);
            write_f32(out, light_offset + 4, self.lightmap[corner][1]);
            write_f32(
                out,
                RECORD_BRIGHTNESS_OFFSET + corner * 4,
                self.brightness[corner],
            );
        }
        for axis in 0..3 {
            write_f32(out, RECORD_RGB_OFFSET + axis * 4, self.rgb[axis]);
            write_f32(out, RECORD_NORMAL_OFFSET + axis * 4, self.normal[axis]);
        }
        write_f32(out, RECORD_RGB_OFFSET + 12, 0.0);
        write_f32(out, RECORD_NORMAL_OFFSET + 12, 0.0);
    }

    /// Decode one record previously written by [`FaceAttributes::encode`].
    ///
    /// Returns `None` when `bytes` is shorter than [`HIT_ATTRIBUTE_RECORD_BYTES`]. Reserved padding
    /// words are ignored.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HIT_ATTRIBUTE_RECORD_BYTES {
            return None;
        }
        let mut uv = [[0.0f32; 2]; CORNERS_PER_RECORD];
        let mut lightmap = [[0.0f32; 2]; CORNERS_PER_RECORD];
        let mut brightness = [0.0f32; CORNERS_PER_RECORD];
        for corner in 0..CORNERS_PER_RECORD {
            let uv_offset = corner * 8;
            uv[corner] = [read_f32(bytes, uv_offset), read_f32(bytes, uv_offset + 4)];
            let light_offset = RECORD_LIGHTMAP01_OFFSET + corner * 8;
            lightmap[corner] = [
                read_f32(bytes, light_offset),
                read_f32(bytes, light_offset + 4),
            ];
            brightness[corner] = read_f32(bytes, RECORD_BRIGHTNESS_OFFSET + corner * 4);
        }
        Some(Self {
            uv,
            lightmap,
            brightness,
            rgb: [
                read_f32(bytes, RECORD_RGB_OFFSET),
                read_f32(bytes, RECORD_RGB_OFFSET + 4),
                read_f32(bytes, RECORD_RGB_OFFSET + 8),
            ],
            normal: [
                read_f32(bytes, RECORD_NORMAL_OFFSET),
                read_f32(bytes, RECORD_NORMAL_OFFSET + 4),
                read_f32(bytes, RECORD_NORMAL_OFFSET + 8),
            ],
        })
    }
}

/// The result of interpolating one face record at DXR barycentrics.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InterpolatedHit {
    /// Face index (`PrimitiveIndex() >> 1`) within the section attribute set.
    pub face: u32,
    /// Triangle within the face: `0` even, `1` odd.
    pub triangle: u32,
    /// Per-face RGB tint (constant across the face).
    pub rgb: [f32; 3],
    /// Interpolated atlas UV.
    pub uv: [f32; 2],
    /// Interpolated normalized light-map `(x, y)`.
    pub lightmap: [f32; 2],
    /// Interpolated brightness.
    pub brightness: f32,
    /// Per-face geometric normal (constant across the face).
    pub normal: [f32; 3],
}

/// Native-owned per-section attribute sidecar: one [`FaceAttributes`] per decoded face, in face
/// order (the same order as `DecodedSection::{rgb, brightness, lightmap, uvs, normals}`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HitAttributeSet {
    faces: Vec<FaceAttributes>,
}

impl HitAttributeSet {
    /// Build the sidecar from a decoded section.
    ///
    /// Every `DecodedSection` produced by `packed_vertex::decode_section*` has parallel attribute
    /// arrays of length `faces`, so this never drops a face.
    #[must_use]
    pub fn from_decoded(decoded: &DecodedSection) -> Self {
        let faces = (0..decoded.faces)
            .map(|face| {
                FaceAttributes::from_decoded(face, decoded)
                    .expect("DecodedSection attribute vectors are parallel to its faces")
            })
            .collect();
        Self { faces }
    }

    /// Wrap already-built face records.
    #[must_use]
    pub const fn from_faces(faces: Vec<FaceAttributes>) -> Self {
        Self { faces }
    }

    /// Number of faces (112 B records).
    #[must_use]
    pub fn len(&self) -> usize {
        self.faces.len()
    }

    /// Whether the sidecar has no faces.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    /// Number of DXR primitives (triangles) covered: two per face.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.faces.len() * PRIMITIVES_PER_FACE as usize
    }

    /// Bytes of the GPU record stream: `faces * 112`.
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.faces.len() * HIT_ATTRIBUTE_RECORD_BYTES
    }

    /// All face records in face order.
    #[must_use]
    pub fn faces(&self) -> &[FaceAttributes] {
        &self.faces
    }

    /// One face record, or `None` when `face >= self.len()`.
    #[must_use]
    pub fn face(&self, face: usize) -> Option<&FaceAttributes> {
        self.faces.get(face)
    }

    /// The face record a DXR primitive belongs to, or `None` when out of range.
    #[must_use]
    pub fn face_for_primitive(&self, primitive: u32) -> Option<&FaceAttributes> {
        self.faces.get(face_for_primitive(primitive) as usize)
    }

    /// Write the whole record stream as consecutive little-endian records.
    ///
    /// `out` must be exactly [`Self::byte_len`] bytes.
    pub fn write_bytes(&self, out: &mut [u8]) {
        assert_eq!(
            out.len(),
            self.byte_len(),
            "hit attribute byte buffer must be faces * {HIT_ATTRIBUTE_RECORD_BYTES}"
        );
        for (face, record) in self.faces.iter().enumerate() {
            let start = face * HIT_ATTRIBUTE_RECORD_BYTES;
            record.encode(&mut out[start..start + HIT_ATTRIBUTE_RECORD_BYTES]);
        }
    }

    /// Allocate the tightly packed record stream ([`Self::write_bytes`] into a new vector).
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.byte_len()];
        self.write_bytes(&mut out);
        out
    }

    /// Interpolate a DXR hit at `barycentrics = (b1, b2)` for `primitive = PrimitiveIndex()`.
    ///
    /// RGB and the geometric normal are per-face constants. UV, light-map and brightness are
    /// accumulated in `f32` in the shader's order: corners from [`triangle_corners`] with weights
    /// from [`barycentric_weights`]. Returns `None` when `primitive >> 1` is outside this set.
    ///
    /// Out-of-triangle barycentrics are not clamped or rejected: this mirrors the shader's
    /// arithmetic on whatever DXR hands it.
    #[must_use]
    pub fn interpolate(&self, primitive: u32, barycentrics: [f32; 2]) -> Option<InterpolatedHit> {
        let face_index = face_for_primitive(primitive);
        let face = self.faces.get(face_index as usize)?;
        let corners = triangle_corners(primitive);
        let weights = barycentric_weights(barycentrics);
        Some(InterpolatedHit {
            face: face_index,
            triangle: triangle_in_face(primitive),
            rgb: face.rgb,
            uv: [
                interpolate(face.uv.map(|uv| uv[0]), corners, weights),
                interpolate(face.uv.map(|uv| uv[1]), corners, weights),
            ],
            lightmap: [
                interpolate(face.lightmap.map(|coord| coord[0]), corners, weights),
                interpolate(face.lightmap.map(|coord| coord[1]), corners, weights),
            ],
            brightness: interpolate(face.brightness, corners, weights),
            normal: face.normal,
        })
    }
}

#[inline]
fn interpolate(values: [f32; CORNERS_PER_RECORD], corners: [usize; 3], weights: [f32; 3]) -> f32 {
    values[corners[0]] * weights[0]
        + values[corners[1]] * weights[1]
        + values[corners[2]] * weights[2]
}

/// One entry of the per-TLAS instance attribute table, indexed by `InstanceID()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HitAttributeInstance {
    /// Index of this instance's first 112 B record in the snapshot data buffer.
    pub first_face: u32,
    /// Number of face records owned by this instance (`0` = attributes absent).
    pub face_count: u32,
    /// Reserved words; written as zero.
    pub reserved: [u32; 2],
}

impl HitAttributeInstance {
    /// An entry for an instance whose records start at `first_face` and number `face_count`.
    #[must_use]
    pub const fn new(first_face: u32, face_count: u32) -> Self {
        Self {
            first_face,
            face_count,
            reserved: [0, 0],
        }
    }

    /// An entry for a dynamic proxy cube instance whose six face records start at `first_face`.
    ///
    /// `reserved[0]` carries [`HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`] (so the shader's
    /// `SampleHitAttributes` can mark the hit as a proxy) and `reserved[1]` the proxy's box index
    /// inside the captured frame (diagnostic only; the shader does not read it).
    #[must_use]
    pub const fn proxy(first_face: u32, box_index: u32) -> Self {
        Self {
            first_face,
            face_count: HIT_ATTRIBUTE_PROXY_FACE_COUNT,
            reserved: [HIT_ATTRIBUTE_PROXY_INSTANCE_TAG, box_index],
        }
    }

    /// Whether this entry belongs to a dynamic proxy cube instance.
    #[must_use]
    pub const fn is_proxy(&self) -> bool {
        self.reserved[0] == HIT_ATTRIBUTE_PROXY_INSTANCE_TAG
    }

    /// Write this entry as one 16 B little-endian record.
    pub fn encode(&self, out: &mut [u8]) {
        assert!(
            out.len() >= HIT_ATTRIBUTE_INSTANCE_BYTES,
            "hit attribute instance entry needs {HIT_ATTRIBUTE_INSTANCE_BYTES} bytes, got {}",
            out.len()
        );
        write_u32(out, 0, self.first_face);
        write_u32(out, 4, self.face_count);
        write_u32(out, 8, self.reserved[0]);
        write_u32(out, 12, self.reserved[1]);
    }
}

/// Encode a whole instance table (`entries.len() * 16` bytes) as little-endian records.
///
/// # Panics
///
/// Panics when `out.len() != entries.len() * HIT_ATTRIBUTE_INSTANCE_BYTES`.
pub fn encode_instance_table(entries: &[HitAttributeInstance], out: &mut [u8]) {
    assert_eq!(
        out.len(),
        entries.len() * HIT_ATTRIBUTE_INSTANCE_BYTES,
        "hit attribute instance table must be entries * {HIT_ATTRIBUTE_INSTANCE_BYTES} bytes"
    );
    for (index, entry) in entries.iter().enumerate() {
        let start = index * HIT_ATTRIBUTE_INSTANCE_BYTES;
        entry.encode(&mut out[start..start + HIT_ATTRIBUTE_INSTANCE_BYTES]);
    }
}

/// One dynamic proxy cube face encoded in the 112 B hit-attribute record layout (P-021b).
///
/// The record keeps the terrain record size so the same `StructuredBuffer<HitAttributeRecord>`
/// binding and `PrimitiveIndex() >> 1` face mapping serve both families. Proxy records reuse the
/// reserved fourth floats of the `rgb` and `normal` rows and the unused `uv01` row for the flat
/// proxy payload; `rt_path_trace.hlsl`'s `SampleHitAttributes` reads them only when the instance
/// table entry carries [`HIT_ATTRIBUTE_PROXY_INSTANCE_TAG`]:
///
/// | Field | Bytes | Meaning |
/// |---|---|---|
/// | `uv01.x` | 0 | `thickness`: smallest AABB extent in world units (0 = unknown) |
/// | `uv01.yzw`, `uv23` | 4..32 | zero |
/// | `lightmap01`, `lightmap23` | 32..64 | `1.0` (keeps the generic attenuation at 1.0) |
/// | `brightness` | 64..80 | `1.0` |
/// | `rgb.xyz` | 80..92 | linear flat tint colour |
/// | `rgb.w` | 92..96 | proxy emission (scaled x4 at shading, like LabPBR emissive) |
/// | `normal.xyz` | 96..108 | world-axis cube face normal |
/// | `normal.w` | 108..112 | proxy kind (`0` entity, `1` item, `2` particle) |
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProxyFaceRecord {
    /// Linear flat tint colour.
    pub color: [f32; 3],
    /// Scaled emission strength from the capture record (0 for entities/items).
    pub emission: f32,
    /// World-space cube face normal from [`HIT_ATTRIBUTE_PROXY_FACE_NORMALS`].
    pub normal: [f32; 3],
    /// Proxy kind from the capture record (`0` entity, `1` item, `2` particle).
    pub kind: u32,
    /// Smallest AABB extent in world units (carried as the proxy's thickness metadata).
    pub thickness: f32,
}

impl ProxyFaceRecord {
    /// Write this proxy face as one 112 B little-endian record (see the table above).
    ///
    /// `out` must hold at least [`HIT_ATTRIBUTE_RECORD_BYTES`] bytes; only that prefix is written.
    pub fn encode(&self, out: &mut [u8]) {
        assert!(
            out.len() >= HIT_ATTRIBUTE_RECORD_BYTES,
            "proxy hit attribute record needs {HIT_ATTRIBUTE_RECORD_BYTES} bytes, got {}",
            out.len()
        );
        out[..HIT_ATTRIBUTE_RECORD_BYTES].fill(0);
        write_f32(out, RECORD_UV01_OFFSET, self.thickness);
        for corner in 0..CORNERS_PER_RECORD {
            let light_offset = RECORD_LIGHTMAP01_OFFSET + corner * 8;
            write_f32(out, light_offset, 1.0);
            write_f32(out, light_offset + 4, 1.0);
            write_f32(out, RECORD_BRIGHTNESS_OFFSET + corner * 4, 1.0);
        }
        for axis in 0..3 {
            write_f32(out, RECORD_RGB_OFFSET + axis * 4, self.color[axis]);
            write_f32(out, RECORD_NORMAL_OFFSET + axis * 4, self.normal[axis]);
        }
        write_f32(out, RECORD_RGB_OFFSET + 12, self.emission);
        write_f32(out, RECORD_NORMAL_OFFSET + 12, self.kind as f32);
    }
}

#[inline]
fn write_f32(out: &mut [u8], offset: usize, value: f32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[inline]
fn read_f32(bytes: &[u8], offset: usize) -> f32 {
    f32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

#[inline]
fn write_u32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

const _: () = {
    assert!(HIT_ATTRIBUTE_RECORD_BYTES == 7 * 16);
    assert!(RECORD_UV01_OFFSET == 0);
    assert!(RECORD_UV23_OFFSET == 16);
    assert!(RECORD_LIGHTMAP01_OFFSET == 32);
    assert!(RECORD_LIGHTMAP23_OFFSET == 48);
    assert!(RECORD_BRIGHTNESS_OFFSET == 64);
    assert!(RECORD_RGB_OFFSET == 80);
    assert!(RECORD_NORMAL_OFFSET == 96);
    assert!(RECORD_NORMAL_OFFSET + 16 == HIT_ATTRIBUTE_RECORD_BYTES);
    assert!(CORNERS_PER_RECORD == 4);
    assert!(HIT_ATTRIBUTE_INSTANCE_BYTES == 16);
    assert!(HIT_ATTRIBUTE_PROXY_INSTANCE_TAG == 0x5958_5250);
    assert!(HIT_ATTRIBUTE_PROXY_FACE_COUNT == 6);
    assert!(HIT_ATTRIBUTE_PROXY_FACE_COUNT as usize == HIT_ATTRIBUTE_PROXY_FACE_NORMALS.len());
    assert!(QUAD_INDICES[0] == 0 && QUAD_INDICES[1] == 1 && QUAD_INDICES[2] == 2);
    assert!(QUAD_INDICES[3] == 2 && QUAD_INDICES[4] == 3 && QUAD_INDICES[5] == 0);
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packed_vertex::{decode_section, tests::fixture_section_bytes};
    use crate::scene::{RtKey, RtScene, SectionUpload};

    const FACE0_RGB: [u8; 3] = [0x77, 0xab, 0x2f];
    const FACE0_BRIGHTNESS: [u8; 4] = [0x33, 0x66, 0x66, 0x33];
    const FACE0_LIGHTMAP: [u16; 4] = [0xe47c, 0xec70, 0xec60, 0xe45c];
    const FACE0_UV: [[f32; 2]; 4] = [
        [61.0 / 64.0, 17.0 / 64.0],
        [61.0 / 64.0, 35.0 / 128.0],
        [123.0 / 128.0, 35.0 / 128.0],
        [123.0 / 128.0, 17.0 / 64.0],
    ];

    fn fixture() -> (crate::packed_vertex::DecodedSection, HitAttributeSet) {
        let bytes = fixture_section_bytes();
        let decoded = decode_section(&bytes).expect("the 1696 B 26.4 fixture decodes");
        let set = HitAttributeSet::from_decoded(&decoded);
        (decoded, set)
    }

    fn bits3(value: [f32; 3]) -> [u32; 3] {
        value.map(f32::to_bits)
    }

    fn unorm(byte: u8) -> f32 {
        f32::from(byte) / 255.0
    }

    fn light_pair(coord: u16) -> [f32; 2] {
        [unorm(coord as u8), unorm((coord >> 8) as u8)]
    }

    fn f32_at(bytes: &[u8], offset: usize) -> f32 {
        f32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    }

    fn u32_at(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ])
    }

    fn write_f32_at(bytes: &mut [u8], offset: usize, value: f32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_u32_at(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// A tiny packed section with distinct attribute bytes, a single palette entry and one or
    /// more faces. Every face shares the palette, so only the face words vary.
    fn synthetic_section(faces: usize, rgb: [u8; 3], brightness: [u8; 4]) -> Vec<u8> {
        let mut bytes = vec![0u8; faces * 32 + 128];
        for face in 0..faces {
            let offset = face * 32;
            let base = u32::from(7 + (face % 2) as u8) | (7u32 << 8) | (7u32 << 16);
            write_u32_at(&mut bytes, offset, base);
            let colour = 0x0000_00FFu32
                | (u32::from(rgb[0]) << 8)
                | (u32::from(rgb[1]) << 16)
                | (u32::from(rgb[2]) << 24);
            write_u32_at(&mut bytes, offset + 4, colour);
            write_u32_at(&mut bytes, offset + 8, u32::from_le_bytes(brightness));
            write_u32_at(&mut bytes, offset + 12, 0x0001_0002);
            write_u32_at(&mut bytes, offset + 16, 0x0003_0004);
            write_u32_at(&mut bytes, offset + 20, 0);
        }
        let palette_start = faces * 32;
        let corners = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
        ];
        let uvs = [[0.0f32, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        for corner in 0..4 {
            let base = palette_start + corner * 32;
            for axis in 0..3 {
                write_f32_at(&mut bytes, base + axis * 4, corners[corner][axis]);
            }
            write_f32_at(&mut bytes, base + 12, uvs[corner][0]);
            write_f32_at(&mut bytes, base + 16, uvs[corner][1]);
            write_u32_at(&mut bytes, base + 20, 0xFFFF_FFFF);
        }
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
    fn record_and_instance_layouts_are_pinned() {
        assert_eq!(HIT_ATTRIBUTE_RECORD_BYTES, 112);
        assert_eq!(
            std::mem::size_of::<[f32; 4]>() * 7,
            HIT_ATTRIBUTE_RECORD_BYTES
        );
        assert_eq!(RECORD_UV01_OFFSET, 0);
        assert_eq!(RECORD_UV23_OFFSET, 16);
        assert_eq!(RECORD_LIGHTMAP01_OFFSET, 32);
        assert_eq!(RECORD_LIGHTMAP23_OFFSET, 48);
        assert_eq!(RECORD_BRIGHTNESS_OFFSET, 64);
        assert_eq!(RECORD_RGB_OFFSET, 80);
        assert_eq!(RECORD_NORMAL_OFFSET, 96);
        assert_eq!(HIT_ATTRIBUTE_RECORD_BYTES % 16, 0);
        assert_eq!(HIT_ATTRIBUTE_INSTANCE_BYTES, 16);
        assert_eq!(PRIMITIVES_PER_FACE, 2);
        assert_eq!(TRIANGLE_CORNERS, [[0, 1, 2], [2, 3, 0]]);
        assert_eq!(std::mem::size_of::<HitAttributeInstance>(), 16);
    }

    #[test]
    fn fixture_face_zero_packs_four_corners_at_the_golden_offsets() {
        let (decoded, set) = fixture();
        assert_eq!(decoded.faces, 29);
        assert_eq!(set.len(), 29);
        assert_eq!(set.triangle_count(), 58);
        assert_eq!(set.byte_len(), 29 * 112);

        let face0 = set.face(0).expect("face 0");
        assert_eq!(face0.rgb, FACE0_RGB.map(unorm));
        assert_eq!(face0.brightness, FACE0_BRIGHTNESS.map(unorm));
        assert_eq!(
            face0.lightmap,
            FACE0_LIGHTMAP.map(light_pair),
            "low byte / 255 is x, high byte / 255 is y"
        );
        assert_eq!(face0.uv, FACE0_UV);
        assert_eq!(bits3(face0.normal), bits3([0.0, -1.0, 0.0]));

        // Exact raw little-endian bytes at every documented row of the first record.
        let bytes = set.to_bytes();
        assert_eq!(bytes.len(), 29 * 112);
        assert_eq!(f32_at(&bytes, 0), 61.0 / 64.0);
        assert_eq!(f32_at(&bytes, 4), 17.0 / 64.0);
        assert_eq!(f32_at(&bytes, 8), 61.0 / 64.0);
        assert_eq!(f32_at(&bytes, 12), 35.0 / 128.0);
        assert_eq!(f32_at(&bytes, 16), 123.0 / 128.0);
        assert_eq!(f32_at(&bytes, 20), 35.0 / 128.0);
        assert_eq!(f32_at(&bytes, 24), 123.0 / 128.0);
        assert_eq!(f32_at(&bytes, 28), 17.0 / 64.0);
        for corner in 0..4 {
            assert_eq!(
                f32_at(&bytes, RECORD_LIGHTMAP01_OFFSET + corner * 8),
                light_pair(FACE0_LIGHTMAP[corner])[0],
                "lightmap corner {corner} x"
            );
            assert_eq!(
                f32_at(&bytes, RECORD_LIGHTMAP01_OFFSET + corner * 8 + 4),
                light_pair(FACE0_LIGHTMAP[corner])[1],
                "lightmap corner {corner} y"
            );
            assert_eq!(
                f32_at(&bytes, RECORD_BRIGHTNESS_OFFSET + corner * 4),
                unorm(FACE0_BRIGHTNESS[corner]),
                "brightness corner {corner}"
            );
        }
        for (axis, byte) in FACE0_RGB.into_iter().enumerate() {
            assert_eq!(f32_at(&bytes, RECORD_RGB_OFFSET + axis * 4), unorm(byte));
        }
        assert_eq!(f32_at(&bytes, RECORD_RGB_OFFSET + 12), 0.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET), 0.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET + 4), -1.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET + 8), 0.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET + 12), 0.0);

        // The whole stream round-trips record-for-record and matches the decoded vectors.
        for face in 0..decoded.faces {
            let record = &bytes[face * 112..(face + 1) * 112];
            let decoded_record = FaceAttributes::decode(record).expect("full record");
            assert_eq!(decoded_record, *set.face(face).expect("face"));
            assert_eq!(decoded_record.rgb, decoded.rgb[face].map(unorm));
            assert_eq!(
                decoded_record.brightness,
                decoded.brightness[face].map(unorm)
            );
            assert_eq!(
                decoded_record.lightmap,
                decoded.lightmap[face].map(light_pair)
            );
            assert_eq!(decoded_record.uv, decoded.uvs[face]);
            assert_eq!(bits3(decoded_record.normal), bits3(decoded.normals[face]));
        }

        // Face 1's normal is +Y: the normal is not a constant baked into the layout.
        assert_eq!(
            bits3(set.face(1).expect("face 1").normal),
            bits3([0.0, 1.0, 0.0])
        );
        assert_eq!(
            FaceAttributes::decode(&bytes[..111]),
            None,
            "short records are rejected, never zero-filled"
        );
    }

    #[test]
    fn even_and_odd_primitives_map_to_the_decoded_quad_indices() {
        let (decoded, set) = fixture();
        for face in 0..decoded.faces as u32 {
            for triangle in 0..2u32 {
                let primitive = face * 2 + triangle;
                assert_eq!(face_for_primitive(primitive), face);
                assert_eq!(triangle_in_face(primitive), triangle);
                let expected_local = if triangle == 0 { [0, 1, 2] } else { [2, 3, 0] };
                assert_eq!(triangle_corners(primitive), expected_local);
                let expected_global: [u32; 3] =
                    expected_local.map(|corner| face * 4 + corner as u32);
                assert_eq!(primitive_vertex_indices(primitive), expected_global);
                let start = primitive as usize * 3;
                assert_eq!(
                    &decoded.indices[start..start + 3],
                    &expected_global[..],
                    "primitive {primitive} must match the decoded index buffer"
                );
                let expected_local_indices: [u32; 3] = expected_local.map(|corner| corner as u32);
                assert_eq!(
                    &QUAD_INDICES[start % 6..start % 6 + 3],
                    &expected_local_indices[..],
                    "primitive {primitive} must use the QUAD_INDICES expansion"
                );
            }
        }
        // One past the last decoded face is not a valid primitive.
        let past_end = decoded.faces as u32 * 2;
        assert!(set.face_for_primitive(past_end).is_none());
        assert!(set.interpolate(past_end, [0.25, 0.25]).is_none());
    }

    #[test]
    fn barycentric_interpolation_matches_the_decoded_fixture_for_both_triangles() {
        let (decoded, set) = fixture();
        let face0 = set.face(0).expect("face 0");
        let corners = [0usize, 1, 2, 3];

        // Corner probes: each DXR vertex basis picks exactly one quad corner on the right triangle.
        for (primitive, triangle_corners) in [(0u32, [0usize, 1, 2]), (1u32, [2, 3, 0])] {
            for (basis, &corner) in triangle_corners.iter().enumerate() {
                let mut bary = [0.0f32; 2];
                match basis {
                    0 => {} // w0 = 1 - b1 - b2 = 1
                    1 => bary[0] = 1.0,
                    _ => bary[1] = 1.0,
                }
                let hit = set
                    .interpolate(primitive, bary)
                    .expect("primitive in range");
                assert_eq!(hit.face, 0);
                assert_eq!(hit.triangle, primitive & 1);
                assert_eq!(
                    hit.uv, FACE0_UV[corner],
                    "primitive {primitive} corner {corner}"
                );
                assert_eq!(hit.brightness, unorm(FACE0_BRIGHTNESS[corner]));
                assert_eq!(hit.lightmap, light_pair(FACE0_LIGHTMAP[corner]));
                assert_eq!(hit.rgb, face0.rgb);
                assert_eq!(hit.normal, face0.normal);
            }
        }

        // Even triangle (0,1,2) at b=(0.25, 0.25): weights (0.5, 0.25, 0.25).
        let even = set.interpolate(0, [0.25, 0.25]).expect("even primitive");
        let even_uv = [
            0.5 * FACE0_UV[0][0] + 0.25 * FACE0_UV[1][0] + 0.25 * FACE0_UV[2][0],
            0.5 * FACE0_UV[0][1] + 0.25 * FACE0_UV[1][1] + 0.25 * FACE0_UV[2][1],
        ];
        assert_eq!(even.uv, even_uv);
        let even_brightness = 0.5 * unorm(FACE0_BRIGHTNESS[0])
            + 0.25 * unorm(FACE0_BRIGHTNESS[1])
            + 0.25 * unorm(FACE0_BRIGHTNESS[2]);
        assert_eq!(even.brightness, even_brightness);
        let even_light = [
            0.5 * light_pair(FACE0_LIGHTMAP[0])[0]
                + 0.25 * light_pair(FACE0_LIGHTMAP[1])[0]
                + 0.25 * light_pair(FACE0_LIGHTMAP[2])[0],
            0.5 * light_pair(FACE0_LIGHTMAP[0])[1]
                + 0.25 * light_pair(FACE0_LIGHTMAP[1])[1]
                + 0.25 * light_pair(FACE0_LIGHTMAP[2])[1],
        ];
        assert_eq!(even.lightmap, even_light);
        assert_eq!(even.rgb, face0.rgb);

        // Odd triangle (2,3,0) at b=(0.2, 0.3): weights for corners 2,3,0 are (0.5, 0.2, 0.3).
        let odd = set.interpolate(1, [0.2, 0.3]).expect("odd primitive");
        let odd_uv = [
            0.5 * FACE0_UV[2][0] + 0.2 * FACE0_UV[3][0] + 0.3 * FACE0_UV[0][0],
            0.5 * FACE0_UV[2][1] + 0.2 * FACE0_UV[3][1] + 0.3 * FACE0_UV[0][1],
        ];
        assert_eq!(odd.uv, odd_uv);
        let odd_brightness = 0.5 * unorm(FACE0_BRIGHTNESS[2])
            + 0.2 * unorm(FACE0_BRIGHTNESS[3])
            + 0.3 * unorm(FACE0_BRIGHTNESS[0]);
        assert_eq!(odd.brightness, odd_brightness);
        assert_eq!(odd.rgb, face0.rgb);
        assert_eq!(
            odd.lightmap,
            [
                0.5 * light_pair(FACE0_LIGHTMAP[2])[0]
                    + 0.2 * light_pair(FACE0_LIGHTMAP[3])[0]
                    + 0.3 * light_pair(FACE0_LIGHTMAP[0])[0],
                0.5 * light_pair(FACE0_LIGHTMAP[2])[1]
                    + 0.2 * light_pair(FACE0_LIGHTMAP[3])[1]
                    + 0.3 * light_pair(FACE0_LIGHTMAP[0])[1],
            ]
        );

        // The same barycentrics on the two triangles select different quad corners (winding proof):
        // at the first vertex basis, the even triangle starts at corner 0, the odd one at corner 2.
        let even_first = set.interpolate(0, [0.0, 0.0]).expect("even vertex");
        let odd_first = set.interpolate(1, [0.0, 0.0]).expect("odd vertex");
        assert_eq!(even_first.uv, FACE0_UV[0]);
        assert_eq!(odd_first.uv, FACE0_UV[2]);

        // Interpolating a position at the same barycentrics agrees with the decoded geometry:
        // the attribute triangle corners cover the same three quad corners as QUAD_INDICES.
        let weights = barycentric_weights([0.25, 0.25]);
        let interp_pos: [f32; 3] = core::array::from_fn(|axis| {
            (0..3)
                .map(|i| decoded.positions[corners[triangle_corners(0)[i]]][axis] * weights[i])
                .sum()
        });
        let expected_pos: [f32; 3] = core::array::from_fn(|axis| {
            decoded.positions[corners[0]][axis] * 0.5
                + decoded.positions[corners[1]][axis] * 0.25
                + decoded.positions[corners[2]][axis] * 0.25
        });
        assert_eq!(interp_pos, expected_pos);
        assert_eq!(decoded.positions[corners[2]], [2.0, 0.0, 11.0]);
    }

    #[test]
    fn record_encoding_round_trips_synthetic_values() {
        let face = FaceAttributes {
            uv: [[0.125, 0.25], [0.375, 0.5], [0.625, 0.75], [0.875, 1.0]],
            lightmap: [[0.1, 0.2], [0.3, 0.4], [0.5, 0.6], [0.7, 0.8]],
            brightness: [0.1, 0.3, 0.5, 0.7],
            rgb: [0.2, 0.4, 0.6],
            normal: [0.267_261_24, 0.534_522_5, 0.801_783_7],
        };
        let mut bytes = [0xAAu8; 112];
        face.encode(&mut bytes);
        assert_eq!(FaceAttributes::decode(&bytes), Some(face));
        // Even a larger slice only gets the 112 B record written; trailing bytes stay untouched.
        let mut padded = [0x55u8; 128];
        face.encode(&mut padded);
        assert_eq!(FaceAttributes::decode(&padded[..112]), Some(face));
        assert!(padded[112..].iter().all(|byte| *byte == 0x55));
    }

    #[test]
    fn instance_table_entries_are_16_byte_little_endian() {
        let entries = [
            HitAttributeInstance::new(0, 29),
            HitAttributeInstance::new(29, 4),
            HitAttributeInstance {
                first_face: 33,
                face_count: 0,
                reserved: [0x1122_3344, 0x5566_7788],
            },
        ];
        let mut bytes = vec![0u8; entries.len() * HIT_ATTRIBUTE_INSTANCE_BYTES];
        encode_instance_table(&entries, &mut bytes);
        assert_eq!(bytes.len(), 48);
        assert_eq!(u32_at(&bytes, 0), 0);
        assert_eq!(u32_at(&bytes, 4), 29);
        assert_eq!(u32_at(&bytes, 8), 0);
        assert_eq!(u32_at(&bytes, 12), 0);
        assert_eq!(u32_at(&bytes, 16), 29);
        assert_eq!(u32_at(&bytes, 20), 4);
        assert_eq!(u32_at(&bytes, 32), 33);
        assert_eq!(u32_at(&bytes, 36), 0);
        assert_eq!(u32_at(&bytes, 40), 0x1122_3344);
        assert_eq!(u32_at(&bytes, 44), 0x5566_7788);
        assert_eq!(entries[0].reserved, [0, 0]);
        assert_eq!(std::mem::size_of_val(&entries[0]), 16);
    }

    #[test]
    fn attribute_lifetime_follows_scene_add_replace_remove_and_reset() {
        let fixture_bytes = fixture_section_bytes();
        let mut scene = RtScene::new();
        let key = RtKey::new(7, 0);

        // Add: the sidecar is built from the exact decoded section.
        scene
            .update_section(upload(key, &fixture_bytes, 0, 0, 0))
            .expect("fixture section");
        let first_bytes = scene
            .hit_attributes(key)
            .expect("sidecar after add")
            .to_bytes();
        assert_eq!(scene.hit_attributes(key).expect("sidecar").len(), 29);
        assert_eq!(&first_bytes[..112], &fixture().1.to_bytes()[..112]);
        let revision_after_add = scene.revision();

        // Taking geometry for a BLAS build leaves the sidecar intact (and retry-safe).
        let geometry = scene.take_geometry(key).expect("geometry to upload");
        assert!(scene.get(key).expect("section").geometry.is_none());
        assert_eq!(
            scene
                .hit_attributes(key)
                .expect("sidecar survives take")
                .to_bytes(),
            first_bytes
        );
        scene.restore_geometry(key, geometry);
        assert_eq!(
            scene
                .hit_attributes(key)
                .expect("sidecar after restore")
                .to_bytes(),
            first_bytes
        );

        // Replace: new decoded bytes replace the records, never append or alias the old set.
        let replacement = synthetic_section(3, [0x11, 0x22, 0x33], [0x10, 0x20, 0x30, 0x40]);
        scene
            .update_section(upload(key, &replacement, 0, 0, 0))
            .expect("replacement section");
        let replaced = scene.hit_attributes(key).expect("sidecar after replace");
        assert_eq!(replaced.len(), 3);
        assert_eq!(
            replaced.face(0).expect("face").rgb,
            [0x11, 0x22, 0x33].map(unorm)
        );
        assert_eq!(
            replaced.face(0).expect("face").brightness,
            [0x10, 0x20, 0x30, 0x40].map(unorm)
        );
        assert_eq!(
            replaced.face(0).expect("face").uv,
            [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]
        );
        assert!(scene.revision() > revision_after_add);

        // A rejected replacement leaves the previous sidecar untouched and counts the rejection.
        let garbage = vec![0xFFu8; 32 * 3 + 128];
        let before_reject = scene.hit_attributes(key).expect("sidecar").to_bytes();
        let rejected = scene.counters().rejected;
        assert!(
            scene
                .update_section(upload(key, &garbage, 0, 0, 0))
                .is_err()
        );
        assert_eq!(scene.counters().rejected, rejected + 1);
        assert_eq!(
            scene
                .hit_attributes(key)
                .expect("sidecar after reject")
                .to_bytes(),
            before_reject
        );

        // Two layers and two nodes: removal drops the sidecars of the removed keys only.
        let other = RtKey::new(8, 0);
        let water = RtKey::new(7, 2);
        let replacement_faces = &replacement[..3 * 32];
        scene
            .update_section(upload(other, &fixture_bytes, 1, 0, 0))
            .expect("other node");
        scene
            .update_section(upload(water, replacement_faces, 0, 0, 0))
            .expect("water section reuses the node palette");
        assert_eq!(scene.hit_attributes(other).expect("other").len(), 29);
        assert_eq!(scene.hit_attributes(water).expect("water").len(), 3);
        let removed = scene.remove_section(7);
        assert_eq!(removed, vec![key, water]);
        assert!(scene.hit_attributes(key).is_none());
        assert!(scene.hit_attributes(water).is_none());
        assert_eq!(scene.hit_attributes(other).expect("kept node").len(), 29);

        // Reset clears every remaining sidecar.
        scene.reset();
        assert!(scene.hit_attributes(other).is_none());
        assert!(scene.iter().all(|section| section.attributes.is_none()));
    }

    #[test]
    fn proxy_face_record_encodes_the_flat_payload_in_the_112_byte_layout() {
        let record = ProxyFaceRecord {
            color: [0.10, 0.20, 1.00],
            emission: 0.40,
            normal: HIT_ATTRIBUTE_PROXY_FACE_NORMALS[3],
            kind: 2,
            thickness: 0.25,
        };
        let mut bytes = [0xAAu8; HIT_ATTRIBUTE_RECORD_BYTES + 8];
        record.encode(&mut bytes);
        assert_eq!(bytes.len(), 120);
        assert!(
            bytes[HIT_ATTRIBUTE_RECORD_BYTES..]
                .iter()
                .all(|byte| *byte == 0xAA)
        );
        // Thickness is carried in uv01.x; the rest of the uv rows are zero.
        assert_eq!(f32_at(&bytes, RECORD_UV01_OFFSET), 0.25);
        assert!(
            bytes[4..RECORD_LIGHTMAP01_OFFSET]
                .iter()
                .all(|byte| *byte == 0)
        );
        // Light-map and brightness rows are 1.0 so the generic attenuation is exactly 1.
        for offset in (RECORD_LIGHTMAP01_OFFSET..RECORD_RGB_OFFSET).step_by(4) {
            assert_eq!(f32_at(&bytes, offset), 1.0, "offset {offset}");
        }
        // rgb.xyz = colour, rgb.w = emission; normal.xyz = face normal, normal.w = kind.
        assert_eq!(f32_at(&bytes, RECORD_RGB_OFFSET), 0.10);
        assert_eq!(f32_at(&bytes, RECORD_RGB_OFFSET + 4), 0.20);
        assert_eq!(f32_at(&bytes, RECORD_RGB_OFFSET + 8), 1.00);
        assert_eq!(f32_at(&bytes, RECORD_RGB_OFFSET + 12), 0.40);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET), 0.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET + 4), 1.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET + 8), 0.0);
        assert_eq!(f32_at(&bytes, RECORD_NORMAL_OFFSET + 12), 2.0);
        // Every cube face normal is a distinct unit axis vector.
        for (face, normal) in HIT_ATTRIBUTE_PROXY_FACE_NORMALS.iter().enumerate() {
            let length = normal.iter().map(|v| v * v).sum::<f32>();
            assert!((length - 1.0).abs() < 1e-6);
            for other in HIT_ATTRIBUTE_PROXY_FACE_NORMALS.iter().skip(face + 1) {
                assert_ne!(normal, other);
            }
        }
    }

    #[test]
    fn proxy_instance_entries_carry_the_tag_face_count_and_box_index() {
        let entry = HitAttributeInstance::proxy(42, 7);
        assert_eq!(entry.first_face, 42);
        assert_eq!(entry.face_count, HIT_ATTRIBUTE_PROXY_FACE_COUNT);
        assert_eq!(entry.reserved, [HIT_ATTRIBUTE_PROXY_INSTANCE_TAG, 7]);
        assert!(entry.is_proxy());
        // Terrain entries keep the zero reserved words and are never misread as proxies.
        let terrain = HitAttributeInstance::new(0, 29);
        assert!(!terrain.is_proxy());
        assert_eq!(terrain.reserved, [0, 0]);
        // The tag bytes spell ASCII "PRXY"; the HLSL constant spells the same value 0x59585250.
        assert_eq!(&HIT_ATTRIBUTE_PROXY_INSTANCE_TAG.to_le_bytes(), b"PRXY");
        let mut bytes = [0u8; HIT_ATTRIBUTE_INSTANCE_BYTES * 2];
        encode_instance_table(&[terrain, entry], &mut bytes);
        assert_eq!(u32_at(&bytes, 0), 0);
        assert_eq!(u32_at(&bytes, 4), 29);
        assert_eq!(u32_at(&bytes, 8), 0);
        assert_eq!(u32_at(&bytes, 12), 0);
        assert_eq!(u32_at(&bytes, 16), 42);
        assert_eq!(u32_at(&bytes, 20), 6);
        assert_eq!(u32_at(&bytes, 24), HIT_ATTRIBUTE_PROXY_INSTANCE_TAG);
        assert_eq!(u32_at(&bytes, 28), 7);
    }
}
