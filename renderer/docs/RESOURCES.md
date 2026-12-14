# RESOURCES.md — W2 D3D12 resource / heap / descriptor layer

Status: **W2 deliverable** (resources, descriptors, resource states). Implementation:
`renderer/crates/gpu/src/{resource,heap,descriptor}.rs`; module wiring in
`renderer/crates/gpu/src/lib.rs`. Contract sources: `renderer/docs/PORTING-MANIFEST-core.md`
C3/C4 + §2/§3/§4/§9, `renderer/docs/PORTING-MANIFEST-support.md` §2, `renderer/docs/CONTRACTS.md`
(§1 stride, §4 descriptor ranges), `renderer/docs/FOOTPRINT.md` (row-pitch math), and the frozen oracle
`native/src/dx12_device.{h,cpp}` (tag `cpp-reference-2026-12-13`): `createTexture` 1631,
`createBuffer` 1717, `createSampler` 1792, `createTextureView` 1830, `destroyObject` 1911,
`map/unmapBuffer` 1953/1989, heaps 247-381, `frameRtvFor`/`frameDsvFor` 3085-3150,
`pushDescriptors` 5250-5569, `transitionTo`/`transitionBufferTo`/`transitionTextureTo` 2388/2444/2476.

This layer creates and describes resources and writes descriptors. It submits **no GPU work**: the
first `ExecuteCommandLists` belongs to the W2 command layer (`gpu::cmd`, C5). Every operation here is
`Result`-returning; there is no `unwrap`/`expect`/panic on a fallible path.

## 0. Summary

| # | Rust item | Oracle | Invariant the type enforces | Acceptance tests |
|---|---|---|---|---|
| 1 | `TextureDescription`, `ClearHint`, `Texture` | `createTexture` 1631-1715 | the `D3D12_CLEAR_VALUE` is derived from `(flags, format)`; reverse-Z depth clears to 0; resource flags are `ALLOW_DEPTH_STENCIL` (depth aspect) **or** `ALLOW_RENDER_TARGET`, never both | `texture_clear_hint_is_derived_from_flags_and_format_only`, `reverse_z_depth_clear_hint_is_zero_not_one`, `texture_descriptor_matches_the_creation_contract` |
| 2 | `BufferDescription` (reused) + `buffer_resource_desc`, `Buffer` | `createBuffer` 1717-1790 | `Height == 1`, `Width = allocation_width()` (256 B), stride explicit via `contracts` | `buffer_resource_desc_keeps_height_one_and_the_256_aligned_width` |
| 3 | `BufferUsage::heap_kind` / `HeapKind::initial_state` | `pickBufferHeapType` 1597, `initialStateFor` 1603 | UPLOAD for MAP_WRITE, READBACK for MAP_READ, DEFAULT otherwise; UAV requires DEFAULT | `buffer_usage_selects_the_oracle_heap_and_initial_state` |
| 4 | `validate_map_range`, `Buffer::map/unmap`, `UploadRows`, `MappedUpload` | `mapBuffer` 1953-1987, `unmapBuffer` 1989 | MAP_READ/MAP_WRITE/host-visible/bounds checks; upload rows are `row_bytes_for` at a 256 B pitch | `buffer_map_range_checks_match_the_oracle`, `upload_rows_use_a_256_byte_pitch_and_block_rows` |
| 5 | `SamplerDescription` | `createSampler` 1792-1828 | anisotropic when `maxAnisotropy > 1`, `MaxLOD = maxLOD > 0 ? maxLOD : 16`, `AddressW` always clamp | `sampler_description_matches_the_oracle_mapping` |
| 6 | `SrvViewDescription` / `UavViewDescription` / `RtvViewDescription` / `DsvViewDescription` | `createTextureView` 1830-1909, `makeRtvDesc`/`makeDsvDesc` 3046-3083 | depth-format SRV remap, mip/array rules, RTV/DSV cross-use rejected | `srv_view_desc_*`, `rtv_and_dsv_view_descs_*`, `uav_view_desc_*`, `buffer_view_descs_use_typed_strides` |
| 7 | `HeapBudget`, `DescriptorHeap`, `SlotAllocator`, `FrameSlotSpace`, `PushRing`, `PushTableLayout` | heap sizes 253-288, `allocSrvSlot` 326, `allocSamplerSlot` 352, `createHeap` 370, ring 5250-5310 | contract sizes; 2048-slot sampler cap; no global frame heap; NULL tail counted in the reservation; the root-signature ranges are derived from the same plan (`srv_range`/`uav_range`) so ranges and filler cannot diverge | 17 `heap::tests::*` |
| 8 | `DescriptorWriter`, `CbvSrvUavHeap`, `SamplerHeap`, `FrameViewAllocator` | `createTextureView` 1851-1900, `frameRtvFor` 3088 | typed `DescriptorSlot` via `DescriptorRange`; per-context lazy heaps; `(resource, mip)` identity; NULL tail writers | 9 `descriptor::tests::*` + the ignored probe |
| 9 | `ResourceState`, `ResourceUse`, `ResourceShape`, `Barrier`, `BarrierQueue`, `ResourceStateTracker` | `transitionTo` 2388, `transitionBufferTo` 2444, `endCommandList` 2713-2739 | legal-state table; no barrier for `from == to`; UPLOAD/READBACK never transition (suppressed + counted); end-of-list restore to COMMON | `resource_state_bits_*`, `transition_legality_matrix`, `transition_tracks_*`, `non_default_heap_transitions_*`, `finish_list_restores_*`, `barrier_queue_drains_*` |
| 10 | `retire_required_fence` | `destroyObject` 1911-1947 (the #921 fix) | an open list blocks the retire until every list is submitted | `retire_required_fence_matches_the_921_rule` |

`cargo test -p redstone-gpu` → **124 passed, 2 ignored** (76 pre-existing + 48 for this layer; the two
ignored tests are the device probe and the resource probe, both lease-gated). The 48 are
`heap` 17 + `resource` 22 + `descriptor` 9.

## 1. Module map

```text
resource  ──▶ device::formats, contracts::{BufferDescription, StrideBytes}, footprint, heap::FENCE_BLOCKED_BY_OPEN_LIST
heap      ──▶ device (CreateDescriptorHeap), error
descriptor──▶ resource (view descriptions, Texture/Buffer), heap (heaps, slots, push ring), contracts (DescriptorSlot/Range)
```

There is no cycle: `resource` is the pure-ish leaf (D3D12 creation only), `heap` owns the heaps and the
slot math, `descriptor` owns the view/sampler writes and the per-context caches. `lib.rs` re-exports the
public surface; the module names map to the manifest's `{heaps,push}` slice
(`PORTING-MANIFEST-support.md` §0) as `heap` + `descriptor`.

| Manifest unit | Rust module |
|---|---|
| C3 (`resource`,`format`,`descriptor`) | `resource`, `heap`, `descriptor` |
| C4 barriers (`barrier`) | `resource` (state/transition half); the command-list half is W2 `cmd` |
| C9 descriptor machinery (`descriptor_ring`) | `heap` (ring + layout), `descriptor` (writes) |
| C6 `frame_views` (transient RTV/DSV) | `descriptor::FrameViewAllocator` |

## 2. Textures

`TextureDescription` is the typed form of `createTexture(usage, format, width, height, depthOrLayers,
mipLevels)`. Construction: `texture_2d`/`volume_3d`/`from_java`, then `with_usage`, `with_mip_levels`,
`with_depth_or_layers` (each validates).

* **Dimension.** `Texture2d` (`DepthOrArraySize` = array layers) or `Volume3d` (`DepthOrArraySize` =
  volume depth). The Java `usage & 64` bit (`VOLUME_3D`) selects it in `from_java`; it is the only
  usage bit that selects a dimension, and a mismatch with the declared dimension is
  `ResourceError::UsageDimensionMismatch` rather than a silent strip.
* **Mips.** `MipLevels` must be `1..=max_mip_levels()` where `max_mip_levels()` is the full chain
  (`64x32` → 7). The oracle clamped to `max(1, mipLevels)` and let `CreateCommittedResource` fail;
  this layer rejects with `MipLevelsExceedDimensions { max, width, height }`.
* **Flags.** `resource_flags()` reproduces `textureFlags` (`:1611-1623`):
  `RENDER_ATTACHMENT` + depth format → `ALLOW_DEPTH_STENCIL`, `RENDER_ATTACHMENT` + colour format →
  `ALLOW_RENDER_TARGET` (never both), `UAV` (bit 32) → `ALLOW_UNORDERED_ACCESS`, otherwise
  `RESOURCE_FLAG_NONE`.
* **Optimized clear value.** `clear_hint()` is a *function of the flags and the format*:
  `Some(Color([0.0; 4]))` for a colour attachment, `Some(Depth { depth: 0.0, stencil: 0 })` for a depth
  attachment, `None` otherwise. There is no setter and no caller argument — that is the contract that
  removed the 23k `ClearRTV/ClearDSV` perf advisories (`PORTING-MANIFEST-core.md` §4). The hint is a
  performance hint only; the per-call clear value still comes from the `Clear*View` call.
* **Reverse-Z.** `ClearHint::REVERSED_Z_FAR` is the only depth hint the type can produce, so the
  creation-time clear value is 0.0 (the far plane) by construction (`dx12_device.cpp:1677`).
* **Initial state.** `COMMON` for every texture (`:1682`), exposed as `Texture::initial_state()`.
* **Debug name.** `dx12-tex#<serial> <w>x<h> fmt=<ordinal> usage=0x<hex> mips=<n> layers=<n>` — the
  oracle's string (`:1697-1700`). The name is written with `ID3D12Object::SetName` so a validation-layer
  message can be traced to a creation site; the same string is kept in `Texture::debug_name()`.

### 2.1 Dynamic clears and debug-layer WARNING 820

The `ClearHint` is deliberately creation-time-only. A render-target clear whose value differs from it
loses the fast path and, when recorded as `ClearRenderTargetView`, the debug layer reports WARNING 820
(`CLEARRENDERTARGETVIEW_MISMATCHINGCLEARVALUE`). Three facts decide whether that class can be fixed:

1. **The warning is emitted whenever the value differs, including when no value was passed at creation.**
   An offscreen WARP probe (`crates/gpu/tests/clear_value_probe_windows.rs`, case
   `warning_820_is_a_creation_time_pairing_contract`) measured `matching=0`, `mismatching direct=1`,
   `no creation hint direct=1` (text: “The application did not pass any clear value to resource
   creation”), so **omitting** the optimized clear value is not an escape hatch — it only moves the
   warning text.
2. **A D3D12 render-pass clear is not checked against the optimized clear value.** The same probe
   measured `mismatching render-pass=0` and `no creation hint render-pass=0` for
   `ID3D12GraphicsCommandList4::BeginRenderPass` with `BEGINNING_ACCESS_CLEAR` and the *same* red value.
   This is the warning-free path; the clear value and therefore the pixels are unchanged.
3. **The in-game world clear is dynamic.** In the captured SDR run the 857×482 world pass opens at
   ~75.1 passes/s (one per frame) and clears its colour attachment with the frame's fog/sky colour;
   the 3,678 WARNING 820 entries in 50 s are ~73.6/s, i.e. that one clear per frame. The full-target
   `clearColorTexture` calls in the same sessions are overwhelmingly `(0,0,0,0)` (5,772 calls on the
   1280×720 target and 5,253 on the 857×482 target over 177.6 s), and the HUD target clears to
   `CLEAR_COLOR = (0,0,0,0)`, which matches the hint and never warns. A creation-time hint can
   therefore never pair with the world clear: the value is a per-frame function of time, weather and
   pose, while the resource is created once.

The command layer (`gpu::cmd`) uses the render-pass clear only as a **closed one-shot clear shim**:
an unpaired full-attachment clear is recorded as `BeginRenderPass` + `BEGINNING_ACCESS_CLEAR` followed
immediately by `EndRenderPass`, and the normal `OMSetRenderTargets`/draws still run outside any D3D12
render pass. Paired clears keep `ClearRenderTargetView` (fast path, warning-free). Region clears
(`clearColorTextureRegion`) cannot be expressed as a render-pass clear and remain direct, as do direct
clears recorded inside a logical pass (a nested D3D12 render pass would invalidate the list) and the
null-source swapchain back-buffer clear (`native/src/surface_raw.rs`, which has no creation hint at all).

Offscreen proof of the actual `CommandContext` code (Microsoft Basic Render Driver, debug layer on):

```text
debug-layer message: ID3D12CommandList::ClearRenderTargetView: The clear values do not match those
  passed to resource creation. …
direct target first texel = [255, 0, 0, 0]
command-context proof: direct_820=1 full_direct_820=0 render_pass_820=0 pixels_equal=yes
  first_texel=[255, 0, 0, 0]
```

The baseline uses the sub-rectangle path (`clearColorTextureRegion`, still a direct clear) to reproduce
the warning; both the full-target `clear_color` path and the render-pass `with_clear` path then clear
to the same bytes with zero 820 entries. The regression tests are
`render_pass_color_desc_carries_the_requested_clear_value` and
`render_pass_depth_desc_clears_only_the_planes_that_exist`.

Reproduce the two offscreen proofs (no Minecraft, no hardware adapter, no GPU lease; they use the
Windows debug layer with WARP / Microsoft Basic Render Driver):

```powershell
cd renderer
cargo test -p redstone-gpu --test clear_value_probe_windows warning_820_is_a_creation_time_pairing_contract -- --ignored --exact --nocapture --test-threads=1
cargo test -p redstone-gpu --test clear_value_probe_windows the_command_context_clear_path_is_warning_free_and_pixel_identical -- --ignored --exact --nocapture --test-threads=1
```

## 3. Buffers

The stride/size contract is **not** re-implemented here: `contracts::BufferDescription` remains the only
buffer description (`CONTRACTS.md` §1). This layer adds the D3D12 mapping and host access.

* `buffer_resource_desc(description, flags)` → `D3D12_RESOURCE_DESC`: `Dimension = BUFFER`,
  `Width = allocation_width()` (declared size rounded up to 256 B), `Height = 1`,
  `DepthOrArraySize = 1`, `MipLevels = 1`, `Format = UNKNOWN`, `Layout = ROW_MAJOR`
  (`createBuffer` `:1744-1754`). The test pins `44 B x 100 records → declared 4,400 B, allocation 4,608 B,
  Height 1`; the declared span stays the FFX contract (`ffx_size()`), only `Width` is padded.
* **Heap selection** (`pickBufferHeapType` `:1597-1601`): MAP_WRITE → UPLOAD, else MAP_READ →
  READBACK, else DEFAULT. MAP_WRITE wins when both bits are set. The initial state follows
  `initialStateFor` (`:1603-1609`): `GENERIC_READ` / `COPY_DEST` / `COMMON`.
* **UAV.** `usage & 1024` (`kBufferUsageUav`) adds `ALLOW_UNORDERED_ACCESS`. A UAV buffer on a
  non-DEFAULT heap is `ResourceError::UavRequiresDefaultHeap` here instead of an
  `E_INVALIDARG`/driver failure later — D3D12 does not allow UAV resources in UPLOAD/READBACK.
* **Uninterpreted bits.** Only MAP_READ/MAP_WRITE/UAV affect creation; every other Java bit is preserved
  in `BufferUsage::raw()` and has no effect, exactly like the oracle. (The oracle's own comments call
  bit 8 both `COPY_SRC` and `COPY_DST`; creation never branches on it, so it is `BufferUsage::COPY` here.)
* **Acceleration structures (W4.1).** `BufferUsage::RAYTRACING_ACCELERATION` (`2048`) is a
  **Rust-side** bit with no Java caller (it is outside the Java-forwarded 1/2/8/32/1024 range, so a
  future Java flag cannot create an AS by accident). It forces the DEFAULT heap,
  `ALLOW_UNORDERED_ACCESS`, and — the reason it exists — makes `Buffer::create` pass
  `D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE` as the *initial* state. D3D12 has no way
  to transition **into** that state (debug layer ERROR 526, and the command list then fails
  `Close` with `E_INVALIDARG`); transitions **out** are legal, and the state is sticky across
  command lists (a TLAS built this frame is traversed later), so `ResourceState::decays_to_common`
  is `false` for it. `Buffer::initial_state()` reports the creation state, not the heap default.
  The declared size is the prebuild's `ResultDataMaxSizeInBytes`, which is **not** 256-aligned
  (measured: 5,820 B); the 256-byte AS alignment applies to the GPU virtual address, which the
  256-aligned allocation width already guarantees.
* **Map/unmap.** `validate_map_range` is the oracle's check set (`:1958-1965`): the access needs its
  usage bit, the heap must be host visible, and `offset + length` must fit the declared size
  (zero-length at the end is legal). `Buffer::map` returns a `MappedRange` that borrows the buffer
  exclusively, so two live maps cannot alias in safe code; the underlying `Map` persists until
  `Buffer::unmap`, like the oracle's `mappedPtr`. `Drop` unmaps.
* **Row-pitch correctness.** `Buffer::map_upload(format: DxgiFormat, width, height)` maps an UPLOAD
  buffer as an `UploadRows`: `row_bytes = footprint::row_bytes_for` (compact row, BC-aware),
  `pitch = align_up(row_bytes, 256)`, `rows = footprint::row_count_for` (block rows for BC),
  `byte_size = pitch * rows`. `write_row(row, &[u8])` writes at `row * pitch` and leaves the padding
  untouched; a row longer than `row_bytes` and a row past the layout are typed errors. The S4 formula
  `width * blockSizeFor` cannot be expressed here because the geometry is computed once, by the shared
  footprint table (`FOOTPRINT.md` §2/§4).
* **Device-lost on map.** A device-lost HRESULT from `Map` is returned as
  `GpuError::Hresult { context: "ID3D12Resource::Map" }`; the caller converts it with
  `Device::report_device_lost("mapBuffer", hr)` at its own site (the `DEVICE.md` §5 rule for
  `Queue`/`Fence`). A `Buffer` does not own the `Device`.

## 4. Samplers

`SamplerDescription` mirrors `createSampler` (`:1797-1811`):

| Input | Mapping |
|---|---|
| `addressU`/`addressV` | `0 → WRAP`, anything else → `CLAMP`; `AddressW` is always `CLAMP` |
| `maxAnisotropy > 1` | `FILTER_ANISOTROPIC`, `MaxAnisotropy` clamped to `1..=16` (`D3D12_REQ_MAXANISOTROPY`) |
| else `minFilter == 1 \|\| magFilter == 1` | `MIN_MAG_MIP_LINEAR`, else `MIN_MAG_MIP_POINT` |
| `maxLod` | `maxLod > 0 ? maxLod : 16.0` |
| fixed | `ComparisonFunc = NEVER`, `MinLOD = 0`, `MipLODBias = 0`, `BorderColor = 0` |

`ID3D12Device::CreateSampler` returns `void` in the SDK, so the manifest's "discarded `HRESULT`"
hazard row (`PORTING-MANIFEST-core.md` §4, oracle `:1820`) is the API's shape rather than a dropped
error; an invalid `D3D12_SAMPLER_DESC` is the debug layer's to report.

## 5. Views

All four view descriptions are pure values with `to_d3d12()`; creation lives in
`descriptor::{DescriptorWriter, CbvSrvUavHeap, FrameViewAllocator}`.

| View | Constructor | Rules |
|---|---|---|
| SRV texture | `SrvViewDescription::for_texture(desc, base_mip, mip_levels)` | depth formats remapped (`D32_FLOAT→R32_FLOAT`, `D16_UNORM→R16_UNORM`, `D32_FLOAT_S8X24_UINT→R32_FLOAT_X8X24_TYPELESS`, `D24_UNORM_S8_UINT→R24_UNORM_X8_TYPELESS`, `:1863-1870`); volume → `Texture3D`; `CUBEMAP_COMPATIBLE` → `TextureCube`; else `Texture2D`. Mip range must be inside the texture. |
| SRV buffer | `for_texel_buffer(GpuFormat, offset, length)`, `for_structured_buffer(StrideBytes, offset, length)` | texel element size from `footprint::DxgiFormat::block_size` (one format table for copies and views, `FOOTPRINT.md` §9); structured stride is the contract type |
| UAV texture | `UavViewDescription::for_texture(desc, mip)` | requires the `UAV` usage bit; 2D/2DArray/3D; depth formats rejected without a TYPELESS resource |
| UAV buffer | `for_structured_buffer(StrideBytes, offset, length)` | `Format = UNKNOWN`, `StructureByteStride = stride`, counter 0 |
| TLAS SRV | `DescriptorWriter::write_acceleration_structure_srv(slot, location)` | `Format = UNKNOWN`, `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE`, address in `RaytracingAccelerationStructure.Location` (the resource argument is `None`); a zero address is `DescriptorError::NullAccelerationStructure`. `acceleration_structure_srv_desc(location)` is the pure, unit-tested description. |
| RTV | `RtvViewDescription::for_texture(desc, mip)` | `Texture2DArray` when `layers > 1` (the oracle's `makeRtvDesc`, `:3046-3064`), `MipSlice = mip`; depth formats and volumes rejected |
| DSV | `DsvViewDescription::for_texture(desc, mip)` | `Texture2DArray` when `layers > 1`, depth aspect required |

Deliberate differences from the oracle are in §11; the important one is that **mips are validated, not
clamped** — the oracle's `std::max(0, std::min(mip, mips-1))` silently rendered into mip 0 for an
out-of-range request.

## 6. Descriptor heaps, budgets and the push ring

### 6.1 Sizes (contract — `PORTING-MANIFEST-support.md` §2)

| Heap | Slots | Constant | Notes |
|---|---|---|---|
| CBV/SRV/UAV (shader visible) | 262,144 | `SRV_CBV_UAV_HEAP_SLOTS` | raised from 4096/65536 after resource-pack loading exhausted it |
| Sampler (shader visible) | 2,048 | `SAMPLER_HEAP_SLOTS` / `SAMPLER_HEAP_HARD_MAX` | **D3D12 hard maximum**; 4096 made `CreateDescriptorHeap` fail → half-initialised device |
| Persistent RTV (surface back buffers) | 2,048 | `PERSISTENT_RTV_HEAP_SLOTS` | never shader visible |
| Per-context RTV | 16,384 | `PER_CONTEXT_RTV_SLOTS` | lazily created; 512 KiB per context |
| Per-context DSV | 4,096 | `PER_CONTEXT_DSV_SLOTS` | lazily created |
| Push ring (draw heap) | 4 × (131,072 + 24,576) = 622,592 | `PUSH_RING_*` | section = `fence % 4` |

`HeapBudget::ORACLE` holds the five long-lived budgets and **has no frame RTV/DSV fields**: those were
the shared heaps behind ERROR 538 and `PORTING-MANIFEST-core.md` §9 says to create only the per-context
ones. `validate()` rejects zero slots and the sampler/CBV-SRV-UAV caps. `SlotAllocator::new` enforces
the same caps and additionally bounds its CPU-side occupancy map at
`SLOT_ALLOCATOR_MAX_SLOTS` (1 MiB), because RTV/DSV have no documented D3D12 cap.

The "CBV" in the heap name is inherited from D3D12: the oracle binds constant buffers as **root
descriptors** and never allocates a heap slot for one (`pushDescriptors` case `type == 0`,
`:5321-5351`). This layer therefore allocates only SRV/UAV slots; a CBV is a
`Buffer::gpu_virtual_address() + offset` handed to the root signature by W2 `draw_state`.

### 6.2 Slot allocation

`SlotAllocator` is the oracle's `gNextSrv`/`gFreeSrvSlots` pair (`:302-368`) with two additions:

* **a double release is an error** (`HeapError::DoubleRelease`). The oracle's free list would hand the
  same slot to two live views, so one view silently overwrote the other's descriptor;
* **the exhaustion message keeps the oracle's numbers** — `exhaustion_message(pending, open_lists)`
  prints `srv heap exhausted (next=… free=… pending=… openLists=…)`. The retry-after-flush decision
  stays with the caller (the oracle flushed the pending-delete queue and retried when no list was open,
  `:334-338`); this layer does not own the pending-delete queue (W2 lifetime layer).

`FrameSlotSpace` is the per-context RTV/DSV slot space: `begin_list()` resets both counters, and there
is no API that shares a slot space between contexts.

### 6.3 `pushDescriptors` and the extra-NULL-tail rule (ERROR 690)

`PushTableLayout::new(srv, uav, extra_srv, extra_uav)` is the ordered plan
`[real SRV | NULL SRV | real UAV | NULL UAV]`, exactly the order `createGraphicsPipeline` appends its
reflected 1-descriptor ranges in (`:5266-5276`). `writes()` returns one `PushWrite` per slot, so a
filler cannot write a range without a descriptor — "range without descriptors" is not expressible.
`total()` includes the NULL tail, so a ring reservation cannot forget it:

* `PushTableLayout::new(2, 1, 1, 2)` → offsets 0,1 real SRV; 2 NULL SRV; 3 real UAV; 4,5 NULL UAV;
  total 6 (`push_table_layout_places_the_null_tail_after_the_real_descriptors`);
* a ring with capacity 3 rejects that layout and accepts `new(2, 1, 0, 0)`
  (`push_table_layout_counts_the_null_tail_in_the_reservation`) — that is the ERROR 690 shape;
* NULL descriptors are real descriptors: `DescriptorWriter::write_null_srv` / `write_null_uav` create
  them with `pResource = nullptr`, `Format = R8G8B8A8_UNORM`, `Texture2D`, one mip (the oracle's exact
  fill, `:5502-5518`).

`PushTableLayout::srv_range()` / `uav_range()` return the root-signature ranges the same plan implies,
**NULL tail included** (`count = real + extra`, UAV offset `= srv + extra_srv`). W2 `draw_state` builds
its root signature from those two ranges and fills the table from `writes()`, so the ERROR 690 pair
cannot diverge (`push_table_ranges_and_fill_plan_stay_in_lockstep` asserts both cover identical slots).

The ring itself: `PushRingConfig::ORACLE` = 131,072 sync + 24,576 worker slots per section × 4 sections;
`begin_frame(fence)` selects `section = fence % 4`, sets `section_base = section * frame_slots` and
resets the bump pointer (the oracle's `drawHeapSlotBase` + `nextDrawSlot`); `reserve(layout)` fails
with `PushRingExhausted { next, need, cap, section, fence }` — never a silent wrap onto an in-flight
section. `sync_capacity()` reproduces `syncRingCapacity()` (a ring with no async partition gives the
whole section to the sync path).

## 7. Descriptor identity and ownership

* **Resource identity is `ResourceId`** (monotonic `u64`), not the `ID3D12Resource*` address. The oracle
  keyed `RtvDsvKey` on the pointer (`dx12_device.h:252-265`); a freed resource's address can be reused,
  so a stale cache entry could return another resource's descriptor. Nothing can alias a `ResourceId`.
* **View identity is `(resource, mip)`** (`descriptor::FrameViewKey`). `FrameViewAllocator::plan_rtv/
  dsv` returns `Hit(handle)` or `Miss(slot)`, and `rtv_for`/`dsv_for` create the view on a miss and
  `commit_*` it. Everything resets at `begin_list()`.
* **Per-context heaps, lazily created.** `DescriptorHeap::create(..., Rtv/DSV, ..., false)` runs on the
  first `rtv_for`/`dsv_for`, writes one `[dx12-gpu] per-ctx frame RTV heap created slots=16384 (538 fix:
  was one shared heap + global slot counter)` line, and the heap is CPU-only (RTV/DSV heaps cannot be
  shader visible). Two `FrameViewAllocator`s cannot see each other's slots or caches — the ERROR 538
  typing.
* **`DescriptorSlot` is still the contract type.** A persistent heap *is* a descriptor table:
  `heap_slot_to_table_slot(kind, capacity, heap_slot)` goes through
  `DescriptorRange::new(kind, 0, 0, capacity).slot(index)`, so a heap index cannot be used as a table
  index without crossing the contract (`CONTRACTS.md` §4). `TextureView` carries both the
  `DescriptorSlot` (what a root signature range resolves to) and the `HeapSlot` (what releasing needs).
* **CPU mirror is opt-in.** `CbvSrvUavHeap::create` does not allocate the oracle's `srvCpuHeap`
  mirror; `create_with_cpu_mirror` does, and then creates every view in both heaps at the same slot.
  The mirror only existed because `pushDescriptors` copies descriptors with `CopyDescriptorsSimple`
  from a non-shader-visible source (`:1851-1860`, `:5411`). `PORTING-MANIFEST-core.md` §6.3 lists
  removing it as an open question, so the default is "write views where they live"; a caller that
  copies into the draw ring asks for the mirror. The decision is per-call, not global.

## 8. Resource states and barriers

`ResourceState` is the `D3D12_RESOURCE_STATES` bit set (the numeric values are pinned against the
`windows` bindings by `resource_state_bits_match_the_d3d12_constants`); `ResourceUse` is the pass-level
intent and maps to the state:

| `ResourceUse` | `D3D12_RESOURCE_STATES` |
|---|---|
| `Common` | `COMMON` (0) |
| `ShaderRead` | `NON_PIXEL \| PIXEL_SHADER_RESOURCE` (192) — the oracle's `SHADER_RESOURCE` |
| `RenderTarget` | `RENDER_TARGET` (4) |
| `DepthWrite` / `DepthRead` | `DEPTH_WRITE` (16) / `DEPTH_READ` (32) |
| `UnorderedAccess` | `UNORDERED_ACCESS` (8) |
| `VertexOrConstant` / `Index` / `IndirectArgument` | 1 / 2 / 512 |
| `CopySource` / `CopyDest` | 2048 / 1024 |
| `Present` | `PRESENT` (numeric 0 — the flip model makes it equal to `COMMON`) |

`ResourceShape::{Buffer, ColorTexture, DepthTexture}` rejects impossible targets before they reach the
command list (buffer → render target, colour texture → depth write, depth texture → render target, …).

`ResourceStateTracker` is the C4 state machine:

* `begin_list()` clears the tracked map (the oracle does this at `beginCommandList`, `:2671`, because the
  previous list's states decayed);
* `transition(TransitionRequest)` validates legality, then decides:
  * **DEFAULT heap**: `from` = tracked state or `initial_state`; `from == to` →
    `SuppressedSameState` (D3D12 rejects `StateBefore == StateAfter`); else the state is recorded and a
    `Barrier` is returned;
  * **UPLOAD/READBACK heap**: the transition is suppressed (`heapAllowsTransition` is DEFAULT-only,
    `:2064-2066`). A transition that *would* have been emitted increments
    `suppressed_non_default_heap`, emits one `[dx12-gpu] transitionBufferTo SKIP illegal barrier on
    non-DEFAULT heap (… suppressed_total=N) [S3 guard]` line per heap kind (the oracle's one-time file
    sink line, `:2452-2468`), and bumps
    `gpu.barrier.suppressed.non_default_heap`. This is the **S3 benchmark incident guard**: emitting a
    real transition on a staging buffer is an ERROR at `Close` with the debug layer on;
* `finish_list()` returns every tracked resource that is not `COMMON` to `COMMON` (`RENDER_TARGET` and
  `DEPTH_WRITE` do not decay) and clears the map. There is **no public "barrier to COMMON" API**
  (`PORTING-MANIFEST-core.md` §2);
* `uav_barrier(resource)` produces the UAV barrier `pushDescriptors` inserts per UAV binding
  (`:5546-5555`).

`BarrierQueue` holds the planned barriers. The oracle emits one `ResourceBarrier(1, &b)` per transition
and never batches, so "immediate flush" is `push` then `take`; `drain` is available for adjacent
transitions. **Handoff to W2 `cmd`:** `Barrier` is a plan (`kind`, `resource`, `before`, `after`,
`subresource = ALL_SUBRESOURCES`). The command layer owns the open `ID3D12GraphicsCommandList` and builds
`D3D12_RESOURCE_BARRIER`. Two rules it must follow:

1. in `windows` 0.101 `D3D12_RESOURCE_TRANSITION_BARRIER::pResource` is
   `ManuallyDrop<Option<ID3D12Resource>>`; the obvious `ManuallyDrop::new(Some(resource.clone()))` form
   leaks one `AddRef` per barrier if the struct is dropped. Keep one owned reference for the call and
   recover the clone afterwards (or hold the resource alive by other means) — do not leak one reference
   per frame;
2. a failed submit/wait is where `Device::report_device_lost` belongs (`DEVICE.md` §5), not here.

Aliasing barriers are not modelled: the renderer uses committed resources only.

## 9. Ownership and lifetime

* **COM refcounts own everything.** `Texture`, `Buffer`, `DescriptorHeap`, `SamplerHeap` and
  `FrameViewAllocator` own their interfaces; `Drop` releases. Nothing in this layer calls
  `deviceWaitIdle`.
* **Deferred deletion is the W2 lifetime layer's job** (manifest §2 `flushPendingDeletes`). This layer
  provides the rule as a function: `retire_required_fence(open_lists, queue_fence_value)` returns
  `FENCE_BLOCKED_BY_OPEN_LIST` while any list is open (the #921 fix — a destroy during recording must
  wait for every list to be submitted, because the submission fence is unknown), else
  `queue_fence_value + 1` (covers the concurrent submit). A `Buffer`/`Texture` dropped before its
  required fence is reached is a use-after-free on the GPU: the retire queue must outlive it.
* **Slot lifetime:** a descriptor slot is returned to its heap only after the resource is done
  (`CbvSrvUavHeap::release`, `SamplerHeap::release`); the oracle returned slots before the delete
  (`:929-937`) because a slot can be reused as soon as the descriptor is rewritten. Transient RTV/DSV
  slots are reset per list and must not be cached beyond `begin_list`.
* **No CPU handle may outlive a list.** `TextureView::cpu_handle()`/`gpu_handle()` are valid while the
  view's slot is allocated; `FrameViewAllocator` invalidates its handles at `begin_list()`.

## 10. Consumers

| Consumer | Uses |
|---|---|
| W2 `cmd`/`copy` (C5/C6) | `ResourceStateTracker`, `BarrierQueue`, `Texture::initial_state`, `Buffer::initial_state`, `Buffer::map_upload` + `UploadPlan` (FOOTPRINT.md §6), `Buffer::gpu_virtual_address` |
| W2 `frame_views`/`render_pass` (C6) | `FrameViewAllocator::rtv_for`/`dsv_for`, `ClearHint` values, `RtvViewDescription`/`DsvViewDescription` |
| W2 `draw_state` (C9) | `PushRing` + `PushTableLayout::writes` + `DescriptorWriter` (`write_*` / `write_null_*` / `copy_from`), `TextureView::gpu_handle` |
| W2 `pipeline` (C8) | `extra_srv`/`extra_uav` counts feed `PushTableLayout::new`; `DescriptorRange`/`packed` contracts unchanged |
| W2 swapchain/surface (S1/S4) | `Texture` for back buffers (created elsewhere), `Persistent RTV` slots, `TextureUsage::RENDER_TARGET` |
| W3 passes (raster/HUD/blit) | `SrvViewDescription::{for_texture, for_texel_buffer, for_structured_buffer}`, `SamplerDescription`, `UavViewDescription` |
| W4 RT | `SrvViewDescription` for the G-buffer, `ResourceStateTracker` for `UNORDERED_ACCESS`/`SHADER_READ` ping-pong |
| W5 FFX | `Buffer::description().ffx_stride()/ffx_size()` (contracts), `Buffer::gpu_virtual_address`, `Texture::raw` for `ffxApiGetResourceDX12` |

## 11. Deviations from the oracle

| # | Oracle | Rust | Why |
|---|---|---|---|
| 1 | `max(1, mipLevels)`, `max(0, baseMip)`, `clamp(mip, 0, mips-1)` | validated: `MipLevelsExceedDimensions`, `ViewMipRangeOutOfBounds`, `ViewMipOutOfBounds` | the oracle silently created a truncated texture or rendered into mip 0; a caller bug now fails at the call site |
| 2 | unknown texture usage bits ignored silently | logged once with `gpu.texture.unknown_usage_bits` | a new Java flag must not silently change creation (hazard "discarded HRESULT" class) |
| 3 | `createTextureView` warns when `TEXTURE_BINDING` is missing and creates the SRV anyway | no check | D3D12 allows an SRV without that bit; the warning is the Java usage model's, not D3D12's |
| 4 | SRV over an array texture is `Texture2D` (slice 0, no array range) | same | changing it would change shader semantics; a pass that needs a slice must extend `SrvViewDescription` with an explicit array range — tracked in §13 |
| 5 | `MaxAnisotropy` forwarded unchecked | clamped to `1..=16` | D3D12 rejects anything else (`D3D12_REQ_MAXANISOTROPY`) |
| 6 | `Map` failure returns the HRESULT only | same, documented | the resource does not own the device; the caller adds DRED (`DEVICE.md` §5) |
| 7 | double descriptor release undetected | `HeapError::DoubleRelease` | a free list with a duplicate slot aliases two views |
| 8 | mip-slice RTVs for a 3D resource silently become `Texture2D` | `RtvOnVolumeTexture` | never exercised in the oracle; D3D12 has `TEXTURE3D` RTVs but this renderer has no volume render path |
| 9 | `RtvDsvKey` uses `ID3D12Resource*` | `ResourceId` | pointer reuse after a free could return a stale descriptor |
| 10 | one shared frame RTV/DSV heap + global counter | per-context `FrameViewAllocator` | ERROR 538 |
| 11 | `srvCpuHeap` always created | opt-in mirror | `PORTING-MANIFEST-core.md` §6.3; the mirror is 8 MB of unused descriptors when views are written in place |
| 12 | `createTexture` clamps width/height/depth/mips with `std::max(1u, …)` | `TextureDescription::from_java` clamps identically; the typed constructors reject 0 | the JNI boundary must not fail where the C++ build succeeded; Rust callers get the strict path |

## 12. Verification

All commands from `renderer/` with the MSVC environment resolved the way `scripts/build-renderer.ps1`
resolves it (`vcvars64.bat`):

```text
cargo fmt --all                                            # no diff
cargo test --workspace                                     # all pass; GPU/lease-gated tests ignored
cargo clippy --workspace --all-targets -- -D warnings      # clean
cargo check --workspace                                    # clean
cargo build --workspace --release --locked                 # clean
```

`redstone-gpu` test breakdown: **124 passed, 2 ignored**. The 48 new tests are enumerated in the
`RESOURCES` acceptance column of §0 and in each module's `#[cfg(test)] mod tests`:

* `heap::tests::*` (17) — budget/contract sizes, sampler hard cap, heap validation, slot allocation,
  double-release, exhaustion messages, per-context caps, push-ring section rotation, section overflow,
  NULL-tail layout, range↔filler lockstep, layout/slot-space overflow.
* `resource::tests::*` (22) — format ordinals, clear-hint derivation, reverse-Z, texture validation,
  `D3D12_RESOURCE_DESC`, buffer `Height == 1` / 256 B width, heap + initial state, UV map checks,
  upload row pitch, sampler mapping, SRV/UAV/RTV/DSV descriptions, buffer view strides, state bits,
  transition legality/tracking/suppression, end-of-list restore, barrier queue, retire fence.
* `descriptor::tests::*` (9 + 1 ignored) — frame-view identity, per-context independence, list reset,
  per-context caps, heap-slot → table-slot contract mapping, view kinds, error HRESULT propagation,
  **probe usage-vs-map-access gate (usage 42 is MAP_WRITE-only)**, probe pattern check reporting.

No GPU work, no client launch, no Minecraft, no C++/Java edit is involved in any of the above.

### Deferred GPU evidence (lease-gated)

`resource_layer_probe` (the oracle's `runResourceSelfTest`, `dx12_device.cpp:2001-2070`) creates a
texture, a depth texture, a buffer with a **write-only** map round trip and a row-pitch upload, an SRV
view (with the CPU mirror), a sampler, a transient RTV, a DSV and one push-ring reservation, then writes
one `[dx12-gpu] resource probe ok: … gpu_work=0` line. It was **not run** in this task — it needs the
factory GPU lease. The exact command, from the repo root (`cargo test` relinks, so the MSVC environment
must be resolved the way `scripts/build-renderer.ps1` resolves it):

```powershell
python factory/cli.py lease acquire --kind gpu --owner w2-resources --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path
cmd /d /c "call `"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat`" ^
  && cd /d renderer ^
  && cargo test -p redstone-gpu -- --ignored resource_layer_probe_requires_a_lease --nocapture"
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

Expected evidence in `dll-diag.log` (workspace path above):

```text
[dx12-gpu] resource probe ok: tex=dx12-tex#1 64x64 fmt=6 usage=0xc mips=1 layers=1 srv=0 \
  sampler=#0 rtv=0x…/0x… dsv=0x… views(rtv=1,cache_hits=1) ring(section=0 first=0 total=2) \
  buffer(heap=upload size=1024 stride=4) upload(pitch=256 rows=4 bytes=1024) gpu_work=0
```

Probe access/usage rule (a bug found by the first leased run): the probe's buffer is usage **42**
(`VERTEX | COPY | MAP_WRITE`, the oracle's `32 | 8 | 2`) and D3D12 `Map` has no read/write flag — the
gate is the Java usage contract, so a `Read`/`ReadWrite` map against usage 42 is `MissingMapUsage`.
The probe therefore maps **write-only** and reads back through the mapping it already holds, exactly
like the oracle (`:2021-2026`), and `probe_buffer_usage_allows_the_map_access_it_requests` pins the
combination.

With `$env:DX12_DEBUG_LAYER=1` the same run also proves absence of ERROR 538 (no shared frame heap),
ERROR 690 (the push-ring layout writes the NULL tail), WARNING 820/821 (the optimized clear value is
present) and any illegal transition on a staging buffer (`[S3 guard]` line must not appear for the
probe). That validation run is the load-bearing GPU evidence and it is outstanding.

## 13. Deferred work / open questions

| Item | Owner | Would settle it |
|---|---|---|
| GPU probe + validation run (§12) | W2 resource layer | the lease-gated command above, with `DX12_DEBUG_LAYER=1` |
| Deferred-delete queue (`flushPendingDeletes`, #921) | W2 command/lifetime layer | `retire_required_fence` is the rule; the queue needs the command ring's fence values |
| Issuing the actual barriers (`Barrier` → `D3D12_RESOURCE_BARRIER`) | W2 `cmd` | needs an open command list; the `ManuallyDrop` warning is in §8 |
| `pushDescriptors` filler over the real binding table | W2 `draw_state` (C9) | `PushTableLayout::writes()` + `DescriptorWriter` are ready; the binding table is Java data (ABI) |
| SRV array slices (`Texture2DArray` instead of `Texture2D`) | W3/W4 pass owner | a pass that actually samples layer > 0; extending `SrvViewDescription` with a first-array-slice range |
| Removing the CPU mirror (§6.3) | W2 `draw_state` | measure peak live descriptors with views written in place |
| `GetCopyableFootprints` replacing the manual upload pitch | W2 `copy` | needs a device; `UploadRows`/`FOOTPRINT.md` plans stay as the pure oracle |
