//! D3D12 core: device, queues, heaps, PSO cache, barriers, copies, swapchain (W2).
//!
//! Contract types in this crate encode hazards that repeatedly broke the C++ renderer:
//! explicit buffer stride/size, 64-byte SBT starts, reversed-Z sky sentinels, descriptor-range
//! identity, and per-context RTV/DSV heaps.
//!
//! [`footprint`] is the W1 leaf that owns texture-copy footprint math: the
//! `blockSizeFor` / `rowBytesFor` / `rowCountFor` / `alignUp64` /
//! `packedCopyIsLegal` / `repackCompactRows` set from the frozen C++ oracle
//! plus the two copy plans the W2 `copy` module consumes. It is pure math and
//! has no D3D12 dependency; the contract and incident map is
//! `renderer/docs/FOOTPRINT.md`.
//!
//! The W2 device foundation lives in [`adapter`], [`device`], [`fence`] and [`error`]: DXGI
//! adapter selection, `D3D12CreateDevice` (FL 12_2 then 12_1), the direct queue, the queue
//! fence, the debug-layer/DRED wiring and the typed `GpuError`. The `windows` crate is a
//! dependency of this crate only for those modules; `contracts` and `footprint` remain pure
//! CPU. The ownership, adapter-policy, validation and device-lost contracts are
//! `renderer/docs/DEVICE.md`.
//!
//! [`caps`] owns the capability probe and the graphics gate: shader model, shader-cache
//! support, `D3D12_OPTIONS12`, wave lanes (`OPTIONS1`), `ARCHITECTURE1` and the existing
//! `OPTIONS5/6/7` tiers, rendered as one `[dx12-caps]` line with a typed `GraphicsGate`
//! verdict. It refuses only the requirements the shipped renderer cannot work without; every
//! Agility-only/preview/optional capability is a note (`DEVICE.md` §3.2).
//!
//! The W2 resource layer is [`resource`], [`heap`] and [`descriptor`]: typed texture/buffer/sampler
//! creation with derived clear values and the `Height == 1` stride contract, descriptor heap budgets
//! and the per-frame push ring, per-context transient RTV/DSV heaps, and the resource-state/barrier
//! contract. It creates objects and writes descriptors but submits no GPU work. The incident map is
//! `renderer/docs/RESOURCES.md`; the descriptor-range and stride contracts it reuses are in
//! `renderer/docs/CONTRACTS.md`.
//!
//! The W2 presentation layer is [`swapchain`] and [`surface`]: the DXGI flip-model swapchain with
//! the HWND tier retry + DirectComposition fallback, the R8G8B8A8-SDR / R10G10B10A2-PQ HDR format
//! decision (including the HDR colour-space acceptance rule), and the acquire/present/resize/
//! device-lost state machine with per-back-buffer fence rotation. It creates the swapchain and
//! back buffers but records no passes; the HUD/blit handoff contracts are in
//! `renderer/docs/SURFACE.md`.
//!
//! The W2 command/pipeline core is [`cmd`] and [`pipeline`]: the three-slot command ring with
//! per-slot fence tickets, the deferred-delete machine, state-tracked copies/clears/render passes,
//! and the root-signature/PSO machinery keyed by `CreateInfo` identity plus the draw descriptor
//! ring. That layer records GPU work (it owns the first `ExecuteCommandLists`); the ownership,
//! ring and deferred-delete contract is `renderer/docs/COMMAND.md` and the pipeline/rebind
//! contract is `renderer/docs/PIPELINE.md`.

#![deny(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]
#![allow(dead_code)]

pub mod adapter;
/// Opt-in Independent Devices (Agility SDK) probe — not used by `Device::create`.
pub mod agility;
pub mod caps;
pub mod cmd;
pub mod contracts;
pub mod descriptor;
pub mod device;
pub mod error;
pub mod fence;
pub mod footprint;
pub mod heap;
pub mod pipeline;
pub mod pso_cache;
pub mod resource;
pub mod surface;
pub mod swapchain;
/// Opt-in asynchronous GPU pass timestamp ring (`DX12_GPU_TIMING=1`; `renderer/docs/GPU-TIMESTAMPS.md`).
pub mod timing;

pub use adapter::{
    ALLOW_UNSUPPORTED_ENV, AdapterClass, AdapterEntry, AdapterInfo, AdapterList, AdapterLuid,
    AdapterSelection, PRODUCT_REQUIREMENT, product_gate,
};
pub use agility::{AgilityProbeConfig, AgilityProbeReport, probe_independent_device};
pub use caps::{
    CAPS_TAG, DeviceCaps, GraphicsAdvisory, GraphicsFailure, GraphicsGate, Options12, Options21,
    PRODUCT_GRAPHICS_REQUIREMENT, RDNA4_ASSUMPTIONS, REQUIRED_FEATURE_LEVEL,
    REQUIRED_RAYTRACING_TIER, REQUIRED_SHADER_MODEL, Rdna4Assumptions, ShaderCachePlan,
    ShaderCacheSupport, ShaderModel, TriState, UNUSED_RUNTIME_FEATURES, WaveLanes, assess_graphics,
    feature_level_text,
};
pub use cmd::{
    COMMAND_WAIT_TIMEOUT, COPY_SCRATCH_ALIGNMENT, COPY_SCRATCH_BLOCK_BYTES, ColorAttachment,
    CommandContext, CommandError, CommandStats, CommandSync, ComputeBinding, DepthAttachment,
    DrawState, FenceTicket, ForeignDispatch, RING_SLOTS, RetireQueue, RetireStats, Retired,
    SUBMIT_LOG_INTERVAL, ValidationCounts, ValidationMessage, ValidationSeverity, ValidationTail,
    classify_validation_message, color_clear_matches_hint, optimized_color_clear, ring_slot,
    subresource_index,
};
/// W4 ray-tracing contract types: the SBT 64-byte-start/32-byte-stride contract and the AS
/// creation alignment, re-exported so `redstone-rt` does not have to reach into `contracts` by
/// module path (`RT.md` §8 gap 5).
pub use contracts::{
    AS_BYTE_ALIGNMENT, ContractError, SBT_RECORD_ALIGNMENT, SBT_SHADER_IDENTIFIER_BYTES,
    SBT_TABLE_START_ALIGNMENT, SbtAddress, SbtRecordStride, ShaderTable, ShaderTableLayout,
};
pub use descriptor::{
    CbvSrvUavHeap, DescriptorError, DescriptorWriter, FrameViewAllocator, FrameViewKey,
    FrameViewPlan, FrameViewStats, Sampler, SamplerHeap, TextureView, ViewKind,
    heap_slot_to_table_slot, resource_layer_probe,
};
/// Alias matching the porting manifest's module name (`redstone-gpu::format`).
pub use device::formats as format;
pub use device::{
    CommandSignatures, DRAW_ARGUMENT_STRIDE, DRAW_INDEXED_ARGUMENT_STRIDE, Device, DeviceConfig,
    FormatSupport, Queue, device_smoke_test, formats, resolve_validation_plan,
};
pub use error::GpuError;
pub use fence::{DEFAULT_WAIT_TIMEOUT, Fence, FenceValues};
pub use heap::{
    DescriptorHeap, DescriptorHeapType, FrameSlotSpace, HeapBudget, HeapError, HeapSlot,
    PushAllocation, PushRing, PushRingConfig, PushTableLayout, PushWrite, SlotAllocator,
};
pub use pipeline::{
    BindingClass, BindingKind, BlendState, COMPUTE_RING_SLOTS, ColorTargetDescription,
    ComputePipeline, ComputePipelineDesc, ComputeRootPlan, CullMode, DepthConvention, DepthState,
    DrawBinding, DrawHeap, FillMode, GraphicsPipeline, GraphicsPipelineDesc, IdentityCache,
    IdentityCacheStats, PipelineCache, PipelineError, PipelineKey, PrimitiveTopology,
    RasterizerState, RootLayout, RootSignature, RootSignatureCache, RootSignatureKey,
    RootSignaturePlan, ShaderBinding, StaticSamplerPreset, VertexElement, corrected_vertex_strides,
};
pub use pso_cache::{
    CACHE_FILE_NAME, CACHE_FORMAT_VERSION, CacheFileLoad, CacheVersionMismatch, DIRECTORY_ENV,
    DecodedCacheFile, ENABLE_ENV, IncompatibleKind, PsoCacheConfig, PsoCacheFileError,
    PsoCacheStats, PsoCacheVersion, PsoLibrary, check_version, decode_cache_file,
    encode_cache_file, graphics_library_name, read_cache_file,
};
pub use resource::{
    Barrier, BarrierKind, BarrierQueue, BarrierStats, Buffer, BufferUsage, ClearHint, GpuFormat,
    HeapKind, MapAccess, MappedRange, MappedUpload, ResourceError, ResourceId, ResourceShape,
    ResourceState, ResourceStateTracker, ResourceUse, SamplerDescription, Texture,
    TextureDescription, TextureDimension, TextureUsage, TransitionError, TransitionOutcome,
    TransitionRequest, UploadRows,
};
pub use surface::{
    Acquired, BufferFences, ConfigureAction, ConfigureOutcome, PresentOutcome, PresentStatus,
    Surface, SurfaceConfig, SurfaceError, SurfaceState, configure_action, resize_decision,
    supported_present_modes,
};
pub use swapchain::{
    HdrClock, HdrConfig, HdrDecision, HdrFormatCache, HdrMode, HdrOutput, PresentMode,
    PresentParams, SURFACE_BUFFER_COUNT, SwapChain, SwapChainConfig, SwapChainError,
    SwapChainFormat, SwapChainTier, choose_format, detect_output,
};
pub use timing::{
    GPU_PASS_COUNT, GPU_PASS_LABELS, GPU_TIMING_ENV, GpuPass, GpuPassTimers,
    TIMING_BYTES_PER_QUERY, TIMING_DISABLED_REPORT, TIMING_HEAP_QUERIES,
    TIMING_MAX_QUERIES_PER_SLOT, TIMING_RING_SLOTS, TIMING_SCOPE_WORLD_ALWAYS_ON_TOP,
    TIMING_SCOPE_WORLD_ALWAYS_ON_TOP_DEPTH, TIMING_SCOPE_WORLD_CLOUDS, TIMING_SCOPE_WORLD_OUTLINE,
    TIMING_SCOPE_WORLD_RASTER, TIMING_SCOPE_WORLD_SEE_THROUGH, TIMING_SCOPE_WORLD_SKY,
    TIMING_SCOPE_WORLD_WATER_MASK, TimingError, TimingHeader, gpu_timing_requested,
    gpu_timing_requested_value,
};

/// Human-readable name of the backend implemented by this crate.
pub fn backend_name() -> &'static str {
    "Redstone D3D12 (Rust)"
}
