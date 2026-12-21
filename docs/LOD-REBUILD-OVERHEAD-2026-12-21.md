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

Phase 2 rerun after the anchor fix (same full JDK, env, offline flags):

```powershell
.\gradlew.bat compileJava test --tests "com.xgdt.dx12.lod.*" --offline --no-daemon --console=plain "-Porg.gradle.java.installations.paths=$env:JAVA_HOME"
# BUILD SUCCESSFUL; LodAnchorGridTest tests=4 failures=0 errors=0; LodRetryTrackerTest tests=5 failures=0 errors=0
.\gradlew.bat test --offline --no-daemon --console=plain "-Porg.gradle.java.installations.paths=$env:JAVA_HOME"
# BUILD SUCCESSFUL; 30 test suites / 181 tests, 0 failures, 0 errors
```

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

## Phase 2 — why the initial fill queue never settled (anchor reset loop)

The Phase 1 fix was validated on main: forest LOD-on long warmup (900 frames) went from
41.84 to **54.4 fps**, and live LOD-on first 46 s windows reached **~42.1 rendered /
~84.7 presented fps** (masks 1.0), with `缺=0 重试=0 重建=0 选择跳过=0`. But the live log
still showed a ~7294-entry voxel queue at 46 s uptime and `已建` cache meshes at only
0–6 while `完成` climbed from 286k to 330k and beyond. A second, independent bug was
still throwing away every completed mesh:

### Root cause: `ensureAnchor` cleared the cache on every rendered frame at the forest pose

`LodVoxelCache.ensureAnchor()` snapped the anchor to the **lower** 16384-block grid line
(`Math.floorDiv(cameraBlock, 16384) * 16384`) but only considered the anchor valid when
the camera was within the half-cell `ANCHOR_SLACK = 8192`. For any coordinate in the
outer half of a cell, the lower grid line is more than 8192 blocks away, so the check
failed on every call. The method then wrote the same anchor value again, cleared
`ready` and `missing`, incremented `generation` and `completed` — and the next frame did
it all again.

The live forest pose is `Pos 130.65, 66, -484.32` (from
`bench/scenarios/live-forest-profile.json`):

- x = 130 → old anchor 0, distance 130 (< 8192) → stable;
- z = -484 → `floorDiv(-484, 16384) = -1` → old anchor **-16384**,
  distance `|-484 - (-16384)| = 15900` (≥ 8192) → check fails **every frame**.

Raw `latest.log` lines from that live trial show the result (5 s diagnostic):

```text
[18:15:44] [lod] 体素: ... 缓存[已建=3 缺=0 排队=7293 完成=420071 重试=0] 体素[重建=0 选择跳过=0] ... 存储[体素[命中=421454 未命中=200079] ...]
[18:15:49] [lod] 体素: ... 缓存[已建=0 缺=0 排队=7294 完成=462672 重试=0] 体素[重建=0 选择跳过=0] ... 存储[体素[命中=464332 未命中=218745] ...]
[18:16:19] [lod] 体素: ... 缓存[已建=6 缺=0 排队=7290 完成=719778 重试=0] 体素[重建=0 选择跳过=0] ... 存储[体素[命中=722613 未命中=331051] ...]
```

Why those counters looked contradictory:

- **What `排队` counts**: `LodVoxelCache.pending` is the set of keys added in `request()`
  and removed in `build()`'s `finally`. It is the number of unique visible voxel keys
  currently queued or in flight — about **7294** for this pose. With the cache cleared
  every frame, every frame re-scanned the rings, found no ready entries and re-submitted
  the same ~7294 keys, so `排队` stayed flat at the full visible-key count.
- **What `完成` counts**: it increments only on a first successful `ready.put` and once
  on a cache clear/re-anchor (`ensureAnchor` / `clear`). Under the anchor loop, workers
  that finished a mesh before the next frame inserted it and bumped `完成`, but the next
  frame's `ensureAnchor` immediately cleared `ready`; workers finishing after the
  generation bump had their result discarded. `已建` is sampled right after
  `updateVoxelMesh` clears the cache, so it read 0–6 while `完成` rose by ~8k/s.
  The 7294 unique keys were decoded **tens of times each** (420k–720k store hits), which
  is the duplicate work visible in the cumulative store counters.
- **Why `缺=0 重试=0`**: `ensureAnchor` also cleared `missing` every frame, so no key
  stayed blocked long enough to count or reach its 60 s retry. The `体素[重建=0
  选择跳过=0]` fields simply mean the voxel cache never produced a complete ring to draw
  (heightfield rebuilds continued independently at `高度场[重建=5..9]`).

This was not an initial-fill pacing problem: pacing a queue whose results are discarded
every frame would only slow the loop. The fix is to make the anchor stable per the
half-cell slack contract.

### Phase 2 changes

| File | Change |
|---|---|
| `java-mod/src/main/java/com/xgdt/dx12/lod/LodAnchorGrid.java` (new) | Pure helper: `nearest(coord)` snaps to the **nearest** 16384-block grid line (`floorDiv(coord + 8192, 16384) * 16384`), using long arithmetic; `isStable(camera, anchor)` accepts an anchor within `SLACK = 8192` inclusive and rejects the uninitialized sentinel. |
| `java-mod/src/main/java/com/xgdt/dx12/lod/LodVoxelCache.java` | `ensureAnchor()` now uses `LodAnchorGrid.isStable` and `LodAnchorGrid.nearest` (with a double-check inside the cache lock). A legacy lower-grid anchor is migrated once; subsequent frames with a static camera find the nearest anchor ≤8192 away and return without clearing. The re-anchor path still clears `ready`/`missing` and bumps `generation`/`completed`, exactly as before — but now only when the camera has actually crossed a nearest-anchor boundary (at least 8192 blocks of movement). |
| `java-mod/src/test/java/com/xgdt/dx12/lod/LodAnchorGridTest.java` (new) | Four tests: forest pose now uses anchor 0/0 and is stable (old -16384 anchor rejected); every coordinate over ±3 anchor cells is within slack of its nearest anchor and snapped to the grid; half-cell boundary crossings re-anchor once then stay stable on both positive and negative coordinates; the uninitialized sentinel is never stable. |

Vertex precision is not weakened: after the fix the camera is at most 8192 blocks from
its anchor at all times, the same bound the old slack check intended. No mesh generation,
UV/colour, render path, config or default was changed.

### Expected effect after the anchor fix

For the forest pose (`x=130`, `z=-484`) the anchor becomes (0, 0) on the first call and
never changes while standing still:

- `缓存[已建=]` should climb from 0 toward the ~7294 visible keys instead of collapsing
  back to 0–6 every frame;
- `排队=` should fall from ~7294 to near 0 as those builds complete (the 3 workers were
  already completing ~8k fast store-hit tasks/s while churning, so the one-time fill is
  expected to take roughly low seconds; the real figure needs the client run);
- `完成=` should plateau near `已建` plus any real re-anchor events, instead of rising
  by hundreds of thousands for the same 7294 keys;
- cumulative `存储[体素[命中/未命中]]` should grow by about one read per unique key
  rather than tens;
- `缺=` and `重试=` become meaningful only for chunks that genuinely lack region data,
  with the Phase 1 per-key backoff (60 s → 600 s) bounding retries;
- `体素[重建=]` should start increasing as consecutive inner rings complete and the
  first voxel geometry is assembled, while `选择跳过=` may count completions outside
  the contiguous complete rings.

### Follow-up live / bench A/B plan (requires a client window; not run here)

1. Build the phase-2 jar offline with the full JDK path; keep the DLL unchanged and do
   not change config defaults. Record the jar hash. Deploy in a dedicated client window
   (only the client owner may launch/stop).
2. **Static forest pose, LOD on** (`live-forest-profile.json`, `lod_distance=1024`,
   `lod_quality=2`, `lod_cache=1`, `-WarmupFrames 900`): run at least 3 repetitions and
   compare JSON fps/masks against the current main 54.4 fps LOD-on and 51.37 fps LOD-off
   numbers. Expect `已建≈7294`, `排队→0`, `完成≈7294` within the first warmup, no
   unbounded `完成` growth, masks 1.0, and LOD-on at or above 54.4 fps after fill.
3. **Live 46 s windows**: enable LOD at the same forest pose and capture the same
   rendered/presented fps windows as `fleet-round60-live-lodfix`. Expect `已建` to fill
   during the first seconds instead of staying 0–6, geometry to appear within the
   warmup, and rendered fps at least the current ~42 during fill and higher once the
   queue is empty; watch for `缺=`/`重试=` only on genuinely absent chunks.
4. **Coordinate A/B for the anchor bug**: run the static pose once at the default forest
   z=-484 and once at a shifted/z-positive pose in the same anchor cell (and ideally one
   at a positive coordinate >8192, e.g. z≈9000, plus negative x < -8192). The fixed jar
   must show identical fill/settlement behavior; the old jar should reproduce the
   `已建` oscillation / `完成` runaway at z=-484.
5. **Regression gates**: same config except jar; confirm masks 1.0/1.0, no new warnings,
   no validation errors, and the log `[lod] 体素:` queue/`完成` counters settle as above.
   If `已建` still oscillates, inspect whether the camera is crossing a nearest-anchor
   boundary during measurement and add the generation count to diagnostics before
   suspecting mesh cost.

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
- Phase 2 (anchor fix) has only been unit-tested; it has not yet been run in the live
  client or benchmarked. The initial visible-key queue is still submitted in one frame
  (≈7294 keys). After the anchor fix that work is no longer discarded, but the first
  fill's wall time and its first-frame submission cost still need the follow-up A/B
  above. If the one-frame submission itself proves measurable, a bounded admission
  limit (e.g. 512 new keys per scan, nearest rings first) can be added without changing
  the settled-state logic.
