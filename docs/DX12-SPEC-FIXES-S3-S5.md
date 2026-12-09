# D3D12 spec fixes — S3 (transitions), S4/S5 (copy footprints), S6 (TLAS failure)

**Date:** 2026-12-09  **Agent:** `dx12-spec-fixes` (subagent)
**Source of findings:** `DX12-NATIVE-AUDIT.md` §S3, §S4, §S5, §S6
**Files changed:** `dx12native/native/src/dx12_device.cpp`, `dx12_device.h`,
`dx12_rt_scene.cpp` (Fix 3 only, +23/−5) + new `dx12native/native/tests/*` harness.
**Not touched:** `fsr_ray_regeneration.cpp`, `rt_gbuffer.*`, `jni_bridge_p68/p70`,
`Dx12RtShadowDriver`, `Dx12Config`, Java anywhere.
**No client deploy performed by this agent.** DLL built clean; see §4.

---

## 1. What changed

### Fix 1 (HIGH, S3) — no barriers on UPLOAD/READBACK heap resources

| Where | What |
|---|---|
| `dx12_device.cpp:1442` | `heapAllowsTransition(heap)` — the single rule: only `D3D12_HEAP_TYPE_DEFAULT` may transition |
| `dx12_device.cpp:1789` (`transitionBufferTo`, was `:1628`) | early return for non-DEFAULT heaps; one-shot `diagLogLine` per heap type with a suppressed-counter; **one place fixes `setVertexBuffer` (`:4210`), `setIndexBuffer` (`:4245`), `dispatchCompute` SRV/UAV (`:4080`/`:4098`), `pushDescriptors` (`:4325`/`:4452`), `jni_bridge_p33` binds, `copyBufferToBuffer`, both copy paths** |
| `dx12_device.cpp:4077` (`dispatchCompute` SRV loop) | the old `if (heapType == DEFAULT)` guard is gone — both halves now go through `transitionBufferTo` |
| `dx12_device.cpp:2057` (`endCommandList`) | removed the `stagingCopySourceResources → GENERIC_READ` sweep special case (it existed only to undo an illegal UPLOAD barrier); deleted the now-dead `stagingCopySourceResources` member (`dx12_device.h:323`) |
| `dx12_device.cpp:4997` (`dbgReadbackBufferBytes`) | was: only UPLOAD took the CPU-map branch, **READBACK fell into a GPU-copy branch that emitted COMMON→COPY_SOURCE on a READBACK resource**; now both non-DEFAULT heaps map directly (READBACK after `deviceWaitIdle`) |
| `dx12_device.h:320`, `:452` | contract documented: `transitionBufferTo` is a no-op for UPLOAD/READBACK |

Behaviour for DEFAULT-heap resources is bit-identical (`from != to` → same barrier); the
only removals are barriers that were illegal by spec.

### Fix 2 (HIGH, S4 + S5) — copy footprints

| Where | What |
|---|---|
| `dx12_device.cpp:1617` / `:1627` | `rowBytesFor(fmt, texelWidth)` = `w*bpp` uncompressed, **`ceil(w/4)*blockBytes` for BC**; `rowCountFor(fmt, h)` = `h` uncompressed, **`ceil(h/4)` block rows for BC** |
| `dx12_device.cpp:2685` (`copyBufferToTexture`) | pitch from `rowBytesFor` (was `w * blockSizeFor` = 4× for BC7); source-range bounds check added |
| `dx12_device.cpp:2705` | legal single-copy condition = `packedCopyIsLegal()`: RowPitch % 256 == 0, srcWidth == copyWidth, Offset % 512 == 0 |
| `dx12_device.cpp:2555` (`uploadCompactRowsToTexture`) | compact source → CPU repack into a 512-aligned bump scratch with RowPitch = `align256(rowBytes)`, then **one** spec-legal `CopyTextureRegion`; replaces the per-row footprints that had unaligned RowPitch **and** unaligned Offset (the `"可能未 256 对齐，部分驱动允许"` bet) |
| `dx12_device.cpp:1657-1724` + `dx12_device.h:325-336` | per-command-list scratch (`packedCopyScratch*`), 1 MB blocks, bump-allocated 512-aligned; released via `destroyObject` (fence-gated) at `endCommandList:2074` / `beginCommandListWithWait:2015` / `destroyCommandEncoder:1910`. Avoids one 64 KB `CreateCommittedResource` per sprite-mip upload (the P54/P60 hotspot) |
| `dx12_device.cpp:2768` (`copyTextureToBuffer`) | same BC pitch/row math + `dstOffset` bounds check; **readback compact path still emits unaligned offsets — see §5 (needs a Java-side padded readback allocation; reported, not silently changed)** |

`blockSizeFor()` still returns block bytes for BC (documented at `:1497`); it is no longer
multiplied by texel width anywhere.

### Fix 3 (MEDIUM, S6) — `rebuildTlas` failure was discarded

Minimal, self-contained in `dx12_rt_scene.cpp` (+23/−5 lines, 3 hunks — exact diff:
`python dx12native/native/tests/show-rt-scene-fix3-diff.py`):

1. `dx12_rt_scene.cpp:160` — new counter `gTlasBuildFailures`.
2. `dx12_rt_scene.cpp:1206-1225` — `if (!rebuildTlas(list4.Get(), err)) { ++gTlasBuildFailures;
   diagLogLine("rt-shadow TLAS rebuild FAILED #%lld: %s (keeping stale tlasSlot=%d, gTlasDirty stays true)"); return false; }`
   — log first + every 600th; keeps the documented fallback (stale TLAS + `gTlasDirty`
   stays true), now honest return.
3. `dx12_rt_scene.cpp:1245` + `:1250` — `tlasFail=%lld` appended to the `rt-shadow scene:`
   statistics lines.

Effect downstream: `jni_bridge_p68.cpp:76` (`failQuiet`) logs it and returns `JNI_FALSE`;
`Dx12RtShadowDriver.java:508` counts one `dispatchFail` and skips that frame's RT dispatch
(documented "any failure does not affect the client"). Previously the new chunks just
silently vanished from shadows/GI.

---

## 2. Offline verification (no GPU, no debug layer) — PASS 122/122

`dx12native/native/tests/build-and-run-tex-copy-math.ps1` extracts the **real** functions
from `dx12_device.cpp` verbatim (`extract-tex-copy-math.py`) and checks:

* `rowBytesFor`/`rowCountFor` matrix (RGBA8/BGRA8/R8/RGBA16F/R32 + BC1/BC7, 14 cases):
  e.g. BC7 64-wide → **256** B/row (old formula: 1024 = 4×), BC1 64-wide → 128, block rows
  = ceil(h/4).
* `packedCopyIsLegal` truth table (8 cases) incl. offset % 512 and width mismatch.
* Repack round-trip for 8 shapes (8×8 RGBA8, 5×3, 64×64 RGBA8, 7×9 R8, 3×2 RGBA16F,
  64×64 BC7, 8×8 BC7, 64×64 BC1): every row of the padded staging buffer decodes back
  to the exact compact source bytes; padding bytes are untouched; nothing is written past
  the footprint.
* Footprint invariants: Offset == 0 (512-aligned), RowPitch % 256 == 0, staging ≥ footprint.
* Old-vs-new evidence: old BC7 footprint used RowPitch 1024 → 60/64 rows ran past the
  compact source; old RGBA8 8×8 row footprint had RowPitch 32 (not 256-aligned) and
  7/8 offsets not 512-aligned.

```
RESULT: PASS (122 checks, 0 failures)
```

---

## 3. In-engine evidence already collected (read-only monitoring)

While this work was in progress, **another session deployed at 18:53:42** an intermediate
build of this DLL (the deployed `dx12_mc.dll` contains `packed-copy repack`, `S3 guard`,
`TLAS rebuild FAILED`, `tlasFail=`), and the 26.4 client has been running it since
18:54:34 on the RX 9070 XT:

* `latest.log:78` `[dx12] Command layer self-test OK (submit/fence/copy/readback via JNI)`
  — this self-test (`Dx12Backend.selfTestCommandLayer`) uploads an **8×8 RGBA8**
  via `writeToTexture` (compact, 32 B rows → the new repack path) and then asserts every
  texel after `copyTextureToBuffer`. It passed ⇒ the new compact→aligned upload path is
  pixel-exact on real hardware.
* Session is stable at ~55k draws / thousands of frames, no device removal, no assertion.

Caveat: that deployed build is **not** the final clean build (hash differs), and the
deployment was not performed by this agent.

---

## 4. Build status

`cmake --build dx12native/build-native` after deleting `CMakeFiles/dx12_mc.dir` (full clean
of the DLL target): **37 TUs, 0 errors**, only pre-existing warnings in files owned by
other agents (`rt_gbuffer.cpp:156`, `rt_hand_denoise.cpp:397`, `amd_fg.cpp:1687`,
`fsr_ray_regeneration.cpp:655`, plus `C4996 getenv/fopen`). Artifact:
`dx12native/build-native/bin/dx12_mc.dll` (1105920 B, 18:58:12). `dx12native/out/` was
**not** touched by this agent.

---

## 5. Deployment-window checklist

1. Deploy the fresh `build-native/bin/dx12_mc.dll` (or copy to `out/` first). Nothing else
   changes.
2. Expected in `<workspace>\dll-diag.log` (the file sink — native stderr is **not**
   captured by Minecraft's log, see `dx12_diag_log.h`):
   * `dx12-device: transitionBufferTo SKIP illegal barrier on non-DEFAULT heap (... suppressed_total=N) [S3 guard]`
     — **N > 0 proves S3 was real and is now suppressed** (one line per heap: UPLOAD first,
     READBACK only if a readback buffer is ever bound).
   * `dx12-device: copyBufferToTexture packed-copy repack #1..5 (... pitch=256 ...)` then
     every 600th — proves compact uploads now take the legal footprint path.
   * `dx12-device: copyTextureToBuffer compact per-row readback (...) — ... NOT 256/512 aligned`
     — expected once: the readback gap that still needs the Java-side padded allocation.
   * `rt-shadow scene: ... tlasFail=0` every 600 frames; `rt-shadow TLAS rebuild FAILED` only
     if a build actually fails.
3. Verify pixels: block atlas / GUI sprites / font pages must be unchanged (the atlas
   sprites are the main unaligned path). The startup self-test already covers it.
4. Watch for: `copyBufferToTexture: source range out of bounds` (would mean a caller's
   `srcWidth/srcHeight` don't describe its buffer) and any `staging buffer alloc failed`.
5. Optional: `DX12_LOG_VERBOSE=1` + `DX12_NATIVE_LOG_FILE=<path>` gives the stderr mirror too.

## 6. Known limitations / follow-ups

* **BC copy paths are dormant**: `toDxgiFormat` (ordinals 0..55) has no BC case, so no
  in-engine BC texture exists to test. BC math is verified offline only (BC1+BC7).
* **`copyTextureToBuffer` compact readback** still emits `RowPitch = rowBytes` and
  `Offset = dstOffset + row*rowBytes` (spec-invalid, works on this driver). A legal fix
  requires the Java side to allocate the readback buffer at `align256(rowBytes)` pitch
  (or native to defer a compaction to the readback-map call). Only the startup self-test
  (8×8) calls it today, so it was reported rather than rewritten.
* The repack costs one CPU memcpy per unaligned upload and up to ~1 MB of UPLOAD scratch
  per command list (bounded by uploaded bytes, freed fence-gated).
* Fix-3 follow-up (not done, `jni_bridge_p68.cpp` is owned by another agent): add
  `tlasFailures` to `RtStats` and the `dx12RtStats` string so the counter is visible in-game.
