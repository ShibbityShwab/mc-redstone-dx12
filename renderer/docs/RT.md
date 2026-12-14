# RT.md — W4 ray tracing: DXR smoke (W4.0), scene/accel (W4.1), authored mask (W4.2/W4.3)

Status: **W4.0–W4.10 deliverables (G-buffer, hand denoiser, LabPBR materials/glass and block lights; sections 17–18).** Implementation:
`renderer/crates/rt/src/{dxr,scene,accel,rtpso,sun_mask,radiance,reflections,stats,gbuffer,hand_denoise,materials,lights}/**`,
`renderer/crates/shaders/**` (the catalog + build-time DXC + `FrameUniforms`),
`renderer/crates/gpu/src/{resource,descriptor,cmd}.rs` (the W2 AS support), wired to the ABI by
`renderer/crates/native/src/{bridge,state}.rs` and `renderer/crates/native/src/exports/w4.rs`.
Contract sources: `PORTING-MANIFEST-rt.md` §0–§2/§2C/§2D/§6, the frozen oracle
`native/src/dx12_raytracing.cpp` (tag `cpp-reference-2026-12-13`) and `native/src/dx12_rt_scene.cpp`
(section decode, BLAS/TLAS/SBT/dispatch/readback), plus the W2 layers in `DEVICE.md`, `COMMAND.md`,
`CONTRACTS.md` and `RESOURCES.md`.

The crate now executes eight real hardware paths:

* **W4.0 DXR smoke** (`dx12RunDxrSmokeTest`): runtime DXC compile → BLAS → TLAS → RTPSO → SBT →
  `DispatchRays` → queue-fence wait → readback classified against an analytic model (§2–§7).
* **W4.1 RT scene**: the Java chunk uploads (`dx12RtUpdateSection`/`RemoveSection`/`ClearScene`)
  are decoded into BLAS geometry, and `dx12RtBuildScene` records up to 24 BLAS builds plus a
  4-slot-rotating TLAS (+ a separate water TLAS) on the caller's open list, with the oracle's
  retire tickets and evidence lines (§8).
* **W4.2 RTPSO catalog**: the RT libraries are compiled at build time by DXC, one artifact per
  define set (`redstone-shaders::artifacts`), with the runtime DXC loader as the diagnostic
  fallback; the mask pipeline's root signature/RTPSO/SBT/heap are `rt::rtpso` (§10).
* **W4.3 authored sun-cone mask**: `dx12RtEnsurePipeline` → `dx12RtDispatch` records the real
  `rt_sun_cone_shadow.hlsl` over the scene's active TLAS with the 336-byte `ShaderPackUniforms`
  prefix, writes RGBA16F `.r/.g/.b`, and `dx12RtMaskStats` returns the oracle's five-band summary
  plus PGM dumps (§11).
* **W4.4 RTGI radiance**: `dx12RtDispatchRadiance` records `rt_lighting.hlsl` over the main TLAS
  with the two RGBA16F targets (`u0` shadowed, `u1` unshadowed reference) and the W4.10 block-light
  data; `dx12RtRadianceStats` returns the 5-band summary (§12).
* **W4.5 water reflections**: `dx12RtDispatchReflections` traces the **water TLAS** first and then
  the main TLAS for the reflection, sampling the `SceneColor` copy at `t3` exactly as the HLSL
  declares it; `dx12RtReflectionStats` shares the 5-band reader (§13).
* **W4.7 shared G-buffer**: `dx12RtGbufferConfigure/Frame/Status` record the authored
  `rt_gbuffer.hlsl` over colour + visibility + the water mask + the depth the mask dispatch
  received, keep three complete guide rings, and return a one-shot `gbuffer guides …` readback
  (§17.2).
* **W4.8 hand denoiser**: `dx12RtHandDenoiseConfigure/Dispatch/Status` record the two authored
  compute passes (spatial cross-bilateral → UAV barrier → temporal reprojection) onto the
  caller's R16F target with history parity/reset (§17.3).
* **W4.10 LabPBR + lights**: the material table/grids/hashes/flags classify translucent glass and
  replace the guide albedo estimate at `t5..t9`; the 256-light store builds the camera-centred 16³
  candidate grid the radiance pass uploads per ring set (§18).

No Minecraft client is involved: every GPU result in this document is an offscreen `cargo test`
probe under a factory GPU lease.

## 1. Scope of this milestone

**Real (shipped in this task):**

| Piece | Where | Notes |
|---|---|---|
| Runtime DXC discovery + `lib_6_3` compile | `dxr::dxc` | `LoadLibraryExW` + `GetProcAddress("DxcCreateInstance")`; **no** link-time `dxcompiler.dll` import, clear failure if absent |
| BLAS (one quad = 2 triangles) | `dxr::gpu` | AS resource created in `RAYTRACING_ACCELERATION_STRUCTURE` state (§4.1), upload-heap vertices, `PREFER_FAST_TRACE` |
| TLAS (one instance) | `dxr::gpu` | identity 3x4 transform, `InstanceID=0`, mask 0xFF, `TRIANGLE_CULL_DISABLE` |
| RTPSO | `dxr::gpu::create_state_object` | DXIL library + `HitGroup` + shader/pipeline config + global root signature + export association |
| SBT | `dxr::rtpso::SbtPlan` | **64-byte** record stride: starts at +0 / +64 / +128; W2 `ShaderTableLayout` validates the 64-byte start rule (hazard 1161) |
| `DispatchRays` | `dxr::gpu` | via `ForeignDispatch`, 64×64×1 |
| Readback | `dxr::gpu` | `copy_buffer_to_buffer` into a READBACK buffer, fence wait, map, classify |
| `DXR smoke:` line | `dxr::DxrSmokeReport::line` | returned by the export and written to `dll-diag.log` |
| CPU contract tests | `dxr::{mod,rtpso,dxc,gpu}` | SBT/descriptor layout, ray/pixel model, DXC search and failure text, instance bitfields, byte images |
| GPU probe | `renderer/crates/rt/tests/dxr_smoke_gpu.rs` | leased device + `DX12_DEBUG_LAYER=1` + `DX12_DRED=1`, asserts the known result, a clean validation window and no DRED breadcrumbs |

**Real (W4.1 deliverable):**

| Piece | Where | Notes |
|---|---|---|
| W2 AS resources | `gpu::resource` | `BufferUsage::RAYTRACING_ACCELERATION` bit (Rust-only): DEFAULT heap, `ALLOW_UNORDERED_ACCESS`, **creation-time** AS state (D3D12 forbids a transition into it), 4D `Buffer::initial_state()` |
| W2 AS descriptor | `gpu::descriptor` | `DescriptorWriter::write_acceleration_structure_srv` + `acceleration_structure_srv_desc` (TLAS SRV: `Format=UNKNOWN`, AS dimension, address in the view) |
| W2 AS-aware tracker | `gpu::cmd` / `resource` | `ResourceState::RAYTRACING_ACCELERATION_STRUCTURE` is sticky (no decay), transitions *into* it are a typed `TransitionError`, transitions *out* are legal |
| Section upload + decode | `rt::scene` | `dx12RtUpdateSection` contract: 32 B packed face records, Java's over-count ignored, palette splice for TRANSLUCENT, captured-fixture tests, first-geometry + OLD-float3 evidence |
| BLAS / TLAS builder | `rt::accel` | one BLAS per `(node,layer)`, ≤24/frame, 4-slot TLAS rotation, separate water TLAS excluded from the main one, retire tickets (8 frames + fence + newer TLAS serial), `tlasFail` |
| ABI exports | `native::{bridge,state}` + `exports/w4.rs` | `dx12RtUpdateSection`, `dx12RtRemoveSection`, `dx12RtClearScene`, `dx12RtBuildScene`, `dx12RtStats` (199 exports kept) |
| Sun-mask dispatch probe | `rt::sun_mask` | synthetic kernel (root constants + TLAS SRV + R32F UAV), RTPSO/SBT/DispatchRays/readback; analytic 2048/2048 split |
| GPU probes | `rt/tests/{rt_scene_gpu,sun_mask_gpu}.rs`, `gpu` AS probe | leased device, debug layer + DRED, exact evidence-line assertions |

**Real (W4.2/W4.3 deliverable):**

| Piece | Where | Notes |
|---|---|---|
| Build-time shader catalog | `shaders/build.rs`, `artifacts.rs` | `dxc.exe -T lib_6_3 -O3 -HV 2018`, one artifact per define set, `include_bytes!` table with the compiler version; missing DXC → empty table + runtime fallback |
| Define-set key | `shaders::SunConeDefines` | `(samples 1..=8, angle ten-thousandths, static pattern)`; the build ships `(4, 0.2670°, dynamic)`; any other value compiles at runtime with the same `-D` set |
| Shared uniform contract | `shaders::uniforms::FrameUniforms` | 512-byte `ShaderPackUniforms`, 336-byte mask prefix, `UNIFORM_FRAMES=3`/`UNIFORM_SLOT_BYTES=1024`; size/offset tests |
| Mask RTPSO | `rt::rtpso` | oracle's 4-parameter global root signature (`b0` CBV, `t0`/`t1`/`u0` tables), DXIL library + `HitGroup`, payload 4 B, attrs 8 B, 64-byte SBT, 3×3 descriptor ring, 8-deep retire ring |
| Authored dispatch | `rt::sun_mask::dispatch` | real `rt_sun_cone_shadow.hlsl` over `AccelScene::active_tlas()`, RGBA16F `.r/.g/.b`, depth `t0` + uniforms `b0`, evidence lines |
| Mask stats | `rt::sun_mask::mask_stats` | blocking `deviceWaitIdle` + raw `CopyTextureRegion` readback, five-band summary, `r/g/b/a` bands, two PGM dumps |
| ABI exports | `native::{bridge,state}` + `exports/w4.rs` | `dx12RtEnsurePipeline`, `dx12RtDispatch`, `dx12RtMaskStats`, `dx12RtSetSunCone`, `dx12RtSetBuiltinMode` (199 exports kept) |
| GPU probes | `rt/tests/sun_mask_gpu.rs`, `native` mask probe | authored pass with a synthetic scene: CPU ray model, hard/wide sun A/B, build-time vs runtime provenance, `ok #600`, stats + PGM, clean validation/DRED |

**Real (W4.4/W4.5 deliverable):**

| Piece | Where | Notes |
|---|---|---|
| Radiance artifacts | `shaders/build.rs` | `rt_lighting.hlsl` baked for `(spp=4, angle=0.2670°, dynamic)` **plus** `RT_LIGHT_MAX=8`/`RT_SKY_DEPTH_EPS=3e-4`; runtime fallback passes the same set |
| Radiance pipeline | `rt::rtpso::RadiancePipeline` | oracle's 5 root parameters (`b0`, `t0`, `t1`, `u0,u1`, `t2,t3`), payload 4 B, 6 descriptors × 3 ring sets, zeroed light data/grid buffers (400 KiB) so the shader's unconditional grid read is safe |
| Radiance dispatch | `rt::radiance` | main TLAS, depth `t0`, `u0/u1` targets, sky guard ported from the HLSL (3e-4, both targets zero for sky), `[rt-lighting]` first/600 evidence, skip cadence |
| Reflection artifacts | `shaders/build.rs` | `rt_reflections.hlsl` baked define-free |
| Reflection pipeline | `rt::rtpso::ReflectionPipeline` | oracle's 5 root parameters (`b0`, `t0`, `t1`, `t2,t3`, `u0`), payload 8 B, 5 descriptors × 3 ring sets |
| Reflection dispatch | `rt::reflections` | primary ray against `active_water_tlas()`, reflection against `active_tlas()`, `SceneColor` at `t3` (ported from the HLSL, not the C++ comment), `[rt-reflection]` evidence, typed `NoWaterTlas` |
| Shared stats | `rt::stats` | `read_rows` (raw 256-byte-pitch row copy + half decode) and `band_stats` (5 rows at 10/30/50/70/90%) used by both new exports; mask stats reuses `read_rows` |
| ABI exports | `native::{bridge,state}` + `exports/w4.rs` | `dx12RtDispatchRadiance`, `dx12RtRadianceStats`, `dx12RtDispatchReflections`, `dx12RtReflectionStats`, `dx12RtxLightingConfigure` (199 exports kept) |
| GPU probe | `rt/tests/radiance_gpu.rs` | one synthetic scene for both passes: CPU shadow model for radiance (reference ≥ radiance per pixel), water coverage + scene-colour hue for reflections, `NoWaterTlas` rejection, validation/DRED |

**Real (W4.10 deliverable):**

| Piece | Where | Notes |
|---|---|---|
| Material store | `rt::materials` | block table (`blockId, rgb, flags`), per-node 16³ grids, 2048-slot table hash, 4096-slot section hash, flat grids, flags; the oracle's `jni_bridge_p5.cpp` layouts |
| Scene glue | `rt::scene`/`rt::accel` | `set_materials`/`set_material_grid` rebroadcast into the G-buffer view and reclassify the glass set on **either** arrival order; `material_at`/`material_albedo_at`/counts |
| Glass classification | `rt::scene` | translucent quad → base cell → glass id set → world-space triangle stream in `GlassSet::replace_section`; `dx12RtGlassMask` non-empty |
| G-buffer LabPBR | `rt::gbuffer`/`rt_gbuffer.hlsl` | `t5..t9` structured buffers replace the 1×1 dummies; `t10` is the (opt-in) surface-class mask; 60-DWORD constants (52 + `PrevW` + `Flags2`), word 51 `rtComposite`; per-pixel albedo override from the table; `DX12_RT_COMPOSITE=1` gates AMD material id/3 + foliage class (default raw water id 2.0) |
| Surface-class mask (opt-in) | `rt::surface_class`/`rt_surface_class.hlsl` | **default OFF** (`DX12_RT_SURFACE_CLASS=1`; `DX12_RT_PREV_DEPTH=1` for the W-row previous depth). Rust-owned `lib_6_3` RTPSO (`b0`/`t0`/`t1`/`t2`/`u0`, 4 descriptors × 3 ring sets), one primary-coverage ray per ambiguous (`depth <= 3e-4`) texel against the main and water TLAS; `0 = none`, `1 = opaque`, `2 = water`; dispatched inside `dx12RtGbufferFrame` only when enabled. Default off: an early enabled run reported a wall-gate failure, but the saved captures show its paired C++ frame was an outlier (`SURFACE-CLASS-2026-12-14.md` §0.4); unproven pending a clean run |
| RT-composite opt-in | Java `RtOptions`/`Dx12RtShadowDriver`, `rt::gbuffer`/`rt_gbuffer.hlsl`, `redstone-ffx::rayregen` + `rr_gbuffer_prepare/resolve.hlsl` | **default OFF** (`DX12_RT_COMPOSITE=1`): composite inputs Load at the exact pixel + 1:1 size guard (Java, shared with C++); LabPBR foliage flag bit 3; G-buffer material id/3; unmodulated DIRECT_DIFFUSE prepare/resolve (`gPad.x`). Default-off keeps the shipped sampled composite, raw water id 2.0 and albedo-modulated RR signal. Evidence/recipe: `docs/RT-COMPOSITE-2026-12-14.md` |
| Block lights | `rt::lights`/`rt::rtpso::RadiancePipeline` | 256-light store, camera-centred 16³ candidate grid (cap 24), per-ring-set `LightData`/`LightGrid` UPLOAD buffers, `PassParams.w` from `dx12RtxLightsCount` |
| ABI exports | `native::{bridge,state}` + `exports/w4.rs` | `dx12RtxMaterialsSet/Count`, `dx12RtSectionMaterials`, `dx12RtMaterialSections/At`, `dx12RtxMaterialAlbedoAt`, `dx12RtxLightsConfigure/Set/Count` (199 exports kept) |
| Probes | `rt/tests/gbuffer_gpu.rs` (2), `rt/tests/radiance_gpu.rs` (lights block), `redstone-native` ABI test | material albedo override, glass triangles/coverage, 4-light radiance lift, clean validation/DRED |

**Deferred (in manifest order):**

* **W4.11 remaining RT ABI wrappers** — `dx12RtDenoise*` (FSR Ray Regeneration, W5) and the
  offline `dx12RtHandDenoiseMeasure` stay stubs; the W4.8 GPU probe is the measurement.
* **W4.7 motion guide / W4.8 MV input** — the Java ABI passes no motion-vector texture, so the
  G-buffer's `u4` is zero and the hand denoiser derives its own camera-only motion from raw depth
  (§17.4).
* **Client RT measurement** — the GPU probes are 64×64/128×128 synthetic scenes; the harness
  gates (`meanRaw=0.699/0.716 coverage=50.6%/52.2%`, reflection coverage at 857×482) need a
  client run, which W4.9/`dx12host` will carry (§18.4 plan).
* **W4.9 `dx12host` measure harness** — the probes live in crate integration tests because
  `renderer/tools/dx12host` was outside the write scope; a `--rt-scene-smoke` subcommand is a
  two-line call to `redstone_rt::accel` + `sun_mask`.
* **FSR Ray Regeneration (`rt_denoise`)** — W5; the W4.8 hand denoiser is now live ahead of it.

The rest of `dx12RunDxrSmokeTest`'s shape is the oracle's: the export is called from
`Dx12Device`'s constructor after `dx12CreateDevice`, returns a bare string, and Java only logs it
(`Dx12Device.java:157`). A missing device/DXR tier/DXC returns a `DXR smoke: FAIL …` line rather
than throwing — throwing would abort device creation.

## 2. The path, step by step

`redstone_rt::dxr::run_smoke(&Device)`:

1. **DXR gate.** `caps.device5 && caps.raytracing_tier >= 10 && device.device5().is_some()`;
   otherwise `DxrError::Unavailable` (the oracle's `skipped (no ID3D12Device5 / raytracing tier 0)`).
2. **DXC.** `DxcRuntime::discover()` (§5), then `compile(SMOKE_HLSL, "lib_6_3")` with
   `-T lib_6_3 -O3 -HV 2018`. The output must start with `DXBC`; otherwise the run fails.
3. **Resources** (`dxr::gpu::execute`):
   * vertex UPLOAD buffer, 6 × 12 B `float3` (two triangles),
   * instance UPLOAD buffer, one 64 B `D3D12_RAYTRACING_INSTANCE_DESC`,
   * BLAS + TLAS AS resources (§4.1),
   * one scratch DEFAULT buffer sized `max(blasScratch, tlasScratch)` (the builds are serialized by
     UAV barriers, so sharing is legal),
   * output UAV buffer `64×64 u32` (`ALLOW_UNORDERED_ACCESS`), READBACK buffer of the same size,
   * SBT UPLOAD buffer, 3 × 64 B.
4. **Root signature + heap.** `RootSignature::create_compute(ComputeRootPlan::new(1, 1, 0))` and a
   private 2-slot shader-visible CBV/SRV/UAV heap: slot 0 = TLAS SRV, slot 1 = output UAV.
5. **RTPSO.** `CreateStateObject` with six subobjects (DXIL library, hit group, shader config,
   pipeline config, global root signature, subobject-to-exports association) — same order and
   payload/attribute sizes as the oracle (§4.2).
6. **SBT.** `SbtPlan::build(upload_va, [raygen, miss, hitgroup])` validates the 64-byte start rule
   and writes the three padded records.
7. **Record.** `CommandContext::begin` → output `COMMON→UNORDERED_ACCESS` (W2 tracker) →
   `ForeignDispatch` block { BLAS build, UAV barrier, TLAS build, UAV barrier, descriptor heap +
   root signature + table + `SetPipelineState1`, `DispatchRays` } → `copy_buffer_to_buffer` →
   `submit` → `wait_for_fence`.
8. **Readback.** Map the READBACK buffer, decode little-endian `u32`s, classify against the
   analytic model (§3), emit `DXR smoke: …`.

## 3. The scene and its exact known result

One quad in the plane `z = 0`:

```text
triangles:  (-16, 0, 0) (16, 0, 0) (16, -16, 0)
            (-16, 0, 0) (16, -16, 0) (-16, -16, 0)
rays:       origin (0, 0, -1), direction (ndc.x, ndc.y, 1), TMax 1000
hit point:  (ndc.x, ndc.y, 0) at t = 1
ndc:        x = (px + 0.5) / 64 * 2 - 1     y = 1 - (py + 0.5) / 64 * 2
```

`ndc.y` never crosses 0 at a pixel centre, and the nearest silhouette is `1/64` away, so the split
is exact rather than statistical:

* rows 0..=31 (`ndc.y > 0`) → **2048 misses**,
* rows 32..=63 (`ndc.y < 0`) → **2048 hits**.

Output word contract (`dxr::{encode_result, decode_result}`): `code | ((instance & 0xFF) << 8)`,
code 1 = `ClosestHit`, 2 = `Miss`, 0 = `TraceRay` never returned. A hit reports
`InstanceIndex() == 0`. `dxr::expected_counts()` and `dxr::ray_hits_scene()` are the CPU oracle for
the GPU result; the shader recomputes `ndc` in the same expression order (a CPU test pins the two
source constants).

Probes (fixed pixel list in `dxr::PROBE_PIXELS`): `(0,0)=miss`, `(32,32)=hit`, `(63,0)=miss`,
`(63,63)=hit` — a swapped dispatch order shows up as a probe mismatch.

## 4. Contracts

### 4.1 Acceleration-structure resources

D3D12 accepts `D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE` **only as a creation-time
state**; a barrier *into* it is invalid. This milestone's own first run proved it on the real
driver before the fix:

```text
[val] sev=ERROR id=526 count=2 desc=ID3D12CommandList::ResourceBarrier: Resources cannot be
      transitioned into state D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE.
[val] sev=ERROR id=547 count=1 desc=ID3D12GraphicsCommandList::*: This API cannot be called on a
      closed command list.                       # Close() returned E_INVALIDARG (0x80070057)
```

`redstone_gpu::Buffer` always starts in `COMMON`, so `dxr::gpu::AccelerationStructure` creates the
BLAS/TLAS itself: DEFAULT heap, `Height = 1`, explicit `Width` (prebuild
`ResultDataMaxSizeInBytes`), `ALLOW_UNORDERED_ACCESS`, initial state
`RAYTRACING_ACCELERATION_STRUCTURE`. Scratch stays a W2 `Buffer` in `COMMON` (the oracle's
WARNING-1328 fix, `dx12_rt_scene.cpp:1430-1437`).

### 4.2 RTPSO

| Subobject | Value |
|---|---|
| `DXIL_LIBRARY` | the compiled bytes, exports `RayGen`, `ClosestHit`, `Miss` |
| `HIT_GROUP` | `HitGroup`, triangles, closest-hit `ClosestHit`, no any-hit/intersection |
| `RAYTRACING_SHADER_CONFIG` | payload **8 B** (`{uint code; uint instance;}`), attributes **8 B** |
| `RAYTRACING_PIPELINE_CONFIG` | `MaxTraceRecursionDepth = 1` |
| `GLOBAL_ROOT_SIGNATURE` | the signature built from `ComputeRootPlan::new(1, 1, 0)` |
| `SUBOBJECT_TO_EXPORTS_ASSOCIATION` | shader config → `RayGen`, `ClosestHit`, `Miss`, `HitGroup` |

### 4.3 Root signature and descriptor table

`RootSignature::create_compute(device, ComputeRootPlan::new(1, 1, 0))` serialises a
`D3D12_ROOT_SIGNATURE_FLAG_NONE` signature with **one** root parameter: a descriptor table holding
an SRV range (`t0`, 1 descriptor, table offset 0) and a UAV range (`u0`, 1 descriptor, table offset
1). The oracle used two tables; DXR imposes no such split, and one table means one
`SetComputeRootDescriptorTable` cannot be half-applied.

Heap slots (constants in `dxr::rtpso`): `HEAP_SLOT_TLAS = 0`, `HEAP_SLOT_OUTPUT = 1`,
`HEAP_SLOTS = 2`. The table is bound at slot 0's GPU handle, so `t0` resolves to slot 0 and `u0` to
slot 1. The heap is private to the smoke: it never touches the session's `srv_heap`/`draw_heap`.

### 4.4 Shader-binding table

The 64-byte start rule (`AGENTS.md` §6, hazard 1161) is enforced by W2's
`ShaderTableLayout::pack` + `SbtAddress::try_new`: every table start must be 64-byte aligned, the
record stride a multiple of 32 B. The smoke uses a 64 B stride, which makes the spans
`raygen [0,64)`, `miss [64,128)`, `hit [128,192)`. The upload image is zero-padded with the 32-byte
`D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES` identifier at the head of each record. A misaligned base is
a typed `ContractError::MisalignedSbtAddress` before any dispatch, and `DISPATCH_RAYS_DESC`
`StartAddress`es are taken from the validated layout (never from arithmetic at the call site).

### 4.5 Ownership / state-cache rules

* The smoke owns its `CommandContext` (own `CommandSync`), descriptor heap, RTPSO and buffers; the
  session device is only borrowed.
* AS builds, `SetPipelineState1` and `DispatchRays` are DXR-only recordings: they run inside the W2
  `ForeignDispatch` guard, which is the only public accessor for the open list and which
  invalidates the draw-state fast path on drop (the `rebindOwnDrawState` contract, I4).
* Output-buffer transitions and the readback copy stay on `CommandContext`, so the state tracker
  emits the end-of-list `COMMON` restore exactly once. The AS resources are never registered with
  the tracker (their only legal state is the creation state).
* A failure after `submit` tears the context down (`CommandContext::destroy` waits the last ticket)
  before returning, so no buffer can be released with work in flight.

## 5. DXC discovery and compile

`dxr::dxc::DxcRuntime::discover()` resolves `dxcompiler.dll` and loads it with
`LoadLibraryExW(..., LOAD_WITH_ALTERED_SEARCH_PATH)` (so a sibling `dxil.dll` is found), then calls
`GetProcAddress("DxcCreateInstance")`. The `windows` crate's DXC interfaces (`IDxcCompiler3`,
`IDxcUtils`, `IDxcResult`, `DxcBuffer`, the CLSIDs) are used only through their vtables — the
`link!("dxcompiler.dll")` `DxcCreateInstance` function is **never referenced**, so `dx12_mc.dll`
keeps no load-time dependency on DXC.

Search order (first loadable wins; every candidate is recorded in the failure message):

1. `DX12_DXC_DIR` — a directory containing `dxcompiler.dll`, or the DLL path itself,
2. the directory of the loading module (`dx12_mc.dll`, or the test binary),
3. the system search path (`LoadLibraryW("dxcompiler.dll")`),
4. `%ProgramFiles(x86)%\Windows Kits\10\bin\<highest>\x64\dxcompiler.dll`, then
   `%ProgramFiles%\...`,
5. `<workspace>\tools\dxc\bin\x64\dxcompiler.dll` (the oracle's workspace package).

There is **no embedded-DXIL fallback**: the oracle's mask fallback existed to keep a shipped feature
alive; the smoke test's job is to prove the authored path runs. A missing DLL returns

```text
DXR smoke: FAIL dxcompiler.dll not found: no candidate could be loaded. Searched: …
Set DX12_DXC_DIR to the directory that contains dxcompiler.dll (or to the DLL itself).
```

Compile flags: `-T lib_6_3 -O3 -HV 2018` (the oracle's set). Any non-`S_OK` status is
`DxcError::CompileFailed` with DXC's error text (truncated to 900 characters), and an output without
the `DXBC` magic is `NotDxilContainer`. The runtime is version-probed through `IDxcVersionInfo`
(evidence only).

`dxc.exe` is not spawned: it is the CLI around the same `dxcompiler.dll` COM compiler, and calling
the DLL in-process avoids temp files, a child process per smoke run and the `dxil.dll` path
ambiguity (`LOAD_WITH_ALTERED_SEARCH_PATH` resolves the sibling signer). A machine that has only
`dxc.exe` without `dxcompiler.dll` does not exist in the DXC distribution; the failure message
still lists every `dxcompiler.dll` candidate it tried.

## 6. The line

The export returns exactly the line that `dxr::run_smoke` logs:

```text
DXR smoke: hit=2048 miss=2048 untraced=0 unknown=0 expected=2048/2048 probes=[miss,hit,miss,hit] \
  event=PASS instance=0 blasTris=2 tlasInstances=1 grid=64x64 payload=8B sbt=192B/3 dxc="1.10" \
  dxil=5456B fence=1 elapsed=159.7ms
```

Format contract: starts with `DXR smoke: hit=`, contains `miss=`, `event=PASS|MISMATCH`. Failures
are `DXR smoke: FAIL <reason>`; the reasons are the `DxrError` display texts. Both success and
failure are written to `dll-diag.log` (the JNI `bridge::dxr_smoke_test` wrapper logs it), so the
harness greps one line from either channel.

## 7. GPU probe (leased, offscreen)

```powershell
cd <repo>
python factory/cli.py lease acquire --kind gpu --owner w4-rt --ttl 900 --json
cd renderer
$env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"
$env:DX12_WORKSPACE  = (Resolve-Path ..).Path      # dll-diag*.log location
cargo test -p redstone-rt --test dxr_smoke_gpu -- --ignored --nocapture
cd ..
python factory/cli.py lease release --kind gpu --id <leaseId>
```

The CPU-only DXC half (no device, proves discovery + compile):

```powershell
cd renderer
cargo test -p redstone-rt -- --ignored --nocapture dxc_compiles_the_smoke_library
```

### Measured evidence (AMD Radeon RX 9070 XT, FL 12_2, DXR tier 1.1, debug layer on, DRED on)

Run A — default search, Windows Kits 10.0.26100.0 (DXC 1.9), cold driver:

```text
[dx12-rt] DXR smoke start: adapter="AMD Radeon RX 9070 XT" tier=11 grid=64x64
[dx12-rt] DXR smoke shader: dxc=1.9 path="C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxcompiler.dll" target=lib_6_3 hlsl=2195B dxil=5452B
DXR smoke: hit=2048 miss=2048 untraced=0 unknown=0 expected=2048/2048 probes=[miss,hit,miss,hit] event=PASS instance=0 blasTris=2 tlasInstances=1 grid=64x64 payload=8B sbt=192B/3 dxc="1.9" dxil=5452B fence=1 elapsed=1044.5ms
```

Run B — `DX12_DXC_DIR` = the workspace `tools\dxc\bin\x64` (DXC 1.10), warm:

```text
[dx12-rt] DXR smoke start: adapter="AMD Radeon RX 9070 XT" tier=11 grid=64x64
[dx12-rt] DXR smoke shader: dxc=1.10 path="C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\tools\dxc\bin\x64\dxcompiler.dll" target=lib_6_3 hlsl=2195B dxil=5456B
DXR smoke: hit=2048 miss=2048 untraced=0 unknown=0 expected=2048/2048 probes=[miss,hit,miss,hit] event=PASS instance=0 blasTris=2 tlasInstances=1 grid=64x64 payload=8B sbt=192B/3 dxc="1.10" dxil=5456B fence=1 elapsed=159.7ms
```

Validation window of run B (the sink is the authoritative severity channel, `COMMAND.md` §8):

```text
=== dx12 validation log opened (append) pid=15900 gpu_validation=0 ===
[val-session] begin pid=15900 layer=1 gpu_validation=0 info=0 sink=…\dll-diag-validation.log
[val-inventory] final unique=0 total=0
[val-totals] final total=0 unique=0 corruption=0 error=0 warning=0 info=0 overflow_unique=0
[val-session] end pid=15900 total=0 unique=0
```

Probe stdout:

```text
adapter: device: FL 12_2, DXR tier 1.1 (device5=1), mesh shader tier 1, VRS tier 2, sampler feedback tier 1.0
DXR smoke: hit=2048 miss=2048 …
sbt: 192 bytes, dxc: 1.10 at C:\...\tools\dxc\bin\x64\dxcompiler.dll, dxil: 5456 bytes, fence: 1
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
test dxr_smoke_probe_requires_a_lease ... ok
```

The difference between `dxil=5452B` and `dxil=5456B` is the point of testing both paths: two DXC
builds compile the same source, and the provenance line shows which one ran. The cold 1044 ms is
the driver's first RTPSO/dispatch build under the debug layer; the warm run is 160 ms.

The same path through the **session** device (the ABI's actual wiring, no JVM) is
`redstone-native`'s ignored probe
`state::tests::the_session_dxr_smoke_export_path_returns_a_pass_line`:

```powershell
cd renderer
$env:DX12_DEBUG_LAYER = "1"; $env:DX12_DRED = "1"; $env:DX12_WORKSPACE = (Resolve-Path ..).Path
cargo test -p redstone-native -- --ignored --nocapture the_session_dxr_smoke_export_path
```

Its `dll-diag.log` carries the same `[dx12-rt]` / `DXR smoke:` lines (measured:
`DXR smoke: hit=2048 miss=2048 … event=PASS … fence=1 elapsed=1107.8ms`, DXC 1.9). Its validation
log ends with the WARNING 0 `Live Object` **process-exit inventory** rather than a zero total,
because the session `Device` lives in the process-wide `OnceLock` and is never dropped (the
documented W3 deviation, `JNI-BRIDGE.md` §7 #11) — the run itself reports
`error=0 corruption=0`, and the standalone probe above (which owns and drops its device) is the
zero-warning evidence.

## 8. The W4.1 RT scene

### 8.1 Upload contract (`dx12RtUpdateSection`)

`redstone_rt::scene::RtScene::update_section` is a behavioural port of
`dx12_rt_scene.cpp:1039-1285`; `native::bridge` adds only the direct-ByteBuffer marshalling:

* `vertexStride * vertexCount` is bounded by the direct buffer's **capacity**, exactly like
  `jni_bridge_p68.cpp:48-51`; the index bytes are bounded the same way and then ignored.
* `vertexCount` is `packedBytes / 32`, an upper bound that also counts the trailing palette; the
  decoder recovers the real face count (`packed_vertex::scan_face_count`).
* TRANSLUCENT (`layer == 2`) streams carry faces only; they are decoded against the node's cached
  SOLID/CUTOUT palette. A missing palette is a typed rejection (`WaterWithoutPalette`), never an
  approximate decode — this is the `Y ~ ±1e8` hazard's water sibling.
* The first accepted section logs the two oracle evidence lines: the decoded shape and the bounds
  the old broken float3 reinterpretation would have produced
  (`rt-shadow geometry #1: … | OLD-float3-read …`).
* Uploads decode on the calling (chunk-worker) thread and allocate **no GPU object**; the render
  thread's build consumes the stored CPU geometry. The oracle allocated the VB/IB during upload
  (`dx12_rt_scene.cpp:1216-1243`); the Rust bridge deliberately moves allocation to the build step
  because one process-wide mutex serializes the uploads and a worker should not own device calls.
  Geometry is dropped once its BLAS is built (the CPU copy is not retained).

`dx12RtRemoveSection(node)` removes every layer of the node (the oracle's key is the node);
`dx12RtClearScene` clears sections **and** the palette cache, drops the active TLAS slot and bumps
the TLAS serial. `dx12RtStats` returns the oracle's `sections=%d built=%d tris=%d tlas=%s`
(`sections` is the distinct-node count, as in `rtGetStats`).

### 8.2 Build (`dx12RtBuildScene`)

Each call records on the caller's open `CommandContext` through a `ForeignDispatch` guard:

1. **Retire flush** (three conditions, `dx12_rt_scene.cpp:1815-1858`): `frames_left == 0` **and**
   the queue fence completed the last handed-out value **and** the current TLAS serial is newer
   than the serial captured at retire time. The old C++ bug (CASE-0003) was freeing a BLAS whose
   stale TLAS an in-flight `DispatchRays` still traversed.
2. **Up to `BLAS_BUILDS_PER_FRAME = 24`** BLAS builds in key order: upload VB/IB from the decoded
   geometry, prebuild, create the BLAS AS buffer + scratch, `BuildRaytracingAccelerationStructure`,
   UAV barrier. A per-section failure is logged/counted and retried next frame; the section's CPU
   geometry is restored.
3. **TLAS when dirty**, slot `(active + 1) mod 4`: rescale the instance buffer if needed, write one
   `D3D12_RAYTRACING_INSTANCE_DESC` per built **non-water** section (identity 3x4 + section
   origin, `InstanceID = i`, mask 0xFF, `TRIANGLE_CULL_DISABLE`), prebuild, build, UAV barrier.
   Empty scene → `tlas_active = None`, serial++, still build the water family.
4. **Water TLAS** (second 4-slot family, layer 2 only), failures counted separately and non-fatal.

Evidence lines (exact oracle strings):

```text
rt-shadow BLAS/TLAS built: sections=2 built=2 tris=24 tlasSlot=0 instances=2
rt-shadow scene: sections=N built=N tris=N tlasSlot=N tlasFail=0
rt-shadow scene: no TLAS yet (sections=N, tlasFail=0, waiting for chunk geometry)
[rt-water] TLAS rebuild: sections=N tris=N instances=N slot=N z=[lo..hi]
```

The scene owns its AS buffers and scratch through `BufferUsage::RAYTRACING_ACCELERATION` /
`BufferUsage::UAV`; AS state is creation-time only, so no transition is recorded for it and the W2
tracker never sees it (the new tracker rule rejects any attempt to transition *into* AS state).

### 8.3 GPU evidence (leased, offscreen)

```text
scene: sections=1 built=2 tris=24 tlas=yes
evidence: rt-shadow BLAS/TLAS built: sections=2 built=2 tris=24 tlasSlot=0 instances=2
stats after cap: sections=31 built=32 tris=204 tlas=yes
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
test rt_scene_build_probe_requires_a_lease ... ok
```

The probe (`crates/rt/tests/rt_scene_gpu.rs`) also asserts the slot rotation across three rebuilds
(0 → 1 → 2), the 24-BLAS cap (30 queued sections take two frames) and the main/water split (the
main TLAS has one instance, the water TLAS one, from the same node). The ABI path itself (create
device → encoder → begin → `rt_update_section` → `rt_build_scene` → submit/wait → `rt_stats` →
remove → clear) is `redstone-native`'s
`state::tests::the_rt_scene_export_path_uploads_builds_and_clears`, measured:

```text
rt stats: sections=1 built=1 tris=2 tlas=yes
```

## 9. The W4.1 sun-mask dispatch probe

`redstone_rt::sun_mask::probe` dispatches a synthetic sun-visibility kernel over the **scene's
active TLAS**, using the same DXC/RTPSO/SBT machinery as the smoke:

* HLSL (`crates/shaders/hlsl/sun_mask_probe.hlsl`, catalogued as `ShaderId::SunMaskProbe`):
  root constants `b0` (sun direction, receiver height, scale, `TMax`), TLAS SRV `t0`,
  `RWTexture2D<float>` `u0`; `ClosestHit` writes 0 (shadowed), `Miss` writes 1 (lit).
* Root signature: `ComputeRootPlan::new(1, 1, 8)` → root constants at 0, merged descriptor table at
  1 (`t0` = slot 0, `u0` = slot 1); the TLAS SRV is written with the new
  `DescriptorWriter::write_acceleration_structure_srv`.
* Output is an `R32_FLOAT` 64×64 texture (the shipped mask is RGBA16F; W4.3), copied back with
  `CommandContext::copy_texture_to_buffer` (a 256-byte-pitch row is the legal single-copy path),
  mapped and classified.

The probe scene is one wall quad at `x = 8`, `y ∈ [0, 4]`, `z ∈ [0, 16]` built through the real
upload path; receivers sit on `[0, 16]²` at `y = 0.5` with a +x sun, so exactly half the 64×64 grid
is shadowed. Measured:

```text
scene: sections=1 built=1 tris=2 tlas=yes
rt-shadow mask probe: grid=64x64 lit=2048 shadowed=2048 unexpected=0 mean=0.5000 fence=2
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
test sun_mask_dispatch_probe_requires_a_lease ... ok
```

The probe's CPU model (`sun_mask::expected_probe`) is the readback's oracle; a partial dispatch, a
swapped SBT or a wrong descriptor binding shows up as a count mismatch instead of "some pixels were
lit". **Not wired yet:** `dx12RtEnsurePipeline`/`dx12RtDispatch` remain stubs because they take the
real depth view + 336-byte `ShaderPackUniforms` and RGBA16F target; the authored kernel is W4.3.

## 10. W4.2: the shader catalog and the authored mask pipeline

### 10.1 Build-time artifacts

`renderer/crates/shaders/build.rs` compiles the RT libraries with the machine's `dxc.exe`
(`DX12_DXC_EXE` → `DX12_DXC_DIR` → `<repo>/tools/dxc` → the legacy workspace layout → Windows Kits
→ `PATH`) and emits `$OUT_DIR/artifacts.rs` with `include_bytes!` entries, the compiler's
`--version` line and the define-set key. The authored sun-cone library is baked for the **shipped
profile** (`RT_SUN_CONE_SAMPLES=4`, `RT_SUN_ANGLE_DEG=0.2670`, dynamic pattern = 10,488 B DXIL on
DXC 1.10); the define-free snapshots `dxr_smoke` (moved from `redstone-rt`) and `sun_mask_probe`
(the W4.1 numeric kernel) are baked too. A machine without DXC builds an empty table and every RT
consumer uses the runtime `dxcompiler.dll` path; both paths are exercised by the GPU probe (below).

`rt::rtpso::resolve(id, key)` is the single lookup: artifact hit → `build-time dxc <version> …
sha256:<16>`; miss → runtime compile with the same `-D` arguments. The catalog's source SHA-256
prefix and the exact artifact key both appear in the ready line.

### 10.2 The mask pipeline (`rt::rtpso`)

* **Root signature** — the oracle's four parameters (`dx12_rt_scene.cpp:620-668`), serialized
  directly because W2 has no global-root-signature plan: `b0` root CBV, `t0` depth SRV table, `t1`
  TLAS SRV table, `u0` RGBA16F UAV table, visibility ALL, no static samplers, flags NONE.
* **State object** — `D3D12_DXIL_LIBRARY_DESC` (`RayGen`, `ClosestHit`, `Miss`), `HitGroup`,
  shader config **payload 4 B / attributes 8 B** (the authored `ShadowPayload` is one float; the
  W4.0 smoke's 8-byte payload is passed separately now), recursion depth 1, global root signature,
  and the subobject-to-exports association.
* **SBT** — one 64-byte record per export (`rtpso::SbtPlan`); the UPLOAD buffer is owned by the
  pipeline.
* **Descriptors** — 9 slots (3 ring sets × {depth, TLAS, output}); the set is chosen by
  `CommandContext::current_slot() % 3`, the oracle's 3-frame ring, so a rewrite cannot land under
  an in-flight `DispatchRays`.
* **Live tuning** — `rt_sun_angle`/`rt_samples` are compile-time macros. A changed value rebuilds
  the RTPSO and pushes the old one into an 8-deep retire ring (`RETIRE_DEPTH`), the oracle's
  `gRetiredPipelines`.

Measured ready lines (debug layer + DRED; `dll-diag.log`):

```text
rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg DXIL=10488 B payload=4 B
  rootSig=b0/t0/t1/u0 note=build-time dxc dxcompiler.dll: 1.10(5607-b6a4228f)(1.10.2611.19) …
  sha256:bf0ea4ec027aed5a heap=9
rt-shadow RTPSO ready: shader=authored-hlsl spp=4 sunAngle=8.00deg DXIL=10348 B payload=4 B
  rootSig=b0/t0/t1/u0 note=runtime dxc 1.9 path="…\Windows Kits\10\bin\10.0.26100.0\x64\dxcompiler.dll"
  defines=[-DRT_SUN_CONE_SAMPLES=4,-DRT_SUN_ANGLE_DEG=8.0000,-DRT_SUN_DYNAMIC_PATTERN=1]
  sha256:bf0ea4ec027aed5a heap=9
rt-shadow shader: sun-cone params changed (spp 4->2, sunAngle 0.27->1.50deg) — rebuilding RTPSO
  (old state object retired, 1 in ring)
```

The 0.27° line is the build-time artifact; the 8.0° line is the runtime fallback with the exact
same define set — this pair is the evidence that both shader sources are the same text.

### 10.3 `ShaderPackUniforms`

`redstone_shaders::uniforms::FrameUniforms` is the one layout (512 B): `Viewport@0`, `Time@16`,
`CameraPosition@32`, `SunDirection@48`, `PassParams@64`, `Sky@80`, `SkyColor@96`,
`SunsetColor@112`, `Misc@128`, `InvViewProj@144`, `ViewRotation@208`, `Options[6]@272`,
`ViewProj@368`, `PrevViewProj@432`, `PrevCameraPosition@496`. The mask declares the 336-byte prefix
(`Options[4]`); radiance/reflections will use the rest. `InvViewProj` is JOML column-major, so the
HLSL's `mul(A, v)` is the column-vector form. Tests pin every offset, the 336/512 sizes and the
ring constants (`UNIFORM_FRAMES=3`, `UNIFORM_SLOT_BYTES=1024`).

## 11. W4.3: the authored sun-cone mask and `rtMaskStats`

`rt::sun_mask::dispatch(device, context, pipeline, scene, depth, output, uniforms, uniform_offset,
w, h)` records the shipped pass on the caller's open list:

1. resolve `scene.active_tlas()` (no TLAS → typed rejection, one WARN at the ABI);
2. write the ring set's descriptors: `t0` = depth SRV (`SrvViewDescription::for_texture`, depth
   formats remapped to their colour form), `t1` = TLAS SRV (`write_acceleration_structure_srv`),
   `u0` = RGBA16F UAV;
3. transition depth → `NON_PIXEL_SHADER_RESOURCE` (the W2 `ShaderRead` superset) and output → UAV;
4. bind the 4-parameter root signature, the CBV at `uniforms.va + uniform_offset`, the three
   tables, the state object and the SBT; `DispatchRays(w, h, 1)`;
5. transition the output back to `SHADER_RESOURCE` so the composite can sample it;
6. log the first dispatch and every 600th (`rt-shadow ok #N`).

`rt::sun_mask::mask_stats(device, texture, tag, label)` is the oracle's diagnostic readback:
`deviceWaitIdle`, one raw `CopyTextureRegion` into a READBACK buffer with the D3D12 256-byte row
pitch, half-float decode, and the summary line
`<tag> WxH min=… mean=… max=… | shadowed(0)=…% lit(1)=…% penumbra=…% gradMean=… edge(>0.25)=…% |
missProbe=…% ndlLit=… ndlDark=… -> penumbra present|HARD EDGES ONLY`, followed by the RGBA
`r/g/b/a` band means and two `.pgm` dumps (`rt-shadow-mask.pgm` + `rt-shadow-mask-<label>.pgm` in
`DX12_WORKSPACE`).

GPU evidence (leased, offscreen; synthetic six-face box TLAS, constant-depth receiver plane from
the real 336-byte uniform block, 64×64; sun `(1, 0.35, 0.15)`):

```text
scene: sections=1 built=1 tris=12 tlas=yes
cpu model: shadowed=326/4096
hard: mask-test 64x64 min=0.000 mean=0.920 max=1.000 | shadowed(0)=7.9% lit(1)=92.0%
      penumbra=0.1% gradMean=0.4734 edge(>0.25)=2.148% | missProbe=100.0%
      ndlLit=0.327 ndlDark=0.327 -> penumbra present
wide: mask-test 64x64 min=0.000 mean=0.922 max=1.000 | shadowed(0)=5.3% lit(1)=89.7%
      penumbra=5.0% gradMean=0.2277 edge(>0.25)=2.808% | missProbe=100.0%
      ndlLit=0.327 ndlDark=0.327 -> penumbra present
rt-shadow first dispatch: 64x64 depthView=0x… uav=0x… tlasSlot=0 built=1 tris=12
      shader=authored spp=4 sunAngle=0.27deg
rt-shadow ok #600: 64x64 tlasSlot=0 built=1 tris=12 shader=authored spp=4 sunAngle=0.27deg
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
```

The hard cone's 7.9% shadowed matches the CPU ray model (326/4096 = 7.96%) and its 0.1% penumbra
is sub-pixel; the 8° cone moves 5.0% of the image into the penumbra band and leaves the mean within
0.002 of the hard case, which is the physical behaviour the cone exists for. `missProbe=100%` and
`ndlLit=ndlDark=0.327` prove the miss path and the reconstructed N·L both reach the mask. The
ABI path (`dx12RtEnsurePipeline` twice, a live cone change, `dx12RtMaskStats` on a created RGBA16F
texture) is `redstone-native`'s `the_mask_export_path_builds_the_authored_pipeline`; its readback
summary is `mask-abi 64x64 min=0.000 mean=0.000 max=0.000 | … | wrote rt-shadow-mask.pgm
| wrote rt-shadow-mask-test.pgm`.

## 12. W4.4: RTGI radiance (`rt_lighting.hlsl`)

`rt::radiance::dispatch` records the real pass on the caller's open list:

1. latch check (`rt_lighting=1`, pushed by `dx12RtxLightingConfigure`; otherwise a skip line and
   `false`, exactly like the oracle's `gLightingMode != 1`);
2. `scene.active_tlas()` (no TLAS → typed rejection);
3. descriptors: `t0` depth SRV, `t1` TLAS SRV, `u0`/`u1` the two RGBA16F UAVs, `t2` `LightData`
   (structured, stride 16) and `t3` `LightGrid` (structured, stride 4);
4. depth → `NON_PIXEL_SHADER_RESOURCE` (W2 `ShaderRead`), both targets → UAV;
5. bind the oracle's 5 root parameters and `DispatchRays`; then both targets → `SHADER_RESOURCE`;
6. log the first dispatch and every 600th (`[rt-lighting] radiance pass first dispatch: …`,
   `[rt-lighting] radiance ok #N: …`); skips are `#1` then every 600.

**W4.10 block lights.** `dx12RtxLightsConfigure/Set/Count` fill the `rt::lights::LightStore`; each
`dx12RtDispatchRadiance` builds the camera-centred 16³ candidate grid from the camera xyz Java
already passes, uploads the packed `LightData` (2 `float4` per light) and `LightGrid` (4096 counts
+ 4096×24 candidate indices) into the **descriptor set's own** UPLOAD buffers (the oracle's
`gLightBuf[slot]`), and binds them at `t2`/`t3`. `PassParams.w` is the Java-side light count
(`dx12RtxLightsCount`), so the shader's stale-index guard and the evidence agree. An empty store
leaves the zeroed buffers bound and reports `lights=0`. `RT_LIGHT_MAX=8` and
`RT_SKY_DEPTH_EPS=3e-4` are part of the artifact key; the sky guard writes **zero to both targets**
(unlike the mask's `(1,1,-1,1)` sentinel).

GPU evidence (64×64 synthetic scene, box above a `y=0` receiver plane, sun `(0.6, 0.5, 0.2)`):

```text
[rt-lighting] radiance RTPSO ready: shader=authored-hlsl spp=4 sunAngle=0.27deg DXIL=… payload=4B
  rootSig=b0/t0/t1/u0,u1/t2,t3 note=build-time dxc …
[rt-lighting] radiance pass first dispatch: 64x64 tlasSlot=0 lights=0 gridStored=0 cellCap=24
  shader=authored spp=4 sunAngle=0.27deg
radiance: shadowed=26/320 (8.1%) cpu=6.9% maxLuma=1.011
radiance stats: rt-lighting 64x64 5-band luminance/rgb/lit … y6:1.011/1.439/0.920/0.648 lit100% …
  | maxLum=1.011 -> radiance present
```

W4.10 light evidence (same scene, four lights at `(4,1.5,4)…(12,1.5,12)`, range 16, colour
`(1, 0.6, 0.2)`, `PassParams.w = 4`):

```text
lights: count=4 gridStored=500 cells=4096
[rt-lighting] lights: count=4 gridStored=500 cellCap=24
radiance stats:  y44:0.725/0.950/0.675/0.550 … maxLum=1.011
lights stats:    y44:0.786/1.045/0.732/0.569 … maxLum=1.151
lights ref:      y44:1.073/1.534/0.976/0.667 … maxLum=1.151
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
```

The shadowed band rises by the grid-limited block-light contribution and the unshadowed reference
keeps at least that energy; `gridStored=500` is the `(light, cell)` count from the same
`rtxLightsBuildGrid` walk the oracle uses (4 lights × ~125 cells inside the clipped span).

`reference >= radiance` holds per pixel (the unshadowed target never loses light); the shadowed
band's 8.1% matches the CPU ray/box model (6.9% over the whole grid, sampled rows weighted). The
absolute values follow the oracle's relative model: `SunsetColor * Misc.z * N·L * visibility +
SkyColor * (0.3 + 0.7·up²) * Misc.y`.

## 13. W4.5: water reflections (`rt_reflections.hlsl`)

`rt::reflections::dispatch`:

1. `scene.active_tlas()` **and** `scene.active_water_tlas()`; a missing water TLAS is a typed
   `NoWaterTlas` skip line (the layer-2 TLAS is built only when translucent water sections exist);
2. descriptors: `t0` depth, `t1` main TLAS, `t2` **water TLAS**, `t3` `SceneColor` RGBA16F SRV,
   `u0` output UAV — the descriptor names come from the HLSL, not the C++ comment at
   `dx12_rt_scene.cpp:3210` ("water mask");
3. depth + scene colour → `NON_PIXEL_SHADER_RESOURCE`, output → UAV → `SHADER_RESOURCE`;
4. 5 root parameters, `DispatchRays`, `[rt-reflection] first dispatch ok: … tlasSlot=… waterSlot=…`
   then `ok #N` every 600.

The raygen builds its primary ray from the camera basis in `Options[0..3]` (right/up/forward,
half-FOV tangents) and samples the world colour at `t3` through the `ViewProj` reprojection, both
exactly as the HLSL does. The test's water quad is palette entry 6 of the SOLID section (the
TRANSLUCENT upload references it through the cached palette), so the water TLAS contains only the
quad while the main TLAS contains only the box.

GPU evidence (same scene; camera `(8, 5, -2)`, `SceneColor` filled with `(0.2, 0.6, 0.9)`):

```text
[rt-reflection] RTPSO ready: shader=authored-hlsl DXIL=… payload=8B
  rootSig=b0/t0/t1/t2,t3/u0 note=build-time dxc …
[rt-reflection] first dispatch ok: 64x64 tlasSlot=0 waterSlot=0 payload=8B
  (water TLAS primary ray + scene-colour probe)
reflections: coverage=60.0% sceneColour=6 maxLuma=0.026
reflection stats: rt-reflection 64x64 5-band … y32:0.014/0.010/0.015/0.020 lit89% | maxLum=0.026
  -> radiance present
no-water rejection: no active water TLAS yet (no translucent water geometry built)
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
```

`coverage` counts `a > 0.01` (the Fresnel weight): 60% of pixels see water, the rest write `(0,0,0,0)`.
`sceneColour=6` counts pixels whose reflection hue matches the `SceneColor` copy (`g/r = 3`), which
proves the `t3` sample path rather than the sky fallback (`g/r = 1.5`).

## 14. W2 gaps

**Closed by W4.1/W4.2** (the first three W4.0 gaps): `BufferUsage::RAYTRACING_ACCELERATION` with the
creation-time AS state, `DescriptorWriter::write_acceleration_structure_srv`, and AS-aware tracker
rules (`ResourceState::RAYTRACING_ACCELERATION_STRUCTURE` sticky, transition-in rejected). The
`ShaderTableLayout` re-export gap is also closed (`redstone_gpu` root re-exports the SBT contract
types). The GPU probe for the two W2 additions is
`redstone-gpu`'s `resource::tests::acceleration_structure_buffer_and_srv_probe_require_a_lease`
(AS buffer + TLAS SRV descriptor, clean validation).

**Still open:**

1. **No global-root-signature builder.** `rt::rtpso` serialises all three signatures with raw
   `D3D12SerializeRootSignature` (exact oracle parity: no static samplers, flags NONE), sharing one
   parameter/range builder. A W2 `GlobalRootPlan` would remove that.
2. **`dx12host` has no RT subcommand** (out of this task's write scope). The probes live in
   `crates/rt/tests`; a `--rt-scene-smoke` subcommand is a two-line call.
3. **No public `readback_texture` helper.** `rt::stats::read_rows` records the raw
   `CopyTextureRegion` row copies the oracle uses; it is crate-internal because W2 has no public
   texture-readback API.
4. ~~**Light tables are empty.**~~ **Closed by W4.10**: `dx12RtxLightsConfigure/Set/Count` fill the
   store, the radiance dispatch uploads per-set `LightData`/`LightGrid`, and `PassParams.w` carries
   the Java light count (§18).
5. **`InvViewProj` convention mismatch in the oracle (reported, ported as-is).**
   `rt_sun_cone_shadow.hlsl:104` uses `mul(InvViewProj, float4(ndc, depth, 1))`,
   `rt_lighting.hlsl:104` uses `mul(float4(ndc, depth, 1), InvViewProj)` (the transpose) and
   `rt_reflections.hlsl` avoids `InvViewProj` entirely (camera basis). The port keeps the HLSL
   arithmetic so the GPU result matches the oracle; if a future A/B shows radiance's world
   reconstruction is wrong, fix the HLSL in the same change as the C++ oracle. The GPU probe
   supplies a matrix that is valid for each shader's own convention.
6. **No public texture UAV barrier.** `CommandContext::uav_barrier` covers buffers only; the
   hand denoiser's inter-pass barrier is the raw `D3D12_RESOURCE_BARRIER` recorded by
   `rt::compute::uav_barrier_texture` (with the COM reference released after the call). A W2
   `uav_barrier_texture` would remove the unsafe block.
7. **No public whole-texture readback.** `rt::stats::read_image` records one
   `CopyTextureRegion` into a 256-byte-pitch READBACK buffer and decodes RGBA16F/R16F/R32F; the
   G-buffer, hand and mask diagnostics all duplicate that machinery. A W2 `readback_texture`
   would remove it (it also restores the source's `NON_PIXEL_SHADER_RESOURCE` state so the frame
   context's tracker stays correct).

## 15. Next W4 step

1. **W4.11 remaining ABI wrappers**: `dx12RtDenoise*` belongs to W5 (FSR Ray Regeneration);
   `dx12RtHandDenoiseMeasure` can reuse the W4.8 probe scenario as an offline string export.
2. **W4.9** add `--rt-scene-smoke`/`--rt-mask-probe`/`--rt-radiance-probe`/`--rt-gbuffer-probe`/
   `--rt-hand-probe` to `renderer/tools/dx12host` so the factory `shader` tier runs the probes
   without `cargo test`.
3. **Stage 2 LabPBR**: the current G-buffer consumes the true albedo only; roughness/material class
   from the table flags (bit0/bit1 = `_n`/`_s` sidecars) and a real primary-hit normal are the next
   material slice.

## 16. Verification (this task)

From `renderer/` (MSVC resolved like `scripts/build-renderer.ps1`):

```text
cargo fmt --all -- --check                              # clean
cargo check --workspace                                 # clean
cargo test --workspace                                  # all pass; 23 ignored GPU/DXC probes (+3 pre-existing ignored doctests)
cargo clippy --workspace --all-targets -- -D warnings    # clean
.\scripts\build-renderer.ps1                             # release DLL, 199 exports
```

`redstone-rt` now runs 103 unit tests (packed-vertex, the DXR smoke contracts, the scene
decode/upload/remove/palette rules, the accel instance images/stats, the root-signature/SBT/
define-key/payload/light-grid contracts, the sun-mask analytic model, the half/band-stat readers,
the G-buffer camera-block/constants/octahedral contracts, the hand-denoiser strength/history/guide
contracts, the LabPBR table/hash/grid/glass-classification contracts, the light store/grid layout
contracts and the radiance/reflection HLSL binding contracts) and has nine ignored probes:
`dxr::tests::dxc_compiles_the_smoke_library_to_a_dxil_container` (CPU, needs DXC),
`dxr_smoke_probe_requires_a_lease`, `rt_scene_build_probe_requires_a_lease`
(`rt/tests/rt_scene_gpu.rs`), `authored_mask_dispatch_matches_the_scene` and
`sun_mask_dispatch_probe_requires_a_lease` (`rt/tests/sun_mask_gpu.rs`), and
`radiance_and_reflections_match_the_synthetic_scene` (`rt/tests/radiance_gpu.rs`),
`gbuffer_guides_match_the_synthetic_depth_plane`,
`the_material_table_overrides_the_estimated_albedo`,
`the_guides_do_not_depend_on_the_camera_world_position` and
`the_material_grid_is_looked_up_in_world_coordinates` (`rt/tests/gbuffer_gpu.rs`) and
`hand_denoise_reduces_penumbra_variance_and_resets` (`rt/tests/hand_denoise_gpu.rs`).
`redstone-shaders` adds the build-time artifact/define-key/layout tests. `redstone-gpu` adds
`resource::tests::acceleration_structure_buffer_and_srv_probe_require_a_lease`, and
`redstone-native` adds `state::tests::the_rt_scene_export_path_uploads_builds_and_clears` and
`state::tests::the_mask_export_path_builds_the_authored_pipeline` and
`state::tests::the_radiance_and_reflection_export_path_creates_pipelines_and_stats` and
`state::tests::the_gbuffer_and_hand_export_paths_record_the_compute_passes` (all GPU
lease). The other ignored tests are the pre-existing W2 GPU probes.

## 17. W4.6 glass, W4.7 G-buffer, W4.8 hand denoiser

**W4.6 glass (landed, materials wired by W4.10).** `rt::glass::GlassSet` collects world-space GLASS
triangles (9 floats each)
and `rasterize(view_proj, w, h)` is the oracle's CPU coverage raster verbatim: column-vector
`viewProj`, near-plane `w <= 1e-5` skip, bounding box + barycentric pixel-centre test, **no depth
test**, union coverage counted once, `0` for no glass, `-1` for a bad input (empty size or a
non-finite matrix). `dx12RtGlassMask` is wired: the export reads the Java `float[16]` and rasterizes
the session's scene set. Since W4.10 the classifier is live: `rt::scene` evaluates each translucent
face's base cell against the node's 16³ material grid and appends the glass-id faces (both triangles
of the quad) to `replace_section`; the ABI probe shows `[rt-glass] collected: triangles=6
sections=1 glassRows=1` and a non-zero `dx12RtGlassMask` coverage (§18). The material-less diagnostic
opt-in `GlassSet::set_collect_translucent(true)` remains for shader packs that have no grid.

### 17.1 The shared compute layer (`rt::compute`)

Both passes run on one pipeline shape: a `cs_6_0` `CreateComputePipelineState` from the build-time
artifact (runtime DXC fallback with the same `-T cs_6_0 -E CSMain`), and a global root signature with
exactly three parameters — a 48-DWORD 32-bit constant block at 0, a **named** SRV table at 1 and a
**named** UAV table at 2. The two tables are deliberate: the oracle merged them with the UAV range
based at descriptor offset 5 (`kUavBase`, `rt_gbuffer.cpp:90-92`), which is the "write a guide into
t0" bug class. The heap is a 3-set ring; `compute_set(context)` selects the set from the command
context's ring slot, the same rule the mask/radiance RTPSOs use. `dispatch()` records inside the W2
`ForeignDispatch` guard (the only public open-list access), so the draw-state fast path is
invalidated on drop. `uav_barrier_texture` is the texture form W2 lacks (buffers only); it releases
the COM reference the barrier takes.

### 17.2 W4.7 G-buffer (landed, GPU probe green)

`rt::gbuffer::GbufferRuntime` owns the pipeline, three complete guide rings (6 textures each:
normals/diffuse/specular/motion RGBA16F, linearDepth/hitCount R32F) and the 1x1 dummy inputs.
`frame(device, context, inputs, camera, w, h)`:

1. writes the 10 named SRVs (depth, motion, visibility, colour, water mask, five material slots) and
   the six UAVs into the ring set;
2. transitions the real inputs + dummies to `NON_PIXEL_SHADER_RESOURCE` and the ring to
   `UNORDERED_ACCESS`;
3. records the dispatch through `compute::dispatch` with the 48-DWORD `GbufConstants`;
4. transitions every output to `NON_PIXEL_SHADER_RESOURCE` (the guide contract's resting state).

The constants layout is pinned word for word in both halves: `InvVP` (0..15), `CurVP` (16..31),
`CameraPos` (32..35), `Sun` (36..39), `Size` (40..43), `Flags` (44..47). `Flags` is all IEEE-754
binary32 (`frame`, depth-real, water-real, visibility-real) because the HLSL compares the flags
numerically. The octahedral normal encoding uses `SignNotZero` (the reference AMD encoder), not
plain HLSL `sign`, which collapses exactly axis-aligned ceiling/floor normals onto the wrong octant;
the hand denoiser's decoder is its exact inverse. This is a deliberate, documented divergence from
the oracle's `sign`: it only changes the `-Z` octant, and the Minecraft sun always lies in the X-Y
plane (`Sun.z == 0`), so it cannot change `N·L`; it does change the denoiser's normal guide on
`-Z` faces.

**Java camera block.** The 86-float block is five JOML 4x4 matrices (`viewProj`, `invViewProj`,
`prevViewProj`, `view`, `projection`), then camera xyz, then the light-to-target direction. A CPU
test reads `Dx12RtShadowDriver.java` and asserts the writer's order and the `float[86]` size;
`CameraBlock::parse` pins the offsets. The shader's sun is `-normalize(lightDirection)` (the oracle's
`RtDenoiseCamera` convention).

**Camera-relative guide contract (radiance-signal input).** `viewProj` is
`projection * viewRotationMatrix` with no translation, so `WorldFromDepth` (`mul(InvVP, clip)`,
column-vector; JOML's `get(float[])` is column-major) returns a **camera-relative** position: the
camera is the origin of that space. Every camera-space operation must use `-P` (the face-the-camera
test and the normal fallback), and anything that needs world coordinates — the LabPBR section grid —
must add `CameraPos.xyz` explicitly. Both were wrong in the first port and are now pinned by two
GPU probes:

- `the_guides_do_not_depend_on_the_camera_world_position` runs the same camera-relative frame with
  the camera at the origin and at `(1234.5, 5678.25, -9012.75)`. Before the fix the face test was
  `dot(N, CameraPos - P)` (mixing the two spaces): the offset camera flipped every surface normal,
  `N·L`-positive dropped from **85.5% to 3.0%** and the albedo estimate moved with the camera.
  After the fix both runs are bit-identical (`radiance proxy = 0.205209` in both).
- `the_material_grid_is_looked_up_in_world_coordinates` puts the camera at `x = 16` and installs
  the material grids at the world sections the plane actually occupies. A lookup on the raw
  camera-relative position probes section `(0,0,0)` and misses: before the fix the band albedo was
  **0.521** (a blend of the estimate and the table) instead of the table's **0.691**.

Both defects feed the FSR Ray Regeneration direct-diffuse signal (`albedo * N·L * visibility` in
the legacy route, `albedo * RTGI radiance` in radiance mode), so they bias the C++/Rust radiance
comparison by an amount that depends on where the camera stands in the world — the parity evidence
showed the wall image matching while the raw radiance mean moved.

The normals now use the oracle's exact per-axis nearest-neighbour silhouette guard
(`rt_gbuffer.cpp:301-344`): a sky neighbour drops that side of the axis, the opposite side (if any)
is used instead, and only when both axes are gone does the view vector supply the fallback. The
first surface row of the synthetic probe therefore faces the sun (the old all-four rule fell back to
`+Y` there); the two clamped border columns degenerate to the view fallback exactly as in the
oracle (its clamped neighbour read returns the pixel itself).

**Wiring.** `dx12RtGbufferConfigure(enabled)` is the driver-managed latch (not a user switch).
`dx12RtGbufferFrame(ctx, colour, visibility, waterMask, camera, w, h)` records the pass; the depth
guide is the texture the mask dispatch received that frame (the W4.7 ABI passes no depth handle),
remembered by `dx12RtDispatch`. `dx12RtGbufferStatus()` returns
`gbuffer enabled=… frames=… fail=… WxH water=REAL|absent | <state> | <provenance>` and, once, at
`frames_since_enable >= 30` (the oracle's gate), appends the one-shot `gbuffer guides slot=… …`
readback. The readback blocks (`deviceWaitIdle`) and copies the five UAVs + the hit counter with
`rt::stats::read_image` (RGBA16F/R16F/R32F, 256-byte pitch), then computes decoded octa `N·L`,
roughness/material classes, encoded and linear albedo, `linearDepth` sky fraction, motion magnitude
and five sampled rows.

GPU probe (`rt/tests/gbuffer_gpu.rs`): a 64×64 orthographic plane whose top 8 rows are sky, colour
`(0.5, 0.4, 0.3)`, visibility 1, water 0; 30 frames (the readback gate):

```text
gbuffer guides slot=0 64x64 frames=30 | albedo(INPUT) encMean=0.437 encMax=1.000 linMean=0.246
  linRGB=0.313/0.240/0.186 cover=100.0% | normals meanNdotL=0.833 pos=85.5% rough mean=0.74
  min=0.70 max=1.00 mat0=100.0% mat2=0.0% | linZ min=0.00 mean=0.88 max=1.00 sky=12.5% |
  motion meanPx=0.00 maxPx=0.00 meanZ=0.000 | spec mean=0.159 | hit=0.0% |
  sun=(-0.000,-0.000,1.000) strength=0.85 |
  bands=[y6 alb=1.000 linZ=0.000 sky=100.0% y19 alb=0.351 linZ=1.000 sky=0.0% …]
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
```

What the numbers prove: `linearDepth` is exactly 0 on the 512 sky texels (12.5% = 8/64) and 1.0
(`clip.w`) on the surface rows; the decoded octa normals are +Z and face the sun for 85.5% of the
frame (every surface row, including the first one whose upper neighbour is sky, minus the two
clamped border columns); the surface band's sqrt-encoded albedo is the illuminant estimate
`mean(sqrt(pow(c, 2.2) / 1.15)) = 0.341` for interior texels; the band mean is 0.351 because the two
degenerate border texels take the `ndl = 0` branch and divide by the 0.30 ambient; the sky band is
the oracle's white; roughness is 0.70/1.0 and the material class is 0 everywhere. `motion=0.00` is
the honest ABI gap (no MV handle; the oracle's guide is `REAL(camera-only)` from the FSR4 capture
and is all-zero at a static pose, so it cannot explain a static-pose radiance delta). Validation and
DRED are clean; the
`[rt-compute] pipeline ready: shader=rt_gbuffer target=cs_6_0 entry=CSMain` line and the status
line are in `dll-diag.log`. The native ABI path (no JVM) is
`state::tests::the_gbuffer_and_hand_export_paths_record_the_compute_passes`, which also pins the
honest `depth=MISSING` line when no mask dispatch has run.

### 17.3 W4.8 hand denoiser (landed, GPU probe green)

`rt::hand_denoise::HandDenoiseRuntime` owns both pipelines, the RGBA16F spatial target, two R16F
history textures and the 1x1 dummies. `dispatch(device, context, visibility, output, raw_depth,
linear_depth, normals, camera, w, h)` records on the caller's open list:

1. **Pass A** — spatial cross-bilateral (named 5-SRV table: raw mask, depth, guide, two unused
   dummy slots; 2 UAVs: spatial result, dummy). The guide is picked from what exists:
   `Filter.w=0` none (uniform Gaussian over a 1.0 dummy depth), `1` raw depth only, `2` raw depth +
   this frame's G-buffer octa normals (the shipped path), `3` G-buffer linear depth + normals.
2. an explicit texture **UAV barrier** on the spatial result (the oracle's `kSpatialBarrier`), then
   the descriptor transition to SRV;
3. **Pass B** — temporal reprojection + 3×3 min/max TAA clamp: `t0` spatial, `t1` depth, `t2` dummy
   motion slot, `t3` history read, `t4` dummy depth; `u0` the Java R16F target, `u1` the history
   write. Camera-only motion is derived in-shader from the raw reversed-Z depth through `InvVP` and
   the previous frame's `PrevVP`; a vector over `Temporal.z` (96 px) rejects the pixel's history.

The 48-DWORD constants are `InvVP` (0..15), `PrevVP` (16..31), `CameraPos` (32..35), `Size`
(36..39), `Filter` (40..43), `Temporal` (44..47); every `Temporal` word is binary32 (a raw integer
`1` in the reset slot would read as a subnormal and never reset — the probe caught exactly that).
History: parity selects the read/write texture, and the runtime resets on the first frame, a resize,
a config change and a forced reset. The reset frame writes the spatial result verbatim (the shader
bypasses the history read). The runtime keeps the *previous dispatch's* `viewProj` itself: the Java
driver calls `buildCameraBlock` more than once per frame (the G-buffer and the hand stage), and that
helper advances its own `prevViewProj` on every call, so the block the hand stage sees would always
carry `prevViewProj == viewProj` (zero motion). The block's prev slot is only the first-frame
fallback.

GPU probe (`rt/tests/hand_denoise_gpu.rs`): a 128×128 visibility mask with a 32-column noisy
penumbra (`0.5 ± 0.35` deterministic noise), constant depth/normals, static camera:

```text
raw: penumbra mean=0.500 std=0.202 shadow=0.000 lit=1.000
filtered: penumbra mean=0.500 std=0.079 shadow=0.000 lit=1.000 (raw std=0.202)
reset: max |temporal - spatial| = 0.000000
reset convergence: |frame1 - spatial|=0.00000 |frame8 - spatial|=0.00000 |frame8 - frame7|=0.00000
raw-depth fallback: penumbra mean=0.500 std=0.079
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
```

The penumbra standard deviation drops 0.202 → 0.079 (a 2.6× noise reduction) with the mean
unchanged and the fully shadowed/lit bands at 0/1 (no signal-space edge stop, no smearing). The
reset is exact (`0.000000` against the spatial pass) and the static input's fixed point is recovered
on the next frame. Both guide fallbacks run (`raw-depth` and `guideless`), and an RGBA16F hand
target is rejected with the format reason. The ABI path is the same native test as the G-buffer's.

### 17.4 Deferred / gaps (reported, not claimed)

* **No motion-vector handle in the W4.7/W4.8 ABI.** Java passes colour/visibility/water/camera to
  `dx12RtGbufferFrame` and visibility/output/camera to `dx12RtHandDenoiseDispatch`; the oracle's MV
  came from the FSR capture. The G-buffer's `u4` is therefore zero (`motion=MISSING` in the
  provenance line) and the hand stage derives camera-only motion itself. A real MV texture needs a
  Java signature change or the W5 shared capture.
* ~~**Material slots t5..t9 are 1x1 dummies.**~~ **Closed by W4.10** (§18): they are the oracle's
  five structured buffers, and the guide shader replaces the albedo estimate with the table row when
  the per-section grid covers the pixel.
* **`dx12RtHandDenoiseMeasure` and `dx12RtDenoise*` remain stubs.** The W4.8 measurement is the GPU
  probe; `Measure` has 0 Java call sites and its oracle runs AMD's RR on top, which is W5.
* **The guide readback can read the previous submitted frame in-game.** `dx12RtGbufferStatus` is
  called from the Java frame while the shared list is still open; the blocking readback uses its own
  command context and `deviceWaitIdle` (the oracle's pattern), so the current frame's commands are
  not yet submitted and the copied guides are the last submitted frame's. The gate (`>= 30` frames)
  makes that irrelevant for the diagnostic, but a deferred readback (submit-then-map) would be the
  exact current-frame version.
* **Moving-camera ghosting and crawl** are not measured by the static probe; the client harness and
  a camera-pan scenario remain the acceptance path, along with the fps/image gates.
* **W2 gaps:** no public texture UAV barrier (`rt::compute` records the raw barrier) and no public
  texture readback (`rt::stats::read_image`). Both are reported in §14.

## 18. W4.10 materials, glass data and block lights

### 18.1 The material store (`rt::materials`)

One authoritative CPU store replaces the oracle's three separate copies (`gBlockMaterials`,
`gSectionMaterials`, `gMaterialGpu`):

* **table** (`dx12RtxMaterialsSet`) — rows `(blockId, linear rgb, sidecar flags)`; the Java
  `BlockMaterialLibrary` pushes the string-hash block id and bit0/bit1 = `_n`/`_s`, bit2 = glass.
* **grids** (`dx12RtSectionMaterials`) — one 4096-cell `u32` grid per node, in the Java order
  `(ly*16 + lz)*16 + lx`; the node is `SectionPos.asLong` (`x<<42 | z<<20 | y`).
* **GPU snapshot** — rebuilt on every mutation into `table` (`uint4: id,r,g,b` float bits),
  `tableHash` (2048 `uint4` slots, `slot = id*2654435761 & 2047`, linear probing),
  `grids` (flat, sections in sorted-node order), `sectionHash` (4096 `uint4` slots,
  `slot = (lo ^ hi*2654435761) & 4095`) and `flags` (one `u32` per row).
* **queries** — `material_at`, `material_albedo_at`, `material_table_rows`, `material_sections`
  are the four CPU ABI exports; `material_view()` is the G-buffer's mirrored view.

Scene glue keeps **both arrival orders correct**. Java uploads the section first and the material
grid immediately after, so the first translucent upload has no grid; `RtScene` keeps the water
section's CPU positions (`glass_source`) and reclassifies on *either* the water upload or the grid
arrival. A table change (glass flags) reclassifies every water node. The classifier is the oracle's
`rtxCollectGlassTriangles`: face base corner → `floor(local xyz)` → grid cell → glass-id set →
world-space triangles (`section origin + local position`), both triangles of the quad.

CPU evidence (`scene::tests::material_grids_classify_translucent_glass_and_answer_lookups` plus the
ABI test):

```text
[rt-materials] table uploaded: entries=2 labpbr_n=0 labpbr_s=0 glass=1
[rt-materials] grid self-check: node=0 cell=0 id=4660 found=1 albedo=(0.250,0.500,0.750)
[rt-materials] section grids: 1 (node=0)
[rt-glass] collected: triangles=8 sections=1 glassRows=1 (node=0)
(ABI, 3-face water section): [rt-glass] collected: triangles=6 sections=1 glassRows=1 (node=0)
                             glass coverage: 3px of 64x64
```

### 18.2 The G-buffer consumes the table (`rt_gbuffer.hlsl`)

`t5..t9` are now `StructuredBuffer` SRVs (table 16 B stride, table hash 16 B, grids 4 B, section
hash 16 B, flags 4 B), bound from `rt::gbuffer`'s own UPLOAD buffers (empty 1-element buffers and
zero counts when no table exists). The constant block grew from 48 to **52 DWORDs** with
`uint materialRows, tableHashSlots, sectionHashSlots, materialPad`, to **56 DWORDs** on
2026-12-14 with `float4 PrevW` (the previous frame's W row for the motion guide's linear-depth
delta), and to **60 DWORDs** on 2026-12-14 (`swarm/rt-depth`) with `float4 Flags2` (`x` = the
surface-class mask is real, `yzw` = previous − current camera position). With the SRV and UAV
tables that is 62 of the 64 root-signature DWORDs. The fourth material-header word 51 was later
renamed `materialPad` → `rtComposite` (opt-in `DX12_RT_COMPOSITE=1`, default 0; see
`docs/RT-COMPOSITE-2026-12-14.md`): nonzero makes `normals.a` AMD's normalized material id/3
(water 2/3, foliage 1/3 from LabPBR leaves flag bit 3, unknown 0); the default-off value 0 keeps
the oracle's raw water id `2.0` / opaque `0.0`. `t10` is the surface-class mask (see
`SURFACE-CLASS-2026-12-14.md`); **both 2026-12-14 guide changes are opt-in, default OFF**
(`GuideDepthPolicy`, env `DX12_RT_SURFACE_CLASS=1` / `DX12_RT_PREV_DEPTH=1`): by default the
no-surface decision is the shipped `depth <= 3e-4` rule and `PrevW` is the legacy translation
column `prevViewProj[12..15]`. Enabling both regressed the all-on static wall parity gate
(47.93/47.39 dB vs 50.07 dB); the isolation matrix is in the doc §0.3 and the class-only
re-analysis (its paired C++ capture was an outlier) is in §0.4. `rt::compute::ComputePipeline` takes the
constant count per pipeline, so the hand denoiser
stays at 48. The lookup is the oracle's
code, with absolute world `P` from the full inverse VP: section hash → grid index → cell id → table
hash → row → `albedo = asfloat(row.yzw)`, guarded by all three counts being non-zero.

GPU probe (`the_material_table_overrides_the_estimated_albedo`, 64×64, one block id over the four
nodes covering the frame):

```text
gbuffer guides slot=0 64x64 frames=30 | albedo(INPUT) encMean=0.691 encMax=0.691 linMean=0.500
  linRGB=0.250/0.500/0.749 cover=100.0% | normals meanNdotL=1.000 pos=100.0% rough mean=0.70 …
provenance: … labpbr=REAL(rows=1, glass=0) depth=REAL motion=MISSING …
validation: corruption=0 error=0 warning=0 info=0 message=0 unknown=0 samples=0 clean=true
dred: armed breadcrumbs=0 pagefault=none
```

The five bands all read `alb=0.691` = `mean(sqrt(0.25, 0.5, 0.75))` and the linear albedo is
exactly the table row `0.250/0.500/0.749` (half rounding), not the illuminant estimate `0.341` the
material-less probe produces.

### 18.3 Block lights (`rt::lights`, radiance `t2/t3`)

`LightStore` mirrors `rtx_lights.h`: 256 × 8 floats, a cap, the camera-centred 16³ grid of 8-block
cells with 24 candidates/cell. `build_grid` returns the shader payload: `LightData` 2 `float4` per
light (`pos.xyz,range` / `rgb,intensity`, zero beyond count) and `LightGrid` 4096 counts +
4096×24 indices. `RadiancePipeline` owns **three** pairs of UPLOAD buffers (the oracle's
`gLightBuf[slot]`), so a frame's upload cannot overwrite data an in-flight `DispatchRays` from the
previous ring slot still reads; `upload_lights(set, payload)` writes the mapped buffers and records
`lights`/`gridStored` for the evidence.

`dx12RtDispatchRadiance` builds the grid from the camera xyz Java already passes (the same values it
writes to `CameraPosition`, so the grid origin matches the shader), uploads the payload into
`descriptor_set(context)`'s buffers and dispatches. `PassParams.w` is written by Java from
`dx12RtxLightsCount`; the ABI keeps that count exact (0 when the feature is off). An empty store
leaves the zeroed buffers bound and logs `lights=0`.

GPU evidence is in §12 (four lights raise the shadowed band and `maxLum 1.011 → 1.151`,
`lights=4 gridStored=500`, validation/DRED clean). The ABI probe additionally pins
`[dx12-rtx] lights config: enabled=1 max=256`, `[dx12-rtx] lights buffer: count=1 …` and the clear
on disable.

### 18.4 Client RT measurement plan (do not launch from an agent)

The probes prove mechanisms on synthetic scenes; the client lane is the acceptance gate. The
measurement plan (W4.9/`dx12host` + the factory client tier):

1. **Materials/glass** — one pose over a glass-heavy build; require
   `[shaderpack] RT material grid uploaded: … sections=… filled=… roundTrip=…` (Java),
   `[rt-materials] table uploaded: entries=… glass=…`, `[rt-glass] collected: triangles>0
   sections>0`, `dx12RtGlassMask` coverage > 0 in the driver's `glass mask covered=… px` line, and
   `MASK GBUFFER … labpbr=REAL(rows=…, glass=…)` in `latest.log`. A/B: `rt_lighting=0,1` with the
   same pose must change the guide albedo bands (PGM/5-band readback) and leave the mask path
   unchanged.
2. **Lights** — a torch/lantern room at a fixed pose; require
   `[dx12-rtx] lights: active=N scanned=…` (Java) and `[rt-lighting] lights: count=N gridStored=M`,
   `radiance=…` bands increasing with `rtx_lights=0→1`, `meanRaw`/coverage within the §8 gate, and
   0 device-removal/validation errors. Toggle `rtx_lights` live (bench row) to confirm the store
   clears and `PassParams.w`/evidence follow.
3. **No regressions** — the §5 harness lines (`[rt-shadow] ok`, `[rt-hand] ok depth=REAL mv=REAL`,
   `[dx12-hud]`, water table, fps) plus `dll-diag-validation.log` totals 0.
4. **W4.11** — the FSR Ray Regeneration family (`dx12RtDenoise*`) is W5; `dx12RtHandDenoiseMeasure`
   can return the §17.3 probe summary as a string once `dx12host` owns the offscreen harness.

### 18.5 Implemented vs deferred

**Implemented:** material table/grids/hashes/flags through the ABI into the scene and the G-buffer's
`t5..t9`; glass classification in both Java arrival orders with non-empty `dx12RtGlassMask`; 256-light
store, camera-centred grid, per-ring-set radiance uploads and the real `PassParams.w` count;
CPU/GPU evidence above.

**Deferred:** `dx12RtDenoise*` (W5), `dx12RtHandDenoiseMeasure` (optional string harness), Stage-2
LabPBR (sidecar roughness/normal, primary-hit normals), the client measurement itself (§18.4), and
the W2 gaps noted in §14. No new W2 gap was introduced: the structured-buffer SRV path, UPLOAD
`Buffer::map`/`unmap` and `device.wait_idle` covered every upload.

**Known parity hazard (reported, not hidden).** The G-buffer's material buffers are rewritten **in
place** when the scene revision changes, exactly like the oracle's `gMaterialGpu` UPLOAD buffers. A
chunk material-grid upload that lands while the previous frame's guide dispatch is still reading the
same buffer can tear that one frame's albedo. The safe fix is per-descriptor-ring-set material
buffers (as the radiance lights already are) or a retire-and-replace allocation; it costs 3× the
grid memory (up to ~24 MiB at 512 sections), so it is deferred to the Stage-2 material slice rather
than mixed into this landing.
