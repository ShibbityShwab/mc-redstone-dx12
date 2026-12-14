# P33 bundle / descriptor / fence / executor deletion (2026-12-14)

**Status.** Landed on `swarm/bundle-cleanup` (base `bf1e869`). No Minecraft client and no GPU work
were used: this is a static, build-time verification task. Read-only sources are cited by path and
line; the C++ oracle (`native/`, tag `cpp-reference-2026-12-13`) is untouched.

**Verdict.** The P33 parallel-bundle subsystem was idle: the only Java entry point
(`Dx12AsyncContext`) created an 8-thread fixed pool, a partitioned descriptor allocator and a
bundle-recorder pool of 8 x 64 = **512** allocator/list pairs at startup, and nothing recorded or
replayed a bundle. The startup/allocation/executor path is deleted. The 42 ABI exports stay, as
typed-failure stubs, so the drop-in contract is unchanged at **197 Java declarations / 199
`Java_*` exports / 2 orphans**. The **live** async submit/present worker (`async_render.rs`, the
five `dx12AsyncRender*` exports plus `dx12AsyncSendCommandsReady`) is deliberately **not**
touched: retiring it requires a same-DLL A/B that this task does not have.

---

## 1. Independent verification of the idle claim (before the change)

### 1.1 Call sites

`git grep` over the Java tree at `bf1e869`:

| Symbol family | Outside `Dx12Native.java` | Where |
|---|---:|---|
| `dx12AsyncBundle*` (13) | 0 | — |
| `dx12AsyncDescriptor{RegionBase,Allocate,GpuHandle,WriteCBV,WriteSRV}` (5) | 0 | — |
| `dx12AsyncDescriptor{Create,Destroy,ResetFrame}` (3) | 3 calls | `Dx12AsyncContext` only |
| `dx12AsyncBundlePool{Create,Destroy}` (2) | 2 calls | `Dx12AsyncContext` only |
| `dx12AsyncExecutor*` (9) | 0 | — |
| `dx12AsyncFence*` (6) | 0 | — |
| `dx12AsyncPrepare*` (3) | 0 | — |
| `dx12AsyncCurrentFrame*` (2) | 2 calls (result unused) | `Dx12AsyncContext.frameSlot/frameValue`, no caller of those methods |
| `dx12ExecuteBundle` (1) | 0 | — |

`Dx12AsyncContext.get()` itself had **no caller anywhere** (`git grep 'Dx12AsyncContext.get'` →
empty), and `Dx12Device` was the only class that referenced the type at all
(`Dx12Device.java:168` init, `:584` shutdown). The class javadoc already stated that the 26.4 draw
path does not go through bundle recording (`Dx12AsyncContext.java:20-28`).

The live async submitter is a different family and **does** have call sites:
`Dx12CommandEncoderBackend.java:162,688,726,746` calls `dx12AsyncRenderWaitComplete`,
`dx12AsyncRenderBeginFrame`, `dx12AsyncRenderWaitRecordingReady` and `dx12AsyncSendCommandsReady`.

### 1.2 What startup actually created

`Dx12Device` constructor (`:163-168`) calls `dx12InitAsyncRenderer(1)` (the live submitter) and
then `Dx12AsyncContext.init()`. `Dx12AsyncContext` was enabled by default
(`resolveEnabled()`, system property `dx12.async` default `1`) with `DEFAULT_WORKERS = 8`
(`Dx12AsyncContext.java:46`). Its constructor (`:100-123`):

1. `dx12AsyncDescriptorCreate(8)` → `PartitionedDescriptorAllocator::new` (4 frame slots x 8
   workers; a draw-heap partition, not a second heap);
2. `dx12AsyncBundlePoolCreate(8)` → `BundlePool::create` → one `BundleRecorder` per worker, each
   creating `BUNDLE_SLOTS_PER_WORKER = BUNDLE_FRAME_SLOTS(4) x BUNDLE_BATCHES_PER_FRAME(16) = 64`
   `D3D12_COMMAND_LIST_TYPE_BUNDLE` allocator/list pairs (`bundle.rs:49-56,191-246,574-590`) =
   **512** pairs;
3. `Executors.newFixedThreadPool(8)` → 8 daemon `dx12-async-worker-*` threads.

No `AsyncExecutor` was constructed at startup: `dx12AsyncExecutorCreate` had no Java call site
(§1.1), so the executor module was dead at runtime as well as in the adapter.

### 1.3 ABI state before

`python renderer/tools/abi/gen_abi.py --check` at the base commit:

```
OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17 unaccounted=0
   signatures=197 cpp_sigs=197 cpp_sig_exceptions=1 additions=0 mode=v1
   doc=fresh regen=safe cpp_sources=13
exports=199 implemented=182 stubs=17
```

The 42 exports above were the only implemented-in-Rust family with no product consumer.

---

## 2. What was removed (exact)

### 2.1 Deleted files

| File | Lines | Why |
|---|---:|---|
| `renderer/crates/gpu/src/bundle.rs` | 673 | Bundle recorder pool; only consumers were the deleted bridge and its tests |
| `renderer/crates/gpu/src/executor.rs` | 370 | Executor; only consumer was the deleted bridge |
| `renderer/crates/gpu/src/descriptor_partition.rs` | 690 | P33 descriptor partition; only consumer was the deleted bridge |
| `renderer/crates/gpu/src/fence_manager.rs` | 565 | P33 fence callbacks; only consumer was the deleted bridge |
| `renderer/crates/gpu/tests/parallel_bundle_gpu.rs` | 471 | Tested the deleted path |
| `renderer/crates/native/src/async_parallel.rs` | 1,511 | Implemented the 42 exports over those types |
| `java-mod/.../dx12/Dx12AsyncContext.java` | 234 | Only startup/allocation/executor entry point |

### 2.2 Deleted code inside surviving files

| File | Deletions (net) | What |
|---|---:|---|
| `renderer/crates/gpu/src/lib.rs` | 17 | Four module declarations + re-exports |
| `renderer/crates/gpu/src/cmd.rs` | 27 | `CommandContext::execute_bundle` and the `bundles_executed` stat |
| `renderer/crates/native/src/lib.rs` | 1 | `mod async_parallel` |
| `renderer/crates/native/src/bridge.rs` | 238 | Async array/callback marshalling (`async_*`, `PrepareRoute`) |
| `renderer/crates/native/src/state.rs` | 197 | `ParallelState` field + init, three `BridgeError` variants, the P33 GPU test |
| `java-mod/.../Dx12Device.java` | 7 | `Dx12AsyncContext.init()/shutdown()` and the shutdown log line |

Net working-tree change for the code: **5,700 deletions / 571 insertions** before the docs.

### 2.3 Test/probe registration

Two factory GPU probes referenced the deleted tests and were removed from
`factory/gpu-probes.json`: `gpu-parallel-bundle` (`parallel_bundle_gpu`) and
`native-p33-parallel` (`state::tests::the_p33_parallel_subsystem_initializes_and_replays_a_bundle`).
The Rust GPU probe set is therefore **49**, not 51; the historical 51/51 run remains valid for its
commit (`docs/GPU-SENSOR-2026-12-14.md`), and `factory/policy.json` records the new count.

---

## 3. What was kept, and why

### 3.1 The 42 ABI exports as typed-failure stubs

`renderer/crates/native/src/exports/w6.rs` now carries the same 42 `Java_*` symbols with the same
descriptors; every body is a default return and touches no device or handle table:

| Return shape | Value | Exports |
|---|---|---|
| `jboolean` | `JNI_FALSE` | bundle draw/set/record, prepare, executor/fence bools, descriptor writers, `dx12ExecuteBundle` |
| `void` | no-op | `dx12Async*Destroy`, `dx12AsyncDescriptorResetFrame` |
| `jlong`/`jint` handle | `0` | `*Create`, `*BundleEnd`, `*GpuHandle`, `*Executor{EndFrame,LastFenceValue}` |
| documented sentinel | `-1` | `dx12AsyncCurrentFrameSlot`, `dx12AsyncCurrentFrameValue`, `dx12AsyncDescriptorAllocate`, `dx12AsyncDescriptorRegionBase` |

The `-1` sentinel is the ABI's own documented "no slot / out of range / unavailable" value, and the
audit understands it as a default (`stub_audit.py` `DEFAULT` now accepts `-1`; regression test
`test_negative_default_is_a_typed_failure_stub`). `abi_manifest.json` marks all 42 `status: stub`
with a removed-path note, `intentional_stubs.txt` gives each a reason, and `ABI.md` is regenerated.

### 3.2 The live async submitter (unchanged)

`renderer/crates/native/src/async_render.rs` and the W2 exports
(`dx12AsyncRenderBeginFrame`, `dx12AsyncRenderIsRecordingReady`,
`dx12AsyncRenderWaitRecordingReady`, `dx12AsyncRenderWaitComplete`,
`dx12AsyncSendCommandsReady`) are byte-identical to the base commit. The only change in `w2.rs` is
two refreshed comment lines on the unrelated hidden-window stubs. The 240-frame offscreen stress
test and its protocol tests still exist; no same-DLL A/B was run, so no retirement decision was
made.

### 3.3 ABI tooling

* `stub_audit.py`: `-1` counts as a typed-failure default (with the test above).
* `gen_abi.py`: a chunk now owns the outer attribute lines (`#[allow(...)]`) directly above
  `#[unsafe(no_mangle)]`, so refreshing a stub cannot silently drop the next implemented
  function's attribute/comment block (regression test
  `test_leading_comments_and_attributes_are_preserved`). This was a latent generator bug the
  regeneration exercised on `w3.rs::dx12DispatchCompute`.
* `test_gen_abi.py`: repository-gate counts updated 182/17 → 140/59.

---

## 4. Verification (all commands from the repo root unless noted)

### 4.1 ABI contract

```text
python renderer/tools/abi/stub_audit.py
  exports=199 implemented=140 stubs=59
  (no UNACCOUNTED lines)

python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 implemented=140 stubs=59
     unaccounted=0 signatures=197 cpp_sigs=197 cpp_sig_exceptions=1
     additions=0 mode=v1 doc=fresh regen=safe cpp_sources=13

python renderer/tools/abi/gen_abi.py --check-regen
  regen OK preserve_implemented=140 refresh_stubs=59 add_stubs=0 custom_stubs=0
    changed_files=0 (stub refreshes only)
```

Real-class descriptor proof (JDK 25, `javap -p -s` over the compiled adapter):

```text
python renderer/tools/abi/gen_abi.py --verify-javap renderer/.tmp/Dx12Native.javap.txt
  javap OK java=197 descriptors=197
```

Built-DLL symbol proof (`scripts/build-renderer.ps1`, release):

```text
python renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0 additions=0
```

### 4.2 Build, lint, tests

```text
cd renderer
cargo check --workspace --offline                  # clean
cargo clippy --workspace --all-targets --offline -- -D warnings   # clean
cargo test --workspace --offline
  redstone-gpu    lib: 224 passed / 0 failed / 6 ignored
  redstone-native lib: 83 passed / 0 failed / 22 ignored
  every other target that ran before redstone-rt: `test result: ok`
  redstone-rt     lib: 103 passed / 1 failed / 1 ignored
    radiance::tests::the_dispatch_desc_uses_three_sixty_four_byte_records
```

The single `redstone-rt` failure is **pre-existing and unrelated**: the test asserts an LF string
in an HLSL source (`radiance.rs:307`) while this checkout materialises every `.hlsl` as CRLF.
`git status` shows no change under `renderer/crates/rt` or `renderer/crates/shaders`.

Java adapter (JDK 25):

```text
cd java-mod
.\gradlew.bat compileJava --offline --no-daemon   # BUILD SUCCESSFUL
```

### 4.3 Startup/allocation effect (static, no client)

* `Dx12AsyncContext` is gone; `git grep 'Dx12AsyncContext' -- java-mod/src/main/java` returns no
  compiled-source reference. The only remaining hits are the tracked, non-compiled
  `*.java.bak-20261209-water-shadow` snapshots, which are not part of the build.
* Nothing calls `dx12AsyncDescriptorCreate` or `dx12AsyncBundlePoolCreate` any more, so neither
  the descriptor partition nor the 512 allocator/list pairs can be created from the product.
* The `[dx12] P33 async ready: 8 workers` line has no emitter. No client run was performed (the
  task forbids it), so there is no in-world log capture; the deletion is the mechanism proof.

---

## 5. Documentation updated in the same change

* `renderer/docs/ABI.md` — regenerated (140 implemented / 59 stubs; per-export notes).
* `renderer/docs/JNI-BRIDGE.md` — §20 rewritten as the removed-path record; §6/§19 count lines.
* `renderer/docs/COMMAND.md` — §3.2 replaced with the removal note.
* `renderer/docs/PORTING-MANIFEST*.md` — P33 entries point at this doc.
* `docs/STATUS.md` — new timeline entry.
* `docs/ABI-V2-PLAN.md` — open question 5 (`Dx12AsyncContext`) resolved.
* `docs/DX12-JAVA-AUDIT.md` — §2.10 marked landed.
* `docs/PRIOR-ART-D3D12-2026-12-14.md` — change #3 marked landed.

---

## 6. Open

1. **No same-DLL A/B** for the live async submitter; it must stay until that experiment exists.
2. **No in-world log capture** (client lane excluded by the assignment). The static call-site and
   deletion proof is what this task can assert; a later client smoke should simply confirm the
   `P33 async ready` line is absent and the device still initialises.
3. The pre-existing `redstone-rt` CRLF test failure and the two pre-existing `cargo fmt --check`
   diffs (`gpu/src/pipeline.rs:3226`, `native/src/state.rs:11075`) are untouched; they are not
   caused by this change and are left for their owners.
