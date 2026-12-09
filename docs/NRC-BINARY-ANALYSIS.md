# AMD FidelityFX Radiance Caching 0.9.0 — binary analysis & undocumented buffer contract

**Target:** `tools/fsr-sdk-2.4/signedbin/amd_fidelityfx_radiancecache_dx12.dll`
size 800 528 B, sha256 `c87394ebf928e681cd66bea3a3a90e9ce43d0b8682fc8a404ba4512b38d88f50`,
Authenticode-valid, PE timestamp `0x6ADB3CD2` (Fri 23 Oct 2026 17:54:10 UTC), checksum `0xC4DC9`,
PDB path `X:\amdinternal\radiancecache\dx12\x64\Release\amd_fidelityfx_radiancecache_dx12.pdb`
(GUID `1BD6A121-62B3-4902-BAC7-F43F091916CF`, age 1).

**Scope compliance:** everything below is offline static analysis plus probes run in *my own*
process (own D3D12 device, own ffx context, own command queue). The Minecraft client was not
launched, attached to, or modified; no game source file was touched. All scratch code lives in
`.tmp/nrc-bin/`.

**Confidence labels** used throughout: `PROVEN` (directly observed, reproducible),
`STRONG-EVIDENCE` (multiple independent observations / authoritative static source, not directly
probed), `SPECULATION` (hypothesis, explicitly labelled).

---

## 0. Headline results

1. **`predictionInputs` = `struct.NrcInput`, 44 bytes/sample.** Field offsets are read straight out
   of the embedded DXIL: `position` 0, `normal` 12, `viewDir` 20, `diffuseAlbedo` 28, `roughness` 40. `PROVEN`
2. **`predictionOutputs` = `struct.NrcOutput`, 12 bytes/sample** = one `float3 radiance`
   (store mask `i8 7`, i.e. the 4th float is *not* written). `PROVEN`
3. **`sampleCounters` = 2 × `uint32`**: `[0]` inference counter, `[1]` training counter. Cleared on
   the GPU by a dedicated 32-thread shader keyed by the two CLEAR flags. `PROVEN`
4. **The "10–20 % non-determinism" was a caller-side artefact — it is fully eliminated.** The provider
   takes the element stride and capacity from `FfxApiResource.description.stride` /
   `.size`, *not* from the resource. The previous harness left `description.stride = 1`
   (because D3D12 requires `D3D12_RESOURCE_DESC.Height == 1` for buffers, and
   `ffxApiGetResourceDX12()` copies `Height` into `description.stride`). With `stride = 1` every
   sample's 12-byte store overlaps its neighbours and the surviving bytes depend on GPU store
   ordering. Set `description.stride = 44 / 12 / 4` and the same 8-dispatch test that used to show
   10–20 % unstable words shows **0 unstable words out of 2 097 150**. `PROVEN`
5. **No flags are needed for determinism** — `CLEAR_ALL_COUNTERS` and `RESET` are irrelevant to it.
   `PROVEN`
6. The provider performs **almost no validation** of the buffer description. The only clean
   `FFX_API_RETURN_ERROR_PARAMETER` I could provoke is a bad `version`; mis-sized/mis-strided
   descriptions are accepted silently and eventually kill the D3D12 device. `PROVEN`
7. The module is **three quarters embedded DXIL**: 11 complete DXBC/DXIL compute containers,
   709 332 B = 97.2 % of `.rdata`. They are *not* encrypted, and `dxc.exe -dumpbin` disassembles
   them completely, including cbuffer and structured-buffer element layouts. `PROVEN`

---

## 1. What the binary reveals structurally

### 1.1 Exports (5, all thin thunks)

| RVA | export |
|-----|--------|
| 0x00B5A0 | `ffxConfigure` |
| 0x00B630 | `ffxCreateContext` |
| 0x00B830 | `ffxDestroyContext` |
| 0x00B8F0 | `ffxDispatch` |
| 0x00B920 | `ffxQuery` |

`ffxDispatch` is a pure vtable forwarder — it does no validation of its own:

```
18000B8F0  mov r8,rdx            ; desc
18000B8F3  mov rdx,rcx           ; context
18000B8F6  test r8,r8            ; desc == null ?
18000B8F9  je  18000B912         ; -> return 6 (ERROR_PARAMETER)
18000B8FB  test rcx,rcx
18000B8FE  je  18000B912
18000B900  mov rcx,qword ptr [rcx]   ; *context -> provider object
18000B906  je  18000B912
18000B908  mov rcx,qword ptr [rcx]   ; -> vtable
18000B90B  mov rax,qword ptr [rcx]
18000B90E  jmp qword ptr [rax+38h]   ; Dispatch(...)
```

So every null/`*context==null` case returns exactly `6` and nothing else is checked before the
provider object sees the descriptor. `PROVEN` (dumpbin `/disasm`).

### 1.2 Imports — the determinism-relevant part

| DLL | imports |
|-----|---------|
| `dxgi.dll` | `CreateDXGIFactory2` (only) |
| `MSVCP140.dll` | `_Mtx_lock/_Mtx_init_in_situ/_Mtx_unlock`, `?_Throw_Cpp_error`, `?_Xlength_error` |
| `VCRUNTIME140*.dll` | C++ EH, `memcpy/memmove/memset/memcmp`, `sqrtf` |
| `KERNEL32.dll` | `OutputDebugStringW`, `IsDebuggerPresent`, `QueryPerformanceCounter`, SRW locks / condition variables, `GetProcAddress`, … |
| CRT | `malloc/calloc/free`, `wcscpy_s`, `strncpy_s`, `wcstombs_s`, `__stdio_common_vswprintf_s` |

Notable absences, all significant:

* **No `d3d12.dll` import at all** — the provider never links D3D12 helpers; it only uses COM
  vtables through the `ID3D12Device*` handed to it in `ffxCreateBackendDX12Desc`.
* **No `CreateThread` / `_beginthreadex`** → no worker threads.
* **No `CreateEventW` / `WaitForSingleObject`**, and no `CreateFence` vtable slot is called
  (`call qword ptr [rax+118h]`, the `ID3D12Device::CreateFence` slot, occurs **0** times in the
  whole `.text`). Without a fence + OS event the provider cannot synchronise a queue of its own.

⇒ `STRONG-EVIDENCE`: **the provider records exclusively into the caller's command list.** There is
no hidden async queue, so the previous "non-determinism" could never have been a cross-queue race.

### 1.3 Strings of interest (ASCII, `.rdata`)

Shader/resource reflection names (these are the provider's own identifier names, and they are what
identifies each embedded kernel):

```
0x0BC0D8 g_NrcSelfTrainOutputBuffer     0x0BC0F8 g_NrcTrainOutputBuffer
0x0BC110 g_NrcSelfTrainInfoBuffer       0x0BC130 g_NrcCounter
0x0BC170 TrainInput                     0x0BC180 ExpectedOutput
0x0BC1A8 OutputBuffer                   0x0BC1B8 rw_nrc_input_debug_albedo
0x0BC1D8 rw_nrc_input_debug_normals     0x0BC1F8 rw_nrc_input_debug_viewdir
0x0BC218 rw_nrc_output_debug            0x0BC260 CountersConstants
0x0BC290 AmdExtD3DShaderIntrinsicsUAV   0x0BC2C0 targetBuffer
```

Host-side / provider-side:

```
0x00CDB8 FFX_EFFECT_NRC                 0x00D170 AmdExtD3DCreateInterface
0x0BDA2A amd_fidelityfx_radiancecache_dx12.dll
0x0BDA5D ffxCreateContext               0x0BDA80 ffxDispatch     0x0BDA8C ffxQuery
0x0BF688 .?AVffxProvider_NRC@@
0x0BCA20 X:\amdinternal\radiancecache\dx12\x64\Release\amd_fidelityfx_radiancecache_dx12.pdb
```

`0x00D170 AmdExtD3DCreateInterface` + `GetProcAddress` is the AMD shader-intrinsics entry point used
by the WMMA-family kernels (`space2147420894` in their resource tables). `PROVEN`.

**No error/validation strings exist for the buffer layout.** There is no
`"predictionInputs stride"`, no `"sampleCount"`, no `"layout"` message anywhere in the file. The
only validation string the provider can emit is:

```
ffxCreateContextDescRadianceCache version is invalid.
```

(observed once at `0x0B...` and confirmed live — see §3). `.rdata` contains 5 804 ASCII strings and
94 UTF-16 strings; none of them mention stride, alignment or buffer size. `PROVEN` (full string dump
in `.tmp/nrc-bin/out/strings_ascii.txt`).

### 1.4 Embedded shader blobs — 11 of them, plaintext

Scan for the four-character code `DXBC` finds 11 complete DXBC containers with a `DXIL` chunk
(plus `SFI0/ISG1/OSG1/PSV0/STAT/ILDN/HASH`), starting in `.rdata` at file offset `0x00EAD0`.
`dxc.exe -dumpbin` (Windows SDK 10.0.26100.0) reads them all and emits full DXIL disassembly plus
reflection, so nothing is obfuscated. All 11 are compute shaders compiled with
`dxcoob 1.9.2602.24 (d355aa836)` targeting `cs_6_6`.

| # | file off | size | DXIL chunk | sha256 | role (from reflection) |
|---|----------|------|-----------|--------|------------------------|
| 0 | 0x00EAD0 | 3 548 | 1 576 | `1198ba135ad5491fb9f2c3275c2f496bf3d20d6c04d0841451d4956ce8274d2e` | buffer clear (`targetBuffer` float4, cbuffer `elementCount`) |
| 1 | 0x00F910 | 4 652 | 2 120 | `2be648569a9cc5794bd243dd90acefbedd584f74ecc374ea43a421843803aff5` | self-train write-back (`NrcOutput`/`NrcSelfTrainInfo`/counter) |
| 2 | 0x010B50 | 6 548 | 3 488 | `1dd19d502a170a45e57c65986a40415295eb5d4b4533e0d9fe50e618b433b9c9` | optimizer step (`Params`/`ParamsAverage`/`DW`/`MT`/`VT`) |
| 3 | 0x0124F0 | 106 572 | 103 112 | `86c7d14864d59bc1ae84aee2554785e30b8b309c23655e6cdabe0c0afc3c2888` | inference **with hash grid** + AMD shader intrinsics |
| 4 | 0x02C580 | 116 732 | 113 972 | `9ce34d88c95bac4827199aaef2f1141eee11c0a66d0ccdb77b4c587594f25fb0` | inference (`Input` → `Output`, weights from `ParamsAverage`) |
| 5 | 0x048DE0 | 3 004 | 1 356 | `8f4dc1a15de222f4e60d3d2a7bde18a9e5193c35bee91cf8b28c7753f15c4730` | buffer clear variant (128 thr) |
| 6 | 0x0499B0 | 5 756 | 2 720 | `2c48e534c98e9e3a94eca2fd76733849bc5d6b4fc7ec0aaf1a0ca3ddb5f00e4e` | debug visualise + per-pixel info |
| 7 | 0x04B0B0 | 6 512 | 3 468 | `51604bf6b2215ee7c1a183b362abc9189a44d62df98c1950555fcd6321d5f871` | optimizer step (variant of #2, 64 thr) |
| 8 | 0x04CA40 | 3 696 | 1 660 | `d90edadb2b690e697153fba927486f906501f1254ec068d17cbe3b71a6437a4a` | **sample-counter clear** |
| 9 | 0x04D8B0 | 219 624 | 215 008 | `b099e89ee7053a30b68f2bccaee30f53f1f7de1abe1245fda7e3a5b3c803bc13` | training with hash grid (backward, 801 atomics) |
| 10 | 0x083350 | 232 688 | 229 012 | `039c9d55e6ed57d793589c3b2e1ac242fc1812a281dcd2c427d66c888e2836fa` | training (backward, 1 281 atomics, 64 thr) |

Total 709 332 B = **97.2 % of the 729 600 B `.rdata`**; `.text` is only 48 KB. Blobs 3/4/9/10 are
large because the MLP is fully unrolled (blob 4 alone has 1 012 `dx.op.dot4` and 406 distinct
`RWStructuredBuffer<half4>` weight loads; blob 10 has 1 012 `dot4` and 1 281 `atomicBinOp`).

Extraction recipe (reproducible):

```
python .tmp/nrc-bin/scan.py            # PE map, DXBC scan, strings
python .tmp/nrc-bin/extract_blobs.py   # writes out/blobs/blobNN_offs.dxbc
dxc.exe -dumpbin out/blobs/blobNN.dxbc > out/blobNN.dump.txt
```

`PROVEN`.

### 1.5 The internal buffer set (not exposed to the caller)

Reflection of blobs 3/9/10 shows the provider keeps its own state in registers the caller never
sees: `Weights` (`texture byte`, t17), `HashGrid` (`half4`, t18), `Params`/`ParamsAverage` (`half4`),
`DW` (int), `MT`/`VT` (`float4`), plus an `AmdExtD3DShaderIntrinsicsUAV` in a vendor space. That is
why the public descriptor only has five buffers. `PROVEN`.

---

## 2. The proven buffer contract

Everything in this table is *simultaneously* confirmed by the DXIL reflection **and** by an
input-sensitivity measurement in my own process.

| descriptor member | element type | size / stride | count | notes |
|---|---|---|---|---|
| `predictionInputs` | `struct NrcInput` | **44 B** | ≥ `roundUp128(maxInferenceSampleCount)` | see field table |
| `predictionOutputs` | `struct NrcOutput` | **12 B** | `min(roundUp128(max), floor(description.size/description.stride))` | `float3 radiance`, 4th float untouched |
| `sampleCounters` | `uint32` ×2 | **4 B** | 2 | `[0]` inference, `[1]` training |
| `trainInputs` | `struct NrcInput` | **44 B** | same as predictionInputs | `STRONG-EVIDENCE` (reflection only) |
| `trainTargets` | `struct NrcOutput` | **12 B** | same | `STRONG-EVIDENCE` (reflection only; read-only in the training kernels) |

`roundUp128(x) = 128 * ceil(x / 128)` — see §2.3.

### 2.1 `struct NrcInput` — 44 bytes (DXIL: `%struct.NrcInput`)

```
offset  size  field              HLSL declaration
     0    12  position           float3
    12     8  normal             float2
    20     8  viewDir            float2
    28    12  diffuseAlbedo      float3
    40     4  roughness          float
                                total 44, natural packing (no padding)
```

The shader declares `StructuredBuffer<NrcInput>` bound as a *typed structured buffer SRV* with
`ResourceProperties { i32 524, i32 44 }` — the `44` is the structure stride the driver must be given.
`rawBufferLoad` field offsets observed in the IR: `elementOffset` 0 (mask 7 = position.xyz),
12 (mask 3 = normal.xy), 20 (mask 3), 28 (mask 7), 40 (mask 1). `PROVEN`.

Note the *unusual* shape: `normal` and `viewDir` are **float2**, not float3. Any integration that
assumes 12-byte vectors gets a 44→64-byte stride mismatch.

### 2.2 `struct NrcOutput` — 12 bytes

```
offset  size  field
     0    12  radiance  (float3)
```

Written by `dx.op.rawBufferStore.f32(..., index, elementOffset=0, v0, v1, v2, undef, mask=i8 7,
alignment=4)` — the 4th component is deliberately **not** stored, so a 16-byte-stride assumption
leaves 4 bytes of the caller's buffer untouched per sample. `PROVEN`.

### 2.3 Element counts

Two independent clamps, both measured:

**(a) Capacity is rounded up to a multiple of 128.**

| `maxInferenceSampleCount` | records written | bytes |
|---|---|---|
| 1, 63, 64, 127, 128 | 128 | 1 536 |
| 129, 200, 255, 256 | 256 | 3 072 |
| 257 | 384 | 4 608 |
| 1 000 | 1 024 | 12 288 |

i.e. `roundUp128(max)`. `PROVEN` (8-point sweep, `.tmp/nrc-bin/out/det_m*.txt`).

**(b) The provider clamps to what the *description* claims is available.**

With `maxInferenceSampleCount = 64` (capacity 128 records) and `predictionOutputs.description.stride = 12`:

| `description.size` | records written |
|---|---|
| 8 388 608 (real) | 128 (= capacity) |
| 4 096 | 128 (= capacity) |
| **768** | **64** (= 768/12) |

So `records = min(roundUp128(max), floor(description.size / description.stride))`. Confirmed at the
top end too: with the 8 MiB probe buffer and `maxInferenceSampleCount = 1 658 880` the provider wrote
exactly `floor(8388608/12) = 699 050` records = **2 097 150 words**, and stopped. `PROVEN`.

`STRONG-EVIDENCE` for the input side: the same count is used for reads, so
`predictionInputs.description.size` should be ≥ `roundUp128(max) * 44`.

### 2.4 `sampleCounters` semantics (shader blob 8, `CountersConstants`)

The clear kernel is 32 threads and only thread 0 acts:

```
cbuffer CountersConstants { struct ClearCountersConstants {
    int clearInference;   // offset 0
    int clearTraining;    // offset 4
} ... };

if (threadId == 0) {
    if (clearInference) g_NrcCounter[0] = 0;   // rawBufferStore.i32 idx 0, mask 1
    if (clearTraining)  g_NrcCounter[1] = 0;   // rawBufferStore.i32 idx 1, mask 1
}
```

Measured with `description.stride = 4` and counters preloaded `{9, 5}`:

| dispatch flags | counters after |
|---|---|
| `INFERENCE` | `{9, 5}` |
| `INFERENCE │ CLEAR_INFERENCE_COUNTER` | `{0, 5}` |
| `INFERENCE │ CLEAR_TRAINING_COUNTER` | `{9, 0}` |
| `INFERENCE │ CLEAR_ALL_COUNTERS` | `{0, 0}` |
| `RESET` only / flags `0` / `TRAINING` only | `{9, 5}`, and **0 words** written to `predictionOutputs` |

`PROVEN`. (The earlier, contradictory observation — `TRAINING│CLEAR_TRAINING` clearing index 0 — was
another symptom of the `description.stride = 1` bug: with a 1-byte stride the two 4-byte counter
stores overlap.)

Two further measured facts about the counters:

* **The inference write extent is completely independent of `sampleCounters[0]`.** Counter values
  0, 1, 2, 3, 5, 8, 16, 32, 64, 100, 128, 255, 256 and 1000 all produced the identical 768-word
  write region at `maxInferenceSampleCount = 256`. The provider dispatches over its full (rounded)
  capacity every time. `PROVEN`. ⇒ do **not** expect the counter to trim the dispatch.
* Nothing in the module ever *increments* the counters on the GPU — consistent with the shader
  inventory (the only `g_NrcCounter` writers are blob 1 (self-train), blob 8 (clear) and the
  training kernels). `PROVEN`.

### 2.5 Input-sensitivity evidence chain (one-hot sweep, deterministic configuration)

`maxInferenceSampleCount = 64`, `description.stride = 44/12/4`, 3-run stable baseline, 1.0f one-hot
per word, comparing only words that are bit-identical across all baselines. Output-word indices are
the flat `uint32` index into `predictionOutputs`.

| input byte offset | input record / field | output words that changed |
|---|---|---|
| 28 | rec 0 `diffuseAlbedo.x` | 0, 1 |
| 32 | rec 0 `diffuseAlbedo.y` | 1, 2 |
| 36 | rec 0 `diffuseAlbedo.z` | 0, 1, 2 |
| 72 | rec 1 `diffuseAlbedo.x` (44+28) | 3, 4 |
| 76 | rec 1 `diffuseAlbedo.y` (44+32) | 4, 5 |
| 80 | rec 1 `diffuseAlbedo.z` (44+36) | 3, 4, 5 |
| 116 | rec 2 `diffuseAlbedo.x` (88+28) | 6, 7 |
| 120 | rec 2 `diffuseAlbedo.y` (88+32) | 7, 8 |
| 124 | rec 2 `diffuseAlbedo.z` (88+36) | 6, 7, 8 |
| 160 | rec 3 `diffuseAlbedo.x` (132+28) | 9, 10 |
| 164 | rec 3 `diffuseAlbedo.y` (132+32) | 10, 11 |
| 168 | rec 3 `diffuseAlbedo.z` (132+36) | 9, 10, 11 |

Four consecutive records, live offset `+28/+32/+36` inside each, output block `3j..3j+2` for input
record `j`. That is a 44-byte input period and a 12-byte output period, independently of the DXIL
reading. `PROVEN`.

Control experiment that makes the same point negatively: forcing `predictionInputs.description.stride = 1`
while keeping `predictionOutputs.description.stride = 12` collapses the mapping — a one-hot at byte 32
then perturbs 16 different output words, and a one-hot at byte 36 perturbs 28. `PROVEN`.

Field sensitivity is magnitude-dependent (this is a real network, not a linear filter):

* at **1.0f**, only `diffuseAlbedo.xyz` (bytes 28/32/36) is live;
* at **120.0f**, bytes 12/16/20/24 (`normal.xy`, `viewDir.xy`) and 40 (`roughness`) additionally
  become live;
* **`position` (bytes 0–11) is never live**, at either magnitude. `PROVEN` for this configuration
  (zero sample counters, inference only, untrained network). Plausible reading — `SPECULATION`:
  position only feeds the internal hash-grid lookup, which is empty/unpopulated when no training
  pass has run, so it never reaches the MLP.

---

## 3. Layout-revealing validation behaviour (exact calls and codes)

All of these are `ffxCreateContext` / `ffxDispatch` from my own process with
`ffxConfigure(GlobalDebug, VERBOSE)` installed, so provider messages come back through
`ffxApiMessage`. Probe mode names refer to `.tmp/nrc-bin/nrcprobe.cpp`.

### 3.1 `ffxCreateContext` does validate the version

| desc | result | provider message |
|---|---|---|
| `version = 0x00009000` (`FFX_RADIANCECACHE_VERSION`) | `FFX_API_RETURN_OK` (0) | – |
| `version = 0` | **`FFX_API_RETURN_ERROR_PARAMETER` (6)** | `ffxCreateContextDescRadianceCache version is invalid.` |
| `version = 0x00FFFFFF` | **`FFX_API_RETURN_ERROR_PARAMETER` (6)** | same |

`PROVEN`. This is the only field I found the provider validating.

### 3.2 `maxInferenceSampleCount` has no upper bound

Accepted with `FFX_API_RETURN_OK`: `1`, `0`, `0x7FFFFFFF` (2 147 483 647) and **`0xFFFFFFFF`**.
`maxTrainingSampleCount = 0` is accepted; `maxInferenceSampleCount = 0` with
`maxTrainingSampleCount = 64` is accepted. There is no error boundary to exploit — the provider does
not allocate per-sample host memory, so absurd values cost nothing until dispatch. `PROVEN`.

`FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA` (flag bit 0) is accepted and returns OK on this machine
(RX 9070 XT, SM 6.8) — i.e. on this driver the WMMA request does **not** produce the
`ErrorParameter` the header documents. An undefined flag bit (bit 1) is silently ignored. `PROVEN`.

### 3.3 `ffxQuery` — what the provider answers

```
ffxQuery(nullptr, {type=4 /*GET_VERSIONS*/, createDescType=FFX_API_CREATE_CONTEXT_DESC_TYPE_RADIANCECACHE,
                   device=ID3D12Device*})
   -> FFX_API_RETURN_OK, count = 1, versionIds[0] = 0xAAD1A2CE00009000, versionNames[0] = "0.9.0"
ffxQuery(&ctx, {type=6 /*GET_PROVIDER_VERSION*/}) -> FFX_API_RETURN_NO_PROVIDER (4)
```

`0xAAD1A2CE00009000` is the same constant the module stamps into its own global in `.text`
(`mov rax, 0AAD1A2CE00009000h` at `18000103C`), and `0x9000` is `FFX_RADIANCECACHE_VERSION`.
**There is no `GetInputLayout` / `GetMemoryUsage` / per-buffer-size sub-query.** The only query the
provider implements is version enumeration. `PROVEN` — so no layout leaks through `ffxQuery`.

### 3.4 `ffxDispatch` does *not* validate the buffer description

`FfxApiResource` is 48 bytes (`void* resource; {type, format, size, stride, alignment, mipCount,
flags, usage}; uint32 state;`). `ffxApiGetResourceDX12()` fills `description.stride` from
`D3D12_RESOURCE_DESC.Height` — and D3D12 **requires `Height == 1` for buffers**
(`CreateCommittedResource` returns `E_INVALIDARG 0x80070057` for `Height = 44`, measured). So a
correctly-created structured buffer always reports `stride = 1` unless the caller overwrites the
field by hand. That is precisely the trap the earlier harness fell into.

Sweep of app-supplied `description.stride` (resources themselves all 4 MiB / 8 MiB, `Height = 1`),
`maxInferenceSampleCount = 64`:

| in / out / counters stride | dispatch result | words written |
|---|---|---|
| untouched (1 / 1 / 1) | OK | 34 |
| **44 / 12 / 4** | OK | **384** (= 128 records × 12 B) |
| 1 / 1 / 1 | OK | 34 |
| 0 / 12 / 0 | OK | 384 |
| 44 / 0 / 0 | OK | 34 |
| 12 / 44 / 8 | OK | 384, 3 words per 44-byte slot, gaps left as sentinel |
| 88 / 24 / 8 | OK | 384, 3 words per 24-byte slot |
| 4 / 8 / 16 | OK | 257 |
| 0xFFFFFFFF / 0xFFFFFFFF / 0xFFFFFFFF | **device lost** | – |

`PROVEN`. Interpretation: `stride` is *consumed* (it changes the layout, it is never rejected),
`size` is *consumed* (it clamps the record count, §2.3b), and no value in range produces a clean ffx
error code.

**`description.size = 1` and `description.stride = 0xFFFFFFFF` kill the device.** Observed as
`DXGI_ERROR_DEVICE_REMOVED (0x887A0005)` on the next D3D12 call, with
`ID3D12Device::GetDeviceRemovedReason() = 0x887A0001 (DXGI_ERROR_INVALID_CALL)` — and **no ffx
return code at all**, because the dispatch itself had already returned `FFX_API_RETURN_OK`.
`PROVEN` (observed twice, `.tmp/nrc-bin/out/sizedesc*.txt`, `stride64b.txt`). The exact field value
that trips it was not isolated to a single case — the removal surfaces one call later than the
offending dispatch — so the *cause* is `SPECULATION` (an out-of-range element count / view derived
from the app description producing an invalid GPU access), while the *observation* is `PROVEN`.

### 3.5 Two operational facts worth knowing

* **First `ffxCreateContext` in a fresh process takes ~19 s** (PSO compilation for the unrolled
  kernels); every subsequent context in the same process takes 15–31 ms.
* `ffxDestroyContext` always returns OK and logs `Bye, NRC Destroy Context!`.

---

## 4. The non-determinism — cause and elimination (highest-value result)

### 4.1 What it looked like

With the previous harness (`D3D12_RESOURCE_DESC.Height = 1` → `description.stride = 1` for all five
buffers), two identical inference dispatches differ in a handful of words, and *which* words differ
changes from run to run. My reproduction at `maxInferenceSampleCount = 256`:

* 20 identical dispatches → only **3 distinct output images**, occurring 11 / 6 / 3 times, never
  settling into a fixed point;
* the unstable words are always at flat word index ≡ 0 or 1 (mod 8), i.e. **byte offset ≡ 0 mod 32**,
  starting at byte 32 — never in the first 32 bytes;
* the toggling values are always the same small set of floats (`0x3d22c000` 0.0397,
  `0x3cdac000` 0.0267, `0x3d1dc000` 0.0385).

That "8-byte pair at 32-byte stride" signature is the fingerprint of **12-byte stores injected at a
1-byte stride**: record *k* lands at bytes `[k, k+12)`, so `256` records cover bytes `[0, 268)` and
every byte is covered by up to 12 different threads — the byte that survives is whichever store
retired last. The 32-byte period of the *observed* instability is a secondary effect; the most
likely mechanism is D3D12's 32-byte partial-sector write granularity (byte-masked writes into one
sector from many lanes need a read-modify-write, so the result depends on arrival order at sector
boundaries). `SPECULATION` for the mechanism; `PROVEN` for the observation, and the cause is
settled by the fact that fixing the stride removes every trace of it (§4.2).

Symmetrically, the previously reported "write extent = `2 + max(32, maxInference/4)` words" is the
union of those overlapping stores: `capacity + 12` bytes ≈ `cap/4 + 3` words, with the final partial
word not registering against the sentinel. Measured extents at stride 1: max 64 → 34 words
(35 predicted), max 256 → 66 (67 predicted), max 1 658 880 → 414 722 (414 723 predicted). `PROVEN`
— and the unstable words are always at byte offset ≡ 0 mod 32, never inside the first 32 bytes.

### 4.2 The fix — three lines, no flags

```
// before dispatch, in your own FfxApiResource copies:
predictionInputs .description.stride = 44;
predictionOutputs.description.stride = 12;   // and .size >= records*12
sampleCounters   .description.stride = 4;
```

`ffxApiGetResourceDX12()` returns `description.stride = 1` for any legally-created buffer, so the
caller **must** overwrite it (or fill `FfxApiResource` by hand). Nothing else changed.

Measured after the fix, same test, 8 identical dispatches:

```
written words=768 first=0 last=767 (=3072 bytes)
unstable words overall=0 ; within written extent=0 of 768 (0.0%)
stable words: n=768 distinct=3 finite=768 min=0.0267029 max=0.0397339
```

and at the largest configuration (8 MiB probe window, `maxInferenceSampleCount = 1 658 880`):

```
written words=2097150 first=0 last=2097149 (=8388600 bytes)
unstable words overall=0 ; within written extent=0 of 2097150 (0.0%)
```

**Zero non-determinism across 2 097 150 words.** `PROVEN`.

### 4.3 What is *not* needed

| candidate | verdict |
|---|---|
| `FFX_RADIANCE_CACHE_RESET` | not needed — 6 identical dispatches with `INFERENCE│RESET` also give 0 unstable words, and 8 identical dispatches with plain `INFERENCE` already give 0 |
| `CLEAR_ALL_COUNTERS` | not needed (it only affects the two counter words) |
| `INFERENCE` in a separate submission per frame / extra fences | not needed; ordering inside one command list is enough |
| `TAIL_FLUSH` (UAV barrier + COMMON round-trip) or `TAIL_TWOPASS` (copy in a second submission) | not needed; the plain "UAV barrier then copy" tail is already exact |
| the D3D12 debug layer | unavailable on this machine (`D3D12GetDebugInterface` → no debug layer installed), so it could not be used as an `ID3D12InfoQueue` oracle; not needed either |

So the provider is deterministic by construction; the noise was **100 % caller-side**. `PROVEN`.

### 4.4 Consequence for the one-hot sweep

The sweep is unblocked. The protocol that produced §2.5, and that I recommend:

1. `description.stride` = 44 / 12 / 4, `description.size` = real resource size.
2. Take **3 baseline dispatches**; a word is "usable" only if it is bit-identical across all three
   (belt-and-braces — after the fix all words qualify).
3. For each probed input word: dispatch with the word set to the probe value, compare against
   baseline over usable words only, then dispatch a restore.
4. Use ≥ 2 probe magnitudes (1.0 and ≥ 100) — with fp16-ish internal precision, small perturbations
   of low-weight channels can round away entirely and look "dead" (§2.5).

---

## 5. Reference implementation of the contract

For `maxInferenceSampleCount = M`, `maxTrainingSampleCount = T`:

```
roundUp128(x)      = 128 * ((x + 127) / 128)          // integer
capInf             = roundUp128(M)
capTrain           = roundUp128(T)

// required allocations
predictionInputs   : capInf   * 44 bytes   (stride 44)
predictionOutputs  : capInf   * 12 bytes   (stride 12, >= capInf*12 or the write is clamped)
sampleCounters     : 2        *  4 bytes   (stride 4)
trainInputs        : capTrain * 44 bytes   (stride 44)
trainTargets       : capTrain * 12 bytes   (stride 12)   [STRONG-EVIDENCE]

// FfxApiResource
predictionInputs .description = { type=BUFFER, stride=44, size=capInf*44,   usage=UAV }
predictionOutputs.description = { type=BUFFER, stride=12, size=capInf*12,   usage=UAV }
sampleCounters   .description = { type=BUFFER, stride=4,  size=8,           usage=UAV }
// state: FFX_API_RESOURCE_STATE_COMPUTE_READ for inputs/targets, UNORDERED_ACCESS for outputs
```

For a 1715×964 viewport (1 653 260 samples → `roundUp128` = 1 653 376):

```
predictionInputs  = 1 653 376 * 44 = 72 748 544 B  (~69.4 MiB)
predictionOutputs = 1 653 376 * 12 = 19 840 512 B  (~18.9 MiB)
```

i.e. **~90 MiB of caller memory**, not the ~1.6 GiB a 1 KiB/sample guess would have implied.

---

## 6. Claim ledger

| # | claim | confidence |
|---|---|---|
| 1 | 11 plaintext DXBC/DXIL compute containers, offsets/sizes/hashes per §1.4 | PROVEN |
| 2 | `dxc -dumpbin` recovers full reflection incl. element layouts | PROVEN |
| 3 | exports are 5 thunks; `ffxDispatch` forwards through vtable `+0x38` after only null checks | PROVEN |
| 4 | no `d3d12.dll` link, no threads, no fence/event → records only into the caller's list | STRONG-EVIDENCE |
| 5 | `NrcInput` = 44 B with the field table in §2.1 | PROVEN (reflection + one-hot period) |
| 6 | `NrcOutput` = 12 B, `float3`, mask `i8 7` | PROVEN (reflection + write extent = records·12) |
| 7 | `sampleCounters` = 2 × u32, `[0]` inference `[1]` training, cleared per CLEAR flags | PROVEN (shader + 8-case matrix) |
| 8 | record count = `min(roundUp128(M), floor(size/stride))` | PROVEN |
| 9 | inference write extent ignores `sampleCounters[0]` | PROVEN (14-point sweep) |
| 10 | stride/size are consumed from `FfxApiResource.description`, never validated | PROVEN |
| 11 | non-determinism was caused by `description.stride = 1` (overlapping stores) | PROVEN |
| 12 | setting strides 44/12/4 makes the provider bit-deterministic (0/2 097 150 words) | PROVEN |
| 13 | no flag (`RESET`, `CLEAR_*`) is needed for determinism | PROVEN |
| 14 | `version` is the only validated create-context field (`ERROR_PARAMETER` 6) | PROVEN |
| 15 | `maxInferenceSampleCount` has no upper-bound validation (u32 max accepted) | PROVEN |
| 16 | `TRY_FORCE_WMMA` succeeds on this machine despite the header's documented failure | PROVEN |
| 17 | only `ffxQuery` supported is GET_VERSIONS → `0xAAD1A2CE00009000` / `"0.9.0"` | PROVEN |
| 18 | bad `description.size`/`stride` → device removed (`0x887A0005`, reason `0x887A0001`), no ffx code | PROVEN (observation); cause SPECULATION |
| 19 | `trainInputs` = 44 B `NrcInput`, `trainTargets` = 12 B `NrcOutput` | STRONG-EVIDENCE |
| 20 | `position` never reaches the MLP in the untrained / zero-counter configuration | PROVEN (measured); explanation SPECULATION |
| 21 | internal `Weights`/`HashGrid`/`Params`/`DW`/`MT`/`VT` are provider-owned, not caller-visible | PROVEN |

---

## 7. Artefacts

Everything below was produced by this analysis and is safe to re-run.

```
.tmp/nrc-bin/scan.py                  PE section map, DXBC/DXIL scan, ASCII+UTF-16 string dump
.tmp/nrc-bin/extract_blobs.py         extracts the 11 containers to out/blobs/
.tmp/nrc-bin/summarize.py             dxc-dump summariser -> out/shader_summary.json
.tmp/nrc-bin/opcount.py               per-blob stride/op tally
.tmp/nrc-bin/dis.py                   dumpbin /disasm slicer (slice / xrefs / calls / grep)
.tmp/nrc-bin/tally_vtables.py         indirect-COM-call tally (used to prove "no fence/queue")
.tmp/nrc-bin/nrcprobe.cpp             the standalone probe (modes: info det extent stride
                                      sizedesc size flags onehot height)
.tmp/nrc-bin/out/disasm.txt           full .text disassembly (911 KB)
.tmp/nrc-bin/out/strings_ascii.txt    5 804 ASCII strings with file offsets
.tmp/nrc-bin/out/strings_utf16.txt    94 UTF-16 strings
.tmp/nrc-bin/out/blob*.dump.txt       dxc -dumpbin output (incl. full DXIL IR)
.tmp/nrc-bin/out/det_*.txt            determinism runs (legacy vs. fixed strides)
.tmp/nrc-bin/out/extent_fixed.txt     counter sweep
.tmp/nrc-bin/out/stride64b.txt        description.stride sweep
.tmp/nrc-bin/out/oh_v1.txt / oh_v120.txt / onehot44.txt   one-hot sweeps
.tmp/nrc-bin/out/sizedesc3.txt        description.size clamp + device-loss case
```

Reproduce the two decisive experiments:

```
cd .tmp\nrc-bin\out
nrcprobe.exe det  256 8          REM 0 unstable words out of 768  (after the stride fix)
nrcprobe.exe stride 64           REM description.stride sweep, shows 34 vs 384 words
nrcprobe.exe onehot 64 44        REM 44-byte input period, 12-byte output period
```
