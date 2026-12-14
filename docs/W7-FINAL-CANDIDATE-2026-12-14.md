# W7 cutover - final refreshed candidate (2026-12-14)

Branch `swarm/w7-final` (the old `swarm/w7-refresh` worktree) merges **current main**
`redstone-render` @ `b6f00dc` into the Rust-only cutover candidate. This is the merge candidate an
owner can accept; it is **not merged into main**, and it carries **no new client or GPU evidence**.

> **Post-acceptance update (2026-12-14):** the owner accepted the documented residual and private
> unsigned distribution, and the candidate **was merged** as `142b1a7` (public name **Redstone
> Renderer**, `509a88f`). Post-merge evidence supersedes the pre-merge caveats: GPU tier 51/51
> (`RUN-20261214-172208-7a11c4`), 1440p all-on **118.49 fps** at 2560×1440, full workspace tests and
> Java build pass. Remaining technical items are tracked in [STATUS.md](STATUS.md).

| | |
|---|---|
| Candidate tree commit | `9fa4e1f` = `git merge --no-ff b6f00dc` into `80390b7` (parents `80390b7`, `b6f00dc`) |
| Current main merged in | `b6f00dc docs(w7): F7 DXC loader hardening` - **43 commits** since `e25f2bf` |
| W7 side | `80390b7` = `cf1c0e7` (merge of `e25f2bf`) + its records commit; cutover commits `08ae875`/`4402a7e` |
| Contains current main | yes: `git merge-base --is-ancestor b6f00dc HEAD` exits 0, so merging this branch into `redstone-render` fast-forwards |
| Branch tip | `9fa4e1f` plus the records commit that contains this file; the candidate tree is `9fa4e1f` |
| Method | `git merge --no-ff` in the `w7-final` worktree; **8** content conflicts resolved by hand; 2 merge-consistency edits |
| Not used | no Minecraft client, no GPU lease, no in-world run, no benchmark, no parity capture, no GPU-probe execution |
| Verdict | the Rust-only tree **builds, tests, ABI-checks, static-checks, factory-checks and packages** on top of current main; owner, legal, signing, client-evidence and release items remain (§6) |

This record supersedes
[W7-MERGE-CANDIDATE-2026-12-14.md](W7-MERGE-CANDIDATE-2026-12-14.md) as the current candidate pointer;
that document remains the history of the `e25f2bf` refresh and is not rewritten here. The cutover
definition, gates and rollback plan are still
[W7-CUTOVER-PLAN.md](W7-CUTOVER-PLAN.md), and the decision packet is still
[W7-ACCEPTANCE-PACKET-2026-12-14.md](W7-ACCEPTANCE-PACKET-2026-12-14.md).

## 1. What current main brings in

43 commits (`e25f2bf..b6f00dc`), 122 files changed, +20,860 / -7,738. The product-relevant set:

1. **ABI v2 / 26.4 multi-draw** - `b0475cc feat(mdi): real 26.4 multi-draw + native terrain indexed
   batch (ABI v2)`, evidence `3c7764e`, `ae434c7`. `dx12DrawIndexedBatch` is the first additive v2
   export: Java queues the interleaved terrain triples, native replays the per-draw `ChunkSection`
   root CBV + arguments in one call, and a v1 C++ DLL keeps the serial fallback.
   `maxDrawIndirectDrawCount` stays **0** (the 26.3 chunk-loss path stays disabled) and
   `multiDrawDirectSeparate` stays false. ABI is now **198 Java natives / 199 frozen exports +
   1 v2 addition = 200 effective exports / manifest 200 / 141 implemented / 59 intentional stubs /
   0 unaccounted**. The client static A/B in `3c7764e` is batch-on/off, not the pending 1,188-draw
   terrain measurement.
2. **Opt-in PSO disk cache** - `df21b6b` + `9953d06`. `DX12_PSO_CACHE=1` (default **off**) opens a
   versioned `ID3D12PipelineLibrary` keyed by the existing `PipelineKey`, with LUID/driver/runtime/
   SM/compiler/renderer-header invalidation, atomic writes and in-memory fallback.
3. **P33 bundle/executor deletion** - `13c3e86` + `000bdf1 docs(abi): regenerate after P33 bundle
   deletion`. The four idle `redstone-gpu` modules, their offscreen tests, `native/async_parallel.rs`
   and Java `Dx12AsyncContext` are gone; the 42 ABI exports are typed-failure stubs. The live
   `async_render.rs`/`dx12AsyncRender*` worker is unchanged; retiring it still needs a same-DLL A/B.
4. **26.4 subpass/surface fixes** - `e37fce3 renderpass(26.4): emulate subpasses, refuse OIT, honor
   load/store policy`; `7493e04 fix(surface): map 26.4 preferDXGI/isDXGI contract; correct DXGI
   present modes`; `ba350c6 rt-composite: exact-texel composite Load, unmodulated DIRECT_DIFFUSE,
   material id/3`. Multi-subpass layouts are emulated end/begin with per-subpass attachments, OIT is
   explicitly refused, and `preferDXGI` is separated from vsync with tear-aware present modes.
5. **FFX loader / Frame Generation lifecycle** - `0beba75 ffx(loader): harden LoadLibraryExW search +
   confirm loaded path; no System32 fallback`; `c69fff4 ffx(fg): quiesce the FG pair before every
   destroy (AMD shutdown order)`; `971ff43 validation: document expected PSO-library load miss`.
6. **RT surface-class / previous-depth opt-ins (default off)** - `66312b3`, `120689b`, after the
   measured-on reverts `5109f59`/`77d725b`; record `f93cf4e`. Default-off all-on static is
   **PASS 50.38 dB / 0.001354**; `DX12_RT_SURFACE_CLASS=1` alone is **FAIL 43.04 dB / 0.004360**,
   so the switches ship off pending a clean client A/B.
7. **F1 renderer-owned shaders / F2 renderer-owned AMD licence** - `ce5a86b w7: make Rust shader
   build and deploy licence native-independent`, record `9786ee1`. The three RT HLSL sources and the
   AMD SDK licence now live under `renderer/`, so neither the build nor the deploy reads `native/`.
   **F7** - `fd3d786 rt(dxc): remove bare system load; verify loaded module path`, record
   `b6f00dc`: `dxcompiler.dll` has no bare system load, every candidate is absolute, and the loaded
   module path is verified.
8. **Supporting work**: executable D3D12 caps gate (`46ebbd4`), the prior-art audit set
   (`1122f9b`..`0b11b19`, `01d4e15`), the public NRC-contract replacement
   (`fc4159e`/`7081c58`), and the A/A registration precondition (`69ab81b`).

## 2. The 8 conflicts and how each was resolved

| File | Resolution |
|---|---|
| `AGENTS.md` | cutover side kept: `shader` = static contracts + Rust catalog + shader-set Rust probes, `gpu` = all 51 Rust probes; the deleted C++ `dx12host`/PIX/sun-cone sensors are named as replaced by `scripts/gpu-probes.ps1`. Main's stale "49-probe" line was dropped (manifest and `static.gpu_probes` say 51). |
| `docs/DLL-BUNDLE-NOTICES.md` | cutover side kept: the licence lives at `renderer/LICENSES/AMD-FIDELITYFX-SDK.md` because W7 deleted `native/third_party/fsr4/`. |
| `factory/README.md` | merged: ABI v2 additions (`additions=1 mode=v2`, `dx12DrawIndexedBatch`), the 200-effective/198-Java/2-orphan counts, **and** the W7 disclosure that `cpp_sigs=0` means "C++ bridge comparison skipped, not a smaller contract". |
| `factory/cli.py` | merged: `total_exports = frozenExports + v2 additions` in the detail line, plus the W7 `cpp_note` when no `native/src` checkout exists. `static.abi_stub_audit` already counted frozen+additions on main. |
| `renderer/crates/shaders/src/catalog.rs` | cutover side kept: every authored source (`include_str!`) is crate-local; the frozen tag is provenance text only. |
| `renderer/crates/shaders/tests/parity.rs` | cutover side kept and is stronger: for each frozen `.hlsl`, the crate-local catalog row must exist and its embedded text must equal the tag bytes. Runs only when `REDSTONE_CPP_ORACLE_ROOT` points at a tag checkout. |
| `renderer/tools/abi/gen_abi.py` | merged: `stale` is computed from the frozen export snapshot (works with no C++ bridge sources) **and** excludes v2 additions (they are expected absent from the frozen snapshot). |
| `scripts/deploy-dx12-26.4.ps1` | main's licence-existence check and the cutover's earlier block were duplicates; one definition (the earlier, with the explicit restore hint) is kept. Transactional install stays authoritative. |

Auto-merged files were checked for semantic loss, not just markers: `renderer/crates/shaders/build.rs`
keeps main's `RtSurfaceClass` DXC spec on top of the cutover's renderer-relative sources;
`renderer/crates/shaders/tests/catalog.rs` keeps the W7 oracle-skip harness and main's 23-shader
pins; `renderer/tools/abi/abi_manifest.json` is 200 methods with both orphan signatures;
`renderer/docs/ABI.md` and `renderer/tools/abi/data/java-signatures.txt` are v2/198 and regenerate
`doc=fresh`; `factory/policy.json` keeps main's ABI contract and the cutover's `cpp_sigs` skip rule.

Two merge-consistency edits outside the conflict set: stale probe counts in
`factory/policy.json`/`factory/README.md` were corrected to the manifest's **51 probes / 20 in the
shader set** (main's text said 49/21; `static.gpu_probes` and the doctor read the manifest). The
record/pointer updates (this file, STATUS, PRODUCT, W7 pointers, SHADERS) are the separate records
commit on top of the merge, not part of the merge tree.

## 3. Cutover invariants (unchanged)

```text
git ls-files 'native/*'                              0
native/ on disk                                      absent
scripts/build-native-26.4.ps1                        absent
.clangd                                              absent
renderer/crates/shaders/hlsl/rt_lighting.hlsl        == cpp-reference-2026-12-13:native/shaders/... (8ce2bec0...)
renderer/crates/shaders/hlsl/rt_reflections.hlsl     == ... (1ee3056f...)
renderer/crates/shaders/hlsl/rt_sun_cone_shadow.hlsl == ... (9db7b6f3...)
renderer/LICENSES/AMD-FIDELITYFX-SDK.md              == ... (55ec294c...)
```

No script, factory step, `Cargo.toml`, `build.rs` or `include_str!` reads a deleted path:
`static.shader_sources` passes with 12 authored sources under `renderer/crates/shaders/hlsl`;
`build-renderer.ps1`, `test-renderer.ps1`, `check.ps1`, `deploy-dx12-26.4.ps1` and `factory/cli.py`
select the Rust output only. Remaining `native/` strings are ticket-provided provenance, historical
case/doc records, and guard text (a `include_str!` pointing into `native/` deliberately fails); the
ABI generator's `--dump-exports` default names the tag path and is documented as a tag-checkout
maintenance tool, not a build input.

## 4. Checks that ran (CPU only)

### 4.1 Build and tests

```text
scripts/build-renderer.ps1                       exit 0
  cargo release finished 17.66s
  dx12_mc.dll  3,051,520 B  sha256 8fbce7b76f1ae30e75ae940cde232af1ec6ad1859f84ffcb033fdd0f1e8199ec
  (renderer/out and renderer/target/release are the same bytes)

scripts/test-renderer.ps1 (cargo test --workspace --no-fail-fast --locked)  exit 0
  39 test targets, 650 passed, 0 failed, 61 ignored (all GPU probes)
  includes radiance::tests::the_dispatch_desc_uses_three_sixty_four_byte_records on this
  CRLF checkout: normalized, no shader text or pin changed

deploy-dx12-26.4.ps1 java build (gradlew build --no-daemon)  BUILD SUCCESSFUL
  8 test suites / 52 tests, 0 failures, 0 errors, 0 skipped
```

### 4.2 ABI (the load-bearing count)

```text
gen_abi.py --check
  OK java=198 exports=199 manifest=200 orphans=2 implemented=141 stubs=59 unaccounted=0
     signatures=198 cpp_sigs=0 cpp_sig_exceptions=1 additions=1
     names=dx12DrawIndexedBatch mode=v2 doc=fresh regen=safe cpp_sources=0
     (frozen C++ tree absent; snapshot + manifest only)

gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=200 actual=200 missing=0 extra=0 additions=1
  ADDITION Java_com_xgdt_dx12_dx12_Dx12Native_dx12DrawIndexedBatch

stub_audit.py --json
  200 exports, 141 implemented, 59 intentional, 0 unaccounted
```

`200` here is the effective contract: **199 frozen `Java_*` exports + 1 ABI-v2 addition**; the
manifest is also 200 rows. The only check that needs the deleted tree (C++/Java descriptor
comparison, `cpp_sigs`) reports `0` and is **accepted with disclosure**, never as a smaller
contract; `--repo-root`/`REDSTONE_CPP_ORACLE_ROOT` restores it from the tag.

### 4.3 Factory

```text
factory/cli.py check-static --json     fail=0, 19 checks (1 warn: context budget 89,665 > 80,000)
  static.abi_stub_audit   200 exports (198 Java + 2 orphans; 1 v2 addition), 141 implemented, 59 stubs, 0 unaccounted
  static.abi_contract     200 exports (199 frozen + 1 v2); cpp_sigs=0 skipped; descriptors 198/198;
                          additions=1 mode=v2; doc=fresh regen=safe
  static.gpu_probes       51 probes (20 in the shader set), 7 documented non-GPU exclusions, 0 unclassified
  static.shader_sources   12 authored shaders under renderer/crates/shaders/hlsl
factory unit tests (unittest): 31 tests OK
factory/cli.py run start --tier unit   RUN-20261214-171509-7fb96c
  run wait   -> status=pass verdict=pass, 25.98s
  report     -> 22 checks: 21 pass, 0 fail, 1 warn (context budget)
  unit.renderer_tests      pass  cargo test --workspace green
  unit.controller_selftest pass  31 factory CLI tests OK
```

The context-budget warn is pre-existing on main (`check-static` at `b6f00dc` is already over 80,000
chars); the merge adds docs, not budget relief. It is a warn, not a fail.

### 4.4 Packaging dry-run (`-NoLaunch`, throwaway Prism root)

```powershell
deploy-dx12-26.4.ps1 -RepoRoot <this worktree> -InstanceId w7-final-scratch `
  -PrismInstances %TEMP%\w7-final-prism\instances -JdkHome <jdk-25> `
  -GradleJdkHome <jre-25> -GradleUserHome <main>\.gradle `
  -FsrDllDir <factory instance>\dx12mod -PidScoped -NoLaunch
```

```text
exit 0; no client launched
dll      : renderer\target\release\redstone_native.dll  [rust]  3,051,520 B  sha256=8fbce7b76f1ae30e
ffx      : 5/5 resolved, 97,176,912 bytes, 5 match the pinned manifest
jar      : redstonerender-1.6-ourDLL.jar  2,562,570 B  sha256=7dc49f9ae959038d
           168 entries; 1 dx12_mc.dll (byte-identical to the built DLL), 0 amd_fidelityfx* entries;
           META-INF carries the AMD notice, licence, FIDELITYFX-MANIFEST and SHA256SUMS
mixins   : 34 in config
stage    : 11 files (jar + dx12_mc.dll + 5 signed AMD DLLs + notice/licence/manifest/sums)
install  : committed 11, verified 11 against the staged payload (11 replaced, 0 removed)
dx12mod  : LICENSE-FidelityFX-SDK.md 66,761 B  sha256=b8933184884f58f1 (== renderer/LICENSES/...)
           installed dx12_mc.dll sha256 == the repo build hash 8fbce7b7...
```

The scratch root was `%TEMP%\w7-final-prism` and was never the user's instance; `-PidScoped` means
no unowned process can be stopped. Nothing was launched.

## 5. Merge / cutover verdict

The merge is mechanically ready and evidence-backed on the CPU surface: one Rust native tree, a
Rust-only build and deploy, the ABI contract pinned at 200 effective exports with 141 implemented /
59 intentional stubs, the factory CPU lane green, and a `-NoLaunch` install that ships the Rust DLL
plus the AMD notice/licence/manifest and the five pinned AMD DLLs. Current main's product behaviour
(ABI v2 multi-draw, opt-in PSO cache, P33 deletion, subpass/surface/FFX/loader/RT-depth/DXC fixes,
F1/F2) is preserved.

It is **not** a parity, visual, performance or release certification: no client/GPU run exists at
this commit, the dynamic all-on residual is still open, the mask and Rust baselines are not
regenerated, and the owner/legal/signing items in §6 are not code changes a swarm may settle.

## 6. Residual blockers (exact)

> **Post-cutover disposition (2026-12-14, `swarm/res-release` @ `9576cda`; details and
> evidence in [RELEASE-RESIDUALS-2026-12-14.md](RELEASE-RESIDUALS-2026-12-14.md)).** The
> pre-cutover states below remain as history; these are the release-residual updates:
>
> | Residual | Post-cutover state |
> |---|---|
> | F4 licence reconciliation (#10) | **Applied** - `renderer/Cargo.toml`/pin/bundle/`NOTICE` now `MIT OR Apache-2.0`; 41 packages, 4 texts incl. Unicode-3.0 and Unlicense; generator `--check` passes. Owner/legal sign-off remains. |
> | F3 dependency audit (#10) | **Allowlist + offline gate added** - `renderer/deny.toml`, `renderer/tools/check-dependency-policy.py`, `static.release_hygiene` (20 static checks); **no RustSec/cargo-deny scan ran**; manual/CI plan and waiver rule recorded. Scan or owner waiver remains open. |
> | F5 Gradle verification | **Metadata committed** (`java-mod/gradle/verification-metadata.xml`, 195 components); offline strict clean build passes. Writing the metadata required one online bootstrap because the existing cache lacked 8 modules for the writer; cold empty-cache bootstrap remains a caveat. |
> | F6 AMD provenance (#10) | **Release gate added** - `-ReleaseDistDir` requires 5/5 Valid Authenticode from the pinned AMD signer in addition to size/SHA-256/bundle-source; 5/5 pass. AMD legal confirmation remains open. |
> | Rollback kit (#12) | **Partially closed outside git** - C++ DLL, two jars, 25 oracle PNGs + JSONL, 9-row C++ baseline JSONL, tag source archive and SHA256SUMS under `release-artifacts/rollback-kit/cpp-reference-2026-12-13/`. C++ PDB and 9 old baseline PNGs were not found locally; runtime swap not run. |
> | Rust baseline (#13) | **Superseded on base `a954704`** - committed `bench/baseline-matrix.jsonl` is already `rust-baseline` (10 rows, DLL `78588c2a...`, from `bdf53d7`); no change here. |
> | Release base (#14) | **Recorded**: literal `main` is still `8e07de9` C++ and must not be the Rust publish tree; base is the post-cutover `redstone-render` line (`a954704` at branch start). Owner must freeze/tag the publish commit; see release-residuals §9. |
> | Offline QA (#15) | **PASS 78/78 checks, 0 failures, 0 bugs** (quiet window, `-SkipBuild`, scratch roots, no client launch). Actual in-client install QA remains open. |
> | Release dist (#17) | **PASS**: exit 0, 5/5 pinned+Valid AMD DLLs, 18 files / 17 sums / 102,993,546 B, all sums independently reverified, repro jar 2,562,578 B SHA-256 `23a91576...`. Not published/signed. |
> | Clean checkout | **PASS at `9576cda`**: build exit 0 (3,051,520 B; clean SHA `efa233e0...` vs worktree `57024131...`, not bit-reproducible across paths), 650 passed/0 failed/61 ignored, factory unit `RUN-20261214-174949-fad2f3` pass (22 pass + 1 warn), static 20/0, ABI 200/200, notices/policy pass, offline strict Gradle pass. |

### 6.1 Owner decisions

| # | Item | State | What closes it |
|---|---|---|---|
| 1 | **Final public name (D1/Q3)** | **Redstone Renderer** (owner 2026-12-14); internal id/package retained | owner picks the name and the date; 37 non-doc files carry the identity plus a config-migration hop |
| 2 | **W7 gate basis (Q4)** | unanswered: 720p baseline parity vs `PRODUCT.md` §4 item 4's >=60 fps at 1440p all-on (unmeasured on both builds) | owner answer |
| 3 | **Dynamic all-on residual (Q5)** | **explicitly NOT waived**: clouds carry 56.7% of the squared error, foliage 21.5%; fresh masked gate **FAIL** (kept region 35.53 dB vs 41.5 bound, MAE 0.00288 vs 0.0028, 5/9 valid pairs); registration prerequisite outstanding | owner waiver or a fixed/registered cloud-excluded gate |
| 4 | **LOD (G5)** | `lod_enabled=0` ships; LOD-on is **62.9 fps vs C++ 91.1**, `drawIndexed` 2.22 ms vs 1.24; the v2 batch path exists but the 1,188-draw client terrain measurement is still pending | owner call; post-v1 batching/Java-side work |
| 5 | **820 validation policy (G6)** | 0 ERROR is the gate; the 820 class is documented perf-only W2 debt; a fresh session after `8006681` has 0 `id=820`, but the full 9-row matrix has not been re-run | written perf-only policy + one full matrix |
| 6 | **Mask baseline (G8)** | Rust bench rows at `rt_shadows=1` still carry empty `maskRaw/maskHand/maskResolved`; `check.ps1` refuses them by default | fix Java mask handle + Rust mask readback, or record `-AllowMaskDrop -MaskDropReason "<owner-approved>"` |
| 7 | **C++ SEH TU waiver** | `renderer/crates/ffx/shim/ffx_guard.cpp` (1,559 B, MSVC `__try/__except`, built by `cc`) is the only C++ in the build; CPU fault-injection proof exists | owner signs the waiver naming the file, or the TU is replaced (then `cc` can go) |
| 8 | **ABI v2 ratification** | v2 is now in use on main (198 Java / 200 effective) and documented in `renderer/docs/ABI.md`; the separate `docs/abi/v2-memo` naming decision was never recorded | owner records the v2 decision (the v1 C++ fallback is preserved) |

### 6.2 Legal / provenance

| # | Item | State | What closes it |
|---|---|---|---|
| 9 | **AMD signed-DLL distribution (D8/Q2)** | bundle-with-notices decision is implemented; `docs/DLL-BUNDLE-NOTICES.md` §6 lists five unanswered permission/redistribution questions; the record is engineering, not legal advice | AMD/legal confirmation or a written owner risk acceptance |
| 10 | **Licence reconciliation (F4 / F3 / F6)** | the notice bundle survives (`renderer/THIRD-PARTY-NOTICES.md`, `NOTICE` §6, `docs/LICENSING-2026-12-14.md`); the workspace `license = "MIT"` vs Apache-derived portions still needs one written reconciliation; **F3** has no dependency-audit gate (no cargo-audit/deny, no RustSec DB, no CI); **F6** pins AMD DLL hashes but records, not gates, Authenticode | written reconciliation + a dependency-audit gate; F1/F2/F7 are already closed (`ce5a86b`, `fd3d786`, `b6f00dc`) |

### 6.3 Signing

| # | Item | State | What closes it |
|---|---|---|---|
| 11 | **Code signing** | `dx12_mc.dll` is `NotSigned` with no `FileVersion`/`ProductVersion`; the jar has 0 `META-INF/*.SF|RSA|DSA|EC` entries; no `signtool`/`jarsigner`/`Set-AuthenticodeSignature` step exists; the dry-run tag is annotated, not GPG-signed | signing decision + reproducible signing step (DLL, jar, tags) |

### 6.4 Release / evidence

| # | Item | State | What closes it |
|---|---|---|---|
| 12 | **Rollback kit (AC9 / step 0)** | no archived C++ DLL/PDB/jar or oracle PNG set; `bench/archive/` has 0 tracked files; `git revert` restores sources only, and rebuilding from the tag needs the NGX SDK + CMake + Ninja the Rust-only tree no longer requires | archive the product kit outside git **before** the merge |
| 13 | **Rust baseline (step 6)** | `bench/baseline-matrix.jsonl` is still the **C++** baseline (DLL `8036c52a...`, 9 rows, 79.1 fps mean); `RUST-BASELINE-DRAFT-2026-12-14.md` is n=1 and explicitly not the gate | 3-launch median on the factory instance, then `check.ps1 -SkipBuild` |
| 14 | **Release base** | literal git `main` is `8e07de9`, the frozen C++ oracle, with no `renderer/Cargo.toml`; "release from main" cannot mean that tree | name the exact cut commit before publishing |
| 15 | **In-client install QA / clean-checkout bundle (step 5/12)** | bundled-DLL load, typed `DllNotFound`, wrong-version rejection and atomic upgrade have never run in a client; the five AMD DLLs are not in git and the official SDK 2.4.0 archive is still needed to re-derive 2/5 hashes | one client-lane install QA + the SDK archive |
| 16 | **Client/GPU evidence on this candidate** (G3/G4, one-DLL invariant, step 10) | **not run** by instruction; the last GPU pass is main `RUN-20261214-165032-0d3013` (51/51) at main, not at `9fa4e1f`; the last client smoke was `RUN-20261214-152742-be37cd` at main and failed on the C++-baseline mismatch | GPU/client lease on this candidate |
| 17 | **Release dist** | not produced from this tree; the 18-file dist evidence is from `swarm/release` (`c039e8b`); the release flags are present but unexecuted here | run the release lane on the accepted cut commit |
| 18 | **Windows/MSVC + CRLF** | cargo tests still link with MSVC (`ffx_guard.cpp`), and a CRLF checkout embeds working-tree bytes; hashes normalize but raw-text assertions must too | not a blocker; a reviewer must keep the normalization rule |

## 7. What is not claimed

Not claimed: visual parity, in-world correctness, performance, GPU-probe results, a shipped-default
change, a signed release, a releasable artifact, or that W7 is complete. This branch is a merge
candidate only; the merge into `redstone-render` remains an owner decision.

## 8. Reproduce

```powershell
cd <this worktree>
$env:DX12_JDK_HOME       = "<jdk-25>"
$env:DX12_GRADLE_JDK_HOME = "<jre-25>"
$env:GRADLE_USER_HOME    = "<gradle-home>"
$env:DX12_DXC_EXE        = "<dxc.exe>"
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-renderer.ps1
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-renderer.ps1
$py = "$env:USERPROFILE\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe"
& $py renderer/tools/abi/gen_abi.py --check
& $py renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
& $py renderer/tools/abi/stub_audit.py --json
& $py factory/cli.py check-static --json
& $py -m unittest discover -s factory/tests
& $py factory/cli.py run start --tier unit      # then run wait / run report
# packaging: see section 4.4
```

## 9. Reporting block

```text
Files changed: 122 paths from b6f00dc's 43 commits, 8 conflict resolutions and 3 merge-consistency
               edits (the merge commit is 9fa4e1f); this record + STATUS/PRODUCT/pointer updates are
               the docs commit on top.
Mechanism:     git merge --no-ff b6f00dc, build-renderer.ps1 exit 0 (3,051,520 B, sha 8fbce7b7...);
               cargo test --workspace 39 targets / 650 passed / 0 failed / 61 ignored;
               gen_abi --check java=198 exports=199 manifest=200 implemented=141 stubs=59
               additions=1 mode=v2 cpp_sources=0; --verify-dll 200/200 missing=0 extra=0;
               stub_audit 0 unaccounted; check-static fail=0 (19 checks, 1 context-budget warn);
               31 factory tests OK; unit run RUN-20261214-171509-7fb96c pass 22 checks;
               packaging -NoLaunch exit 0 (jar 2,562,570 B sha 7dc49f9a, 11 files verified).
Effect:        Rust-only tree builds/tests/ABI-checks/static-checks/factory-checks/packages on
               current main; no tracked native/; no build/deploy dependency on it; rescued blobs ==
               tag; main's ABI-v2/PSO/P33/subpass/surface/FFX/RT-depth/F1/F2/F7 state preserved.
Regression:    no client/GPU evidence produced (none claimed); the C++/Java descriptor comparison
               is skipped without a tag checkout (disclosed gate reduction); committed baseline is
               still C++; mask series still empty (G8).
Default:       no shipped default changed on this branch (main's all-on defaults, RT-depth switches
               default off, PSO cache opt-in default off).
Open:          owner D1/Q3/Q4/Q5/G5/G6/G8/SEH/v2, AMD legal, F3/F4/F6, code signing, rollback kit,
               Rust baseline, release base, in-client install QA, release dist, client/GPU evidence.
```
