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
| `renderer/crates/native/src/bridge.rs` | `dx12PushDescriptors` still validates **all six** parallel arrays against `count` before any read (the oracle's caller-error contract: a short array is rejected even when the decoded kinds never read it) and keeps its `parallel array … has N entry/entries` text verbatim; what changed is the check itself — one raw `GetArrayLength` per array plus a single pre-batch pending-exception check instead of the `jni` crate safe `len()` wrapper's three table calls each. It then copies only the arrays the decoded binding kinds use. |
| `java-mod/.../Dx12RenderPassBackend.java` | `DX12_PROF_DRAW=1` opt-in decomposition of `drawIndexed` into push-Java / push-JNI / draw-JNI counters; no cost when off (a `static final` flag). |
| `java-mod/.../Dx12CommandEncoderBackend.java` | prints and resets those counters as a separate `P3 drawpath:` line, so existing `P3 draw:` parsers are untouched. |
| `renderer/tools/jni-bench/` | New offline JNI benchmark (own Cargo workspace; standalone cdylib + Java harness). Measures the exact array sequence, the shipped guarded shape, a raw-region variant, the packed direct-`ByteBuffer` shape and a contract-invalid lean baseline on a real JVM with **no D3D12 device**. It also asserts the verifier's contract case every run: a short `lengths[]` the LOD/terrain kinds never read must be rejected by current/guarded/raw and is accepted only by the diagnostic lean variant. |
| `renderer/docs/ABI-V2-CANDIDATE.md` | Packed push / combined push+draw export proposal, record layout, probe-token negotiation, migration, rollback. Measurement annex to the normative `docs/ABI-V2-PLAN.md` (added on `redstone-render` after this branch's base). **Not implemented** — ABI v1 stays at 199 exports. |
| `renderer/docs/JNI-BRIDGE.md` §4.6.1 | Contract + measurement update. |

## 3. Measurements (this host, CPU only)

`renderer/tools/jni-bench`, JDK 25.0.5.1, `cargo build --release`, median of 9 rounds × 400,000
calls after a 200,000-call warm-up. Every variant returns a checksum over the parsed records and
the harness fails if the variants disagree, so the timings are not dead-code-elided. Four runs
on the same host gave the ranges below; the spread comes from other work on the machine, not from
the harness (the LOD/terrain ordering is stable).

| shape (bindings) | `noop` | current (6 arrays) | **guarded (shipped)** | lean (contract-invalid) | raw regions | packed v2 candidate |
|---|---|---|---|---|---|---|
| LOD (1 CBV + 1 SRV) | 32.9–37.9 ns | 225–289 ns | **189–248 ns** | 148–228 ns | 162–208 ns | 71–89 ns |
| terrain (4 CBV + 3 SRV) | 32.1–38.0 ns | 243–323 ns | **219–276 ns** | 173–251 ns | 179–232 ns | 76–94 ns |

Per frame at 1188 draws (`ns × 1188 / 1e6`):

| | current | guarded (shipped) | raw | packed |
|---|---|---|---|---|
| LOD marshalling | 0.27–0.34 ms | **0.22–0.29 ms** | 0.19–0.25 ms | 0.08–0.11 ms |
| terrain marshalling | 0.29–0.38 ms | **0.26–0.33 ms** | 0.21–0.28 ms | 0.09–0.11 ms |

So the shipped change removes **~0.04–0.07 ms/frame** of pure JNI marshalling on the LOD shape
(30–57 ns/push of safe-wrapper overhead; the six length checks themselves stay, because the
verifier correctly showed that dropping them changes the oracle's contract). The packed candidate
would remove another ~0.10–0.15 ms and the combined push+draw entry point another ~0.04 ms (one
JNI transition at ~35 ns × 1188). The earlier "lean" revision of this branch (length checks
removed entirely) measured 0.19–0.22 ms/frame on the same shape but **accepted a short unused
array**, so it was rejected and replaced by the guarded shape documented above.

`noop` (35 ns) is the cost of entering the export, `EnvUnowned::with_env` + `resolve` and the
`ThrowRuntimeExAndDefault` policy check — i.e. the floor any per-draw entry point pays.

## 4. What this does not explain

2.22 ms/frame = 1.87 µs/draw. Measured pieces for the LOD shape:

- marshalling (before this branch): 0.27–0.34 ms/frame;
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
- **Contract test (added after the verifier defect):** `jni-bench` every run passes arrays where
  `lengths[]` is shorter than `count` although the LOD/terrain kinds never read it; current,
  guarded and raw all throw the `parallel array … has N entry/entries` caller error, and only the
  diagnostic lean variant accepts it. The shipped guarded shape therefore keeps the frozen
  bridge's all-six validation while removing the safe-wrapper overhead.

## 7. Not validated (and why)

- **No in-client run / no no-regression block** (`AGENTS.md` §5). The assignment forbids a Minecraft
  client and a GPU/client lease, and the GPU was leased by another wave at the time. The rendering
  behavior of the guarded marshalling path is the oracle's (same records, same order, same
  length checks, same errors), but it still needs the client gate before shipping.
- **No GPU-layer microbenchmark** (`crates/gpu/tests/draw_path_perf_gpu.rs`) — same lease reason; the
  native command layer is untouched by this branch.
- **No claim that LOD fps improves.** Expected effect is ≈ 0.04–0.07 ms/frame of the 2.22 ms timer unless
  the `pushJni` share turns out to be larger in-client than this host's JVM measurement.

## 8. Reproduction

```powershell
# offline marshalling profile (no device, no lease)
powershell.exe -NoProfile -ExecutionPolicy Bypass -File renderer\tools\jni-bench\run.ps1

# build + ABI gate
.\scripts\build-renderer.ps1
python renderer\tools\abi\gen_abi.py --verify-dll renderer\out\dx12_mc.dll
```
