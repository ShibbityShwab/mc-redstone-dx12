# RedstonePBR 1.1 — material-table lifecycle and LabPBR log fixes

Date: 2026-12-22 (merged-main state). Branch `feat/redstone-pbr-1.1` is based on latest
`origin/main` at `3b3fb6c` plus merge commit `08b94e6`. This document records the original
Unit D lifecycle/log work (2026-12-21) as it now sits on that merged tree. No shipped
defaults, config keys, native ABI, pack generation, live client, GPU, or Prism state were
touched by this docs update.

## 1. Material-table reload/failure lifecycle

### Mechanism

The previous driver owned a `materialsPushed` latch set *before* the background thread started.
The library's own `pushed` latch was never reset by `invalidate()`, so a failed upload or a
resource reload could never schedule another push. The fix moves all scheduling state into
`BlockMaterialLibrary`:

* `PushLifecycle` (package-private, synchronized inner class) tracks:
  * a monotonically increasing resource **generation**;
  * the generation whose table was successfully pushed (`pushedGeneration`);
  * the generation and **worker id** of the single active attempt;
  * a **pending** flag for a fresh generation requested while a worker is still busy;
  * a **retry deadline** (`retryNotBeforeNanos`, `Long.MIN_VALUE` when no cooldown).
* `invalidate()` holds the existing `TEXTURES` monitor for the whole operation: it clears
  `TEXTURES`, `CACHE`, `scannedWith`, counters (including the new base counter), decode-failure
  count and summary flag, then advances the generation, clears `pushed`, resets cooldown to none
  and sets `pending` if a worker is active. Readers of caches and the push commit use the same
  monitor, so invalidation is atomic with respect to a commit.
* `requestPush()` is the clean render-thread API. It performs only a short synchronized state
  check. It returns `false` while a table is already pushed, while a worker is active, or while
  the retry deadline has not elapsed. Exactly one caller can receive a new worker id and start
  the daemon thread; the thread name remains **`dx12-block-materials`**.
* `runPushWorker(workerId)` loops over queued generations. `beginAttempt(workerId, now)` starts
  an attempt only when the worker is current, `pending` is true, the table is not pushed and
  cooldown has elapsed; otherwise it retires the worker by clearing its worker id. A fresh
  invalidation during an attempt sets `pending`, and the same worker runs the new generation as
  soon as the stale attempt ends — still at most one worker/attempt at a time.
* `uploadForToken(workerId, token)` builds the rows outside the lock. The native commit section
  holds `TEXTURES`, verifies `isCurrentAttempt(workerId, token)`, calls
  `Dx12Native.dx12RtxMaterialsSet` and marks success in the same critical section. A generation
  invalidated during the build therefore returns `STALE` **before** calling native code.
  `completeAttempt` ignores a completion whose token/worker is not the current attempt: stale
  success cannot set `pushed`, and stale failure cannot start a cooldown for the new generation.
* A thrown build/upload failure (including JNI failure) leaves `pushed` false, sets the retry
  deadline to `now + PUSH_RETRY_COOLDOWN_NANOS` (5 s, overflow-safe saturating add) and logs the
  existing `[rt-materials] upload failed: ...` line. The worker exits; render-thread calls during
  the cooldown are state-only checks and start no scan. The first `requestPush()` at or after the
  deadline starts a fresh attempt. Failure to create/start the thread gets the same bounded
  cooldown and log.
* `workerExited(workerId)` only clears state if that worker id is still the active one. This
  prevents an old worker's `finally` from wiping a newly started worker after a reload race.
* A success remains one-shot until the next `invalidate()`. The first-success log line keeps its
  format: `[rt-materials] table: java=<n> native=<n> (<ms> ms) pbrSmooth=... ... | <summary>`.
  `pushToNative()` remains as a compatibility delegator to `requestPush()`; the driver no longer
  calls it or creates a thread itself.

On the driver side, `materialsPushed` was replaced by the last observed
`materialsResourceManager`. Every `execute` calls:

```java
syncMaterialTable(minecraft, BlockMaterialLibrary.materialsWanted(
    Dx12Config.getInstance().getRtxLights(),
    Dx12Config.getInstance().getRtLighting(),
    Dx12Config.getInstance().getRtPathTrace()));
```

`syncMaterialTable` compares `minecraft.getResourceManager()` identity using
`BlockMaterialLibrary.resourceManagerChanged(previous, current)` (a non-null manager differing
from the last observed one). On a change it records the new manager, calls
`BlockMaterialLibrary.invalidate()`, then `requestPush()` when a consuming feature is wanted.
A null manager ("not ready") never erases the last observed identity. The native JNI signature
and non-Java surface are unchanged.

### Merge with main

The integration merge automatically combined these lifecycle edits with main's newer
NRC-only work. `Dx12RtShadowDriver` now carries `syncMaterialTable`,
`resourceManagerChanged`, `invalidate` and `requestPush` alongside main's NRC-only doc
comments/signal handling; the merge did not regress main's signal work. The lifecycle logic
remains in `BlockMaterialLibrary.PushLifecycle`, with the worker name
`dx12-block-materials`, generation/worker guards and the 5 s retry cooldown.

### Effect

* Resource reload / pack toggle (new `ResourceManager` identity): caches and the success latch
  reset together, the old generation can no longer commit or mark pushed, and a fresh upload is
  queued automatically — no client restart is needed for the block-average table/grid lifecycle
  (CPU-tested only).
* Failed build/upload: the table is not latched as pushed; the next request after 5 s retries
  instead of scanning every frame or never retrying.
* Ordinary frames after success: one state check returns immediately; no scan, decode, or thread.
* Concurrent invalidation/push: one active worker id, generation-checked commit under the cache
  lock, and worker-id-guarded exit. A stale attempt skips the native setter entirely.

### Material summary counter

`ensureScanned()` now also counts non-sidecar block PNGs (names not ending `_n`/`_s`) in
`baseTextureCount`. `summary()` keeps the existing fields in their original order and meaning,
and appends a separate base count:

```text
textures=3966 labpbr_n=1322 labpbr_s=1322 decoded_fail=0 base_blocks=1322
```

`textures` counts the unique scanned entries (base plus legacy/relocated sidecars; relocated
overrides its legacy twin); `base_blocks` is the base-texture count. The label `base_blocks`
avoids containing the substring `textures=` and does not disturb `labpbr_n`, `labpbr_s` or
`decoded_fail`. New no-sidecar packs log `base_blocks` equal to `textures`. During PR
integration `BlockMaterialLibrary.ensureScanned()` was extended to also scan
`textures/labpbr/block/` (main's loader-preferred relocated tree) and merge those sidecars
into the same map with relocated-over-legacy precedence. The relocated final pack therefore
keeps the expected `textures=3966 labpbr_n=1322 labpbr_s=1322 decoded_fail=0 base_blocks=1322`
summary as well as feeding the per-texel loader. Three pure merge tests in
`BlockMaterialLibraryRelocationTest` pin the scan merge, relocated preference and
namespace/path filtering.

## 2. LabPBR t14 upload byte log

### Mechanism / effect

`renderer/crates/rt/src/rtpso.rs` adds:

```rust
pub fn labpbr_rgba8_atlas_bytes(width: u32, height: u32) -> Option<u64>
```

It returns `None` for zero dimensions, widens both dimensions to `u64`, and uses
`checked_mul(height)` then `checked_mul(4)`, so the count cannot overflow or truncate.
`upload_labpbr_atlas` now derives both the expected validation size (`usize::try_from` of this
count) and the t14 evidence log's byte field from the actual `width`/`height` arguments:

```text
[rt-path-trace] LabPBR emissive atlas uploaded: 4096x4096 RGBA8_UNORM t14 (R=G=B=_s alpha, A=255; separate texture sampled via .r, 67108864 bytes)
[rt-path-trace] LabPBR emissive atlas uploaded: 2048x2048 RGBA8_UNORM t14 (R=G=B=_s alpha, A=255; separate texture sampled via .r, 16777216 bytes)
```

The old fixed `PATH_TRACE_LABPBR_EMISSIVE_ATLAS_BYTES` value (16 MiB) is no longer used by the
log. The 2048² public constants and their names remain unchanged for existing synthetic GPU
probes; only their doc comments now say they are fixture defaults, not runtime sizes. No shader,
descriptor, or GPU upload path changed; this is log text and validation arithmetic only. The
merge preserved main's NRC-only signal flag and comments in `rtpso.rs` alongside this helper.

## 3. Merged verification (CPU only, 2026-12-22)

Environment: Windows, Python 3.12 + Pillow; Java 25 (`remixfeas\jdk\jdk-25.0.5.1+2` toolchain
and Prism's `temurin25\jdk-25.0.5.1+2-jre` runtime), shared Gradle home in the main repo,
offline `--no-daemon`; Rust 1.100 cargo offline. No live client/GPU run was performed, so
these are CPU contract/state-machine results, not runtime log or image evidence.

### Java — full suite PASS

```powershell
java-mod\gradlew.bat -p java-mod test --offline --no-daemon --console=plain `
  "-Porg.gradle.java.installations.paths=C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2"
```

Result on the merged final tree: **215 tests across 36 suites, 0 failures, 0 errors, 0
skipped** (exit 0). This includes the **8** `BlockMaterialLibraryLifecycleTest` tests, the
**3** `PackRelocationContractTest` tests and the **5** `ProductionPackConsumptionTest` tests
on the relocated 1.1.0 artifact. The **2** Rust log integration tests are reported separately
below. The old branch-only
"full suite fails because `ProductionPackConsumptionTest` still expects the 1.0.0 artifact"
state was resolved during integration; `PackAtlasContractTest` was deleted with the
relocation change. The full suite now passes with the final 8,202,794-byte / SHA-256
`a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1` zip.

The 8 lifecycle tests cover:

1. `invalidate` clears the production `TEXTURES`/`CACHE`, resets the success latch, advances
   generation, resets summary counters, and keeps existing summary fields with `base_blocks`.
2. 24 concurrent callers racing `requestWorker`: exactly one gets a worker id; requests during
   the in-flight attempt start nothing.
3. Failed upload leaves `pushed` false, sets `now + 5 s`, rejects requests inside the cooldown
   without starting a worker, retries at the deadline, and remains one-shot after success.
4. Invalidation during an in-flight attempt makes success completion `STALE` and requeues a
   fresh generation that can succeed.
5. A stale failure does not put the fresh generation into cooldown.
6. An old worker's exit cannot clobber a new worker's active state.
7. `resourceManagerChanged` treats equal/null identities as unchanged and a new non-null
   identity as changed.
8. Driver/library source contract: no `materialsPushed` latch, reload detection calls
   `invalidate()` + `requestPush()`, `materialsWanted` gates it, and the daemon thread name lives
   in the library.

The merged built-in verifier, independent verifier and Python PBR suites also pass on the final
zip: built-in `verify OK` with `relocated sidecar tree OK: 0 under textures/block; 2644 under
textures/labpbr/block (never stitched)`; independent verifier **28/28 PASS**; Python PBR
**110 tests** (39 pack/builder + 25 AI + 5 refinements + 41 verifier) plus **17** pre-existing
synthetic tool tests = **127** total.

### Rust — lib, log integration, shaders and DXC PASS

```powershell
cargo test --manifest-path renderer/Cargo.toml -p redstone-rt --lib --offline
cargo test --manifest-path renderer/Cargo.toml -p redstone-rt --test labpbr_log_bytes_cpu --offline
cargo test --manifest-path renderer/Cargo.toml -p redstone-shaders --offline
cargo fmt --check
cargo check -p redstone-native --offline
```

Results on the merged tree (all exit 0):

* `redstone-rt --lib`: **230 passed, 0 failed, 1 ignored** pre-existing GPU probe; includes
  main's sign-correct tangent tests, our shading/OA-scope mirrors and the NRC tests.
* `labpbr_log_bytes_cpu` integration test: **2 passed, 0 failed**. Pins actual byte counts for
  2048² (16,777,216), 4096² (67,108,864), 4096×2048 (33,554,432), overflow/zero returning
  `None`, the log's `{atlas_bytes}` field, and that validation/log share the helper.
* `redstone-shaders`: **27 + 12 + 8 + 1 doctest = 48 passed** with DXC.
* Explicit DXC compile: **328,152-byte DXIL**, SHA-256
  `da36da6f07c4280e3e6c9da0f8edaf0843948d3c91080f2dd335a7e9d154f902`.
* `cargo fmt --check`: exit 0. `cargo check -p redstone-native`: exit 0.

No live client/GPU run was performed, so these are CPU contract/state-machine results, not
runtime log or image evidence.

## 4. Residual risks / limits

* Native `dx12RtxMaterialsSet` is `void` (ABI unchanged), so Java cannot observe a native-side
  rejection logged by Rust. Retry is triggered by Java build/decode/JNI exceptions or thread
  start failure; a native function that returns normally after ignoring an upload (for example
  before a native device/session exists) would still be treated as success. The driver only
  starts after device initialization, so this is a narrow race; verifying an actual reload on a
  live client would settle it.
* An empty scan/table (`n == 0`) that reaches the native setter normally is still treated as a
  successful upload, matching previous behavior; the scan-failure warning remains the signal.
* The single worker may finish building a now-stale row table after an invalidation; it skips the
  native commit and immediately builds the fresh generation. This bounds work to one in-flight
  build plus one fresh build, not concurrent workers.
* If invalidation happens while a worker is active, `pending` is set so the worker runs one fresh
  attempt even if the feature flag was turned off before the next frame. That is a single extra
  background build on reload, not a per-frame loop.
* Retry is a fixed bounded 5 s cooldown, not exponential backoff; a persistent failure logs at
  most once per 5 s and each retry rescans, so a permanently broken texture set still has a
  recurring CPU cost.
* `BlockMaterialLibrary` now merges relocated sidecars with `textures/block/` resources and
  prefers relocated copies on duplicate keys. This merge logic is covered by CPU unit tests;
  a live resource-reload scan against a running Minecraft ResourceManager was not executed.
* The 2048² public constants remain at 2048 for GPU fixture tests; only the runtime log uses
  actual dimensions. This is intentionally cosmetic/CPU-verified; no runtime t14 upload was
  executed here.
* No live resource reload, GPU upload, or in-world image was produced for the merged final
  archive. The relocated layout/loader has main-branch runtime evidence on a calibrated
  candidate; it is not a live run of this final zip.
