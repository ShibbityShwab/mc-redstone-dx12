# CONTRACTS.md — D3D12 hazard types for the Rust port

Status: W1 deliverable for the big-bang Rust rewrite (`docs/PRODUCT.md` §7, §9.7). The
implementation is `renderer/crates/gpu/src/contracts.rs`; the crate is
`#![deny(unsafe_code)]` (W2 device/adapter/fence modules carry localized documented exceptions) and
the contracts module itself is dependency-free (std only). This file is the mapping the
acceptance review reads: **contract → the incident that produced it → the test that keeps it
closed**.

The point of this layer is stated in `docs/PRODUCT.md` §7: Rust does not fix this renderer's
historical bugs by itself, because they were semantic contracts (stride, alignment,
sentinels, offsets, budgets) rather than memory-safety bugs. Each one becomes a type whose
constructor refuses the bad value, or a test that reproduces the incident. Nothing here calls
D3D12 or FFX.

## 0. Summary

| # | Rust contract | Invariant | Historical incident | Acceptance test |
|---|---|---|---|---|
| 1 | `StrideBytes`, `BufferDescription` | buffers are always `Height == 1`; stride and declared size are explicit; FFX size fits `u32` | `ffxApiGetResourceDX12` derived stride 1 from `Height`, NRC records overwrote each other; 10–20 % of words differed between identical dispatches | `ffx_stride_is_explicit_and_never_height_derived`, `buffer_declared_size_excludes_allocation_guard_bytes`, `buffer_rejects_ffx_u32_size_overflow` |
| 2 | `SbtAddress`, `SbtRecordStride`, `ShaderTable`, `ShaderTableLayout` | every table **start** is 64 B aligned; record stride is a positive multiple of 32 B | packed 32 B records put the miss table at `base + 32` → ERROR 1161 on every `DispatchRays` (5,658 / session) | `sbt_layout_pads_table_starts_to_64_with_32_byte_records`, `sbt_misaligned_or_null_table_start_is_rejected` |
| 3 | `SkyDepth` (NRC/composite sky rule) + `surface_class` (RR guide class, opt-in) | reversed-Z sky is `depth <= 3.0e-4`; the **RR guide's** no-surface decision can be the `t10` surface-class mask (opt-in `DX12_RT_SURFACE_CLASS=1`, default OFF; previous-depth fix opt-in `DX12_RT_PREV_DEPTH=1`, default OFF), with `SkyDepth` as the default/fallback | `d > 1e-6` treated 26.4 far-plane sky as geometry; NRC D2b darkened the deep sky 0.7630 → 0.689; the same depth rule also cut every surface beyond 166.7 blocks, removing far direct shadows (docs/PRIOR-ART-RT-2026-12-14.md §5.2); **enabled by default it regressed the all-on static wall parity gate 50.07→47.9 dB / 0.00153→0.00213** (docs/SURFACE-CLASS-2026-12-14.md §0) | `sky_far_epsilon_boundary_is_inclusive`, `measured_264_far_plane_sky_is_sky`, `one_micrometre_epsilon_would_miss_measured_264_sky`, `the_depth_rule_is_a_fallback_not_the_classification`, `the_guide_depth_is_the_view_axis_distance`, `the_guide_depth_policy_is_opt_in_by_default`, `the_legacy_prev_w_contract_reduces_to_the_old_motion_z` |
| 4 | `DescriptorSlot`, `DescriptorRange`, `UavRange`, `PackedDescriptorTable` | a range-relative descriptor index resolves to `table_offset + index`; UAV base follows the SRV count | P2 prepare/resolve wrote UAV views at table offsets 0/1 while the range started at `kGbUavBase`; t0/t1 clobbered, u0/u1 unwritten (radiance `meanRaw=0.0000`, coverage 0.0 %) | `p2_uav_views_written_at_zero_and_one_are_caught`, `packed_table_offsets_match_the_live_pass_shapes` |
| 5 | `ROOT_CONSTANT_DWORD_LIMIT`, `ROOT_SIGNATURE_DWORD_LIMIT`, `RootConstantLayout`, `RootConstantBudget`, `RootConstants<N>`, `root_signature_cost` | a root signature costs at most 64 DWORDs: 1 per 32-bit constant, 1 per descriptor table, 2 per root descriptor | `CreateRootSignature` returned `E_INVALIDARG` (`0x80070057`) with no message when the config exceeded 64 DWORDs | `root_constant_limit_is_64_dwords`, `root_constant_budget_rejects_a_config_over_64`, `root_signature_cost_counts_tables_and_root_descriptors` |
| 6 | `AttachmentSize`, `Viewport`, `ScissorRect`, `PassViewport` | viewport = full attachment; scissor = render area | `GuiItemAtlas.drawToSlot()` used the 48×48 slot as viewport, scaling the icon to 48/512 → 2–3 px (6.5 %) instead of 48 px | `gui_item_atlas_48px_icon_keeps_full_viewport_and_area_scissor`, `render_area_must_be_inside_the_attachment` |

---

## 1. `StrideBytes` / `BufferDescription` — the FFX stride-1 trap

**Incident.** D3D12 mandates `D3D12_RESOURCE_DESC::Height == 1` for buffers. The C++
`createBuffer` sets it explicitly (`native/src/dx12_device.cpp:1744-1754`). AMD's
`ffxApiGetResourceDX12` converts the D3D12 resource to an `FfxApiResource` and fills
`FfxApiResourceDescription::stride` from that same `Height` field
(`native/src/nrc_contract.h:50-53`). The result is always stride **1**. The provider has no
other way to learn the record size. A buffer bound through the raw helper therefore behaves
as a byte array; NRC's 44-byte input record (and 12-byte output record) gets packed on top of
itself. The documented symptom is not an FFX error code: it silently produces garbage,
apparent non-determinism (10–20 % of words differed between two identical dispatches), and
eventually device removal (`native/src/fsr_radiance_cache.h:23-29`;
`nrc_contract.h:62-64`).

**Contract.**
- `StrideBytes` is a `NonZeroU32` newtype: a buffer description cannot exist without an
  explicit stride, and stride 1 is legal only when the caller says so.
- `BufferDescription` has no height field and no height argument. `height()` always returns
  `D3D12_BUFFER_HEIGHT = 1`.
- `BufferDescription::for_buffer(stride, size)` rejects a zero stride, a zero size, a span
  smaller than one record, and a span above `u32::MAX`.
- `BufferDescription::for_records(stride, count)` checks the multiplication and then applies
  the same `u32` bound. This second check is the FFX trap, not a D3D12 limit: D3D12 can
  allocate >4 GiB, but `FfxApiResourceDescription::size` is a `uint32_t`
  (`native/third_party/fsr4/api/include/ffx_api_types.h:179`), and the C++ helper already
  rejected `documentedSize > 0xFFFFFFFF` (`nrc_contract.cpp:64-70`).
- `ffx_size()` is the **declared** span; `allocation_width()` is the 256 B-aligned D3D12
  width. Guard bytes must not enter the provider's capacity computation
  (`nrc_contract.cpp:48-50`).

**Tests.** `ffx_stride_is_explicit_and_never_height_derived` asserts
`desc.ffx_stride() != desc.height()` for a 44-byte record; `buffer_declared_size_excludes_allocation_guard_bytes`
asserts declared 4,400 B / allocation 4,608 B; `buffer_rejects_ffx_u32_size_overflow` uses
44 B × 100 M records (4.4 GB) and expects `FfxSizeOverflow`.

**Enforcement.** Non-zero stride and `Height == 1` are type-level. The size/overflow checks
are runtime because sizes come from Java/config allocations; the `for_*` constructors are the
only public creation path.

---

## 2. `SbtAddress` / `ShaderTable` — 64-byte table starts, 32-byte records

**Incident.** DXR requires each shader-table `StartAddress` to be 64-byte aligned and each
record stride to be a multiple of 32 B. The C++ renderer first packed raygen, miss and
hit-group records back-to-back with 32-byte records. The miss table then started at
`base + 32` (32-byte aligned only), and the debug layer reported

```
DispatchRays: MissShaderTable.StartAddress must be 64-byte aligned
```

once per dispatch, 5,658 times per session. The spec calls this undefined behaviour, so a
driver is allowed to stop delivering the miss path. The fix padded each record to 64 B
(`native/src/dx12_rt_scene.cpp:63-71`); the validation count fell to 1 startup-only
(`AGENTS.md` §7 item 4, `docs/archive/DX12-DEBUG-LAYER-TRIAGE.md` §9).

**Contract.**
- `SbtAddress::try_new(address)` rejects null and any address with `address % 64 != 0`.
- `SbtRecordStride::try_new(bytes)` accepts only positive multiples of 32; 32 B is allowed,
  because only the table start needs 64-byte alignment.
- `ShaderTable::new(start, stride, count)` takes the already-validated start/stride, rejects
  a zero record count, and checks the table span against address-space overflow.
- `ShaderTable::record_address` may return 32-byte-aligned addresses inside a 32-byte-stride
  table; that is legal and tested.
- `ShaderTableLayout::pack` is the supported three-table layout. It derives each next start
  through `ShaderTable::next_table_start`, which rounds up to 64 B, so the historical
  `base + 32` start cannot be expressed by using the builder.

**Tests.** `sbt_layout_pads_table_starts_to_64_with_32_byte_records` builds
raygen(1)/miss(3)/hit-group(1) at `0x1000` with a 32-byte stride and asserts the miss start is
`0x1040`, not `0x1020`; it also asserts that record 1 inside the miss table is `0x1060` (legal
32-byte alignment). `sbt_misaligned_or_null_table_start_is_rejected` covers 0, 8, 32,
`0x1008`, `0x1020` and `0x1060`. `sbt_address_overflow_is_rejected` covers a table at the top
of the address space.

**Enforcement.** The type system forces every table start through `SbtAddress::try_new`
(and the builder); alignment cannot be forgotten between tables. Address overflow is runtime
because the allocator supplies the address.

---

## 3. `SkyDepth` — reversed-Z sky is 0 *or* 26.4's far-plane value

**Incident.** The game renders reversed-Z (`near` → 1, `far` → 0). The sky clear value is 0.
Once, sky depth 0 was converted through the inverse projection as an ordinary point: it
became the far-plane linear depth (1024), which is a valid finite depth *inside* the
denoiser's bounds, so the denoiser emitted 0 and the image was 35 % darker (`AGENTS.md` §6;
`native/src/rt_gbuffer.cpp:271-277`). The established rule is therefore: sky maps to the
`0` linear-depth sentinel, never to a huge finite distance.

**The 26.4 wrinkle.** Not every no-material sky pixel keeps depth exactly 0. Part of the sky
keeps a far-plane reversed-Z depth of roughly `1.44e-4` (measured via debug view 8; lower
values near `5e-5` are quoted in the same comment). A `d > 1e-6` test classifies those pixels
as surfaces; the NRC D2b composite then attenuates the deep-sky band by about 7 % (NRC-off
0.7630 vs NRC-on 0.689). A `1.7e-4` threshold was tried and regressed for the same reason
(some sky/cloud pixels sit above it). The measured working value is `3e-4`; it also classifies
cloud pixels as no-surface and accepts that real geometry beyond ~167 blocks takes the
neutral path, which is beyond the shipped fog/horizon range. Sources:
`native/src/nrc_gi_hlsl.h:223-236`, `native/src/rt_lighting_hlsl.h:71-74`,
`AGENTS.md` §7 item 3.

**Contract.**
- `SkyDepth::SENTINEL = 0.0`; `MEASURED_FAR_SKY = 1.44e-4`; `FAR_EPSILON = 3.0e-4`.
- `SkyDepth::is_sky(depth)` is `depth.is_finite() && (0.0..=FAR_EPSILON).contains(&depth)`.
  The boundary is inclusive; the next representable float above `3e-4` is not sky. Negative
  depths, NaN and infinities are not sky.
- `SkyDepth::is_linear_sky(linear_depth)` is the G-buffer `0` sentinel check; it is separate
  from the reversed-Z depth test so a far-plane depth can never be mistaken for the linear
  sentinel.
- **Deliberate difference from the C++ diagnostic:** `nrc_gi_hlsl.h:236` also accepts
  standard-Z `d >= 0.99999` for one composite early-out. The Rust product is reversed-Z only,
  and a reversed-Z depth of 1.0 is the near plane (real geometry), so `is_sky(1.0)` must be
  false. If a future consumer needs byte-exact oracle parity for that diagnostic branch, add
  a named `is_standard_z_sky` instead of widening `is_sky`.

**Tests.** `sky_clear_value_zero_is_sky`; `measured_264_far_plane_sky_is_sky` (1.44e-4 and
5e-5); `sky_far_epsilon_boundary_is_inclusive` (exactly 3e-4 true, next float up false);
`real_reversed_z_near_depth_is_not_sky` (0.05, 0.5, 0.95, 0.9999, 1.0 false);
`negative_nan_and_infinite_depths_are_not_sky`; `one_micrometre_epsilon_would_miss_measured_264_sky`
documents the exact wrong rule; `gbuffer_linear_sky_is_the_zero_sentinel`.

**Enforcement.** Runtime predicate with constants; no public signature will take a bare
`f32` depth for sky decisions in the port. The measured numbers are named constants, not
inline literals.

---

## 3b. `surface_class` — the RR guide's no-surface decision is geometry, not a depth epsilon

**Incident.** The G-buffer's no-surface rule was `SkyDepth::is_sky(depth)` (`depth <= 3e-4`).
In 26.4's reversed-Z convention `depth = near / z` with `near = 0.05`, so that rule is also a
**distance cutoff**: `z >= 0.05 / 3e-4 = 166.7` blocks. 26.4's far-plane sky band (`~1.44e-4`),
the cloud layer (`~1.57e-4` at 319 blocks) and far terrain all share it. Every texel past the
cutoff got `linearDepth = 0`, neutral guides and `v = 1` from the RR resolve — while the
sun-cone mask still traced rays to 256 blocks and had computed the shadow there. The fix for
the cloud footprint (docs/RR-CLOUD-DENOISE-2026-12-14.md) traded clouds for distant terrain;
docs/PRIOR-ART-RT-2026-12-14.md §5.2/§9.1 calls that out. The depth rule is retained as the
**default** and the fail-open fallback, because enabling the class mask (together with the
previous-depth fix) **regressed the all-on static wall parity gate**: 50.07 dB / 0.001532 →
47.93 and 47.39 dB / 0.002132, twice (docs/SURFACE-CLASS-2026-12-14.md §0; evidence in
`factory/evidence/parity/parity-20261214-163201-06ba`, `-163446-39d1` vs the passing `-163633-8118`).
Both changes are now **opt-in and default OFF**, behind two independent environment switches
read once per session by `GuideDepthPolicy::from_env()`:

* `DX12_RT_SURFACE_CLASS=1` — dispatch the classifier and consume its `t10` class mask.
* `DX12_RT_PREV_DEPTH=1` — previous linear depth from the previous W row `{3,7,11,15}` plus the
  CPU camera delta in `Flags2.yzw`.

With both off (default) no classifier pass is dispatched; `Flags2.x = 0` takes the old
`(depth >= 0) && (depth <= 3e-4)` branch and depth-based neighbour test, and `PrevW` is the
legacy translation column `prevViewProj[12..15]` with `Flags2.yzw = 0` — the shader expression
`dot(PrevW, float4(P - Flags2.yzw, 1))` reduces exactly to the shipped `dot(prev[12..15], (P,1))`.
Provenance: `class=OFF(depth-rule) prev-depth=legacy(prevW+12)` (default) vs
`class=REAL(primary-coverage) … prev-depth=view-wrow` (enabled). The client gate evidence
attributes the regression to the previous-depth/motion-z half (the gated wall ROI is all near
geometry, so its class is unchanged; `motion meanZ` moved from −8.96/−18.73 to 0.000 and the
flat-wall error rose); the isolation matrix is in the doc §0.3.

**Contract.**
- `rt_surface_class.hlsl` (`rt::surface_class::SurfaceClassRuntime`) writes a full-resolution
  `R32F` class map: `0 = none` (sky, cloud, or geometry the RT scene does not hold),
  `1 = opaque`, `2 = water`.
- Its inputs are exactly: the mask depth texture (`t0`), the main TLAS (`t1`, the same
  `AccelScene::active_tlas()` the sun mask traces), the water TLAS (`t2`, when the scene has
  one), and `CameraBlock` (`InvViewProj`, camera position, render size; `b0`).
- `depth > 0` and `depth > SkyDepth::FAR_EPSILON` -> `Opaque` with no ray (identical to the
  old rule). Otherwise one primary ray from the camera to the depth-reconstructed world point:
  water-TLAS hit -> `Water`; main-TLAS hit -> `Opaque`; miss -> `None`. The ray ends at
  `distance + 0.05` blocks, so geometry **behind** the depth sample can never classify it.
- With `DX12_RT_SURFACE_CLASS=1` the G-buffer (`t10`, `Flags2.x`) consumes the class: `None` ->
  sentinel/neutral; `Opaque` -> real guides; `Water` (or the existing frontend water mask) ->
  real guides with the water material class. `Flags2.x == 0` (switch off, or classifier
  skipped/failed) uses `SkyDepth::is_sky` and the provenance line says
  `class=OFF(depth-rule)` or `class=MISSING(depth-fallback)`.
- The classifier's band is an *ambiguity* threshold (which texels get a ray), not a class. It
  can only upgrade the old rule's `None` to `Opaque`; nothing that was a surface becomes
  `None`, so a miss in the RT scene is bounded by the old behaviour.

**Linear depth.** `linearDepth` is the view-axis distance in blocks — `clip.w` of
`CurVP = projection * viewRotation` (JOML column-major, W row `(0,0,-1,0)`, hence
`clip.w = -z_view`). With `DX12_RT_PREV_DEPTH=1`, `PrevW` is the previous frame's W row (floats `3/7/11/15`, **not**
`12..15` — those are the translation column, which is what the C++ oracle's
`prevViewProj + 12` copies and why the measured C++ guide is `near * Pz`). Java writes
`prevViewProj` translation-free, so the previous depth also needs the CPU-cached camera delta
in `Flags2.yzw`: `P_prev = P_cur - (previous - current)`. `linearDepthBounds` stays
`{0.05, 2048}`; the sample's `{0, 1024}` min 0 is not copied (0 is the sentinel). With the
switch off (default) the legacy translation column and zero delta are used.

**Tests.** `surface_class::tests::the_ambiguous_band_is_the_shared_sky_depth_epsilon`,
`the_class_values_round_trip`, `the_constants_block_matches_the_shader_layout`,
`the_hlsl_declares_the_class_values_and_the_ray_contract`;
`gbuffer::tests::the_depth_rule_is_a_fallback_not_the_classification`,
`the_guide_depth_is_the_view_axis_distance`,
`the_constants_block_is_60_dwords_and_fits_the_root_signature_budget`,
`the_hlsl_declares_the_named_tables_and_all_six_outputs`,
`the_hlsl_cbuffer_matches_the_rust_constant_order`,
`the_guide_depth_policy_is_opt_in_by_default`,
`the_legacy_prev_w_contract_reduces_to_the_old_motion_z`.

**Enforcement.** The class set is a Rust enum + HLSL `#define`s pinned by a source test. The
classifier is the only producer of `t10`; the G-buffer's fallback is gated on `Flags2.x` and
reported in provenance. `GuideDepthPolicy::default()` is off/off and `GbufferRuntime::new()`
always starts off/off (the session applies `from_env()` once), so the default cannot regress the
oracle-parity gate; a unit test pins the default and the independent parsing of both switches.

---

## 4. `DescriptorRange` / `UavRange` — the P2 descriptor-table offset bug

**Incident.** The Ray Regeneration G-buffer prepare/resolve pass has one descriptor table with
an SRV range and a UAV range. The UAV range starts at `OffsetInDescriptorsFromTableStart =
kGbUavBase`, i.e. after the SRVs; the C++ root signature is built that way
(`native/src/fsr_ray_regeneration.cpp:1086-1097`, `kGbUavBase = kGbSrvCount` at
`:1061-1062`). The descriptor-writing code initially indexed the UAV views from 0 instead of
from the range start. The two UAV views landed on the `t0`/`t1` SRVs and the shader's `u0`/`u1`
were never written. The prepare wrote its radiance nowhere and the denoiser read a zero
signal: measured `meanRaw=0.0000`, coverage `0.0%` (`AGENTS.md` §7 item 8,
`native/src/fsr_ray_regeneration.cpp:1737-1747`).

The incident summary in `AGENTS.md` quotes `kGbUavBase=5`; the live Ray Regeneration pass uses
`kGbUavBase = kGbSrvCount = 8`, and the G-buffer in `rt_gbuffer.cpp` uses
`kSrvCount = 10` / `kUavBase = 10` (`:89-92`, write at `:732`). The invariant is
**UAV table offset == SRV count**, not a specific number. The regression test covers the
`5+2`, `8+2` and `10+6` shapes.

**Contract.**
- `DescriptorRange` stores `(kind, base_shader_register, table_offset, count)` privately and
  rejects a zero count and `table_offset + count` overflow.
- `DescriptorRange::slot(index)` is the only range-relative → absolute mapping; out-of-range
  indices return `DescriptorIndexOutOfRange` rather than wrapping.
- `DescriptorSlot` has a private field and no `From<u32>`. A view-write API that accepts a
  `DescriptorSlot` cannot be handed a raw local index; the only way to get one is
  `range.slot(...)`.
- `UavRange` fixes the kind and can carry the shader register base independently of the table
  offset; `PackedDescriptorTable::new(srv_count, uav_count)` places UAVs at `srv_count`.
  Both counts must be non-zero; a single-kind table uses `DescriptorRange` directly.

**Tests.** `p2_uav_views_written_at_zero_and_one_are_caught` builds the historical `5 SRV + 2
UAV` table, asserts the UAV slots are 5/6, asserts slots 0/1 are the SRVs, and asserts the two
UAV slots are distinct from the two SRV slots the bug clobbered. It also asserts
`uav_range().slot(2)` is an error. `packed_table_offsets_match_the_live_pass_shapes` covers
5/2, 8/2 and 10/6. `descriptor_table_rejects_zero_counts_and_overflow` covers zero counts and
`u32::MAX` offset overflow. `descriptor_slots_are_table_relative` covers a non-zero range
offset.

**Enforcement.** Compile-time in the sense that the typed API makes a raw index unusable as a
write target; the offsets themselves are runtime values (they come from pass configs), so the
constructor validates and the test reproduces the P2 shape. The D3D12 conversion layer must
use `PackedDescriptorTable`/`DescriptorRange` rather than hand-writing
`OffsetInDescriptorsFromTableStart`.

---

## 5. `ROOT_CONSTANT_DWORD_LIMIT` / `ROOT_SIGNATURE_DWORD_LIMIT` — the 64-DWORD budget

**Incident.** `ID3D12Device::CreateRootSignature` returns `E_INVALIDARG` (`0x80070057`) when
a root signature asks for more than 64 DWORDs. The error carries no message, so the C++
failure presented as an unexplained pipeline-creation failure and had to be bisected
(`AGENTS.md` §6). The compute path already guarded the *constant count*
(`native/src/dx12_device.cpp:4915-4919`), which is only part of the budget: the budget covers
the whole signature — 1 DWORD per 32-bit root constant, 1 per descriptor table, 2 per root
descriptor. The G-buffer and hand denoiser constant blocks are 48 DWORDs each plus one table
(`renderer/docs/PORTING-MANIFEST-rt.md` §3 and §4), so they fit; a 64-constant compute plan
with its merged SRV/UAV table costs 65 and does not.

**Measured.** GPU run `RUN-20261214-141420-d69ea3` proved the boundary on the RX 9070 XT:
`ComputeRootPlan::new(2, 1, 64)` → `CreateRootSignature` → `HRESULT 0x80070057` inside
`pipeline::tests::root_signature_creation_requires_a_lease`. After the fix the probe creates
`consts=63` (63 + table = 64) and the plan rejects 64 + table with
`PipelineError::RootSignatureBudget { dwords: 65, limit: 64 }` before the device call.

**Contract.**
- `ROOT_CONSTANT_DWORD_LIMIT = 64` (constants alone: the usable maximum when the signature
  declares no table and no root descriptors).
- `ROOT_SIGNATURE_DWORD_LIMIT = 64`; `root_signature_cost(constants, tables, root_descriptors)`
  is the one arithmetic both plans use.
- `ComputeRootPlan::new` and `RootSignaturePlan::graphics` reject an over-budget plan with
  `PipelineError::RootSignatureBudget`, which names the cost breakdown and the limit.
- `RootConstantLayout::new(dwords)` rejects `> 64` with the requested count and the limit.
- `RootConstantBudget` is the dynamic-config builder: `reserve(dwords)` accumulates with a
  checked sum and leaves the budget unchanged on rejection; `freeze()` produces the layout.
- `RootConstants<const N: usize>::layout()` contains a compile-time
  `const { assert!(N <= 64, ...) }`, so `RootConstants::<65>::layout()` does not compile.
  This is the preferred form for static blocks.

**Tests.** `root_constant_limit_is_64_dwords` (64 ok, 65 rejected);
`root_constant_budget_rejects_a_config_over_64` (32 + 16 = 48, `reserve(17)` → error at 65,
the failed reservation does not consume, then 16 more reaches exactly 64 and one more fails);
`static_root_constant_counts_are_compile_time_checked` (0, 48, 64 compile and report their
count); `root_signature_cost_counts_tables_and_root_descriptors` and
`compute_plan_budget_is_64_dwords_and_binding_count_is_capped` (64 constants + a table is 65
and rejected; 63 + table is 64 and accepted).

**Could not be compile-time.** A dynamic count (from a Java record, config, or shader
reflection) cannot be a const generic, so the builder is runtime. The static form is
compile-time; the dynamic form is the tested runtime equivalent. A compile-fail test for
`RootConstants::<65>` would require a dev-dependency such as `trybuild`, which the
no-new-dependencies constraint rules out; the `const` assert is visible in the source and the
runtime test covers the same boundary.

---

## 6. Viewport vs scissor — the GuiItemAtlas 48×48 item icon

**Incident.** 26.4 render-pass semantics (and both the OpenGL and Vulkan backends) are
viewport = **full attachment**, scissor = `descriptor.renderArea()` as a clip rectangle. The
DX12 Java adapter initially passed the render area as both, so any sub-rectangle pass scaled
its geometry by `area / attachment`. Exactly one pass in the client does this:
`GuiItemAtlas.drawToSlot()` renders into a single `16 * guiScale` slot of the UI item atlas,
with a projection spanning the whole atlas and a translated pose. At `guiScale=4` with a
512×512 atlas, the 64 px slot was drawn at `64/512 = 1/8` scale and then stretched by the
hotbar blit; the measured result was a 2–3 px speck (6.5 % of the expected icon) instead of
48×48 px (`AGENTS.md` §7 item 2). The fix passes the full attachment to
`dx12BeginRenderPass` and applies the render area as the scissor
(`java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12CommandEncoderBackend.java:275-336`).

**Contract.**
- `AttachmentSize` rejects zero dimensions.
- `ScissorRect` rejects zero dimensions and `x + width` / `y + height` overflow.
- `PassViewport::for_attachment(attachment, render_area)` always builds a viewport of
  `(0, 0, attachment.width, attachment.height)`. There is no API on `PassViewport` that
  accepts a custom viewport, so a sub-rect pass cannot set one.
- The scissor is the render area when supplied and must be fully contained in the
  attachment; `None` means the full attachment.
- `covers_attachment` exposes the invariant for a debug assertion at the D3D12 call site.

**Test.** `gui_item_atlas_48px_icon_keeps_full_viewport_and_area_scissor` uses a 512×512 atlas
and a 48×48 render area (`16 * guiScale`, `guiScale=3`), asserts the viewport is 512×512 and
the scissor is 48×48, and computes the buggy size (`48 * 48/512 = 4.5 px`) to keep the
6.5 %-speck failure mode documented. `full_attachment_area_and_default_scissor_agree` checks
the `None` and full-area paths agree; `render_area_must_be_inside_the_attachment` and
`zero_sized_attachment_and_render_area_are_rejected` cover the error paths.

**Enforcement.** The absence of a sub-viewport constructor is compile-time. The render-area
containment is runtime (the area is data); the constructor returns an error instead of
silently clipping.

---

## 7. What this layer does *not* make compile-time

| Guarantee | Why runtime | Runtime evidence instead |
|---|---|---|
| A real GPU address is 64-byte aligned | Addresses come from the allocator, not the type system | `SbtAddress::try_new` + `ShaderTableLayout::pack` + the two SBT tests |
| A buffer's declared size fits FFX's `u32 size` | Sizes come from Java/config allocations | `BufferDescription::for_*` + three buffer tests |
| Descriptor table offsets match the root signature | Counts/order are pass configuration | `PackedDescriptorTable` constructor + the P2 test and the live-shape test |
| A root-constant config fits 64 DWORDs | Dynamic configs cannot be const generics | `RootConstantBudget` + the 48→65 test; static `N` is a compile-time assert |
| A render area is inside the attachment | Render areas are data from the client | `PassViewport::for_attachment` + the outside-area test |

What is compile-time today: `Height == 1` (no field), non-zero stride (`NonZeroU32`),
validated table starts/record strides (parameter types), private `DescriptorSlot` (no raw
index), and `RootConstants<N>` (const assert). That is the honest split; the runtime tests
are the safety net for the rest.

## 8. Verification

Run from `renderer/` (or pass `--manifest-path renderer/Cargo.toml` from the repo root):

```powershell
cargo test -p redstone-gpu
# 34 passed; 0 failed (contracts::tests::*, plus 0 doc-tests)

cargo check --workspace --manifest-path Cargo.toml
# Finished dev profile

cargo clippy -p redstone-gpu --all-targets -- -D warnings
# Finished dev profile, no warnings

cargo fmt -p redstone-gpu -- --check
# no diff
```

No D3D12 calls, no FFX calls, no GPU/client build is involved; these are pure unit tests.

## 9. Consumer map (W2/W4/W5)

| Future module | Uses |
|---|---|
| `redstone-gpu::resource` | `BufferDescription` for every `CreateCommittedResource`; `allocation_width()` for `Width`, `height()` for `Height`, `ffx_stride()`/`ffx_size()` at the FFX binding boundary |
| `redstone-gpu::pipeline` / `::descriptor_ring` | `DescriptorRange`, `UavRange`, `PackedDescriptorTable`; the table filler writes only `DescriptorSlot`s |
| `redstone-gpu::draw_state` / compute pipelines | `RootConstants<N>` for static blocks, `RootConstantBudget` for dynamic ones |
| `redstone-rt::rtpso` | `ShaderTableLayout::pack`; the D3D12 dispatch reads each `ShaderTable::start()`/`size_in_bytes()` |
| `redstone-rt::gbuffer`, `redstone-ffx` | `SkyDepth::is_sky` for the reversed-Z depth test, `SkyDepth::is_linear_sky` for the G-buffer sentinel |
| `redstone-passes::hud` | `PassViewport::for_attachment` at `BeginRenderPass`/`OMSetScissorRect` |
