# LOD rebuild overhead — root cause and bounded Java fix (2026-12-21)

Scope: Java LOD cache / renderer only. No GPU, live client, config, renderer/crates or
benchmark-script changes were made in this task. `lod_enabled` and every other shipped
default are untouched.

## Evidence this started from

From the lead's live run with max-quality all-on + LOD (`lod_distance=1024`,
`lod_quality=2`, `lod_cache=1`):

- live long session: ~18 rendered fps with LOD on; same forest pose static benchmark
  LOD on **41.84 fps** vs LOD off **51.37 fps** (+22.8%), while the app GPU frame time was
  essentially unchanged (18.56 ms vs 18.18 ms);
- live with LOD off: ~55–57 rendered fps / presented ~108–114 fps;
- live logs kept emitting `[lod] 体素 ... 队列=181..1245 完成=400k..900k` and
  `[lod] 网格 ... 重建=... 队列=... 缓存区块=2500..`, JVM working set 5.7 GB.

So the cost was outside the GPU timing: Java LOD workers were doing continuous work and the
render thread was re-assembling/re-uploading the voxel vertex buffer. The code showed that
the queues could never settle even when no new terrain data existed.

## Root causes found in the Java path

### 1. Wholesale missing-set reset made the voxel queue loop forever

`LodVoxelCache.retryMissing()` cleared the **entire** `missing` set and incremented
`completed`. Its callers were:

- `Dx12LodRenderer.updateVoxelMesh`: every 60 s when `pendingCount() == 0` and the drawn
  coverage was smaller than the target (`voxelDrawnOuterRing <= 0 ||
  voxelCoverRadius < voxelRadius - 16`);
- the same method on every snapped 64-block cell crossing (`if (moved)`).

If a chunk in one of the visible rings is absent from the region files, that ring and every
outer ring are never "complete", so `outerRing` / `voxelCoverRadius` stays short of the
target and the 60 s condition stays true forever (the threshold is
`voxelCoverRadius < voxelRadius - 16`, i.e. once the contiguous cover is more than one
chunk short). Each reset put every known-absent key back into `pending` at
once (the visible grid is roughly 7–8k chunk keys at radius 720). Three low-priority workers
then re-read the same absent region headers/NBT, mark them missing again, and the cycle
repeats every 60 s. Movement made it worse: crossing a 64-block boundary reset the whole set
again, regardless of how recently each key had been checked. That is the queue that never
drained (`队列=181..1245` for hundreds of thousands of completions).

### 2. `completed` counted misses and discarded work, not new geometry

`LodVoxelCache.build()` incremented `completed` on **every** attempt, including:

- `chunk == null` (absent / failed region read — no mesh is produced);
- meshes discarded because the generation/anchor changed mid-build;
- builds that were already covered by a ready cache entry.

`Dx12LodRenderer.updateVoxelMesh` treats any change of `completed` as "geometry changed"
and rebuilds the whole visible vertex set. Re-reading thousands of absent chunks therefore
changed `completed` thousands of times without a single new visible face, causing repeated
CPU copies and GPU-mapped-buffer writes (up to `VOXEL_MAX_VERTICES = 10,000,000` × 32 B).

### 3. Identical voxel selections were re-uploaded during fill

Even after real completions, new meshes in outer rings that were not yet part of the
contiguous complete rings did not alter the drawn geometry, yet `completed` changed and the
renderer every `VOXEL_REBUILD_INTERVAL` frames re-scanned all chunks, concatenated the same
vertices and uploaded them again. There was no check that the selected mesh objects were
identical to the last upload.

### 4. Heightfield rebuild logic also had a self-sustaining retry loop

In `Dx12LodRenderer.execute()`:

- `(cooldownReady && cache.pendingCount() > 0)` rebuilt whenever background reads were in
  flight, even if `columnVersion()` had not changed since the last build;
- `(cooldownReady && builtKnown == 0)` retried every cooldown with no time gate;
- `retryHoles` rebuilt every 30 s while any visible hole remained;
- `LodRegionCache` kept absent columns with a fixed 15 s TTL: each resample re-queued every
  expired absent key, every drained chunk (even a confirmed-absent one) bumped
  `columnVersion`, and the version bump triggered another full 148k-corner rebuild.

With any ungenerated chunk inside the geometry radius, this is another closed loop:
resample → re-queue absent keys → drain → bump version → rebuild → repeat, with no terrain
change.

### 5. Clearing `pending` while queued tasks still exist duplicates work

`LodVoxelCache.ensureAnchor()` and `clear()` called `pending.clear()` without cancelling
queued pool tasks. The next frame could enqueue the same key again; both the old and new
task then ran (and both used the new generation/anchor), duplicating meshing work. Likewise
`LodVoxelCache.retryMissing()` bumping `completed` caused rebuilds unrelated to data.

## Changes made

| File | Change |
|---|---|
| `java-mod/src/main/java/com/xgdt/dx12/lod/LodRetryTracker.java` (new) | Pure-Java per-key retry schedule: one state per key, exponential backoff base→2×→… capped, oldest-entry eviction at a fixed capacity, and bounded `releaseDue(now, limit)` batching. Thread-safe so worker threads can `block`/`forget` while the render thread releases. |
| `java-mod/src/main/java/com/xgdt/dx12/lod/LodVoxelCache.java` | Replaced the whole-set `missing` set with `LodRetryTracker<Key>` (base 60 s, cap 600 s, capacity 32768). `retryMissing()` now returns at most `RETRY_BATCH = 32` due keys instead of clearing everything, and no longer bumps `completed`. `completed` increments only when `ready.put` actually inserts a new mesh (`previous == null`). Missing/failed builds never increment it. `missingCount()` reports blocked keys; added `retryCount()`. Removed `pending.clear()` from anchor/world reset so already queued keys are not duplicated. |
| `java-mod/src/main/java/com/xgdt/dx12/lod/LodRegionCache.java` | Replaced the fixed-TTL column `missing` map with `LodRetryTracker<Long>` (base 15 s, cap 300 s, capacity 131072). Temporary read failures (`decoded == null`) are now also backoff-blocked instead of being either never retried or retried every cooldown. Added `releaseMissing(limit)` called by the renderer only when a hole retry is actually due. Removed TTL expiry/removal from the sampling path. |
| `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12LodRenderer.java` | Heightfield: removed the unconditional `pending > 0` and `builtKnown == 0` rebuild triggers; `retryHoles` now also requires `releaseMissing(HEIGHTFIELD_RETRY_BATCH = 128) > 0`, so a retry rebuild only happens when some absent key actually came due, and one retry requests at most 128 keys. Voxel: removed the 60 s wholesale retry and the `if (moved) retryMissing()` reset; every frame with `pending < 256` releases at most 32 due keys while the region cache is available. Added an identity comparison of the selected mesh array against the last uploaded selection (`voxelBuiltMeshes` / `voxelBuiltMeshCount`); unchanged selection + same outer ring + same radius returns before any vertex copy/upload. `clearVoxelCover()` resets the recorded selection. Added diagnostic counters `voxelGeometryBuilds`, `voxelSelectionSkips`, and extended the 5 s `[lod] 体素:` log with `重试=`, `体素[重建= 选择跳过=]`. |
| `java-mod/src/test/java/com/xgdt/dx12/lod/LodRetryTrackerTest.java` (new) | Five JUnit tests pinning: bounded/hierarchical release, duplicate misses rescheduling one key rather than adding a row, exponential backoff with cap, successful-read `forget` resetting the delay, capacity eviction, and `clear()`. |

### Bounds introduced (steady state, static pose)

- Voxel missing retries: at most 32 keys released per frame, and only while fewer than 256
  voxel builds are pending. Backoff per key: 60 s → 120 s → 240 s → 480 s → 600 s cap.
- Heightfield missing retries: at most 128 keys released per hole retry; retries only when
  `pending == 0`, ≥30 s since the last heightfield build, and at least one key is due.
  Per-key backoff: 15 s → 30 s → 60 s → 120 s → 240 s → 300 s cap.
- A failed/absent voxel read no longer changes `completed` and therefore cannot trigger a
  vertex-buffer upload. An identical selection is skipped even when `completed` did change.
- No visual configuration or LOD meshing logic (UV, colours, faces, shift bands) was changed.

## Tests and build (code-only; no GPU)

The task's `JAVA_HOME` JRE path has `java` but no `javac`; Gradle's Java-25 toolchain could
not find a compiler with it. I used the full JDK already configured in the ignored
`factory/env.local.json` as `DX12_JDK_HOME`
(`C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2`),
passed as both `JAVA_HOME` and `-Porg.gradle.java.installations.paths`, with
`GRADLE_USER_HOME=<repo>/.gradle`, `TEMP=TMP=<repo>/renderer/target/tmp-test`, `--offline
--no-daemon`.

Commands run (exit code 0):

```powershell
cd java-mod
$env:JAVA_HOME = 'C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\jdk\jdk-25.0.5.1+2'
$env:GRADLE_USER_HOME = '<repo>\.gradle'
$env:TEMP = '<repo>\renderer\target\tmp-test'; $env:TMP = $env:TEMP
.\gradlew.bat compileJava test --tests "com.xgdt.dx12.lod.*" --offline --no-daemon --console=plain "-Porg.gradle.java.installations.paths=$env:JAVA_HOME"
# BUILD SUCCESSFUL; TEST-com.xgdt.dx12.lod.LodRetryTrackerTest.xml: tests=5 skipped=0 failures=0 errors=0
```

`.\gradlew.bat build --offline --no-daemon` compiled the mod and produced the jar, but
its full `:test` task failed in an unrelated workstream's `PathTraceSignalModeTest`
(missing source token `Raw IndirectDiffuse + NRC guides u4/u5 + dedicated guide u6 + emission`)
while another agent was editing `Dx12PathTracePass.java` and path-trace files in the shared
worktree. Those files are outside this task's scope and untouched by this change. An earlier
full `.\gradlew.bat test --offline --no-daemon` before that concurrent edit completed with
`BUILD SUCCESSFUL` (all tests including the new `LodRetryTrackerTest`).

## Expected runtime validation (still to run by the lead / next client window)

No live client or GPU test was run here (per task constraints: do not launch/stop/deploy or
GPU-test). When a client window is available, enable LOD at the forest pose with the
existing max-quality profile and watch the 5 s `[lod] 体素:` diagnostic:

1. **Queue settles**: during the initial fill `排队=` should fall to **0** and stay 0 for a
   static pose, instead of oscillating `181..1245`. `完成=` should stop increasing once all
   readable chunks are ready.
2. **Retries are bounded**: `重试=` should increase only in small per-frame batches (≤32
   released, <256 builds queued) for voxels and ≤128 keys per heightfield hole retry.
   The first 60 s wave can still re-check all previously missing keys, but spread across
   frames instead of one burst; subsequent waves back off (60→120→…→600 s per key) and the
   read rate should fall towards a small fraction of the first wave. `缺=` should decay
   with backoff rather than being reset to zero all at once.
3. **No idle reuploads**: `体素[重建=]` should stay constant while standing still after fill;
   `选择跳过=` may rise during fill while outer rings fill in. The heightfield `重建=` count
   should stop increasing with `可见洞 > 0` unless `重试=` advanced (no change → no rebuild).
4. **Expected perf effect**: less CPU/worker IO and fewer 10M-vertex buffer writes should
   raise the static forest LOD-on result from 41.84 fps toward the 51.37 fps LOD-off result
   and remove the long-session ~18 fps degradation. The GPU app frame time should remain
   ~18 ms; that is the expected signature of removing Java-side work. A live A/B with LOD
   on/off and the same pose is still required to quantify the gain.
5. **Visual check**: LOD terrain, textures, and coverage should look unchanged once fill is
   complete; newly generated chunks near the old border may take longer to appear because
   they are retried on a 60 s+ exponential schedule instead of on every 64-block crossing.

## Not done / residual risk

- No benchmark or live fps measurement was performed; the expected gain above is not yet
  measured.
- Heightfield/vertex assembly still runs on the render thread when geometry really changes.
  This change only bounds pointless rebuilds; it does not move real rebuild work to a
  background thread.
- Initial fill still queues the whole visible voxel set (≈7–8k keys) and can take as long as
  before; the fix targets repeated work, not the one-time fill cost.
- LRU eviction from the `ready` voxel cache still does not notify the renderer via
  `completed`. When the camera revisits evicted chunks they are re-queued on the next scan
  (existing behaviour); this fix does not change the cache size or eviction policy.
- `MAX_MESHES = 12288` and the large vertex buffers are untouched, so peak JVM working set
  may still be high; only sustained churn is removed.
- The exponential retry schedule can delay discovery of a newly saved border chunk by up to
  60–600 s (voxel) or 15–300 s (heightfield) after repeated misses. This is the deliberate
  trade-off for stopping thrash; if visual pop-in matters, tune the base/max delays only.
