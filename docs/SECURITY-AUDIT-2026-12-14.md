# Security audit — dependencies and supply chain (2026-12-14)

Status: **read-only audit**. This document is the only write. No dependency, SDK, script,
default, generated file or binary was added or changed, and no client/GPU was launched.

| | |
|---|---|
| Audit base | `swarm/security` @ `a935522` (2026-12-14 12:45 +0700) — this worktree |
| Integration cross-check | `redstone-render` @ `5507f90` (2026-12-14 12:57 +0700). The branch is moving; findings name the function/symbol as well as the line, and the snapshot is stated per finding |
| Toolchain | `cargo 1.100.0`; `renderer/rust-toolchain.toml` pins `1.100.0` + `x86_64-pc-windows-msvc`; JDK 25; Gradle 9.9.3 |
| Scope | `renderer/Cargo.toml` + `Cargo.lock`; `java-mod` Gradle build/plugin/wrapper; JS/npm; native DLL provenance + Authenticode; build scripts that fetch or execute binaries; release/deploy copy paths |
| Out of scope | Runtime memory-safety/code review, Minecraft/Fabric API correctness, parity/visual gates, live-client behaviour (another lane owns those) |

## 0. Verdict

**Top risks**

| # | Risk | Severity | Blocks W7? |
|---|---|---|---|
| F1 | The Rust build embeds three HLSL files from `native/shaders/`; W7 deletes `native/` -> `cargo build --locked` fails | **High** (build blocker) | **Yes** for the cutover commit; fixed by `swarm/w7-dryrun` `08ae875` (R100 moves) |
| F2 | The integration release/deploy path reads the AMD licence from `native/third_party/fsr4/...`; W7 deletes it -> deploy throws before packaging | **High** (deploy blocker) | **Yes** when W7 is merged on top of `92ff22b`; ~2-line repoint |
| F3 | No automated dependency-audit gate exists: `cargo-audit`/`cargo-deny` are not installed, no RustSec DB, no CI, no `deny.toml`/`about.toml` | Medium | No — but W7 step 8 currently cannot claim "audited" |
| F4 | No Rust third-party notice bundle (`Unicode-3.0` text missing, no `THIRD-PARTY-NOTICES`), and `license = "MIT"` conflicts with the Apache-2.0-derived Rust port / Apache-2.0 jar metadata | Medium | No — it is a W7 step-8 release gate, not a deletion gate |
| F5 | Gradle resolves a build plugin, Minecraft/Fabric artifacts and test-only JUnit (EPL-2.0) with exact versions but **no dependency verification, no lockfiles, no license gate** | Medium | No (the Java build is unchanged by W7) |
| F6 | AMD DLL provenance: unverified copy/search path on the audit base; the integration branch adds a pinned hash manifest, but Authenticode is recorded not gated and the pin for two files is still an instance observation | Medium (base) / Low (integration) | No — release hardening |
| F7 | The native loader falls back to a **bare file name on the system search path** (CWD included) for the five FSR DLLs and `dxcompiler.dll`, and nothing verifies the loaded image | Medium | No — hardening, shipped behaviour |

**No critical finding and no malicious/tampered dependency was found.** The Rust lockfile is
complete (41/41 registry checksums, no git sources), and the five AMD DLLs on this machine have
`Valid` Authenticode signatures from AMD (evidence in §2.4).

**W7 answer (short).** Two *mechanical* W7 blockers exist and both have known fixes (F1/F2); they
are not reasons to cancel W7. Separately, W7 cannot be declared complete (step 10) until the W7
step-8 release-provenance gates (F3/F4, plus the open AMD legal caveat in
`docs/DLL-BUNDLE-NOTICES.md` §6) are closed or explicitly waived. F5/F7 and the Low/Info items do
not block the cutover.

---

## 1. What was checked (method)

Everything below was run on the audit base, then re-checked against the integration branch where
noted. Commands are reproducible; results are in §7.

| Check | Result |
|---|---|
| `cargo metadata --locked --offline` | exit 0; **50 packages = 9 workspace + 41 registry** |
| Registry sources in `Cargo.lock` | 41/41 `registry+https://github.com/rust-lang/crates.io-index`; **0 git/path external** |
| `Cargo.lock` checksums | **41/41** registry packages have a `checksum`; 0 missing |
| Locked build | `scripts/build-renderer.ps1` passes `--locked` when `Cargo.lock` exists (it does): base `:42`, integration `:110` |
| Declared licences | 0 strong-copyleft; all Rust packages permissive (table in §2.1) |
| Duplicate crate versions | `syn` 2.0.119 + 3.0.10; `windows-link` 0.2.1 + 0.101.0 (expected; §3 F12) |
| `cargo audit` | **not installed** (`error: no such command: audit`); no `~/.cargo/advisory-db` |
| `cargo deny` | **not installed** (`error: no such command: deny`); no `deny.toml`/`about.toml` in repo |
| Gradle wrapper | `distributionSha256Sum=4f2135b7...e4b` pinned; wrapper JAR tracked (`sha256 d3b261c2...`) |
| Gradle dependency verification / locking | **absent** (`gradle/verification-metadata.xml` does not exist; no `*.lockfile`) |
| JS/npm | **none** (`package.json`, lockfiles: zero matches) |
| Tracked binaries | no `*.dll`; one `gradle-wrapper.jar` + 9 tracked `.asm`/`.dxil` scratch files (§3 F12) |
| Build scripts that download | **none**; the only network fetches are package managers + `scripts/specs.py` (docs, pinned refs/hashes) |
| AMD DLLs | 5/5 `Valid` AMD Authenticode, hashes match `docs/DLL-DISTRIBUTION.md` §2 and the integration branch's `docs/DLL-BUNDLE-NOTICES.md` §2 (§2.4) |
| `dx12_mc.dll` | `NotSigned` (expected for a dev build; §3 F11) |
| Unsafe execution patterns | no `Invoke-Expression`/`IEX`/download-execute; one `subprocess.run(..., shell=True)` in a dev tool (§3 F10) |
| CI / security policy | no `.github/`, no GitLab/Jenkins config, no `SECURITY.md` (§3 F13) |

**Offline limitation.** The Rust advisory scan is a written review plus lockfile/checksum
verification, not a RustSec scan: the tool and its database are unavailable on this host. That is
recorded as F3, not glossed over. Likewise, Gradle was not resolved here (to avoid downloading into
a new worktree); the JUnit licence metadata in §2.2 comes from the existing repo-local
`GRADLE_USER_HOME` cache POMs.

---

## 2. Inventory

### 2.1 Rust (`renderer/`)

`renderer/Cargo.toml` is a 9-crate workspace; `renderer/Cargo.lock` (version 4) pins 41 registry
packages. All 41 declare permissive expressions:

| Declared expression | Count | Packages |
|---|---:|---|
| `MIT OR Apache-2.0` | 33 | `cc`, `cfg-if`, `find-msvc-tools`, `jni`, `jni-macros`, `jni-sys`, `jni-sys-macros`, `log`, `proc-macro2`, `quote`, `rustc_version`, `semver`, `shlex`, `simdutf8`, `syn` (2.0.119, 3.0.10), `thiserror`, `thiserror-impl`, the `windows-*` 0.101 crates, `windows-link` (0.101.0, 0.2.1), `windows-sys` |
| `MIT` | 2 | `bytes`, `combine` |
| `Apache-2.0 OR MIT` | 1 | `simd_cesu8` |
| `Unlicense OR MIT` | 2 | `memchr`, `winapi-util` |
| `Unlicense/MIT` | 2 | `same-file`, `walkdir` |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 1 | `unicode-ident` |

Runtime-facing crates are `jni`, `thiserror`, `windows`; `cc` is a build-only dependency used to
compile `renderer/crates/ffx/shim/ffx_guard.cpp`. There is **no copyleft** dependency in the Rust
graph and no C-linked third-party library other than the Windows SDK/D3D12/`d3dcompiler_47.dll`
imports and the runtime-loaded `dxcompiler.dll`/AMD FidelityFX DLLs.

Build scripts in the locked graph: `jni` (link flags), `jni-macros`, `thiserror`, `proc-macro2`,
`quote` (version/probe only). They inspect the environment and probe `rustc --version`; none
downloads content or runs an arbitrary command (checked against the local registry sources; §7).
Only the workspace's own build scripts execute compilers (`cc`, `dxc`).

**Unmaintained-crate check.** No crate in the graph is known to be abandoned from its version line;
the only low-activity entry is `rustc_version 0.4.1` (build-only, via `jni-macros`), a small stable
helper. This could not be confirmed against RustSec's `unmaintained` advisories offline; F3 records
the missing database. `walkdir`/`same-file`/`winapi-util` and `cc` are actively released lines.

The workspace itself has two build scripts that execute tools at build time:

* `renderer/crates/ffx/build.rs` — `cc` compiles `ffx_guard.cpp`; `dxc.exe` compiles `mv_cs.hlsl`.
* `renderer/crates/shaders/build.rs` — `dxc.exe` compiles the shader catalog (missing DXC is a
  warning + empty artifact table, not a failure).

`scripts/build-renderer.ps1` passes `--locked`, so a manifest change that is not reflected in
`Cargo.lock` fails the release build instead of silently resolving new versions.

### 2.2 Gradle (`java-mod/`)

| Item | Value | Pin state |
|---|---|---|
| Build plugin | `net.fabricmc.fabric-loom:1.19.7` (`build.gradle:2`) | exact version, resolved from the Gradle Plugin Portal (`settings.gradle`) |
| Minecraft | `com.mojang:minecraft:26.4` (`gradle.properties`) | exact version; Loom downloads/remaps it |
| Loader | `net.fabricmc:fabric-loader:0.20.1` | exact version |
| Fabric API | `net.fabricmc.fabric-api:fabric-api:0.169.2+26.4` | exact version |
| Tests (integration only) | `org.junit.jupiter:junit-jupiter:5.11.4` (`build.gradle:43`), `org.junit.platform:junit-platform-launcher:1.11.4` (`:45`) | exact versions; **test-only** (resolved on first test run) |
| Repositories | Maven Central; `https://maven.fabricmc.net/`; Gradle Plugin Portal | HTTPS; no `mavenLocal()` |

The integration branch adds the two JUnit coordinates in `632e38b`
(`redstone-render` `build.gradle:43,45`) for `java-mod/src/test/.../Dx12ConfigDefaultsTest.java`.
From the existing repo-local Gradle cache POMs: the JUnit Platform/Jupiter 5.11.4 modules are
**EPL-2.0**; `opentest4j:1.3.0` and `apiguardian-api:1.1.2` are Apache-2.0. They are test-only and
are not packaged into the mod jar, but they are a **new weak-copyleft family** that the current
licence review (which is Cargo-only) does not mention. Record it in the release/licence inventory or
document why it is out of scope.

### 2.3 JS/npm

None. No `package.json`, no npm/pnpm/yarn/bun lockfile, no `node_modules` in git. Nothing to audit.

### 2.4 Native binaries

Nothing under `*.dll` is tracked (`git ls-files '*.dll'` empty; `.gitignore:10`). The five AMD
FidelityFX DLLs are external to git and to the jar, and are the ones the loader consumes:

| Deployed name | FileVersion | Bytes | SHA-256 | Authenticode |
|---|---|---:|---|---|
| `amd_fidelityfx_dx12.dll` | 2.3.0.4555 | 39,184 | `e2191d3c...1ecb` | `Valid`, `CN=Advanced Micro Devices, O=Advanced Micro Devices, S=California, C=US` |
| `amd_fidelityfx_upscaler_dx12.dll` | 4.1.2.4555 | 57,664,272 | `aad4fccc...4ace` | same signer, `Valid` |
| `amd_fidelityfx_denoiser_dx12.dll` | 1.2.1.4555 | 8,993,552 | `4ca5182d...853c` | same signer, `Valid` |
| `amd_fidelityfx_framegeneration_dx12.dll` | 4.0.2.4555 | 29,679,376 | `e6843252...bb6` | same signer, `Valid` |
| `amd_fidelityfx_radiancecache_dx12.dll` | 0.9.0.4555 | 800,528 | `c87394eb...8f50` | same signer, `Valid` |

Total 97,176,912 bytes. These are exactly the hashes in `docs/DLL-DISTRIBUTION.md` §2 and (on the
integration branch) `docs/DLL-BUNDLE-NOTICES.md` §2. The same values appear in the factory
instance's `dx12mod/SHA256SUMS.txt` and `FIDELITYFX-MANIFEST.json`.

**Observed drift in the shared factory instance (not a repository defect):** the manifest generated
at `2026-12-14T05:53Z` records `dx12_mc.dll` = 3,112,960 B / `96c21e30...` source `rust`, but the
file currently in `dx12mod/` is the **frozen C++ oracle** (1,942,528 B, `8036c52a...`,
`NotSigned`; the same hash as `docs/W7-CUTOVER-PLAN.md` §1). The AMD DLL rows still match. That is
exactly why the release checklist must regenerate/verify `SHA256SUMS` rather than trust a directory
listing (§3 F6).

### 2.5 Downloads and executed binaries

* No script in `scripts/`, `factory/` or `java-mod/` downloads a binary. `grep` for
  `Invoke-WebRequest|Invoke-RestMethod|Start-BitsTransfer|DownloadFile|WebClient|Expand-Archive`
  over `*.ps1` returns **zero** matches; `build.gradle`/`settings.gradle` only name Maven URLs.
* The only downloads at build time are the package managers: Gradle wrapper (SHA-256 pinned), Loom
  (Maven), Cargo (crates.io checksums). The AMD DLLs and the FSR SDK are copied from a local
  directory; the user-facing `README.md:100-103` (base branch) tells the user to fetch them from
  AMD with no URL/hash, which the integration branch's bundle doc supersedes.
* `scripts/specs.py` fetches documentation and metadata at dev time. It is the one networked tool
  in the tree; it pins refs, records SHA-256, and verifies the Mojang version-JSON SHA-1 on the
  online pass (`scripts/specs.py:752-756`, `:1041-1092`). It does not download binaries and is not
  on a build/release path. No action.
* External executables on the build path (`cargo`, `rustc`, `dxc`, `cl`, `link`, `cmake`, `ninja`,
  `gradle`, `java`) are resolved from PATH/env; only some versions are pinned (§3 F9).

---

## 3. Findings

Severity: **High** = W7/build blocker or release-integrity break; **Medium** = build-time
supply-chain exposure or release-compliance gap; **Low** = defence-in-depth/dev tooling;
**Info** = accuracy/process.

### F1 — High — the Rust build depends on the tree W7 deletes

**Evidence (a935522).** `renderer/crates/shaders/build.rs:95,110,126` compile
`<repo>/native/shaders/rt_lighting.hlsl` and `rt_reflections.hlsl`;
`renderer/crates/shaders/build.rs` also compiles
`<repo>/native/shaders/rt_sun_cone_shadow.hlsl`; `renderer/crates/shaders/src/catalog.rs:357-360`
`include_str!("../../../../native/shaders/rt_*.hlsl")` embeds the same three files.
`native/shaders/` contains exactly those three (plus `nrc_gi.hlsl`) and W7 step 7 is
`git rm -r native/` (`docs/W7-CUTOVER-PLAN.md:357`). The W7 plan's only shader row is the
`static.hlsl_embed_drift` factory check (`docs/W7-CUTOVER-PLAN.md:86`); the **build dependency is
not listed**, so the plan as written would delete the build inputs.

The same is true on `redstone-render` @ `5507f90` (`build.rs:99,114,130`;
`catalog.rs:366-368`), i.e. the current integration branch still has this shape.

**Impact.** After `git rm -r native/`, `cargo build --release --locked` fails at `include_str!`
(build script may fail earlier). W7 step 7 must not be committed without this move.

**Fix (already implemented on a branch).** `swarm/w7-dryrun` `08ae875` (2026-12-14 12:53) moves the
three files `R100 native/shaders/{rt_sun_cone_shadow,rt_lighting,rt_reflections}.hlsl ->
renderer/crates/shaders/hlsl/...` and updates `build.rs`, `catalog.rs`, `lib.rs` and the tests to use
the crate-local paths and to skip oracle comparisons when the frozen tree is absent. Land that
commit (or the same move) **before** W7 step 7. Verification after the move:

```powershell
git grep -n 'native/shaders' -- renderer/crates/shaders   # must be only historical comments
cargo test --locked -p redstone-shaders --manifest-path renderer/Cargo.toml
```

Keep the pinned source hashes with the moved files: the current tamper-evidence is
`renderer/crates/shaders/tests/catalog.rs:91-102` (sun-cone SHA-256), `:206-260` (RR literals),
`:262-326` (NRC copy/header hashes), `:395-417` (catalog vs generated-header snapshot), plus the
`HeaderSync::InSync` tripwire in `renderer/crates/shaders/src/catalog.rs:1360-1391`; the pinned
constants are `catalog.rs:398,425,448,470-471`. The dry-run preserves them; do not drop them while
moving.

### F2 — High — the integration deploy/release path reads the AMD licence from `native/`

**Evidence (`redstone-render` @ `5507f90`, introduced by `92ff22b`).**
`scripts/deploy-dx12-26.4.ps1:208`:

```powershell
$sdkLicencePath = Join-Path $repo 'native\third_party\fsr4\LICENSE-FidelityFX-SDK.md'
if (-not (Test-Path -LiteralPath $sdkLicencePath)) { throw "missing AMD licence text: ..." }
```

This is top-level code: every deploy/package run reads it, and `-StageBundle` copies it into the
bundle. W7 deletes `native/`, so the deploy throws **before** packaging. `swarm/w7-dryrun` predates
`92ff22b`, so its `renderer/LICENSES/AMD-FIDELITYFX-SDK.md` (the natural new home) is not wired into
the deploy script. `docs/DLL-BUNDLE-NOTICES.md:5,92,114,124` still name the old path as the licence
basis.

**Impact.** W7 merged on top of `92ff22b` cannot deploy or stage a release bundle; the failure is a
clean throw, not silent corruption.

**Fix.** In the W7 commit, repoint `$sdkLicencePath` to
`renderer/LICENSES/AMD-FIDELITYFX-SDK.md` (or keep a copy under `renderer/` and reference it), and
update the doc references to say "originally `native/third_party/fsr4/...`, moved at W7". Verify
with `deploy-dx12-26.4.ps1 -StageBundle -NoLaunch` and `-ReleaseDistDir` on a machine with the
bundle staged. This is a ~2-line code change plus the doc references; it is High only because it is
a hard stop in the release path.

### F3 — Medium — there is no automated dependency-audit gate (offline evidence)

**Evidence.** `cargo audit --version` and `cargo deny --version` both fail with
`error: no such command`; `cargo --list` has no `audit`/`deny`; `~/.cargo/advisory-db` is absent.
The repo has no `.github/`, no CI configuration, no `deny.toml`, no `about.toml`, and no factory
`static.*` check for dependency hashes/advisories: the twelve `static.*` checks cover scripts,
scenes, sensors, context budget and spec pins (`static.scripts_present`, `static.spec_pins`, ...),
not the dependency graph. `docs/W7-CUTOVER-PLAN.md:378` already records
"`cargo deny check licenses` ... it is **not** installed on this host as of 2026-12-14".

**Impact.** Nothing will fail when a crate gains a RustSec advisory, a `cargo update` pulls a
malicious version, or a licence expression changes. Today the lockfile is clean; tomorrow it can
drift silently. The W7 step-8 provenance sign-off currently depends on a human remembering.

**Fix (owner-gated — it adds tooling).** Pick one and record the decision:

1. Install `cargo-audit`/`cargo-deny` once (network + toolchain change: owner gate
   `factory/policy.json:71-74` "dependencies-and-sdks"), then add a `factory` unit-tier check that
   runs `cargo deny check advisories licenses` offline against a vendored advisory DB; or
2. run them in a CI container (no CI exists today); or
3. write an explicit waiver in `docs/STATUS.md` saying the audit is manual and re-run each release.

A minimal `deny.toml` allowlist for this tree: `MIT`, `Apache-2.0`, `BSD-2-Clause`,
`BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Unlicense`, `Zlib`; deny unknown registries/git sources.
Do not add dependencies to the shipped graph for this; these are dev tools.

### F4 — Medium — Rust licence/notice and metadata gaps

**Evidence.**

* `renderer/Cargo.toml:19` declares `license = "MIT"` for the workspace, but the Rust renderer is a
  behavioural port of the Apache-2.0-derived C++ oracle (`LICENSE:27-40` says MIT covers "new code
  that is not copied or translated from upstream-derived code"; `NOTICE:68-74` admits no
  file-by-file header pass; `docs/PROVENANCE.md` Q2). The jar declares `Apache-2.0`
  (`java-mod/src/main/resources/fabric.mod.json:14`). The three statements are not reconciled.
* No `THIRD-PARTY-NOTICES`, `LICENSES/`, `about.toml` or equivalent exists under `renderer/` on
  either snapshot; `unicode-ident` (`(MIT OR Apache-2.0) AND Unicode-3.0`) requires the Unicode-3.0
  text, which is not in the tree (`docs/PROVENANCE.md` Q7).
* `walkdir`/`same-file`/`winapi-util`/`memchr` are `Unlicense OR MIT` / `Unlicense/MIT`: the
  distributor must elect and ship one text.

**Impact.** Apache-2.0 §4 notice obligations and the MIT/Apache/Unicode notice obligations are not
yet dischargeable from the repository; W7 step 8 explicitly owns this. It is a release gate, not a
cutover-execution gate.

**Fix.** Generate a deterministic notice bundle from `Cargo.lock` (`cargo-about` or
`cargo-deny` output) and ship it in the release (`META-INF/` in the jar and the release root), with
the Unicode-3.0/Unlicense/MIT/Apache texts. Reconcile the workspace licence statement (`MIT` vs
`MIT OR Apache-2.0` for the Apache-derived portions) and record the decision in `NOTICE`/`STATUS`.
Do this before the owner signs off W7 step 8 (or waive it in writing).

### F5 — Medium — Gradle build inputs are version-pinned but not integrity-verified

**Evidence.** `java-mod/build.gradle:2` pins Loom `1.19.7`; `gradle.properties` pins
`minecraft=26.4`, `loader=0.20.1`, `fabric-api=0.169.2+26.4`; the integration branch adds
`junit-jupiter:5.11.4` and `junit-platform-launcher:1.11.4` (`build.gradle:43,45`). There is **no**
`gradle/verification-metadata.xml`, no dependency locking, and no license task. The wrapper
distribution is SHA-256 pinned (`java-mod/gradle/wrapper/gradle-wrapper.properties:4`:
`4f2135b7...b1e4b`) and the 43,462-byte `gradle-wrapper.jar` is tracked
(`sha256 d3b261c2...0bdd`) — those two are the good controls. Maven artifacts are trusted by
HTTPS/repository only; Gradle verifies Maven checksums only when dependency verification is on.

**Impact.** A compromised Maven Central/Fabric/Plugin-Portal artifact or plugin (build-time code
execution in the Gradle daemon) would be accepted. This is the default Gradle posture, not a
regression, but it is the one build lane with no cryptographic pin.

**Fix.** Enable verification for at least the plugin and the Fabric/Mojang artifacts:

```powershell
cd java-mod
.\gradlew.bat --write-verification-metadata sha256 help
# review the generated gradle/verification-metadata.xml, then:
.\gradlew.bat --verify-metadata build --no-daemon
```

Loom's Minecraft artifact set changes with the game version, so scope the metadata (plugin + Maven
coordinates) or regenerate it on a MC bump and record that in `AGENTS.md`. Record the JUnit
(EPL-2.0) test-only family in the licence inventory, or state in the release notes that tests are
not distributed.

### F6 — Medium on the audit base / Low on integration — AMD DLL provenance enforcement

**Audit base (a935522).** `scripts/deploy-dx12-26.4.ps1:213-238` copies the five `amd_fidelityfx_*`
files with `Copy-Item`; `scripts/common.ps1:187-208` searches `-FsrDllDir` / env /
`native\runtime` / `tools\fsr-sdk-2.4\signedbin` / legacy `.tmp` dirs; there is **no**
`Get-AuthenticodeSignature`, no `Get-FileHash` comparison, and no pinned version. The native loader
does not verify either (`docs/DLL-DISTRIBUTION.md:167-170` states this plainly). A wrong-version or
tampered file in any searched directory is installed and loaded.

**Integration (`redstone-render` @ `5507f90`, `92ff22b`).** The gap is largely closed:
`docs/DLL-BUNDLE-NOTICES.md` is the canonical pinned record (versions/sizes/SHA-256 + AMD notice);
`scripts/deploy-dx12-26.4.ps1:136-152` parses it, `:172-198` hashes each file (size + SHA-256) and
captures the Authenticode status/signer, `:281-286` **throws** on a bundle mismatch, and
`:313-320` requires 5/5 verified for `-ReleaseDistDir`. `scripts/build-renderer.ps1:34-88` adds
`-VerifyBundle`/`-RequireBundle`, and the release QA checklist (`docs/DLL-BUNDLE-NOTICES.md` §7)
covers Authenticode and `SHA256SUMS` verification. This is the right design.

**Residuals.** (a) The Authenticode result is **recorded, not gated**: the manifest row says
`signature: Valid` but the staging/release code only compares size+SHA-256; a hand-edited pinned
manifest would pass. (b) Non-bundle installs (`kind = 'search'` or an existing `dx12mod` copy) only
warn unless `-StrictFfxVerify`; a dev deploy can install an unverified DLL. (c) The pinned hashes
for `upscaler` and `framegeneration` are instance observations, not cross-checked against the
official SDK archive (documented caveat in `docs/DLL-BUNDLE-NOTICES.md` §2/§6); the two files do
verify AMD-signed today, which mitigates it. (d) The `dx12mod` manifest/sums are not auto-verified
before launch — the factory instance already shows a stale manifest (§2.4).

**Fix.** In `Get-Dx12FfxFacts`, make `-StageBundle`/`-ReleaseDistDir` **fail** when
`Status -ne 'Valid'` or the signer subject does not contain `Advanced Micro Devices`; add the
`-StrictFfxVerify` behaviour to the release lane by default; add a `doctor`/release check that
re-hashes `dx12mod` + parses `SHA256SUMS.txt`; and obtain the official SDK 2.4.0 archive to confirm
all five hashes before the first public release. Keep hash-pinning as the primary control (it also
protects against a wrong-manifest/signature-substitution case).

### F7 — Medium — native load order can pick up a same-named DLL from CWD/PATH

**Evidence.** `renderer/crates/ffx/src/loader.rs:141-187` builds candidates in this order: env dir
(`DX12_FSR4_DLL_DIR`/`DX12_NRC_DLL_DIR`/`DX12_FG_DLL_DIR`), the module directory, then the **bare
file name** (`CandidateKind::SystemPath`, `absolute: false`, `:179-184`). `:199-227` tries each with
`LoadLibraryW` (`:1043`). `renderer/crates/rt/src/dxr/dxc.rs` does the same for `dxcompiler.dll`:
`:549` `LoadLibraryExW(..., LOAD_WITH_ALTERED_SEARCH_PATH)` for an explicit path, then
`:557-564` `LoadLibraryW("dxcompiler.dll")` on the system search path. Neither crate calls
`SetDefaultDllDirectories`/`SetDllDirectory`; a code grep for either symbol is empty (the only
`WinVerifyTrust` mention is `docs/DLL-DISTRIBUTION.md:167`, which records that it is absent; the
frozen C++ oracle behaves the same, `docs/DLL-DISTRIBUTION.md` §3.4). The cargo build's `dxc.exe`
probe has the same PATH-first shape
(`renderer/crates/shaders/build.rs` discovery order; `renderer/crates/ffx/build.rs:66-100`).

**Impact.** On a clean install the loader directory normally contains the five FSR DLLs, so the
bare-name fallback is rarely reached for FSR; `dxcompiler.dll` is *not* deployed, so the runtime DXR
smoke path falls through to the system search path by design. `LoadLibraryW` default search order
includes the current working directory (the Minecraft instance `.minecraft` directory) and PATH,
both of which can be written by other local software / a shared launcher instance. A planted
`dxcompiler.dll` (or `amd_fidelityfx_*.dll` if the directory copy is missing) executes in the game
process. This is the classic DLL-planting class, not a remote vector.

**Fix.** (1) Resolve the system fallback to an **absolute** `GetSystemDirectoryW()\
dxcompiler.dll` / `System32` copy, or require `LOAD_LIBRARY_SEARCH_SYSTEM32` on a bare name (the
loader crate would need `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`, or use
`LoadLibraryExW` with that flag); keep the env/module-directory absolute paths first. (2) Do not
add a CWD/PATH candidate at all for security-sensitive loads: if the module dir lacks the file,
return the typed `DllNotFound` with the hint (the Rust loader already has a good error type). (3)
Optional: `WinVerifyTrust` on the loaded AMD modules and on `dxcompiler.dll` (public Microsoft
signature), or at least record the loaded path + Authenticode status as evidence. The frozen C++
oracle does not verify either, so this is a hardening change, not a parity requirement.

### F8 — Low — vendored licence texts are incomplete (resolved by W7 deletion only if archived correctly)

**Evidence.** `native/src/third_party/dxc/dxcapi.h:2-7` says it is distributed under the University
of Illinois Open Source License and points at a `LICENSE.TXT`; that directory contains only
`dxcapi.h` (no licence text). `native/third_party/xess/LICENSE.txt:1-9` is the Intel Simplified
Software License, which grants redistribution "in binary form only", while the repo vendors XeSS
**source headers** — the grant for source-form headers is unclear (`docs/PROVENANCE.md` Q4/Q9).
The AMD FidelityFX headers are covered by the full SDK licence in
`native/third_party/fsr4/LICENSE-FidelityFX-SDK.md` (present).

**Impact.** Low and licence-only; it becomes moot if W7 deletes `native/` **and** the DXC/XeSS
headers are not carried forward. If the C++ oracle is archived as a release artifact instead, the
UIUC text must ship and the XeSS question must be resolved or the headers removed.

**Fix.** At W7, either delete the two header families with the rest of `native/` (preferred; the
Rust tree does not use them) or ship `LICENSE.TXT` (UIUC) and an Intel-terms decision. The
`swarm/w7-dryrun` branch keeps the AMD licence at `renderer/LICENSES/AMD-FIDELITYFX-SDK.md`;
extend that pattern if any other third-party text has to survive.

### F9 — Low — build-time tools are not pinned/recorded in the release manifest

**Evidence.** `renderer/rust-toolchain.toml` pins rustc 1.100.0 (good) and the Gradle distribution
is SHA-256 pinned (good). But `dxc.exe` is discovered from `DX12_DXC_EXE`, `DX12_DXC_DIR`,
`<repo>/tools/dxc`, Windows Kits, or `PATH` (`renderer/crates/shaders/build.rs` discovery; same in
`ffx/build.rs`); the produced DLL bakes whatever the found compiler emitted. The build prints
`BakedArtifact::dxc` provenance and `scripts/build-renderer.ps1:142-146` writes a
`dx12_mc.sha256` sidecar (integration only), but there is no single release manifest that records
`rustc -Vv`, DXC version/hash, Gradle/MSVC versions, and the input commit. `dxcapi.h` has no
version pin either.

**Impact.** Reproducibility/provenance, not code execution: a different DXC silently changes the
shipped DXIL. `assets/artifacts.rs` records the DXC version string but is a build artifact.

**Fix.** Add the toolchain record to the release manifest the W7 step 8 asks for:
`rustc -Vv`, `cargo -V`, `dxc --version` + SHA-256 of the `dxc.exe` used, MSVC `cl` version,
Gradle version + wrapper checksum, and the `Cargo.lock` hash. Prefer a repo/CI-local `tools/dxc`
over PATH for release builds, or make `-RequireBundle` also assert `DX12_DXC_EXE` is set.

### F10 — Low — `gen_abi.py` runs a shell string with an interpolated path

**Evidence.** `renderer/tools/abi/gen_abi.py:598-600`:

```python
cmd = f'call "{DEFAULT_VCVARS}" >nul 2>&1 && dumpbin /exports "{dll}"'
proc = subprocess.run(cmd, shell=True, capture_output=True, text=True)
```

`--verify-dll PATH` feeds `dll` from the command line; a path containing `"` or `&` can break out
of the quoted argument. The tool is developer-local and the inputs are repo/build paths, so the
severity is Low; it is still a `shell=True` in a tool the W7 gates call.

**Fix.** Run `cmd.exe /d /s /c` with a validated path, or invoke `dumpbin` via a list after
initialising the MSVC environment; reject `"`/`&`/`|` in `dll` if the `call vcvars` prefix must
stay. No behaviour change otherwise.

### F11 — Low — release DLL is unsigned; extraction is not atomic/hash-checked

**Evidence.** The factory instance's `dx12_mc.dll` (whatever build is current) is
`Get-AuthenticodeSignature -> NotSigned`; the project has no jar signing task (`build.gradle` has no
`signing` block). `Dx12Native.java:57-83` compares
the jar resource bytes to `<user.dir>/dx12mod/dx12_mc.dll`, copies on mismatch with
`Files.copy(..., REPLACE_EXISTING)` (not atomic), then `System.load(absolute)`. There is no
extension/hash check after the copy and a small TOCTOU window between the compare and the load.

**Impact.** Users/AV have no publisher signature to check; a crash during copy can leave a partial
DLL (the next launch recopies, so it self-heals), and a same-user attacker can already replace the
jar anyway. Low.

**Fix.** Sign release `dx12_mc.dll` (Authenticode) and publish the SHA-256 sidecar/manifest the
integration branch already writes; copy to a temp file + `Files.move(ATOMIC_MOVE, REPLACE_EXISTING)`
then load; optionally compare the copied bytes' SHA-256 to the jar entry before `System.load`. Keep
the jar as the authority (the current byte-compare does).

### F12 — Info — duplicate crate versions and tracked scratch binaries

* `cargo tree -d` shows `syn` 2.0.119 (via `jni-macros`, `jni-sys-macros`, `windows-implement`,
  `windows-interface`) and `syn` 3.0.10 (via `thiserror-impl`); `windows-link` 0.2.1 (via `jni`
  -> `windows-sys`) and 0.101.0 (the `windows` stack). Both are expected while upstream crates
  move at different rates; no action beyond a periodic `cargo update` review. Build-time only; no
  runtime exposure.
* `git ls-files` tracks `native/shaders/{fixed,mine,new,sun_cone_test}.{asm,dxil}` and
  `native/tests/probe.dxil`. The build does not consume them (`native/shaders/embed-*.ps1` read the
  `.hlsl`; the Rust catalog compiles the `.hlsl`), so they are provenance-neutral scratch artifacts
  — but they are unhashed binaries in git. Delete them with W7 if the C++ tree is deleted, or
  document them as test fixtures with a hash in the archive.
* `docs/PROVENANCE.md` Q11 (a stale `java-mod/src/main/resources/dx12_mc.dll`) is itself stale in
  this checkout: that file does not exist (`Test-Path` false). The doc should be corrected with the
  other W7 doc edits.

### F13 — Info — false "verified" wording; no security policy/CI

* `renderer/crates/ffx/src/loader.rs:13` says the loader pins "the signed binary we verified";
  `renderer/docs/FFX.md:144` says "the signed binary we found". No verification exists in the
  loader. If F7 is fixed with `WinVerifyTrust`, the word becomes true; otherwise reword to "found".
* No `SECURITY.md` (vulnerability disclosure), no `.github/` CI, no dependency-update automation.
  Out of scope for W7, but a public v1 will want both.

---

## 4. Positive controls verified (do not regress these)

1. **Cargo lock + checksums + `--locked`.** `renderer/Cargo.lock` is committed; 41/41 registry
   entries carry a checksum; no git/path sources; `scripts/build-renderer.ps1` adds
   `--locked` (base `:42`, integration `:110`), so a resolver change fails the build instead of
   silently upgrading.
2. **Exact, small dependency surface.** 41 registry crates, no GPL/AGPL in the Rust graph, no C/C++
   library linked except Microsoft's `d3dcompiler_47.dll` (OS component) and the local SEH shim.
3. **Gradle wrapper integrity.** `distributionSha256Sum` is pinned; the wrapper JAR is tracked and
   small; all Maven/Fabric/Plugin-Portal URLs are HTTPS and there is no `mavenLocal()`.
4. **No DLL in git.** `.gitignore:10` excludes `*.dll`; `git ls-files '*.dll'` is empty, so the
   AMD binaries cannot end up in history by accident.
5. **AMD vendor provenance.** All five runtime DLLs on this machine are `Valid`-signed by AMD with
   the expected hashes; the integration branch pins them in `docs/DLL-BUNDLE-NOTICES.md` and
   refuses a mismatched bundle during staging/release.
6. **No download-and-execute pattern.** The scripts do not fetch and run binaries; the factory's
   Python uses subprocess argv lists (no `shell=True`), and the client lane is PID-scoped.
7. **Spec tooling pins data.** `scripts/specs.py` records SHA-256 for fetched docs, verifies the
   Mojang version JSON SHA-1, and the online mode only warns on upstream drift.
8. **The shader source hash chain is real** (when tests run): sun-cone SHA-256 snapshot
   (`tests/catalog.rs:91-102`), NRC copy/header/body hashes (`:262-326`), RR literals
   (`:206-260`), catalog-vs-header snapshot (`:395-417`), and the generated-header
   `HeaderSync::InSync` tripwire (`src/catalog.rs:1360-1391`). The release *build* still does not
   enforce these; see F1.

---

## 5. W7 go/no-go

| Question | Answer |
|---|---|
| Does a dependency/supply-chain finding block the **W7 deletion**? | **Yes, two mechanical ones.** F1 (Rust build inputs under `native/shaders/`) and F2 (deploy reads the AMD licence from `native/third_party/fsr4/`). Both are fix-forward: F1 is implemented by `swarm/w7-dryrun` `08ae875`; F2 is a ~2-line repoint when W7 is merged after `92ff22b`. Add both to W7 steps 3/7/8 and re-run the build/deploy gates. |
| Does a finding block **W7/v1 release sign-off**? | **Yes.** F3 (no audit gate) and F4 (notice bundle / MIT-Apache reconciliation) are exactly what W7 step 8 (`docs/W7-CUTOVER-PLAN.md:376-392`) owns; the AMD legal caveat in `docs/DLL-BUNDLE-NOTICES.md` §6 is an owner/legal decision, not a code fix. These can be waived in writing, but they cannot be silently skipped. |
| Does a finding block the **Rust renderer's runtime/product** behaviour? | No. F7 is hardening of the DLL search path; F6's residuals are release-process hardening; F5 is Java-build hardening; F8-F13 are licence/doc/tooling. |
| Any malicious, tampered or unmaintained dependency found? | **No.** All 41 locked crates are checksum-pinned and permissive; the five AMD DLLs verify AMD-signed today; no git dependency, no download-and-execute, no unknown registry. RustSec *unmaintained* advisories could not be checked offline — that is F3, not a finding of compromise. |

**Owner-gated items in this report** (per `factory/policy.json:71-74` "dependencies-and-sdks"):
installing `cargo-audit`/`cargo-deny`, adding Gradle dependency verification metadata, and adding a
signing step for `dx12_mc.dll`. Two dependency changes are **already on the integration branch** and
should be reported as such to the owner: the EPL-2.0 JUnit test-only coordinates
(`632e38b`) and the owner-approved AMD bundle (`92ff22b`,
`docs/DLL-BUNDLE-NOTICES.md`). Nothing in this audit added any of them.

---

## 6. Recommended fix order

1. **F1** (land `08ae875` / move the three HLSLs + keep the hash pins) — W7 build.
2. **F2** (repoint the AMD licence path after the move) — W7 deploy/release.
3. **F4** (Rust notice bundle + MIT/Apache reconciliation) — W7 step 8 release gate.
4. **F3** (audit gate: `cargo-deny` + advisory DB or an explicit waiver) — W7 step 8.
5. **F6** (gate Authenticode `Valid` + AMD signer in release staging; verify `SHA256SUMS`/manifest
   before launch; confirm the official SDK hashes) — release hardening.
6. **F5** (Gradle verification metadata for plugin/Fabric artifacts; record JUnit EPL-2.0) —
   Java-build hardening.
7. **F7** (absolute/`LOAD_LIBRARY_SEARCH_SYSTEM32` fallback for FSR/DXC; optional
   `WinVerifyTrust`) — native hardening.
8. **F8-F13** as the C++ tree is archived/deleted and the release pipeline matures.

---

## 7. Evidence log (commands and observed results)

All commands run in this worktree unless a branch is named; `cargo`/`git` outputs are abridged.

```text
# Rust inventory
cd renderer && cargo metadata --locked --offline --format-version 1   -> exit 0
packages total=50 registry=41 workspace=9
registry sources: 41 x registry+https://github.com/rust-lang/crates.io-index
missing_checksums=0
git+ sources: none

# Duplicates
cargo tree --locked --offline -d
syn v2.0.119 (jni-macros, jni-sys-macros, windows-implement, windows-interface)
syn v3.0.10  (thiserror-impl)
windows-link v0.2.1 (jni -> windows-sys), v0.101.0 (windows-core/...)

# Audit tooling (offline)
cargo audit --version   -> error: no such command: `audit`
cargo deny --version    -> error: no such command: `deny`
Test-Path $env:USERPROFILE\.cargo\advisory-db -> False

# Gradle
java-mod/gradle/wrapper/gradle-wrapper.properties:
  distributionUrl=...gradle-9.9.3-bin.zip
  distributionSha256Sum=4f2135b741f272acc88c168a52202a0a63fceee0cd61ee753da79694cd2b1e4b
Test-Path java-mod/gradle/verification-metadata.xml -> False
git ls-files java-mod/gradle -> gradle-wrapper.jar, gradle-wrapper.properties
wrapper jar sha256 = d3b261c2820e9e3d8d639ed084900f11f4a86050a8f83342ade7b6bc9b0d2bdd
no package.json / npm lockfile / node_modules

# Native binaries on this machine (factory instance; read-only)
Get-AuthenticodeSignature each of the five amd_fidelityfx_*.dll -> Status=Valid,
  SignerCertificate.Subject = CN=Advanced Micro Devices, O=Advanced Micro Devices,
  S=California, C=US
SHA-256: e2191d3c... / aad4fccc... / 4ca5182d... / e6843252... / c87394eb...
Total bytes: 97,176,912
dx12_mc.dll current: 1,942,528 B, sha256 8036c52a..., Status=NotSigned
  (the 05:53Z FIDELITYFX-MANIFEST.json in the same directory records 3,112,960 B /
  96c21e30... source=rust -> stale manifest, see F6)

# No DLL in git
git ls-files '*.dll' -> (empty)
.gitignore:10 *.dll

# No download-and-execute in scripts
git grep -E 'Invoke-WebRequest|Invoke-RestMethod|Start-BitsTransfer|DownloadFile|WebClient|
            Expand-Archive' -- '*.ps1' -> no matches
git grep -E 'https?://' -- '*.gradle' '*.ps1' -> only Maven/Fabric URLs + gradlew.bat header

# One shell=True (dev tool)
renderer/tools/abi/gen_abi.py:598-600
  cmd = f'call "{DEFAULT_VCVARS}" >nul 2>&1 && dumpbin /exports "{dll}"'
  subprocess.run(cmd, shell=True, ...)

# Native load order (no LoadLibrary search hardening, no WinVerifyTrust)
git grep -n 'SystemPath\|LoadLibraryW\|LoadLibraryExW' renderer/crates/ffx/src/loader.rs \
  renderer/crates/rt/src/dxr/dxc.rs
git grep -n 'SetDefaultDllDirectories|WinVerifyTrust' -- . -> no code matches (docs only)

# W7 dependency evidence
renderer/crates/shaders/build.rs:95,110,126 (base) / :99,114,130 (redstone-render)
renderer/crates/shaders/src/catalog.rs:357-360 (base) / :366-368 (redstone-render)
native/shaders/rt_sun_cone_shadow.hlsl, rt_lighting.hlsl, rt_reflections.hlsl exist
swarm/w7-dryrun 08ae875: R100 native/shaders/{rt_*}.hlsl -> renderer/crates/shaders/hlsl/
redstone-render:scripts/deploy-dx12-26.4.ps1:208 reads native\third_party\fsr4\LICENSE-...

# Integration verification controls (redstone-render 92ff22b)
deploy-dx12-26.4.ps1:136 Get-Dx12FfxManifest; :172 Get-Dx12FfxFacts; :281-286 throw on
  bundle mismatch; :313-320 require 5/5 verified for -ReleaseDistDir
build-renderer.ps1:34-88 Test-Dx12FfxBundle; :110 --locked; :142-146 sha256 sidecar
docs/DLL-BUNDLE-NOTICES.md §2 pinned table, §6 legal caveat, §7 release QA checklist
```

### Limitations / not audited

* No RustSec advisory scan (tools/DB absent) and no network advisory lookup; the `unmaintained`
  classification is therefore unverified. Install `cargo-audit`/`cargo-deny` in the release lane.
* Gradle resolution was not run in this fresh worktree (to avoid downloads); the JUnit licence
  facts come from the existing repo-local `GRADLE_USER_HOME` POM cache. The wrapper distribution
  ZIP was already extracted in the user cache, so its SHA-256 could not be re-hashed; the pin in
  `gradle-wrapper.properties` is present and is the control.
* The official FidelityFX SDK 2.4.0 archive is not on this machine (`tools/fsr-sdk-2.4/signedbin`
  is absent); the identity of the two AMD DLLs that were never in that local archive rests on the
  instance observations + valid AMD signatures (the same caveat as
  `docs/DLL-BUNDLE-NOTICES.md` §2/§6).
* No client or GPU run was performed (by instruction); no visual/parity claim is made. Runtime
  memory safety, D3D12 validation and the Java/Fabric API surface are other lanes' scope.
* The integration branch is moving (`redstone-render` @ `5507f90` at audit time); re-anchor line
  numbers by symbol before executing a fix.

---

## 8. Reporting block (repo format)

```text
Files changed: docs/SECURITY-AUDIT-2026-12-14.md   (this audit only; no code, config, dependency)
Mechanism:     cargo metadata --locked --offline -> 50 pkgs (41 registry, 9 workspace);
               41/41 checksums, 0 git sources; cargo audit/deny absent, no advisory DB;
               Get-AuthenticodeSignature on the five amd_fidelityfx_*.dll -> Valid AMD signer;
               git grep shader includes -> native/shaders/{rt_sun_cone_shadow,rt_lighting,
               rt_reflections}.hlsl; deploy:208 -> native/third_party/fsr4 licence path
Effect:        two W7 build/deploy blockers with known fixes (F1, F2); no malicious dependency;
               no critical runtime finding; release-provenance gaps F3/F4 remain
Regression:    none — read-only audit; no build, deploy, client or GPU run
Default:       n/a (no behaviour change)
Open:          RustSec advisory scan requires installing cargo-audit/cargo-deny (owner-gated);
               official FidelityFX SDK 2.4.0 archive missing for the upscaler/FG hash cross-check;
               Gradle verification metadata deliberately not added without owner sign-off
```
