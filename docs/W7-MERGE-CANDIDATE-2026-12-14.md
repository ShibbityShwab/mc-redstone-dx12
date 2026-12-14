# W7 cutover - merge candidate (2026-12-14, refreshed)

> **Superseded as the candidate pointer (2026-12-14).** This record covers the `cf1c0e7` refresh of
> main `e25f2bf`. Main later advanced to `b6f00dc`; the current candidate is `swarm/w7-final`
> (tree `9fa4e1f`), recorded in
> [W7-FINAL-CANDIDATE-2026-12-14.md](W7-FINAL-CANDIDATE-2026-12-14.md). The history below is kept
> unchanged; its measured figures apply to `cf1c0e7`, not to the final candidate.

Branch `swarm/w7-refresh`, the successor of `swarm/w7-merge`. Current main
(`redstone-render` @ `d6bc3f6`) is merged into the Rust-only cutover candidate **without merging
into main**. This is the integration candidate a human/owner can merge; it is not a completion
claim and it carries no new client/GPU evidence.

| | |
|---|---|
| Candidate tree commit | `cf1c0e7` = `git merge --no-ff e25f2bf` into the first refresh merge (parents `f39b829`, `e25f2bf`). First refresh merge: `fda1adb` = `git merge --no-ff d6bc3f6` into `44dbb8b` (parents `44dbb8b`, `d6bc3f6`) |
| Current main merged in | `e25f2bf probe(parity): isolate foliage/water by RT state and gate on capture registration` (25 commits since `b595b4f`: 22 through `d6bc3f6`, then `bc0147d`, `d9e89e3`, `e25f2bf` merged later the same session) |
| W7 side | `4402a7e W7 fix(security audit F2)`, parent `08ae875 W7: cut over to the Rust-only native tree (dry-run)`; first main sync `44dbb8b` |
| Contains current main | yes: `git merge-base --is-ancestor e25f2bf HEAD` exits 0, so merging this branch into `redstone-render` fast-forwards |
| Branch tip | the records commit that contains this file (docs + comment-only edits on top of `cf1c0e7`; the candidate tree is `cf1c0e7`) |
| Method | `git merge --no-ff` in the `w7-refresh` worktree, **8** content conflicts resolved by hand; CPU-only checks in the merge worktree; one `-NoLaunch` packaging dry-run into a throwaway Prism root under `%TEMP%` |
| Not used | no Minecraft client, no GPU lease, no in-world run, no client smoke, no benchmark, no parity capture, no GPU probe execution |
| Verdict | refreshed merge candidate **builds/tests/ABI/static/unit/packaging green** with current main's behaviour preserved; owner, legal, signing and client-evidence blockers remain (section 6) |

## 1. What the refresh brings in from current main

22 commits (`b595b4f..d6bc3f6`), 91 files, +10,221/-444 in the first refresh merge:

- **RR cloud fix**: `7df12ca rr(clouds): no-surface guide + real jitter/MV history for the cloud
  footprint`, plus its parity record (`4dedce7`, `61a0536`, `5fe9e61`) and the
  cloud/foliage/HUD-excluded **dynamic-masked gate** (`e35906b`). Foliage and water parity gaps
  remain (section 6, item 7).
- **Factory Rust GPU-probe lane**: `3bfd998` (lease runner + `scripts/gpu-probes.ps1`),
  `factory/gpu-probes.json` (51 probes, 21 in the shader set, 7 documented non-GPU exclusions),
  `27719b2` (green triage), `3b1c412`/`6af5ee6` (evidence records), `d6bc3f6` (51/51 run).
- **Install fixes**: `1a51bb6 fix(install): transactional deploy + location-first loader search
  (F1/F2/F3)` (stage/journal/commit/verify/rollback, install lock, loader search order), QA
  evidence `b001d83`/`5a44a2b`/`0b19af2`/`3fd02ea` (`scripts/qa-install.ps1`,
  `bench/install-qa/`, `bench/install-fix/`), 78/78 payload/content checks at `d6bc3f6`.
- **FFX SEH waiver**: `f9d56e3` keeps the one MSVC `__try/__except` TU, adds
  `renderer/crates/ffx/src/guarded.rs` and `docs/FFX-SEH-WAIVER-2026-12-14.md` with CPU proof;
  `aca3128` allows clippy on the live descriptor.
- **Owner/status docs**: `docs/W7-ACCEPTANCE-PACKET-2026-12-14.md`, `docs/GPU-TIER-2026-12-14.md`,
  `docs/GPU-SENSOR-2026-12-14.md`, `docs/INSTALL-FIX/QA`, `docs/RR-CLOUD-DENOISE`,
  `docs/RUST-BASELINE-DRAFT`, status/owner-decision updates.

Main then advanced by three more commits while this refresh was being verified; they are merged in
`cf1c0e7` with no conflicts (docs/tools only, no Rust/Java/ABI/packaging input):
`bc0147d parity(gate): allow missing mask diagnostics; jar metadata tolerance`,
`d9e89e3 docs(parity): masked gate FAIL; C++ capture registration defect`,
`e25f2bf probe(parity): isolate foliage/water by RT state and gate on capture registration`
(`docs/FOLIAGE-WATER-ATTRIBUTION-2026-12-14.md`, `tools/foliage_water_probe.py` + tests,
`renderer/tools/parity_repro.py` registration guard). `docs/STATUS.md` auto-merged: this branch's
W7 rows + main's new parity entries.

## 2. The 8 conflicts and how each was resolved

| File | Resolution |
|---|---|
| `AGENTS.md` | merged prose: main's `gpu` tier (`unit|shader|gpu|...`) survives; the shader tier is static + Rust catalog suite + the 21 Rust `#[ignore]` GPU probes, and the deleted C++ `dx12host`/PIX/sun-cone sensors are named as the thing `scripts/gpu-probes.ps1` replaced. |
| `.dsh/skills/redstone-factory/SKILL.md` | same split: `shader` = GPU lease + Rust catalog + 21-probe shader set; `gpu` = 51 probes; no C++ sensor steps. |
| `docs/PRODUCT.md` | main's SEH text verbatim: one MSVC SEH TU is the only C++, its waiver is `docs/FFX-SEH-WAIVER-2026-12-14.md`, owner sign-off still open. (The branch's own "no shim / completed" wording was dropped as wrong.) |
| `factory/README.md` | tier table/sensors/file list merged: main's `gpu` tier and Rust GPU-probe sensor kept, the W7 note now says the C++ sensors were replaced by the manifest runner instead of "pending". |
| `factory/cli.py` | main's gpu tier, `gpu_steps()`, `gpu_environment`/`gpu_probes` doctor checks and the 51-probe runner kept; the C++ `shader.dx12host`/`pix_capture`/`sun_cone` steps and the four `native/tests/*.ps1` `REQUIRED_SCRIPTS` entries dropped; `needs_gpu` keeps `("shader","gpu")`; the shader tier runs `shader.renderer_catalog` + `gpu_steps("shader")`. |
| `factory/policy.json` | `shader` = static + catalog + 21-probe Rust set with `"gpu": true`; `gpu` tier and `rustGpuProbes` sensor kept; the `dx12host`/`pixCapture` sensors removed; `gateChecks` keeps `shader.renderer_catalog`, `gpu.build`, `gpu.probe.*`, `gpu.evidence`. |
| `factory/tests/test_cli.py` | main's GPU tests kept (manifest drift, classifier, lease dry-run, validation policy); the C++ sun-cone classifier test was dropped (the classifier is gone with `native/`); `test_gpu_tier_wiring_keeps_the_rust_lane` asserts the shader tier has `shader.renderer_catalog` + `gpu.*` and **not** the three C++ step ids. |
| `scripts/deploy-dx12-26.4.ps1` | main's transactional install is authoritative (stage -> journal -> commit -> verify -> rollback -> lock cleanup). The W7 AMD notice/licence/manifest/SHA256SUMS staging and `dx12_mc.dll` staging live in that same staging path (`Add-Dx12StageText`/`Add-Dx12StageFile`); the old post-install `WriteAllText`/`Copy-Item` block was deleted as duplicate. |

## 3. Merge-consistency changes outside the conflict set

Required because the merge combines main code that expects the C++ tree with a tree that no
longer has `native/`:

| File | Change |
|---|---|
| `factory/cli.py` `check_sensors` | docstring updated: the surviving scripts are the client watchdog + world-template installer; the GPU lane is `static.gpu_probes` + the manifest runner (was "open item"). |
| `docs/W7-CUTOVER-2026-12-14.md` §6 item 3 | the "factory GPU sensor gap" is marked **closed by the refresh**; the Rust runner exists and is wired, but this CPU-only branch ran no GPU probe. |
| `docs/PRODUCT.md` §2 item 2, §10 item 2 | candidate branch renamed to `swarm/w7-refresh`; the SEH TU is covered by the waiver doc (owner sign-off open). |
| `README.md` | build block repointed from the deleted `scripts/build-native-26.4.ps1` to `scripts/build-renderer.ps1`; the NGX/CMake/Ninja rows are replaced by the Rust toolchain + AMD FFX bundle rows. The earlier candidate had missed this. |
| `factory/README.md` "W7 gap" bullet | now names the Rust runner as the replacement (was "open item"). |
| `docs/STATUS.md`, `docs/W7-ACCEPTANCE-PACKET-2026-12-14.md` | pointed at this branch/commit; the packet keeps its 44dbb8b figures and gains a refresh note. |

The W7-merge consistency fixes from the first candidate still stand: the shader parity suite reads
the frozen tree only through `REDSTONE_CPP_ORACLE_ROOT` (skip notes otherwise), `factory/cli.py
static.abi_contract` accepts `cpp_sigs=0` only when the C++ bridge sources are absent,
`scripts/parity-gate.ps1` names the tag instead of a deleted oracle path, and the AMD licence
references point at `renderer/LICENSES/AMD-FIDELITYFX-SDK.md`.

## 4. Behavioural notes a reviewer must know

1. **Deploy DLL choice is newest-wins over `renderer/out` and `renderer/target/release`.** A plain
   `cargo build` is packaged even when `build-renderer.ps1` was not re-run; both are the same
   product, the printed line marks it `[rust]`, and `-DllPath` overrides. `-DllSource oracle` is
   refused with the tag pointer.
2. **The C++/Java signature comparison is still not executable without a tag checkout.** It is
   the only ABI check that needs the deleted tree; the export snapshot, the Java descriptor
   snapshot, the Rust export signatures, the manifest statuses and the pinned orphan signatures
   all still gate. This is a **gate reduction compared with current main** (`cpp_sigs=197` -> `0`)
   and is the deliberate cost of deleting the tree. Restore it by pointing
   `--repo-root`/`REDSTONE_CPP_ORACLE_ROOT` at a `cpp-reference-2026-12-13` worktree.
3. **Shader provenance tests skip without the tag checkout** and compare bytes when it is present.
4. **The one C++ translation unit stays**: `renderer/crates/ffx/shim/ffx_guard.cpp` (MSVC SEH
   boundary, `cc`), statically linked into the shipped DLL. Its waiver is recorded with CPU proof;
   owner sign-off is open (section 6, item 10).
5. **`scripts/build-renderer.ps1` prints "ffx bundle: not staged"** on a normal dev build. A
   release build must pass `-BundleDir`/`-RequireBundle`; the packaging dry-run below verified the
   five pinned AMD DLLs and their signatures from the factory instance instead.
6. **The GPU lane is the Rust probe runner now.** `shader` takes the GPU lease and runs the
   21-probe shader set; `gpu` runs all 51 with per-probe validation/DRED evidence. None of it ran
   on this branch (CPU-only refresh); main's `d6bc3f6` records the 51/51 run.
7. **Install is transactional.** A failed deploy rolls back to the previous payload and exits
   non-zero; the loader prefers the bundle/env DLL over a same-named System32 copy (install-QA
   F1/F2/F3). The dry-run below took the new path.

## 5. Checks that ran (CPU only)

### 5.1 Build and tests

```text
scripts/build-renderer.ps1                exit 0
  cargo release finished 19.95s
  dx12_mc.dll  3,134,464 B  sha256 69738494c259621d9819e6418ae686d9253f4b443cd8562238fbaa71aa45bbe7
  (renderer/out and renderer/target/release are the same bytes)

scripts/test-renderer.ps1 (cargo test --workspace)   exit 0
  38 test targets, 617 passed, 0 failed; every GPU probe `#[ignore]`d (no device created)
```

### 5.2 ABI

```text
gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17
     unaccounted=0 signatures=197 cpp_sigs=0 cpp_sig_exceptions=1 additions=0
     mode=v1 doc=fresh regen=safe cpp_sources=0
     (frozen C++ tree absent; snapshot + manifest only)
gen_abi.py --verify-dll renderer/out/dx12_mc.dll
  expected=199 actual=199 missing=0 extra=0 additions=0
stub_audit.py --json
  199 exports, 182 implemented, 17 intentional, 0 unaccounted
```

### 5.3 Factory

```text
factory/cli.py check-static --json      fail=0, 19 checks (1 warn: context budget)
  static.gpu_probes  pass  51 probes (21 in the shader set), 7 documented non-GPU exclusions,
                           0 unclassified
factory unit tests                      Ran 31 tests ... OK
factory/cli.py run start --tier unit     RUN-20261214-144914-ae54f8
  run wait  -> status=pass verdict=pass steps=22
  report    -> 22 checks, 0 fail, 1 warn
  unit.renderer_tests      pass  cargo test --workspace green
  static.abi_contract      pass  199 exports; cpp_sigs=0 ... (C++ bridge comparison
                                 skipped: native/ absent after W7; snapshot + manifest
                                 contract complete)
  unit.controller_selftest pass  31 factory CLI tests OK
  static.context_budget    warn  total context 88,733 chars exceeds budget 80,000
```

The context-budget warn is **pre-existing on current main**: `factory/cli.py check-static` on the
`d6bc3f6` checkout reports 88,574 chars; the unit run measured 88,733 at `fda1adb`, and the final
candidate tree reports 88,828. It is a warn, not a fail. `check-static` and the 31 factory unit
tests were re-run green on `cf1c0e7`; the merge added no Rust/Java/ABI/packaging input, so the
build/test/ABI/packaging evidence above still applies.

### 5.4 Packaging dry-run (`-NoLaunch`, throwaway Prism root)

```powershell
deploy-dx12-26.4.ps1 -RepoRoot <this worktree> -InstanceId w7-refresh-scratch `
  -PrismInstances %TEMP%\w7-refresh-prism\instances -JdkHome <jdk-25> `
  -GradleJdkHome <jre-25> -GradleUserHome <main>\.gradle `
  -FsrDllDir <factory instance>\dx12mod -PidScoped -NoLaunch
```

```text
exit 0; Java build successful; no client launched
dll      : renderer\target\release\redstone_native.dll  [rust]  3,134,464 B  69738494c259621d
ffx      : 5/5 resolved, 97,176,912 bytes, 5 match the pinned manifest
jar      : redstonerender-1.6-ourDLL.jar  2,564,224 B  sha256 61b45ecc05435696
jar      : 164 entries; 1 dx12_mc.dll (byte-identical to the built DLL), 0 amd_fidelityfx* entries
jar      : META-INF carries AMD notice 2,476 B, licence 66,761 B, FIDELITYFX-MANIFEST + SHA256SUMS
stage    : 11 files (jar + dx12_mc.dll + 5 signed AMD DLLs + notice/licence/manifest/sums)
install  : committing 11 file(s); installed 11; verified 11 against the staged payload
           (11 replaced, 0 removed) - transactional path, rollback available
dx12mod  : LICENSE-FidelityFX-SDK.md 66,761 B  b8933184884f58f1 (== renderer/LICENSES/...)
installed dx12_mc.dll sha256 == the repo build hash 69738494...
```

The scratch root was `%TEMP%\w7-refresh-prism` and was never the user's instance; `-PidScoped`
means no unowned process can be stopped. Nothing was launched.

### 5.5 Deletion and rescue integrity

```text
git ls-files 'native/*'                      0
git ls-files 'scripts/build-native-26.4.ps1' 0
.clangd                                      absent
renderer/crates/shaders/hlsl/rt_lighting.hlsl        == cpp-reference-2026-12-13:native/shaders/... (ad8a28c6...)
renderer/crates/shaders/hlsl/rt_reflections.hlsl     == ... (52fa173c...)
renderer/crates/shaders/hlsl/rt_sun_cone_shadow.hlsl == ... (125570b6...)
renderer/LICENSES/AMD-FIDELITYFX-SDK.md              == ... (aef7addd...)
LICENSE / NOTICE                           byte-identical to d6bc3f6
scripts/check.ps1, deploy, bench, common   build/deploy Rust-only (no native/ input)
```

## 6. Open blockers (not closed by this refresh)

Owner gates and external facts; none is a code change a swarm may make silently.

| # | Blocker | Status / what would close it |
|---|---|---|
| 1 | **Owner sign-off (G7)** on product name, v1 scope, AMD signed-DLL distribution | OPEN - the owner decision packet exists (`docs/W7-ACCEPTANCE-PACKET-2026-12-14.md`, refreshed pointer here); written acceptance still required (`docs/W7-CUTOVER-PLAN.md` §3). |
| 2 | **Owner decision G5 (LOD)** | OPEN - `lod_enabled=0` default unchanged; v1 LOD batching is rejected (`545ee93`), a v2 whole-batch design is the recorded path. |
| 3 | **Owner decision G6 (820 validation policy)** | OPEN - 820 remains documented W2 debt; the GPU tier now records it as an allowed warning class, the policy decision is the owner's. |
| 4 | **AMD legal confirmation** of the bundled-DLL distribution model and notice text | OPEN - `docs/DLL-BUNDLE-NOTICES.md` §6; engineering record only, not legal advice. |
| 5 | **Code signing** | OPEN - `dx12_mc.dll` and the jar are unsigned (`NotSigned`), no signing step; the dry-run tag is annotated, not GPG-signed. |
| 6 | **Client/GPU evidence on this candidate** (G3 validation, G4 parity, step 2 one-DLL invariant, step 5 cutover, step 10 matrix) | NOT RUN here by instruction (no client/GPU). Needs the GPU-lease lane and an in-world run on this branch; main's `d6bc3f6` 51/51 GPU run and the RR-cloud/foliage records are evidence at main, not at this commit. |
| 7 | **Parity gaps**: RR cloud fix verified (cloud cross 25.5→40.87 dB). Fresh masked-dynamic attempt (main, `d9e89e3`): **FAIL** — kept region 35.53 dB vs 41.5 dB bound, MAE 0.00288 vs 0.0028, only 5/9 content-valid pairs, Rust mask readback absent. Foliage/water attribution (`e25f2bf`): with RR off the renderers agree on canopy 38.6 / water 38.4 / wall 51.6 dB; water is a forward-pass delta (RT-state invariant), the RR-on residual is the composite's per-frame field, and the C++ `attr-nrc` capture is **7.62 px displaced**, voiding every RR-on cross number that used it. G8 mask coverage depends on a Rust bench run | OPEN - fix/record the registration precondition + Rust mask readback, re-run the masked dynamic gate and the mask gates on this branch's DLL. |
| 8 | **Rust baseline regeneration (step 6)**: `bench/baseline-matrix.jsonl` is still the C++ baseline (DLL `8036c52a…`) | OPEN - needs a client run on the factory instance; `docs/RUST-BASELINE-DRAFT-2026-12-14.md` is n=1 and explicitly not the gate. |
| 9 | **Rollback product kit (step 0)**: no archived C++ DLL/PDB/jar/oracle PNG kit; `git revert` restores sources only | OPEN - `docs/W7-CUTOVER-2026-12-14.md` §5 caveat. |
| 10 | **Owner acknowledgement of the C++ SEH waiver** (`renderer/crates/ffx/shim/ffx_guard.cpp`) | Engineering half CLOSED by `f9d56e3` + `docs/FFX-SEH-WAIVER-2026-12-14.md` (CPU proof). OPEN: owner sign-off on keeping the TU vs replacing it. |
| 11 | **Release security gates**: security-audit **F3** (no dependency-audit gate: no cargo-audit/deny, no RustSec DB, no CI), **F4** (Rust notice bundle / MIT-vs-Apache reconciliation), **F6** (AMD DLL provenance: hash-pinned, Authenticode recorded not gated), **F7** (loader search order; install-QA fixed the System32 shadow, the security-audit finding is broader), **F11** (unsigned release DLL + non-atomic extraction) | OPEN - release-gate items; install-QA F1/F2/F3 (deploy/loader) are closed by `1a51bb6` + QA. F5/Low/Info do not block the cutover per the audit. |
| 12 | **ABI v2 naming** (`docs/abi/v2-memo`) | OPEN owner decision; v1 is preserved (`additions=[]`, `mode=v1`). |
| 13 | **Reduced ABI gate** (section 4, item 2): `cpp_sigs=197` -> `0` without a tag checkout | ACCEPTED WITH DISCLOSURE here; restore by running `--check` with `--repo-root` at the tag worktree. |

Not claimed: parity, in-world correctness, shipped-default changes, GPU probe results, or that the
W7 cutover is complete. This branch is a merge candidate only.

## 7. Reproduce

```powershell
cd <this worktree>
$env:DX12_JDK_HOME   = "<jdk-25>"
$env:DX12_GRADLE_JDK_HOME = "<jre-25>"
$env:GRADLE_USER_HOME = "<gradle-home>"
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

## 8. Reporting block

```text
Files changed: 91 paths in fda1adb vs 44dbb8b (+10,221 / -444): main's 22 commits plus the
               8 conflict resolutions and 6 merge-consistency edits listed in section 3;
               cf1c0e7 adds main's 3 later parity-probe commits (7 files, docs/tools only).
Mechanism:     git merge --no-ff d6bc3f6 into 44dbb8b, then e25f2bf into that (no conflicts);
               build-renderer.ps1 exit 0
               (3,134,464 B, sha 69738494c259621d); cargo test --workspace 617 passed / 0 failed;
               gen_abi --check 197/199/2 cpp_sources=0; --verify-dll 199/199; stub_audit
               0 unaccounted; check-static fail=0 (19 checks); 31 factory tests OK;
               unit run RUN-20261214-144914-ae54f8 verdict pass 22 steps; packaging -NoLaunch
               exit 0 (jar 2,564,224 B sha 61b45ecc, 11 files staged/committed/verified).
Effect:        Rust-only tree builds, tests, ABI-checks, unit-checks and packages on top of
               current main; main's RR-cloud/GPU-tier/install/SEH/NOTICE/README/trust-off state
               preserved; native/ absent (git ls-files 0); rescued blobs == tag.
Regression:    no client/GPU evidence was produced (none claimed). Static/unit/packaging gates
               above are the whole evidence surface. The C++/Java signature comparison is
               skipped without a tag checkout (disclosed gate reduction).
Default:       no shipped default changed (config defaults untouched).
Open:          owner G5/G7 + SEH waiver sign-off, AMD legal, signing (DLL + jar + tags),
               client/GPU G3/G4/G8 + Rust baseline, rollback kit, security-audit F3/F4/F6/F7/F11,
               ABI v2 naming.
```
