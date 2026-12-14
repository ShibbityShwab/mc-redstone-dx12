# W7 post-cutover release residuals - 2026-12-14

Scope: close or concretely reduce the release items in
[W7-FINAL-CANDIDATE-2026-12-14.md](W7-FINAL-CANDIDATE-2026-12-14.md) §6 after
the Rust-only cutover. This was a CPU/factory-only pass: **no Minecraft client
was launched, no GPU lease was taken, and no GPU or in-client claim is made**.

| | |
|---|---|
| Branch / worktree | `swarm/res-release` in `mc-redstone-dx12-swarm/res-release` |
| Base | `a954704dcd0dce1b23e7d057e689e4af03cff1cb` (post-cutover Rust main state; `redstone-render` moved during the session from concurrent work, this branch does not include later commits) |
| Code + gate commit | `9576cdaf65e872258addc69ad314db80c717ed7d` - `release: close licence/dependency gates and AMD release provenance` |
| Clean verification checkout | detached worktree `mc-redstone-dx12-swarm/res-release-clean` at `9576cda`, clean before and after |
| This record + evidence | docs/evidence-only commit on top of `9576cda` |
| Shipped defaults changed | **none** |

## 0. Residual disposition

| §6 item | Before | After this pass | Still owner-only |
|---|---|---|---|
| F4 licence reconciliation (#10) | Cargo declared `MIT`; dual `MIT OR Apache-2.0` decision was pending a manifest edit | **Applied**: `renderer/Cargo.toml` declares `MIT OR Apache-2.0`; pin/status updated; notice bundle and `NOTICE` section 6 regenerated; all 41 packages and 4 texts (incl. Unicode-3.0 and Unlicense) still check green | legal sign-off on the engineering decision |
| F3 dependency-audit gate (#10) | no deny config, no audit gate, no CI | **Allowlist + offline gate added**: `renderer/deny.toml`, `renderer/tools/check-dependency-policy.py`, wired as `static.release_hygiene`; **no RustSec scan was run or claimed** | run cargo-deny/RustSec on a networked host/CI or sign an explicit waiver |
| F5 Gradle verification (#10 / QA path) | no `verification-metadata.xml`; write-from-existing-cache unassessed | **Metadata committed**: 195 components, 106,451 B; offline strict clean build passes. Writing the metadata needed one online bootstrap run because the existing cache was incomplete for `--write-verification-metadata` | cold machine with an empty cache still needs a bootstrap/CI fetch |
| F6 AMD DLL provenance (#10) | pins/hashes recorded; Authenticode recorded but not gating a release | **Release gate added** in `scripts/deploy-dx12-26.4.ps1`: release packaging now requires Valid Authenticode **and** the pinned AMD signer subject on all five DLLs, in addition to size/SHA-256 and bundle-source checks; 5/5 pass on the release-dist run | AMD/legal redistribution confirmation remains open; gate is not legal permission |
| Rollback kit (#12) | no archived DLL/PDB/jar or oracle PNG set | **Substantially closed outside git**: C++ oracle DLL, two jars, 25 oracle PNGs + 25 JSONL/done, 9-row C++ baseline JSONL, source archive and SHA256SUMS archived under `release-artifacts/rollback-kit/cpp-reference-2026-12-13/`; 0 hash mismatches | **C++ PDB not found locally** (build from tag needs MSVC/CMake/Ninja/NGX); 9 old baseline PNGs absent; runtime C++ swap not executed |
| Rust baseline (#13) | candidate text said committed baseline was still C++ | **Already superseded on base `a954704`**: `bench/baseline-matrix.jsonl` is `runTag=rust-baseline`, 10 rows, all `build.dllSha256=78588c2a...` (introduced in `bdf53d7`). No baseline edit in this pass | owner acceptance of that baseline |
| Release base (#14) | literal `main` is C++ and has no Rust manifest | **Explicit note below**: do not release from literal `main`; release base must be the owner-frozen Rust commit/tag on top of the post-cutover line | owner names/freezes and signs the publish commit/tag |
| Install QA (#15) | offline install QA not re-run here | **PASS 78/78 checks, 0 failed, 0 bugs** on a quiet window; evidence copied under `docs/evidence/release-residuals-2026-12-14/` | actual in-client load/provider-creation QA still requires a client lane |
| Release dist (#17) | not produced from this tree | **PASS**: `deploy -StageBundle -ReleaseDistDir` exit 0; 5/5 pinned AMD DLLs with Valid Authenticode; 18 files / 17 sums / 102,993,546 B; all 17 sums independently reverified | signing/publication decision |
| Clean checkout / CPU evidence | candidate evidence was on `swarm/w7-final` | **PASS at `9576cda`**: build, 650 tests, factory unit run, 20 static checks, ABI, notices/policy, offline strict Gradle build; see §8 | client/GPU evidence and in-world quality gates remain separate |

Owner-only items explicitly **not** closed here: AMD legal permission/redistribution
questions (`docs/DLL-BUNDLE-NOTICES.md` §6), code signing of the Rust DLL/jar/tags,
the genuine RustSec advisory scan or owner waiver, official SDK 2.4.0 archive to
re-derive all five hashes, C++ PDB/9 baseline PNG gaps, in-client install QA,
and the owner quality/shipped-profile/visual gate decisions already listed in §6.1.

## 1. F4 - licence reconciliation and notices

Inputs inspected: root `LICENSE` and `NOTICE`; `renderer/Cargo.toml`;
`renderer/THIRD-PARTY-NOTICES.md`; `renderer/third-party/packages.json` and
`licenses/*.txt`; `java-mod/src/main/resources/fabric.mod.json`;
`docs/LICENSING-2026-12-14.md`; `renderer/tools/gen-third-party-notices.py`.

Findings:

* Root `LICENSE` grants MIT for original work and Apache-2.0 for
  DirectXmod-derived portions; the Java jar/mod metadata already declares
  Apache-2.0 for the combined work.
* The Rust workspace manifest was the one too-narrow statement (`license = "MIT"`).
  A behavioural port of the Apache-2.0-derived C++ oracle cannot claim MIT-only.
* Unicode-3.0 (`unicode-ident` 1.0.27) and Unlicense (`memchr`, `same-file`,
  `walkdir`, `winapi-util`) texts were **already present** in
  `renderer/third-party/licenses/`, pinned by SHA-256, generated into both
  `renderer/THIRD-PARTY-NOTICES.md` and `NOTICE` section 6. No missing text was found.

Changes:

* `renderer/Cargo.toml`: `license = "MIT OR Apache-2.0"`.
* `renderer/third-party/packages.json`: `workspace_licence.declared_in_cargo_toml`
  and `status` updated to the applied state.
* Regenerated with `python renderer/tools/gen-third-party-notices.py --write`
  (only the workspace-SPDX line changed in `renderer/THIRD-PARTY-NOTICES.md` and
  the matching line in `NOTICE`); `--check` passes:
  `OK: 41 registry packages; 4 licence texts; bundle and NOTICE section current`.
  `renderer/Cargo.lock` is unchanged.
* This is an engineering/provenance record, not legal advice; the owner still
  signs the licence decision.

## 2. F3 - dependency-audit gate (allowlist + honest waiver/plan)

Added:

* `renderer/deny.toml` - cargo-deny policy with the complete four-identifier
  licence allowlist (`Apache-2.0`, `MIT`, `Unicode-3.0`, `Unlicense`), no
  licence exceptions, no advisory ignores, `yanked = "deny"`,
  `unmaintained = "workspace"`, `unsound = "workspace"`, wildcard bans denied,
  crates.io-only sources, x86_64-pc-windows-msvc target. The file was parsed as
  TOML on this pass; cargo-deny itself could not validate/run it (tool absent).
* `renderer/tools/check-dependency-policy.py` - stdlib-only offline companion
  gate. It verifies the deny allowlist equals the pinned licence set, the
  41 locked registry packages/checksums/sources match the pin, every elected
  licence is expected, the four canonical texts (incl. Unicode-3.0 and Unlicense)
  match pinned SHA-256, workspace SPDX is `MIT OR Apache-2.0` in both manifest
  and pin, and delegates the deterministic notice check. It prints and records
  `rustsecScanRan=false`; it is **not** a vulnerability scan.
* `factory/cli.py`: `static.release_hygiene` runs that gate in `check-static`
  and in every tier that includes static checks. Factory fixture updated and a
  drift test added (reverting Cargo's dual SPDX expression fails closed).

Tool availability checked: `Get-Command cargo-deny,cargo-audit` found neither;
no cargo-deny/cargo-audit advisory-db cache exists. **No RustSec or cargo-audit
scan was performed. No waiver is claimed to be signed.**

Manual/CI plan (repeat before any public release, on a networked host/CI):

1. Install a pinned cargo-deny release and run from `renderer/`:
   `cargo deny --config deny.toml check advisories bans licenses sources`.
   The advisories check must fetch the RustSec database (do not use a stale
   cache); record cargo-deny version, database commit/freshness, and full output
   as release evidence. Default policy fails on vulnerabilities/unsoundness/yanked
   crates in the workspace and denies unlisted licences/sources.
2. Keep `static.release_hygiene` on every CPU run. It fails closed offline on
   lockfile/pin/allowlist/notices drift even when cargo-deny is unavailable.
3. If the owner releases without step 1, record a written waiver in the release
   record stating explicitly that no RustSec/advisory scan ran; do not merge or
   publish a claim that it did.
4. A future CI job should trigger on `renderer/Cargo.lock` or `renderer/deny.toml`
   changes, run the same pinned command with a fresh database, and publish the
   log as an artifact. No CI configuration was added in this pass.

Result recorded in the code-commit check: see §8 (`static.release_hygiene` pass).

## 3. F5 - Gradle dependency verification metadata

Added `java-mod/gradle/verification-metadata.xml` (106,451 B, SHA-256
`0551034a3b3a859ba805f9bbfe2400fea82370e5c6dd84e3631c86a4bd7de78e`):
Gradle 9.9.3 schema, `<verify-metadata>true</verify-metadata>`,
`<verify-signatures>false</verify-signatures>`, 195 `<component>` entries with
SHA-256 artifacts (JARs and POMs). No local paths or absolute user paths are in it.

Offline assessment and exact sequence:

1. Existing shared cache (`mc-redstone-dx12/.gradle`, the path in the machine-local
   factory env) and JDK 25 toolchain; `gradlew --offline --no-daemon
   --write-verification-metadata sha256 build` **failed in 3 s**: Gradle's
   `detachedConfiguration1` could not resolve cached versions for 8 unique
   modules (`ca.weblite:java-objc-bridge:1.1`,
   `com.google.code.findbugs:jsr305:3.0.2`,
   `com.google.errorprone:error_prone_annotations:2.52.0`,
   `com.google.guava:listenablefuture:9999...`,
   `com.google.j2objc:j2objc-annotations:3.1`,
   `io.netty:netty-transport-native-epoll:4.2.19.Final`,
   `io.netty:netty-transport-native-kqueue:4.2.19.Final`,
   `org.lwjgl:lwjgl:3.4.3`; Gradle reported more repeated causes).
   A plain offline build from the same cache succeeded, so the gap is specific
   to the metadata-writing resolution path.
2. On a host with network, one bootstrap
   `gradlew --no-daemon --console=plain --write-verification-metadata sha256 build`
   succeeded in 29 s, fetched the missing artifacts into the shared cache and
   wrote the metadata above. This was the only online Gradle step.
3. Verification after committing the metadata: `gradlew --offline --no-daemon
   --console=plain --dependency-verification=strict clean build` succeeded in
   11 s on the worktree and in 10 s in the clean checkout. Base jar:
   1,356,411 B, SHA-256 `968bfa0be3442299b1e20e9ca1866ede2fc89b2dce72cf40d9c1b7edee12aabc`.

Conclusion: metadata is safe to commit and is enforced offline once the Gradle
cache is populated. A cold offline machine with an empty cache still needs a
bootstrap (or pre-seeded Gradle cache); that limitation is documented, not hidden.

## 4. F6 - AMD DLL provenance and release-time gate

Existing pins in `docs/DLL-BUNDLE-NOTICES.md` §8 (five files, total
97,176,912 B, versions and SHA-256) already reject wrong binaries in the deploy
script. The gap was that an Authenticode result was recorded in facts/manifest
but was not required to write a release dist.

The edit is in `scripts/deploy-dx12-26.4.ps1`, in the `if ($ReleaseDistDir)` block:
every payload DLL must have `signature == "Valid"` and
`SignerCertificate.Subject` equal to the pinned manifest signer
`CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US`.
This check cannot be waived by `-SkipFfxVerify` for release packaging. Existing
size/SHA-256, total count, and bundle-source checks still run. AMD binaries were
not modified.

Positive evidence from the release-dist run (§7):

```text
ffx payload: 5/5 resolved, 97176912 bytes, 5 match the pinned manifest
release provenance: 5/5 AMD DLLs pinned by size+SHA-256 and Authenticode Valid;
  signer=CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US
```

Independent `Get-AuthenticodeSignature` on all five dist DLLs returned `Valid`
with the same signer. This proves byte provenance/signature identity only; it is
not AMD/legal permission to redistribute (still open in `docs/DLL-BUNDLE-NOTICES.md` §6).

## 5. Rollback kit (AC9 / step 0), archived outside git

Location:
`C:/Users/ShibbityShwab/Documents/deepseek-harness/default-workspace/mc-redstone-dx12-swarm/release-artifacts/rollback-kit/cpp-reference-2026-12-13/`
(91 files, 137,562,885 B; `SHA256SUMS.txt` has 90 lines, all 90 rehash with
0 mismatches; SHA-256 of the sums file
`13fd3ca0b5fd233f103f2771c117aee9066117ccce1c815b904d2986c84b5b27`).
`README.md` and `missing-pngs.txt` in the kit record provenance and gaps.

| Kit item | Verified identity |
|---|---|
| `bin/dx12_mc.dll` | Frozen C++ oracle, 1,942,528 B, SHA-256 `8036c52a2346f7ae135ebc1e8de5585377977f3f68e7148b7c4a648ef5b075ed`; extracted byte-for-byte from the pre-cutover jar |
| `java/DirectXmod-1.6-ourDLL.jar` | Locally found at `mc-redstone-dx12-swarm/multidraw/java-mod/build/libs/`; 2,104,238 B, SHA-256 `fc7c385073ccc18efff4ded64624d4e343676049f153300836d96ac8424e57d6`; embeds the same C++ DLL; older `DirectXmod` identity |
| `java/redstonerender-1.6-cpp-rollback-ourDLL.jar` | Built this pass from the current adapter with the archived C++ DLL via `deploy -DllPath ... -NoLaunch`; 2,162,231 B, SHA-256 `79432da46a47d1f8b7c749b3424d2a2bdb5b766584cf760d721c04dfd05b54d7`; `id=redstonerender`, `name=Redstone Renderer`, `version=1.6`; single embedded DLL is the C++ DLL above. Packaging-only result, not a runtime test. |
| `baseline/baseline-matrix-cpp-2026-12-14.jsonl` | Recovered from git `509a88f:bench/baseline-matrix.jsonl` (`bdf53d7^`); 9 rows, all `build.dllSha256=8036c52a...`; 27,260 B, SHA-256 `c437d6e58ca6dbd46b2b109b3ad3461da2e4e358df19f1b9461544d6fd005594` |
| `jsonl/` + `oracle-pngs/` | 25 C++ JSONLs whose rows record the oracle DLL (plus 25 `.done`), and the 25 PNGs they reference; every copy byte-identical to the source `mc-redstone-dx12/bench/` file (25/25 PNG and 25/25 JSONL hashes verified) |
| `source/cpp-reference-2026-12-13.tar.gz` | Exact tracked source from `git archive` at peeled tag commit `8e07de95a4d1968731a39b8fa951d3b16de3654c`; 105,579,522 B, SHA-256 `e08ea149d315b485931bb159bcf8e2a9ca2d1a214649de2ed2f7217e3add937a` |
| `reports/` | 8 local parity/repro report files copied for context (mixed comparisons, not additional pure oracle captures) |

Missing, explicitly:

* **C++ PDB unavailable locally.** Searches across the workspace/worktrees,
  `.tmp`, `%TEMP%`, and Prism instances found only the Rust
  `renderer/out/dx12_mc.pdb` (11,005,952 B) and unrelated Rust PDBs; no PDB
  matching the 1,942,528-byte C++ DLL was found. The DLL and jar are enough to
  swap the renderer; only offline C++ symbolisation lacks the original PDB.
  Source is preserved by tag + tar; rebuilding the PDB needs MSVC, CMake, Ninja
  and the NVIDIA NGX SDK from the old tree, and is a new build, not the original PDB.
* **Nine PNGs referenced by the old C++ baseline JSONL were not found locally**
  (`matrix-hdr-default-*`; listed in the kit's `missing-pngs.txt`). The JSONL
  itself is preserved. The 25 available oracle PNGs are archived.
* **Rollback runtime swap not executed** (no client launch allowed). Validate a
  C++ DLL swap in a client smoke before relying on rollback; check the loaded
  DLL hash is `8036c52a...`. The current Java adapter keeps the v1 C++ serial
  fallback for ABI v2 (`renderer/docs/ABI.md`).

## 6. Offline install QA (`scripts/qa-install.ps1`)

**PASS: 78 checks, 78 passed, 0 failed, 0 bugs** on run
`2026-12-14 17:47:15` (Asia/Bangkok), no client/launcher running, `-SkipBuild`,
`-NoLaunch`, `-PidScoped`, scratch instances under the worktree `.tmp/`.
Evidence copied into the repository at
[`docs/evidence/release-residuals-2026-12-14/qa-install-summary.json`](evidence/release-residuals-2026-12-14/qa-install-summary.json),
[`qa-install-checks.txt`](evidence/release-residuals-2026-12-14/qa-install-checks.txt)
and [`qa-install-loader-typed-missing-PASS.txt`](evidence/release-residuals-2026-12-14/qa-install-loader-typed-missing-PASS.txt).
Coverage included: pinned bundle 5/5 size+SHA-256+version+Authenticode+notice/
licence/sums/manifest; clean install and upgrade; config/options/save/instance.cfg
preservation; mods-file refusal; locked-DLL rollback; tampered bundle rejection;
wrong-version/wrong-hash DLL rejection; jar `META-INF` notices/licence/manifest;
exactly one embedded `dx12_mc.dll` and zero AMD binaries in the jar; all five
installed AMD DLLs load from `dx12mod/`; typed `DllNotFound`; installed product
DLL `LoadLibraryW` succeeds.

Environment caveats (both real, neither hidden):

1. Two earlier attempts were refused at `PidScoped` preflight because another
   agent's `javaw` was running on `DX12-26.4-factory` (observed pids 16996,
   16920, 16176). I did not kill or touch any unowned process. The QA script
   itself refuses while any javaw/PrismLauncher is running. The final run was in
   the parent-coordinated quiet window.
2. One quiet-window run returned 77/78 because the default loader test
   `a_missing_dll_is_a_typed_error_not_a_panic` calls `create_dir_all` under
   `std::env::temp_dir()`; the inherited short `%TEMP%`
   (`C:\Users\SHIBBI~1\AppData\Local\Temp`) produced OS error 5 Access denied
   for that built test binary. The same binary passed when `TEMP`/`TMP` pointed
   at a fresh writable directory under the workspace `.tmp/qa-sys-temp-...`;
   the final 78/78 run used that setting. This is an environment/test-hygiene
   caveat, not a renderer/install failure; a follow-up could pin a private
   writable temp for the QA child process.

In-client install QA (actual Minecraft `System.load`, provider creation, GUI)
was **not** run; offline QA is not a substitute for that client-lane gate.

## 7. Release-dist lane on the factory bundle

Command shape (run from the worktree; scratch instance root, never the user's
Prism instances or the `DX12-26.4-factory` instance itself):

```powershell
scripts\deploy-dx12-26.4.ps1 -RepoRoot <res-release> `
  -InstanceId res-release-scratch `
  -PrismInstances <release-artifacts>\res-release-prism\instances `
  -SkipBuild -DllSource rust `
  -BundleDir <release-artifacts>\res-release-bundle\fidelityfx-sdk-2.4.0\signedbin `
  -FsrDllDir <release-artifacts>\fsr-source -StageBundle `
  -ReleaseDistDir <release-artifacts>\dist-res-release-20261214\redstonerender-1.6 `
  -NoLaunch -PidScoped -ClientStateFile <scratch>\client-state.json
```

Result: **exit 0**, no client launch, scratch instance installed and verified:

```text
ffx bundle staged: 5 files, 97176912 bytes
ffx payload: 5/5 resolved, 97176912 bytes, 5 match the pinned manifest
release provenance: 5/5 AMD DLLs pinned by size+SHA-256 and Authenticode Valid;
  signer=CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US
jar packaged: 2562578 bytes  sha256=23a915761538f1a2
install: verified 11 file(s) against the staged payload; 11 replaced, 0 removed
release dist: files=18  sums=17  bytes=102993546
```

Independent verification (full output in
[`release-dist-verify.txt`](evidence/release-residuals-2026-12-14/release-dist-verify.txt),
sums in [`release-dist-SHA256SUMS.txt`](evidence/release-residuals-2026-12-14/release-dist-SHA256SUMS.txt)):

* 17/17 `SHA256SUMS.txt` entries recompute with 0 mismatches; 18 files,
  102,993,546 B; root sums SHA-256 `240b2860b11f19e61ae498205492c95ca89913d1b4fc460d0d2c2847321c1641`.
* Repro jar: 2,562,578 B, SHA-256
  `23a915761538f1a29f0e0d6f0d3883ac74f34c9734232c626122831d232f7bd4`;
  exactly one `dx12_mc.dll` entry (3,051,520 B, SHA-256
  `57024131a6ed10dedb20a87d1b84ba3df8f58d8e3fe153323db6be7561789f09`),
  zero `amd_fidelityfx*` entries, `fabric.mod.json` `id=redstonerender`,
  `version=1.6`; embedded DLL equals `dist/dx12mod/dx12_mc.dll` and
  `renderer/out/dx12_mc.dll`.
* Manifest: `dx12McDll.source=rust`, same DLL hash; all 5 AMD payload entries
  `source=bundle`, sizes/SHA-256 equal the pin; all 5 dist DLLs have
  `Get-AuthenticodeSignature` `Valid` with the pinned AMD signer.
* Root `LICENSE` and `NOTICE` are byte-identical to the repo files
  (SHA-256 `48fae6b6...` / `cb8b5f30...`); `FIDELITYFX-MANIFEST.json` SHA-256
  `f3f201b6ea48364eb9e1f565fbf4eeba654b3446174e8bf286669bcb5256a14d`.
* The release dist was not published or signed; deterministic archive bytes are
  still not guaranteed (`generatedAtUtc` in the manifest and path-dependent DLL
  debug info; see §8).

## 8. Clean-checkout CPU verification at `9576cda`

Detached worktree `mc-redstone-dx12-swarm/res-release-clean` at
`9576cdaf65e872258addc69ad314db80c717ed7d`, `git status --porcelain` empty
before and after all runs. Machine-specific toolchains passed via environment
(DXC x64, JDK 25, Gradle JRE 25, shared Gradle cache, pinned AMD bundle).

| Gate | Result |
|---|---|
| `scripts/build-renderer.ps1 -RequireBundle` | **exit 0**; `ffx bundle: 5/5 pinned SDK 2.4.0 files, 97176912 bytes, notice+licence present`; `Finished release profile in 18.50s`; `renderer/out/dx12_mc.dll` **3,051,520 B**, SHA-256 `efa233e059279d5ce8445d982fef308f42cbc7f7ce4c370feb8f9cdf27dce516` |
| `scripts/test-renderer.ps1` | **exit 0**; 39 test targets, **650 passed, 0 failed, 61 ignored** (the ignored ones are the documented `#[ignore]` GPU probes) |
| `factory/cli.py run start --tier unit` -> wait -> report | **`RUN-20261214-174949-fad2f3`**, verdict **pass**, 23 checks: 22 pass, 1 warn (`static.context_budget` 89,667 chars > 80,000, pre-existing), 0 fail |
| `factory/cli.py check-static --json` | **exit 0**, 20 checks, 0 fail, 1 context-budget warn; `static.release_hygiene` pass and `rustsecScanRan=false` |
| `java-mod` `gradlew --offline --no-daemon --dependency-verification=strict clean build` | **exit 0**, `BUILD SUCCESSFUL in 10s`; base jar 1,356,411 B, SHA-256 `968bfa0be3442299b1e20e9ca1866ede2fc89b2dce72cf40d9c1b7edee12aabc` |
| `gen_abi.py --check` | **exit 0**: `java=198 exports=199 manifest=200 orphans=2 implemented=141 stubs=59 unaccounted=0 signatures=198 cpp_sigs=0 cpp_sig_exceptions=1 additions=1 names=dx12DrawIndexedBatch mode=v2 doc=fresh regen=safe cpp_sources=0` |
| `gen_abi.py --verify-dll renderer/out/dx12_mc.dll` | **exit 0**: `expected=200 actual=200 missing=0 extra=0 additions=1` |
| `stub_audit.py --json` | **exit 0**: 200 exports, 141 implemented, 59 stubs, 59 intentional, 0 unaccounted |
| `gen-third-party-notices.py --check` | **exit 0**: `OK: 41 registry packages; 4 licence texts; bundle and NOTICE section current` |
| `check-dependency-policy.py` | **exit 0**: allowlist/lock/pins/workspace SPDX/notices pass; `NOT a RustSec advisory scan` |

Same gates on the development worktree before commit: build exit 0, DLL
**3,051,520 B** SHA-256
`57024131a6ed10dedb20a87d1b84ba3df8f58d8e3fe153323db6be7561789f09`;
cargo 650/0/61; 32 factory unit tests OK; static 20/0; ABI 200/200. Both builds
have the same size but different hash; the release build embeds path-dependent
debug info and is **not bit-reproducible across checkout paths**. The release
dist in §7 was built in `res-release` (worktree) at the same code commit; a clean
checkout rebuild produces `efa233e0...`. Treat DLL hashes as run-specific and
record the publish build; do not claim reproducible binary bytes.

## 9. Release base note

Literal git branch `main` in this repository is still
`8e07de95a4d1968731a39b8fa951d3b16de3654c`, the frozen C++ oracle / annotated tag
`cpp-reference-2026-12-13`; it has no `renderer/Cargo.toml` and must **not** be
used as the Rust release tree. The Rust line is `redstone-render`. At branch
start it was `a954704dcd0dce1b23e7d057e689e4af03cff1cb`; during this concurrent
session it was observed to advance to `b0f18b5` by another workstream, which is
not included in this branch. This branch is based on `a954704`.

The publish base must be an **owner-frozen commit (preferably an annotated,
signed tag) containing this branch on the post-cutover Rust line**; record its
full hash and verify `git merge-base --is-ancestor a954704 <publish-base>` and
that `git rev-parse <publish-base>^{commit}` is not literal `main` (`8e07de9`).
No tag or merge was created by this pass; the owner still names the release base.

Also note: `bench/baseline-matrix.jsonl` at `a954704` is already the Rust
baseline (`runTag=rust-baseline`, 10 rows, all DLL `78588c2a...`, added in
`bdf53d7`), so old §6 item 13's "still C++ baseline" text is stale; the C++ JSONL
recovered from `509a88f` is archived in the rollback kit for reference.

## 10. Reporting block

```text
Files changed: renderer/Cargo.toml, renderer/third-party/packages.json,
               renderer/THIRD-PARTY-NOTICES.md, NOTICE, renderer/deny.toml,
               renderer/tools/check-dependency-policy.py, factory/cli.py,
               factory/tests/test_cli.py, java-mod/gradle/verification-metadata.xml,
               scripts/deploy-dx12-26.4.ps1; docs/evidence/release-residuals-2026-12-14/*;
               docs/RELEASE-RESIDUALS-2026-12-14.md; W7-FINAL-CANDIDATE and
               LICENSING pointers. Rollback kit is outside git under
               release-artifacts/rollback-kit/cpp-reference-2026-12-13 (91 files).
Mechanism:     9576cda (code+gates); static.release_hygiene pass with
               rustsecScanRan=false; release provenance gate printed 5/5 valid
               pinned-signer Authenticode; clean unit run RUN-20261214-174949-fad2f3;
               offline strict Gradle clean build pass.
Effect:        F4 applied (Cargo dual SPDX, 41/41 packages, 4 texts);
               F3 allowlist+offline gate (no RustSec claim);
               F5 metadata 195 components + offline strict build pass;
               F6 release gate pass 5/5; rollback kit
               91 files/137,562,885 B with 90/90 hashes;
               QA 78/78; release dist 18 files/17 sums/102,993,546 B;
               clean checkout 650 tests/20 static checks/200 ABI exports.
Regression:    no shipped default changed; 650 passed/0 failed/61 ignored;
               20 static checks fail=0 (1 context-budget warn); ABI 200/200,
               141 implemented/59 stubs/0 unaccounted; notices/policy pass;
               factory unit pass 22 pass+1 warn. No GPU/client run.
Default:       all shipped defaults unchanged; PSO cache remains opt-in off,
               RT-depth switches remain opt-in off, LOD remains off by default.
Open:          owner/AMD legal; code signing; RustSec/cargo-deny scan or waiver;
               official SDK 2.4.0 archive; C++ PDB + 9 baseline PNGs absent;
               rollback runtime swap; in-client install QA; owner-frozen publish
               commit/tag; existing §6.1 owner decisions (dynamic residual, LOD,
               820 policy, mask baseline, SEH waiver, ABI v2 ratification).
```
