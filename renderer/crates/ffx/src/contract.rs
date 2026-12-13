//! The documented **buffer contract** for FFX effects, and the one safe way to hand a D3D12
//! buffer to a provider.
//!
//! # Why this module exists
//!
//! `ffxApiGetResourceDX12` is `static inline` in the SDK and is reimplemented in [`crate::api`].
//! For a buffer it fills the FFX description from the D3D12 description:
//!
//! ```text
//! description.size   = desc.Width
//! description.stride = desc.Height   // <-- D3D12 mandates Height == 1 for buffers
//! ```
//!
//! D3D12 requires `Height == 1` for every buffer (`D3D12_RESOURCE_DIMENSION_BUFFER`), so **every**
//! buffer arrives at the provider with `stride = 1`. Nothing downstream re-derives the stride: the
//! provider computes each record's address as `index * stride`, so it reads/writes at 1-byte
//! spacing, records trample each other, the output is "non-deterministic" garbage, and the trailing
//! writes eventually remove the device (`PORTING-MANIFEST-ffx.md` §7, §14 risk 2; the frozen
//! `nrc_contract.h:50-64` exists for exactly this).
//!
//! This bug shipped twice. The mitigation is structural:
//!
//! * [`BufferContract`] is the only description of a buffer layout, carries a **non-zero,
//!   never-1** stride, and validates its own arithmetic;
//! * [`ProviderBuffer`] is the only constructor for an FFX-visible buffer resource and it takes a
//!   contract by value, rewrites `stride`/`size` from it, reads both back, and checks the D3D12
//!   `Width` — any mismatch is a typed [`ContractError`], never a silent dispatch;
//! * there is no `Default` and no `stride: 1` fallback for a structured buffer.
//!
//! The raw description the provider first sees is also asserted to be `stride == 1` (i.e. the
//! resource really was a `Height == 1` buffer): that is the positive proof that the value we
//! overwrite is the `ffxApiGetResourceDX12` default and not something else.
//!
//! # The NRC record layout (empirical, tested)
//!
//! | Buffer | Stride | Elements |
//! |---|---|---|
//! | `predictionInputs` / `trainInputs` | 44 B (11 x f32: float3, float2, float2, float3, float) |
//! | `predictionOutputs` / `trainTargets` | 12 B (3 x f32) |
//! | `sampleCounters` | 4 B x 2 (uint32 inference, training) |
//!
//! HLSL structured buffers pack tightly: a `float3` does **not** round to 16 B in a record (that
//! rule is cbuffer-only), so the input record is 44 B, not 48.
//!
//! # The constructor is contract-only
//!
//! An FFX-visible buffer cannot be built from a size or a device alone: the contract is a
//! mandatory argument, so the "set the stride later" bug has no call shape to hide in.
//!
//! ```compile_fail,E0061
//! use redstone_ffx::contract::ProviderBuffer;
//!
//! // `device` alone is not enough: the BufferContract argument is mandatory.
//! let _ = ProviderBuffer::create(device);
//! ```

#![allow(unsafe_code)] // CreateCommittedResource + GetDesc for the one buffer constructor.

use std::num::NonZeroU32;

use redstone_diag::evidence;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_STATE_COMMON, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12Device, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use crate::FfxError;
use crate::api::{
    self, FFX_API_RESOURCE_STATE_UNORDERED_ACCESS, FFX_API_RESOURCE_TYPE_BUFFER, FfxApiResource,
};

/// Documented Radiance Caching input record: `float3 position; float2 normal; float2 viewDir;
/// float3 albedo; float roughness` = 11 x f32.
pub const NRC_INPUT_RECORD_BYTES: u32 = 44;
/// Documented Radiance Caching output record: `float3 radiance` = 3 x f32.
pub const NRC_OUTPUT_RECORD_BYTES: u32 = 12;
/// Counter element: one `uint32`.
pub const NRC_COUNTER_RECORD_BYTES: u32 = 4;
/// Counters are `[inference, training]`.
pub const NRC_COUNTER_ELEMENTS: u32 = 2;
/// Guard region appended to every data buffer: out-of-bounds writes become readable evidence
/// instead of a device removal (`fsr_radiance_cache.cpp:93-97`).
pub const NRC_GUARD_BYTES: u64 = 64 * 1024;

/// One typed rejection of an impossible buffer layout or a description that did not take.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContractError {
    #[error("buffer '{name}' needs a non-zero record stride")]
    ZeroStride { name: &'static str },
    #[error(
        "buffer '{name}' was given stride 1: a structured FFX buffer must carry its documented \
         record stride, and 1 is exactly the ffxApiGetResourceDX12 default that corrupts records"
    )]
    StrideOne { name: &'static str },
    #[error("buffer '{name}' has zero elements")]
    ZeroElements { name: &'static str },
    #[error(
        "buffer '{name}' documents {documented} B of records, more than a D3D12 buffer can hold"
    )]
    DocumentedOverflows { name: &'static str, documented: u64 },
    #[error(
        "buffer '{name}' allocates {alloc} B for {documented} B of documented records (the guard \
         region cannot shrink the documented region)"
    )]
    ShortAllocation {
        name: &'static str,
        alloc: u64,
        documented: u64,
    },
    #[error("buffer '{name}' allocation of {alloc} B exceeds the D3D12 buffer limit")]
    AllocationTooLarge { name: &'static str, alloc: u64 },
    #[error("buffer '{name}' is a null D3D12 resource")]
    MissingResource { name: &'static str },
    #[error("buffer '{name}' is not an FFX buffer resource (FFX resource type {resource_type})")]
    NotABuffer {
        name: &'static str,
        resource_type: u32,
    },
    #[error(
        "buffer '{name}' arrived with FFX stride {raw}: a D3D12 buffer must be Height == 1, so the \
         raw ffxApiGetResourceDX12 description for it is stride 1"
    )]
    HeightNotOne { name: &'static str, raw: u32 },
    #[error(
        "buffer '{name}' did not take the documented stride {stride} (description kept \
         {read_back})"
    )]
    StrideNotApplied {
        name: &'static str,
        stride: u32,
        read_back: u32,
    },
    #[error(
        "buffer '{name}' did not take the documented size {size} B (description kept {read_back} B)"
    )]
    SizeNotApplied {
        name: &'static str,
        size: u64,
        read_back: u32,
    },
    #[error(
        "buffer '{name}' D3D12 Width={dx12_width} does not match the contract allocation \
         {contract_bytes}: the resource was not created from this contract"
    )]
    AllocationMismatch {
        name: &'static str,
        dx12_width: u64,
        contract_bytes: u64,
    },
    #[error("buffer '{name}' creation failed: HRESULT 0x{code:08X}")]
    Create { name: &'static str, code: u32 },
}

impl From<ContractError> for FfxError {
    fn from(error: ContractError) -> Self {
        FfxError::BufferContract {
            name: match &error {
                ContractError::ZeroStride { name }
                | ContractError::StrideOne { name }
                | ContractError::ZeroElements { name }
                | ContractError::DocumentedOverflows { name, .. }
                | ContractError::ShortAllocation { name, .. }
                | ContractError::AllocationTooLarge { name, .. }
                | ContractError::MissingResource { name }
                | ContractError::NotABuffer { name, .. }
                | ContractError::HeightNotOne { name, .. }
                | ContractError::StrideNotApplied { name, .. }
                | ContractError::SizeNotApplied { name, .. }
                | ContractError::AllocationMismatch { name, .. }
                | ContractError::Create { name, .. } => name,
            },
            reason: error.to_string(),
        }
    }
}

/// Round a byte count up to the D3D12 committed-buffer granularity the frozen host used
/// (`roundUp256`, `nrc_gi.cpp:630`).
#[must_use]
pub const fn round_up_256(bytes: u64) -> u64 {
    (bytes + 255) & !255
}

/// A validated description of one FFX-visible structured buffer.
///
/// The stride is a `NonZeroU32` that can never be 1: for a structured record a 1-byte stride is
/// always the un-overwritten `desc.Height` default, not a real layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BufferContract {
    name: &'static str,
    stride: NonZeroU32,
    elements: u32,
    alloc_bytes: u64,
}

impl BufferContract {
    /// Build and validate a contract. `alloc_bytes` is the exact D3D12 `Width` the resource is
    /// created with (documented records + any guard region, rounded to 256 B by the caller).
    pub fn new(
        name: &'static str,
        stride: u32,
        elements: u32,
        alloc_bytes: u64,
    ) -> Result<Self, ContractError> {
        let stride = NonZeroU32::new(stride).ok_or(ContractError::ZeroStride { name })?;
        if stride.get() == 1 {
            return Err(ContractError::StrideOne { name });
        }
        if elements == 0 {
            return Err(ContractError::ZeroElements { name });
        }
        let documented = u64::from(stride.get()) * u64::from(elements);
        if documented > u64::from(u32::MAX) {
            return Err(ContractError::DocumentedOverflows { name, documented });
        }
        if alloc_bytes < documented {
            return Err(ContractError::ShortAllocation {
                name,
                alloc: alloc_bytes,
                documented,
            });
        }
        if alloc_bytes > u64::from(u32::MAX) {
            return Err(ContractError::AllocationTooLarge {
                name,
                alloc: alloc_bytes,
            });
        }
        Ok(Self {
            name,
            stride,
            elements,
            alloc_bytes,
        })
    }

    /// `predictionInputs`: 44 B records, plus the 64 KiB guard region.
    pub fn prediction_inputs(elements: u32) -> Result<Self, ContractError> {
        Self::data("predictionInputs", NRC_INPUT_RECORD_BYTES, elements)
    }

    /// `predictionOutputs`: 12 B records, plus the 64 KiB guard region.
    pub fn prediction_outputs(elements: u32) -> Result<Self, ContractError> {
        Self::data("predictionOutputs", NRC_OUTPUT_RECORD_BYTES, elements)
    }

    /// `trainInputs`: 44 B records, plus the 64 KiB guard region.
    pub fn train_inputs(elements: u32) -> Result<Self, ContractError> {
        Self::data("trainInputs", NRC_INPUT_RECORD_BYTES, elements)
    }

    /// `trainTargets`: 12 B records, plus the 64 KiB guard region.
    pub fn train_targets(elements: u32) -> Result<Self, ContractError> {
        Self::data("trainTargets", NRC_OUTPUT_RECORD_BYTES, elements)
    }

    /// `sampleCounters`: 2 x uint32 (8 B) with an 8 B spare region, exactly like the frozen probe
    /// (`nrc_gi.cpp:1090`: `counterBytes + 8`).
    pub fn sample_counters() -> Result<Self, ContractError> {
        let documented = u64::from(NRC_COUNTER_RECORD_BYTES) * u64::from(NRC_COUNTER_ELEMENTS);
        Self::new(
            "sampleCounters",
            NRC_COUNTER_RECORD_BYTES,
            NRC_COUNTER_ELEMENTS,
            round_up_256(documented + 8),
        )
    }

    fn data(name: &'static str, stride: u32, elements: u32) -> Result<Self, ContractError> {
        let documented = u64::from(stride) * u64::from(elements);
        Self::new(
            name,
            stride,
            elements,
            round_up_256(documented + NRC_GUARD_BYTES),
        )
    }

    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    #[must_use]
    pub const fn stride(&self) -> u32 {
        self.stride.get()
    }

    #[must_use]
    pub const fn elements(&self) -> u32 {
        self.elements
    }

    /// The provider-visible size: `stride * elements`, **without** the guard region.
    #[must_use]
    pub const fn documented_bytes(&self) -> u64 {
        self.stride.get() as u64 * self.elements as u64
    }

    /// The D3D12 allocation: documented records plus the guard region, rounded to 256 B.
    #[must_use]
    pub const fn alloc_bytes(&self) -> u64 {
        self.alloc_bytes
    }

    /// Rewrite an FFX resource description with this contract and prove it took.
    ///
    /// `dx12_width` must be the D3D12 `Width` of the same resource. The description is modified in
    /// place; a returned error means "do not dispatch this buffer".
    pub fn apply(&self, ffx: &mut FfxApiResource, dx12_width: u64) -> Result<(), ContractError> {
        if ffx.resource.is_null() {
            return Err(ContractError::MissingResource { name: self.name });
        }
        if ffx.description.resource_type != FFX_API_RESOURCE_TYPE_BUFFER {
            return Err(ContractError::NotABuffer {
                name: self.name,
                resource_type: ffx.description.resource_type,
            });
        }
        // Positive proof that this is a buffer (`Height == 1`), which is *why* the provider would
        // otherwise see stride 1. Anything else is not a resource this contract can describe.
        let raw = ffx.description.height_or_stride;
        if raw != 1 {
            return Err(ContractError::HeightNotOne {
                name: self.name,
                raw,
            });
        }

        // *** the fix ***: the provider computes each record's address from this field.
        ffx.description.height_or_stride = self.stride.get();
        // Size gets the documented region only: guard bytes must not raise the provider's capacity.
        ffx.description.width_or_size = self.documented_bytes() as u32;

        let stride_read_back = ffx.description.height_or_stride;
        if stride_read_back != self.stride.get() {
            return Err(ContractError::StrideNotApplied {
                name: self.name,
                stride: self.stride.get(),
                read_back: stride_read_back,
            });
        }
        let size_read_back = ffx.description.width_or_size;
        if u64::from(size_read_back) != self.documented_bytes() {
            return Err(ContractError::SizeNotApplied {
                name: self.name,
                size: self.documented_bytes(),
                read_back: size_read_back,
            });
        }
        if dx12_width != self.alloc_bytes {
            return Err(ContractError::AllocationMismatch {
                name: self.name,
                dx12_width,
                contract_bytes: self.alloc_bytes,
            });
        }

        evidence(format!(
            "[dx12-nrc] nrc: buffer {:<18} size={:<9} stride={:<3} elements={:<7} alloc={:<9} \
             dx12_default_stride={raw} (desc.Height) -> OK",
            self.name,
            self.documented_bytes(),
            self.stride.get(),
            self.elements,
            self.alloc_bytes
        ));
        Ok(())
    }
}

/// A committed D3D12 buffer whose FFX description carries a [`BufferContract`].
///
/// There is no constructor that does not take a contract; this is the compile-time half of the
/// stride-1 mitigation (the runtime half is [`BufferContract::apply`]).
pub struct ProviderBuffer {
    contract: BufferContract,
    resource: ID3D12Resource,
    ffx: FfxApiResource,
}

impl ProviderBuffer {
    /// Allocate the buffer (`Height == 1`, `ALLOW_UNORDERED_ACCESS`, initial state `COMMON`) and
    /// bind the contract into its FFX description.
    pub fn create(device: &ID3D12Device, contract: BufferContract) -> Result<Self, FfxError> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: contract.alloc_bytes(),
            // D3D12 mandates Height == 1 for buffers; this is the value the FFX description
            // would otherwise inherit as the stride.
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut resource: Option<ID3D12Resource> = None;
        // SAFETY: `heap`/`desc` are POD and outlive the call; D3D12 returns one owned reference
        // into `resource`. A UAV buffer must be created with ALLOW_UNORDERED_ACCESS, and the
        // provider buffers are permanently UNORDERED_ACCESS (nrc_gi.cpp:363-368).
        unsafe {
            device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut resource,
                )
                .map_err(|error| ContractError::Create {
                    name: contract.name(),
                    code: error.code().0 as u32,
                })?;
        }
        let resource = resource.ok_or(ContractError::MissingResource {
            name: contract.name(),
        })?;
        // SAFETY: the resource is live; GetDesc writes a POD description.
        let actual_width = unsafe { resource.GetDesc() }.Width;
        // SAFETY: the resource is live for the duration of this call; `resource_from_dx12` only
        // reads GetDesc and does not retain the COM pointer.
        let mut ffx = unsafe {
            api::resource_from_dx12(
                Interface::as_raw(&resource),
                FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
            )
        };
        contract.apply(&mut ffx, actual_width)?;
        Ok(Self {
            contract,
            resource,
            ffx,
        })
    }

    #[must_use]
    pub const fn contract(&self) -> &BufferContract {
        &self.contract
    }

    #[must_use]
    pub fn raw(&self) -> &ID3D12Resource {
        &self.resource
    }

    /// The provider-visible description bound at creation (stride/size rewritten).
    #[must_use]
    pub const fn ffx(&self) -> FfxApiResource {
        self.ffx
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_buffer(stride: u32, size: u32) -> FfxApiResource {
        FfxApiResource {
            // A non-null sentinel is enough: `apply` never dereferences it, only the description.
            resource: std::ptr::dangling_mut::<std::ffi::c_void>(),
            description: crate::api::FfxApiResourceDescription {
                resource_type: FFX_API_RESOURCE_TYPE_BUFFER,
                width_or_size: size,
                // What ffxApiGetResourceDX12 produces for a legal buffer: desc.Height == 1.
                height_or_stride: stride,
                ..Default::default()
            },
            state: FFX_API_RESOURCE_STATE_UNORDERED_ACCESS,
        }
    }

    #[test]
    fn the_documented_record_layouts_are_44_12_and_4_bytes() {
        let input = BufferContract::prediction_inputs(260_864).expect("input contract");
        assert_eq!(input.stride(), 44);
        assert_eq!(input.elements(), 260_864);
        assert_eq!(input.documented_bytes(), 11_478_016);
        assert_eq!(input.alloc_bytes(), 11_543_552);

        let output = BufferContract::prediction_outputs(260_864).expect("output contract");
        assert_eq!(output.stride(), 12);
        assert_eq!(output.documented_bytes(), 3_130_368);
        assert_eq!(output.alloc_bytes(), 3_195_904);

        let train_in = BufferContract::train_inputs(2_048).expect("train input contract");
        assert_eq!(train_in.stride(), 44);
        assert_eq!(train_in.documented_bytes(), 90_112);
        assert_eq!(train_in.alloc_bytes(), 155_648);

        let train_target = BufferContract::train_targets(2_048).expect("train target contract");
        assert_eq!(train_target.stride(), 12);
        assert_eq!(train_target.documented_bytes(), 24_576);
        assert_eq!(train_target.alloc_bytes(), 90_112);

        let counters = BufferContract::sample_counters().expect("counter contract");
        assert_eq!(counters.stride(), 4);
        assert_eq!(counters.elements(), 2);
        assert_eq!(counters.documented_bytes(), 8);
        assert_eq!(counters.alloc_bytes(), 256);
    }

    #[test]
    fn a_contract_never_has_stride_one() {
        // Stride 1 is the ffxApiGetResourceDX12 default, not a layout: reject it for every record
        // size this port uses, and prove the three documented contracts bind the right values.
        for name in ["input", "output", "counter"] {
            assert_eq!(
                BufferContract::new(name, 1, 1024, 2048),
                Err(ContractError::StrideOne { name }),
                "a 1-byte stride is the trap, not a contract"
            );
        }
        for (contract, expected) in [
            (
                BufferContract::prediction_inputs(1024).expect("input"),
                NRC_INPUT_RECORD_BYTES,
            ),
            (
                BufferContract::prediction_outputs(1024).expect("output"),
                NRC_OUTPUT_RECORD_BYTES,
            ),
            (
                BufferContract::sample_counters().expect("counters"),
                NRC_COUNTER_RECORD_BYTES,
            ),
        ] {
            let mut ffx = fake_buffer(1, contract.alloc_bytes() as u32);
            contract
                .apply(&mut ffx, contract.alloc_bytes())
                .expect("the contract must bind onto a Height==1 description");
            assert_eq!(ffx.description.height_or_stride, expected);
            assert_ne!(ffx.description.height_or_stride, 1);
            assert_eq!(
                ffx.description.width_or_size as u64,
                contract.documented_bytes()
            );
        }
    }

    #[test]
    fn a_contract_rejects_impossible_layouts() {
        assert_eq!(
            BufferContract::new("x", 0, 4, 256),
            Err(ContractError::ZeroStride { name: "x" })
        );
        assert_eq!(
            BufferContract::new("x", 44, 0, 256),
            Err(ContractError::ZeroElements { name: "x" })
        );
        // An allocation smaller than the documented records cannot be a contract: the guard
        // region may only grow it.
        assert_eq!(
            BufferContract::new("x", 44, 100, 4_399),
            Err(ContractError::ShortAllocation {
                name: "x",
                alloc: 4_399,
                documented: 4_400
            })
        );
        // Exactly the documented bytes (no guard) is legal; the contract only has to be truthful.
        assert!(BufferContract::new("x", 44, 100, 4_400).is_ok());
        // u32 record count * 44 B can exceed a D3D12 buffer.
        assert_eq!(
            BufferContract::new("x", 44, u32::MAX, u64::from(u32::MAX)),
            Err(ContractError::DocumentedOverflows {
                name: "x",
                documented: 44 * u64::from(u32::MAX)
            })
        );
    }

    #[test]
    fn binding_rejects_a_description_that_is_not_a_height_one_buffer() {
        let contract = BufferContract::prediction_outputs(1024).expect("contract");
        // A texture (type 2) is not a buffer.
        let mut texture = fake_buffer(1, 4096);
        texture.description.resource_type = crate::api::FFX_API_RESOURCE_TYPE_TEXTURE2D;
        assert_eq!(
            contract.apply(&mut texture, contract.alloc_bytes()),
            Err(ContractError::NotABuffer {
                name: "predictionOutputs",
                resource_type: crate::api::FFX_API_RESOURCE_TYPE_TEXTURE2D,
            })
        );
        // A buffer whose raw description is already at some other stride cannot be proven to be a
        // Height==1 buffer, so it is refused instead of silently overwritten.
        let mut wrong = fake_buffer(12, 4096);
        assert_eq!(
            contract.apply(&mut wrong, contract.alloc_bytes()),
            Err(ContractError::HeightNotOne {
                name: "predictionOutputs",
                raw: 12,
            })
        );
        // Null resource.
        let mut null = fake_buffer(1, 4096);
        null.resource = std::ptr::null_mut();
        assert_eq!(
            contract.apply(&mut null, contract.alloc_bytes()),
            Err(ContractError::MissingResource {
                name: "predictionOutputs"
            })
        );
    }

    #[test]
    fn binding_rejects_a_resource_created_without_this_contract() {
        let contract = BufferContract::prediction_inputs(1024).expect("contract");
        let mut ffx = fake_buffer(1, contract.alloc_bytes() as u32);
        // The documented bytes are 44 KiB + guard; a buffer created for a different contract (or
        // re-created at the wrong size) must not silently pass.
        assert_eq!(
            contract.apply(&mut ffx, contract.alloc_bytes() + 256),
            Err(ContractError::AllocationMismatch {
                name: "predictionInputs",
                dx12_width: contract.alloc_bytes() + 256,
                contract_bytes: contract.alloc_bytes(),
            })
        );
        // ... and the rejected description is still safe to inspect (size/stride were rewritten).
        assert_eq!(ffx.description.height_or_stride, 44);
    }

    #[test]
    fn round_up_256_matches_the_frozen_allocations() {
        assert_eq!(round_up_256(0), 0);
        assert_eq!(round_up_256(1), 256);
        assert_eq!(round_up_256(256), 256);
        assert_eq!(round_up_256(11_478_016 + NRC_GUARD_BYTES), 11_543_552);
        assert_eq!(round_up_256(8 + 8), 256);
    }
}
