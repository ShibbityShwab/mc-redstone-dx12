# W7 acceptance packet — owner decision, 2026-12-14

One document for one decision: **do you accept the W7 cutover merge candidate now, and on what
terms?** It consolidates the candidate, every gate result that exists, the items only you (or
legal/signing) can close, and an exact read of [OWNER-DECISIONS.md](OWNER-DECISIONS.md) D1–D9/Q1–Q6.

| | |
|---|---|
| Decision | merge `swarm/w7-refresh` @ `cf1c0e7` (refreshed candidate; predecessor `swarm/w7-merge` @ `44dbb8b`) into the integration line → C++ oracle becomes tag-only |
| Candidate | `cf1c0e7` = merge of current main `e25f2bf` into `fda1adb`, which is `d6bc3f6` merged into `44dbb8b` (`4402a7e` W7 cutover merged into `b9d4f76`, synced with `b595b4f`) |
| Evidence cut-off | 2026-12-14 14:49 +07 (refresh candidate tip); no client/GPU evidence exists at this commit |
| Decision record | [OWNER-DECISIONS.md](OWNER-DECISIONS.md) (2026-12-14) — D1–D9 decided/deferred there, not here |
| Operational plan | [W7-CUTOVER-PLAN.md](W7-CUTOVER-PLAN.md) — gates G1–G9, steps 0–10 |
| Independent audit | [W7-REVIEW-2026-12-14.md](W7-REVIEW-2026-12-14.md) — audit of `4402a7e`, the candidate's W7 side |

**Verdict in one line:** the *merge* is mechanically ready and evidence-backed (build, tests, ABI,
static, factory, install packaging all green); the *renderer* is not certified at this commit and
four classes of item are still yours — owner gates, AMD legal, code signing, and client/GPU evidence.

**Refresh note (2026-12-14, after the cut-off).** The candidate was refreshed onto current main:
`swarm/w7-refresh` merges `d6bc3f6` (RR cloud fix, the 51-probe Rust GPU tier, transactional
install + install QA, the FFX SEH waiver, this packet) into the W7 cutover (`fda1adb`, 8
conflicts resolved), then main's later parity-probe commits through `e25f2bf` (`cf1c0e7`, no
conflicts). The refreshed CPU evidence is in
[W7-MERGE-CANDIDATE-2026-12-14.md](W7-MERGE-CANDIDATE-2026-12-14.md); the figures in §1–§3 below
remain those measured on `44dbb8b` unless that record updates them, and the four open classes are
unchanged.

**Final refresh (2026-12-14, final candidate).** Main then advanced to `b6f00dc`; the candidate is
now `swarm/w7-final` (tree `9fa4e1f`), which merges those 43 commits with 8 conflicts resolved. Its
CPU evidence is in
[W7-FINAL-CANDIDATE-2026-12-14.md](W7-FINAL-CANDIDATE-2026-12-14.md): ABI is now **v2** (198 Java
natives / 200 effective exports / 200 manifest / 141 implemented / 59 intentional stubs), the build
is 3,051,520 B sha `8fbce7b7…`, `cargo test --workspace` is 650 passed / 0 failed / 61 ignored, the
factory CPU lane is green, and the `-NoLaunch` install staged/committed/verified 11 files (jar
2,562,570 B). The decision rows in §4–§5 below are unchanged and still the owner's; the exact
remaining owner/legal/signing/release items are in W7-FINAL §6, which supersedes the §3 table both
for the final candidate hash and for the F1/F2/F7 status (those three are now closed on main).

**What this packet is not.** Not a completion record, not a parity claim, not legal advice, and not a
decision. It replaces no source; where it and a cited source disagree, **the source wins**.

**Link convention.** Documents that exist on this branch are relative links. Two W7 records exist
only on the candidate branch and are written as `swarm/w7-refresh:docs/<path>`; they must be read
on that branch (the predecessor `swarm/w7-merge` carries the same files at `44dbb8b`):

- `swarm/w7-refresh:docs/W7-MERGE-CANDIDATE-2026-12-14.md` (the refreshed candidate's record)
- `swarm/w7-refresh:docs/W7-CUTOVER-2026-12-14.md` (the dry-run's record)

---

## 1. The candidate

`git rev-list --parents -n 1 44dbb8b` → `44dbb8b 693aef7 b595b4f`.

| Field | Value |
|---|---|
| Tip | `44dbb8b29ab08bd161381db7683600ddbbedbe67` (2026-12-14 14:07:13 +07) |
| Parents | `693aef7` (4402a7e merged into b9d4f76) + `b595b4f` (main tip at that moment) |
| Merge base of the W7 side | `ea3c773` (`parity(W6): long-warm settle isolates RTGI radiance gap`) |
| W7 side | `4402a7e` = `08ae875` (cutover) + security-audit F2 fix; tagged `w7-cutover-dryrun-2026-12-14` |
| Diff vs its base `b595b4f` | 167 paths: **129 deleted, 4 R100 renames, 3 added, 31 modified** |
| Tracked `native/` paths | **0** (`git ls-files 'native/*'`) |
| Shape | one Rust native tree; `renderer/out/dx12_mc.dll` is the only native build output |

### 1.1 What it changes

1. **Deletes the frozen C++ renderer and its lane**: 127 paths under `native/` (78 `src`, 16 `tests`,
   17 `third_party`, 11 `shaders`, 3 `tools`, 2 CMake files), plus `scripts/build-native-26.4.ps1`
   and `.clangd`. The NGX SDK prerequisite disappears with the C++ lane.
2. **Rescues the four compile-time inputs as byte-identical `R100` moves** — three HLSL sources to
   `renderer/crates/shaders/hlsl/` and `LICENSE-FidelityFX-SDK.md` to `renderer/LICENSES/`
   (verified with `git hash-object` against `cpp-reference-2026-12-13`).
3. **Makes the shipped path Rust-only**: `deploy-dx12-26.4.ps1` selects `renderer/out` then
   `renderer/target/release`; `-DllSource oracle` is refused with the tag pointer; `check.ps1`,
   `factory/cli.py`, `doctor`, `gen-tags.ps1` and `symbolize.ps1` follow.
4. **Makes the gates Rust-literate**: `check.ps1` now accepts both C++ and Rust log forms
   (`[rt-hand] ok #N`, `[rt-denoise] dispatch ok:`, `… hudFailures=0`) — this is plan gate G9;
   `check.ps1` also now **fails** missing/dropped mask series unless
   `-AllowMaskDrop -MaskDropReason "<owner-approved reason>"` is passed (plan gate G8).
5. **ABI tooling survives the deletion**: orphan signatures come from `abi_manifest.json` when
   `native/src` is absent; "stale declaration" is computed from the export snapshot;
   `--dump-exports` takes `--dll` for a tag checkout; `ABI.md` is regenerated, not hand-edited.
6. **Keeps current main's state** where the two lines disagreed: `LICENSE`/`NOTICE`/`README.md` are
   byte-identical to `b9d4f76`; the Java NGX/DLSS/XeSS removal (`c0baad3`) survives; the FFX
   trust-on-load experiment stays **reverted** (`4b8c7d0`, 0 `WinVerifyTrust` hits); the release lane
   (`ReleaseDistDir`/`StageBundle`/`RequireBundle`/`VerifyBundle`/`DllSource`/`BundleDir`) survives.
7. **Adds a CPU test entry point** (`scripts/test-renderer.ps1` → `cargo test --workspace`) and the
   two W7 records listed in the link convention.

### 1.2 What it does not change

- **No shipped default.** Java defaults are untouched by this merge (they are already all-on — §4.3).
- **No new renderer behaviour.** No visual, parity, performance or validation claim was produced.
- **No baseline change.** `bench/baseline-matrix.jsonl` is still the C++ build (`8036c52a…`,
  `DirectXmod-1.6-ourDLL.jar`, 9 rows, mean 79.1 fps) — see §3 item 6.
- **No release.** Packaging is verified; legal, signing and bundle availability are not (§3).

### 1.3 Two corrections to the candidate's own record

1. **The record's "Branch tip" row is stale.** It names `c0ca87b` and claims "merging it into main
   fast-forwards". The tip is `44dbb8b`; `c0ca87b` is a sibling re-do of the same second merge
   (`git merge-base --is-ancestor c0ca87b 44dbb8b` → false). Read the record's §1–§7 for content,
   and the hash from this packet.
2. **The fast-forward claim is no longer true.** Main advanced **after** the candidate's second
   merge: `f8913f2` (2026-12-14 14:09:03 +07, `docs(perf): draft Rust shipped baseline`) is **not**
   an ancestor of `44dbb8b`. Merging is therefore a normal merge, not a fast-forward. The delta is
   docs-only (one new file, `docs/RUST-BASELINE-DRAFT-2026-12-14.md`, 29 lines), so the merge is
   still low-risk — but note that a plain `git diff f8913f2 44dbb8b` shows that file as "deleted";
   that is a diff artifact, not an intent, and a merge keeps it.

---

## 2. Gate results

Every row is measured on the candidate unless marked *quoted* or *not run*. The independent audit
([W7-REVIEW-2026-12-14.md](W7-REVIEW-2026-12-14.md)) checked `4402a7e`, the candidate's W7 side, on a
clean detached worktree; rows that lean on it are cited in §2.1–§2.5.

| # | Gate | Requirement | Measured | Verdict |
|---|---|---|---|---|
| 1 | Static parity (G4/AC3) | wall PSNR ≥ 50 dB, MAE ≤ 0.002, 0.00 % px > 0.05 | RT-off wall **58.75 dB** / 0.00031, whole 53.45; all-on wall **50.30** / whole 51.01; HDR+FG wall **49.59–49.82** / whole 50.15–50.64 | **PASS** (with AC3b caveat, §2.1) |
| 2 | A/A validity (AC3b) | a same-renderer repeat floor before trusting 50 dB | C++ **48.20–48.46** whole / **53.88–55.00** wall; Rust **46.67–47.16** / **52.53–54.72**; cross-renderer **36.47** / 47.15 | **MEASURED**; static self-repeat still missing |
| 3 | Dynamic all-on (AC4/Q5) | a gate **or** a recorded owner waiver | cross-renderer **36.47 dB** whole (informational); region share of SSE: clouds **56.7 %**, foliage **21.5 %**, sky 11.7 %, water/ice 5.7 %, wall **1.2 %** | **NO GATE — Q5 explicitly not waived** |
| 4 | LOD (G5) | recorded owner call; `lod_enabled=0` ships | LOD-on: C++ **91.1 fps** vs Rust **66.1** (27 % slower); after per-draw work in-client `drawIndexed` **2.22 ms** vs C++ 1.24, fps 61.8–62.9 | **OPEN (owner G5)** |
| 5 | 820 validation (G6) | count recorded under a written perf-only policy | last full matrix: **3,678** WARNING-820 (perf-only); post-fix (`8006681`) fresh session: **0** `id=820`; full 9-row matrix **not re-run** | **OPEN (owner G6)** |
| 6 | ABI (G1/G2/AC1/AC2) | 199/199 exports, 197/197 natives, 0 unaccounted stubs | `--check`: java=197 exports=199 manifest=199 orphans=2 **stubs=17 unaccounted=0 cpp_sources=0**; `--verify-dll` 199/199 missing=0 extra=0; `ABI.md` regen byte-identical; temp-JVM 197/197 (*prior* run, same declaration set — not re-run at this commit) | **PASS**, one **disclosed gate reduction** |
| 7 | Factory (CPU lane) | static + unit green, selftest green | `check-static` **fail=0** (18 checks, 1 warn: context budget 84,711 > 80,000 chars); 26 unit tests OK; unit run `RUN-20261214-140329-0cffc6` **pass, 21 checks** | **PASS on CPU lane only** |
| 8 | Install packaging | `-NoLaunch` install, one-DLL invariant, notices | exit 0 into a throwaway Prism root: jar **2,561,916 B** `308b92a4…`; **1** `dx12_mc.dll` jar entry, **0** `amd_fidelityfx*`; 5/5 AMD DLLs pinned (97,176,912 B, all signatures `Valid`); licence `b8933184…` in `META-INF/` **and** `dx12mod/`; installed DLL hash = build | **PASS** |
| 9 | Release dist | 18-file dist, all hashes/signatures/notices | RC run 1 + clean run 2 on `swarm/release` (`c039e8b`): 18 files / 103,032,935 B, §3 matrix **all PASS**, payload bytes reproducible (**archive bytes are not** — `generatedAtUtc` in the manifest) | **PASS as a build**, **not releasable** (§3) |
| 10 | Mask coverage (G8) | non-empty `maskRaw/maskHand/maskResolved`, or a written reduced-gate decision | Rust rows at `rt_shadows=1` still carry **empty mask series**; `check.ps1` now refuses them by default | **OPEN — step 10 fails by design** |

### 2.1 Static parity is real but the margin is inside the noise floor

The gates pass, and the *rendering* claim they support is narrow: a wall-facing pose with the effects
off matches at 58.75 dB, and the all-on stack at 50.30 dB. But the all-on wall gate clears 50.0 dB by
**0.30 dB** while the A/A wall spread is **±1.5 dB** ([PARITY.md](../renderer/docs/PARITY.md), "Bench
artifact audit"). AC3b asked for a C++↔C++ *static* repeat before treating 50 dB as conclusive; the
A/A work since then delivered the **dynamic** floor (six captures, three per side), not the static
one. Read row 1 as "no static regression detected, with a margin below the noise floor", not as
"parity proven".

Source: [PARITY.md](../renderer/docs/PARITY.md) §"Current evidence"/"All-on Redstone parity";
[AA-REPRO-2026-12-14.md](AA-REPRO-2026-12-14.md); [OWNER-DECISIONS.md](OWNER-DECISIONS.md) §4 AC3/AC3b.

### 2.2 The dynamic residual is attributed, not fixed

The consolidation since the last status is an **attribution**, and it changes what a dynamic gate
should even test ([DYNAMIC-GAP-ANALYSIS-2026-12-14.md](DYNAMIC-GAP-ANALYSIS-2026-12-14.md)):

- clouds carry **56.7 %** of the whole-frame squared error (72.9 % with a 4 px halo; 25.49 dB cross
  on a 4.56 % pixel footprint; geometry unchanged — IoU 0.93, ≤ 0.35 px), attributed to the vanilla
  cloud layer going through the generic translucent/cutout path;
- leaf canopy lighting carries **21.5 %** (sun-lit faces ~1.4 % brighter in C++; no coverage hole);
- water/ice **5.7 %** (Rust ~1.1 % brighter, static);
- the opaque near-field — 45 % of the pixels, including the hand — is at **1.3×** its own A/A floor.

Consequence for acceptance: the wall ROI number in row 1 is still valid, but the *dynamic pose* is
not gateable as-is — with clouds in frame the cloud-free A/A floor is 49.7 dB against a 41.8 dB cross,
so no threshold derived from its own A/A distribution can pass. The analysis recommends gating a
cloud-excluded subset or a cloud-free pose and tracking clouds separately (§9 "Gate implication").

### 2.3 ABI: the gate that shrank

`cpp_sigs=197 → 0` on the merged tree. The C++/Java signature comparison is the only ABI check that
needs `native/src`, and it cannot run without a `cpp-reference-2026-12-13` checkout
(`--repo-root` / `REDSTONE_CPP_ORACLE_ROOT` restores it). Everything else still gates: the committed
`cpp-exports.txt` snapshot, the Java descriptor snapshot, Rust export signatures, the manifest
statuses and the two pinned orphan signatures. The candidate and the audit both **accept this with
disclosure**; it is not silently green. ABI **v2** naming is a separate open owner decision (v1 is
preserved: `additions=[]`, `mode=v1`).

### 2.4 Factory: green CPU lane, no renderer evidence

The factory CPU lane is green, and that is the *whole* verified surface at this commit. The
independent sweep on the same line ([FACTORY-VERIFY-2026-12-14.md](FACTORY-VERIFY-2026-12-14.md))
states the standing caveat: the last GPU-lane pass is `RUN-20261213-012142-e840e4` (shader tier,
2026-12-13 01:21) and the last smoke pass 2026-12-13 01:03; the tree has moved hundreds of commits
since; the unit tier never compiles `renderer/`, and 32 cargo tests are skipped behind a GPU lease.
Its one red test (`surface_dump` TEMP permission) was reproduced as an environment artifact.

### 2.5 Packaging: install lane verified, release lane not re-run on the candidate

Row 8 is the *install* lane on the candidate (`-NoLaunch`, throwaway Prism root). Row 9 is the
*release-dist* lane, and its evidence is from `swarm/release` (`c039e8b`), **not** from the merged
tree — the candidate preserves the release flags (42 hits under `scripts/`), but no 18-file dist was
produced from `44dbb8b`. The audit of the W7 side found the release flags **absent** on `4402a7e`
and — because the scripts had no `[CmdletBinding()]` — *silently ignored*, so a documented release
command would have fallen into the old default lane. That defect is fixed by the merge, but the
release-dist path on the merged tree is "flags present, not executed".

### 2.6 Gates that were not run at all (this is the honest list)

G3 (debug-layer validation on this build), G4 on the shipped DLL, step 2 (one-DLL invariant after a
launch), step 5 (client cutover), step 6 (baseline regeneration), AC7 (the 10-minute in-world soak),
step 10 (post-cutover matrix), and integration-tier install QA. No Minecraft client, GPU lease,
in-world run, benchmark or parity capture was used for anything in §1–§2 — by instruction, not by
omission.

---

## 3. Unresolved owner / legal / signing items

Items 1–8 are the eight blockers named in the candidate's record and restated here with their current
state; 9–12 are the release gates that ride along. None is a code change a swarm may make silently.

| # | Item | State | What closes it | Who |
|---|---|---|---|---|
| 1 | **Final name** (D1/Q3) | **deferred**: final **Redstone Renderer** (owner 2026-12-14); pick a neutral name before the first public post. No trigger date set. 37 non-doc files carry the identity + a second config-migration hop | name choice **and** the trigger date | owner |
| 2 | **v1 scope** (D2/D6/Q6, Q4) | **decided for v1** (all-on, NRC on, FG on, HDR auto, no async switch, no presets) and **already in code** (§4.3); **Q4 open**: is W7 gated on the 720p baseline or on `PRODUCT.md` §4 item 4's ≥ 60 fps at 1440p all-on (unmeasured on both builds)? | Q4 answer | owner |
| 3 | **AMD DLL legal confirmation** (D8/Q2) | **decided to bundle**; **confirmation open**. Bundling is supportable on the vendored exception grant (lines 37–982, MIT-style grant 983–992) but `docs/DLL-BUNDLE-NOTICES.md` §6 lists five unanswered questions; the record is engineering, not legal advice | AMD/legal confirmation, or a written risk acceptance | owner + legal |
| 4 | **Code signing** | **open**: `dx12_mc.dll` is `NotSigned` and has no `FileVersion`/`ProductVersion`; the jar has 0 `META-INF/*.SF|RSA|DSA|EC` entries; no `signtool`/`jarsigner`/`Set-AuthenticodeSignature` anywhere in `scripts/`; the dry-run tag is annotated but **not GPG-signed** | a signing decision (certificate, identity, SmartScreen) + a reproducible signing step | owner |
| 5 | **G8 mask baseline** | **open**: Rust bench rows at `rt_shadows=1` have empty `maskRaw/maskHand/maskResolved`; `check.ps1` now fails them; the committed baseline is still the C++ one, so a regenerated Rust baseline would immediately fail the gate | fix the Java mask handle + Rust mask readback, **or** record `-AllowMaskDrop -MaskDropReason "<owner-approved reason>"` in STATUS | owner decision + engineering |
| 6 | **Rust baseline** | **open**: `bench/baseline-matrix.jsonl` is still C++ (`8036c52a…`, 9 rows, 79.1 fps mean). A draft exists ([RUST-BASELINE-DRAFT-2026-12-14.md](RUST-BASELINE-DRAFT-2026-12-14.md)) but it is **n=1**, at a different operating point, and explicitly "not the committed baseline" | 3-launch median on the factory instance, then `check.ps1 -SkipBuild` | engineering + client lane |
| 7 | **Rollback kit** (AC9) | **open**: no archived C++ DLL/PDB/jar or oracle PNG set; `bench/archive/` has 0 tracked files. `git revert` restores **sources only** (gitignored binaries are lost); rebuilding from the tag needs the NGX SDK + CMake + Ninja that the Rust-only tree no longer requires | archive the kit outside git **before** the merge (10 min with a client window) | engineering, owner window |
| 8 | **C++ SEH waiver** | **open**: `renderer/crates/ffx/shim/ffx_guard.cpp` (1,559 B, MSVC `__try/__except` boundary, built by `cc`, statically linked into the shipped DLL) is the only C++ in the build. `PRODUCT.md` now names it instead of claiming "no shim" | an explicit written waiver naming the file, **or** replace the TU and drop `cc` | owner |
| 9 | F3/F4/F6/F7/F11 | open except F4 (notice bundle survives the merge); F3 = no advisory DB; the workspace `license = "MIT"` vs Apache-derived portions still needs the written reconciliation | written reconciliation / waiver in STATUS | owner |
| 10 | ABI v2 naming | open owner decision (`docs/abi/v2-memo`); v1 preserved | decision | owner |
| 11 | Release base ambiguity | **needs confirmation**: literal git `main` is `8e07de9` = the frozen C++ oracle and has no `renderer/Cargo.toml`; "from main" cannot mean git `main` for a Rust-only deliverable | name the cut commit before publishing | owner |
| 12 | In-client install QA + clean-checkout bundle | open: bundled-DLL load, typed `DllNotFound`, wrong-version rejection and atomic upgrade were never run in a client; the five AMD DLLs are not in git and the official SDK 2.4.0 archive is still needed to re-derive 2/5 hashes | client lane + the official SDK archive | engineering |

Sources: `swarm/w7-merge:docs/W7-MERGE-CANDIDATE-2026-12-14.md` §5;
[RELEASE-CANDIDATE-2026-12-14.md](RELEASE-CANDIDATE-2026-12-14.md) §7 and §9;
[W7-REVIEW-2026-12-14.md](W7-REVIEW-2026-12-14.md) §4; [OWNER-DECISIONS.md](OWNER-DECISIONS.md) §3–§6.

---

## 4. Exact read of OWNER-DECISIONS.md

### 4.1 D1–D9

| # | Decision | Recorded in the brief | Status |
|---|---|---|---|
| D1 | Public name | **recommend A** for a closed v1, **B** before any public post; choose B's trigger date now | **DEFERRED** — no trigger date; §6 Q3 open |
| D2 | Default profile | **all-on by default** (owner, 2026-12-14); clean profile may return as a preset; explicitly a deviation from the earlier "clean by default" recommendation and must be cited in W7 acceptance; needs a written `PRODUCT.md` §4.2 artifact waiver | **DECIDED**; waiver not yet written; implementation landed separately (§4.3) |
| D3 | NRC | **on** in the all-on default; static wall gate passes (50.30); dynamic residual accepted by the owner and tracked; recorded as a waiver, **not** as "gap closed" | **DECIDED (waived)** |
| D4 | LOD | **Java/JNI batching authorized now**; prefer the `maxDrawIndirectDrawCount` lever; `lod_enabled=0` until it is measured; ABI v2 only a fallback | **DECIDED**, but see §4.4 — the preferred lever has one measurement and it **failed correctness** |
| D5 | Async | no user-facing async switch in v1 (sync ≥ C++ async); the FFX async workloads that *are* on stay on (`DX12_FG_ASYNC`, kill switch kept) | **DECIDED** — no work |
| D6 | HDR | `hdr=1` auto + 203 nits; never default `hdr=2`; do not expose `hdr=2` in the UI | **DECIDED** |
| D7 | Frame Generation | `amd_fg=1` on; 2.00× presented, `prepareFail=0`, `hudMismatch=0.00 %` | **DECIDED** |
| D8 | AMD signed DLLs | **bundle** (release artifact, not in git) with AMD notices; the "nothing grants rights" sentence in `NOTICE`/`LICENSE` still gets fixed; AMD/legal confirmation remains a provenance risk, **not** a packaging blocker | **DECIDED**; notice fix belongs to `w6-notices` |
| D9 | W7 gates | AC1–AC9, with AC3b/AC5b fixed and AC6/AC7 run **before** cutover | **PARTIAL** — AC1/AC2/AC3/AC5 pass; AC3b partly (dynamic A/A only); AC4 no gate; AC5b addressed on the candidate (log patterns retargeted, silent mask skip removed — the still-missing mask data is G8); AC6/AC7/AC8/AC9 **not done** |

### 4.2 Q1–Q6

| # | Question | Recorded answer | Status |
|---|---|---|---|
| Q1 | clean profile as v1 default? | **resolved** — all-on is the v1 default; the clean key set is deferred to an optional preset | closed |
| Q2 | bundle or user-supplied AMD DLLs? | **resolved** — bundle with notices; legal confirmation is a caveat, not a packaging blocker | closed (legal still open, item 3) |
| Q3 | trigger date for the neutral name | **not answered** | **OPEN** |
| Q4 | W7 gated on 720p baseline parity or `PRODUCT.md` §4 item 4's ≥ 60 fps at 1440p all-on? | **not answered**; 1440p unmeasured on both builds | **OPEN** |
| Q5 | waiver for the dynamic all-on gap? | **explicitly NOT waived** — the owner chose to continue RTGI parity before cutover | **OPEN — the one blocker the owner declined to waive** |
| Q6 | presets/clean profile before v1? | **resolved for v1** — one all-on default; presets are post-v1 UI work | closed |

### 4.3 Where the brief's own facts are already stale

The brief is a good decision document, but one of its two load-bearing facts has been overtaken by the
code, and the other must not be over-read. Do not re-derive a decision from either without checking:

1. **§2.0 "a fresh install today gets … no ray tracing … the Java field defaults are off —
   `render_scale=100`, `rt_shadows=0`, …".** No longer true. Commit **`632e38b`
   ("java(config): all-on fresh-install defaults; migration tests")** flipped them, and the tree at
   both `f8913f2` and `44dbb8b` carries `renderScale = 67`, `hudNative = 1`, `rtShadows = 1`,
   `rtDenoise = 1`, `rtHandDenoise = 1`, `rtNrc = 1`, `amdFg = 1`, `rtSamples = 4`,
   `lodEnabled = 0` ([Dx12Config.java](../java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java)
   lines 170–410). **D2 is therefore implemented, not pending** — what remains is the written
   `PRODUCT.md` §4.2 waiver and the re-recorded baseline.
2. **§5 item 5 "Rust 9-row baseline — record, commit over `baseline-matrix.jsonl`".** Still true, and
   the draft that appeared at 14:09 (`f8913f2`) does **not** change it: n=1, different operating
   point, "do not replace `baseline-matrix.jsonl` from this draft" (§3 item 6 here).

### 4.4 One decision whose premise needs re-checking

**D4 authorizes the `maxDrawIndirectDrawCount > 0` lever as "preferred" and says to keep
`lod_enabled=0` "until that lever is measured".** It has now been measured, and the result is not the
one the decision assumed: at `maxDrawIndirectDrawCount=65535` the terrain path dropped from
**1,188 to 8** `drawIndexedCalls/frame` and the smoke rose to **100.1 fps**, but the capture lost a
**terrain chunk** (26.3 chunk-loss signature) — reverted in `3e46922` (an ancestor of the candidate).
The STATUS wording is "Do not enable without a correctness fix; Java/JNI batching remains open"
([STATUS.md](STATUS.md) §2). So D4's *direction* stands, but its preferred lever is a
**correctness-first** item, not a performance win waiting to be turned on.

---

## 5. Acceptance checklist — answer each yes or no

Answer these in writing (`docs/STATUS.md` §5 or an owner note). A "no" is a valid answer; each row
names what a "no" blocks.

### 5.1 Merge scope

| # | Question | If no |
|---|---|---|
| M1 | Merge `swarm/w7-refresh` @ `cf1c0e7` into the integration line, accepting that `native/` becomes tag-only from that commit? | W7 stays unmerged; the oracle stays live; one-tree product claim unmet. Nothing else in this packet is consumed |
| M2 | Accept the **disclosed ABI gate reduction** (`cpp_sigs` 197 → 0 without a tag checkout), with the snapshot + manifest as the contract and `--repo-root` as the restore path? | Restore the full gate first: run `gen_abi.py --check` with `REDSTONE_CPP_ORACLE_ROOT` at a tag worktree, and record that in the acceptance run |
| M3 | Accept the merge **before** G8 (mask) and step 6 (Rust baseline) are closed — i.e. accept that `check.ps1` will fail the next baseline until they are? | Order it the other way: fix masks + record the Rust baseline first, then merge. Costs one client window and one more day of a two-tree repo |
| M4 | Accept that the merge is landing with **no client/GPU evidence at this commit** (§2.6)? | Run the shader/smoke/gfx tiers first (GPU lease) — this is the only row that would falsify "the renderer still works" |

### 5.2 Gates and policy

| # | Question | If no |
|---|---|---|
| G5 | Accept **G5 (LOD)** as `lod_enabled=0` for v1, with the 27 % LOD-on residual and the multidraw correctness bug recorded as post-v1 work? | v1 must claim LOD-on parity → blocks on the 66.1-vs-91.1 gap and the chunk-loss fix |
| G6 | Accept **G6 (820)** with a written perf-only policy: "0 errors is the gate; 820 clear-hint advisories are W2 debt, counted every acceptance run, never reported as 'validation clean'"? | The 820 class must be driven to zero on a full matrix before acceptance |
| G7a | Ratify **D1**: final **Redstone Renderer** (owner 2026-12-14), and set the neutral-name trigger date | Rename before merge (37 files, config migration hop) |
| G7b | Ratify **D2/D3/D7 scope**: all-on default including NRC, with the RR-pop-in and dynamic-NRC residuals waived in writing in `PRODUCT.md` §4.2 | Revert the default to the clean profile (`632e38b` revert) — and re-record the baseline |
| G7c | Ratify **D8**: bundle the five AMD signed DLLs in the release artifact with notices, pending legal | Switch to the user-supplied staging option; "one install" becomes "read the install page" |
| G8 | Accept the **reduced mask gate** with an owner-approved reason string (printed on every run), or fund the mask-handle fix? | `check.ps1` fails by design at step 10; the baseline cannot be recorded |
| Q5 | Waive the **dynamic all-on residual** (clouds 56.7 % / foliage 21.5 %) as post-cutover, contingent on an archived oracle (AC8)? | Blocks cutover; needs fresh C++ captures **before** `native/` is gone |
| Q4 | Gate W7 on the 720p baseline, or on 1440p ≥ 60 fps all-on (unmeasured)? | The 1440p target needs a measurement campaign on both builds |

### 5.3 Legal, signing, rollback

| # | Question | If no |
|---|---|---|
| L1 | Has **AMD/legal confirmation** of the bundled-DLL reading arrived, or do you accept the risk in writing? | Do not publish the bundle; ship the user-supplied option |
| L2 | Is there a **code-signing decision** (DLL, jar, tags) and a reproducible signing step? | Ship unsigned and say so, or block the public release. SmartScreen reputation is the real cost |
| L3 | Do you accept the **rollback limit** — sources only, no archived C++ binaries, no rebuild without NGX/CMake/Ninja — **or** is the step-0 kit funded before merge? | Without either, an in-game regression after merge is not reversible without a toolchain the tree no longer requires |
| L4 | Accept the **C++ SEH TU** (one file, 1,559 B) with an explicit waiver naming `ffx_guard.cpp`? | Replace the TU and drop `cc` before merge |

---

## 6. Accept now vs wait

### 6.1 If you accept now

**Immediately true:** one native tree; the NGX/C++ build prerequisite is gone from every script and
from `doctor`; the shipped DLL path is Rust; the ABI contract is snapshot-pinned and the two orphans
are documented; the C++ tree stays readable at tag `cpp-reference-2026-12-13`; the install package
ships a Rust DLL with the five AMD DLLs, the AMD notice and the full licence, verified.

**What you are accepting with it:**

1. **An unmeasured renderer.** No in-world run, validation session, parity capture or benchmark
   exists at `44dbb8b`. The last GPU-lane pass in the factory record is from 2026-12-13 (§2.4).
2. **A visual residual as a known, tracked item** — clouds 56.7 %, foliage 21.5 % of the dynamic
   squared error, i.e. the non-opaque material path, not the wall/sky/AA path. This is the item Q5
   explicitly declined to waive; accepting the merge without waiving it puts a known visual delta
   into the default profile.
3. **A temporarily weaker evidence pipeline**: the mask gate fails until item 5 is closed, and
   `check.ps1` marks every Rust row `CHECK` against the C++ baseline until item 6 is closed. For a
   window, "the gate is green" is not available.
4. **A one-way door on measurement.** After the merge, a fresh C++ capture needs a tag worktree
   **and** a C++ DLL built with the NGX SDK. `git revert` restores sources, never the gitignored
   binaries.
5. **A reduced ABI gate** until someone runs it against a tag checkout.
6. **No public release.** Legal, signing and the release base are still open (§3 items 3, 4, 11).

**Cost of being wrong:** bounded and reversible *in git*, expensive *in binaries*. The realistic
failure is "a visual/perf regression is found, and the live C++ oracle needed to measure it is gone".
Everything else (ABI, packaging, factory statics) is reproducible on any checkout.

### 6.2 If you wait

**What waiting buys:** the mask gate fixed or explicitly reduced; a 3-launch Rust baseline that
`check.ps1` can actually grade; a cloud-free or cloud-excluded dynamic gate with its own A/A floor;
the 10-minute soak; the step-0 rollback kit and the AC8 oracle archive; a client/GPU pass on the exact
merge commit. That is roughly one GPU/client window plus one engineering day, and it converts rows 3,
5 and 10 of §2 into measured results — while leaving row 4 as the pure owner call it already is.

**What waiting costs:** the repo keeps two native trees, one of which cannot be built without the
NGX SDK, so the "one tree" product claim (`PRODUCT.md` §0.2/§7) stays unmet; every downstream release
step (signing, notice publication, install QA) stays blocked behind it; and the delta between
`f8913f2` and `44dbb8b` grows with each main commit, because the candidate is no longer a
fast-forward.

**What waiting does not buy:** the dynamic residual will not close by waiting — the attribution says
it is a translucent/cutout path difference (clouds + leaves), which is W6 renderer work, not
measurement. Only Q5's *waiver* or that fix closes row 3.

### 6.3 The split I would put to you (recommendation, not a decision)

- **Merge is separable from release.** Merge now on the strength of §2 rows 1, 6, 7, 8 (all green,
  reproducible), if and only if you simultaneously (a) archive the rollback kit, (b) record the Q5
  waiver or block the default from shipping, and (c) require items 5/6 to close before any release
  tag. Rationale: the merge's value is the single native tree, and its cost is measurement ability —
  so buy back measurement (kit + oracle archive) at the same moment.
- **Do not sign or publish** until items 3 (legal), 4 (signing), 11 (release base) and 12 (in-client
  install QA) close. A merge and a release are different gates, and only the first is ready.
- **Rebaseline D4's lever** (§4.4) to "correctness-first" before authorizing LOD work; the current
  wording reads as a performance decision when the measurement says it is a correctness one.

---

## 7. Stale claims this packet does not repeat

| Stale claim | Where it still appears | Superseded by |
|---|---|---|
| "Java defaults are off (`rt_shadows=0`, …); a fresh install gets no RT/FG/NRC" | [OWNER-DECISIONS.md](OWNER-DECISIONS.md) §2.0 | `632e38b` — the tree at `f8913f2`/`44dbb8b` is all-on (`renderScale = 67`, `rtNrc = 1`, …) |
| "W6/W7 — not started" | [STATUS.md](STATUS.md) §2 wave table | same file §1 "W7 cutover: prepared, not merged" + this packet §1 |
| "Open owner decisions: name / v1 scope / AMD DLL distribution / all-on vs clean" all four open | [STATUS.md](STATUS.md) §5 and §1 "Open default decision" | [OWNER-DECISIONS.md](OWNER-DECISIONS.md): D2/D3/D7/D8 decided; D1 deferred; Q4/Q5 open |
| Candidate tip `c0ca87b`; "merging into main fast-forwards" | early candidate header | corrected in `docs/W7-MERGE-CANDIDATE-2026-12-14.md`; the refreshed candidate `fda1adb` contains current main `d6bc3f6`, so the merge into main fast-forwards |
| "820 = 3,678 debt" as a current reading | [OWNER-DECISIONS.md](OWNER-DECISIONS.md) A5/§3 D6; [W7-CUTOVER-PLAN.md](W7-CUTOVER-PLAN.md) G3 | `8006681` fixed the class: a fresh debug-layer session has **0** `id=820`; the full matrix is unre-run (row 5) |
| "Baseline is 79.1 fps / all-on / HDR10" as the *current* build | [STATUS.md](STATUS.md) §1 | still the committed baseline, but it is the **C++** DLL — no Rust baseline exists (item 6) |
| "`native/` is deployable for A/B" | [STATUS.md](STATUS.md) §1 oracle row (this branch) | on the candidate, the oracle is **tag-only**: `native/` deleted, `-DllSource oracle` refused |
| "PRODUCT says W7 completed / no shim" | [W7-REVIEW-2026-12-14.md](W7-REVIEW-2026-12-14.md) §0 and §3.11 | the candidate corrects both: "prepared as a merge candidate" and the SEH TU is named |
| "A/A floor C++ 47.56 / Rust 30.88" | [PARITY.md](../renderer/docs/PARITY.md) "Bench artifact audit" | superseded by the stable-settle remeasure: C++ 48.20–48.46, Rust 46.67–47.16, cross 36.47 |
| `RUST-BASELINE-DRAFT` numbers as a baseline | [RUST-BASELINE-DRAFT-2026-12-14.md](RUST-BASELINE-DRAFT-2026-12-14.md) | the draft itself: n=1, different operating point, "do not replace `baseline-matrix.jsonl`" |

---

## 8. Evidence index

| Claim | Artifact |
|---|---|
| Candidate contents, conflicts, CPU checks | `swarm/w7-merge:docs/W7-MERGE-CANDIDATE-2026-12-14.md` §1–§4, §7 |
| Candidate's W7 side, deletion, rescue, revert | `swarm/w7-merge:docs/W7-CUTOVER-2026-12-14.md` §1–§5 |
| Independent audit of the W7 side (30 checks) | [W7-REVIEW-2026-12-14.md](W7-REVIEW-2026-12-14.md) §2–§4 |
| Gate definitions G1–G9, AC1–AC9, steps 0–10 | [W7-CUTOVER-PLAN.md](W7-CUTOVER-PLAN.md) §3–§5; [OWNER-DECISIONS.md](OWNER-DECISIONS.md) §4 |
| Static + all-on + HDR/FG parity | [PARITY.md](../renderer/docs/PARITY.md) §"Current evidence"/"All-on Redstone parity" |
| A/A floors | [AA-REPRO-2026-12-14.md](AA-REPRO-2026-12-14.md) |
| Cloud/foliage attribution, gate implication | [DYNAMIC-GAP-ANALYSIS-2026-12-14.md](DYNAMIC-GAP-ANALYSIS-2026-12-14.md) §4–§9 |
| ABI contract | [ABI.md](../renderer/docs/ABI.md); `renderer/tools/abi/data/cpp-exports.txt` |
| Factory CPU lane + its caveat | [FACTORY-VERIFY-2026-12-14.md](FACTORY-VERIFY-2026-12-14.md) §"Most important risk" |
| Release packaging matrix and blockers | [RELEASE-CANDIDATE-2026-12-14.md](RELEASE-CANDIDATE-2026-12-14.md) §3, §7, §9 |
| AMD bundle licence questions | [DLL-BUNDLE-NOTICES.md](DLL-BUNDLE-NOTICES.md) §6 |
| Committed baseline | `bench/baseline-matrix.jsonl` (9 rows, `8036c52a…`) |

**Reproduce the CPU surface** (no client, no GPU; mirrors the candidate's §6):

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-renderer.ps1
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\test-renderer.ps1
$py = "$env:USERPROFILE\.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe"
& $py renderer/tools/abi/gen_abi.py --check
& $py renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
& $py renderer/tools/abi/stub_audit.py --json
& $py factory/cli.py check-static --json
& $py factory/cli.py run start --tier unit      # then run wait / run report
```

Expected: build exit 0; tests 0 failed; `199/199 missing=0 extra=0`; `unaccounted=[]`;
`check-static` fail=0 (1 context-budget warn); unit run verdict `pass`. None of these touch the
renderer's image, so none of them can upgrade row 2, 3, 4 or 10.

---

*Prepared 2026-12-14 (Asia/Bangkok) at candidate `44dbb8b`. It records decisions; it does not make
them. Nothing here changes a shipped default, a baseline, or the state of `native/`.*
