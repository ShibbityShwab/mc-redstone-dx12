//! Faithful Rust port of the Minecraft 26.4 **packed terrain face** decoder
//! (`native/src/dx12_rt_scene.cpp:861-1035`, the frozen C++ oracle).
//!
//! # Why this exists
//!
//! Up to 26.3 a chunk section arrived as a plain `DefaultVertexFormat.BLOCK`
//! stream (`float3` position first, 40 B stride) that the BLAS could consume
//! directly. 26.4 replaced it with a *packed face* stream which the terrain
//! shader (`assets/minecraft/shaders/core/terrain.vsh`) reads through a
//! `usamplerBuffer`:
//!
//! ```text
//! face record (32 B = 8 x u32 = 2 x RGBA32UI texels)
//!   +0   posPacked       x | y<<8 | z<<16; each byte decodes as (byte - 7) / 15
//!   +4   ignored         never written by SectionBufferBuilder.addQuad
//!   +5   r, g, b         colour/tint bytes; the low byte of word 1 (+4) is ignored
//!   +8   brightness      four bytes, one per corner (corner 0 is the low byte)
//!   +12  light corners 0/1   two little-endian 16-bit light-map coordinates
//!   +16  light corners 2/3   two little-endian 16-bit light-map coordinates
//!   +20  bakedQuadIndex  selects a 128 B entry in the trailing palette
//!   +24  padding         not written by 26.4; must not be read
//!   +28  padding         not written by 26.4; must not be read
//!
//! Note that the colour bytes are deliberately unaligned: vanilla writes ARGB as
//! ABGR at +5, so word 1 reads as `[ignored, r, g, b]`, and the brightness word
//! at +8 overwrites what would have been word 1's high byte. `terrain.vsh`
//! reads colour as `unpackUnorm(word1).yzw`, so [`PackedFace::rgb`] pins exactly
//! those three bytes.
//!
//! baked palette (trailing bytes): 128 B per entry = 4 corners x 32 B
//!   corner +0   float3 sub-quantum offset, added to the per-face base position
//!   corner +12  two little-endian floats: atlas (u, v) for that corner
//!   corner +20  padding: not written by 26.4; must not be read
//!   corner +24  padding: not written by 26.4; must not be read
//! ```
//!
//! `position(corner) = decode(posPacked) + palette[bakedQuadIndex][corner].xyz`
//!
//! The four corners of a quad share **one** `posPacked` (vanilla's
//! `unpackPosition()` is per face), which is why a face record is 32 B but the
//! baked palette is shared by orientation: it is not one baked record per face.
//!
//! # The bug this prevents
//!
//! Reading the packed bytes as a per-vertex `R32G32B32_FLOAT` stream at 32 B
//! stride reinterprets the *words* as floats:
//!
//! ```text
//! vertex 0 = (reinterpret(posPacked), reinterpret(colour), reinterpret(brightness))
//!          = (1.3e-38,            8.1e+07,              -5.9e+29)          // one capture
//! ```
//!
//! The BLAS filled with astronomical sliver triangles pinned to each section's
//! x-plane, so every tilted shadow ray hit one within a few blocks: terrain was
//! 100 % shadowed and only the sky stayed lit (AGENTS.md §6). [`decode_section`]
//! is the fix: real `float3` vertices and synthesised quad indices.
//!
//! # Oracle fidelity
//!
//! This is a behavioural port, not a redesign. It keeps the oracle's exact
//! recognition and rejection rules:
//!
//! * when no explicit face count is supplied, the face count is *recovered* by
//!   scanning while `posPacked` bits 24..31 are zero and
//!   `bakedQuadIndex < face_capacity`; the Java caller passes a byte-derived
//!   count (`remaining()/faceSize`), which over-counts because it also covers
//!   the palette. That raw scan is only a hint: palette padding at +20..31 is
//!   unwritten heap data, so a palette corner can look face-like
//!   ([`decode_section`] and [`scan_face_count`] validate candidate counts, and
//!   [`decode_section_with_face_count`] lets a compile sidecar bypass the scan
//!   entirely);
//! * the palette is derived from the bytes *after* the recovered face region,
//!   never from the face count;
//! * a missing palette, an out-of-range `bakedQuadIndex`, or fewer than 99 % of
//!   decoded corners inside `[-1, 17]^3` rejects the section. There is no
//!   base-only fallback: "brighter because the BLAS is empty" must never look
//!   like a fix.
//!
//! The C++ `outMode` output (always `0` on success, `2` before) was dead and is
//! not exposed. See `renderer/docs/VERTEX-DECODE.md` for the full contract.

#![forbid(unsafe_code)]

/// Bytes in one packed face record: 8 little-endian `u32` words.
pub const FACE_STRIDE: usize = 32;

/// Bytes in one baked-palette corner: `float3` offset, `float2` atlas UV, and
/// 12 trailing padding bytes that are never written by 26.4.
pub const CORNER_STRIDE: usize = 32;

/// Corners per face and per baked-palette entry.
pub const CORNERS_PER_FACE: usize = 4;

/// Bytes in one baked-palette entry (one shared unit quad).
pub const BAKED_QUAD_STRIDE: usize = CORNERS_PER_FACE * CORNER_STRIDE;

/// Triangle indices per expanded face (two triangles, six indices).
pub const INDICES_PER_FACE: usize = 6;

/// Quad expansion order used by the oracle: `(0,1,2)` then `(2,3,0)`.
pub const QUAD_INDICES: [u32; INDICES_PER_FACE] = [0, 1, 2, 2, 3, 0];

/// Offset subtracted from each packed position byte before scaling.
pub const POSITION_BIAS: i32 = 7;

/// Divisor applied to each packed position byte: `(byte - 7) / 15`.
pub const POSITION_QUANTUM: f32 = 15.0;

/// Byte offset of `bakedQuadIndex` inside a face record.
pub const BAKED_QUAD_INDEX_OFFSET: usize = 20;

/// First colour/tint byte inside a face record (word 1's low byte at +4 is
/// ignored; bytes +5..+8 are R, G, B).
pub const RGB_BYTE_OFFSET: usize = 5;

/// Byte offset of the four per-corner brightness bytes in a face record.
pub const BRIGHTNESS_BYTE_OFFSET: usize = 8;

/// Byte offset of the two light-map words in a face record: word 3 holds
/// corners 0/1 and word 4 holds corners 2/3, low half first.
pub const LIGHTMAP_BYTE_OFFSET: usize = 12;

/// Byte offset of the two little-endian `f32` atlas UV coordinates inside a
/// baked-palette corner.
pub const PALETTE_UV_OFFSET: usize = 12;

/// Meaningful prefix of a baked-palette corner. Bytes `[20..32)` of every
/// corner are unwritten padding and are never read.
pub const PALETTE_CORNER_DATA_BYTES: usize = 20;

/// Lower bound of the section-local block range used by the sanity gate.
pub const SECTION_RANGE_LO: f32 = -1.0;

/// Upper bound of the section-local block range used by the sanity gate.
pub const SECTION_RANGE_HI: f32 = 17.0;

/// Minimum fraction of decoded corners that must land inside the range.
pub const MIN_IN_RANGE_FRACTION: f32 = 0.99;

/// The largest value `posPacked` may hold: bits 24..31 are reserved and must be
/// zero for the face/palette boundary scan to recognise a face record.
pub const POSITION_WORD_MASK: u32 = 0x00FF_FFFF;

/// Number of 32 B records a buffer *could* hold.
///
/// This is an upper bound, not a face count: the trailing baked palette is made
/// of 32 B corners too. The Java side used to pass exactly this number as a
/// vertex count, which is why the C++ decoder recovers the real count instead.
#[must_use]
pub const fn face_capacity(byte_len: usize) -> usize {
    byte_len / FACE_STRIDE
}

/// Decode one packed position word into a section-local block coordinate.
///
/// Each byte is an unsigned 0..255 value; the encoding is
/// `(byte - 7) / 15`, so byte `7` is the block corner `0.0` and byte `22` is
/// `1.0`. All 256 values are valid.
#[must_use]
pub fn decode_base_position(pos_packed: u32) -> [f32; 3] {
    [
        decode_position_byte(pos_packed & 0xFF),
        decode_position_byte((pos_packed >> 8) & 0xFF),
        decode_position_byte((pos_packed >> 16) & 0xFF),
    ]
}

#[inline]
fn decode_position_byte(byte: u32) -> f32 {
    (byte as i32 - POSITION_BIAS) as f32 / POSITION_QUANTUM
}

/// One decoded face: four world-local corner positions sharing a base, plus
/// the per-face/per-corner attributes the 26.4 stream carries.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    /// The per-face base position (`posPacked` decoded, no palette offset).
    pub base: [f32; 3],
    /// Palette entry this face selected.
    pub baked_quad_index: u32,
    /// `base + palette[baked_quad_index][corner]` for each of the four corners.
    pub corners: [[f32; 3]; CORNERS_PER_FACE],
    /// Colour/tint bytes from word 1, bytes +5..+8 (`[r, g, b]`).
    pub rgb: [u8; 3],
    /// Per-corner brightness bytes from word 2, corner 0 in the low byte.
    pub brightness: [u8; CORNERS_PER_FACE],
    /// Per-corner 16-bit light-map coordinates: word 3 then word 4, low half
    /// first. The shader splits each word into two normalized bytes.
    pub lightmap: [u16; CORNERS_PER_FACE],
    /// Per-corner atlas UVs from the selected baked-palette entry.
    pub uvs: [[f32; 2]; CORNERS_PER_FACE],
    /// Geometric normal computed from [`Face::corners`] in corner order with
    /// Newell's method and normalized. Outward for Minecraft's quad winding;
    /// `[0.0; 3]` for a degenerate or non-finite quad.
    pub normal: [f32; 3],
}

impl Face {
    /// Triangle indices relative to this face's four corners.
    #[must_use]
    pub const fn indices(&self) -> [u32; INDICES_PER_FACE] {
        QUAD_INDICES
    }

    /// Colour/tint channels as shader-ready `0.0..=1.0` values.
    #[must_use]
    pub fn rgb_unorm(&self) -> [f32; 3] {
        rgb_to_unorm(self.rgb)
    }

    /// Per-corner brightness (alpha included in the shader multiply) as
    /// shader-ready `0.0..=1.0` values.
    #[must_use]
    pub fn brightness_unorm(&self) -> [f32; CORNERS_PER_FACE] {
        brightness_to_unorm(self.brightness)
    }

    /// Per-corner light-map `(x, y)` pairs, each byte normalized by 255 like
    /// `unpackUnorm(lightCoordUint).xy` in `terrain.vsh`.
    #[must_use]
    pub fn lightmap_unorm(&self) -> [[f32; 2]; CORNERS_PER_FACE] {
        lightmap_to_unorm(self.lightmap)
    }
}

#[inline]
fn unorm_byte(byte: u8) -> f32 {
    f32::from(byte) / 255.0
}

fn rgb_to_unorm(rgb: [u8; 3]) -> [f32; 3] {
    [unorm_byte(rgb[0]), unorm_byte(rgb[1]), unorm_byte(rgb[2])]
}

fn brightness_to_unorm(brightness: [u8; CORNERS_PER_FACE]) -> [f32; CORNERS_PER_FACE] {
    brightness.map(unorm_byte)
}

fn lightmap_to_unorm(lightmap: [u16; CORNERS_PER_FACE]) -> [[f32; 2]; CORNERS_PER_FACE] {
    lightmap.map(|coord| [unorm_byte(coord as u8), unorm_byte((coord >> 8) as u8)])
}

/// One 32 B packed face record, before palette expansion.
///
/// The raw word accessors remain available for the C++ geometry oracle and
/// diagnostics; the typed accessors pin the fields `terrain.vsh` consumes and
/// never read the ignored byte +4 or the padding at +24..32.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackedFace {
    words: [u32; 8],
}

impl PackedFace {
    /// Parse a little-endian face record. Every 32-bit pattern is valid; palette
    /// references are checked by [`PackedFace::decode`].
    #[must_use]
    pub fn from_bytes(bytes: &[u8; FACE_STRIDE]) -> Self {
        let mut words = [0u32; 8];
        for (word, chunk) in words.iter_mut().zip(bytes.chunks_exact(4)) {
            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        Self { words }
    }

    /// Build a record from its eight words (useful for tests and captures).
    #[must_use]
    pub const fn from_words(words: [u32; 8]) -> Self {
        Self { words }
    }

    /// All eight raw words.
    #[must_use]
    pub const fn words(&self) -> [u32; 8] {
        self.words
    }

    /// `w0`: section-local packed position, `x | y<<8 | z<<16`.
    #[must_use]
    pub const fn pos_packed(&self) -> u32 {
        self.words[0]
    }

    /// The per-face base position decoded from `w0`.
    #[must_use]
    pub fn base_position(&self) -> [f32; 3] {
        decode_base_position(self.pos_packed())
    }

    /// `w1`: raw colour word. Byte 0 is the ignored +4 byte; bytes 1..=3 are
    /// R, G, B (the +8 byte of the written stream was overwritten by the
    /// brightness word).
    #[must_use]
    pub const fn colour(&self) -> u32 {
        self.words[1]
    }

    /// `w1` bytes +5..+7: colour/tint as `[r, g, b]`. Byte +4 is never read.
    #[must_use]
    pub const fn rgb(&self) -> [u8; 3] {
        let colour = self.words[1];
        [
            (colour >> 8) as u8,
            (colour >> 16) as u8,
            (colour >> 24) as u8,
        ]
    }

    /// Colour/tint channels as shader-ready `0.0..=1.0` values.
    #[must_use]
    pub fn rgb_unorm(&self) -> [f32; 3] {
        rgb_to_unorm(self.rgb())
    }

    /// `w2`: raw per-corner brightness bytes, corner 0 in the low byte.
    #[must_use]
    pub const fn brightness(&self) -> u32 {
        self.words[2]
    }

    /// Per-corner brightness bytes from `w2`: `[corner 0, corner 1, corner 2,
    /// corner 3]`.
    #[must_use]
    pub const fn brightness_per_corner(&self) -> [u8; CORNERS_PER_FACE] {
        self.words[2].to_le_bytes()
    }

    /// Per-corner brightness as shader-ready `0.0..=1.0` values (`byte / 255`).
    #[must_use]
    pub fn brightness_unorm(&self) -> [f32; CORNERS_PER_FACE] {
        brightness_to_unorm(self.brightness_per_corner())
    }

    /// `w3`/`w4`: raw light-map words.
    #[must_use]
    pub const fn light(&self) -> [u32; 2] {
        [self.words[3], self.words[4]]
    }

    /// Four 16-bit light-map coordinates: low/high halves of `w3` are corners
    /// 0/1, low/high halves of `w4` are corners 2/3.
    #[must_use]
    pub const fn lightmap(&self) -> [u16; CORNERS_PER_FACE] {
        [
            self.words[3] as u16,
            (self.words[3] >> 16) as u16,
            self.words[4] as u16,
            (self.words[4] >> 16) as u16,
        ]
    }

    /// Per-corner light-map `(x, y)` pairs, each byte normalized by 255 like
    /// `unpackUnorm(lightCoordUint).xy` in `terrain.vsh`.
    #[must_use]
    pub fn lightmap_unorm(&self) -> [[f32; 2]; CORNERS_PER_FACE] {
        lightmap_to_unorm(self.lightmap())
    }

    /// `w5`, byte offset 20: index into the trailing baked-quad palette.
    #[must_use]
    pub const fn baked_quad_index(&self) -> u32 {
        self.words[5]
    }

    /// `w6`/`w7`: reserved padding; never written by 26.4 and ignored.
    #[must_use]
    pub const fn reserved(&self) -> [u32; 2] {
        [self.words[6], self.words[7]]
    }

    /// The oracle's face/palette recognition predicate.
    ///
    /// A packed position never sets bits 24..31, while a baked corner float
    /// (for example `0.031f == 0x3CF5C28F`) always sets at least one of them.
    /// The baked index is additionally bounded by the buffer's record capacity
    /// so a malformed record cannot make the scan run away.
    #[must_use]
    pub fn is_face_record(&self, capacity: usize) -> bool {
        self.pos_packed() >> 24 == 0 && (self.baked_quad_index() as usize) < capacity
    }

    /// Expand this face against a baked palette.
    ///
    /// # Errors
    ///
    /// [`DecodeError::BakedIndexOutOfRange`] when the record references a
    /// palette entry the buffer does not contain.
    pub fn decode(&self, palette: &BakedPalette<'_>) -> Result<Face, DecodeError> {
        let baked_quad_index = self.baked_quad_index();
        let baked =
            palette
                .get(baked_quad_index as usize)
                .ok_or(DecodeError::BakedIndexOutOfRange {
                    baked_quad_index,
                    baked_quads: palette.len(),
                })?;
        let base = self.base_position();
        let mut corners = [[0.0f32; 3]; CORNERS_PER_FACE];
        for (corner, offset) in corners.iter_mut().zip(baked.corners) {
            *corner = [
                base[0] + offset[0],
                base[1] + offset[1],
                base[2] + offset[2],
            ];
        }
        let normal = quad_normal(&corners);
        Ok(Face {
            base,
            baked_quad_index,
            corners,
            rgb: self.rgb(),
            brightness: self.brightness_per_corner(),
            lightmap: self.lightmap(),
            uvs: baked.uvs,
            normal,
        })
    }
}

/// One baked-palette entry: four corner offsets and their atlas UVs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BakedQuad {
    /// Corner offsets added to the face base position.
    pub corners: [[f32; 3]; CORNERS_PER_FACE],
    /// Per-corner atlas UVs from the two little-endian `f32`s at corner +12.
    pub uvs: [[f32; 2]; CORNERS_PER_FACE],
}

impl BakedQuad {
    /// The atlas UV of one corner, or `None` when `corner >= 4`.
    #[must_use]
    pub fn uv(&self, corner: usize) -> Option<[f32; 2]> {
        self.uvs.get(corner).copied()
    }
}

/// Borrowed view of the trailing baked-quad palette.
///
/// The palette length is `bytes.len() / 128`, exactly like the oracle: a
/// partial trailing entry is ignored. It is a paletted *set*, not one record per
/// face; faces select entries with `bakedQuadIndex`.
#[derive(Debug, Clone, Copy)]
pub struct BakedPalette<'a> {
    bytes: &'a [u8],
}

impl<'a> BakedPalette<'a> {
    /// Wrap the bytes that follow the face region.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    /// Number of complete 128 B palette entries.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.bytes.len() / BAKED_QUAD_STRIDE
    }

    /// Whether the palette has no complete entry.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The raw palette bytes (including any partial trailing entry).
    #[must_use]
    pub const fn bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Fetch one entry, or `None` when `index >= self.len()`.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<BakedQuad> {
        let start = index.checked_mul(BAKED_QUAD_STRIDE)?;
        let end = start.checked_add(BAKED_QUAD_STRIDE)?;
        let bytes = self.bytes.get(start..end)?;
        let mut corners = [[0.0f32; 3]; CORNERS_PER_FACE];
        let mut uvs = [[0.0f32; 2]; CORNERS_PER_FACE];
        for (corner, chunk) in corners.iter_mut().zip(bytes.chunks_exact(CORNER_STRIDE)) {
            *corner = [read_f32(chunk, 0), read_f32(chunk, 4), read_f32(chunk, 8)];
        }
        for (uv, chunk) in uvs.iter_mut().zip(bytes.chunks_exact(CORNER_STRIDE)) {
            *uv = [
                read_f32(chunk, PALETTE_UV_OFFSET),
                read_f32(chunk, PALETTE_UV_OFFSET + 4),
            ];
        }
        Some(BakedQuad { corners, uvs })
    }
}

/// A fully decoded section: float3 positions plus the indices the BLAS needs,
/// and per-face attribute streams parallel to `faces`.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedSection {
    /// Number of packed face records recovered from the stream.
    pub faces: usize,
    /// Number of complete 128 B baked-quad entries found after the faces.
    pub baked_quads: usize,
    /// Four corners per face, in face order.
    pub positions: Vec<[f32; 3]>,
    /// Six `u32` indices per face (two triangles), in face order.
    pub indices: Vec<u32>,
    /// One `[r, g, b]` colour/tint triple per face, in face order.
    pub rgb: Vec<[u8; 3]>,
    /// One four-byte brightness array per face, in face order.
    pub brightness: Vec<[u8; CORNERS_PER_FACE]>,
    /// One four-coordinate 16-bit light-map array per face, in face order.
    pub lightmap: Vec<[u16; CORNERS_PER_FACE]>,
    /// Four atlas UVs per face, in corner order, in face order.
    pub uvs: Vec<[[f32; 2]; CORNERS_PER_FACE]>,
    /// One normalized geometric face normal per face, in face order.
    pub normals: Vec<[f32; 3]>,
    /// Fraction of corners inside `[-1, 17]^3`; at least 0.99 on success.
    pub in_range: f32,
    /// Bounds of the decoded positions.
    pub bounds: SectionBounds,
}

impl DecodedSection {
    /// Number of decoded vertices (`faces * 4`).
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Number of decoded triangles (`faces * 2`).
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Flatten to the tightly packed `float3` layout a D3D12 vertex buffer
    /// takes (`stride = 12`, matching the oracle's live BLAS stride).
    #[must_use]
    pub fn flat_positions(&self) -> Vec<f32> {
        let mut out = Vec::with_capacity(self.positions.len() * 3);
        self.flat_positions_into(&mut out);
        out
    }

    /// [`DecodedSection::flat_positions`] without allocating a fresh vector.
    pub fn flat_positions_into(&self, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(self.positions.len() * 3);
        for position in &self.positions {
            out.extend_from_slice(position);
        }
    }
}

/// Axis-aligned bounds of the decoded section-local positions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SectionBounds {
    /// Component-wise minimum.
    pub lo: [f32; 3],
    /// Component-wise maximum.
    pub hi: [f32; 3],
}

/// Why a byte stream is not a decodable 26.4 packed terrain section.
///
/// The variants mirror the oracle's rejection points; they carry the numbers a
/// diagnostics line needs, so the future scene module can log and count
/// failures without re-decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// Fewer than one 32 B face record.
    TooShort {
        /// Received byte count.
        bytes: usize,
    },
    /// An explicit face count from compile metadata is zero or larger than the
    /// buffer's 32 B record capacity.
    InvalidFaceCount {
        /// Explicit face count requested by the caller.
        faces: usize,
        /// Maximum number of 32 B records the buffer can hold.
        capacity: usize,
    },
    /// The first record does not look like a face (bits 24..31 set, or its
    /// `bakedQuadIndex` is beyond the buffer's record capacity).
    NoFaceRecords {
        /// Received byte count.
        bytes: usize,
    },
    /// No complete 128 B palette entry follows the face region.
    NoBakedPalette {
        /// Bytes consumed by the recovered face region.
        face_bytes: usize,
        /// Received byte count.
        total_bytes: usize,
    },
    /// A face selects a palette entry that is not present.
    BakedIndexOutOfRange {
        /// The record's `bakedQuadIndex`.
        baked_quad_index: u32,
        /// Complete palette entries present.
        baked_quads: usize,
    },
    /// Fewer than [`MIN_IN_RANGE_FRACTION`] of the corners landed inside the
    /// section range, so the stream was not decoded as packed terrain.
    InsufficientInRange {
        /// Corners inside the range.
        in_range: usize,
        /// Decoded corners in total.
        total: usize,
    },
}

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooShort { bytes } => write!(
                f,
                "packed terrain stream is {bytes} B; at least {FACE_STRIDE} B are required"
            ),
            Self::InvalidFaceCount { faces, capacity } => {
                write!(f, "explicit face count {faces} is outside 1..={capacity}")
            }
            Self::NoFaceRecords { bytes } => write!(
                f,
                "no packed face record found in {bytes} B (bits 24..31 set, or \
                 bakedQuadIndex beyond the {}-record capacity)",
                face_capacity(*bytes)
            ),
            Self::NoBakedPalette {
                face_bytes,
                total_bytes,
            } => write!(
                f,
                "no complete {BAKED_QUAD_STRIDE} B baked-quad entry after the \
                 {face_bytes} face bytes ({total_bytes} B total)"
            ),
            Self::BakedIndexOutOfRange {
                baked_quad_index,
                baked_quads,
            } => write!(
                f,
                "bakedQuadIndex {baked_quad_index} is outside the palette \
                 ({baked_quads} entries)"
            ),
            Self::InsufficientInRange { in_range, total } => write!(
                f,
                "only {in_range} of {total} decoded corners are inside \
                 [{SECTION_RANGE_LO}, {SECTION_RANGE_HI}]; rejecting the section"
            ),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decode one face record against a baked palette.
///
/// # Errors
///
/// [`DecodeError::BakedIndexOutOfRange`] when the record references a missing
/// palette entry.
pub fn decode_face(
    face_bytes: &[u8; FACE_STRIDE],
    palette: &BakedPalette<'_>,
) -> Result<Face, DecodeError> {
    PackedFace::from_bytes(face_bytes).decode(palette)
}

/// Recover the number of packed face records at the head of `bytes`.
///
/// The syntactic scan stops at the first record that is not face-like (see
/// [`PackedFace::is_face_record`]). It is the frozen oracle's recovery rule and
/// relies on palette padding not looking like a face record: a palette corner
/// whose first float is `0.0` has a face-like first word, so the raw scan can
/// over-count when its unwritten +20..32 padding is small.
///
/// This function runs the same validation as [`decode_section`]: when the raw
/// count (or a shorter count that drops only `posPacked == 0` records) yields a
/// fully valid section, that validated count is returned. When the stream does
/// not fully decode, it still returns the syntactic count so callers can report
/// a diagnostic hint; use [`decode_section`] to get the typed rejection.
/// Prefer [`decode_section_with_face_count`] when compile metadata supplies the
/// exact count.
///
/// # Errors
///
/// [`DecodeError::TooShort`] for fewer than 32 bytes and
/// [`DecodeError::NoFaceRecords`] when the first record is not a face.
pub fn scan_face_count(bytes: &[u8]) -> Result<usize, DecodeError> {
    let scanned = scan_face_count_raw(bytes)?;
    if decode_section_at_face_count(bytes, scanned).is_ok() {
        return Ok(scanned);
    }
    if let Some(faces) = shorter_valid_face_count(bytes, scanned) {
        return Ok(faces);
    }
    Ok(scanned)
}

fn scan_face_count_raw(bytes: &[u8]) -> Result<usize, DecodeError> {
    let capacity = face_capacity(bytes.len());
    if capacity == 0 {
        return Err(DecodeError::TooShort { bytes: bytes.len() });
    }
    let mut faces = 0usize;
    while faces < capacity
        && PackedFace::from_bytes(face_record_at(bytes, faces)).is_face_record(capacity)
    {
        faces += 1;
    }
    if faces == 0 {
        return Err(DecodeError::NoFaceRecords { bytes: bytes.len() });
    }
    Ok(faces)
}

/// Decode a complete 26.4 packed terrain stream into float3 positions, quad
/// indices, and typed per-face attributes.
///
/// The recovered scan count is tried first, preserving the oracle's behaviour
/// whenever it yields a valid section. Because palette padding (+20..32) is
/// unwritten, the scan can count a palette corner as an extra face when its
/// first offset is exactly `0.0` (`word0 == 0`) and its padding word at +20 is
/// small. If that decomposition fails validation, shorter face counts are
/// tried in descending order, but only while every dropped record has
/// `posPacked == 0` (the only face-like word a real 0.0 palette offset can
/// produce); the first fully valid candidate wins. The error from the scanned
/// count is returned when no candidate validates. Callers with an explicit
/// face count from compile metadata should use
/// [`decode_section_with_face_count`] and avoid the scan entirely.
///
/// `bytes` is the chunk section's SOLID/CUTOUT vertex buffer. For a
/// TRANSLUCENT (water) stream the caller must append the section's cached baked
/// palette first; the translucent buffer itself carries faces only (the oracle
/// does the same splice in `rtUpdateSection`, `dx12_rt_scene.cpp:1081-1100`).
///
/// # Errors
///
/// Every rejection is a [`DecodeError`]; a section without a usable palette is
/// rejected rather than approximated.
pub fn decode_section(bytes: &[u8]) -> Result<DecodedSection, DecodeError> {
    let scanned = scan_face_count_raw(bytes)?;
    let scanned_error = match decode_section_at_face_count(bytes, scanned) {
        Ok(decoded) => return Ok(decoded),
        Err(error) => error,
    };
    if let Some(faces) = shorter_valid_face_count(bytes, scanned) {
        return decode_section_at_face_count(bytes, faces);
    }
    Err(scanned_error)
}

/// Try shorter face counts after the scanned decomposition failed validation.
/// Only leading palette-corner-like records (`posPacked == 0`) may be dropped.
fn shorter_valid_face_count(bytes: &[u8], scanned: usize) -> Option<usize> {
    for faces in (1..scanned).rev() {
        // The only palette-corner word that passes `is_face_record` is an
        // exactly-zero first offset (word 0 == 0). Never drop a real face.
        if PackedFace::from_bytes(face_record_at(bytes, faces)).pos_packed() != 0 {
            break;
        }
        if decode_section_at_face_count(bytes, faces).is_ok() {
            return Some(faces);
        }
    }
    None
}

/// Decode a 26.4 packed terrain stream with an explicit face count.
///
/// This is the hardening path for callers that carry the real face count from
/// compile metadata (for example the SOLID/CUTOUT face count recorded beside a
/// TRANSLUCENT faces-only buffer). It does not inspect palette padding or run
/// the face-like scan; the palette is still taken from the bytes after
/// `faces * 32` and every geometry/palette rejection rule is unchanged.
///
/// # Errors
///
/// [`DecodeError::InvalidFaceCount`] when `faces` is zero or exceeds
/// [`face_capacity`], plus every error [`decode_section`] can return.
pub fn decode_section_with_face_count(
    bytes: &[u8],
    faces: usize,
) -> Result<DecodedSection, DecodeError> {
    let capacity = face_capacity(bytes.len());
    if capacity == 0 {
        return Err(DecodeError::TooShort { bytes: bytes.len() });
    }
    if faces == 0 || faces > capacity {
        return Err(DecodeError::InvalidFaceCount { faces, capacity });
    }
    decode_section_at_face_count(bytes, faces)
}

fn decode_section_at_face_count(bytes: &[u8], faces: usize) -> Result<DecodedSection, DecodeError> {
    let capacity = face_capacity(bytes.len());
    if capacity == 0 {
        return Err(DecodeError::TooShort { bytes: bytes.len() });
    }
    if faces == 0 || faces > capacity {
        return Err(DecodeError::InvalidFaceCount { faces, capacity });
    }
    let face_bytes = faces * FACE_STRIDE;
    let palette = BakedPalette::new(&bytes[face_bytes..]);
    if palette.is_empty() {
        return Err(DecodeError::NoBakedPalette {
            face_bytes,
            total_bytes: bytes.len(),
        });
    }
    let baked_quads = palette.len();
    for index in 0..faces {
        let baked_quad_index =
            PackedFace::from_bytes(face_record_at(bytes, index)).baked_quad_index();
        if baked_quad_index as usize >= baked_quads {
            return Err(DecodeError::BakedIndexOutOfRange {
                baked_quad_index,
                baked_quads,
            });
        }
    }

    let mut positions = Vec::with_capacity(faces * CORNERS_PER_FACE);
    let mut indices = Vec::with_capacity(faces * INDICES_PER_FACE);
    let mut rgb = Vec::with_capacity(faces);
    let mut brightness = Vec::with_capacity(faces);
    let mut lightmap = Vec::with_capacity(faces);
    let mut uvs = Vec::with_capacity(faces);
    let mut normals = Vec::with_capacity(faces);
    let mut lo = [1.0e30f32; 3];
    let mut hi = [-1.0e30f32; 3];
    let mut in_range = 0usize;

    for index in 0..faces {
        let face = PackedFace::from_bytes(face_record_at(bytes, index)).decode(&palette)?;
        rgb.push(face.rgb);
        brightness.push(face.brightness);
        lightmap.push(face.lightmap);
        uvs.push(face.uvs);
        normals.push(face.normal);
        for corner in face.corners {
            for (axis, &value) in corner.iter().enumerate() {
                if value < lo[axis] {
                    lo[axis] = value;
                }
                if value > hi[axis] {
                    hi[axis] = value;
                }
            }
            if corner
                .iter()
                .all(|value| (SECTION_RANGE_LO..=SECTION_RANGE_HI).contains(value))
            {
                in_range += 1;
            }
            positions.push(corner);
        }

        let base_index = index as u32 * CORNERS_PER_FACE as u32;
        for local in QUAD_INDICES {
            indices.push(base_index + local);
        }
    }

    let total = faces * CORNERS_PER_FACE;
    // The oracle divides in double and narrows to float; keep that bit-for-bit
    // around the 0.99 threshold.
    let in_range_fraction = (in_range as f64 / total as f64) as f32;
    if in_range_fraction < MIN_IN_RANGE_FRACTION {
        return Err(DecodeError::InsufficientInRange { in_range, total });
    }

    Ok(DecodedSection {
        faces,
        baked_quads,
        positions,
        indices,
        rgb,
        brightness,
        lightmap,
        uvs,
        normals,
        in_range: in_range_fraction,
        bounds: SectionBounds { lo, hi },
    })
}

/// Geometric normal of a quad in corner order, using Newell's method in f64
/// and normalizing to f32. A degenerate or non-finite quad yields `[0.0; 3]`.
fn quad_normal(corners: &[[f32; 3]; CORNERS_PER_FACE]) -> [f32; 3] {
    if corners.iter().flatten().any(|value| !value.is_finite()) {
        return [0.0; 3];
    }
    let mut normal = [0.0f64; 3];
    for corner in 0..CORNERS_PER_FACE {
        let current = corners[corner].map(f64::from);
        let next = corners[(corner + 1) % CORNERS_PER_FACE].map(f64::from);
        normal[0] += (current[1] - next[1]) * (current[2] + next[2]);
        normal[1] += (current[2] - next[2]) * (current[0] + next[0]);
        normal[2] += (current[0] - next[0]) * (current[1] + next[1]);
    }
    let length_squared = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
    if !length_squared.is_finite() || length_squared == 0.0 {
        return [0.0; 3];
    }
    let inverse_length = 1.0 / length_squared.sqrt();
    [
        (normal[0] * inverse_length) as f32,
        (normal[1] * inverse_length) as f32,
        (normal[2] * inverse_length) as f32,
    ]
}

#[inline]
fn face_record_at(bytes: &[u8], index: usize) -> &[u8; FACE_STRIDE] {
    let start = index * FACE_STRIDE;
    bytes[start..start + FACE_STRIDE]
        .try_into()
        .expect("caller guarantees a full face record inside the slice")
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The captured first section dumped by the C++ oracle
    /// (`rt-section-raw.bin`, `dx12_rt_scene.cpp:1204`).
    ///
    /// sha256 = 2dfe311279bb42f0630ab5c3dbb78e08f299f2abec7f5be50740c51d2f330328
    /// 1696 B = 29 face records (928 B) + 6 baked-quad entries (768 B).
    pub(crate) const FIXTURE_HEX: &str = concat!(
        "1607ac00ff77ab2f336666337ce470ec60ec5ce40000000000000000000000001607ac00ff77ab2fffffffff50f060f0",
        "50f040f00100000000000000000000001607ac00ff77ab2fcccccccc40f050f060f050f0020000000000000000000000",
        "1607ac00ff77ab2f7a28287a70e87ce05ce060e80300000000000000000000001607ac00ff77ab2f99995b7a60f070f0",
        "80e870ec0400000000000000000000001607ac00ff77ab2f7a5b999950ec58e850f040f0050000000000000000000000",
        "0707bb00ff77ab2f6666333390ec90ec7ce47ce40000000000000000000000000707bb00ff77ab2fffffffff70f070f0",
        "60f060f00100000000000000000000000707bb00ff77ab2fa37acccc60ec70e880f070f0020000000000000000000000",
        "0707bb00ff77ab2fcccc7aa370f080f070e860ec0300000000000000000000000707bb00ff77ab2f9999999980f090f0",
        "90f080f00400000000000000000000000707bb00ff77ab2f5b1e1e5b60e868e068e060e8050000000000000000000000",
        "1607bb00ff77ab2fffffffff60f060f050f050f00100000000000000000000001607bb00ff77ab2fa37a7aa350ec60e8",
        "70e860ec0200000000000000000000001607bb00ff77ab2fa37a7aa360ec70e860e850ec030000000000000000000000",
        "1607bb00ff77ab2f7a5b5b7a70ec80e880e870ec0400000000000000000000001607bb00ff77ab2f7a5b5b7a50ec58e8",
        "58e850ec0500000000000000000000002507bb00ff77ab2f333366665ce45ce450ec50ec000000000000000000000000",
        "2507bb00ff77ab2fffffffff50f050f040f040f00100000000000000000000002507bb00ff77ab2fcccc7aa340f050f0",
        "60e850ec0200000000000000000000002507bb00ff77ab2fa37acccc50ec60e850f040f0030000000000000000000000",
        "2507bb00ff77ab2f5b1e1e5b60e868e068e060e80400000000000000000000002507bb00ff77ab2f9999999940f048f0",
        "48f040f00500000000000000000000001607ca00ff77ab2f6633336670ec7ce45ce460ec000000000000000000000000",
        "1607ca00ff77ab2fffffffff60f050f040f050f00100000000000000000000001607ca00ff77ab2f7a28287a60e85ce0",
        "7ce070e80200000000000000000000001607ca00ff77ab2fcccccccc50f060f050f040f0030000000000000000000000",
        "1607ca00ff77ab2f7a5b999970ec80e870f060f00400000000000000000000001607ca00ff77ab2f99995b7a40f050f0",
        "58e850ec05000000000000000000000000000000000000000000803f0000743f0000883effffffff0000000000000000",
        "0000000000000000000000000000743f00008c3effffffff00000000000000000000803f00000000000000000000763f",
        "00008c3effffffff00000000000000000000803f000000000000803f0000763f0000883effffffff0000000000000000",
        "000000000000803f000000000000743f0000883effffffff0000000000000000000000000000803f0000803f0000743f",
        "00008c3effffffff00000000000000000000803f0000803f0000803f0000763f00008c3effffffff0000000000000000",
        "0000803f0000803f000000000000763f0000883effffffff00000000000000000000803f0000803f000000000000743f",
        "0000883effffffff00000000000000000000803f00000000000000000000743f00008c3effffffff0000000000000000",
        "0000000000000000000000000000763f00008c3effffffff0000000000000000000000000000803f000000000000763f",
        "0000883effffffff0000000000000000000000000000803f0000803f0000743f0000883effffffff0000000000000000",
        "00000000000000000000803f0000743f00008c3effffffff00000000000000000000803f000000000000803f0000763f",
        "00008c3effffffff00000000000000000000803f0000803f0000803f0000763f0000883effffffff0000000000000000",
        "000000000000803f000000000000743f0000883effffffff00000000000000000000000000000000000000000000743f",
        "00008c3effffffff000000000000000000000000000000000000803f0000763f00008c3effffffff0000000000000000",
        "000000000000803f0000803f0000763f0000883effffffff00000000000000000000803f0000803f0000803f0000743f",
        "0000883effffffff00000000000000000000803f000000000000803f0000743f00008c3effffffff0000000000000000",
        "0000803f00000000000000000000763f00008c3effffffff00000000000000000000803f0000803f000000000000763f",
        "0000883effffffff0000000000000000",
    );

    /// Bit patterns of the first six decoded faces from the capture above.
    /// They are the six faces of block `(1, 0, 11)`; `0x3f800000` = 1.0,
    /// `0x40000000` = 2.0, `0x41300000` = 11.0, `0x41400000` = 12.0.
    #[allow(clippy::unreadable_literal)]
    const FIXTURE_FIRST_FACES: [[[u32; 3]; 4]; 6] = [
        [
            [0x3f80_0000, 0x0000_0000, 0x4140_0000],
            [0x3f80_0000, 0x0000_0000, 0x4130_0000],
            [0x4000_0000, 0x0000_0000, 0x4130_0000],
            [0x4000_0000, 0x0000_0000, 0x4140_0000],
        ],
        [
            [0x3f80_0000, 0x3f80_0000, 0x4130_0000],
            [0x3f80_0000, 0x3f80_0000, 0x4140_0000],
            [0x4000_0000, 0x3f80_0000, 0x4140_0000],
            [0x4000_0000, 0x3f80_0000, 0x4130_0000],
        ],
        [
            [0x4000_0000, 0x3f80_0000, 0x4130_0000],
            [0x4000_0000, 0x0000_0000, 0x4130_0000],
            [0x3f80_0000, 0x0000_0000, 0x4130_0000],
            [0x3f80_0000, 0x3f80_0000, 0x4130_0000],
        ],
        [
            [0x3f80_0000, 0x3f80_0000, 0x4140_0000],
            [0x3f80_0000, 0x0000_0000, 0x4140_0000],
            [0x4000_0000, 0x0000_0000, 0x4140_0000],
            [0x4000_0000, 0x3f80_0000, 0x4140_0000],
        ],
        [
            [0x3f80_0000, 0x3f80_0000, 0x4130_0000],
            [0x3f80_0000, 0x0000_0000, 0x4130_0000],
            [0x3f80_0000, 0x0000_0000, 0x4140_0000],
            [0x3f80_0000, 0x3f80_0000, 0x4140_0000],
        ],
        [
            [0x4000_0000, 0x3f80_0000, 0x4140_0000],
            [0x4000_0000, 0x0000_0000, 0x4140_0000],
            [0x4000_0000, 0x0000_0000, 0x4130_0000],
            [0x4000_0000, 0x3f80_0000, 0x4130_0000],
        ],
    ];

    fn hex_bytes(hex: &str) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(hex.len() / 2);
        let mut chunks = hex.as_bytes().chunks_exact(2);
        for pair in &mut chunks {
            let pair = core::str::from_utf8(pair).expect("fixture hex is ASCII");
            bytes.push(u8::from_str_radix(pair, 16).expect("fixture hex is valid"));
        }
        assert!(
            chunks.remainder().is_empty(),
            "fixture hex has an odd nibble"
        );
        bytes
    }

    /// The captured fixture bytes, for the W4.1 scene tests (which replay the same decode through
    /// the upload contract). `cfg(test)` only: the shipped path never reads a capture.
    pub(crate) fn fixture_section_bytes() -> Vec<u8> {
        hex_bytes(FIXTURE_HEX)
    }

    fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn write_f32(bytes: &mut [u8], offset: usize, value: f32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    /// Real captures carry `0xFFFFFFFF` at corner+20; the face scan uses that
    /// (or a non-zero first float) to stop at the palette boundary.
    fn write_palette_corner(bytes: &mut [u8], quad: usize, corner: usize, xyz: [f32; 3]) {
        let offset = quad * BAKED_QUAD_STRIDE + corner * CORNER_STRIDE;
        for (axis, value) in xyz.into_iter().enumerate() {
            write_f32(bytes, offset + axis * 4, value);
        }
        write_u32(bytes, offset + 20, 0xFFFF_FFFF);
    }

    fn face_bytes(words: [u32; 8]) -> [u8; FACE_STRIDE] {
        let mut bytes = [0u8; FACE_STRIDE];
        for (index, word) in words.into_iter().enumerate() {
            write_u32(&mut bytes, index * 4, word);
        }
        bytes
    }

    fn palette_bytes(quads: &[[[f32; 3]; CORNERS_PER_FACE]]) -> Vec<u8> {
        let mut bytes = vec![0u8; quads.len() * BAKED_QUAD_STRIDE];
        for (quad, corners) in quads.iter().enumerate() {
            for (corner, xyz) in corners.iter().enumerate() {
                write_palette_corner(&mut bytes, quad, corner, *xyz);
            }
        }
        bytes
    }

    fn section_bytes(faces: &[[u32; 8]], quads: &[[[f32; 3]; CORNERS_PER_FACE]]) -> Vec<u8> {
        let mut bytes =
            Vec::with_capacity(faces.len() * FACE_STRIDE + quads.len() * BAKED_QUAD_STRIDE);
        for words in faces {
            bytes.extend_from_slice(&face_bytes(*words));
        }
        bytes.extend_from_slice(&palette_bytes(quads));
        bytes
    }

    /// Overwrite only bytes 26.4 never writes: face +4, face +24..32, and
    /// baked-corner +20..32.
    fn fill_ignored_padding(bytes: &mut [u8], faces: usize, baked_quads: usize, fill: u8) {
        for face in 0..faces {
            let base = face * FACE_STRIDE;
            bytes[base + 4] = fill;
            bytes[base + 24..base + FACE_STRIDE].fill(fill);
        }
        let palette_start = faces * FACE_STRIDE;
        for quad in 0..baked_quads {
            for corner in 0..CORNERS_PER_FACE {
                let base = palette_start + quad * BAKED_QUAD_STRIDE + corner * CORNER_STRIDE;
                bytes[base + PALETTE_CORNER_DATA_BYTES..base + CORNER_STRIDE].fill(fill);
            }
        }
    }

    fn bits([x, y, z]: [f32; 3]) -> [u32; 3] {
        [x.to_bits(), y.to_bits(), z.to_bits()]
    }

    fn unit_quad() -> [[[f32; 3]; CORNERS_PER_FACE]; 1] {
        [[
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0],
        ]]
    }

    #[test]
    fn constants_match_the_264_oracle() {
        assert_eq!(FACE_STRIDE, 32);
        assert_eq!(CORNER_STRIDE, 32);
        assert_eq!(CORNERS_PER_FACE, 4);
        assert_eq!(BAKED_QUAD_STRIDE, 128);
        assert_eq!(INDICES_PER_FACE, 6);
        assert_eq!(QUAD_INDICES, [0, 1, 2, 2, 3, 0]);
        assert_eq!(POSITION_BIAS, 7);
        assert_eq!(POSITION_QUANTUM, 15.0);
        assert_eq!(BAKED_QUAD_INDEX_OFFSET, 20);
        assert_eq!(RGB_BYTE_OFFSET, 5);
        assert_eq!(BRIGHTNESS_BYTE_OFFSET, 8);
        assert_eq!(LIGHTMAP_BYTE_OFFSET, 12);
        assert_eq!(PALETTE_UV_OFFSET, 12);
        assert_eq!(PALETTE_CORNER_DATA_BYTES, 20);
        assert_eq!(SECTION_RANGE_LO, -1.0);
        assert_eq!(SECTION_RANGE_HI, 17.0);
        assert_eq!(MIN_IN_RANGE_FRACTION, 0.99);
        assert_eq!(POSITION_WORD_MASK, 0x00FF_FFFF);
    }

    #[test]
    fn base_position_decode_is_exact() {
        // Captured first word: x=0x16 (22) -> 1.0, y=0x07 (7) -> 0.0,
        // z=0xAC (172) -> 11.0. The bytes are unsigned.
        assert_eq!(
            decode_base_position(0x00AC_0716).map(f32::to_bits),
            bits([1.0, 0.0, 11.0])
        );
        // x=14 -> 7/15, y=16 -> 9/15, z=7 -> 0.
        assert_eq!(
            decode_base_position(0x0007_100E).map(f32::to_bits),
            bits([7.0 / 15.0, 9.0 / 15.0, 0.0])
        );
        // Byte 0 is the lowest quantum, byte 255 the highest.
        assert_eq!(
            decode_base_position(0).map(f32::to_bits),
            bits([-7.0 / 15.0, -7.0 / 15.0, -7.0 / 15.0])
        );
        assert_eq!(
            decode_base_position(0x00FF_FFFF).map(f32::to_bits),
            bits([248.0 / 15.0, 248.0 / 15.0, 248.0 / 15.0])
        );
        assert_eq!(face_capacity(0), 0);
        assert_eq!(face_capacity(FACE_STRIDE - 1), 0);
        assert_eq!(face_capacity(1696), 53);
    }

    #[test]
    fn synthetic_face_decodes_exact_vectors() {
        let words = [
            0x0007_100E,
            0x1122_3344,
            0x5566_7788,
            0x99AA_BBCC,
            0xDEAD_BEEF,
            0,
            0,
            0,
        ];
        let record = face_bytes(words);
        let palette_data = palette_bytes(&unit_quad());
        let palette = BakedPalette::new(&palette_data);

        let face = PackedFace::from_bytes(&record);
        assert_eq!(face.pos_packed(), 0x0007_100E);
        assert_eq!(face.colour(), 0x1122_3344);
        assert_eq!(face.brightness(), 0x5566_7788);
        assert_eq!(face.light(), [0x99AA_BBCC, 0xDEAD_BEEF]);
        assert_eq!(face.rgb(), [0x33, 0x22, 0x11]);
        assert_eq!(face.brightness_per_corner(), [0x88, 0x77, 0x66, 0x55]);
        assert_eq!(face.lightmap(), [0xBBCC, 0x99AA, 0xBEEF, 0xDEAD]);
        assert_eq!(face.baked_quad_index(), 0);
        assert_eq!(face.reserved(), [0, 0]);
        assert_eq!(face.words(), words);
        assert!(face.is_face_record(5));

        let decoded = decode_face(&record, &palette).expect("synthetic face decodes");
        let base = decode_base_position(0x0007_100E);
        assert_eq!(bits(decoded.base), bits(base));
        assert_eq!(decoded.baked_quad_index, 0);
        assert_eq!(decoded.rgb, [0x33, 0x22, 0x11]);
        assert_eq!(decoded.brightness, [0x88, 0x77, 0x66, 0x55]);
        assert_eq!(decoded.lightmap, [0xBBCC, 0x99AA, 0xBEEF, 0xDEAD]);
        assert_eq!(decoded.uvs, [[0.0, 0.0]; CORNERS_PER_FACE]);
        assert_eq!(decoded.normal.map(f32::to_bits), bits([0.0, -1.0, 0.0]));
        assert_eq!(bits(decoded.corners[0]), bits([base[0], base[1], base[2]]));
        assert_eq!(
            bits(decoded.corners[1]),
            bits([base[0] + 1.0, base[1], base[2]])
        );
        assert_eq!(
            bits(decoded.corners[2]),
            bits([base[0] + 1.0, base[1], base[2] + 1.0])
        );
        assert_eq!(
            bits(decoded.corners[3]),
            bits([base[0], base[1], base[2] + 1.0])
        );
        assert_eq!(decoded.indices(), QUAD_INDICES);
    }

    #[test]
    fn captured_section_decodes_like_the_cpp_oracle() {
        let bytes = hex_bytes(FIXTURE_HEX);
        assert_eq!(bytes.len(), 1696);

        // The Java-side count is the byte-derived upper bound (53); the real
        // face count is 29 (the archived oracle log: javaVerts=53 faces=29).
        assert_eq!(face_capacity(bytes.len()), 53);
        assert_eq!(scan_face_count(&bytes).expect("scan finds faces"), 29);

        let decoded = decode_section(&bytes).expect("captured 26.4 section decodes");
        assert_eq!(decoded.faces, 29);
        assert_eq!(decoded.baked_quads, 6);
        assert_eq!(decoded.vertex_count(), 116);
        assert_eq!(decoded.indices.len(), 174);
        assert_eq!(decoded.triangle_count(), 58);
        assert_eq!(decoded.in_range.to_bits(), 1.0f32.to_bits());
        assert_eq!(decoded.bounds.lo.map(f32::to_bits), bits([0.0, 0.0, 11.0]));
        assert_eq!(decoded.bounds.hi.map(f32::to_bits), bits([3.0, 1.0, 14.0]));

        // Field offsets and values on the first record: posPacked, colour,
        // brightness, both light words, and bakedQuadIndex at byte 20.
        let first = PackedFace::from_bytes(face_record_at(&bytes, 0));
        assert_eq!(first.pos_packed(), 0x00AC_0716);
        assert_eq!(first.colour(), 0x2FAB_77FF);
        assert_eq!(first.brightness(), 0x3366_6633);
        assert_eq!(first.light(), [0xEC70_E47C, 0xE45C_EC60]);
        assert_eq!(first.baked_quad_index(), 0);
        assert_eq!(first.reserved(), [0, 0]);
        assert_eq!(
            first.base_position().map(f32::to_bits),
            bits([1.0, 0.0, 11.0])
        );

        // The first six faces are the six faces of block (1, 0, 11), using
        // palette entries 0..5. Compare exact bit patterns, not epsilons.
        for (face, expected) in FIXTURE_FIRST_FACES.iter().enumerate() {
            let record = PackedFace::from_bytes(face_record_at(&bytes, face));
            assert_eq!(record.baked_quad_index(), face as u32);
            let first_corner = face * CORNERS_PER_FACE;
            for corner in 0..CORNERS_PER_FACE {
                assert_eq!(
                    bits(decoded.positions[first_corner + corner]),
                    expected[corner],
                    "face {face} corner {corner}"
                );
            }
            let expected_indices: [u32; INDICES_PER_FACE] =
                core::array::from_fn(|i| (face as u32) * 4 + QUAD_INDICES[i]);
            assert_eq!(
                &decoded.indices[face * INDICES_PER_FACE..(face + 1) * INDICES_PER_FACE],
                &expected_indices[..]
            );
        }

        // Every palette corner offset is a unit offset (0.0 or 1.0), and every
        // decoded corner differs from its face base by at most one block.
        let palette = BakedPalette::new(&bytes[decoded.faces * FACE_STRIDE..]);
        assert_eq!(palette.len(), 6);
        for quad in 0..palette.len() {
            for corner in palette.get(quad).expect("palette entry").corners {
                for value in corner {
                    assert!(
                        value == 0.0 || value == 1.0,
                        "capture corner offset {value} is not a unit offset"
                    );
                }
            }
        }
        for face in 0..decoded.faces {
            let base = PackedFace::from_bytes(face_record_at(&bytes, face)).base_position();
            for corner in 0..CORNERS_PER_FACE {
                for axis in 0..3 {
                    let offset =
                        decoded.positions[face * CORNERS_PER_FACE + corner][axis] - base[axis];
                    assert!(
                        (-1.0..=1.0).contains(&offset),
                        "offset {offset} outside [-1, 1]"
                    );
                }
            }
        }
    }

    #[test]
    fn captured_section_exposes_exact_shader_attributes() {
        let bytes = hex_bytes(FIXTURE_HEX);
        let decoded = decode_section(&bytes).expect("captured section decodes");
        let expected_uvs: [[u32; 2]; CORNERS_PER_FACE] = [
            [(61.0f32 / 64.0).to_bits(), (17.0f32 / 64.0).to_bits()],
            [(61.0f32 / 64.0).to_bits(), (35.0f32 / 128.0).to_bits()],
            [(123.0f32 / 128.0).to_bits(), (35.0f32 / 128.0).to_bits()],
            [(123.0f32 / 128.0).to_bits(), (17.0f32 / 64.0).to_bits()],
        ];

        // Every attribute stream is parallel to `faces` (one entry per face).
        assert_eq!(decoded.rgb.len(), decoded.faces);
        assert_eq!(decoded.brightness.len(), decoded.faces);
        assert_eq!(decoded.lightmap.len(), decoded.faces);
        assert_eq!(decoded.uvs.len(), decoded.faces);
        assert_eq!(decoded.normals.len(), decoded.faces);

        // Exact fixture goldens from the audit's independent decode of the
        // 1696 B capture.
        assert_eq!(decoded.rgb[0], [0x77, 0xab, 0x2f]);
        assert_eq!(decoded.brightness[0], [0x33, 0x66, 0x66, 0x33]);
        assert_eq!(decoded.lightmap[0], [0xe47c, 0xec70, 0xec60, 0xe45c]);
        assert_eq!(decoded.uvs[0].map(|uv| uv.map(f32::to_bits)), expected_uvs);
        assert_eq!(decoded.normals[0].map(f32::to_bits), bits([0.0, -1.0, 0.0]));

        // The first six faces are the six faces of block (1,0,11); Newell's
        // method in quad-corner order must recover all six outward normals.
        let expected_normals = [
            bits([0.0, -1.0, 0.0]),
            bits([0.0, 1.0, 0.0]),
            bits([0.0, 0.0, -1.0]),
            bits([0.0, 0.0, 1.0]),
            bits([-1.0, 0.0, 0.0]),
            bits([1.0, 0.0, 0.0]),
        ];
        for (face, expected) in expected_normals.iter().enumerate() {
            assert_eq!(
                decoded.normals[face].map(f32::to_bits),
                *expected,
                "block (1,0,11) face {face} normal"
            );
        }

        // The palette exposes the same four UVs per corner, and out-of-range
        // corner/palette lookups do not fabricate values.
        let palette = BakedPalette::new(&bytes[decoded.faces * FACE_STRIDE..]);
        let quad0 = palette.get(0).expect("quad 0 exists");
        assert_eq!(quad0.uvs.map(|uv| uv.map(f32::to_bits)), expected_uvs);
        assert_eq!(
            quad0.uv(0).map(|uv| uv.map(f32::to_bits)),
            Some(expected_uvs[0])
        );
        assert_eq!(quad0.uv(CORNERS_PER_FACE), None);
        assert!(palette.get(decoded.baked_quads).is_none());

        // Face::decode carries the record and palette attributes verbatim.
        let record0 = PackedFace::from_bytes(face_record_at(&bytes, 0));
        let face0 = record0.decode(&palette).expect("face 0 decodes");
        assert_eq!(face0.rgb, decoded.rgb[0]);
        assert_eq!(face0.brightness, decoded.brightness[0]);
        assert_eq!(face0.lightmap, decoded.lightmap[0]);
        assert_eq!(face0.uvs.map(|uv| uv.map(f32::to_bits)), expected_uvs);
        assert_eq!(
            face0.normal.map(f32::to_bits),
            decoded.normals[0].map(f32::to_bits)
        );

        // PackedFace and Face expose identical typed values, and the normalized
        // helpers follow terrain.vsh: bytes / 255, with each 16-bit light word
        // split into its low and high byte for unpackUnorm(...).xy.
        assert_eq!(record0.rgb(), [0x77, 0xab, 0x2f]);
        assert_eq!(record0.brightness_per_corner(), [0x33, 0x66, 0x66, 0x33]);
        assert_eq!(record0.lightmap(), [0xe47c, 0xec70, 0xec60, 0xe45c]);
        let expected_rgb_unorm = [0x77u8, 0xab, 0x2f].map(|b| (f32::from(b) / 255.0).to_bits());
        let expected_brightness_unorm =
            [0x33u8, 0x66, 0x66, 0x33].map(|b| (f32::from(b) / 255.0).to_bits());
        let expected_lightmap_unorm = [0xe47cu16, 0xec70, 0xec60, 0xe45c].map(|coord| {
            [
                (f32::from(coord as u8) / 255.0).to_bits(),
                (f32::from((coord >> 8) as u8) / 255.0).to_bits(),
            ]
        });
        assert_eq!(record0.rgb_unorm().map(f32::to_bits), expected_rgb_unorm);
        assert_eq!(
            record0.brightness_unorm().map(f32::to_bits),
            expected_brightness_unorm
        );
        assert_eq!(
            record0.lightmap_unorm().map(|uv| uv.map(f32::to_bits)),
            expected_lightmap_unorm
        );
        assert_eq!(face0.rgb_unorm().map(f32::to_bits), expected_rgb_unorm);
        assert_eq!(
            face0.brightness_unorm().map(f32::to_bits),
            expected_brightness_unorm
        );
        assert_eq!(
            face0.lightmap_unorm().map(|uv| uv.map(f32::to_bits)),
            expected_lightmap_unorm
        );
    }

    #[test]
    fn ignored_padding_bytes_do_not_change_the_decode() {
        let fixture = hex_bytes(FIXTURE_HEX);
        let baseline = decode_section(&fixture).expect("fixture decodes");
        assert_eq!(baseline.faces, 29);
        assert_eq!(baseline.baked_quads, 6);

        // 0x00 makes the first two zero-offset palette corners look face-like
        // when their +20 padding is zero: the raw scan counts 31 faces. 0xAA
        // and 0xFF are >= the record capacity, so the raw scan stops at 29.
        // All three must decode identically through both entry points.
        for fill in [0x00u8, 0xAA, 0xFF] {
            let mut bytes = fixture.clone();
            fill_ignored_padding(&mut bytes, baseline.faces, baseline.baked_quads, fill);
            if fill == 0x00 {
                assert_eq!(
                    scan_face_count_raw(&bytes),
                    Ok(31),
                    "0x00 padding must make the legacy raw scan over-count"
                );
                assert_eq!(
                    scan_face_count(&bytes),
                    Ok(baseline.faces),
                    "validated scan must correct the over-count"
                );
            }
            let decoded = decode_section(&bytes)
                .unwrap_or_else(|error| panic!("padding fill {fill:#04x} rejected: {error}"));
            assert_eq!(
                decoded, baseline,
                "padding fill {fill:#04x} changed the decoded section"
            );
            let explicit = decode_section_with_face_count(&bytes, baseline.faces)
                .unwrap_or_else(|error| panic!("explicit count with {fill:#04x}: {error}"));
            assert_eq!(
                explicit, baseline,
                "explicit count with padding fill {fill:#04x} changed the decode"
            );
        }
    }

    #[test]
    fn explicit_face_count_validates_bounds_and_palette_indices() {
        let bytes = hex_bytes(FIXTURE_HEX);
        let baseline = decode_section(&bytes).expect("fixture decodes");
        assert_eq!(
            decode_section_with_face_count(&bytes, baseline.faces).expect("explicit 29 decodes"),
            baseline
        );

        let capacity = face_capacity(bytes.len());
        assert_eq!(capacity, 53);
        assert_eq!(
            decode_section_with_face_count(&bytes, 0),
            Err(DecodeError::InvalidFaceCount { faces: 0, capacity })
        );
        assert_eq!(
            decode_section_with_face_count(&bytes, capacity + 1),
            Err(DecodeError::InvalidFaceCount {
                faces: capacity + 1,
                capacity,
            })
        );
        assert_eq!(
            decode_section_with_face_count(&[], 1),
            Err(DecodeError::TooShort { bytes: 0 })
        );
        assert_eq!(
            decode_section_with_face_count(&bytes[..FACE_STRIDE], 1),
            Err(DecodeError::NoBakedPalette {
                face_bytes: FACE_STRIDE,
                total_bytes: FACE_STRIDE,
            })
        );

        // With all-zero padding the raw scan reports 31 faces; trusting that
        // over-count as an explicit count must not pass validation (only five
        // complete palette entries remain, while face 5 needs entry 5).
        let mut zero_padded = bytes.clone();
        fill_ignored_padding(&mut zero_padded, baseline.faces, baseline.baked_quads, 0x00);
        assert_eq!(scan_face_count_raw(&zero_padded), Ok(31));
        assert_eq!(scan_face_count(&zero_padded), Ok(baseline.faces));
        assert_eq!(
            decode_section_with_face_count(&zero_padded, 31),
            Err(DecodeError::BakedIndexOutOfRange {
                baked_quad_index: 5,
                baked_quads: 5,
            })
        );
        assert_eq!(
            decode_section_with_face_count(&zero_padded, baseline.faces)
                .expect("explicit 29 is unaffected by padding"),
            baseline
        );
    }

    #[test]
    fn computed_normals_follow_winding_and_degenerates_are_zero() {
        let tilted = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 1.0],
            [0.0, 1.0, 1.0],
        ];
        let decoded =
            decode_section(&section_bytes(&[[0; 8]], &[tilted])).expect("tilted quad decodes");
        let inverse_sqrt_two = 1.0f32 / 2.0f32.sqrt();
        assert_eq!(
            bits(decoded.normals[0]),
            bits([0.0, -inverse_sqrt_two, inverse_sqrt_two])
        );

        // Reversing the quad's corner winding flips the geometric normal.
        let reversed = [tilted[0], tilted[3], tilted[2], tilted[1]];
        let flipped =
            decode_section(&section_bytes(&[[0; 8]], &[reversed])).expect("reversed quad decodes");
        assert_eq!(
            bits(flipped.normals[0]),
            bits([0.0, inverse_sqrt_two, -inverse_sqrt_two])
        );

        // Collinear corners have no area and produce the documented zero
        // normal instead of NaN.
        let degenerate = [
            [0.0f32, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [2.0, 0.0, 0.0],
            [3.0, 0.0, 0.0],
        ];
        let flat = decode_section(&section_bytes(&[[0; 8]], &[degenerate]))
            .expect("degenerate quad still decodes");
        assert_eq!(bits(flat.normals[0]), bits([0.0, 0.0, 0.0]));
    }

    #[test]
    fn old_float3_interpretation_is_the_regression() {
        let bytes = hex_bytes(FIXTURE_HEX);
        let decoded = decode_section(&bytes).expect("fixture decodes");

        // The decoder keeps every corner in a plausible section-local range.
        assert!(decoded.positions.iter().all(|p| p[1].abs() <= 1.0));
        assert!(decoded.positions.iter().all(|p| {
            p.iter()
                .all(|v| (SECTION_RANGE_LO..=SECTION_RANGE_HI).contains(v))
        }));

        // The same bytes read as float3 at 32 B stride are the old bug: the
        // archived capture records 53 "vertices", 5 non-finite components and
        // bounds of -1.07e8 .. 2.85e35. Nothing here is a block coordinate.
        let mut max_abs = 0.0f32;
        let mut non_finite = 0usize;
        for record in 0..bytes.len() / FACE_STRIDE {
            for axis in 0..3 {
                let offset = record * FACE_STRIDE + axis * 4;
                let value =
                    f32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("4 bytes"));
                if value.is_finite() {
                    max_abs = max_abs.max(value.abs());
                } else {
                    non_finite += 1;
                }
            }
        }
        assert_eq!(non_finite, 5);
        assert!(max_abs > 1.0e30, "old float3 read max |v| = {max_abs}");
    }

    #[test]
    fn face_scan_and_typed_rejections() {
        // Fewer than one record.
        assert_eq!(decode_section(&[]), Err(DecodeError::TooShort { bytes: 0 }));
        assert_eq!(
            decode_section(&[0u8; 31]),
            Err(DecodeError::TooShort { bytes: 31 })
        );
        assert_eq!(
            scan_face_count(&[0u8; 31]),
            Err(DecodeError::TooShort { bytes: 31 })
        );

        // All-ones: bits 24..31 set, so no record is face-like.
        assert_eq!(
            decode_section(&[0xFFu8; 1024]),
            Err(DecodeError::NoFaceRecords { bytes: 1024 })
        );

        // A packed position word never sets its top byte; that byte is what
        // separates the face region from a baked corner float.
        let mut top_byte_set = vec![0u8; 32 + BAKED_QUAD_STRIDE];
        write_u32(&mut top_byte_set, 0, 0x0100_0000);
        assert_eq!(
            decode_section(&top_byte_set),
            Err(DecodeError::NoFaceRecords { bytes: 160 })
        );

        // A bakedQuadIndex at (or past) the record capacity stops the scan.
        let mut index_at_capacity = vec![0u8; 4 * FACE_STRIDE];
        write_u32(&mut index_at_capacity, 20, 4);
        assert_eq!(
            decode_section(&index_at_capacity),
            Err(DecodeError::NoFaceRecords { bytes: 128 })
        );

        // One valid face but no palette bytes at all.
        let face = [0u32; 8];
        let face_only = face_bytes(face);
        assert_eq!(
            decode_section(&face_only),
            Err(DecodeError::NoBakedPalette {
                face_bytes: 32,
                total_bytes: 32,
            })
        );

        // One valid face plus a partial palette entry (127 B) is still missing
        // a complete 128 B quad. The 0xFF first byte stops the face scan.
        let mut partial = face_bytes(face).to_vec();
        partial.extend_from_slice(&[0xFFu8; 127]);
        assert_eq!(
            decode_section(&partial),
            Err(DecodeError::NoBakedPalette {
                face_bytes: 32,
                total_bytes: 159,
            })
        );

        // A face may only reference an existing palette entry.
        let mut bad_index = section_bytes(&[[0, 0, 0, 0, 0, 1, 0, 0]], &unit_quad());
        assert_eq!(
            decode_section(&bad_index),
            Err(DecodeError::BakedIndexOutOfRange {
                baked_quad_index: 1,
                baked_quads: 1,
            })
        );

        // A palette that decodes outside the section range is rejected rather
        // than accepted as geometry.
        bad_index = section_bytes(
            &[[0x00FF_FFFF, 0, 0, 0, 0, 0, 0, 0]],
            &[[
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
            ]],
        );
        assert_eq!(
            decode_section(&bad_index),
            Err(DecodeError::InsufficientInRange {
                in_range: 0,
                total: 4,
            })
        );
    }

    #[test]
    fn trailing_partial_palette_is_ignored_like_the_oracle() {
        let bytes = hex_bytes(FIXTURE_HEX);
        let mut padded = bytes.clone();
        padded.extend_from_slice(&[0xAA; 64]);

        let plain = decode_section(&bytes).expect("fixture decodes");
        let padded = decode_section(&padded).expect("padding after the palette is ignored");
        assert_eq!(plain, padded);
        assert_eq!(padded.baked_quads, 6);
    }

    #[test]
    fn range_gate_is_a_fraction_like_the_oracle() {
        const FACE_COUNT: usize = 29;
        let records: [[u32; 8]; FACE_COUNT] = core::array::from_fn(|face| {
            // Base position (0, 0, 0) from bytes 7/7/7; one palette per face.
            [0x0007_0707, 0, 0, 0, 0, face as u32, 0, 0]
        });
        let mut palette = vec![[[0.0f32; 3]; CORNERS_PER_FACE]; FACE_COUNT];
        palette[0][0] = [20.0, 0.0, 0.0];

        // 115 of 116 corners are inside [-1, 17]: the oracle's 0.99 gate accepts
        // the section even though one corner is outside; the port must not
        // silently tighten this into an all-corners check.
        let bytes = section_bytes(&records, &palette);
        let decoded = decode_section(&bytes).expect("115/116 passes the 0.99 gate");
        let expected = ((115.0f64 / 116.0f64) as f32).to_bits();
        assert_eq!(decoded.in_range.to_bits(), expected);
        assert_eq!(decoded.positions[0][0], 20.0);

        // 114 of 116 (0.9828) is below the gate and rejects.
        palette[0][1] = [20.0, 0.0, 0.0];
        let bytes = section_bytes(&records, &palette);
        assert_eq!(
            decode_section(&bytes),
            Err(DecodeError::InsufficientInRange {
                in_range: 114,
                total: 116,
            })
        );
    }

    #[test]
    fn generated_sections_decode_and_keep_offsets_bounded() {
        struct XorShift(u64);
        impl XorShift {
            fn next_u32(&mut self) -> u32 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                (x >> 32) as u32
            }
        }

        let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
        for case in 0..128 {
            let faces = 1 + (rng.next_u32() % 24) as usize;
            let quads = 1 + (rng.next_u32() % 6) as usize;

            let mut records = Vec::with_capacity(faces);
            for _ in 0..faces {
                let pos = (rng.next_u32() & 0xFF)
                    | ((rng.next_u32() & 0xFF) << 8)
                    | ((rng.next_u32() & 0xFF) << 16);
                let baked = rng.next_u32() % quads as u32;
                records.push([
                    pos,
                    rng.next_u32(),
                    rng.next_u32(),
                    rng.next_u32(),
                    rng.next_u32(),
                    baked,
                    0,
                    0,
                ]);
            }

            // Offsets in [-0.25, 0.25] keep base (-0.467..16.533) plus offset
            // inside [-1, 17], so the 99 % gate must accept every corner.
            let mut palette = Vec::with_capacity(quads);
            for _ in 0..quads {
                let mut corners = [[0.0f32; 3]; CORNERS_PER_FACE];
                for corner in &mut corners {
                    for value in corner {
                        *value = ((rng.next_u32() % 501) as f32 - 250.0) / 1000.0;
                    }
                }
                palette.push(corners);
            }

            let bytes = section_bytes(&records, &palette);
            let decoded = decode_section(&bytes)
                .unwrap_or_else(|error| panic!("case {case}: generated section rejected: {error}"));

            assert_eq!(decoded.faces, faces);
            assert_eq!(decoded.baked_quads, quads);
            assert_eq!(decoded.vertex_count(), faces * CORNERS_PER_FACE);
            assert_eq!(decoded.triangle_count(), faces * 2);
            assert_eq!(decoded.in_range.to_bits(), 1.0f32.to_bits());

            for (index, position) in decoded.positions.iter().enumerate() {
                assert!(
                    position
                        .iter()
                        .all(|v| (SECTION_RANGE_LO..=SECTION_RANGE_HI).contains(v))
                );
                assert!(position[1].abs() <= SECTION_RANGE_HI);
                let face = PackedFace::from_bytes(face_record_at(&bytes, index / CORNERS_PER_FACE));
                let base = face.base_position();
                for axis in 0..3 {
                    let offset = position[axis] - base[axis];
                    assert!(
                        (-0.250_001..=0.250_001).contains(&offset),
                        "case {case}: offset {offset} outside the generated [-0.25, 0.25]"
                    );
                    assert!(position[axis] >= decoded.bounds.lo[axis]);
                    assert!(position[axis] <= decoded.bounds.hi[axis]);
                }
            }
            assert!(
                decoded
                    .indices
                    .iter()
                    .all(|index| (*index as usize) < decoded.positions.len())
            );

            let flattened = decoded.flat_positions();
            assert_eq!(flattened.len(), decoded.vertex_count() * 3);
            for (index, position) in decoded.positions.iter().enumerate() {
                assert_eq!(&flattened[index * 3..index * 3 + 3], position);
            }
        }
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        struct XorShift(u64);
        impl XorShift {
            fn next_u32(&mut self) -> u32 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                (x >> 32) as u32
            }
        }

        let mut rng = XorShift(0xDEAD_BEEF_CAFE_F00D);
        for _ in 0..512 {
            let len = (rng.next_u32() % 4097) as usize;
            let mut bytes = Vec::with_capacity(len);
            for _ in 0..len {
                bytes.push((rng.next_u32() >> 24) as u8);
            }
            // Must return Ok or a typed Err, never panic or loop forever.
            if let Ok(decoded) = decode_section(&bytes) {
                assert_eq!(decoded.positions.len(), decoded.faces * CORNERS_PER_FACE);
                assert_eq!(decoded.indices.len(), decoded.faces * INDICES_PER_FACE);
                assert!(decoded.in_range >= MIN_IN_RANGE_FRACTION);
                assert!(decoded.positions.iter().all(|p| {
                    p.iter()
                        .all(|v| (SECTION_RANGE_LO..=SECTION_RANGE_HI).contains(v))
                }));
                assert!(
                    decoded
                        .indices
                        .iter()
                        .all(|index| (*index as usize) < decoded.positions.len())
                );
            }
        }
    }
}
