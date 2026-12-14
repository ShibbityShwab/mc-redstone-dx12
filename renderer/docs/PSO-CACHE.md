# PSO-CACHE.md — persistent `ID3D12PipelineLibrary`

Status: **implemented** in `renderer/crates/gpu/src/pso_cache.rs` and wired into the session's
`PipelineCache` (`renderer/crates/native/src/state.rs`). The CPU half is tested; the GPU probe
is committed but **not executed** in this task (no client/GPU). No ABI export changed.

The one-sentence contract: **a graphics PSO is persisted under our `PipelineKey`, but only for
the exact adapter/driver/runtime/SM/compiler/renderer tuple that produced it; a mismatch deletes
the file, and every failure falls back to the in-memory identity cache without failing PSO
creation.**

## 1. Prior art and scope

Adapted from Microsoft's `D3D12PipelineStateCache` sample:

| Source | Pin | Used for |
|---|---|---|
| `Samples/Desktop/D3D12PipelineStateCache/src/PSOLibrary.cpp` | `f07dd946f12850a735847a3eff51e1245a2327aa` | `LoadGraphicsPipeline` → `Create` → `StorePipeline` miss flow; `E_INVALIDARG` as the only miss; duplicate-name `E_INVALIDARG`; per-effect cache |
| `.../src/MemoryMappedPipelineLibrary.cpp` | same | `CreatePipelineLibrary` error policy (`DXGI_ERROR_UNSUPPORTED`, `E_INVALIDARG`, `D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`), blob-lifetime rule, no use after writing the backing memory |
| [CreatePipelineLibrary docs](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device1-createpipelinelibrary) | current | capability and lifetime contract |

License: the sample is MIT; the Rust code is a translation with a different identity scheme
(`PipelineKey`, not effect names) and a different file format (versioned header + atomic
replace, not a memory-mapped pair). The audit that selected this adaptation is
`docs/PRIOR-ART-D3D12-2026-12-14.md` §3.4 (R3).

Scope is **graphics** pipelines. Compute pipelines use `ComputePipeline::create` directly and
have no identity cache today; they are deliberately not persisted (see §8).

## 2. API surface

| Item | Role |
|---|---|
| `PsoCacheVersion` | adapter LUID, driver, runtime, feature level, SM, compiler, renderer, format |
| `PsoCacheConfig` | enable/disable, directory, size cap, eager/interval flush policy |
| `PsoLibrary` | the live `ID3D12PipelineLibrary` plus its owned backing blob and counters |
| `PsoCacheStats` | open/load/store/flush counters readable by a probe |
| `PipelineCache::with_persistent_library(&Device)` | session one-liner; degrades to in-memory |
| `PipelineCache::get_or_create` | unchanged call sites; library hit skips `CreateGraphicsPipelineState` |
| `graphics_library_name(key, with_depth)` | `rr-g<compact-hex>-d` / `-n` |

`PipelineCache` is now a struct with `Deref`/`DerefMut` to the historical
`IdentityCache<GraphicsPipeline>`, so `lookup`/`remove`/`stats`/`clear`/... keep working. The
JNI bridge and all 197 natives / 199 exports are untouched (`gen_abi.py --check` reports
`additions=0`).

## 3. Identity and name stability

`PipelineKey::of(&GraphicsPipelineDesc)` already digests every PSO-visible field except the
name. The library entry name is `rr-g<32 hex>-<d|n>`:

* renaming a pipeline cannot create a second entry;
* the two depth variants of one `CreateInfo` have distinct names;
* the name is stable across runs because the digest is stable;
* a digest collision only makes `StorePipeline` return `E_INVALIDARG` (the existing entry is
  kept); `LoadGraphicsPipeline` compares the full descriptor, so the colliding descriptor is a
  miss and creates its own PSO. It cannot receive the other pipeline's PSO.

The library stores PSOs, not root signatures. `get_or_create` still creates the root signature
through `RootSignatureCache` and passes it in the descriptor, exactly like the sample; the
runtime compares the pipeline description, including the root-signature content.

## 4. Versioning and invalidation

### 4.1 Header

The file is a text header followed by the raw library blob:

```text
RRPSO1
format=1
renderer=redstone-gpu-0.1.0+dev
adapter_luid=12345678000000AB
driver=31.0.24031.1005
runtime=10.0.26100.1
feature_level=12_2
shader_model=6.8
compiler=10.0.26100.1
blob_len=123456
blob_fnv=0123456789abcdef
header_fnv=...

<ID3D12PipelineLibrary::Serialize() blob>
```

`header_fnv` is a 64-bit FNV-1a over the body; `blob_fnv` is the same over the blob. The
header must parse, both checksums must match, and `blob_len` must equal the tail length before
`CreatePipelineLibrary` sees a byte.

| Field | Probe | Why it invalidates |
|---|---|---|
| `format` | `CACHE_FORMAT_VERSION` | file layout/header semantics |
| `renderer` | `CARGO_PKG_NAME-VERSION` + optional `REDSTONE_BUILD_ID` | renderer build; a release build can set `REDSTONE_BUILD_ID` for an exact id |
| `adapter_luid` | `ID3D12Device::GetAdapterLuid` via the bound `AdapterInfo` | PSOs are adapter-specific |
| `driver` | `IDXGIAdapter::CheckInterfaceSupport(IDXGIDevice)` | UMD update changes PSO data |
| `runtime` | `d3d12core.dll` (if loaded) else `d3d12.dll` file version | OS runtime update |
| `feature_level` | `DeviceCaps::feature_level` | FL change can change legal PSOs |
| `shader_model` | `D3D12_FEATURE_DATA_SHADER_MODEL` | SM ceiling |
| `compiler` | `d3dcompiler_47.dll` file version | DXBC compiler change |

The descriptor comparison inside `LoadGraphicsPipeline` is still the final correctness gate; the
header is an early, whole-file invalidation. `renderer` defaults to `+dev` when the compile-time
build id is absent, which cannot return a wrong PSO (only a stale file that the library rejects
per descriptor).

### 4.2 Policy matrix

| Situation | Action |
|---|---|
| file missing | open an empty library; first store creates the file |
| header version differs | delete file, open empty, `gpu.pso_cache.version_mismatch` |
| header/blob checksum or length invalid | delete file, open empty, `gpu.pso_cache.corrupt` |
| file too large for the cap | treat as corrupt, delete, open empty |
| `CreatePipelineLibrary` rejects a header-compatible blob (`E_INVALIDARG`, `D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`) | delete + retry empty |
| `DXGI_ERROR_UNSUPPORTED` | in-memory only; do not delete (not a mismatch) |
| other `CreatePipelineLibrary` failure | warn, in-memory only |
| `LoadGraphicsPipeline` `E_INVALIDARG` | miss: create + store |
| `LoadGraphicsPipeline` other failure | warn + create; never fail the pipeline |
| `StorePipeline` `E_INVALIDARG` | duplicate name (digest collision): keep existing entry |
| `StorePipeline` other failure | warn; keep the created PSO in memory |
| write/serialize failure | warn once, keep library in memory, stop retrying this session |
| `DX12_PSO_CACHE` unset or `0` | no file I/O; in-memory only (shipped default) |
| `DX12_PSO_CACHE=1` | open the library if the `LIBRARY` bit is present |
| `LIBRARY` support bit absent | no file I/O; in-memory only |

## 5. Capability gate and Agility

`ID3D12Device1::CreatePipelineLibrary` and `ID3D12PipelineLibrary` are **OS-runtime** interfaces
(Windows 10 1607+, WDDM 2.1+). The gate is:

```
D3D12_FEATURE_SHADER_CACHE -> D3D12_SHADER_CACHE_SUPPORT_LIBRARY
```

`caps::DeviceCaps::query` probes it (P0.1 caps layer) and `ShaderCacheSupport::library()` is the
exact bit test `PsoLibrary::open` consumes. **No Agility SDK is required, loaded or referenced.**
If the bit is absent the library is not opened and the identity cache behaves exactly as before.
`SINGLE_PSO` is reported in the capability line for a future cached-blob fallback; this patch
does not use `CachedPSO`.

The capability line is new evidence, not an ABI change:

```text
[dx12-caps] ... shaderCache=0x3(single-pso,library,...) cachePlan=library ... agility=off preview=off ...
```

## 6. Atomic write and blob lifetime

`ID3D12PipelineLibrary` does **not** copy the blob passed to `CreatePipelineLibrary`. The
`PsoLibrary` owns a `Vec<u8>` backing that is never mutated while the library is alive.
`Serialize` writes to a separate `Vec`; the file is written as:

1. `%LOCALAPPDATA%\RedstoneRender\pso-cache\pipeline-library.bin.tmp-<pid>-<n>` (`create_new`),
2. `write_all` + `sync_all`,
3. `rename` over `pipeline-library.bin` (same volume; `MoveFileExW(REPLACE_EXISTING)`),
4. on any error, remove the temp file and keep the previous target.

A reader can only ever see the old complete file or the new complete file. The library remains
usable after the flush because its backing vector was not the destination.

Write policy (`PsoCacheConfig`): the first 8 successful stores flush eagerly (so a cold launch
persists its warm-up PSOs even if the process is killed), then every 24 stores; `Drop` flushes
anything still dirty. A 64 MiB cap prevents a runaway file. After the first write failure the
session keeps the library in memory and stops retrying (a full/read-only disk cannot spam the
log or stall rendering).

## 7. Counters and evidence

`PsoCacheStats` fields: `opened`, `invalidated`, `version_mismatches`, `corrupt_files`,
`load_hits`, `load_misses`, `load_failures`, `stores`, `store_failures`, `flush_ok`,
`flush_failed`, `startup_blob_bytes`, `startup_micros`. (`unsupported`/`disabled`/`fallback`
have no active library to attach to; those events are the `gpu.pso_cache.*` counters and the
open evidence line.)

Process-wide counters:

```text
gpu.pso_cache.open                 gpu.pso_cache.disabled
gpu.pso_cache.unsupported         gpu.pso_cache.fallback
gpu.pso_cache.invalidated          gpu.pso_cache.version_mismatch
gpu.pso_cache.corrupt              gpu.pso_cache.blob.bytes
gpu.pso_cache.load.hit             gpu.pso_cache.load.miss
gpu.pso_cache.load.failed          gpu.pso_cache.store.ok
gpu.pso_cache.store.failed         gpu.pso_cache.flush.ok
gpu.pso_cache.flush.failed         gpu.pso_cache.flush.too_large
gpu.pso_cache.startup.micros       gpu.pipeline.variant.from_library
gpu.pipeline.variant.created       gpu.pipeline.created
gpu.pipeline.cache.hit             gpu.pipeline.cache.miss
```

Evidence lines (all in `dll-diag.log`):

```text
[dx12-caps] ... shaderCache=0x3(single-pso,library,...) cachePlan=library ... agility=off preview=off ...
[dx12-pso] library open path=... state=loaded blob=1234B startup_us=812 luid=... driver=... runtime=... fl=12_2 sm=6.8 compiler=... renderer=...
[dx12-pso] flush path=... bytes=... stores=... hits=... misses=...
[dx12-pso] invalidating ...: driver mismatch (cached '31.0.24031.1005', current '32.0.0.0')
```

These are the startup/first-use counters the task asks for. **No client run was performed**, so
there are no in-world hit/miss or millisecond numbers to report; the GPU probe in §8 prints
`open_us`/`first_us`/`second_us` when run under a lease.

## 8. Tests and the unrun GPU probe

CPU tests (`pso_cache::tests`, 13 tests) run in the normal lane and cover:

* header round-trip, blob checksum, length mismatch, malformed/truncated/tampered header;
* every version field (format, renderer, LUID, driver, runtime, FL, SM, compiler) causing its
  named mismatch;
* `read_cache_file` missing / loaded / version-mismatched / corrupt;
* the size cap;
* atomic replace without a leftover temp file;
* the eager/interval flush policy;
* stable, depth-variant-specific library names;
* the `%LOCALAPPDATA%` root derivation and the D3D12/compiler version-resource path.

The lease-gated GPU probe is `renderer/crates/gpu/tests/pso_library_gpu.rs`:

```powershell
python factory/cli.py lease acquire --kind gpu --owner pso-cache --ttl 900 --json
$env:DX12_WORKSPACE = (Resolve-Path ..).Path
$env:DX12_DEBUG_LAYER = "1"
cd renderer
cargo test -p redstone-gpu --test pso_library_gpu -- --ignored --nocapture
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

It creates a real PSO, stores it, serializes, reopens, asserts a `LoadGraphicsPipeline` hit with
zero stores, prints the four timings, then writes a foreign-LUID header and asserts the file is
deleted and reopened empty. It was **compiled but not run** in this task because the assignment
forbids GPU/client work; the first run of that command is the pending measurement.

## 9. Integration risk and shipping default

| Risk | Mitigation / status |
|---|---|
| The library API is unavailable or broken under `javaw.exe` | The capability bit and every D3D12 call are fail-open; the session falls back to the in-memory cache. The GPU probe answers the `LIBRARY` question, not `javaw` specifically. No client was run, so "works under javaw" is **unverified**. |
| Per-user write path (`%LOCALAPPDATA%`) is read-only or absent | `PsoCacheConfig::path()` returns `None` -> in-memory; write failure disables persistence for the session. `DX12_PSO_CACHE_DIR` is the QA override. |
| Two game instances write the same file | Atomic replace prevents corruption; last writer wins and the other's new entries are recreated later. A lock file is not worth the complexity for a cache. |
| Thread safety | The library is owned by the session's `PipelineCache`; only the render-thread pipeline-creation path uses it. The sample's "do not share a library across threads without serializing" caveat is documented. |
| A stale PSO is returned | Impossible for a wrong PSO: `LoadGraphicsPipeline` compares the full descriptor, then `LoadGraphicsPipeline`/`StorePipeline` errors are non-fatal. The header is an additional whole-file guard. |
| PSO creation is slower because of a miss-load attempt | One `LoadGraphicsPipeline` call per variant per new pipeline; on an empty/missing library this is the sample's normal cold path. No client measurement yet. |
| ABI / Java surface | No export added/removed; `gen_abi.py --check` reports 197 Java natives / 199 exports, `additions=0`. |
| Compute PSOs | Not persisted. `ComputePipeline::create` has no `PipelineKey`-style cache; a later change can add a compute key + `LoadComputePipeline`/`StoreComputePipeline` without touching this file format (new entry names). |

**Default: off (flag-gated)**, i.e. `DEFAULT_ENABLED = false` and a normal client launch keeps
the pre-existing in-memory identity cache until `DX12_PSO_CACHE=1` is set. This subagent cannot
change a shipped default on unexecuted GPU code (AGENTS.md owner gate; the prior-art audit's
open question 1 is exactly "does this ship on by default?"). The opt-in path is complete:
`DX12_PSO_CACHE=1` opens the library when `D3D12_FEATURE_SHADER_CACHE` advertises `LIBRARY`,
`DX12_PSO_CACHE_DIR` overrides the directory, and every failure still falls back to memory.
Flipping `DEFAULT_ENABLED` to `true` is the one-line owner decision after the GPU probe's hit
result and one client run; no other code changes are needed.

## 10. Open items

1. Run the GPU probe and record `open_us`/`first_us`/`second_us` and the hit/miss counts.
2. Run one client session and confirm the `[dx12-pso]` lines land in `dll-diag.log`, the cache
   file is created under `%LOCALAPPDATA%`, and the second launch reports hits on the same
   pipelines.
3. Decide whether the eager window (8) and interval (24) are the right trade-off with measured
   flush cost; both are config fields.
4. Consider `SINGLE_PSO` cached blobs as a fallback for drivers that expose `SINGLE_PSO` but not
   `LIBRARY`; `DeviceCaps::supports_single_pso_cache()` is already probed.
