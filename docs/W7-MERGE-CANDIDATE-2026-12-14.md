# W7 cutover - merge candidate (2026-12-14)

Branch `swarm/w7-merge`, based on `b9d4f76` (current main / `redstone-render` tip) with
`swarm/w7-dryrun` tip `4402a7e` merged in **without merging into main**. This is the
integration candidate a human/owner can merge; it is not a completion claim.

| | |
|---|---|
| Merge base | `ea3c773` (`parity(W6): long-warm settle isolates RTGI radiance gap`) |
| Base commit | `b9d4f76 docs(status): second FFX trust hang; reverted; branch-only` |
| W7 side | `4402a7e W7 fix(security audit F2)`, parent `08ae875 W7: cut over to the Rust-only native tree (dry-run)` |
| Branch tip | `c0ca87b` = the merge above + a second merge of `b595b4f` (current main tip, docs/STATUS only). The branch **contains** current main, so merging it into main fast-forwards. |
| Method | `git merge --no-ff` in the `w7-merge` worktree, 13 content conflicts resolved by hand; CPU-only checks in the merge worktree; one `-NoLaunch` packaging dry-run into a throwaway Prism root under `%TEMP%` |
| Not used | no Minecraft client, no GPU lease, no in-world run, no client smoke, no benchmark, no parity capture |
| Verdict | merge candidate **builds/tests/ABI/static/packaging green**; owner, legal, signing and client-evidence blockers remain (section 5) |

## 1. What the merge produces

- `native/` is **deleted** (127 paths), `scripts/build-native-26.4.ps1` and `.clangd` are deleted;
  `renderer/out/dx12_mc.dll` is the only native build output.
- The four rescued blobs are **git-blob identical** to tag `cpp-reference-2026-12-13`:
  `renderer/crates/shaders/hlsl/{rt_sun_cone_shadow,rt_lighting,rt_reflections}.hlsl` and
  `renderer/LICENSES/AMD-FIDELITYFX-SDK.md` (verified with `git hash-object` vs
  `git rev-parse cpp-reference-2026-12-13:<path>` in section 4).
- Current main's state is preserved, not the dry-run's older copies:
  - `LICENSE`, `NOTICE`, `README.md` are byte-identical to `b9d4f76` (release/legal wording).
  - the Java NGX/DLSS/XeSS removal (`c0baad3`) survives: no `KEY_NGX`/`KEY_DLSS`/`KEY_XESS`,
    no `getDlssSr`/`getXessSr`/`getDlssFg` in `Dx12Config`/`DlssFrameCapture`.
  - the FFX trust-on-load experiment stays **reverted** (`4b8c7d0`): no `WinVerifyTrust`
    anywhere in `renderer/crates/ffx/src`.
  - the release lane (`92ff22b`) survives with all its flags: `ReleaseDistDir`, `StageBundle`,
    `RequireBundle`, `VerifyBundle`, `DllSource`, `BundleDir` (42 hits under `scripts/`).
  - ABI tooling (`0f45d61`) survives: signature/descriptor gates, `additions`, `--doc-only`,
    `--check-regen`, `--verify-javap`, statused manifest.

## 2. The 13 conflicts and how each was resolved

| File | Resolution |
|---|---|
| `LICENSE`, `NOTICE`, `README.md` | **main's** text (release/legal state). No AMD/F4 text is lost: the licence itself lives in `renderer/LICENSES/` and `renderer/THIRD-PARTY-NOTICES.md` + `renderer/third-party/licenses/` are main-side additions that merge untouched. |
| `docs/STATUS.md` | main's status text, plus one row: W7 is a **prepared merge candidate, not merged**; oracle role is tag-only. |
| `factory/README.md` | merged prose: main's W6 static gates kept, the two deleted C++ sensors replaced by the Rust CPU suite + the W7 gap note; the shader tier is CPU-only. |
| `renderer/crates/shaders/src/catalog.rs` | main's W6 present-family extraction + the W7 crate-local HLSL move. Kept main's corrected NRC audit (`cpp_body_sha256: None`, body == recorded) over the dry-run's parser artifact (`a3d64df8…`); doc comment describes the merged source-of-truth; the `source_path` unit test drops the deleted `native/shaders/...` branch but keeps main's `MvCs` case. |
| `renderer/crates/shaders/tests/catalog.rs` | main's corrected exact-byte parser (opener/closer newlines, 1281 lines, delta 22) with the dry-run's oracle-optional gating: the file half runs only with `REDSTONE_CPP_ORACLE_ROOT`, the in-catalog pins always run. |
| `renderer/docs/SHADERS.md` | merged status/§ guidance: crate-local sources, tag-only oracle, skip-note convention. |
| `renderer/docs/ABI.md` | regenerated from the merged generator; diff vs main is only the W7 note + "tag checkout" wording (6+/2-). |
| `renderer/tools/abi/abi_manifest.json` | main's manifest + `orphan_signatures` (two frozen orphan JNI signatures) + `source_of_truth` naming `data/cpp-exports.txt` and the tag checkout. |
| `renderer/tools/abi/gen_abi.py` | main's newer tooling + W7 fallbacks: `load_cpp_bridges()` synthesises the orphan signatures from the manifest when `native/src` is absent; "stale declaration" is computed from the export **snapshot** instead of `m.cpp`; the C++/Java type gate runs only when bridge sources exist (`cpp_sigs=0` recorded, never hidden); `--dump-exports` takes `--dll` for a tag checkout; report/print show `cpp_sources=0 (frozen C++ tree absent; snapshot + manifest only)`. |
| `scripts/build-renderer.ps1` | **main's** (integration release lane: `-BundleDir`/`-RequireBundle`/bundle hash gate). The dry-run side had no change worth keeping. |
| `scripts/deploy-dx12-26.4.ps1` | main's release lane with two surgical fixes: (1) DLL selection is Rust-only (`renderer/out`, then `renderer/target/release`; `-DllSource oracle` is refused with the tag pointer) — no `native/**` candidate paths remain; (2) exactly one AMD-licence source, `renderer/LICENSES/AMD-FIDELITYFX-SDK.md`, feeding the bundle, jar `META-INF/`, `dx12mod/` and the release dist; the duplicated dry-run copy block and the second (deleted-tree) path assignment are gone. |

### 2.1 Merge-consistency fixes outside the conflict set

These are required because the merge combines main code that predates the deletion with a tree
that no longer has `native/`:

| File | Change |
|---|---|
| `renderer/crates/shaders/tests/parity.rs` | main's W6 parity suite read `native/shaders` and `native/src` directly and would panic after the deletion. It now resolves `native/...` through `REDSTONE_CPP_ORACLE_ROOT` (falling back to the checkout when `native/` exists) and the six oracle-dependent tests print a named skip note when no tag checkout is present. The two Rust-only tests always run. |
| `factory/cli.py` | `static.abi_contract` pins `cpp_sigs=197`; with `native/` gone the generator can only report `cpp_sigs=0`. The gate now accepts 0 **only when bridge sources are absent**, records the skip in its detail, and still fails any other value. |
| `scripts/parity-gate.ps1` | the C++ oracle DLL has no default path any more; the prerequisite check now names tag `cpp-reference-2026-12-13` and `-CppDll` instead of a deleted path. |
| `docs/DLL-BUNDLE-NOTICES.md`, `docs/RELEASE-CANDIDATE-2026-12-14.md` | AMD-licence references repointed from the deleted `native/third_party/fsr4/...` to `renderer/LICENSES/AMD-FIDELITYFX-SDK.md`; the DLL-selection paragraph now describes the Rust-only lane. |
| `docs/PRODUCT.md` | "migration completed" -> "W7 prepared as a merge candidate; completion waits on the owner gates"; the one remaining C++ SEH TU is named instead of claiming "no shim"; W7 line says rehearsed on `w7-dryrun`, candidate on `w7-merge`. |
| `renderer/README.md` | "do not edit `../native/`" -> the tag worktree (`../cpp-oracle/`), which is what exists now. |

## 3. Behavioural notes a reviewer must know

1. **Deploy DLL choice is newest-wins over `renderer/out` and `renderer/target/release`.** A plain
   `cargo build` is packaged even when `build-renderer.ps1` was not re-run; both are the same
   product, the printed line marks it `[rust]`, and `-DllPath` overrides.
2. **The C++/Java signature comparison is not executable without a tag checkout.** It is the only
   ABI check that needs the deleted tree; the export snapshot, the Java descriptor snapshot, the
   Rust export signatures, the manifest statuses and the pinned orphan signatures all still gate.
   This is a **gate reduction compared with b9d4f76** (`cpp_sigs=197` -> `0`) and is the deliberate
   cost of deleting the tree. Restore it by pointing `--repo-root`/`REDSTONE_CPP_ORACLE_ROOT` at a
   `cpp-reference-2026-12-13` worktree.
3. **Shader provenance tests skip without the tag checkout** and actually compare bytes when it is
   present (both states were run; section 4).
4. **The one C++ translation unit stays**: `renderer/crates/ffx/shim/ffx_guard.cpp` (MSVC SEH
   boundary, `cc`). It is statically linked into the shipped DLL. See blocker 10.
5. **`scripts/build-renderer.ps1` prints "ffx bundle: not staged"** on a normal dev build. A
   release build must pass `-BundleDir`/`-RequireBundle`; the packaging dry-run below verified the
   five pinned AMD DLLs and their signatures from the factory instance instead.

## 4. Checks that ran (CPU only)

### 4.1 Build and tests

```text
scripts/build-renderer.ps1                exit 0
  cargo release finished 19.91s
  dx12_mc.dll  3,126,784 B  sha256 00702dc56f699a11c451f0f0747160149938a5038f554646ade5532b2e55c3c7

scripts/test-renderer.ps1 (cargo test --workspace)   exit 0
  every target: test result: ok, 0 failed
  (36/90/234/83/103/26/12/8/3/1 … passed; GPU probes `#[ignore]`d)
```

The same shader crate with the frozen tree available as a tag worktree
(`git worktree add --detach ..\w7-oracle-tag cpp-reference-2026-12-13`;
`REDSTONE_CPP_ORACLE_ROOT` set):

```text
cargo test -p redstone-shaders
  lib tests        26 passed
  catalog.rs       12 passed   (provenance half executed, not skipped)
  parity.rs         8 passed   (all six oracle tests executed)
  doc test          1 passed
```

Without the tag checkout the same suite is green with six printed skip notes and two real
Rust-only parity tests.

### 4.2 ABI

```text
gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17
     unaccounted=0 signatures=197 cpp_sigs=0 cpp_sig_exceptions=1 additions=0
     mode=v1 doc=fresh regen=safe cpp_sources=0
     (frozen C++ tree absent; snapshot + manifest only)
gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0 additions=0
gen_abi.py --doc-only                 wrote renderer/docs/ABI.md (regeneration, not hand-edited)
stub_audit.py --json
  199 exports, 182 implemented, 17 intentional, 0 unaccounted
```

### 4.3 Factory

```text
factory/cli.py check-static --json      fail=0, 18 checks (1 warn: context budget)
factory unit tests                      Ran 26 tests ... OK
factory/cli.py run start --tier unit     RUN-20261214-140329-0cffc6
  verdict pass, 21 checks, 0 fail, 1 warn
  unit.renderer_tests      pass  cargo test --workspace green
  static.abi_contract      pass  199 exports; cpp_sigs=0 … (C++ bridge comparison
                                 skipped: native/ absent after W7; snapshot + manifest
                                 contract complete)
  unit.controller_selftest pass  26 factory CLI tests OK
  static.context_budget    warn  total context 84,711 chars exceeds budget 80,000
```

The context-budget warn is **pre-existing**: the same check on `b9d4f76` (main checkout) reports
84,486 chars, i.e. this merge adds 225 chars. All other static checks pass on both sides.

### 4.4 Packaging dry-run (`-NoLaunch`, throwaway Prism root)

```powershell
deploy-dx12-26.4.ps1 -RepoRoot <merge worktree> -InstanceId w7-merge-scratch \
  -PrismInstances %TEMP%\w7-merge-prism\instances -JdkHome <jdk-25> \
  -GradleJdkHome <jre-25> -GradleUserHome <main>\.gradle \
  -FsrDllDir <factory instance>\dx12mod -PidScoped -NoLaunch
```

```text
exit 0; Java build successful; no client launched
dll      : renderer\target\release\redstone_native.dll  [rust]  3,126,784 B  00702dc56f699a11
ffx      : 5/5 resolved, 97,176,912 bytes, 5 match the pinned manifest (all signatures valid)
jar      : redstonerender-1.6-ourDLL.jar  2,561,916 B  sha256 308b92a4af257116
jar      : 1 dx12_mc.dll entry, 0 amd_fidelityfx* entries
jar      : META-INF/LICENSE-FidelityFX-SDK.md  66,761 B  b8933184884f58f1
dx12mod  : dx12_mc.dll 3,126,784 B 00702dc5…; LICENSE-FidelityFX-SDK.md 66,761 B b8933184…;
           AMD notice + FIDELITYFX-MANIFEST.json + SHA256SUMS.txt staged
installed DLL hash == repo build hash; licence hash == renderer/LICENSES/AMD-FIDELITYFX-SDK.md
```

The scratch root was `%TEMP%\w7-merge-prism` and was never the user's instance; `-PidScoped`
means no unowned process can be stopped. Nothing was launched.

### 4.5 Deletion and rescue integrity

```text
git ls-files 'native/*'                      0
git ls-files 'scripts/build-native-26.4.ps1' 0
.clangd                                      absent
renderer/crates/shaders/hlsl/rt_lighting.hlsl        == cpp-reference-2026-12-13:native/shaders/… (ad8a28c6…)
renderer/crates/shaders/hlsl/rt_reflections.hlsl     == … (52fa173c…)
renderer/crates/shaders/hlsl/rt_sun_cone_shadow.hlsl == … (125570b6…)
renderer/LICENSES/AMD-FIDELITYFX-SDK.md              == … (aef7addd…)
LICENSE / NOTICE / README.md               byte-identical to b9d4f76
NGX/XeSS Java surface                      grep empty
WinVerifyTrust in renderer/crates/ffx     0 hits (trust experiment stays reverted)
```

## 5. Open blockers (not closed by this merge)

Owner gates and external facts; none is a code change a swarm may make silently.

| # | Blocker | Status / what would close it |
|---|---|---|
| 1 | **Owner sign-off (G7)**: product name, v1 scope, AMD signed-DLL distribution | OPEN - written owner acceptance (`docs/W7-CUTOVER-PLAN.md` §3). |
| 2 | **Owner decision G5 (LOD)** | OPEN - `lod_enabled=0` default unchanged. |
| 3 | **Owner decision G6 (820 validation policy)** | OPEN - warning 820 remains documented W2 debt. |
| 4 | **AMD legal confirmation** of the bundled-DLL distribution model and notice text | OPEN - `docs/DLL-BUNDLE-NOTICES.md` §6; engineering record only, not legal advice. |
| 5 | **Code signing**: `dx12_mc.dll` and the jar are unsigned (`NotSigned`), no signing step | OPEN - release policy question; also the signed-tag question (the dry-run tag is annotated, not GPG-signed). |
| 6 | **Client/GPU evidence**: G3 validation, G4 parity, step 2 one-DLL invariant, step 5 cutover, step 10 matrix | NOT RUN here by instruction (no client/GPU). Needs the GPU-lease lane and an in-world run. |
| 7 | **G8 mask coverage**: Rust bench rows still lack `maskRaw/maskHand/maskResolved`; `scripts/check.ps1` now fails missing/dropped masks | OPEN - fix the Rust mask handle/readback or record the documented reduced gate. |
| 8 | **Rust baseline regeneration (step 6)**: `bench/baseline-matrix.jsonl` is still the C++ baseline | OPEN - needs a client run on the factory instance. |
| 9 | **Rollback product kit (step 0)**: no archived C++ DLL/PDB/jar/oracle PNG kit; `git revert` restores sources only | OPEN - see `docs/W7-CUTOVER-2026-12-14.md` §5 caveat. |
| 10 | **C++ SEH TU waiver**: `renderer/crates/ffx/shim/ffx_guard.cpp` | OPEN - record an explicit waiver naming the file, or replace the TU. `PRODUCT.md` now names it. |
| 11 | **F3 dependency audit / F4 licence expression / F6 AMD bundle provenance / F7 DLL search path / F11 unsigned DLL** | OPEN - F4's notice bundle (main side) survives; the rest are release gates. |
| 12 | **ABI v2 naming** (`docs/abi/v2-memo`) | OPEN owner decision; v1 is preserved (`additions=[]`, `mode=v1`). |
| 13 | **Reduced ABI gate** (section 3, item 2): `cpp_sigs=197` -> `0` without a tag checkout | ACCEPTED WITH DISCLOSURE here; restore by running `--check` with `--repo-root` at the tag worktree. |

Not claimed: parity, in-world correctness, shipped-default changes, or that the W7 cutover is
complete. This branch is a merge candidate only.

## 6. Reproduce

```powershell
cd <this worktree>
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-renderer.ps1
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-renderer.ps1
$py = "$env:USERPROFILE\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe"
& $py renderer/tools/abi/gen_abi.py --check
& $py renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
& $py renderer/tools/abi/stub_audit.py --json
& $py factory/cli.py check-static --json
& $py -m unittest discover -s factory/tests
& $py factory/cli.py run start --tier unit     # then run wait / run report

# provenance suite with the frozen tree (proves the moved shader bytes and headers)
git worktree add --detach ..\w7-oracle-tag cpp-reference-2026-12-13
$env:REDSTONE_CPP_ORACLE_ROOT = (Resolve-Path ..\w7-oracle-tag).Path
cargo test -p redstone-shaders
```

## 7. Reporting block

```text
Files changed: 167 paths vs b9d4f76 (129 deletions = 127 native/ + build-native-26.4.ps1 +
               .clangd; 4 R100 moves = 3 HLSL + the AMD licence; 3 new files =
               scripts/test-renderer.ps1, docs/W7-CUTOVER-2026-12-14.md, this record;
               31 modified = the release/ABI/factory/script/doc set listed in section 2)
Mechanism:     merge of 4402a7e into b9d4f76 with 13 conflicts resolved; build-renderer.ps1
               exit 0 (3,126,784 B, sha 00702dc5…); cargo test --workspace 0 failed;
               gen_abi --check 197/199/2 cpp_sources=0; --verify-dll 199/199; stub_audit
               0 unaccounted; check-static fail=0; unit run RUN-20261214-140329-0cffc6
               verdict pass 21 checks; packaging -NoLaunch exit 0 (jar 2,561,916 B,
               licence b8933184… in META-INF and dx12mod)
Effect:        Rust-only tree builds, tests, ABI-checks and packages on top of current main;
               main's release/ABI/Java-cleanup/trust-off/NOTICE/README state preserved;
               native/ absent (git ls-files 0); rescued blobs R100 == tag.
Regression:    no client/GPU evidence was produced (none claimed). Static/packaging gates
               above are the whole evidence surface. The C++/Java signature comparison is
               skipped without a tag checkout (disclosed, gate reduction).
Default:       no shipped default changed (config defaults untouched).
Open:          owner G5/G7, AMD legal, signing (DLL + jar + tags), client/GPU G3/G4/G8/step 6,
               rollback kit, C++ SEH TU waiver, F3/F4/F6/F7/F11, ABI v2 naming.
```
