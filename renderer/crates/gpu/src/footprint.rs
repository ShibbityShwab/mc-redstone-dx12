//! D3D12 texture-copy footprint math (W1 leaf).
//!
//! Ported from the frozen C++ oracle `native/src/dx12_device.cpp`:
//!
//! | Oracle | Lines | Rust |
//! |---|---|---|
//! | `blockSizeFor` | `:2119-2202` | [`block_size_for`] |
//! | `isBlockCompressedFormat` | `:2204-2232` | [`is_block_compressed`] |
//! | `rowBytesFor` | `:2234-2245` | [`row_bytes_for`] |
//! | `rowCountFor` | `:2247-2253` | [`row_count_for`] |
//! | `alignUp64` | `:2255-2258` | [`align_up_64`] |
//! | `packedCopyIsLegal` | `:2260-2267` | [`packed_copy_is_legal`] |
//! | `repackCompactRows` | `:2269-2278` | [`RepackPlan::repack_into`] |
//! | `copyBufferToTexture` | `:3378-3459` | [`UploadPlan`] |
//! | `uploadCompactRowsToTexture` | `:3248-3376` | [`RepackPlan`] |
//! | `copyTextureToBuffer` | `:3461-3553` | [`ReadbackPlan`] |
//!
//! Nothing here calls D3D12, allocates, or keeps global state: the module is a
//! pure function set plus two plan types. The narrative, the incident history
//! and the W2 consumer map are in `renderer/docs/FOOTPRINT.md`.
//!
//! The rules this module encodes are the fix for audit findings S4 and S5
//! (`docs/DX12-NATIVE-AUDIT.md` §S4/§S5):
//!
//! * A row pitch is **never** `texel_width * block_size_for(format)`. For a
//!   block-compressed format it is `ceil(width / 4) * block_bytes`
//!   (`rowBytesFor`, `dx12_device.cpp:2234-2245`); for an uncompressed format it
//!   is `texel_width * texel_bytes`. The old formula over-computed a BC7 pitch
//!   by 4x (S4).
//! * A placed footprint handed to `CopyTextureRegion` must have
//!   `RowPitch % 256 == 0` and `Offset % 512 == 0`. The compact source layout is
//!   CPU-only intermediate data; it is repacked into a 256-aligned staging pitch
//!   and copied once (`packedCopyIsLegal`, `dx12_device.cpp:2260-2267`).
//!
//! The port is deliberately **typed** where the oracle was not: widths,
//! heights and pitches are `u32`, offsets and sizes are `u64`, the format is a
//! validated [`DxgiFormat`] instead of a raw `DXGI_FORMAT`, and every arithmetic
//! step that the C++ could wrap is checked. Hostile sizes therefore produce a
//! [`FootprintError`], never a panic and never a silent wrap.

use std::error::Error;
use std::fmt;

// ---------------------------------------------------------------------------
// D3D12 alignment constants
// ---------------------------------------------------------------------------

/// `D3D12_TEXTURE_DATA_PITCH_ALIGNMENT` (`d3d12.h:1381`): every
/// `D3D12_SUBRESOURCE_FOOTPRINT::RowPitch` (and therefore every staged row
/// pitch) must be a multiple of 256 bytes.
pub const D3D12_TEXTURE_DATA_PITCH_ALIGNMENT: u32 = 256;

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT` (`d3d12.h:1383`): the
/// `PlacedFootprint::Offset` in buffer memory must be a multiple of 512 bytes.
pub const D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT: u64 = 512;

/// Side length in texels of a BC block. Every format in the BC1..BC7 family is
/// 4x4, which is why one "row" of a compressed image is one row of blocks.
pub const BLOCK_TEXELS_PER_SIDE: u32 = 4;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A rejected footprint input.
///
/// Every variant names the numbers a diagnostics line needs; the C++ oracle
/// returned bare `false`/`0`/a wrapped `UINT` from the same situations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FootprintError {
    /// The DXGI format is not in the ported table (unknown, a depth format the
    /// oracle mis-sized, or a format the oracle answered with `default: 4`).
    UnsupportedFormat {
        /// Raw `DXGI_FORMAT` constant.
        dxgi: u32,
    },
    /// A copy region had a zero width or height.
    ZeroTextureSize {
        /// Copy width in texels.
        width: u32,
        /// Copy height in texels.
        height: u32,
    },
    /// The declared source buffer dimensions had a zero width or height.
    ZeroSourceSize {
        /// Declared source width in texels.
        width: u32,
        /// Declared source height in texels.
        height: u32,
    },
    /// `width * bytes_per_unit` (or `ceil(width/4) * block_bytes`) overflowed
    /// the `u32` a D3D12 `RowPitch` lives in. C++ wrapped here.
    RowBytesOverflow {
        /// Format whose row bytes overflowed.
        format: DxgiFormat,
        /// Width in texels.
        texel_width: u32,
        /// Bytes per texel, or per 4x4 block for a BC format.
        bytes_per_unit: u32,
    },
    /// The 256-aligned row pitch does not fit D3D12's `u32` `RowPitch`.
    PitchTooLarge {
        /// Rounded pitch in bytes.
        pitch: u64,
    },
    /// An alignment was zero or not a power of two. `alignUp64` documented the
    /// precondition and then assumed it (`dx12_device.cpp:2255-2258`).
    InvalidAlignment {
        /// Rejected alignment.
        alignment: u64,
    },
    /// Rounding a value up to the alignment overflowed `u64`.
    AlignmentOverflow {
        /// Value being rounded up.
        value: u64,
        /// Alignment in bytes.
        alignment: u64,
    },
    /// `start + span` overflowed `u64` while computing the end of a compact
    /// buffer range.
    CopyRangeOverflow {
        /// Start offset in the buffer.
        start: u64,
        /// Byte span from the start to the end of the last row.
        span: u64,
    },
    /// A copy needs bytes past the end of the buffer that was supplied.
    CopyRangeOutOfBounds {
        /// One past the last byte the copy needs.
        end: u64,
        /// Byte size of the buffer.
        buffer_size: u64,
    },
    /// A repack staging offset is not 512-byte aligned, so it cannot be a legal
    /// `PlacedFootprint::Offset`.
    MisalignedStagingOffset {
        /// Rejected offset.
        offset: u64,
        /// Required alignment.
        alignment: u64,
    },
    /// A row index was outside the plan.
    RowOutOfRange {
        /// Requested row.
        row: u32,
        /// Number of rows in the plan.
        rows: u32,
    },
    /// The source slice handed to `RepackPlan::repack_into` is shorter than the
    /// plan requires.
    RepackSourceOutOfBounds {
        /// Row that ran past the slice.
        row: u32,
        /// One past the last source byte that row needs.
        row_end: u64,
        /// Source slice length.
        buffer_size: u64,
    },
    /// The staging slice handed to `RepackPlan::repack_into` is shorter than the
    /// plan requires.
    RepackStagingOutOfBounds {
        /// Row that ran past the slice.
        row: u32,
        /// One past the last staging byte that row needs.
        row_end: u64,
        /// Staging slice length.
        buffer_size: u64,
    },
}

impl fmt::Display for FootprintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedFormat { dxgi } => write!(
                f,
                "DXGI format {dxgi} has no ported copy footprint (the C++ oracle \
                 answered it from `default: 4` or with a wrong unit size)"
            ),
            Self::ZeroTextureSize { width, height } => write!(
                f,
                "texture copy region must have a non-zero width and height, got {width}x{height}"
            ),
            Self::ZeroSourceSize { width, height } => write!(
                f,
                "source buffer dimensions must be non-zero, got {width}x{height}"
            ),
            Self::RowBytesOverflow {
                format,
                texel_width,
                bytes_per_unit,
            } => write!(
                f,
                "row bytes for DXGI format {} at width {texel_width} overflow u32 \
                 ({bytes_per_unit} B/unit)",
                format.dxgi()
            ),
            Self::PitchTooLarge { pitch } => write!(
                f,
                "256-aligned row pitch {pitch} B does not fit D3D12's u32 RowPitch"
            ),
            Self::InvalidAlignment { alignment } => {
                write!(f, "alignment {alignment} B is not a power of two")
            }
            Self::AlignmentOverflow { value, alignment } => {
                write!(f, "aligning {value} B up to {alignment} B overflows u64")
            }
            Self::CopyRangeOverflow { start, span } => write!(
                f,
                "copy range at {start} B with a {span} B span overflows u64"
            ),
            Self::CopyRangeOutOfBounds { end, buffer_size } => {
                write!(f, "copy needs {end} B but the buffer is {buffer_size} B")
            }
            Self::MisalignedStagingOffset { offset, alignment } => write!(
                f,
                "staging offset {offset} B is not {alignment}-byte aligned \
                 (D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)"
            ),
            Self::RowOutOfRange { row, rows } => {
                write!(f, "row {row} is outside a {rows}-row footprint plan")
            }
            Self::RepackSourceOutOfBounds {
                row,
                row_end,
                buffer_size,
            } => write!(
                f,
                "repack row {row} needs source bytes up to {row_end} B, source slice is {buffer_size} B"
            ),
            Self::RepackStagingOutOfBounds {
                row,
                row_end,
                buffer_size,
            } => write!(
                f,
                "repack row {row} needs staging bytes up to {row_end} B, staging slice is {buffer_size} B"
            ),
        }
    }
}

impl Error for FootprintError {}

// ---------------------------------------------------------------------------
// Format map (oracle `blockSizeFor` / `isBlockCompressedFormat`)
// ---------------------------------------------------------------------------

/// A DXGI format whose copy footprint is known.
///
/// The oracle answered `blockSizeFor` with a `default: 4` arm and
/// `isBlockCompressedFormat` with `default: false`
/// (`dx12_device.cpp:2200` / `:2229-2231`). That default is a silent wrong
/// answer for every narrow format (`R16_TYPELESS` is 2 B, `R8_TYPELESS` is 1 B)
/// and for the two depth formats the switch groups wrongly, so this port has no
/// default: construction validates against the table below and returns
/// [`FootprintError::UnsupportedFormat`] otherwise.
///
/// The struct stores the derived facts (bytes per unit, compressed flag) so a
/// caller cannot pair a block size with the wrong compression flag: both come
/// from the same validated row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DxgiFormat {
    dxgi: u32,
    bytes_per_unit: u32,
    block_compressed: bool,
}

/// The oracle's format table, restricted to the entries whose unit size is
/// correct. Returns `(bytes_per_unit, block_compressed)`.
///
/// Numeric `DXGI_FORMAT` values are from Windows SDK 10.0.26100.0
/// `shared/dxgiformat.h`. The ranges are exactly the oracle's `switch` cases
/// (`native/tests/out/tex_copy_math_extracted.h:8-117`) minus
/// `DXGI_FORMAT_D32_FLOAT` (oracle `:2142` returns 8; the format is 4 B) and
/// `DXGI_FORMAT_D32_FLOAT_S8X24_UINT` (oracle `:2146` returns 4; the format is
/// 8 B). Both are rejected rather than ported with the defect.
const fn format_table(dxgi: u32) -> Option<(u32, bool)> {
    match dxgi {
        // R32G32B32A32_{TYPELESS,FLOAT,UINT,SINT}: 16 B per texel.
        1..=4 => Some((16, false)),
        // R32G32B32_{TYPELESS,FLOAT,UINT,SINT}: 12 B per texel.
        5..=8 => Some((12, false)),
        // R16G16B16A16_* (9..=14) and R32G32_* (15..=18): 8 B per texel.
        9..=18 => Some((8, false)),
        // R10G10B10A2_UNORM, R11G11B10_FLOAT, all R8G8B8A8_* (27..=32),
        // all R16G16_* (33..=38), R32_FLOAT/UINT/SINT, D24_UNORM_S8_UINT,
        // B8G8R8A8_UNORM, B8G8R8A8_UNORM_SRGB: 4 B per texel.
        24 | 26 | 27..=38 | 41..=43 | 45 | 87 | 91 => Some((4, false)),
        // R8G8_* (48..=52), R16_FLOAT, R16_UNORM/UINT/SNORM/SINT: 2 B per texel.
        48..=52 | 54 | 56..=59 => Some((2, false)),
        // R8_UNORM/UINT/SNORM/SINT and A8_UNORM: 1 B per texel.
        61..=65 => Some((1, false)),
        // BC1 and BC4: 8 B per 4x4 block.
        70..=72 | 79..=81 => Some((8, true)),
        // BC2, BC3, BC5, BC6H and BC7: 16 B per 4x4 block.
        73..=78 | 82..=84 | 94..=99 => Some((16, true)),
        _ => None,
    }
}

impl DxgiFormat {
    /// Validate a raw `DXGI_FORMAT` constant against the ported table.
    pub const fn try_from_dxgi(dxgi: u32) -> Result<Self, FootprintError> {
        match format_table(dxgi) {
            Some((bytes_per_unit, block_compressed)) => Ok(Self {
                dxgi,
                bytes_per_unit,
                block_compressed,
            }),
            None => Err(FootprintError::UnsupportedFormat { dxgi }),
        }
    }

    /// The raw `DXGI_FORMAT` constant, e.g. `28` for `R8G8B8A8_UNORM`.
    pub const fn dxgi(self) -> u32 {
        self.dxgi
    }

    /// Bytes per texel for an uncompressed format, or bytes per 4x4 block for a
    /// BC format (the oracle's `blockSizeFor` semantics,
    /// `dx12_device.cpp:2119-2121`).
    pub const fn block_size(self) -> u32 {
        self.bytes_per_unit
    }

    /// Whether this is a 4x4 block-compressed format (BC1..BC7).
    pub const fn is_block_compressed(self) -> bool {
        self.block_compressed
    }

    /// Compile-time-checked constant: panics at compile time if a constant is
    /// not in [`format_table`], which is what a typo in this list would be.
    const fn oracle(dxgi: u32) -> Self {
        match Self::try_from_dxgi(dxgi) {
            Ok(format) => format,
            Err(_) => panic!("DxgiFormat constant is not in the format table"),
        }
    }

    /// `DXGI_FORMAT_R32G32B32A32_FLOAT` (16 B/texel).
    pub const R32G32B32A32_FLOAT: Self = Self::oracle(2);
    /// `DXGI_FORMAT_R32G32B32_FLOAT` (12 B/texel).
    pub const R32G32B32_FLOAT: Self = Self::oracle(6);
    /// `DXGI_FORMAT_R16G16B16A16_FLOAT` (8 B/texel).
    pub const R16G16B16A16_FLOAT: Self = Self::oracle(10);
    /// `DXGI_FORMAT_R32G32_FLOAT` (8 B/texel).
    pub const R32G32_FLOAT: Self = Self::oracle(16);
    /// `DXGI_FORMAT_R32_FLOAT` (4 B/texel).
    pub const R32_FLOAT: Self = Self::oracle(41);
    /// `DXGI_FORMAT_R8G8B8A8_UNORM` (4 B/texel).
    pub const R8G8B8A8_UNORM: Self = Self::oracle(28);
    /// `DXGI_FORMAT_R8G8B8A8_UNORM_SRGB` (4 B/texel).
    pub const R8G8B8A8_UNORM_SRGB: Self = Self::oracle(29);
    /// `DXGI_FORMAT_R8G8B8A8_UINT` (4 B/texel).
    pub const R8G8B8A8_UINT: Self = Self::oracle(30);
    /// `DXGI_FORMAT_R8G8B8A8_SINT` (4 B/texel).
    pub const R8G8B8A8_SINT: Self = Self::oracle(32);
    /// `DXGI_FORMAT_B8G8R8A8_UNORM` (4 B/texel).
    pub const B8G8R8A8_UNORM: Self = Self::oracle(87);
    /// `DXGI_FORMAT_R16G16_UNORM` (4 B/texel).
    pub const R16G16_UNORM: Self = Self::oracle(35);
    /// `DXGI_FORMAT_R16G16_FLOAT` (4 B/texel).
    pub const R16G16_FLOAT: Self = Self::oracle(34);
    /// `DXGI_FORMAT_R16_FLOAT` (2 B/texel).
    pub const R16_FLOAT: Self = Self::oracle(54);
    /// `DXGI_FORMAT_R16_UNORM` (2 B/texel).
    pub const R16_UNORM: Self = Self::oracle(56);
    /// `DXGI_FORMAT_R8G8_UNORM` (2 B/texel).
    pub const R8G8_UNORM: Self = Self::oracle(49);
    /// `DXGI_FORMAT_R8_UNORM` (1 B/texel).
    pub const R8_UNORM: Self = Self::oracle(61);
    /// `DXGI_FORMAT_A8_UNORM` (1 B/texel).
    pub const A8_UNORM: Self = Self::oracle(65);
    /// `DXGI_FORMAT_R10G10B10A2_UNORM` (4 B/texel).
    pub const R10G10B10A2_UNORM: Self = Self::oracle(24);
    /// `DXGI_FORMAT_R11G11B10_FLOAT` (4 B/texel).
    pub const R11G11B10_FLOAT: Self = Self::oracle(26);
    /// `DXGI_FORMAT_D24_UNORM_S8_UINT` (4 B/texel).
    pub const D24_UNORM_S8_UINT: Self = Self::oracle(45);
    /// `DXGI_FORMAT_BC1_UNORM` (8 B per 4x4 block).
    pub const BC1_UNORM: Self = Self::oracle(71);
    /// `DXGI_FORMAT_BC1_UNORM_SRGB` (8 B per 4x4 block).
    pub const BC1_UNORM_SRGB: Self = Self::oracle(72);
    /// `DXGI_FORMAT_BC4_UNORM` (8 B per 4x4 block).
    pub const BC4_UNORM: Self = Self::oracle(80);
    /// `DXGI_FORMAT_BC5_UNORM` (16 B per 4x4 block).
    pub const BC5_UNORM: Self = Self::oracle(83);
    /// `DXGI_FORMAT_BC6H_UF16` (16 B per 4x4 block).
    pub const BC6H_UF16: Self = Self::oracle(95);
    /// `DXGI_FORMAT_BC7_UNORM` (16 B per 4x4 block).
    pub const BC7_UNORM: Self = Self::oracle(98);
    /// `DXGI_FORMAT_BC7_UNORM_SRGB` (16 B per 4x4 block).
    pub const BC7_UNORM_SRGB: Self = Self::oracle(99);
}

// ---------------------------------------------------------------------------
// Oracle math functions
// ---------------------------------------------------------------------------

/// Bytes per texel (uncompressed) or per 4x4 block (BC).
///
/// Oracle: `blockSizeFor`, `dx12_device.cpp:2119-2202` /
/// `native/tests/out/tex_copy_math_extracted.h:8-88`. **Never multiply this by
/// a texel width** for a BC format; use [`row_bytes_for`] (S4).
pub fn block_size_for(format: DxgiFormat) -> u32 {
    format.block_size()
}

/// Whether `format` is 4x4 block-compressed.
///
/// Oracle: `isBlockCompressedFormat`, `dx12_device.cpp:2204-2232` /
/// `tex_copy_math_extracted.h:90-117`.
pub fn is_block_compressed(format: DxgiFormat) -> bool {
    format.is_block_compressed()
}

/// Bytes in one row of a compact (or staged) image.
///
/// * Uncompressed: `texel_width * block_size_for(format)`.
/// * Block-compressed: `ceil(texel_width / 4) * block_size_for(format)` — the
///   last partial block still occupies a whole block row.
/// * Zero width returns 0, exactly like the oracle (`dx12_device.cpp:2240`).
///
/// Oracle: `rowBytesFor`, `dx12_device.cpp:2234-2245`. The old S4 call site was
/// `w * blockSizeFor(fmt)`, which is 4x too large for BC7 and BC1
/// (`docs/DX12-NATIVE-AUDIT.md` §S4).
///
/// Returns [`FootprintError::RowBytesOverflow`] where the oracle returned a
/// wrapped `UINT`.
pub fn row_bytes_for(format: DxgiFormat, texel_width: u32) -> Result<u32, FootprintError> {
    if texel_width == 0 {
        return Ok(0);
    }
    let bytes_per_unit = format.block_size();
    let units = if format.is_block_compressed() {
        texel_width.div_ceil(BLOCK_TEXELS_PER_SIDE)
    } else {
        texel_width
    };
    units
        .checked_mul(bytes_per_unit)
        .ok_or(FootprintError::RowBytesOverflow {
            format,
            texel_width,
            bytes_per_unit,
        })
}

/// Rows in a compact image: texel height for uncompressed formats, block rows
/// (`ceil(height / 4)`) for BC formats.
///
/// The footprint's `Height` field stays in **texels**; only the compact row
/// count uses blocks (`dx12_device.cpp:2247-2248`).
///
/// Oracle: `rowCountFor`, `dx12_device.cpp:2247-2253`. Uses `div_ceil`, so the
/// oracle's `(h + 3) / 4` wrap at `h > u32::MAX - 3` cannot happen here.
pub fn row_count_for(format: DxgiFormat, texel_height: u32) -> u32 {
    if texel_height == 0 {
        return 0;
    }
    if format.is_block_compressed() {
        texel_height.div_ceil(BLOCK_TEXELS_PER_SIDE)
    } else {
        texel_height
    }
}

/// Round `value` up to a multiple of `alignment`.
///
/// `alignment` must be a non-zero power of two; the oracle documented that
/// precondition and then assumed it (`dx12_device.cpp:2255-2258`).
///
/// Oracle: `alignUp64`, `dx12_device.cpp:2255-2258`. The C++ form
/// `(v + align - 1) & ~(align - 1)` wraps near `u64::MAX`; this returns
/// [`FootprintError::AlignmentOverflow`] instead.
pub fn align_up_64(value: u64, alignment: u64) -> Result<u64, FootprintError> {
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(FootprintError::InvalidAlignment { alignment });
    }
    let bumped = value
        .checked_add(alignment - 1)
        .ok_or(FootprintError::AlignmentOverflow { value, alignment })?;
    Ok(bumped & !(alignment - 1))
}

/// Whether a compact buffer can be copied in **one** `CopyTextureRegion`
/// without a CPU repack.
///
/// The three requirements (`dx12_device.cpp:2260-2267`):
///
/// 1. `RowPitch` (`src_row_bytes`) is a multiple of 256;
/// 2. the source rows are exactly as wide as the copy region (`src_width ==
///    copy_width`), so the source pitch *is* the destination pitch;
/// 3. `Offset` (`src_offset`) is a multiple of 512.
///
/// Oracle: `packedCopyIsLegal`, `dx12_device.cpp:2260-2267`. The oracle's
/// `int` widths admitted negatives; the typed `u32` inputs remove that class.
pub fn packed_copy_is_legal(
    src_row_bytes: u32,
    src_width: u32,
    copy_width: u32,
    src_offset: u64,
) -> bool {
    src_row_bytes % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT == 0
        && src_width == copy_width
        && src_offset % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT == 0
}

/// Last-byte span of a compact layout: `(rows - 1) * row_pitch + row_bytes`.
///
/// `rows >= 1` and both pitches are `u32`, so the `u64` product and sum cannot
/// overflow (the maximum is below `2^64 - 2^33 + 2`).
fn compact_span(rows: u32, row_pitch: u32, row_bytes: u32) -> u64 {
    debug_assert!(rows >= 1, "a compact layout has at least one row");
    u64::from(rows - 1) * u64::from(row_pitch) + u64::from(row_bytes)
}

// ---------------------------------------------------------------------------
// Placed footprint
// ---------------------------------------------------------------------------

/// The parts of a `D3D12_SUBRESOURCE_FOOTPRINT` this math produces.
///
/// `width`/`height` stay in **texels** even for BC formats; `row_pitch` is in
/// bytes and is the block row pitch for BC (D3D12's placed-footprint contract).
/// `offset` is in bytes from the start of the buffer resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlacedFootprint {
    /// Format of the source/destination subresource.
    pub format: DxgiFormat,
    /// `PlacedFootprint::Offset`, already 512-byte aligned by the planner.
    pub offset: u64,
    /// `Footprint::RowPitch`, already 256-byte aligned by the planner.
    pub row_pitch: u32,
    /// `Footprint::Width` in texels.
    pub width: u32,
    /// `Footprint::Height` in texels.
    pub height: u32,
}

// ---------------------------------------------------------------------------
// Buffer -> texture: single legal copy, or CPU repack then one legal copy
// ---------------------------------------------------------------------------

/// Inputs of the C++ `copyBufferToTexture` copy-footprint decision
/// (`dx12_device.cpp:3378-3459`).
///
/// Field meaning matches the C++ parameters one-for-one: `copy_*` are the
/// destination region (`w`, `h`), `source_*` are the declared source buffer
/// dimensions (`srcWidth`, `srcHeight`), and the two offsets are
/// `srcOffset`/the repack scratch offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferToTextureRequest {
    /// Destination texture format (`dstTex->dxgiFormat`).
    pub format: DxgiFormat,
    /// Copy region width in texels (`w`).
    pub copy_width: u32,
    /// Copy region height in texels (`h`).
    pub copy_height: u32,
    /// Declared source buffer width in texels (`srcWidth`).
    pub source_width: u32,
    /// Declared source buffer height in texels (`srcHeight`). The oracle only
    /// validates it non-zero and never reads it.
    pub source_height: u32,
    /// Start of the compact source in the source buffer (`srcOffset`).
    pub source_offset: u64,
    /// Byte size of the source buffer, for the range check.
    pub source_size: u64,
    /// Start of the repacked rows inside the staging buffer. Must be 512-byte
    /// aligned when a repack is needed; the oracle's bump allocator guarantees
    /// that (`reservePackedCopyScratch`, `dx12_device.cpp:2305-2337`).
    pub staging_offset: u64,
}

/// The validated copy plan for a buffer -> texture upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadPlan {
    /// The compact source already satisfies all three placement rules: issue
    /// one `CopyTextureRegion` straight from the source buffer
    /// (`dx12_device.cpp:3433-3447`).
    SingleCopy(PlacedFootprint),
    /// The compact source is not a legal footprint: CPU-repack the rows into a
    /// scratch buffer with a 256-aligned pitch, then issue one
    /// `CopyTextureRegion` from the scratch
    /// (`uploadCompactRowsToTexture`, `dx12_device.cpp:3248-3376`).
    Repack(RepackPlan),
}

impl UploadPlan {
    /// Plan a buffer -> texture upload.
    ///
    /// Mirrors `copyBufferToTexture`'s order of checks
    /// (`dx12_device.cpp:3386-3415`):
    ///
    /// 1. the copy region and the declared source dimensions are non-zero;
    /// 2. `rowBytes`/`srcRowBytes` are computed with the S4-correct formula;
    /// 3. the compact source range (`rows - 1` full source rows plus one
    ///    `rowBytes`) must fit the source buffer — the oracle added this check
    ///    with the S5 fix, the old per-row path had no bounds check at all;
    /// 4. [`packed_copy_is_legal`] decides single copy versus repack.
    ///
    /// The plan does not require `source_row_pitch >= row_bytes`; the oracle
    /// also allowed a declared source narrower than the copy region, where the
    /// repack reads across source rows. Rejecting `source_width < copy_width`
    /// at the JNI boundary is W2's decision, not this module's.
    pub fn plan(request: BufferToTextureRequest) -> Result<Self, FootprintError> {
        if request.copy_width == 0 || request.copy_height == 0 {
            return Err(FootprintError::ZeroTextureSize {
                width: request.copy_width,
                height: request.copy_height,
            });
        }
        if request.source_width == 0 || request.source_height == 0 {
            return Err(FootprintError::ZeroSourceSize {
                width: request.source_width,
                height: request.source_height,
            });
        }

        let row_bytes = row_bytes_for(request.format, request.copy_width)?;
        let source_row_pitch = row_bytes_for(request.format, request.source_width)?;
        let rows = row_count_for(request.format, request.copy_height);
        debug_assert!(row_bytes > 0 && source_row_pitch > 0 && rows > 0);

        let span = compact_span(rows, source_row_pitch, row_bytes);
        let end =
            request
                .source_offset
                .checked_add(span)
                .ok_or(FootprintError::CopyRangeOverflow {
                    start: request.source_offset,
                    span,
                })?;
        if end > request.source_size {
            return Err(FootprintError::CopyRangeOutOfBounds {
                end,
                buffer_size: request.source_size,
            });
        }

        if packed_copy_is_legal(
            source_row_pitch,
            request.source_width,
            request.copy_width,
            request.source_offset,
        ) {
            return Ok(Self::SingleCopy(PlacedFootprint {
                format: request.format,
                offset: request.source_offset,
                row_pitch: source_row_pitch,
                width: request.copy_width,
                height: request.copy_height,
            }));
        }

        Ok(Self::Repack(RepackPlan::new(
            &request,
            row_bytes,
            source_row_pitch,
            rows,
        )?))
    }

    /// Whether the plan issues a single copy from the source buffer.
    pub fn is_single_copy(&self) -> bool {
        matches!(self, Self::SingleCopy(_))
    }

    /// The footprint the plan hands to the GPU.
    ///
    /// For [`Self::SingleCopy`] this is the caller's source offset/source pitch;
    /// for [`Self::Repack`] it is the scratch offset/256-aligned staging pitch.
    pub fn footprint(&self) -> PlacedFootprint {
        match self {
            Self::SingleCopy(footprint) => *footprint,
            Self::Repack(plan) => plan.footprint(),
        }
    }
}

/// One row of a compact -> 256-aligned staging repack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepackRow {
    /// Row index in the compact layout (also the block row for a BC format).
    pub row: u32,
    /// Byte offset of the row's first byte in the **source buffer**.
    pub source_offset: u64,
    /// Byte offset of the row's first byte in the **staging buffer**.
    pub staging_offset: u64,
    /// Bytes copied for this row (`row_bytes`; block bytes for a BC format).
    pub len: u32,
}

/// The decided repack of a compact image into a 256-aligned staged image.
///
/// This is the Rust form of `repackCompactRows` (`dx12_device.cpp:2269-2278`)
/// plus the pitch/row-count decision of `uploadCompactRowsToTexture`
/// (`dx12_device.cpp:3252-3257`): every row of the compact source moves from
/// `source_offset + row * source_row_pitch` to
/// `staging_offset + row * dest_row_pitch`, copying `row_bytes` bytes, so the
/// GPU sees **one** legal footprint with `RowPitch = align256(row_bytes)`.
///
/// Constructed by [`UploadPlan::plan`]; the fields are private so an illegal
/// pitch/offset combination cannot be expressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepackPlan {
    format: DxgiFormat,
    row_bytes: u32,
    source_row_pitch: u32,
    dest_row_pitch: u32,
    rows: u32,
    source_offset: u64,
    staging_offset: u64,
    staging_bytes: u64,
    copy_width: u32,
    copy_height: u32,
}

impl RepackPlan {
    /// Build the plan from the already-validated request. `row_bytes`,
    /// `source_row_pitch` and `rows` come from [`UploadPlan::plan`].
    fn new(
        request: &BufferToTextureRequest,
        row_bytes: u32,
        source_row_pitch: u32,
        rows: u32,
    ) -> Result<Self, FootprintError> {
        let pitch = align_up_64(
            u64::from(row_bytes),
            u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT),
        )?;
        let dest_row_pitch =
            u32::try_from(pitch).map_err(|_| FootprintError::PitchTooLarge { pitch })?;

        if request.staging_offset % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT != 0 {
            return Err(FootprintError::MisalignedStagingOffset {
                offset: request.staging_offset,
                alignment: D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
            });
        }

        // Product of two u32 values in u64: cannot overflow.
        let staging_bytes = u64::from(dest_row_pitch) * u64::from(rows);
        request.staging_offset.checked_add(staging_bytes).ok_or(
            FootprintError::CopyRangeOverflow {
                start: request.staging_offset,
                span: staging_bytes,
            },
        )?;

        Ok(Self {
            format: request.format,
            row_bytes,
            source_row_pitch,
            dest_row_pitch,
            rows,
            source_offset: request.source_offset,
            staging_offset: request.staging_offset,
            staging_bytes,
            copy_width: request.copy_width,
            copy_height: request.copy_height,
        })
    }

    /// Format being repacked.
    pub fn format(&self) -> DxgiFormat {
        self.format
    }

    /// Bytes copied per row (`rowBytesFor(format, copy_width)`).
    pub fn row_bytes(&self) -> u32 {
        self.row_bytes
    }

    /// Compact pitch of the source rows (`rowBytesFor(format, source_width)`).
    pub fn source_row_pitch(&self) -> u32 {
        self.source_row_pitch
    }

    /// 256-aligned pitch of the staged rows.
    pub fn dest_row_pitch(&self) -> u32 {
        self.dest_row_pitch
    }

    /// Number of rows to repack (block rows for a BC format).
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Start of row 0 in the source buffer.
    pub fn source_offset(&self) -> u64 {
        self.source_offset
    }

    /// Start of row 0 in the staging buffer (512-byte aligned).
    pub fn staging_offset(&self) -> u64 {
        self.staging_offset
    }

    /// Bytes the staging allocation must hold (`dest_row_pitch * rows`).
    pub fn staging_bytes(&self) -> u64 {
        self.staging_bytes
    }

    /// The single legal footprint that copies the staged image to the texture.
    pub fn footprint(&self) -> PlacedFootprint {
        PlacedFootprint {
            format: self.format,
            offset: self.staging_offset,
            row_pitch: self.dest_row_pitch,
            width: self.copy_width,
            height: self.copy_height,
        }
    }

    /// Every row copy, in order: source offset, staging offset, length.
    ///
    /// All offsets are relative to the start of the mapped **whole** buffer,
    /// not to a sub-slice: the oracle's `Map` bug (`P26`,
    /// `dx12_device.cpp:3337-3341`) was forgetting to add the in-buffer offset,
    /// so this plan applies it in exactly one place.
    pub fn iter_rows(&self) -> impl Iterator<Item = RepackRow> + '_ {
        (0..self.rows).map(move |row| {
            let row64 = u64::from(row);
            RepackRow {
                row,
                source_offset: self.source_offset + row64 * u64::from(self.source_row_pitch),
                staging_offset: self.staging_offset + row64 * u64::from(self.dest_row_pitch),
                len: self.row_bytes,
            }
        })
    }

    /// Execute the repack into caller-provided slices.
    ///
    /// Both slices must start at byte 0 of their buffers (the sizes used by
    /// [`BufferToTextureRequest`] are whole-buffer sizes). The oracle's
    /// `repackCompactRows` did no bounds checking; this returns
    /// [`FootprintError::RepackSourceOutOfBounds`] /
    /// [`FootprintError::RepackStagingOutOfBounds`] instead of panicking.
    pub fn repack_into(&self, source: &[u8], staging: &mut [u8]) -> Result<(), FootprintError> {
        for row in self.iter_rows() {
            // `UploadPlan::plan` proved `source_offset + span <= source_size`
            // and `staging_offset + staging_bytes` fits u64, so neither row end
            // can overflow.
            let source_end = row.source_offset + u64::from(row.len);
            let staging_end = row.staging_offset + u64::from(row.len);
            if source_end > source.len() as u64 {
                return Err(FootprintError::RepackSourceOutOfBounds {
                    row: row.row,
                    row_end: source_end,
                    buffer_size: source.len() as u64,
                });
            }
            if staging_end > staging.len() as u64 {
                return Err(FootprintError::RepackStagingOutOfBounds {
                    row: row.row,
                    row_end: staging_end,
                    buffer_size: staging.len() as u64,
                });
            }
            // Both ends are <= the slice length (a usize), so the casts are
            // lossless on every platform.
            let source_start = row.source_offset as usize;
            let staging_start = row.staging_offset as usize;
            let len = row.len as usize;
            staging[staging_start..staging_start + len]
                .copy_from_slice(&source[source_start..source_start + len]);
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Texture -> buffer: single copy or per-row compact copy
// ---------------------------------------------------------------------------

/// Inputs of the C++ `copyTextureToBuffer` copy-footprint decision
/// (`dx12_device.cpp:3461-3553`).
///
/// The source box origin (`srcX`, `srcY`) does not affect the footprint and is
/// not part of the plan; [`ReadbackCopy::source_y`] is relative to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureToBufferRequest {
    /// Source texture format.
    pub format: DxgiFormat,
    /// Copy width in texels (`w`).
    pub width: u32,
    /// Copy height in texels (`h`).
    pub height: u32,
    /// Start of the compact destination in the buffer (`dstOffset`).
    pub buffer_offset: u64,
    /// Byte size of the destination buffer.
    pub buffer_size: u64,
}

/// The validated copy plan for a texture -> buffer readback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadbackPlan {
    /// `row_bytes % 256 == 0`: one `CopyTextureRegion` with the compact pitch.
    SingleCopy(PlacedFootprint),
    /// Rows are compact but the pitch is not 256-aligned: one copy per row
    /// (block row for BC), each with `RowPitch = row_bytes`. This path is
    /// spec-invalid and preserved from the oracle; see
    /// [`ReadbackPlan::is_spec_legal`].
    PerRow(PerRowReadback),
}

impl ReadbackPlan {
    /// Plan a texture -> buffer readback.
    ///
    /// Mirrors `copyTextureToBuffer` (`dx12_device.cpp:3472-3511`):
    ///
    /// 1. width/height are non-zero;
    /// 2. `rowBytes`/`rows` use the S4-correct formula;
    /// 3. the compact destination (`rowBytes * rows`) fits the buffer;
    /// 4. `rowBytes % 256 == 0` selects the single copy, otherwise per row.
    ///
    /// The oracle's branch condition is the **pitch only**; a destination
    /// offset that is not 512-aligned still takes the single-copy branch with a
    /// one-time warning (`:3497-3506`). This plan reproduces that branch and
    /// exposes the violation through [`Self::is_spec_legal`].
    pub fn plan(request: TextureToBufferRequest) -> Result<Self, FootprintError> {
        if request.width == 0 || request.height == 0 {
            return Err(FootprintError::ZeroTextureSize {
                width: request.width,
                height: request.height,
            });
        }

        let row_bytes = row_bytes_for(request.format, request.width)?;
        let rows = row_count_for(request.format, request.height);
        debug_assert!(row_bytes > 0 && rows > 0);

        // Product of two u32 values in u64: cannot overflow.
        let span = u64::from(row_bytes) * u64::from(rows);
        let end =
            request
                .buffer_offset
                .checked_add(span)
                .ok_or(FootprintError::CopyRangeOverflow {
                    start: request.buffer_offset,
                    span,
                })?;
        if end > request.buffer_size {
            return Err(FootprintError::CopyRangeOutOfBounds {
                end,
                buffer_size: request.buffer_size,
            });
        }

        if row_bytes % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT == 0 {
            return Ok(Self::SingleCopy(PlacedFootprint {
                format: request.format,
                offset: request.buffer_offset,
                row_pitch: row_bytes,
                width: request.width,
                height: request.height,
            }));
        }

        Ok(Self::PerRow(PerRowReadback {
            format: request.format,
            width: request.width,
            texel_height: request.height,
            rows,
            row_bytes,
            buffer_offset: request.buffer_offset,
        }))
    }

    /// Number of `CopyTextureRegion` calls the plan issues.
    pub fn copy_count(&self) -> u32 {
        match self {
            Self::SingleCopy(_) => 1,
            Self::PerRow(plan) => plan.rows(),
        }
    }

    /// Compact row pitch in bytes.
    pub fn row_bytes(&self) -> u32 {
        match self {
            Self::SingleCopy(footprint) => footprint.row_pitch,
            Self::PerRow(plan) => plan.row_bytes(),
        }
    }

    /// Destination row offset for `row` (row 0 for a single copy).
    pub fn destination_offset(&self, row: u32) -> Result<u64, FootprintError> {
        match self {
            Self::SingleCopy(footprint) => {
                if row == 0 {
                    Ok(footprint.offset)
                } else {
                    Err(FootprintError::RowOutOfRange { row, rows: 1 })
                }
            }
            Self::PerRow(plan) => plan.row_offset(row),
        }
    }

    /// Whether the plan satisfies both placement rules.
    ///
    /// `false` is the documented S5 residual: the oracle's compact readback
    /// path emits `RowPitch`/`Offset` pairs that are not 256/512-aligned because
    /// the Java side allocates the readback buffer compact and reads it back
    /// with the same compact pitch. W2 must log the one-time warning that
    /// `copyTextureToBuffer` logs at `dx12_device.cpp:3497-3506`; fixing it
    /// needs a padded readback allocation contract on the Java side
    /// (`docs/DX12-SPEC-FIXES-S3-S5.md` §Fix 2 last row).
    pub fn is_spec_legal(&self) -> bool {
        match self {
            Self::SingleCopy(footprint) => {
                footprint.offset % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT == 0
            }
            Self::PerRow(_) => false,
        }
    }

    /// Every copy the plan issues, in order.
    pub fn copies(&self) -> impl Iterator<Item = ReadbackCopy> + '_ {
        (0..self.copy_count()).map(move |row| match self {
            Self::SingleCopy(footprint) => ReadbackCopy {
                dest: *footprint,
                source_y: 0,
            },
            Self::PerRow(plan) => plan.row_unchecked(row),
        })
    }
}

/// One `CopyTextureRegion` of a readback plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadbackCopy {
    /// Destination placed footprint (`offset`, `row_pitch`, `width`, `height`).
    pub dest: PlacedFootprint,
    /// Source box top, **relative** to the caller's `srcY`.
    pub source_y: u32,
}

/// The per-row readback of a compact destination (S5 residual).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PerRowReadback {
    format: DxgiFormat,
    width: u32,
    texel_height: u32,
    rows: u32,
    row_bytes: u32,
    buffer_offset: u64,
}

impl PerRowReadback {
    /// Number of rows (block rows for a BC format).
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Compact destination pitch, also each copy's `RowPitch`.
    pub fn row_bytes(&self) -> u32 {
        self.row_bytes
    }

    /// Start of row 0 in the destination buffer.
    pub fn buffer_offset(&self) -> u64 {
        self.buffer_offset
    }

    /// Destination offset of `row`.
    pub fn row_offset(&self, row: u32) -> Result<u64, FootprintError> {
        if row >= self.rows {
            return Err(FootprintError::RowOutOfRange {
                row,
                rows: self.rows,
            });
        }
        Ok(self.buffer_offset + u64::from(row) * u64::from(self.row_bytes))
    }

    /// One row copy; `row` must be `< rows`.
    ///
    /// `source_y` is `row * 4` for a BC format, `row` otherwise, and `height` is
    /// `min(4, remaining texels)` for a BC block row, `1` otherwise — exactly
    /// the oracle's per-row loop (`dx12_device.cpp:3531-3546`).
    pub fn row(&self, row: u32) -> Result<ReadbackCopy, FootprintError> {
        if row >= self.rows {
            return Err(FootprintError::RowOutOfRange {
                row,
                rows: self.rows,
            });
        }
        Ok(self.row_unchecked(row))
    }

    /// Every row copy, in order.
    pub fn iter(&self) -> impl Iterator<Item = ReadbackCopy> + '_ {
        (0..self.rows).map(move |row| self.row_unchecked(row))
    }

    fn row_unchecked(&self, row: u32) -> ReadbackCopy {
        // `rows == ceil(texel_height / step)`, so `row < rows` implies
        // `row * step < texel_height`: the subtractions and `min` are safe.
        let step = if self.format.is_block_compressed() {
            BLOCK_TEXELS_PER_SIDE
        } else {
            1
        };
        let source_y = row * step;
        let height = if self.format.is_block_compressed() {
            (self.texel_height - source_y).min(BLOCK_TEXELS_PER_SIDE)
        } else {
            1
        };
        ReadbackCopy {
            dest: PlacedFootprint {
                format: self.format,
                offset: self.buffer_offset + u64::from(row) * u64::from(self.row_bytes),
                row_pitch: self.row_bytes,
                width: self.width,
                height,
            },
            source_y,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests: one acceptance test per oracle harness case and incident.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(dxgi: u32) -> DxgiFormat {
        DxgiFormat::try_from_dxgi(dxgi).unwrap()
    }

    // -- 1. Format table ---------------------------------------------------

    /// Exactly the oracle's `blockSizeFor`/`isBlockCompressedFormat` cases
    /// (`tex_copy_math_extracted.h:8-117`), minus the two depth formats whose
    /// unit size the oracle gets wrong. `(dxgi, bytes_per_unit, block_compressed)`.
    const ORACLE_TABLE: &[(u32, u32, bool)] = &[
        (1, 16, false),
        (2, 16, false),
        (3, 16, false),
        (4, 16, false),
        (5, 12, false),
        (6, 12, false),
        (7, 12, false),
        (8, 12, false),
        (9, 8, false),
        (10, 8, false),
        (11, 8, false),
        (12, 8, false),
        (13, 8, false),
        (14, 8, false),
        (15, 8, false),
        (16, 8, false),
        (17, 8, false),
        (18, 8, false),
        (24, 4, false),
        (26, 4, false),
        (27, 4, false),
        (28, 4, false),
        (29, 4, false),
        (30, 4, false),
        (31, 4, false),
        (32, 4, false),
        (33, 4, false),
        (34, 4, false),
        (35, 4, false),
        (36, 4, false),
        (37, 4, false),
        (38, 4, false),
        (41, 4, false),
        (42, 4, false),
        (43, 4, false),
        (45, 4, false),
        (48, 2, false),
        (49, 2, false),
        (50, 2, false),
        (51, 2, false),
        (52, 2, false),
        (54, 2, false),
        (56, 2, false),
        (57, 2, false),
        (58, 2, false),
        (59, 2, false),
        (61, 1, false),
        (62, 1, false),
        (63, 1, false),
        (64, 1, false),
        (65, 1, false),
        (70, 8, true),
        (71, 8, true),
        (72, 8, true),
        (73, 16, true),
        (74, 16, true),
        (75, 16, true),
        (76, 16, true),
        (77, 16, true),
        (78, 16, true),
        (79, 8, true),
        (80, 8, true),
        (81, 8, true),
        (82, 16, true),
        (83, 16, true),
        (84, 16, true),
        (87, 4, false),
        (91, 4, false),
        (94, 16, true),
        (95, 16, true),
        (96, 16, true),
        (97, 16, true),
        (98, 16, true),
        (99, 16, true),
    ];

    #[test]
    fn format_table_matches_the_oracle_switch() {
        assert_eq!(ORACLE_TABLE.len(), 74);
        let mut sorted = ORACLE_TABLE.to_vec();
        sorted.sort_unstable_by_key(|row| row.0);
        assert_eq!(sorted, ORACLE_TABLE, "table must be sorted by DXGI value");

        for &(dxgi, bytes, block_compressed) in ORACLE_TABLE {
            assert_eq!(
                format_table(dxgi),
                Some((bytes, block_compressed)),
                "DXGI format {dxgi}"
            );
            let format = DxgiFormat::try_from_dxgi(dxgi).unwrap();
            assert_eq!(block_size_for(format), bytes);
            assert_eq!(is_block_compressed(format), block_compressed);
            assert_eq!(format.dxgi(), dxgi);
        }

        // No extra entries: every other DXGI value in the enum's practical
        // range must be rejected, including the silent `default: 4` arm.
        let mut accepted = 0u32;
        for dxgi in 0..=200u32 {
            if DxgiFormat::try_from_dxgi(dxgi).is_ok() {
                accepted += 1;
            } else {
                assert_eq!(
                    DxgiFormat::try_from_dxgi(dxgi),
                    Err(FootprintError::UnsupportedFormat { dxgi })
                );
            }
        }
        assert_eq!(accepted, ORACLE_TABLE.len() as u32);
    }

    #[test]
    fn oracle_missized_and_defaulted_formats_are_rejected() {
        // The oracle returns 8 B for D32_FLOAT (:2142) and 4 B for
        // D32_FLOAT_S8X24_UINT (:2146); the correct unit sizes are 4 B and 8 B.
        // R16_TYPELESS / R8_TYPELESS / D16_UNORM / B5G6R5_UNORM / R1_UNORM are
        // answered by `default: 4` (:2200) and are wrong as well.
        for dxgi in [0, 20, 40, 53, 55, 60, 66, 85, 90, 115, 100] {
            assert_eq!(
                DxgiFormat::try_from_dxgi(dxgi),
                Err(FootprintError::UnsupportedFormat { dxgi }),
                "DXGI format {dxgi} must be rejected, not sized from a default"
            );
        }
    }

    #[test]
    fn format_constants_agree_with_the_validated_table() {
        let checks = [
            (DxgiFormat::R8G8B8A8_UNORM, 28, 4, false),
            (DxgiFormat::R8G8B8A8_UNORM_SRGB, 29, 4, false),
            (DxgiFormat::B8G8R8A8_UNORM, 87, 4, false),
            (DxgiFormat::R8_UNORM, 61, 1, false),
            (DxgiFormat::A8_UNORM, 65, 1, false),
            (DxgiFormat::R16G16B16A16_FLOAT, 10, 8, false),
            (DxgiFormat::R32_FLOAT, 41, 4, false),
            (DxgiFormat::R10G10B10A2_UNORM, 24, 4, false),
            (DxgiFormat::D24_UNORM_S8_UINT, 45, 4, false),
            (DxgiFormat::BC1_UNORM, 71, 8, true),
            (DxgiFormat::BC7_UNORM, 98, 16, true),
            (DxgiFormat::BC7_UNORM_SRGB, 99, 16, true),
        ];
        for (constant, dxgi, bytes, block_compressed) in checks {
            assert_eq!(constant.dxgi(), dxgi);
            assert_eq!(constant.block_size(), bytes);
            assert_eq!(constant.is_block_compressed(), block_compressed);
            assert_eq!(DxgiFormat::try_from_dxgi(dxgi), Ok(constant));
        }
    }

    // -- 2. Pitch math (oracle harness [1]) --------------------------------

    #[test]
    fn row_bytes_and_row_count_match_the_oracle_harness() {
        // `native/tests/tex_copy_math_test.cpp:69-84`, with the harness's
        // independent expectations (w * bpp, ceil(w/4) * block bytes).
        let cases = [
            (28, 8, 8, 32, 8),
            (28, 64, 64, 256, 64),
            (28, 1, 1, 4, 1),
            (28, 5, 3, 20, 3),
            (87, 128, 32, 512, 32),
            (61, 7, 9, 7, 9),
            (10, 32, 32, 256, 32),
            (41, 64, 16, 256, 16),
            (98, 64, 64, 256, 16),
            (98, 8, 8, 32, 2),
            (98, 1, 1, 16, 1),
            (98, 5, 5, 32, 2),
            (71, 64, 64, 128, 16),
            (71, 3, 3, 8, 1),
        ];
        for (dxgi, width, height, want_row_bytes, want_rows) in cases {
            let format = fmt(dxgi);
            assert_eq!(
                row_bytes_for(format, width),
                Ok(want_row_bytes),
                "DXGI {dxgi} {width} wide"
            );
            assert_eq!(
                row_count_for(format, height),
                want_rows,
                "DXGI {dxgi} {height} high"
            );
        }
        // Zero dimensions return zero, like the oracle's early-outs.
        assert_eq!(row_bytes_for(DxgiFormat::BC7_UNORM, 0), Ok(0));
        assert_eq!(row_count_for(DxgiFormat::BC7_UNORM, 0), 0);
        assert_eq!(row_bytes_for(DxgiFormat::R8G8B8A8_UNORM, 0), Ok(0));
        assert_eq!(row_count_for(DxgiFormat::R8G8B8A8_UNORM, 0), 0);
    }

    #[test]
    fn s4_bc_pitch_regression_numbers() {
        // Harness [1] tail: the old formula was `texel_width * blockSizeFor`.
        let old_bc7_row = 64 * block_size_for(DxgiFormat::BC7_UNORM);
        let new_bc7_row = row_bytes_for(DxgiFormat::BC7_UNORM, 64).unwrap();
        assert_eq!((old_bc7_row, new_bc7_row), (1024, 256));
        assert_eq!(old_bc7_row, 4 * new_bc7_row);

        let old_bc1_row = 64 * block_size_for(DxgiFormat::BC1_UNORM);
        let new_bc1_row = row_bytes_for(DxgiFormat::BC1_UNORM, 64).unwrap();
        assert_eq!((old_bc1_row, new_bc1_row), (512, 128));
        assert_eq!(old_bc1_row, 4 * new_bc1_row);

        // Uncompressed must be unchanged by the fix.
        assert_eq!(row_bytes_for(DxgiFormat::R8G8B8A8_UNORM, 64), Ok(64 * 4));

        // BC7 64x64 compact geometry: 16 block rows of 256 B = 4096 B.
        let row_bytes = row_bytes_for(DxgiFormat::BC7_UNORM, 64).unwrap();
        let rows = row_count_for(DxgiFormat::BC7_UNORM, 64);
        assert_eq!((row_bytes, rows), (256, 16));
        assert_eq!(u64::from(row_bytes) * u64::from(rows), 4096);
    }

    // -- 3. Placement predicate (oracle harness [2]) -----------------------

    #[test]
    fn packed_copy_legality_truth_table() {
        // `native/tests/tex_copy_math_test.cpp:121-135`.
        let cases = [
            (256u32, 64u32, 64u32, 0u64, true),
            (256, 64, 64, 512, true),
            (256, 64, 64, 256, false),
            (32, 8, 8, 0, false),
            (256, 64, 32, 0, false),
            (256, 64, 64, 1536, true),
            (128, 64, 64, 0, false),
            (512, 128, 128, 0, true),
        ];
        for (src_row_bytes, src_width, copy_width, src_offset, want) in cases {
            assert_eq!(
                packed_copy_is_legal(src_row_bytes, src_width, copy_width, src_offset),
                want,
                "pitch={src_row_bytes} srcW={src_width} copyW={copy_width} off={src_offset}"
            );
        }
        assert_eq!(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 256);
        assert_eq!(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT, 512);
    }

    // -- 4. align_up_64 ----------------------------------------------------

    #[test]
    fn align_up_64_rounds_and_rejects_bad_alignments() {
        assert_eq!(align_up_64(0, 256), Ok(0));
        assert_eq!(align_up_64(1, 256), Ok(256));
        assert_eq!(align_up_64(32, 256), Ok(256));
        assert_eq!(align_up_64(255, 256), Ok(256));
        assert_eq!(align_up_64(256, 256), Ok(256));
        assert_eq!(align_up_64(257, 256), Ok(512));
        assert_eq!(align_up_64(512, 512), Ok(512));
        assert_eq!(align_up_64(513, 512), Ok(1024));
        assert_eq!(align_up_64(7, 1), Ok(7));
        assert_eq!(align_up_64(u64::MAX, 1), Ok(u64::MAX));

        assert_eq!(
            align_up_64(0, 0),
            Err(FootprintError::InvalidAlignment { alignment: 0 })
        );
        assert_eq!(
            align_up_64(0, 3),
            Err(FootprintError::InvalidAlignment { alignment: 3 })
        );
        assert_eq!(
            align_up_64(u64::MAX, 2),
            Err(FootprintError::AlignmentOverflow {
                value: u64::MAX,
                alignment: 2,
            })
        );
    }

    // -- 5. Repack round-trip (oracle harness [3/4]) -----------------------

    /// Deterministic "texture" content, same hash as
    /// `tex_copy_math_test.cpp:148-164`.
    fn compact_image(
        format: DxgiFormat,
        width: u32,
        height: u32,
        seed: u32,
    ) -> (Vec<u8>, u32, u32) {
        let row_bytes = row_bytes_for(format, width).unwrap();
        let rows = row_count_for(format, height);
        let mut data = vec![0u8; (row_bytes as usize) * (rows as usize)];
        for r in 0..rows {
            for b in 0..row_bytes {
                let v = r * 131 + b * 7 + seed * 17 + 3;
                data[(r * row_bytes + b) as usize] = (v ^ (v >> 5)) as u8;
            }
        }
        (data, row_bytes, rows)
    }

    fn compact_request(
        format: DxgiFormat,
        width: u32,
        height: u32,
        source_size: u64,
    ) -> BufferToTextureRequest {
        BufferToTextureRequest {
            format,
            copy_width: width,
            copy_height: height,
            source_width: width,
            source_height: height,
            source_offset: 0,
            source_size,
            staging_offset: 0,
        }
    }

    #[test]
    fn compact_rows_repack_is_byte_exact_with_clean_padding() {
        // `native/tests/tex_copy_math_test.cpp:210-248` (harness [3/4]).
        let cases = [
            (DxgiFormat::R8G8B8A8_UNORM, 8, 8, "startup self-test"),
            (DxgiFormat::R8G8B8A8_UNORM, 5, 3, "odd size"),
            (DxgiFormat::R8G8B8A8_UNORM, 64, 64, "block atlas (aligned)"),
            (DxgiFormat::R8_UNORM, 7, 9, "single channel"),
            (DxgiFormat::R16G16B16A16_FLOAT, 3, 2, "HDR small"),
            (DxgiFormat::BC7_UNORM, 64, 64, "BC7 block texture"),
            (DxgiFormat::BC7_UNORM, 8, 8, "BC7 2x2 blocks"),
            (DxgiFormat::BC1_UNORM, 64, 64, "BC1 block texture"),
        ];
        for (format, width, height, tag) in cases {
            let (source, row_bytes, rows) = compact_image(format, width, height, width + height);
            let request = compact_request(format, width, height, source.len() as u64);
            // The harness stages unconditionally (`stageImage`), exactly like
            // calling repackCompactRows directly, so build the repack plan
            // directly instead of going through the legality branch.
            let plan = RepackPlan::new(&request, row_bytes, row_bytes, rows).unwrap();

            let pitch = plan.dest_row_pitch();
            let staging_bytes = plan.staging_bytes() as usize;
            let mut staging = vec![0xEEu8; staging_bytes + 64]; // slop detects over-copies
            plan.repack_into(&source, &mut staging).unwrap();

            // The footprint handed to the GPU is spec-legal.
            assert_eq!(pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0, "{tag}");
            assert_eq!(
                plan.staging_offset() % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
                0
            );
            assert!(
                pitch >= row_bytes,
                "{tag}: pitch {pitch} < rowBytes {row_bytes}"
            );
            assert_eq!(
                u64::from(pitch) * u64::from(rows),
                plan.staging_bytes(),
                "{tag}"
            );

            // Tail padding of every row must be untouched.
            for r in 0..rows {
                for b in row_bytes..pitch {
                    assert_eq!(
                        staging[(r * pitch + b) as usize],
                        0xEE,
                        "{tag}: padding byte written at row={r} col={b}"
                    );
                }
            }
            // Nothing past the footprint may be touched either.
            for (i, byte) in staging.iter().enumerate().skip(staging_bytes) {
                assert_eq!(*byte, 0xEE, "{tag}: wrote past the footprint (byte {i})");
            }
            // Decode exactly the way D3D12 reads a placed footprint.
            for r in 0..rows {
                let got = &staging[(r * pitch) as usize..][..row_bytes as usize];
                let want = &source[(r * row_bytes) as usize..][..row_bytes as usize];
                assert_eq!(got, want, "{tag}: repacked row {r} differs from source");
            }
        }
    }

    // -- 6. Old versus new (oracle harness [5]) ----------------------------

    #[test]
    fn s4_old_per_row_footprint_walks_past_the_compact_source() {
        // `native/tests/tex_copy_math_test.cpp:253-274`.
        let (source, row_bytes, rows) = compact_image(DxgiFormat::BC7_UNORM, 64, 64, 9);
        assert_eq!((row_bytes, rows, source.len()), (256, 16, 4096));

        let old_row = 64 * block_size_for(DxgiFormat::BC7_UNORM);
        assert_eq!(old_row, 1024);
        let old_oob_rows = (0..64u32)
            .filter(|row| {
                let off = u64::from(*row) * u64::from(old_row);
                off + u64::from(old_row) > source.len() as u64
            })
            .count();
        // 4096 / 1024 = 4 rows fit; rows 4..63 start or run past the source.
        assert_eq!(old_oob_rows, 60);

        // The new plan: one legal copy, RowPitch 256, Offset 0, 4096 B footprint.
        let request = compact_request(DxgiFormat::BC7_UNORM, 64, 64, source.len() as u64);
        let plan = UploadPlan::plan(request).unwrap();
        let UploadPlan::SingleCopy(footprint) = plan else {
            panic!("a 256-aligned BC7 64x64 source must take the single-copy path");
        };
        assert_eq!(footprint.row_pitch, 256);
        assert_eq!(footprint.offset, 0);
        assert_eq!((footprint.width, footprint.height), (64, 64));
        assert_eq!(u64::from(footprint.row_pitch) * u64::from(rows), 4096);
    }

    #[test]
    fn s5_old_compact_upload_and_readback_violate_both_alignment_rules() {
        // `native/tests/tex_copy_math_test.cpp:276-295`.
        let (source, row_bytes, rows) = compact_image(DxgiFormat::R8G8B8A8_UNORM, 8, 8, 4);
        assert_eq!((row_bytes, rows, source.len()), (32, 8, 256));

        // Old per-row upload footprint: pitch 32 (not 256) and 7/8 offsets not
        // 512-aligned.
        assert_ne!(row_bytes % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);
        let bad_offsets = (0..rows)
            .filter(|row| {
                u64::from(*row) * u64::from(row_bytes) % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT != 0
            })
            .count();
        assert_eq!(bad_offsets, 7);

        // Old per-row readback footprint has the same two violations.
        let readback = ReadbackPlan::plan(TextureToBufferRequest {
            format: DxgiFormat::R8G8B8A8_UNORM,
            width: 8,
            height: 8,
            buffer_offset: 0,
            buffer_size: source.len() as u64,
        })
        .unwrap();
        assert!(matches!(readback, ReadbackPlan::PerRow(_)));
        assert!(!readback.is_spec_legal());
        assert_eq!(readback.copy_count(), 8);
        assert_eq!(readback.row_bytes(), 32);

        // New upload plan: one legal copy through a 256-pitch staging buffer.
        let upload = UploadPlan::plan(compact_request(
            DxgiFormat::R8G8B8A8_UNORM,
            8,
            8,
            source.len() as u64,
        ))
        .unwrap();
        let UploadPlan::Repack(repack) = upload else {
            panic!("a 32 B row pitch cannot be a legal single copy");
        };
        assert_eq!(repack.dest_row_pitch(), 256);
        assert_eq!(repack.rows(), 8);
        assert_eq!(repack.staging_bytes(), 2048);
    }

    // -- 7. Upload plan branching ------------------------------------------

    #[test]
    fn single_copy_is_chosen_only_for_the_three_legal_conditions() {
        let legal = compact_request(DxgiFormat::R8G8B8A8_UNORM, 64, 64, 64 * 64 * 4);
        let plan = UploadPlan::plan(legal).unwrap();
        let UploadPlan::SingleCopy(footprint) = plan else {
            panic!("64x64 RGBA8 from offset 0 is a legal single copy");
        };
        assert_eq!(footprint.row_pitch, 256);
        assert_eq!(footprint.offset, 0);

        // offset 512 is legal.
        let mut request = legal;
        request.source_offset = 512;
        request.source_size += 512;
        let plan = UploadPlan::plan(request).unwrap();
        assert!(plan.is_single_copy());
        assert_eq!(plan.footprint().offset, 512);

        // offset 256 is not 512-aligned -> repack.
        let mut request = legal;
        request.source_offset = 256;
        request.source_size += 256;
        assert!(matches!(
            UploadPlan::plan(request).unwrap(),
            UploadPlan::Repack(_)
        ));

        // A narrower copy region than the source rows is not a legal single
        // copy (the source pitch is the row pitch only when widths match).
        let mut request = legal;
        request.source_width = 128; // 512 B rows, copy 64 texels = 256 B
        request.source_size = 512 * 64;
        let plan = UploadPlan::plan(request).unwrap();
        let UploadPlan::Repack(repack) = plan else {
            panic!("source rows wider than the copy region take the repack path");
        };
        assert_eq!(repack.source_row_pitch(), 512);
        assert_eq!(repack.dest_row_pitch(), 256);
        assert_eq!(repack.rows(), 64);
        assert_eq!(repack.staging_bytes(), 256 * 64);
    }

    #[test]
    fn repack_offsets_are_source_and_staging_buffer_offsets() {
        // BC7 64x64 copy out of a 68-texel-wide compact source (272 B rows).
        let format = DxgiFormat::BC7_UNORM;
        let request = BufferToTextureRequest {
            format,
            copy_width: 64,
            copy_height: 64,
            source_width: 68,
            source_height: 64,
            source_offset: 1024, // legal 512-aligned staging offset for the dest
            source_size: 1024 + 16 * 272,
            staging_offset: 512,
        };
        let plan = UploadPlan::plan(request).unwrap();
        let UploadPlan::Repack(repack) = plan else {
            panic!("a 272 B source pitch cannot be a legal single copy");
        };
        assert_eq!(repack.row_bytes(), 256);
        assert_eq!(repack.source_row_pitch(), 272);
        assert_eq!(repack.dest_row_pitch(), 256);
        assert_eq!(repack.rows(), 16);
        assert_eq!(repack.staging_bytes(), 4096);

        let footprint = repack.footprint();
        assert_eq!(footprint.offset, 512);
        assert_eq!(footprint.row_pitch, 256);
        assert_eq!((footprint.width, footprint.height), (64, 64));

        let rows: Vec<RepackRow> = repack.iter_rows().collect();
        assert_eq!(rows.len(), 16);
        for (index, row) in rows.iter().enumerate() {
            let index64 = index as u64;
            assert_eq!(row.row, index as u32);
            assert_eq!(row.source_offset, 1024 + index64 * 272);
            assert_eq!(row.staging_offset, 512 + index64 * 256);
            assert_eq!(row.len, 256);
        }
    }

    #[test]
    fn upload_plan_rejects_zero_sizes_and_out_of_bounds_sources() {
        let mut request = compact_request(DxgiFormat::R8G8B8A8_UNORM, 8, 8, 256);
        request.copy_width = 0;
        assert_eq!(
            UploadPlan::plan(request),
            Err(FootprintError::ZeroTextureSize {
                width: 0,
                height: 8,
            })
        );

        let mut request = compact_request(DxgiFormat::R8G8B8A8_UNORM, 8, 8, 256);
        request.source_height = 0;
        assert_eq!(
            UploadPlan::plan(request),
            Err(FootprintError::ZeroSourceSize {
                width: 8,
                height: 0,
            })
        );

        // 8x8 RGBA8 needs 256 B; a 255 B buffer is one byte short.
        let request = compact_request(DxgiFormat::R8G8B8A8_UNORM, 8, 8, 255);
        assert_eq!(
            UploadPlan::plan(request),
            Err(FootprintError::CopyRangeOutOfBounds {
                end: 256,
                buffer_size: 255,
            })
        );

        // A staging offset that is not 512-aligned cannot produce a legal
        // footprint.
        let mut request = compact_request(DxgiFormat::R8G8B8A8_UNORM, 8, 8, 256);
        request.staging_offset = 256;
        assert_eq!(
            UploadPlan::plan(request),
            Err(FootprintError::MisalignedStagingOffset {
                offset: 256,
                alignment: 512,
            })
        );

        // `start + span` overflow.
        let mut request = compact_request(DxgiFormat::R8G8B8A8_UNORM, 8, 8, u64::MAX);
        request.source_offset = u64::MAX - 1;
        assert_eq!(
            UploadPlan::plan(request),
            Err(FootprintError::CopyRangeOverflow {
                start: u64::MAX - 1,
                span: 256,
            })
        );
    }

    #[test]
    fn repack_into_reports_bounds_instead_of_panicking() {
        let (source, row_bytes, rows) = compact_image(DxgiFormat::R8G8B8A8_UNORM, 8, 8, 6);
        let request = compact_request(DxgiFormat::R8G8B8A8_UNORM, 8, 8, source.len() as u64);
        let plan = RepackPlan::new(&request, row_bytes, row_bytes, rows).unwrap();

        let mut staging = vec![0u8; plan.staging_bytes() as usize];
        assert_eq!(
            plan.repack_into(&source[..source.len() - 1], &mut staging),
            Err(FootprintError::RepackSourceOutOfBounds {
                row: 7,
                row_end: 256,
                buffer_size: 255,
            })
        );
        assert_eq!(
            plan.repack_into(&source, &mut staging[..100]),
            Err(FootprintError::RepackStagingOutOfBounds {
                row: 1,
                row_end: 288,
                buffer_size: 100,
            })
        );
    }

    // -- 8. Readback plan (oracle harness [6]) -----------------------------

    #[test]
    fn readback_plan_matrix_matches_the_oracle_harness() {
        // `native/tests/tex_copy_math_test.cpp:301-343`.
        struct Case {
            dxgi: u32,
            width: u32,
            height: u32,
            single: bool,
            row_bytes: u32,
            rows: u32,
            unaligned_offsets: u32,
        }
        let cases = [
            Case {
                dxgi: 28,
                width: 8,
                height: 8,
                single: false,
                row_bytes: 32,
                rows: 8,
                unaligned_offsets: 7,
            },
            Case {
                dxgi: 98,
                width: 64,
                height: 64,
                single: true,
                row_bytes: 256,
                rows: 16,
                unaligned_offsets: 0,
            },
            Case {
                dxgi: 71,
                width: 64,
                height: 64,
                single: false,
                row_bytes: 128,
                rows: 16,
                unaligned_offsets: 12,
            },
        ];
        for case in cases {
            let plan = ReadbackPlan::plan(TextureToBufferRequest {
                format: fmt(case.dxgi),
                width: case.width,
                height: case.height,
                buffer_offset: 0,
                buffer_size: u64::from(case.row_bytes) * u64::from(case.rows),
            })
            .unwrap();
            assert_eq!(plan.copy_count(), if case.single { 1 } else { case.rows });
            assert_eq!(plan.row_bytes(), case.row_bytes);
            assert_eq!(plan.is_spec_legal(), case.single);

            let copies: Vec<ReadbackCopy> = plan.copies().collect();
            assert_eq!(copies.len() as u32, plan.copy_count());

            if case.single {
                assert_eq!(copies[0].dest.offset, 0);
                assert_eq!(copies[0].dest.row_pitch, case.row_bytes);
                assert_eq!(copies[0].dest.height, case.height);
                assert_eq!(copies[0].source_y, 0);
                assert_eq!(
                    copies[0].dest.width * copies[0].dest.height,
                    case.width * case.height
                );
            } else {
                // Rows tile the compact buffer with no gaps and cover the whole
                // height; the unaligned offsets are the known S5 readback gap.
                let mut covered_rows = 0;
                let mut unaligned = 0;
                let mut expected_offset = 0u64;
                for copy in &copies {
                    assert_eq!(copy.dest.offset, expected_offset);
                    assert_eq!(copy.dest.row_pitch, case.row_bytes);
                    assert_eq!(copy.dest.width, case.width);
                    if copy.dest.offset % D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT != 0 {
                        unaligned += 1;
                    }
                    assert!(
                        copy.dest.offset + u64::from(case.row_bytes)
                            <= u64::from(case.row_bytes) * u64::from(case.rows)
                    );
                    covered_rows += copy.dest.height;
                    expected_offset += u64::from(case.row_bytes);
                }
                assert_eq!(unaligned, case.unaligned_offsets);
                assert_eq!(covered_rows, case.height);
                let step = if is_block_compressed(fmt(case.dxgi)) {
                    4
                } else {
                    1
                };
                for (index, copy) in copies.iter().enumerate() {
                    assert_eq!(copy.source_y, index as u32 * step);
                }
            }
        }
    }

    #[test]
    fn readback_single_copy_with_a_misaligned_offset_is_flagged_not_rerouted() {
        // Oracle `copyTextureToBuffer` branches on the pitch only and warns once
        // when the offset is not 512-aligned (:3496-3506); the branch is
        // preserved, the violation is exposed.
        let plan = ReadbackPlan::plan(TextureToBufferRequest {
            format: DxgiFormat::BC7_UNORM,
            width: 64,
            height: 64,
            buffer_offset: 256,
            buffer_size: 256 + 256 * 16,
        })
        .unwrap();
        assert!(matches!(plan, ReadbackPlan::SingleCopy(_)));
        assert_eq!(plan.destination_offset(0), Ok(256));
        assert!(!plan.is_spec_legal());

        assert_eq!(
            plan.destination_offset(1),
            Err(FootprintError::RowOutOfRange { row: 1, rows: 1 })
        );
    }

    #[test]
    fn readback_bc_partial_block_rows_cover_the_texel_height() {
        // BC7 5x5: two block rows, the last one covering one texel row.
        let plan = ReadbackPlan::plan(TextureToBufferRequest {
            format: DxgiFormat::BC7_UNORM,
            width: 5,
            height: 5,
            buffer_offset: 0,
            buffer_size: 32 * 2,
        })
        .unwrap();
        let ReadbackPlan::PerRow(per_row) = plan else {
            panic!("32 B pitch rows cannot take the single-copy path");
        };
        let rows: Vec<ReadbackCopy> = per_row.iter().collect();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0].source_y, rows[0].dest.height), (0, 4));
        assert_eq!((rows[1].source_y, rows[1].dest.height), (4, 1));
        assert_eq!(rows[0].dest.offset, 0);
        assert_eq!(rows[1].dest.offset, 32);
        assert_eq!(
            per_row.row(2),
            Err(FootprintError::RowOutOfRange { row: 2, rows: 2 })
        );
    }

    #[test]
    fn readback_plan_rejects_zero_sizes_and_short_destinations() {
        assert_eq!(
            ReadbackPlan::plan(TextureToBufferRequest {
                format: DxgiFormat::R8G8B8A8_UNORM,
                width: 0,
                height: 8,
                buffer_offset: 0,
                buffer_size: 0,
            }),
            Err(FootprintError::ZeroTextureSize {
                width: 0,
                height: 8,
            })
        );
        assert_eq!(
            ReadbackPlan::plan(TextureToBufferRequest {
                format: DxgiFormat::R8G8B8A8_UNORM,
                width: 8,
                height: 8,
                buffer_offset: 0,
                buffer_size: 255,
            }),
            Err(FootprintError::CopyRangeOutOfBounds {
                end: 256,
                buffer_size: 255,
            })
        );
        assert_eq!(
            ReadbackPlan::plan(TextureToBufferRequest {
                format: DxgiFormat::R8G8B8A8_UNORM,
                width: 8,
                height: 8,
                buffer_offset: u64::MAX,
                buffer_size: u64::MAX,
            }),
            Err(FootprintError::CopyRangeOverflow {
                start: u64::MAX,
                span: 256,
            })
        );
    }

    // -- 9. Hostile sizes --------------------------------------------------

    #[test]
    fn hostile_sizes_are_errors_and_never_panic() {
        // `width * bpp` overflow: u32::MAX texels x 4 B.
        assert_eq!(
            row_bytes_for(DxgiFormat::R8G8B8A8_UNORM, u32::MAX),
            Err(FootprintError::RowBytesOverflow {
                format: DxgiFormat::R8G8B8A8_UNORM,
                texel_width: u32::MAX,
                bytes_per_unit: 4,
            })
        );
        // ceil(2^32-1 / 4) = 2^30 blocks x 16 B = 2^34 does not fit u32.
        assert_eq!(
            row_bytes_for(DxgiFormat::BC7_UNORM, u32::MAX),
            Err(FootprintError::RowBytesOverflow {
                format: DxgiFormat::BC7_UNORM,
                texel_width: u32::MAX,
                bytes_per_unit: 16,
            })
        );
        // 2^28 texels * 4 B = 2^30 fits: no false positive.
        assert_eq!(
            row_bytes_for(DxgiFormat::R8G8B8A8_UNORM, 1 << 28),
            Ok(1 << 30)
        );

        // A hostile size that is representable but impossible produces a typed
        // range error, not a panic.
        let request = BufferToTextureRequest {
            format: DxgiFormat::BC7_UNORM,
            copy_width: u32::MAX,
            copy_height: u32::MAX,
            source_width: u32::MAX,
            source_height: u32::MAX,
            source_offset: 0,
            source_size: 0,
            staging_offset: 0,
        };
        assert!(matches!(
            UploadPlan::plan(request),
            Err(FootprintError::RowBytesOverflow { .. })
        ));

        // Row count is exact at the u32 ceiling (the oracle's (h+3)/4 wrapped).
        assert_eq!(
            row_count_for(DxgiFormat::BC7_UNORM, u32::MAX),
            1_073_741_824
        );
        assert_eq!(row_count_for(DxgiFormat::BC7_UNORM, 5), 2);
        assert_eq!(row_count_for(DxgiFormat::BC7_UNORM, 4), 1);
    }
}
