# RT.md — W4 ray tracing: the DXR smoke milestone (W4.0)

Status: **W4.0 deliverable.** Implementation: `renderer/crates/rt/src/dxr/**`, wired to the ABI by
`renderer/crates/native/src/{bridge,state}.rs`. Contract sources: `PORTING-MANIFEST-rt.md`
§0–§2, the frozen oracle `native/src/dx12_raytracing.cpp` (tag `cpp-reference-2026-12-13`) and
`native/src/dx12_rt_scene.cpp` (RTPSO/SBT/dispatch/readback), plus the W2 layers in
`DEVICE.md`, `COMMAND.md`, `CONTRACTS.md`.

This is the first **real** hardware ray-tracing execution in the Rust rewrite. It replaces the
W3 notice behind `dx12RunDxrSmokeTest` with a full path: runtime DXC compile → BLAS → TLAS →
RTPSO → SBT → `DispatchRays` → queue-fence wait → readback classified against an analytic model.
No Minecraft client is involved: the evidence in §7 is an offscreen `cargo test` probe under a
factory GPU lease.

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

**Deferred (unchanged by this milestone, in manifest order):**

* **W4.1 `accel` / scene upload** — `rtUpdateSection`/`rtRemoveSection`/`rtBuildScene`, the 26.4
  packed-face decoder (`packed_vertex` is already ported), the retire queue (8 frames + current
  fence + newer TLAS serial), water TLAS, the 4-slot TLAS family, `tlasFail` stats.
* **W4.2 `rtpso`** — the three shipped signatures (mask `b0/t0/t1/u0`, radiance, reflections),
  the real HLSL artifacts through `redstone-shaders`, the embedded-DXIL fallback decision.
* **W4.3 `sun_mask`** — RGBA16F visibility dispatch, sky sentinel, 5-band stats + PGM.
* **W4.6 `glass`**, **W4.7 `gbuffer`**, **W4.8 `hand_denoise`**, **W4.4 `radiance`**,
  **W4.5 `reflections`**, **W4.10 `lights`**, **W4.11 ABI wrappers for the RT exports**.
* **W4.9 `dx12host` measure harness** — the smoke probe currently lives in `redstone-rt`'s
  integration tests because `renderer/tools/dx12host` was outside this task's write scope; moving
  it is a one-line `--dxr-smoke` subcommand plus a call to `redstone_rt::dxr::run_smoke`.
* **Denoise chain** (`rt_denoise`, `rt_hand_denoise`, RR) — W4.8/W5.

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

## 8. W2 gaps (reported, not edited)

1. **Acceleration-structure resources.** `Buffer`/`BufferUsage` cannot express the AS creation state
   (`RAYTRACING_ACCELERATION_STRUCTURE`) and D3D12 forbids transitioning into it. Needed: a
   `BufferUsage::RAYTRACING_ACCELERATION` (ALLOW_UNORDERED_ACCESS + initial AS state), or a small
   `gpu::accel` creation path. Until then `rt::dxr::AccelerationStructure` owns the raw call.
2. **No AS SRV writer.** `DescriptorWriter` writes texture/buffer/texel SRVs but not
   `D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE` (resource argument `null`, location in
   the view description). The smoke writes it raw; a `write_acceleration_structure_srv` belongs next
   to the other writers.
3. **No AS state in the tracker.** `ResourceUse`/`ResourceState` have no AS entry, so the tracker
   cannot see (and must not touch) an AS resource. `finish_list`'s COMMON restore would corrupt an
   AS buffer if it were ever registered.
4. **No global-root-signature builder.** `RootSignature::create_compute` works for the smoke
   (the serialisation is identical), but a DXR pipeline normally wants a plan that names it a global
   signature; the W2 plan vocabulary stops at graphics/compute.
5. **`ShaderTableLayout` is `pub` in `contracts` but not re-exported from `redstone-gpu`'s root**;
   the smoke imports it from `contracts`, which is fine but easy to miss.
6. **`dx12host` has no DXR subcommand** (out of this task's write scope). The probe lives in
   `crates/rt/tests`; see §9.

## 9. Next W4 step

1. **W4.1 `accel` + `scene`**: port `dx12_rt_scene.cpp`'s BLAS/TLAS build and the section upload
   contract on top of this path. The pieces already exist: `packed_vertex` (decoder),
   `BufferDescription` (stride/size), the smoke's build ordering. Add the retire ticket (8 frames +
   current fence + newer TLAS serial), the 4-slot TLAS rotation and the 24-BLAS-per-frame cap, and
   gate on `tlasFail=0`, `rt-shadow BLAS/TLAS built: sections=N built=N tris=…`.
2. **W2 gap 1/2/3** should land before the real scene, otherwise every new RT module re-implements
   the AS resource/described path the smoke documents here.
3. **W4.2 `rtpso`**: move the smoke HLSL (`crates/rt/src/dxr/smoke.hlsl`) and the real RT libraries
   into `redstone-shaders`' artifact catalog (the manifest's §6 build-time DXC decision), with the
   define set as the artifact key and the source SHA-256 in the provenance line. The runtime DXC
   loader here stays as the fallback/diagnostic path.
4. **W4.3 `sun_mask`**: reuse `rtpso::SbtPlan` (64-byte starts), the `ForeignDispatch` recording
   block and the `copy_buffer_to_buffer` readback pattern; target the oracle's
   `rt-shadow ok #N: 857x482 …` line and the raw mask mean 0.696 gate.
5. **W4.9**: add `--dxr-smoke` to `renderer/tools/dx12host` (a two-line call) once that file is in
   scope, so the factory `shader` tier can run the probe without `cargo test`.

## 10. Verification (this task)

From `renderer/` (MSVC resolved like `scripts/build-renderer.ps1`):

```text
cargo fmt --all -- --check                              # clean
cargo check --workspace                                 # clean
cargo test --workspace                                  # all pass; 8 ignored GPU/DXC probes (+3 pre-existing ignored doctests)
cargo clippy --workspace --all-targets -- -D warnings    # clean
.\scripts\build-renderer.ps1                             # release DLL, 199 exports
```

`redstone-rt` now runs 36 unit tests (the packed-vertex port plus the new DXR ones: SBT/descriptor
layout, the analytic ray model, payload codec, DXC search/failure text, instance bitfields, byte
images) and has three ignored probes:
`dxr::tests::dxc_compiles_the_smoke_library_to_a_dxil_container` (CPU, needs DXC) and
`dxr_smoke_probe_requires_a_lease` (GPU lease) in this crate, plus
`redstone-native`'s `state::tests::the_session_dxr_smoke_export_path_returns_a_pass_line` (GPU
lease). The other ignored tests are the pre-existing W2 GPU probes.
