//! D3D12 hazard contracts.
//!
//! Every type here encodes a D3D12 invariant that the C++ renderer violated in
//! production (`AGENTS.md` section 6 / section 7). They are pure data types: no
//! D3D12 call, no FFX call, no global state. The mapping from each contract to
//! the historical incident and to its acceptance test lives in
//! `renderer/docs/CONTRACTS.md`.
//!
//! The design rule is: if the C++ bug was "a number that could silently be
//! wrong", the Rust port gets a type whose constructor refuses the wrong
//! number, and whose accessor has only the correct meaning. The compiler cannot
//! validate a GPU virtual address, but it can force the value through one
//! named constructor and one unit test.

use std::error::Error;
use std::fmt;
use std::num::NonZeroU32;
use std::ops::Range;

// ---------------------------------------------------------------------------
// Shared constants
// ---------------------------------------------------------------------------

/// D3D12 requires every buffer resource to have `Height == 1`.
///
/// `ffxApiGetResourceDX12` fills `FfxApiResourceDescription::stride` from this
/// field, so an untouched buffer description always reports stride 1.
pub const D3D12_BUFFER_HEIGHT: u32 = 1;

/// Allocation alignment used by the C++ `createBuffer` (`dx12_device.cpp:1731`).
///
/// The *declared* FFX size stays unaligned; only the D3D12 allocation width is
/// rounded up. Guard bytes must never participate in the provider's capacity
/// computation (see `nrc_contract.cpp:48-50`).
pub const BUFFER_ALLOCATION_ALIGNMENT: u64 = 256;

/// `D3D12_RAYTRACING_SHADER_TABLE_BYTE_ALIGNMENT`: each shader-table
/// `StartAddress` (raygen, miss, hit-group) must be 64-byte aligned.
pub const SBT_TABLE_START_ALIGNMENT: u64 = 64;

/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT`: a BLAS/TLAS
/// resource must be created at a size that is a multiple of 256 B.
///
/// The D3D12 `CreateCommittedResource` call rounds the allocation up to
/// [`BUFFER_ALLOCATION_ALIGNMENT`] anyway, but a *declared* size that is not
/// 256-aligned under-allocates what the prebuild reported, so the AS creation
/// path rejects it instead of handing the runtime a short buffer.
pub const AS_BYTE_ALIGNMENT: u64 = 256;

/// `D3D12_RAYTRACING_SHADER_RECORD_BYTE_ALIGNMENT`: record strides must be a
/// multiple of 32 bytes. A 32-byte stride is legal; a 32-byte-aligned *table
/// start* is not.
pub const SBT_RECORD_ALIGNMENT: u32 = 32;

/// Size of `D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES`, the unpadded record.
pub const SBT_SHADER_IDENTIFIER_BYTES: u32 = 32;

/// D3D12's root-constant budget per root signature, in 32-bit values.
///
/// Exceeding it makes `CreateRootSignature` return `E_INVALIDARG`
/// (`0x80070057`) without a diagnostic message (`AGENTS.md` section 6). The
/// compute path already enforced `constCount > 64` in C++ (`dx12_device.cpp:4919`).
pub const ROOT_CONSTANT_DWORD_LIMIT: u32 = 64;

/// D3D12's total root-signature budget, in DWORDs.
///
/// The 64-DWORD budget covers the whole signature, not just its constants: 1 DWORD per 32-bit
/// root constant, 1 per descriptor table and 2 per root descriptor. [`ROOT_CONSTANT_DWORD_LIMIT`]
/// is therefore only the usable constant count when the signature declares nothing else — 64
/// constants plus the merged SRV/UAV table costs 65 and `CreateRootSignature` returns
/// `E_INVALIDARG` with no message. GPU run `RUN-20261214-141420-d69ea3` measured exactly that:
/// `pipeline::tests::root_signature_creation_requires_a_lease` built a `ComputeRootPlan` with
/// `srv=2 uav=1 consts=64` and panicked at `CreateRootSignature`. [`root_signature_cost`] is the
/// one place that arithmetic lives.
pub const ROOT_SIGNATURE_DWORD_LIMIT: u32 = 64;

/// The D3D12 root-signature cost of a plan, in DWORDs.
///
/// `constant_dwords` counts 32-bit root constants, `descriptor_tables` counts root parameters of
/// type `TABLE` (each is one DWORD no matter how many descriptors it addresses) and
/// `root_descriptors` counts root CBV/SRV/UAV descriptors (two DWORDs each).
pub const fn root_signature_cost(
    constant_dwords: u32,
    descriptor_tables: u32,
    root_descriptors: u32,
) -> u32 {
    constant_dwords + descriptor_tables + root_descriptors * 2
}

// ---------------------------------------------------------------------------
// Contract errors
// ---------------------------------------------------------------------------

/// A rejected D3D12 contract value.
///
/// This is a plain `std` error so `redstone-gpu` stays dependency-free. Each
/// variant names the caller mistake, not just "invalid value", because the
/// diagnostic is the only thing the next agent will have when a pass fails.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContractError {
    /// A stride of 0 bytes was requested.
    ZeroStride,
    /// A zero-byte buffer was requested.
    ZeroSize,
    /// The declared size cannot hold one whole record.
    SizeSmallerThanStride {
        /// Declared byte span.
        size_bytes: u64,
        /// Requested record stride.
        stride: u32,
    },
    /// The documented size does not fit `FfxApiResourceDescription::size`,
    /// which is a `uint32_t` (`ffx_api_types.h:179`).
    FfxSizeOverflow {
        /// Requested byte span.
        size_bytes: u64,
        /// Largest representable FFX size.
        max: u64,
    },
    /// `stride * record_count` overflowed `u64`.
    RecordCountOverflow {
        /// Requested record stride.
        stride: u32,
        /// Requested number of records.
        record_count: u64,
    },
    /// A shader-table start address was null.
    NullSbtAddress,
    /// A shader-table start address is not 64-byte aligned.
    MisalignedSbtAddress {
        /// Rejected address.
        address: u64,
        /// Required alignment.
        alignment: u64,
    },
    /// A shader-table record stride is not a positive multiple of 32 bytes.
    InvalidSbtRecordStride {
        /// Rejected stride.
        stride: u32,
    },
    /// A shader table was built with zero records.
    EmptyShaderTable,
    /// A shader table's byte span overflows the 64-bit GPU address space.
    SbtAddressOverflow {
        /// Table start address.
        address: u64,
        /// Table byte span.
        size_bytes: u64,
    },
    /// A descriptor range was built with zero descriptors.
    ZeroDescriptorCount,
    /// `table_offset + count` overflows the `u32` table index.
    DescriptorTableOverflow {
        /// Range start in the descriptor table.
        table_offset: u32,
        /// Range length.
        count: u32,
    },
    /// A range-relative descriptor index was outside the range.
    DescriptorIndexOutOfRange {
        /// Requested range-relative index.
        index: u32,
        /// Range length.
        count: u32,
    },
    /// Root constants exceed the 64-DWORD budget.
    RootConstantsOverBudget {
        /// Requested DWORD count (sum, for a budget reservation).
        requested: u64,
        /// D3D12 limit.
        limit: u32,
    },
    /// An attachment had a zero dimension.
    ZeroAttachmentSize,
    /// A scissor/render area had a zero dimension.
    ZeroRenderArea,
    /// The render area's `x + width` or `y + height` overflowed `u32`.
    RenderAreaOverflow {
        /// Render area left edge.
        x: u32,
        /// Render area top edge.
        y: u32,
        /// Render area width.
        width: u32,
        /// Render area height.
        height: u32,
    },
    /// The render area is not fully contained in the attachment.
    RenderAreaOutsideAttachment {
        /// Render area left edge.
        x: u32,
        /// Render area top edge.
        y: u32,
        /// Render area width.
        width: u32,
        /// Render area height.
        height: u32,
        /// Attachment width.
        attachment_width: u32,
        /// Attachment height.
        attachment_height: u32,
    },
    /// A viewport had a non-finite or non-positive dimension.
    InvalidViewport {
        /// Viewport width.
        width: f32,
        /// Viewport height.
        height: f32,
    },
}

impl fmt::Display for ContractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroStride => f.write_str(
                "buffer stride must be non-zero; FFX would derive stride 1 from D3D12 Height == 1",
            ),
            Self::ZeroSize => f.write_str("buffer size must be non-zero"),
            Self::SizeSmallerThanStride { size_bytes, stride } => write!(
                f,
                "buffer size {size_bytes} B is smaller than one {stride} B record"
            ),
            Self::FfxSizeOverflow { size_bytes, max } => write!(
                f,
                "buffer size {size_bytes} B does not fit FfxApiResourceDescription::size (max {max})"
            ),
            Self::RecordCountOverflow {
                stride,
                record_count,
            } => write!(
                f,
                "record span overflows u64: {stride} B x {record_count} records"
            ),
            Self::NullSbtAddress => f.write_str("shader-table start address must be non-null"),
            Self::MisalignedSbtAddress { address, alignment } => write!(
                f,
                "shader-table start 0x{address:x} is not {alignment}-byte aligned"
            ),
            Self::InvalidSbtRecordStride { stride } => write!(
                f,
                "shader-table record stride {stride} B is not a positive multiple of {SBT_RECORD_ALIGNMENT} B"
            ),
            Self::EmptyShaderTable => f.write_str("shader table must have at least one record"),
            Self::SbtAddressOverflow {
                address,
                size_bytes,
            } => write!(
                f,
                "shader table at 0x{address:x} with {size_bytes} B overflows the address space"
            ),
            Self::ZeroDescriptorCount => {
                f.write_str("descriptor range must contain at least one descriptor")
            }
            Self::DescriptorTableOverflow {
                table_offset,
                count,
            } => write!(
                f,
                "descriptor range [{table_offset}, +{count}) overflows the u32 descriptor table"
            ),
            Self::DescriptorIndexOutOfRange { index, count } => write!(
                f,
                "descriptor index {index} is outside a {count}-descriptor range"
            ),
            Self::RootConstantsOverBudget { requested, limit } => write!(
                f,
                "root constants need {requested} DWORDs, D3D12 limit is {limit}"
            ),
            Self::ZeroAttachmentSize => {
                f.write_str("attachment must have non-zero width and height")
            }
            Self::ZeroRenderArea => f.write_str("render area must have non-zero width and height"),
            Self::RenderAreaOverflow {
                x,
                y,
                width,
                height,
            } => write!(
                f,
                "render area at ({x},{y}) {width}x{height} overflows u32 bounds"
            ),
            Self::RenderAreaOutsideAttachment {
                x,
                y,
                width,
                height,
                attachment_width,
                attachment_height,
            } => write!(
                f,
                "render area at ({x},{y}) {width}x{height} is outside the {attachment_width}x{attachment_height} attachment"
            ),
            Self::InvalidViewport { width, height } => write!(
                f,
                "viewport must be finite and positive, got {width}x{height}"
            ),
        }
    }
}

impl Error for ContractError {}

// ---------------------------------------------------------------------------
// 1. Buffer stride / description: FFX derives stride from D3D12 Height.
// ---------------------------------------------------------------------------

/// A non-zero record stride in bytes.
///
/// This exists so a buffer description cannot be built without a stride. The
/// historical failure was not a wrong stride; it was *no* stride, after which
/// `ffxApiGetResourceDX12` reported `description.stride == 1` (from
/// `D3D12_RESOURCE_DESC::Height`) and the provider packed records on top of
/// each other. Byte buffers (stride 1) are legal, but they must say so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrideBytes(NonZeroU32);

impl StrideBytes {
    /// Construct a stride, rejecting 0.
    pub const fn new(bytes: u32) -> Result<Self, ContractError> {
        match NonZeroU32::new(bytes) {
            Some(bytes) => Ok(Self(bytes)),
            None => Err(ContractError::ZeroStride),
        }
    }

    /// The stride in bytes.
    pub const fn get(self) -> u32 {
        self.0.get()
    }
}

impl TryFrom<u32> for StrideBytes {
    type Error = ContractError;

    fn try_from(bytes: u32) -> Result<Self, Self::Error> {
        Self::new(bytes)
    }
}

/// A D3D12 buffer description with an explicit record stride and declared size.
///
/// Invariants encoded by this type:
///
/// * `Height == 1` always. There is no field and no constructor argument for
///   it, so a caller cannot accidentally create buffer-like semantics with a
///   different height.
/// * The stride is explicit and non-zero (`StrideBytes`).
/// * The declared FFX size is a byte span that fits the `uint32_t` field in
///   `FfxApiResourceDescription`. The D3D12 allocation width is a separate
///   value, rounded up to 256 B; guard bytes are not part of the provider's
///   declared size (`nrc_contract.cpp:48-50`).
///
/// The FFX trap this encodes: `ffxApiGetResourceDX12` fills `stride` from
/// `D3D12_RESOURCE_DESC::Height`, which D3D12 mandates to be 1 for buffers
/// (`nrc_contract.h:50-53`). A buffer bound with the raw helper therefore
/// reports stride 1. NRC's 44-byte input records then overwrite each other;
/// measured symptom: two identical dispatches differed in 10-20% of words, and
/// the provider eventually removed the device (`fsr_radiance_cache.h:23-29`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferDescription {
    size_bytes: u64,
    stride: StrideBytes,
}

impl BufferDescription {
    /// Largest byte span FFX can describe (`uint32_t size`).
    pub const FFX_SIZE_MAX: u64 = u32::MAX as u64;

    /// Build a buffer description from a byte span.
    ///
    /// Rejects:
    /// * a zero stride (`ZeroStride`),
    /// * a zero size (`ZeroSize`),
    /// * a span smaller than one record (`SizeSmallerThanStride`),
    /// * a span that does not fit FFX's `uint32_t` size (`FfxSizeOverflow`).
    ///
    /// `size_bytes` is the *declared* span, not the 256-byte-aligned D3D12
    /// allocation width. Use [`Self::allocation_width`] for the latter.
    pub fn for_buffer(stride: u32, size_bytes: u64) -> Result<Self, ContractError> {
        Self::new(StrideBytes::new(stride)?, size_bytes)
    }

    /// Build a buffer description for `record_count` records of `stride` bytes.
    ///
    /// The multiplication is checked and its result must still fit FFX's
    /// `uint32_t` size field:
    ///
    /// * a `u64` multiplication overflow is `RecordCountOverflow`;
    /// * a result above [`Self::FFX_SIZE_MAX`] is `FfxSizeOverflow`, even
    ///   though D3D12 itself could allocate it.
    pub fn for_records(stride: u32, record_count: u64) -> Result<Self, ContractError> {
        let stride = StrideBytes::new(stride)?;
        let size_bytes = u64::from(stride.get()).checked_mul(record_count).ok_or(
            ContractError::RecordCountOverflow {
                stride: stride.get(),
                record_count,
            },
        )?;
        Self::new(stride, size_bytes)
    }

    /// Build from an already-validated stride and a byte span.
    pub fn new(stride: StrideBytes, size_bytes: u64) -> Result<Self, ContractError> {
        if size_bytes == 0 {
            return Err(ContractError::ZeroSize);
        }
        if size_bytes < u64::from(stride.get()) {
            return Err(ContractError::SizeSmallerThanStride {
                size_bytes,
                stride: stride.get(),
            });
        }
        if size_bytes > Self::FFX_SIZE_MAX {
            return Err(ContractError::FfxSizeOverflow {
                size_bytes,
                max: Self::FFX_SIZE_MAX,
            });
        }
        Ok(Self { size_bytes, stride })
    }

    /// The record stride. Always explicit, never derived from `Height`.
    pub const fn stride(self) -> StrideBytes {
        self.stride
    }

    /// The declared byte span (what FFX must see as `size`).
    pub const fn size_bytes(self) -> u64 {
        self.size_bytes
    }

    /// D3D12 buffer height. Always 1 by contract.
    pub const fn height(self) -> u32 {
        D3D12_BUFFER_HEIGHT
    }

    /// Whole records in the declared span (floor).
    pub const fn record_count(self) -> u64 {
        self.size_bytes / self.stride.get() as u64
    }

    /// D3D12 allocation width: the declared span rounded up to 256 B.
    pub const fn allocation_width(self) -> u64 {
        (self.size_bytes + BUFFER_ALLOCATION_ALIGNMENT - 1) & !(BUFFER_ALLOCATION_ALIGNMENT - 1)
    }

    /// The stride that must be written to `FfxApiResourceDescription::stride`.
    pub const fn ffx_stride(self) -> u32 {
        self.stride.get()
    }

    /// The size that must be written to `FfxApiResourceDescription::size`.
    ///
    /// This is the declared span, not the allocation width: the C++ NRC
    /// contract helper overwrites the provider's size with `stride * elements`
    /// so allocation guard bytes cannot change its capacity computation.
    pub const fn ffx_size(self) -> u32 {
        // Constructor guarantees `size_bytes <= u32::MAX`.
        self.size_bytes as u32
    }
}

// ---------------------------------------------------------------------------
// 2. Shader-binding tables: 64-byte-aligned starts, 32-byte record stride.
// ---------------------------------------------------------------------------

/// A validated shader-table start address (64-byte aligned, non-null).
///
/// DXR validates the *start* of each table (raygen, miss, hit-group), not every
/// record. The historical bug packed a 32-byte record immediately after the
/// raygen record, which put the miss table's `StartAddress` at `base + 32`;
/// the debug layer then reported `id=1161 MissShaderTable.StartAddress must be
/// 64-byte aligned` on every `DispatchRays` (5,658 times per session), and the
/// spec calls that undefined behaviour (`dx12_rt_scene.cpp:63-71`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SbtAddress(u64);

impl SbtAddress {
    /// Validate a GPU virtual address as a shader-table start.
    pub const fn try_new(address: u64) -> Result<Self, ContractError> {
        if address == 0 {
            return Err(ContractError::NullSbtAddress);
        }
        if address % SBT_TABLE_START_ALIGNMENT != 0 {
            return Err(ContractError::MisalignedSbtAddress {
                address,
                alignment: SBT_TABLE_START_ALIGNMENT,
            });
        }
        Ok(Self(address))
    }

    /// The raw GPU virtual address.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for SbtAddress {
    type Error = ContractError;

    fn try_from(address: u64) -> Result<Self, Self::Error> {
        Self::try_new(address)
    }
}

/// A DXR record stride: a positive multiple of 32 bytes.
///
/// 32 B (one shader identifier) and 64 B (identifier + shader-record tail) are
/// both legal. The alignment requirement applies to the table start, not the
/// stride; padding every record to 64 B is one way to satisfy it, but not the
/// only way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SbtRecordStride(u32);

impl SbtRecordStride {
    /// Validate a record stride.
    pub const fn try_new(bytes: u32) -> Result<Self, ContractError> {
        if bytes == 0 || bytes % SBT_RECORD_ALIGNMENT != 0 {
            return Err(ContractError::InvalidSbtRecordStride { stride: bytes });
        }
        Ok(Self(bytes))
    }

    /// The stride in bytes.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// One DXR shader table with a validated start address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderTable {
    start: SbtAddress,
    record_stride: SbtRecordStride,
    record_count: NonZeroU32,
}

impl ShaderTable {
    /// Build a shader table.
    ///
    /// Rejects a zero record count, a table span that overflows the address
    /// space, and (through the parameter types) a misaligned start or an
    /// invalid record stride.
    pub fn new(
        start: SbtAddress,
        record_stride: SbtRecordStride,
        record_count: u32,
    ) -> Result<Self, ContractError> {
        let record_count = NonZeroU32::new(record_count).ok_or(ContractError::EmptyShaderTable)?;
        let size_bytes = u64::from(record_stride.get())
            .checked_mul(u64::from(record_count.get()))
            .ok_or(ContractError::RecordCountOverflow {
                stride: record_stride.get(),
                record_count: u64::from(record_count.get()),
            })?;
        start
            .get()
            .checked_add(size_bytes)
            .ok_or(ContractError::SbtAddressOverflow {
                address: start.get(),
                size_bytes,
            })?;
        Ok(Self {
            start,
            record_stride,
            record_count,
        })
    }

    /// Validated table start (64-byte aligned).
    pub const fn start(self) -> SbtAddress {
        self.start
    }

    /// Record stride (multiple of 32 B).
    pub const fn record_stride(self) -> SbtRecordStride {
        self.record_stride
    }

    /// Number of records.
    pub const fn record_count(self) -> u32 {
        self.record_count.get()
    }

    /// `D3D12_DISPATCH_RAYS_DESC::SizeInBytes` for this table.
    pub const fn size_in_bytes(self) -> u64 {
        self.record_stride.get() as u64 * self.record_count.get() as u64
    }

    /// One byte past the last record.
    pub const fn end_address(self) -> u64 {
        self.start.get() + self.size_in_bytes()
    }

    /// Address of record `index`, or `None` when out of bounds.
    ///
    /// A record address is only 32-byte aligned when the stride is 32 B; that
    /// is legal. Only the table start must be 64-byte aligned.
    pub fn record_address(self, index: u32) -> Option<u64> {
        if index >= self.record_count.get() {
            return None;
        }
        Some(self.start.get() + u64::from(index) * u64::from(self.record_stride.get()))
    }

    /// The next 64-byte-aligned address after this table.
    ///
    /// This is what a layout builder must use between tables; using
    /// [`Self::end_address`] directly is the historical 32-byte-misaligned
    /// start bug when the record stride is 32 B.
    pub fn next_table_start(self) -> Result<SbtAddress, ContractError> {
        let end = self.end_address();
        let aligned = end.checked_add(SBT_TABLE_START_ALIGNMENT - 1).ok_or(
            ContractError::SbtAddressOverflow {
                address: end,
                size_bytes: SBT_TABLE_START_ALIGNMENT,
            },
        )? & !(SBT_TABLE_START_ALIGNMENT - 1);
        SbtAddress::try_new(aligned)
    }
}

/// The three DXR tables packed back-to-back with aligned starts.
///
/// This is the only supported way to lay out the tables of one dispatch: each
/// `start` is produced by the previous table's [`ShaderTable::next_table_start`],
/// so the 64-byte requirement cannot be forgotten between tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderTableLayout {
    raygen: ShaderTable,
    miss: ShaderTable,
    hit_group: ShaderTable,
}

impl ShaderTableLayout {
    /// Pack raygen, miss and hit-group tables from one base address.
    pub fn pack(
        start: SbtAddress,
        record_stride: SbtRecordStride,
        raygen_records: u32,
        miss_records: u32,
        hit_group_records: u32,
    ) -> Result<Self, ContractError> {
        let raygen = ShaderTable::new(start, record_stride, raygen_records)?;
        let miss = ShaderTable::new(raygen.next_table_start()?, record_stride, miss_records)?;
        let hit_group =
            ShaderTable::new(miss.next_table_start()?, record_stride, hit_group_records)?;
        Ok(Self {
            raygen,
            miss,
            hit_group,
        })
    }

    /// Ray-generation table.
    pub const fn raygen(self) -> ShaderTable {
        self.raygen
    }

    /// Miss table.
    pub const fn miss(self) -> ShaderTable {
        self.miss
    }

    /// Hit-group table.
    pub const fn hit_group(self) -> ShaderTable {
        self.hit_group
    }
}

// ---------------------------------------------------------------------------
// 3. Reversed-Z sky depth sentinel.
// ---------------------------------------------------------------------------

/// The one reversed-Z sky-depth rule.
///
/// The game renders reversed-Z (`near` maps to 1, `far` maps to 0). The sky
/// clear value is `0`, but 26.4 does not leave every no-material sky pixel at
/// exactly 0: part of the sky keeps a far-plane depth of roughly `1.44e-4`
/// (measured via debug view 8, `nrc_gi_hlsl.h:225-235`).
///
/// Why `d > 1e-6` is wrong: it classifies those far-plane sky pixels as
/// surfaces. The NRC D2b composite then attenuates the deep-sky band by ~7%
/// (0.7630 with NRC off became 0.689 with NRC on). A `1.7e-4` threshold was
/// also tested and regressed for the same reason; `3e-4` is the measured
/// working value, accepting that real surfaces beyond ~167 blocks take the
/// neutral path (beyond the shipped fog/horizon range).
///
/// The Rust product is reversed-Z only. Unlike the C++ diagnostic early-out
/// (`nrc_gi_hlsl.h:236` also accepts standard-Z `d >= 0.99999`), this
/// `is_sky` does not: a reversed-Z near-plane depth of 1.0 is real geometry and
/// must never be treated as sky.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SkyDepth;

impl SkyDepth {
    /// Reversed-Z sky clear value (and G-buffer linear-depth "no surface" value).
    pub const SENTINEL: f32 = 0.0;

    /// Measured 26.4 far-plane sky depth (`nrc_gi_hlsl.h:229`).
    pub const MEASURED_FAR_SKY: f32 = 1.44e-4;

    /// Measured working far epsilon (`nrc_gi_hlsl.h:233-236`).
    pub const FAR_EPSILON: f32 = 3.0e-4;

    /// `true` for reversed-Z sky, including the 26.4 far-plane value.
    ///
    /// Negative depths, NaN and infinities are not sky. The boundary is
    /// inclusive: exactly `FAR_EPSILON` is sky, the next representable float is
    /// not.
    pub fn is_sky(depth: f32) -> bool {
        depth.is_finite() && (0.0..=Self::FAR_EPSILON).contains(&depth)
    }

    /// `true` for the G-buffer's linear-depth "no surface" sentinel.
    ///
    /// The G-buffer stores `0` for sky (not the far-plane distance) so the
    /// denoiser's `linearDepthBounds` passthrough applies.
    pub fn is_linear_sky(linear_depth: f32) -> bool {
        linear_depth == Self::SENTINEL
    }
}

// ---------------------------------------------------------------------------
// 4. Descriptor ranges and packed SRV/UAV tables.
// ---------------------------------------------------------------------------

/// The shader-visible descriptor kind modelled by this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DescriptorKind {
    /// Shader resource view (read-only).
    Srv,
    /// Unordered access view (read/write).
    Uav,
}

/// A range-relative descriptor resolved to an absolute packed-table index.
///
/// The field is private and there is no `From<u32>`: a descriptor write target
/// can only come from a [`DescriptorRange`]/[`UavRange`], never from a raw
/// local index. That is what makes the P2 offset bug unrepresentable in code
/// that uses this API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DescriptorSlot(u32);

impl DescriptorSlot {
    /// The absolute index in the descriptor table.
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// One D3D12 descriptor range: `(table_offset, count)` plus shader-register
/// metadata.
///
/// A range is a *contiguous slice of the descriptor table*. The P2 bug happened
/// because the code that created the UAV views indexed the table from 0 while
/// the range's `OffsetInDescriptorsFromTableStart` was `kGbUavBase`; the views
/// landed on the SRVs and the shader's UAVs stayed unwritten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorRange {
    kind: DescriptorKind,
    base_shader_register: u32,
    table_offset: u32,
    count: u32,
}

impl DescriptorRange {
    /// Build a range, rejecting a zero count or a u32 table overflow.
    pub fn new(
        kind: DescriptorKind,
        base_shader_register: u32,
        table_offset: u32,
        count: u32,
    ) -> Result<Self, ContractError> {
        if count == 0 {
            return Err(ContractError::ZeroDescriptorCount);
        }
        table_offset
            .checked_add(count)
            .ok_or(ContractError::DescriptorTableOverflow {
                table_offset,
                count,
            })?;
        Ok(Self {
            kind,
            base_shader_register,
            table_offset,
            count,
        })
    }

    /// SRV or UAV.
    pub const fn kind(self) -> DescriptorKind {
        self.kind
    }

    /// `BaseShaderRegister` of the range (t0/u0 unless a pass uses another base).
    pub const fn base_shader_register(self) -> u32 {
        self.base_shader_register
    }

    /// `OffsetInDescriptorsFromTableStart`.
    pub const fn table_offset(self) -> u32 {
        self.table_offset
    }

    /// Number of descriptors.
    pub const fn count(self) -> u32 {
        self.count
    }

    /// Absolute table indices covered by this range.
    pub fn table_range(self) -> Range<u32> {
        self.table_offset..self.table_offset + self.count
    }

    /// Whether an absolute table slot is inside this range.
    pub fn contains(self, slot: DescriptorSlot) -> bool {
        self.table_range().contains(&slot.index())
    }

    /// Resolve a range-relative index to its absolute table slot.
    ///
    /// This is the only mapping callers need: `range.slot(0)` is the range
    /// start, not table index 0.
    pub fn slot(self, index: u32) -> Result<DescriptorSlot, ContractError> {
        if index >= self.count {
            return Err(ContractError::DescriptorIndexOutOfRange {
                index,
                count: self.count,
            });
        }
        Ok(DescriptorSlot(self.table_offset + index))
    }
}

/// A UAV range in a packed table.
///
/// `new(table_offset, count)` is the general form; the usual form in a packed
/// SRV+UAV table is `UavRange::new(srv_count, uav_count)`, which places the
/// UAVs immediately after the SRVs exactly like the C++ root signatures do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UavRange(DescriptorRange);

impl UavRange {
    /// Build a UAV range at `table_offset`.
    pub fn new(table_offset: u32, count: u32) -> Result<Self, ContractError> {
        Self::with_register_base(table_offset, 0, count)
    }

    /// Build a UAV range with an explicit `BaseShaderRegister`.
    pub fn with_register_base(
        table_offset: u32,
        base_shader_register: u32,
        count: u32,
    ) -> Result<Self, ContractError> {
        Ok(Self(DescriptorRange::new(
            DescriptorKind::Uav,
            base_shader_register,
            table_offset,
            count,
        )?))
    }

    /// Absolute table offset of the first UAV.
    pub const fn table_offset(self) -> u32 {
        self.0.table_offset()
    }

    /// Number of UAVs.
    pub const fn count(self) -> u32 {
        self.0.count()
    }

    /// The underlying descriptor range.
    pub const fn range(self) -> DescriptorRange {
        self.0
    }

    /// Resolve a range-relative UAV index to its absolute table slot.
    pub fn slot(self, index: u32) -> Result<DescriptorSlot, ContractError> {
        self.0.slot(index)
    }
}

/// A packed descriptor table with one SRV range followed by one UAV range.
///
/// The layout is fixed by construction: SRVs occupy `[0, srv_count)`, UAVs
/// occupy `[srv_count, srv_count + uav_count)`. A pass that needs a different
/// order uses [`DescriptorRange`] directly; it does not hand-write offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackedDescriptorTable {
    srv: DescriptorRange,
    uav: UavRange,
}

impl PackedDescriptorTable {
    /// Build the canonical SRV-then-UAV table.
    ///
    /// Both counts must be non-zero (a table with one kind uses a single
    /// [`DescriptorRange`]); the total must fit a `u32` table index.
    pub fn new(srv_count: u32, uav_count: u32) -> Result<Self, ContractError> {
        let srv = DescriptorRange::new(DescriptorKind::Srv, 0, 0, srv_count)?;
        let uav = UavRange::new(srv_count, uav_count)?;
        Ok(Self { srv, uav })
    }

    /// The SRV range (always starts at table offset 0).
    pub const fn srv_range(self) -> DescriptorRange {
        self.srv
    }

    /// The UAV range (always starts at `srv_count`).
    pub const fn uav_range(self) -> UavRange {
        self.uav
    }

    /// Total descriptors in the table.
    pub const fn total_count(self) -> u32 {
        self.uav.table_offset() + self.uav.count()
    }

    /// Resolve a range-relative index for `kind`.
    pub fn slot(self, kind: DescriptorKind, index: u32) -> Result<DescriptorSlot, ContractError> {
        match kind {
            DescriptorKind::Srv => self.srv.slot(index),
            DescriptorKind::Uav => self.uav.slot(index),
        }
    }

    /// Which range owns an absolute table slot, if any.
    pub fn kind_of(self, slot: DescriptorSlot) -> Option<DescriptorKind> {
        if self.srv.contains(slot) {
            Some(DescriptorKind::Srv)
        } else if self.uav.range().contains(slot) {
            Some(DescriptorKind::Uav)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 5. Root-constant budget: 64 DWORDs.
// ---------------------------------------------------------------------------

/// A validated root-constant layout.
///
/// D3D12's limit is 64 32-bit values per root signature. Exceeding it returns
/// `E_INVALIDARG` from `CreateRootSignature` with no message, so the budget
/// must be rejected before the call. The C++ compute path already checked
/// `constCount > 64` (`dx12_device.cpp:4919`), and the G-buffer and hand
/// denoiser use 48 DWORDs each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootConstantLayout {
    dwords: u32,
}

impl RootConstantLayout {
    /// The D3D12 limit, repeated here so call sites read naturally.
    pub const LIMIT: u32 = ROOT_CONSTANT_DWORD_LIMIT;

    /// Validate a DWORD count.
    pub const fn new(dwords: u32) -> Result<Self, ContractError> {
        if dwords > ROOT_CONSTANT_DWORD_LIMIT {
            return Err(ContractError::RootConstantsOverBudget {
                requested: dwords as u64,
                limit: ROOT_CONSTANT_DWORD_LIMIT,
            });
        }
        Ok(Self { dwords })
    }

    /// Number of 32-bit values.
    pub const fn dword_count(self) -> u32 {
        self.dwords
    }

    /// Whether the root-constant parameter is omitted (0 DWORDs).
    pub const fn is_empty(self) -> bool {
        self.dwords == 0
    }
}

/// Incrementally reserves the root-constant budget for a dynamic config.
///
/// Use this when the constant count comes from data (a config file, a Java
/// record, a shader interface) and cannot be a const generic. Static counts use
/// [`RootConstants`] instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RootConstantBudget {
    used: u32,
}

impl RootConstantBudget {
    /// Start with an empty budget.
    pub const fn new() -> Self {
        Self { used: 0 }
    }

    /// DWORDs reserved so far.
    pub const fn used(self) -> u32 {
        self.used
    }

    /// DWORDs still available.
    pub const fn remaining(self) -> u32 {
        ROOT_CONSTANT_DWORD_LIMIT - self.used
    }

    /// Reserve `dwords` 32-bit values, rejecting an over-budget config.
    ///
    /// A rejected reservation leaves the budget unchanged.
    pub fn reserve(&mut self, dwords: u32) -> Result<(), ContractError> {
        let requested = u64::from(self.used) + u64::from(dwords);
        if requested > u64::from(ROOT_CONSTANT_DWORD_LIMIT) {
            return Err(ContractError::RootConstantsOverBudget {
                requested,
                limit: ROOT_CONSTANT_DWORD_LIMIT,
            });
        }
        self.used = requested as u32;
        Ok(())
    }

    /// Reserve the span of an already-validated layout.
    pub fn reserve_layout(&mut self, layout: RootConstantLayout) -> Result<(), ContractError> {
        self.reserve(layout.dword_count())
    }

    /// Finish the budget as a layout.
    pub const fn freeze(self) -> RootConstantLayout {
        RootConstantLayout { dwords: self.used }
    }
}

/// A compile-time-checked static root-constant count.
///
/// `RootConstants::<65>::layout()` fails to compile: the `const` block inside
/// [`Self::layout`] asserts `N <= 64` during monomorphization. Dynamic counts
/// must go through [`RootConstantLayout::new`] / [`RootConstantBudget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootConstants<const N: usize>;

impl<const N: usize> RootConstants<N> {
    /// The validated layout for this static count.
    pub const fn layout() -> RootConstantLayout {
        const {
            assert!(
                N <= ROOT_CONSTANT_DWORD_LIMIT as usize,
                "root constants exceed the 64-DWORD D3D12 budget"
            )
        };
        RootConstantLayout { dwords: N as u32 }
    }
}

// ---------------------------------------------------------------------------
// 6. Viewport vs scissor: full-attachment viewport, render-area scissor.
// ---------------------------------------------------------------------------

/// A non-zero render-target / attachment size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentSize {
    width: u32,
    height: u32,
}

impl AttachmentSize {
    /// Validate a non-zero attachment size.
    pub fn new(width: u32, height: u32) -> Result<Self, ContractError> {
        if width == 0 || height == 0 {
            return Err(ContractError::ZeroAttachmentSize);
        }
        Ok(Self { width, height })
    }

    /// The dimensions of mip level `mip` of a `width` x `height` texture.
    ///
    /// The 26.4 atlas upload binds one **mip-level** render-target view per level
    /// (`TextureAtlas.mipViews[level]`, passed as `colorMips[i] = baseMip`), and the D3D12 viewport
    /// of that pass must cover that level, not the base texture. Using the base size made the
    /// viewport `2^mip` times too large, so a mip render only kept the top-left fraction of each
    /// sprite: distant terrain then sampled those wrong mips (dark/zoomed textures) while mip 0 —
    /// i.e. every near surface — stayed correct.
    ///
    /// Levels past the chain clamp to 1x1 exactly like D3D12's mip arithmetic; a non-zero base
    /// size is still required.
    pub fn for_mip_level(width: u32, height: u32, mip: u32) -> Result<Self, ContractError> {
        // The base size must be a real attachment; a level past the chain clamps to 1x1.
        Self::new(width, height)?;
        let level_width = width.checked_shr(mip).unwrap_or(0).max(1);
        let level_height = height.checked_shr(mip).unwrap_or(0).max(1);
        Self::new(level_width, level_height)
    }

    /// Attachment width in pixels.
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Attachment height in pixels.
    pub const fn height(self) -> u32 {
        self.height
    }
}

/// A D3D12 viewport rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Viewport {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Viewport {
    /// Validate a viewport rectangle (finite, positive width/height).
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Result<Self, ContractError> {
        if !x.is_finite()
            || !y.is_finite()
            || !width.is_finite()
            || !height.is_finite()
            || width <= 0.0
            || height <= 0.0
        {
            return Err(ContractError::InvalidViewport { width, height });
        }
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// Top-left x.
    pub const fn x(self) -> f32 {
        self.x
    }

    /// Top-left y.
    pub const fn y(self) -> f32 {
        self.y
    }

    /// Width in pixels.
    pub const fn width(self) -> f32 {
        self.width
    }

    /// Height in pixels.
    pub const fn height(self) -> f32 {
        self.height
    }
}

/// A D3D12 scissor rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScissorRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl ScissorRect {
    /// Validate a non-empty scissor rectangle whose edges fit in `u32`.
    pub fn new(x: u32, y: u32, width: u32, height: u32) -> Result<Self, ContractError> {
        if width == 0 || height == 0 {
            return Err(ContractError::ZeroRenderArea);
        }
        x.checked_add(width)
            .ok_or(ContractError::RenderAreaOverflow {
                x,
                y,
                width,
                height,
            })?;
        y.checked_add(height)
            .ok_or(ContractError::RenderAreaOverflow {
                x,
                y,
                width,
                height,
            })?;
        Ok(Self {
            x,
            y,
            width,
            height,
        })
    }

    /// The full attachment as a scissor rectangle.
    pub const fn full(attachment: AttachmentSize) -> Self {
        Self {
            x: 0,
            y: 0,
            width: attachment.width,
            height: attachment.height,
        }
    }

    /// Left edge.
    pub const fn x(self) -> u32 {
        self.x
    }

    /// Top edge.
    pub const fn y(self) -> u32 {
        self.y
    }

    /// Width in pixels.
    pub const fn width(self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub const fn height(self) -> u32 {
        self.height
    }

    /// One past the right edge.
    pub const fn end_x(self) -> u32 {
        self.x + self.width
    }

    /// One past the bottom edge.
    pub const fn end_y(self) -> u32 {
        self.y + self.height
    }
}

/// The viewport/scissor pair for one render pass.
///
/// 26.4's render-pass semantics (and both the OpenGL and Vulkan backends) are:
///
/// * viewport = the **full attachment** (`0,0,W,H`);
/// * scissor = `descriptor.renderArea()`, a clip rectangle.
///
/// The only sub-rectangle pass in the client is `GuiItemAtlas.drawToSlot()`,
/// whose projection spans the whole atlas and translates the pose to one
/// `16 * guiScale` slot. Using the render area as the viewport scaled the item
/// by `slot / atlas`; at guiScale 3 a 48x48 icon became a ~4.5 px speck. The
/// 48 px = 100% regression check is in `AGENTS.md` section 7 item 2.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassViewport {
    viewport: Viewport,
    scissor: ScissorRect,
}

impl PassViewport {
    /// Build the pair for an attachment and an optional render area.
    ///
    /// The viewport always covers the full attachment. The scissor is the
    /// render area when one is given, and must be fully contained in the
    /// attachment; `None` means the full attachment.
    pub fn for_attachment(
        attachment: AttachmentSize,
        render_area: Option<ScissorRect>,
    ) -> Result<Self, ContractError> {
        let scissor = match render_area {
            Some(area) => {
                if area.end_x() > attachment.width() || area.end_y() > attachment.height() {
                    return Err(ContractError::RenderAreaOutsideAttachment {
                        x: area.x(),
                        y: area.y(),
                        width: area.width(),
                        height: area.height(),
                        attachment_width: attachment.width(),
                        attachment_height: attachment.height(),
                    });
                }
                area
            }
            None => ScissorRect::full(attachment),
        };
        let viewport = Viewport::new(
            0.0,
            0.0,
            attachment.width() as f32,
            attachment.height() as f32,
        )?;
        Ok(Self { viewport, scissor })
    }

    /// The full-attachment viewport.
    pub const fn viewport(self) -> Viewport {
        self.viewport
    }

    /// The render-area scissor.
    pub const fn scissor(self) -> ScissorRect {
        self.scissor
    }

    /// Whether the viewport still covers the whole attachment.
    pub fn covers_attachment(self, attachment: AttachmentSize) -> bool {
        self.viewport.x() <= 0.0
            && self.viewport.y() <= 0.0
            && self.viewport.width() >= attachment.width() as f32
            && self.viewport.height() >= attachment.height() as f32
    }
}

// ---------------------------------------------------------------------------
// Tests: one acceptance test per historical incident.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- 1. Buffer stride / description -----------------------------------

    #[test]
    fn buffer_height_is_always_one() {
        let desc = BufferDescription::for_buffer(12, 4096).unwrap();
        assert_eq!(desc.height(), 1);
        assert_eq!(D3D12_BUFFER_HEIGHT, 1);
    }

    #[test]
    fn buffer_rejects_zero_stride_and_zero_size() {
        assert_eq!(
            BufferDescription::for_buffer(0, 256),
            Err(ContractError::ZeroStride)
        );
        assert_eq!(
            BufferDescription::for_buffer(4, 0),
            Err(ContractError::ZeroSize)
        );
        assert_eq!(StrideBytes::new(0), Err(ContractError::ZeroStride));
    }

    #[test]
    fn buffer_rejects_a_span_smaller_than_one_record() {
        assert_eq!(
            BufferDescription::for_buffer(44, 43),
            Err(ContractError::SizeSmallerThanStride {
                size_bytes: 43,
                stride: 44,
            })
        );
    }

    #[test]
    fn buffer_rejects_ffx_u32_size_overflow() {
        let too_big = u64::from(u32::MAX) + 1;
        assert_eq!(
            BufferDescription::for_buffer(1, too_big),
            Err(ContractError::FfxSizeOverflow {
                size_bytes: too_big,
                max: u64::from(u32::MAX),
            })
        );
        // 44 B x 100M records = 4.4 GB: valid for D3D12, impossible for the
        // provider's uint32 size field. This is ffxApiGetResourceDX12's
        // silent-truncation class, rejected before the FFX call.
        assert!(matches!(
            BufferDescription::for_records(44, 100_000_000),
            Err(ContractError::FfxSizeOverflow { .. })
        ));
    }

    #[test]
    fn buffer_rejects_record_count_u64_overflow() {
        assert_eq!(
            BufferDescription::for_records(u32::MAX, u64::MAX),
            Err(ContractError::RecordCountOverflow {
                stride: u32::MAX,
                record_count: u64::MAX,
            })
        );
    }

    #[test]
    fn ffx_stride_is_explicit_and_never_height_derived() {
        let desc = BufferDescription::for_records(44, 100).unwrap();
        assert_eq!(desc.stride().get(), 44);
        assert_eq!(desc.ffx_stride(), 44);
        assert_eq!(desc.height(), 1);
        assert_ne!(
            desc.ffx_stride(),
            desc.height(),
            "ffxApiGetResourceDX12 fills stride from Height; leaving 1 is the stride-1 bug"
        );
        assert_eq!(desc.size_bytes(), 4400);
        assert_eq!(desc.ffx_size(), 4400);
    }

    #[test]
    fn buffer_declared_size_excludes_allocation_guard_bytes() {
        let desc = BufferDescription::for_records(44, 100).unwrap();
        assert_eq!(desc.allocation_width(), 4608);
        assert_eq!(desc.record_count(), 100);
        assert_eq!(desc.ffx_size(), 4400);
        assert_ne!(u64::from(desc.ffx_size()), desc.allocation_width());
    }

    #[test]
    fn stride_one_is_legal_only_when_explicit() {
        let desc = BufferDescription::for_buffer(1, 1024).unwrap();
        assert_eq!(desc.ffx_stride(), 1);
        assert_eq!(desc.record_count(), 1024);
        assert_eq!(desc.allocation_width(), 1024);
    }

    // -- 2. Shader-binding tables -----------------------------------------

    #[test]
    fn sbt_aligned_table_start_is_accepted() {
        let address = SbtAddress::try_new(0x1_0000).unwrap();
        assert_eq!(address.get(), 0x1_0000);
    }

    #[test]
    fn sbt_misaligned_or_null_table_start_is_rejected() {
        assert_eq!(SbtAddress::try_new(0), Err(ContractError::NullSbtAddress));
        for address in [8, 32, 0x1008, 0x1020, 0x1040 + 32] {
            assert_eq!(
                SbtAddress::try_new(address),
                Err(ContractError::MisalignedSbtAddress {
                    address,
                    alignment: SBT_TABLE_START_ALIGNMENT,
                })
            );
        }
    }

    #[test]
    fn sbt_record_stride_is_a_positive_multiple_of_32() {
        for stride in [32, 64, 96] {
            assert_eq!(SbtRecordStride::try_new(stride).unwrap().get(), stride);
        }
        for stride in [0, 16, 31, 33, 48] {
            assert_eq!(
                SbtRecordStride::try_new(stride),
                Err(ContractError::InvalidSbtRecordStride { stride })
            );
        }
    }

    #[test]
    fn sbt_layout_pads_table_starts_to_64_with_32_byte_records() {
        let layout = ShaderTableLayout::pack(
            SbtAddress::try_new(0x1000).unwrap(),
            SbtRecordStride::try_new(32).unwrap(),
            1,
            3,
            1,
        )
        .unwrap();

        assert_eq!(layout.raygen().start().get(), 0x1000);
        assert_eq!(layout.raygen().size_in_bytes(), 32);
        // The historical bug: packing the next table back-to-back put its
        // StartAddress at 0x1020, only 32-byte aligned -> ERROR 1161 per
        // DispatchRays. The contract pads it to 0x1040.
        assert_eq!(layout.raygen().end_address(), 0x1020);
        assert_eq!(layout.miss().start().get(), 0x1040);
        assert_eq!(layout.miss().start().get() % SBT_TABLE_START_ALIGNMENT, 0);
        // A 32-B stride is still legal inside the table: record 1 is 32-aligned.
        assert_eq!(layout.miss().record_address(1), Some(0x1060));
        // miss: 3 x 32 B = 0x60, end 0x10a0 -> aligned 0x10c0.
        assert_eq!(layout.hit_group().start().get(), 0x10c0);
        for table in [layout.raygen(), layout.miss(), layout.hit_group()] {
            assert_eq!(table.start().get() % SBT_TABLE_START_ALIGNMENT, 0);
        }
    }

    #[test]
    fn sbt_table_span_and_record_bounds_are_checked() {
        let table = ShaderTable::new(
            SbtAddress::try_new(0x1000).unwrap(),
            SbtRecordStride::try_new(64).unwrap(),
            3,
        )
        .unwrap();
        assert_eq!(table.size_in_bytes(), 192);
        assert_eq!(table.end_address(), 0x10c0);
        assert_eq!(table.record_address(2), Some(0x1080));
        assert_eq!(table.record_address(3), None);
        assert_eq!(table.next_table_start().unwrap().get(), 0x10c0);
        assert_eq!(
            ShaderTable::new(
                SbtAddress::try_new(0x1000).unwrap(),
                SbtRecordStride::try_new(64).unwrap(),
                0,
            ),
            Err(ContractError::EmptyShaderTable)
        );
    }

    #[test]
    fn sbt_address_overflow_is_rejected() {
        // 0xffff_ffff_ffff_ffc0 is 64-byte aligned; adding a 3-record table
        // overflows the address space.
        let start = SbtAddress::try_new(u64::MAX - 63).unwrap();
        let stride = SbtRecordStride::try_new(32).unwrap();
        assert!(ShaderTable::new(start, stride, 3).is_err());
    }

    // -- 3. Sky depth ------------------------------------------------------

    #[test]
    fn sky_clear_value_zero_is_sky() {
        assert!(SkyDepth::is_sky(0.0));
        assert_eq!(SkyDepth::SENTINEL, 0.0);
    }

    #[test]
    fn measured_264_far_plane_sky_is_sky() {
        assert!(SkyDepth::is_sky(SkyDepth::MEASURED_FAR_SKY));
        const { assert!(SkyDepth::MEASURED_FAR_SKY > 1e-6) };
        // Also cover the lower measured value quoted in the C++ comment.
        assert!(SkyDepth::is_sky(5e-5));
    }

    #[test]
    fn sky_far_epsilon_boundary_is_inclusive() {
        assert!(SkyDepth::is_sky(SkyDepth::FAR_EPSILON));
        let just_above = f32::from_bits(SkyDepth::FAR_EPSILON.to_bits() + 1);
        assert!(!SkyDepth::is_sky(just_above));
    }

    #[test]
    fn real_reversed_z_near_depth_is_not_sky() {
        // Reversed-Z: near = 1.0, far = 0.0. These are ordinary surfaces.
        for depth in [0.05, 0.5, 0.95, 0.9999, 1.0] {
            assert!(!SkyDepth::is_sky(depth), "depth {depth} is not sky");
        }
    }

    #[test]
    fn negative_nan_and_infinite_depths_are_not_sky() {
        assert!(!SkyDepth::is_sky(-1.0));
        assert!(!SkyDepth::is_sky(f32::NAN));
        assert!(!SkyDepth::is_sky(f32::INFINITY));
        assert!(!SkyDepth::is_sky(f32::NEG_INFINITY));
    }

    #[test]
    fn one_micrometre_epsilon_would_miss_measured_264_sky() {
        // The exact wrong rule used by the C++ mask/G-buffer: `d > 1e-6`.
        // 26.4 far-plane sky is above it, so `> 1e-6` classifies sky as surface.
        const WRONG_EPSILON: f32 = 1e-6;
        const { assert!(SkyDepth::MEASURED_FAR_SKY > WRONG_EPSILON) };
        assert!(SkyDepth::is_sky(SkyDepth::MEASURED_FAR_SKY));
        const { assert!(SkyDepth::FAR_EPSILON > WRONG_EPSILON) };
    }

    #[test]
    fn gbuffer_linear_sky_is_the_zero_sentinel() {
        assert!(SkyDepth::is_linear_sky(0.0));
        assert!(!SkyDepth::is_linear_sky(SkyDepth::MEASURED_FAR_SKY));
    }

    // -- 4. Descriptor ranges / packed tables ------------------------------

    #[test]
    fn descriptor_slots_are_table_relative() {
        let range = DescriptorRange::new(DescriptorKind::Uav, 3, 12, 4).unwrap();
        assert_eq!(range.table_offset(), 12);
        assert_eq!(range.count(), 4);
        assert_eq!(range.base_shader_register(), 3);
        assert_eq!(range.table_range(), 12..16);
        assert_eq!(range.slot(0).unwrap().index(), 12);
        assert_eq!(range.slot(3).unwrap().index(), 15);
        assert_eq!(
            range.slot(4),
            Err(ContractError::DescriptorIndexOutOfRange { index: 4, count: 4 })
        );
        assert!(range.contains(range.slot(2).unwrap()));
    }

    #[test]
    fn p2_uav_views_written_at_zero_and_one_are_caught() {
        // AGENTS.md section 7.8: the P2 prepare/resolve wrote UAV views at
        // descriptor-table offsets 0/1 while the UAV range started at
        // kGbUavBase; t0/t1 were clobbered and u0/u1 were never written
        // (radiance meanRaw 0.0000, coverage 0.0%).
        let table = PackedDescriptorTable::new(5, 2).unwrap();
        let uav0 = table.uav_range().slot(0).unwrap();
        let uav1 = table.uav_range().slot(1).unwrap();
        let srv0 = table.srv_range().slot(0).unwrap();
        let srv1 = table.srv_range().slot(1).unwrap();

        assert_eq!(table.uav_range().table_offset(), 5);
        assert_eq!(uav0.index(), 5);
        assert_eq!(uav1.index(), 6);
        assert_eq!(srv0.index(), 0);
        assert_eq!(srv1.index(), 1);
        assert_eq!(table.kind_of(srv0), Some(DescriptorKind::Srv));
        assert_eq!(table.kind_of(srv1), Some(DescriptorKind::Srv));
        assert_eq!(table.kind_of(uav0), Some(DescriptorKind::Uav));
        // The bug's write targets were exactly the t0/t1 SRVs.
        assert_ne!(uav0, srv0);
        assert_ne!(uav1, srv1);
        // And the descriptors past the range are rejected, not wrapped.
        assert!(table.uav_range().slot(2).is_err());
    }

    #[test]
    fn packed_table_offsets_match_the_live_pass_shapes() {
        // (srv_count, uav_count, uav_table_base): the historical P2 shape,
        // the Ray Regeneration G-buffer shape, and the rt_gbuffer shape.
        for (srv_count, uav_count, expected_uav_base) in [(5, 2, 5), (8, 2, 8), (10, 6, 10)] {
            let table = PackedDescriptorTable::new(srv_count, uav_count).unwrap();
            assert_eq!(table.srv_range().count(), srv_count);
            assert_eq!(table.srv_range().table_offset(), 0);
            assert_eq!(table.uav_range().count(), uav_count);
            assert_eq!(table.uav_range().table_offset(), expected_uav_base);
            assert_eq!(
                table.uav_range().slot(0).unwrap().index(),
                expected_uav_base
            );
            assert_eq!(table.total_count(), srv_count + uav_count);
        }
    }

    #[test]
    fn descriptor_table_rejects_zero_counts_and_overflow() {
        assert_eq!(
            PackedDescriptorTable::new(0, 2),
            Err(ContractError::ZeroDescriptorCount)
        );
        assert_eq!(
            PackedDescriptorTable::new(5, 0),
            Err(ContractError::ZeroDescriptorCount)
        );
        assert_eq!(
            PackedDescriptorTable::new(u32::MAX, 2),
            Err(ContractError::DescriptorTableOverflow {
                table_offset: u32::MAX,
                count: 2,
            })
        );
    }

    #[test]
    fn uav_range_register_base_is_independent_of_the_table_offset() {
        let uav = UavRange::with_register_base(6, 2, 3).unwrap();
        assert_eq!(uav.table_offset(), 6);
        assert_eq!(uav.range().base_shader_register(), 2);
        assert_eq!(uav.slot(0).unwrap().index(), 6);
        assert_eq!(uav.slot(2).unwrap().index(), 8);
    }

    // -- 5. Root constants -------------------------------------------------

    #[test]
    fn root_constant_limit_is_64_dwords() {
        assert_eq!(ROOT_CONSTANT_DWORD_LIMIT, 64);
        assert_eq!(RootConstantLayout::new(64).unwrap().dword_count(), 64);
        assert_eq!(
            RootConstantLayout::new(65),
            Err(ContractError::RootConstantsOverBudget {
                requested: 65,
                limit: 64,
            })
        );
    }

    #[test]
    fn static_root_constant_counts_are_compile_time_checked() {
        assert_eq!(RootConstants::<48>::layout().dword_count(), 48);
        assert_eq!(RootConstants::<64>::layout().dword_count(), 64);
        assert!(RootConstants::<0>::layout().is_empty());
    }

    #[test]
    fn root_constant_budget_rejects_a_config_over_64() {
        let mut budget = RootConstantBudget::new();
        budget.reserve(32).unwrap();
        budget.reserve(16).unwrap(); // 48 = the G-buffer / hand-denoiser block
        assert_eq!(budget.used(), 48);
        assert_eq!(budget.remaining(), 16);

        assert_eq!(
            budget.reserve(17),
            Err(ContractError::RootConstantsOverBudget {
                requested: 65,
                limit: 64,
            })
        );
        assert_eq!(budget.used(), 48, "a rejected reservation must not consume");

        budget
            .reserve_layout(RootConstantLayout::new(16).unwrap())
            .unwrap();
        assert_eq!(budget.used(), 64);
        assert_eq!(budget.remaining(), 0);
        assert!(budget.reserve(1).is_err());
        assert_eq!(budget.freeze().dword_count(), 64);
    }

    // -- 6. Viewport / scissor --------------------------------------------

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() <= f32::EPSILON
    }

    #[test]
    fn gui_item_atlas_48px_icon_keeps_full_viewport_and_area_scissor() {
        const GUI_SCALE: u32 = 3;
        const ITEM_PX: u32 = 16 * GUI_SCALE; // 48 px = 100% of 16 * guiScale
        let attachment = AttachmentSize::new(512, 512).unwrap();
        let area = ScissorRect::new(160, 256, ITEM_PX, ITEM_PX).unwrap();
        let pass = PassViewport::for_attachment(attachment, Some(area)).unwrap();

        assert!(approx_eq(pass.viewport().x(), 0.0));
        assert!(approx_eq(pass.viewport().y(), 0.0));
        assert!(approx_eq(pass.viewport().width(), 512.0));
        assert!(approx_eq(pass.viewport().height(), 512.0));
        assert_eq!(pass.scissor(), area);
        assert_eq!(pass.scissor().width(), 48);
        assert!(pass.covers_attachment(attachment));

        // The historical bug used the render area as the viewport: a 48 px
        // slot rendered at 48/512 scale, i.e. a 4.5 px icon (measured: 2-3 px,
        // 6.5% of the expected size). The contract keeps the icon at 48 px.
        let buggy_icon_px = ITEM_PX as f32 * (ITEM_PX as f32 / attachment.width() as f32);
        assert!(buggy_icon_px < 5.0);
        assert!(approx_eq(pass.scissor().width() as f32, ITEM_PX as f32));
    }

    #[test]
    fn mip_level_attachment_size_is_the_level_dimensions() {
        // A 1024x1024 atlas: level 0 is the base, level 4 is 64x64 (the water/foliage LOD).
        assert_eq!(
            AttachmentSize::for_mip_level(1024, 1024, 0).unwrap(),
            AttachmentSize::new(1024, 1024).unwrap()
        );
        assert_eq!(
            AttachmentSize::for_mip_level(1024, 1024, 4).unwrap(),
            AttachmentSize::new(64, 64).unwrap()
        );
        assert_eq!(
            AttachmentSize::for_mip_level(64, 32, 1).unwrap(),
            AttachmentSize::new(32, 16).unwrap()
        );
        // A level past the chain clamps to the last representable level, never to zero.
        assert_eq!(
            AttachmentSize::for_mip_level(64, 64, 40).unwrap(),
            AttachmentSize::new(1, 1).unwrap()
        );
        // The base size must still be non-zero.
        assert_eq!(
            AttachmentSize::for_mip_level(0, 64, 1),
            Err(ContractError::ZeroAttachmentSize)
        );
    }

    #[test]
    fn mip_level_pass_keeps_the_level_viewport_and_full_level_scissor() {
        // The atlas mip upload pass: attachment = mip 2 of a 64x64 texture (16x16) and the
        // Java-side full-attachment rect (0,0,16,16). The viewport must be 16x16, not 64x64.
        let attachment = AttachmentSize::for_mip_level(64, 64, 2).unwrap();
        let pass = PassViewport::for_attachment(attachment, None).unwrap();
        assert!(approx_eq(pass.viewport().width(), 16.0));
        assert!(approx_eq(pass.viewport().height(), 16.0));
        assert_eq!(pass.scissor().width(), 16);
        assert_eq!(pass.scissor().height(), 16);
        assert!(pass.covers_attachment(attachment));

        // The pre-fix base-size viewport: a pass that binds mip 2 but builds its size from the
        // base texture gets a 64x64 viewport, so the 16x16 mip keeps only the top-left quarter
        // of the drawn sprite (the dark/zoomed distant textures). The only correct viewport is
        // exactly the level size.
        let buggy = AttachmentSize::new(64, 64).unwrap();
        let buggy_pass = PassViewport::for_attachment(buggy, None).unwrap();
        assert!(approx_eq(buggy_pass.viewport().width(), 64.0));
        assert!(approx_eq(
            buggy_pass.viewport().width(),
            4.0 * pass.viewport().width()
        ));
    }

    #[test]
    fn full_attachment_area_and_default_scissor_agree() {
        let attachment = AttachmentSize::new(1920, 1080).unwrap();
        let full = ScissorRect::new(0, 0, 1920, 1080).unwrap();
        let default = PassViewport::for_attachment(attachment, None).unwrap();
        let explicit = PassViewport::for_attachment(attachment, Some(full)).unwrap();
        assert_eq!(default, explicit);
        assert_eq!(default.scissor(), full);
    }

    #[test]
    fn render_area_must_be_inside_the_attachment() {
        let attachment = AttachmentSize::new(512, 512).unwrap();
        let area = ScissorRect::new(500, 500, 16, 16).unwrap();
        assert_eq!(
            PassViewport::for_attachment(attachment, Some(area)),
            Err(ContractError::RenderAreaOutsideAttachment {
                x: 500,
                y: 500,
                width: 16,
                height: 16,
                attachment_width: 512,
                attachment_height: 512,
            })
        );
    }

    #[test]
    fn zero_sized_attachment_and_render_area_are_rejected() {
        assert_eq!(
            AttachmentSize::new(0, 1080),
            Err(ContractError::ZeroAttachmentSize)
        );
        assert_eq!(
            AttachmentSize::new(1920, 0),
            Err(ContractError::ZeroAttachmentSize)
        );
        assert_eq!(
            ScissorRect::new(0, 0, 0, 48),
            Err(ContractError::ZeroRenderArea)
        );
        assert_eq!(
            ScissorRect::new(0, 0, 48, 0),
            Err(ContractError::ZeroRenderArea)
        );
    }

    #[test]
    fn render_area_coordinate_overflow_is_rejected() {
        assert_eq!(
            ScissorRect::new(u32::MAX, 0, 2, 1),
            Err(ContractError::RenderAreaOverflow {
                x: u32::MAX,
                y: 0,
                width: 2,
                height: 1,
            })
        );
    }
}
