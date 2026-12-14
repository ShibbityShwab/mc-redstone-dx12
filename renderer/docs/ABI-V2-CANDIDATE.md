# ABI v2 candidate — packed push/draw marshalling (measurement annex)

**Status: proposal only. ABI v1 is unchanged at 199 exports on this branch.** This is the
measurement annex the JNI-per-draw work asked for: the offline numbers show that the remaining
marshalling cost cannot be removed without an additive entry point, so the shape is specified here
instead of being added unilaterally. The normative v2/rename decision memo is
`docs/ABI-V2-PLAN.md` (added on `redstone-render` after this branch's base); this file supplies
only the per-draw measurements and the record layout that memo's option A would need. It should be
folded into that memo or archived once the owner decides.

## Why (measured, not estimated)

`renderer/tools/jni-bench` loads a standalone cdylib in a real JVM (JDK 25, no D3D12 device, no GPU
lease) and times the exact array-region sequence `dx12PushDescriptors` performs today. Median of 9
rounds × 400,000 calls; ranges are from four runs on 2026-12-14, `swarm/jni-perf`:

| shape | `noop` (JNI floor) | current 6 arrays | guarded (shipped, contract-preserving) | raw regions | packed direct buffer |
|---|---|---|---|---|---|
| LOD (1 CBV + 1 SRV) | 33–38 ns | 225–289 ns | **189–248 ns** | 162–208 ns | **71–89 ns** |
| terrain (4 CBV + 3 SRV) | 32–38 ns | 243–323 ns | **219–276 ns** | 179–232 ns | **76–94 ns** |

At the LOD profile's 1188 draws/frame that is **0.27–0.34 ms → 0.22–0.29 ms** for the shipped
guarded ABI v1 path (≈ 0.04–0.07 ms/frame saved) and **→ 0.08–0.11 ms** for the packed candidate,
i.e. another **0.10–0.15 ms/frame** of pure marshalling. The combined push+draw entry point also
removes the second JNI transition (`dx12DrawIndexed`, ~35 ns = **0.04 ms/frame**) and one
bridge-lock acquisition. The packed shape must validate `count * 48 <= capacity`, which is the
whole six-array length contract in one comparison.

The gap those numbers do *not* explain is why the in-client `drawIndexed` timer reads 2.22 ms/frame
(`docs/STATUS.md`); `DX12_PROF_DRAW=1` now splits that timer into push-Java / push-JNI / draw-JNI so
the next client run attributes the rest. ABI v2 is a marshal-cost fix, not a claim that it closes
the LOD gap.

## Proposal

Two additive exports (ABI v2 = 201 `Java_*` exports, 199 Java natives):

| Export | Java declaration | Purpose |
|---|---|---|
| `dx12PushDescriptorsPacked` | `static native boolean dx12PushDescriptorsPacked(long ctx, int count, ByteBuffer records)` | v1 `dx12PushDescriptors` without the six parallel arrays. |
| `dx12PushDrawIndexedPacked` | `static native boolean dx12PushDrawIndexedPacked(long ctx, int count, ByteBuffer records, int indexCount, int instanceCount, int firstIndex, int baseVertex, int firstInstance)` | one call for the `pushDescriptors` + `drawIndexed` pair every terrain draw issues. |

Version negotiation adds **no symbol**: follow `docs/ABI-V2-PLAN.md` §3.3 — append an `abi=2` token
to the `dx12CreateDevice` probe string and cache it in `Dx12Native.isV2()` (zero new exports).
Never infer the level from symbol resolution: an `UnsatisfiedLinkError` arrives at the first v2
call site, mid-frame.

### Record layout (fixed 48-byte stride, little endian)

| offset | type | field |
|---|---|---|
| 0 | int64 | binding kind ordinal (`0` CBV, `1/3/4/7` texture SRV, `2` texel SRV, `5` structured UAV, `6` structured SRV) — same ordinals `state::push_binding_kind` already decodes |
| 8 | int64 | buffer handle (0 for a texture binding) |
| 16 | int64 | buffer offset |
| 24 | int64 | buffer length / structured stride in the low 32 bits |
| 32 | int64 | texture-view handle (0 for a buffer binding) |
| 40 | int64 | texel format ordinal in the low 32 bits (0 otherwise) |

`count` remains authoritative; the buffer capacity must be `>= count * 48`. The native side must
copy/consume the records during the call and never retain the pointer (the direct buffer is
GC-owned, exactly like the `dx12MapBuffer` ByteBuffer contract in `ABI.md` §4.5).

### Java side

`Dx12RenderPassBackend` already owns reusable parallel arrays; it would own one
`ByteBuffer.allocateDirect(48 * maxBindings)` (`LongBuffer` view) instead, written with plain Java
stores in the same `pushDescriptors()` loop. No per-draw Java allocation and no
`Get<Type>ArrayRegion` at all — the native side parses the buffer once.

### Migration

1. **Tooling precondition first** (`docs/ABI-V2-PLAN.md` §1.4, §5 T1/T3). Additive symbols fail
   `gen_abi.py --check` and `--verify-dll` today because both compare against the frozen name set;
   an addition slot in the manifest, the prefix-parameterised stub audit and `ABI.md` regeneration
   must land **before** the new symbols, or the gate cannot tell "extra symbol" from "drift".
2. **Feature detection next.** `Dx12Native` caches `isV2()` from the probe token
   (`docs/ABI-V2-PLAN.md` §3.3), read once at device creation — never from symbol resolution.
3. **Java keeps both call sites.** `pushDescriptors()`/`drawIndexed()` branch on the cached version:
   v2 uses the packed pair, v1 uses the current calls unchanged. The frozen C++ DLL (v1, 199
   exports) therefore keeps working with the same jar, which is what the C++/Rust parity harness
   needs.
4. **Kill switch.** `DX12_JNI_V2=0` forces the v1 pair even against a v2 DLL, for an A/B on the LOD
   scene without a rebuild.
5. **Default-on gate.** Ship v2-on only after a client LOD A/B shows `P3 drawpath: pushJni` dropping
   by the measured amount *and* the no-regression block from `AGENTS.md` §5 is clean. Until then the
   Rust DLL may export the symbols (feature-detected, unused) while Java keeps v2 off. That is
   additive and does not disturb the 199-export v1 contract, but it still raises the export count,
   so it remains an owner decision per `AGENTS.md` §10 ("dependencies/SDKs, merge to main").
6. **Gates to update with the wave:** `renderer/tools/abi/gen_abi.py` manifest + `ABI.md`
   (regenerate, never hand-edit), `stub_audit.py` allowlist, and the temp-JVM smoke's 197-native
   count.

Sequencing note: `docs/ABI-V2-PLAN.md` §4.5 concludes that the 1188-draw terrain path does not
need a new export to be batched, and that the cheaper lever is the disabled
`maxDrawIndirectDrawCount` (~§4.4). This annex is therefore about the *marshalling cost of the
existing per-draw pair*, not a prerequisite for that lever; if the indirect lever lands first the
push count falls and v2's absolute ceiling falls with it.

### Rejected alternative

Repurposing the existing six array parameters (e.g. packing type+buffer+offset into `buffers`) keeps
the export count but silently changes the contract the frozen C++ DLL implements; a jar built for the
packed shape would feed garbage into the C++ reference build and break every parity run. Not an
option.

## What would settle the decision

One client run with `DX12_PROF=1 DX12_PROF_DRAW=1` on the LOD profile:

- if `pushJni` ≈ 0.22–0.29 ms/frame, the benchmark predicts the in-client marshalling share and v2's
  ~0.10 ms is real;
- if `pushJava` dominates, the next step is the slot-indexed descriptor plan (no ABI change) and v2
  can wait;
- if `pushJava + pushJni` is far below 2.22 ms, the residual is outside this module (native state
  bridge, bridge lock, or GPU back-pressure) and ABI v2 must not be sold as the fix.
