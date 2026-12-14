# ABI v2 and the Java package rename — plan and decision memo

**Status:** proposal. Tooling for T1/T3 landed 2026-12-14 (§5, §7 S0); no Java, Rust, native or build
file was changed by this document. The v2 additions slot stays empty (`mode=v1`).
**Write scope:** this file. **Evidence date:** 2026-12-14, branch `redstone-render`.
**Owner decisions required:** §8.

> **Update 2026-12-14 (branch `swarm/mc-mdi`):** the first v2 addition has landed —
> `dx12DrawIndexedBatch` (the terrain per-draw `ChunkSection` root-CBV batch). The contract is now
> `additionsMode=v2`, **200 exports / 198 Java natives**, with the `abi=2` probe token and a v1
> serial fallback. This is the owner-gated contract change the memo anticipated; the client smoke
> is still pending. Details: [MDI-BATCH-2026-12-14.md](MDI-BATCH-2026-12-14.md).

> **Policy conflict, stated up front.** `docs/PRODUCT.md` §8.4 (line 210) says *"no 'V2' docs"* and
> fixes the canonical doc set at PRODUCT / ARCHITECTURE / STATUS / HARNESS / TESTING / NAMING. This
> file is a **decision memo**, not a second contract. If the owner takes the additive path, the
> normative text belongs in the generated [ABI.md](../renderer/docs/ABI.md) plus one row in
> PRODUCT §8, and this file should be archived. It exists because one decision spans the Java tree,
> the ABI generator, the frozen-oracle gate and the LOD performance item at once, and no existing
> document owns all four.

---

## 0. What was verified live for this memo

| Check | Command | Result (2026-12-14) |
|---|---|---|
| Contract drift | `python renderer/tools/abi/gen_abi.py --check` | `OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17 unaccounted=0 signatures=197 cpp_sigs=197 cpp_sig_exceptions=1 doc=fresh regen=safe cpp_sources=13`, exit 0 |
| Signature gate (Java) | `gen_abi.py --verify-javap <javap -p -s Dx12Native.class>` | `javap OK java=197 descriptors=197`, exit 0 (re-run for this memo against the built class, JDK 25) |
| Signature gate (oracle) | `--check`'s `cpp_sigs=197 cpp_sig_exceptions=1` + `data/cpp-java-signature-exceptions.txt` | 197 frozen C++ bridges compared; 1 accepted divergence (`dx12AsyncSendCommandsReady`), reason recorded |
| Generator tests | `python -m unittest discover -s renderer/tools/abi` | `Ran 41 tests`, `OK`, exit 0 (22 before the T1/T3 tests landed) |
| Stub accounting | `python renderer/tools/abi/stub_audit.py --json` | `exports=199 implemented=182 stubs=17 intentional=17 unaccounted=[]`, exit 0 |
| Prefix/class registry | `stub_audit.py --json` after T3 | `classes=[com.xgdt…Dx12Native] prefixes=[Java_com_xgdt…] unregistered=[]`; a second declared class is counted and an unregistered `Java_*` prefix exits 1 |
| Additions slot | `gen_abi.py --check --json` after T1 | `additions=[] additionsMode="v1" signatures=197 snapshot=197 cppSigUnlisted=0 cppSigStale=0`; an unsnapshotted addition fails with `snapshot missing Java declaration` |
| Unit-tier ABI sensor | `python factory/cli.py check-static` | `static.abi_contract=pass` — `199 exports (197 Java + 2 orphans); cpp_sigs=197 exceptions=1 unlisted=0 stale=0; descriptors 197/197; additions=0 mode=v1` |
| Oracle snapshot | `renderer/tools/abi/data/cpp-exports.txt` | 199 `Java_*` + 9 non-JNI = 208 named exports |
| Java surface | recursive count under `java-mod/src/main/java` | **83** files, **9** packages |
| Symbol prefix | `Java_com_xgdt_dx12_dx12_Dx12Native_` | **35** characters, constant for all 199 |

All 199 symbols therefore have the shape `Java_com_xgdt_dx12_dx12_Dx12Native_<method>`
(method names 8–36 chars, none containing `_`). The prefix is asserted once per tool:
`gen_abi.py:38` (`SYMBOL_PREFIX`), `stub_audit.py:17` (audit regex), and
`renderer/docs/PORTING-MANIFEST-support.md:103-105` (the written rule).

> **Line numbers are as of this commit.** Concurrent work is regenerating `renderer/docs/ABI.md`
> and editing `gen_abi.py` / `abi_manifest.json` / `stub_audit.py`; the *findings* below are about
> those tools' structure, not about a line offset. Re-run the §0 commands before quoting a number.

---

## 1. The contract as it stands

### 1.1 JNI symbol naming constraints (this is what a rename actually costs)

The JVM resolves a native method by synthesising a symbol from the **class name**, not from the
library, the JAR or the method descriptor:

```
Java_ + mangle(package.Class) + _ + mangle(method)           # short name, tried first
                   ...              + __ + mangle(argTypes)   # long name, only if the short name is absent
mangle: '.'/'/' -> '_'   '_' -> '_1'   ';' -> '_2'   '[' -> '_3'   non-ASCII -> '_0XXXX'
```

Four consequences fix the whole design space:

1. **The symbol depends only on the FQN + method name** (the argument types appear only in the long
   form). Neither the current package nor the class carries an `_`, so no `_1` escaping exists
   anywhere today — `PORTING-MANIFEST-support.md:104-105` states this and says to keep it that way.
   A package containing `_` (e.g. `com.redstone_render`) would inject `_1` into **all 199** symbols
   for no benefit.
2. **Renaming the package or the class changes all 199 symbols.** Changing a method *parameter type*
   changes **no symbol at all** — which is why it is the dangerous edit (§1.4).
3. **Adding a Java overload of an existing native method is unsafe.** The VM finds the short name
   first; both overloads would bind the same function and the second would be called with the wrong
   register layout. v2 must use *new distinct method names*, never overloads.
4. **Nothing else in the pair depends on the symbol text.** There is no `RegisterNatives`, no
   `JNI_OnLoad`, and no `FindClass` of the native class anywhere in `renderer/crates`; the native
   side never names the class. Binding is resolution-time only.

### 1.2 Java surface inventory

| Package | Files | Notes |
|---|---|---|
| `com.xgdt.dx12` | 1 | `Dx12Mod` (Fabric `client` entrypoint) |
| `com.xgdt.dx12.bench` | 1 | `Dx12BenchEntrypoint` (Fabric `client` entrypoint; the harness hook) |
| `com.xgdt.dx12.config` | 1 | `Dx12Config` |
| `com.xgdt.dx12.d3d12` | 4 | `Dx12AdapterInfo`, `Dx12Device`, `Dx12DeviceContext`, `Dx12Exception` — **dead: zero references outside the package** |
| `com.xgdt.dx12.dx12` | 32 | includes `Dx12Native` (the ABI class) and `Dx12FenceCallback` |
| `com.xgdt.dx12.gui` | 3 | settings screens |
| `com.xgdt.dx12.lod` | 5 | LOD meshing/caches |
| `com.xgdt.dx12.mixin` | 33 | `redstonerender.mixins.json` `"package"` |
| `com.xgdt.dx12.shaderpack` | 3 | shader-pack loader |

Only two classes are load-bearing for the ABI:

* `com.xgdt.dx12.dx12.Dx12Native` — 197 `public static native` declarations. Its own
  Javadoc states the constraint: *"this class MUST be `com.xgdt.dx12.dx12.Dx12Native` and method
  names MUST match exactly"* (`Dx12Native.java:11-14`).
* `com.xgdt.dx12.dx12.Dx12FenceCallback` — appears in one descriptor
  (`dx12AsyncFenceRegisterCallback`). Descriptors are documentation / long-name territory, **not**
  symbol territory: moving it changes no symbol. It still moves with a rename.

Identity work already done: mod id `redstonerender`, `archivesName = 'redstonerender'`
(`java-mod/build.gradle:9-11`), asset/lang/mixin namespaces, `fabric.mod.json` `id`/`name`.
What remains is `group = 'com.xgdt.dx12'` (`build.gradle:7`) and the package tree itself.

### 1.3 Who consumes the symbols

Only two binaries ever bind these 199 symbols:

1. this mod's JAR, which extracts the DLL it ships (`Dx12Native.loadNativeLibrary`), and
2. the **frozen C++ oracle** `native/out/dx12_mc.dll` (tag `cpp-reference-2026-12-13`), kept only as
   the A/B reference for parity benchmarking.

There is no third-party binder, no FFM/`jextract` consumer, and none planned before parity
(`PRODUCT.md:160-163` keeps FFM as "a later, independent option"). So *"v1 stability"* means
**"the C++↔Rust drop-in diff stays meaningful"**, not "external code links us". That single fact
makes the rename a scheduling question rather than a compatibility event.

### 1.4 What the gates can see — and what is still blind

This is the most important section for both halves of the task. The first gap below was closed
during the writing of this memo; the other two (T1 additions, T3 prefix coverage) were closed a pass
later, on 2026-12-14.

| Gate | Compares | Blind to |
|---|---|---|
| `gen_abi.py --check` | **name sets** (Java ↔ manifest ↔ frozen snapshot plus manifest `additions`) **+ every Java descriptor vs the checked-in snapshot** (`validate_signatures`) **+ each Rust export's signature shape vs what the generator would emit** (`plan_export_files`) **+ every frozen C++ bridge's JNI types vs the Java descriptor** (197 compared) **+ ABI.md freshness** + manifest-status/allowlist agreement + additions-anchor/implemented rules | the compiled binary and bytecode (separate `--verify-dll` / `--verify-javap` gates); a Rust export under no registered declaration prefix fails rather than being skipped |
| `gen_abi.py --verify-dll` | **name sets only**, `missing`/`extra` must both be 0 (dumpbin carries no descriptors) | signatures; any intentional addition |
| `gen_abi.py --verify-javap` | compiled-class descriptors vs the Java source snapshot — the only gate that crosses source → bytecode | the oracle; additions |
| `stub_audit.py` (`:16-18`, `:39-53`) | method name + whether the body calls a real crate fn, for **every declaration class registered in `abi_manifest.json`** (+ `--class`/`--prefix`) | signatures; an unregistered `Java_*` prefix is reported as `UNREGISTERED` and fails the audit (closed for T3, 2026-12-14) |
| `count_java_callers` | literal `Dx12Native.` occurrences | a second declaration class (reports 0 callers) |

1. **Descriptor coverage: closed for v1 (2026-12-14) — by two gates, not one.** `--check` rebuilds
   every descriptor from `Dx12Native.java`, compares it to
   `renderer/tools/abi/data/java-signatures.txt` (197 pinned descriptors), re-parses each Rust export
   and refuses to proceed if its signature shape differs from what the generator would emit, **and**
   compares all 197 frozen C++ bridge parameter/return JNI types to the Java descriptor. Accepted
   divergences must be listed with a reason in
   `renderer/tools/abi/data/cpp-java-signature-exceptions.txt` (unlisted or stale entries fail).
   **`--check` does not inspect bytecode.** That is `--verify-javap`'s job, re-run for this memo:
   `javap OK java=197 descriptors=197`. So the earlier "`int`→`long` passes every gate" hole is
   **closed for v1 when both are run**: `--check` proves source ↔ snapshot ↔ Rust shape ↔ frozen C++,
   `--verify-javap` proves source ↔ bytecode, and only the combination leaves no unverified edge.
   A rename now churns the snapshot (its header and the one `Dx12FenceCallback` descriptor) without
   changing any native signature: that churn is legitimate and must not be read as a contract break.
   **The one exception is itself evidence.** v1 has exactly one recorded Java/C++ divergence —
   `dx12AsyncSendCommandsReady`: Java declares `boolean`, the frozen C++ returned `void`
   (`Dx12Native.java:588` vs `native/src/jni_bridge_p3.cpp:405`), so the value Java read was
   undefined. It is harmless today only because the single call site discards it
   (`Dx12CommandEncoderBackend.java:746`), and the Rust side now returns a real boolean. So the
   oracle is *almost* the v1 definition, not exactly it (§6, rule 6).
2. **Prefix coverage: closed for the registered classes (2026-12-14).** `stub_audit.py` derives its
   prefixes from `abi_manifest.json` `declaration_classes` (plus `--class`/`--prefix`) and reports a
   `Java_*` export under no registered prefix as `UNREGISTERED` (exit 1), so a second declaration
   class can neither stop being counted nor ship invisible. `count_java_callers` still greps only
   `Dx12Native.` and reports 0 callers for a second class: that is an adapter-reachability fact, not
   accounting.
3. **Oracle-bound for the frozen set; additions are now expressible.** The freeze snapshot is a dump
   of a binary that can never be rebuilt (`AGENTS.md` §1), so an undeclared extra symbol still fails
   both gates. The T1 additions slot is the explicit "expected addition" concept: `--check` and
   `--verify-dll` now compare against the frozen 199 ∪ manifest `additions`, print the addition names,
   and leave `orphans` unchanged. With the slot empty (`mode=v1`) the gates behave exactly as before;
   populating it is an owner-approved v2 action (§6 rule 7), not a routine tool change.

---

## 2. The Java package rename

### 2.1 Counted surface

| Item | Count | Kind |
|---|---|---|
| `package com.xgdt.dx12…;` declarations | 83 | compiler-checked |
| cross-package `import com.xgdt.dx12…;` | 67 | compiler-checked |
| fully-qualified references in code | 6 | compiler-checked |
| **string literals containing the package** | **6 in 3 files** | **silently unchecked** |
| `group = 'com.xgdt.dx12'` in `build.gradle` | 1 | build metadata (no symbol) |
| JNI symbols affected | **199** | the whole contract |

The six literals are the entire silent-failure surface:

* `fabric.mod.json:19-20` — the two entrypoint class names. Miss one and the mod loads without its
  bench hook, so `scripts/bench.ps1` has no in-process harness and every client run fails (loud, but
  only at bench time).
* `redstonerender.mixins.json:3` — `"package": "com.xgdt.dx12.mixin"`. Miss it and the 33-mixin
  config fails to apply (`defaultRequire: 1` ⇒ hard failure), not a silent skip.
* `Dx12StackSampler.java:79`, `:101-102` — profiler self-filtering by package prefix. Miss it and
  the profiler starts counting its own frames: the build is green and the `[dx12-prof]` histograms
  quietly shift (the `OURS` ratio inflates). **This is the only silent one.**

Two non-Java dependents also hardcode the path:

* `renderer/crates/rt/src/gbuffer.rs:1718-1731` — a `#[test]` that reads
  `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java` as the **authority** for the
  86-float camera block. A rename makes `cargo test -p redstone-rt` panic (`cannot read …`) — loud,
  but a Java-only change would not think to run a Rust test.
* `gen_abi.py:5`, `:634` and `abi_manifest.json:5` — the default `--java` path and the documented
  source-of-truth string.

### 2.2 What the rename does *not* break

Worth recording, because it is the cheap part: mixin **targets** are unaffected (the 33 `javap`-
verified targets keep their signatures); the DLL filename, config filename, logger names and asset
namespaces are already `redstonerender`; `DeviceLimits`/`DeviceFeatures` record shapes and every
native signature are untouched; no `JNI_OnLoad`, no `RegisterNatives`, no `FindClass`.

Also: the four `com.xgdt.dx12.d3d12` classes should be **deleted, not renamed** — `PRODUCT.md:211`
already requires deleting dead code, and the duplicate `Dx12Device` name across two packages is a
rename hazard (an IDE "move class" prompt will offer to update the wrong one).

### 2.3 Rename options

| ID | Option | Symbol change | Migration steps | Failure modes |
|---|---|---|---|---|
| **R0** | Keep `com.xgdt.dx12.*` until cutover | none | none on the native side | `xgdt` branding survives in a non-user-visible surface; `PRODUCT.md:207-208` asks to remove `xgdt` from *user-visible* surfaces, which this is not |
| **R1** | Atomic rename of all 83 files + 199 symbols in one commit (JAR and DLL shipped together) | **all 199 at once** | editor-based package move (`AGENTS.md` §2.3: never a PowerShell rewrite — a BOM'd `WriteAllText` has broken this build before); hand-fix the 6 literals and `build.gradle:7`; regenerate stubs (`gen_abi.py`) with the new `SYMBOL_PREFIX`; update `stub_audit.py:17`, the `gbuffer.rs` test path, and `PORTING-MANIFEST*.md` | every mismatch is a **hard link failure** at `System.load`/first call; but *while the C++ lane exists* the renamed JAR can no longer run against the oracle ⇒ the parity A/B lane dies mid-wave |
| **R2** | Dual-prefix shim: export all 199 twice (`com_xgdt…` and the new prefix) | 398 symbols | as R1 plus: emit two thin wrappers per method; keep both until the C++ lane is deleted | doubles the generated surface (~3.6 k lines of pure argument passing); two prefixes to keep in sync; the audit/callers tools must learn both; the "temporary" alias set is the kind of thing that survives three releases |
| **R3** | Rename only the *new* (v2) surface into the new package; old class stays until cutover | 0 old + N new | new declaration class in the new package; new code targets it; delete the old class at W7 | two declaration classes for one ABI during the transition; the §1.4 prefix-blind tools must be fixed first |

**Cost of R2 is real but mechanical:** the Rust export wrapper is a thin forwarding shim over
`crate::bridge::*` (`renderer/crates/native/src/exports/w2.rs:632-647` for `dx12DrawIndexed`), so a
second wrapper duplicates ~15 lines of argument passing and *zero* logic. The macro-free alternative
— one `#[export_name = "…"]` alias per method — is the same shape. There is no runtime cost:
resolution picks exactly one symbol.

---

## 3. Additive ABI v2

### 3.1 The freeze rule (what "additive" must mean)

> **v1 symbols are frozen in name *and* descriptor. v2 = v1 ∪ A, with A non-empty and disjoint.
> No existing symbol may be renamed, re-signatured or removed while the oracle exists.**

Re-signaturing is the trap: a lone `--verify-dll` run compares **names only** (§1.4) and would not see
it. The descriptor chain closes this for the **frozen 197** — the checked-in snapshot is the anchor, so
a changed Java descriptor (`validate_signatures`) or a changed Rust export shape (`plan_export_files`)
fails `--check` before it can ship. The remaining risk moves to **reviewed refreshes**: `--dump-signatures`
is a deliberate act that blesses whatever the source now says. A v2 addition is **not** silently
accepted today: `validate_signatures` builds its expected set from every Java native, so an addition
without a snapshot entry fails immediately with `snapshot missing Java declaration: <name>`. The
policy point (§6 rule 7) is that a future additions-capable gate must *keep* that coverage — if v2
mode ever stops demanding a snapshot entry for additions, every later descriptor change to an
addition becomes invisible.

The freeze rule also already admits one **documented exception** (§1.4 item 1): `dx12AsyncSendCommandsReady`
is pinned by the Java declaration, not the oracle. The descriptor set is therefore *"the snapshot plus
a reviewed exception list"*, not *"byte-identical to the frozen DLL"* — any future claim of the latter
has to reconcile that entry first.

The three existing exports that a batch would want (`dx12AsyncBundleRecordPartition{,Shared}`,
`dx12AsyncBundleSetDescriptorTable`) have **0 Java call sites** (inventory rows 11-13 of
[ABI.md](../renderer/docs/ABI.md), each "Java callers 0"), which makes it tempting to just
re-signature them. Don't: a new symbol costs one line, and a changed one costs the contract.

### 3.2 Options for the additive half

| ID | Shape | Java side | Native side | Failure modes |
|---|---|---|---|---|
| **A** | New export(s) under the **same** class (`Java_com_xgdt…_dx12DrawBatch`) | new `public static native` in `Dx12Native` | 1 new export + behaviour | v1 DLL ⇒ `UnsatisfiedLinkError` on **first invocation**; must be probed, not assumed (§3.3). Also breaks the exact-count docs (`197/199`) and `--check` until the generator learns additions |
| **B** | New declaration class in a **new package**, v2 methods only | e.g. `com.redstonerender.native.NativeV2` | second prefix in generator + audit | two classes to keep aligned; §1.4 prefix-blind tools must be fixed first; `count_java_callers` reports 0 for every v2 method |
| **C** | Adopt an existing **orphan** instead of adding a symbol | 1 declaration line | **none** — already implemented in both DLLs | none on the DLL side. `dx12DrawIndexedIndirectCount`'s parameter order is `ctx, commands, offset, countBuffer, countOffset, maxCommandCount` (`native/src/jni_bridge_p6.cpp:175-180`); Rust already records the real call (`exports/w6.rs:897-917` → `bridge::draw_indexed_indirect_count` → `state::record_indexed_indirect` with a count buffer), so only `java` + the manifest `orphans` list change. `ABI.md` now records it as *IMPLEMENTED (orphan): the Rust body is wired; it has no Java declaration or caller, so the adapter cannot reach it* |
| **D** | No new export; solve it in Java + existing exports | none | none | the §4 investigation says the terrain batch is not expressible today |

**C is the cheapest possible v2 and nobody is blocked on it.** Both DLLs already export a GPU-count
indirect draw (`ExecuteIndirect` + count buffer) that Java has never declared, and the Rust side is
not a stub: it records the real D3D12 call. If a GPU-built batch is ever wanted, the primitive to
submit it exists today on both sides — the *entire* change is
`public static native boolean dx12DrawIndexedIndirectCount(...)` plus removing the name from
`abi_manifest.json` `orphans`. The other orphan goes the opposite way: `dx12RtGbufferWaterMask` is a
genuine no-op stub in Rust (`exports/w6.rs:966-971`), superseded by the `waterMask` parameter of
`dx12RtGbufferFrame`, and should be *dropped* at cutover rather than adopted.

### 3.3 Runtime negotiation (no new export required)

`dx12CreateDevice` already returns a probe string whose *shape* is a de-facto contract: the C++ side
emits `"<adapter> (D3D_FEATURE_LEVEL_a_b); <self-test>"` (`native/src/jni_bridge.cpp:50-59`), the
Rust side mirrors it (`renderer/crates/native/src/state.rs:2029-2043`), and Java parses the adapter
name out of it with `indexOf(" (")` (`Dx12Device.java:971-977`). Appending a token **after** the
parenthesis cannot affect that parse and is visible in `latest.log`:

```
"[dx12] Device probe + resource self-test: {}"   # Dx12Device.java:153-154
```

So: `abi=2` (or `abi=1,2`) appended to the probe string, read once at device creation, cached in
`Dx12Native.isV2()`. That is the version gate, and it costs **zero symbols**. Do not infer the level
from "did the symbol resolve" — an `UnsatisfiedLinkError` is thrown per call site and is far too late
for a pipeline that is already mid-frame.

**Compatibility matrix** (asymmetry is the point):

| JAR \ DLL | v1 oracle | v2 Rust |
|---|---|---|
| v1 JAR | works (shipped today) | works — a superset DLL is drop-in for v1 |
| v2 JAR | **works only if every v2 call is probe-guarded and falls back**; otherwise `UnsatisfiedLinkError` at the first v2 call | works |

The A/B parity lane runs a v2-capable JAR against the *v1* oracle, so for as long as that lane
matters, every v2 capability needs a v1 fallback path — which is exactly the guard structure that
keeps v2 honest.

### 3.4 Migration steps (same for A/B, order matters)

1. Fix the tools **first** (§5, T1/T3; all three landed 2026-12-14): the manifest `additions` slot with
   a mandatory snapshot anchor, a prefix-parameterised audit driven by `declaration_classes`, and the
   `static.abi_contract` unit-tier sensor — the descriptor diff already exists, so a signature change is
   no longer the risk; an unexpressive symbol set is.
2. Add the v2 symbol(s) + Java declaration + Rust wrapper; classify as `implemented` (a v2 *stub*
   shipping is unacceptable — `stub_audit.py` will flag it unless allowlisted, and it should not be
   allowlisted).
3. Add the probe token; make the Java entry point probe-guarded with a v1 fallback.
4. Land behind a config flag defaulting off; prove both paths in-world.
5. Only then decide the default.

---

## 4. Does LOD batched draw really need a new export?

**Short answer: no, not for the measured hot path — and the "LOD" part of the name is a
misattribution.** Two independent investigations and the repo's own profile agree on this.

### 4.1 What the LOD renderer actually draws

`Dx12LodRenderer.renderFrame` issues **two** draws per frame: one merged voxel mesh
(`dx12DrawIndexed`, `Dx12LodRenderer.java:1265`) and one heightfield
(`dx12DrawIndexedIndirect`, `:1275`, with a CPU fallback at `:1278`). There is no per-section loop in
the LOD path to batch. The 1188 draws/frame in the profile are **vanilla 26.4 terrain**.

### 4.2 Where the 1188 draws come from

`ChunkSectionsToRender$DrawSeparate.render` → `RenderPass.drawMultipleIndexed` →
`FrontendRenderPass.drawMultipleIndexed` replays the batch itself → N × backend `drawIndexed` →
`pushDescriptors()` + `Dx12Native.dx12DrawIndexed` (`Dx12RenderPassBackend.java:858-898`).
`Dx12RenderPassBackend.drawMultipleIndexed` (`:1032-1050`) is a **dead serial shim** on the vanilla
path — its own comment says so (`:1026-1030`) — so a batch recorded at the backend primitive has no
batch boundary to attach to; it would need a deferred-flush queue inside `drawIndexed` plus flush
points in `Dx12CommandEncoderBackend`. Profile of record: `STATUS.md:325-334` — 1188 draws/frame,
"batch path 0", C++ 13.39 ms vs Rust 16.2 ms, `drawIndexed` 1.24 vs 2.22 ms.

### 4.3 Why the existing bundle exports cannot carry that batch

The native bundle subsystem is real code now (`STATUS.md:298-301`: 182 implemented, 17 intentional
stubs, 0 unaccounted), but it still cannot express this batch:

* the terrain batch is **vertex-pulling**: the vertex data arrives as a *texel-buffer SRV*
  (`TerrainVertexBuffer`, `pushDescriptors` binding type `2` — table in
  `PORTING-MANIFEST-support.md:92-94`) and there is **no vertex buffer** in
  `DrawSeparate.render`;
* `dx12AsyncBundleRecordPartition{,Shared}` resolves every non-CBV view as a **texture view** and
  unconditionally emits `IASetVertexBuffers` with a non-zero stride for the first draw — a
  typed-buffer SRV would be mis-bound or rejected (typed `false`);
* no bundle export sets a **root CBV**, which is where the per-draw `ChunkSection` uniform lives,
  and `dx12AsyncBundleSetDescriptorTable` needs a table GPU handle that `dx12PushDescriptors` never
  returns.

(Source: `w5-lod-java` prototype investigation, complete with no edits; cross-checked here against
the binding-type table and `STATUS.md:298-305` "the 26.4 Java tree has **no LOD bundle consumer**".)

### 4.4 The lever that needs no export at all

`Dx12Device.java:989-993` pins `DeviceLimits` argument 6 (`maxDrawIndirectDrawCount`) to **0**, which
is what forces vanilla onto the 1188-draw `DrawSeparate` path. With a value > 0 vanilla chooses its
own indirect strategy (`RenderSystem.isMultidrawIndirectAvailable()` = limit > 0 &&
nonZeroFirstInstance && !multiDrawIndirectHasKnownIssues) and submits ~1
`drawIndexedIndirect` per group against the **existing** export, which W2 implemented and GPU-tested
(`STATUS.md:308-311`: "GPU test rendered the expected 512 pixels for all three paths").

But it is not a free flag flip. It was set to 0 as a **deliberate correctness fix**
(`STATUS-26.3-d3d12.md:384-401`): at 65535 vanilla took the indirect path and "large areas of terrain
never reached the screen". The documented prerequisite for revisiting is a **native readback of the
ExecuteIndirect argument buffer**, because Java cannot map it (`dx12MapBuffer: buffer lacks MAP_READ`,
`STATUS-26.3-d3d12.md:107`). That readback looks expressible with existing exports (`dx12CreateBuffer` +
`dx12CopyBuffer` + `dx12MapBuffer`; `bridge.rs`/`state.rs` `copy_buffer` are heap-agnostic at the
boundary) — **unverified**, and it is the top open question (§8.1).

### 4.5 Verdict

| Claim | Verdict |
|---|---|
| "LOD batching needs a new native entry point" | **No.** The LOD renderer already draws in 2 calls. The batch under discussion is vanilla terrain, and §4.4 is the cheaper lever. |
| "A new export is the *shortest* path to the 91-fps oracle" | **Unproven and probably false.** The whole Rust-side delta is ~2.8 ms of profiled span; the fps ratio (91.1 vs 61.8–62.9 ⇒ 1.45–1.47×) is *larger* than the span ratio (13.39 vs 16.2 ms ⇒ 1.21×), so the profiled span is not the frame interval or part of the gap sits outside it. Batching's ceiling cannot be derived from the current numbers. |
| "If the indirect path is re-rejected, then a new export is needed" | **Yes** — and then the minimum additive surface is a batch-recording entry able to carry a root CBV + a typed-buffer SRV + a draw with no vertex buffer. Two shapes exist; both must be **new symbols** (§3.1), not a re-signature of `dx12AsyncBundleRecordPartition`. |

Consequence for sequencing: the ABI work is not a prerequisite for the LOD item, and the LOD item is
not a prerequisite for v2. Decoupling them removes the only near-term pressure to touch the symbol
set.

---

## 5. Acceptance tests

Order is the recommended order; T1–T3 are preconditions for any v2 symbol, T4+ gate a shipped
rename or capability.

| ID | Test | Where | Pass criterion |
|---|---|---|---|
| **T1** | Addition-aware contract check | `gen_abi.py --check [--json]` | exit 0 with `exports=199 additions=N mode=v1|v2` and the additions listed by name (`names=` in text, `additions` in `--json`), never inflating "orphans". The gate also requires `ABI.md` to be **regenerated in the same change** (a stale doc fails `--check`), so a v2 addition is never a symbol-only commit |
| **T2** | **Descriptor diff** — *exists now, both directions* | **both gates**: `gen_abi.py --check` (`signatures=` / `cpp_sigs=` / `cpp_sig_exceptions=`) and `gen_abi.py --verify-javap` on a real `javap -p -s` dump of the built class | 0 differences across Java snapshot, Rust export shape and the 197 frozen C++ bridges; 1 documented exception (`dx12AsyncSendCommandsReady`), 0 unlisted/stale entries; `javap` 197/197. Neither gate is sufficient alone — `--check` does not read bytecode. Snapshot refresh (`--dump-signatures`) and a new exception are **reviewed** ABI actions, not routine ones |
| **T3** | Prefix-parameterised stub audit | `stub_audit.py` | exit 0 with every export under *either* prefix counted; 0 unaccounted |
| **T4** | Export diff, both directions | `gen_abi.py --verify-dll renderer/out/dx12_mc.dll` | `missing=0 extra=0` against v1, plus a separate explicit line for v2 additions; extra-but-undeclared still fails |
| **T5** | Temp-JVM smoke, split by class | `System.load` + reflective invoke | 197/197 v1 declarations still resolve against the v2 Rust DLL **and** against the v1 oracle DLL; the v2 class resolves only against the v2 DLL and is *expected* to throw `UnsatisfiedLinkError` on the oracle (that is the probe-guard test) |
| **T6** | Probe-token agreement | `latest.log` | one line showing the negotiated level; a v2 JAR on the v1 oracle logs `abi=1` and takes the fallback path with no `UnsatisfiedLinkError` |
| **T7** | Client no-regression | `AGENTS.md` §5 block, verbatim | all listed log lines present, water table 10 entries / 0 errors, fps in the documented band |
| **T8** | Parity A/B still runs | `scripts/bench.ps1 -Mode matrix` against the oracle DLL | identical scenario set completes; parity number recorded, not necessarily unchanged (any v2 count change must be explained) |
| **T9** | Rename completeness (rename only) | `grep` for `com.xgdt` outside `java-mod` | only legitimate historical references remain (docs/archive, evidence); 0 in live config, 0 in code strings, 0 in test paths |
| **T10** | Rust test that reads Java source | `cargo test -p redstone-rt the_java_camera_block_layout_matches_the_parser` | passes post-rename (path updated) |

As of 2026-12-14 **T2 exists, both directions**; **T3 exists** (prefixes come from the manifest's
`declaration_classes`, `--class`/`--prefix` extend them, and an unregistered `Java_*` symbol is an error
rather than invisible); **T1 exists** as the mandatory `additions` slot, still empty (`mode=v1`), with a
hard snapshot-anchor requirement — an unsnapshotted addition fails today with
`snapshot missing Java declaration`. **The ABI gate is automated**: the unit tier now carries the
`static.abi_contract` sensor, which re-runs the canonical `gen_abi.py --check --json` and pins
`cpp_sigs=197`, 1 reviewed exception, 0 unlisted/stale, the descriptor chain and the additions mode.
T4 (`--verify-dll`) also understands `additions`, but it needs a built DLL and stays a manual/client-lane
command. The remaining manual edges are `--verify-javap` on a compiled class (JVM/provider boundary,
bytecode) and the parity A/B run (T8).

---

## 6. Versioning policy (proposed)

| Level | Definition | Allowed | Gate |
|---|---|---|---|
| **v1** | The 199 `Java_*` symbols, **names and descriptors**, where the descriptor set is the snapshot plus the one reviewed Java-wins exception (`cpp-java-signature-exceptions.txt`) | behaviour only; no name/signature/removal changes | T2, T4 |
| **v1.x** | What W2–W6 are doing: stub bodies replaced by real implementations | no symbol change at all | T3 (0 unaccounted), T4 (`extra=0`) |
| **v2** | `v1 ∪ A`, A disjoint and non-empty | new symbols only; new method names (never overloads); every addition implemented or explicitly justified | T1–T6 |
| **v3** | Removal/rename; only after the C++ oracle is deleted (W7) | anything, in one JAR+DLL commit | T4 against the new self-baseline |

Rules that follow from §1.4 and are not negotiable:

1. A v2 addition must be listed in the manifest (`additions`), so "extra symbol" and "drift" stop
   being the same signal.
2. An added symbol must be implemented, not a stub. A permanent v2 stub is a lie in the contract;
   if it must ship, it goes in `intentional_stubs.txt` **with a reason**, like the 17 that exist.
3. The negotiated level is reported by the DLL at runtime (probe token) and cached. JNI resolution
   is not a feature test.
4. While the oracle exists, v2 must be optional at runtime: every v2 call site has a v1 fallback.
5. The package FQN is part of the symbol contract: once chosen it cannot change without a v3 bump.
   Choosing it is a naming decision (`PRODUCT.md` §10.3 says the public name is still TBD), and
   picking it early is how `xgdt` happened in the first place.
6. The frozen oracle is *almost* the v1 definition: exactly one symbol
   (`dx12AsyncSendCommandsReady`) is pinned by the Java declaration instead, with the reason recorded
   in `renderer/tools/abi/data/cpp-java-signature-exceptions.txt`. Any claim that the contract is
   "byte-identical to the oracle" must reconcile that entry; a second entry is a contract decision,
   not a gate tweak.
7. A v2 addition lands **atomically with its anchors**: the snapshot entry (`--dump-signatures`), the
   manifest addition, and the doc regeneration, in the reviewed commit that introduces it. The gate
   enforces this (`validate_additions` in `gen_abi.py`): an addition without a snapshot entry fails
   `--check` with `snapshot missing Java declaration`, and `static.abi_contract` re-checks the live
   report. An additions-capable gate must preserve it: without a snapshot entry the symbol has no
   descriptor anchor, so a v2-mode gate that accepted additions without one would be blind to every
   later change to them.

---

## 7. Recommended path

**Freeze v1 as the symbol+descriptor contract. Allow v2 only as a strict superset, and make the
package rename the first act of the cutover rather than a v2 feature.**

| Stage | Work | Gate | Why now / not now |
|---|---|---|---|
| **S0** (now, ~half a day left, no ABI risk) | **Landed 2026-12-14**: T2, T1 (additions slot + snapshot anchor), T3 (prefix/class-parameterised audit), and the `static.abi_contract` unit-tier sensor | T1–T3 green with T2; `static.abi_contract=pass` | Every later stage depends on it; it is also the only thing that would catch a *renamed* symbol being silently mis-declared |
| **S1** (only if the LOD target is a release gate) | argument-buffer readback diagnostic (existing exports) → re-enable `maxDrawIndirectDrawCount` behind a config flag → measure | T7, T8 | Decides §4 without touching the ABI. This is the cheapest real win and it is currently unowned |
| **S2** (only if S1 fails) | one additive v2 symbol for batch recording, in a **new** declaration class in a **new** package; probe token + v1 fallback | T1–T6, T7 | The new package is how the rename *starts* — new code adopts it, old code keeps `com.xgdt.dx12.dx12.Dx12Native` (option R3) |
| **S3** (W7 cutover) | delete the C++ oracle, delete the old class and package, delete the dual-prefix machinery | T9, T10 | At that point the rename is free: no A/B lane needs the v1 symbol names |

Explicitly **not** recommended:

* **R2 (dual-prefix shim) now.** It doubles the generated surface and keeps a private,
  single-consumer ABI alive to protect an A/B lane that is about to be deleted anyway. The alias set
  would outlive its reason by at least one release.
* **Re-signaturing an existing bundle export** to carry the terrain batch. It passes `--verify-dll`
  (§1.4) and breaks the contract invisibly.
* **Deciding the package name in this wave.** It is the one irreversible symbol decision and the
  public name is still open.

---

## 8. Open questions for the owner

1. **Is the LOD/terrain gap (91 fps oracle vs ~62) a release gate or a tuning item?**
   `STATUS.md:402` lists it as *"owner decision on LOD Java/JNI batching (or accept 62-vs-91
   residual)"*. If it is not a gate, the correct answer today is **no new export**, v2 waits for W7,
   and §5's T1–T3 are still worth doing because they protect the rename.
2. **Must the shipped JAR ever run against a DLL it did not ship?** If the A/B lane is a *shipping*
   requirement, every v2 capability needs a permanent v1 fallback. If it is a dev-only bench, the
   fallback only has to survive until W7.
3. **Package name, and when to commit.** Needs: no `_` (else `_1` escapes across 199 symbols), a
   domain the owner controls, and a name that does not read as a fork of `xgdt`. `PRODUCT.md`
   §10.3 keeps the public name TBD, so this is a naming decision, not a porting detail.
4. **What is the acceptable window for one atomic JAR+DLL pair bump** (S3)? Anyone mid-bench on an
   older pair breaks at `System.load`, and the factory client lane caches a jar by hash.
5. **Keep or delete `Dx12AsyncContext`? — resolved 2026-12-14: deleted.** It was setup-only
   (`dx12AsyncDescriptorCreate` + `dx12AsyncBundlePoolCreate`, destroyed at `close()`) and recorded
   no bundle. The class, the 42-export native bundle/executor/descriptor/fence path and its tests
   were removed; the exports stay as typed-failure ABI stubs (199 exports unchanged), which keeps
   the v2 design space but removes the startup allocation. Evidence:
   `docs/P33-BUNDLE-DELETE-2026-12-14.md`.
6. **The two orphans.** Adopt `dx12DrawIndexedIndirectCount` (free: the symbol is already in both
   DLLs) or leave it; drop `dx12RtGbufferWaterMask` at cutover. §3.2 option C is the only "v2
   addition" available today that costs nothing on the native side.

---

## 9. Evidence index

| Claim | Source |
|---|---|
| 199 exports / 197 declarations / 2 orphans; 182 implemented, 17 stubs | live `--check` / `stub_audit.py`, §0 |
| Symbol prefix, no `_1` escaping, class/package must stay | `renderer/docs/PORTING-MANIFEST-support.md:103-105`; `gen_abi.py:38`; `stub_audit.py:17` |
| `--check` compares names, descriptors, Rust signature shape, frozen-C++ bridge types, status and doc freshness | live run in §0; `gen_abi.py` `build_methods` / `validate_signatures` / `plan_export_files` / C++ bridge comparison |
| `--verify-dll` is still a name-set diff (dumpbin has no descriptors) | `gen_abi.py` `verify_dll` |
| Descriptor chain: Java source → snapshot → Rust export shape → bytecode → frozen C++ bridges | `renderer/tools/abi/data/java-signatures.txt`; `data/cpp-java-signature-exceptions.txt`; `--verify-javap` (live run in §0); `renderer/docs/ABI.md` §"Signature gate (T2)" |
| The single accepted Java/C++ divergence | `data/cpp-java-signature-exceptions.txt`; `Dx12Native.java:588` vs `native/src/jni_bridge_p3.cpp:405`; discarded return at `Dx12CommandEncoderBackend.java:746` |
| T3 closed: prefixes come from `abi_manifest.json` `declaration_classes`; unregistered `Java_*` exports fail | `renderer/tools/abi/stub_audit.py` `jni_prefix_for_class` / `audit`; `abi_manifest.json` `declaration_classes`; tests `test_gen_abi.py::AuditTests` |
| T1 closed: additions slot + descriptor-anchor requirement (`mode=v1` today) | `renderer/tools/abi/gen_abi.py` `load_additions` / `validate_additions`; `abi_manifest.json` `additions`; `test_gen_abi.py::AdditionTests` |
| Unit-tier ABI sensor pins `cpp_sigs=197`, 1 exception, 0 unlisted, descriptors 197/197, additions mode | `factory/cli.py` `check_abi_contract` (`static.abi_contract`); `factory/policy.json` `abiContract`; `factory/tests/test_cli.py::test_abi_contract_sensor_and_drift` |
| Static `Dx12Native` contract | `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12Native.java:11-14` |
| Bench entrypoints / mixin package as string literals | `fabric.mod.json:19-20`; `redstonerender.mixins.json:3` |
| Silent profiler filter | `Dx12StackSampler.java:79`, `:101-102` |
| Rust test reads the Java source path | `renderer/crates/rt/src/gbuffer.rs:1718-1731` |
| Probe string shape + Java parse | `native/src/jni_bridge.cpp:50-59`; `renderer/crates/native/src/state.rs:2029-2043`; `Dx12Device.java:971-977` |
| Thin export wrappers (alias cost) | `renderer/crates/native/src/exports/w2.rs:632-647` |
| Orphan indirect-count signature + real Rust implementation | `native/src/jni_bridge_p6.cpp:175-180`; `renderer/crates/native/src/exports/w6.rs:897-917` |
| Orphan water-mask is a genuine no-op | `renderer/crates/native/src/exports/w6.rs:966-971` |
| LOD draws 2 calls/frame | `Dx12LodRenderer.java:1265`, `:1275`, `:1278` |
| 1188 draws, batch path 0, drawIndexed 2.22 vs 1.24 ms, 62 vs 91 fps | `docs/STATUS.md:321-334` |
| No LOD bundle consumer; 42 exports real | `docs/STATUS.md:298-305` |
| Terrain batch binding types (texel SRV = 2) | `renderer/docs/PORTING-MANIFEST-support.md:92-99` |
| Indirect path disabled as a correctness fix; MAP_READ limitation | `docs/STATUS-26.3-d3d12.md:107`, `:384-401` |
| Indirect exports implemented + GPU-tested | `docs/STATUS.md:308-311` |
| Identity/rename intent; "no V2 docs" | `docs/PRODUCT.md:160-163`, `:205-211`, `:245-256` |
| Java edits must use an editor tool | `AGENTS.md` §2.3 |
