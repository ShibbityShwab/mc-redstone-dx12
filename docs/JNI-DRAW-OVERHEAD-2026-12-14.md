# JNI per-draw overhead — measured marshalling cost and the ABI v2 decision

**Date:** 2026-12-14 · **Branch:** `swarm/jni-perf` · **No Minecraft client, no GPU lease.**
Runs here are CPU/JVM only; the in-client numbers below are quoted from `docs/STATUS.md`
(2026-12-14 LOD profile) and are **not** re-measured by this branch.

## 1. What the problem is

The LOD profile (`lod_enabled=1`, RT/FG/HDR off, `render_scale=100`) runs **1188 draws/frame**.
With `DX12_PROF=1` the Java `Dx12RenderPassBackend.drawIndexed` timer reads **2.22 ms/frame**
vs the frozen C++ DLL's **1.24 ms** (frame 16.2 vs 13.39 ms). The native GPU-layer hot path was
already cut ~2× (`df06d01`: LOD-shape push+draw 374–384 → 127–144 ns/draw offscreen), which
recovered only part of the Java-side timer (2.53 → 2.22 ms).

This branch targets the remaining **Java ↔ JNI marshalling** half. It does **not** claim to close
the fps gap: the marshalling share measured below is ~0.3 ms of a 2.22 ms timer, so most of the
residual is somewhere else and is now instrumented (§5).

## 2. What changed

| File | Change |
|---|---|
| `renderer/crates/native/src/bridge.rs` | `dx12PushDescriptors` no longer performs the six `Get<Type>ArrayLength` round trips: it reads `types` (the one array whose contents decide the rest), then only the arrays the decoded binding kinds use. A short/null parallel array is still rejected with the oracle's `parallel array … has N entry/entries` message, rebuilt on the failure path (the length read now happens only there). |
| `java-mod/.../Dx12RenderPassBackend.java` | `DX12_PROF_DRAW=1` opt-in decomposition of `drawIndexed` into push-Java / push-JNI / draw-JNI counters; no cost when off (a `static final` flag). |
| `java-mod/.../Dx12CommandEncoderBackend.java` | prints and resets those counters as a separate `P3 drawpath:` line, so existing `P3 draw:` parsers are untouched. |
| `renderer/tools/jni-bench/` | New offline JNI benchmark (own Cargo workspace; standalone cdylib + Java harness). Measures the exact array sequence, the lean variant, a raw-region variant and the packed direct-`ByteBuffer` shape on a real JVM with **no D3D12 device**. |
| `renderer/docs/ABI-V2-CANDIDATE.md` | Packed push / combined push+draw export proposal, record layout, probe-token negotiation, migration, rollback. Measurement annex to the normative `docs/ABI-V2-PLAN.md` (added on `redstone-render` after this branch's base). **Not implemented** — ABI v1 stays at 199 exports. |
| `renderer/docs/JNI-BRIDGE.md` §4.6.1 | Contract + measurement update. |

## 3. Measurements (this host, CPU only)

`renderer/tools/jni-bench`, JDK 25.0.5.1, `cargo build --release`, median of 9 rounds × 400,000
calls after a 200,000-call warm-up. Every variant returns a checksum over the parsed records and
the harness fails if the variants disagree, so the timings are not dead-code-elided. Four runs
on the same host gave the ranges below; the spread comes from other work on the machine, not from
the harness (the LOD/terrain ordering is stable).

| shape (bindings) | `noop` | current (6 arrays) | **lean (this branch)** | raw regions | packed v2 candidate |
|---|---|---|---|---|---|
| LOD (1 CBV + 1 SRV) | 34.6–35.0 ns | 237–266 ns | **157–182 ns** | 133–162 ns | 72–86 ns |
| terrain (4 CBV + 3 SRV) | 34.8–35.5 ns | 257–291 ns | **190–204 ns** | 165–170 ns | 84–87 ns |

Per frame at 1188 draws (`ns × 1188 / 1e6`):

| | current | lean | raw | packed |
|---|---|---|---|---|
| LOD marshalling | 0.28–0.32 ms | **0.19–0.22 ms** | 0.16–0.18 ms | 0.09–0.10 ms |
| terrain marshalling | 0.31–0.35 ms | **0.23–0.24 ms** | 0.20 ms | 0.10 ms |

So the shipped change removes **~0.09–0.11 ms/frame** of pure JNI marshalling on the LOD shape
(6 × `GetArrayLength` ≈ 80–100 ns/push). The packed candidate would remove another ~0.10 ms and the
combined push+draw entry point another ~0.04 ms (one JNI transition at ~35 ns × 1188).

`noop` (35 ns) is the cost of entering the export, `EnvUnowned::with_env` + `resolve` and the
`ThrowRuntimeExAndDefault` policy check — i.e. the floor any per-draw entry point pays.

## 4. What this does not explain

2.22 ms/frame = 1.87 µs/draw. Measured pieces for the LOD shape:

- marshalling (before this branch): 0.31 ms/frame;
- native push+draw recording (leased-GPU microbench, `df06d01`): 0.13–0.38 µs/draw ≈ 0.15–0.45 ms;
- two JNI transitions: 0.07 ms;
- Java descriptor-table bookkeeping (array fills, `HashMap` lookups; not separately measured here):
  expected ≲ 0.2 ms.

≈ 0.7–1.0 ms is accounted for. **The other ~1.2–1.5 ms is not in this module or in the arrays** and
must be attributed before claiming a fix. Candidate causes (unranked): the global bridge mutex held
by the async worker (`async_render.rs` worker submit/present take the same `BRIDGE` mutex as every
export), native state-bridge work outside the GPU microbench (`Vec<DrawBinding>` per push, handle
resolution, descriptor-plan setup), or GPU/queue back-pressure surfacing inside the draw calls.

## 5. How the next client run settles it

```
DX12_PROF=1 DX12_PROF_DRAW=1   # plus the normal LOD profile
```

adds, once per 300 frames:

```
[dx12-java] P3 drawpath: pushes/frame=… pushJava=…ms pushJni=…ms drawJni=…ms
```

Interpretation matrix:

| result | action |
|---|---|
| `pushJni` ≈ 0.2–0.3 ms, `pushJava` small | marshalling claim confirmed; ABI v2's extra ~0.14 ms/frame is the next v1-external step |
| `pushJava` ≫ `pushJni` | implement the slot-indexed descriptor plan in `Dx12RenderPassBackend` (no ABI change) first |
| `pushJava + pushJni ≪ drawIndexed` | residual is native/outside the marshaller; profile the bridge lock and the state bridge next |

Note the instrumentation itself adds 3 clock reads per draw (~0.1 ms/frame at this draw count), so
`P3 drawpath` totals must not be compared against a non-instrumented `P3 draw` baseline; compare the
three phases against each other.

## 6. Validation performed

- `cargo check --workspace` (renderer) — clean.
- `cargo clippy -p redstone-native --all-targets -- -D warnings` — clean.
- `cargo test -p redstone-native --lib` — **83 passed, 0 failed, 23 ignored** (GPU/API-dependent
  tests). One environmental failure first: `surface_dump` could not create its temp dir under this
  shell's 8.3 `TEMP` alias; it passes with `TMP`/`TEMP` pointed at a normal directory. Not caused by
  this branch and reproducible without the change.
- `scripts/build-renderer.ps1` — release DLL built; `gen_abi.py --verify-dll out/dx12_mc.dll`
  reports **expected=199 actual=199 missing=0 extra=0** (ABI v1 unchanged).
- `gradlew compileJava --no-daemon` — BUILD SUCCESSFUL.
- JNI benchmark above — the only performance evidence in this branch.

## 7. Not validated (and why)

- **No in-client run / no no-regression block** (`AGENTS.md` §5). The assignment forbids a Minecraft
  client and a GPU/client lease, and the GPU was leased by another wave at the time. The rendering
  behavior of the lean marshalling path is a pure cost reduction (same records, same order, same
  errors), but it still needs the client gate before shipping.
- **No GPU-layer microbenchmark** (`crates/gpu/tests/draw_path_perf_gpu.rs`) — same lease reason; the
  native command layer is untouched by this branch.
- **No claim that LOD fps improves.** Expected effect is ≈ 0.1 ms/frame of the 2.22 ms timer unless
  the `pushJni` share turns out to be larger in-client than this host's JVM measurement.

## 8. Reproduction

```powershell
# offline marshalling profile (no device, no lease)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File renderer\tools\jni-bench\run.ps1

# build + ABI gate
.\scripts\build-renderer.ps1
python renderer\tools\abi\gen_abi.py --verify-dll renderer\out\dx12_mc.dll
```
