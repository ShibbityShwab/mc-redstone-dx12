# Swarm review — 2026-12-14

Reviewer: `swarm-verify` (worktree `mc-redstone-dx12-swarm/verify`, branch `swarm/verify`).
Scope: the other `swarm/*` worktree branches plus the main uncommitted changes, read-only.
No Minecraft client, GPU lease, deploy, or `native/` edit was used; every command below is
CPU/read-only.

**Pinned base:** `redstone-render` at `5507f90` (`gate(W6): automated C++/Rust parity runner with
StableSettle`), snapshot **2026-12-14 12:59 +07**. The lead integrated agents while this review ran:
at review start the base was `62488c1`, and the ABI work I was asked to review as *uncommitted*
landed as `dc4c11c`; the parity runner landed as `5507f90`. SHAs below are the ones reviewed; if a
branch has moved since, re-diff before merging.

Why this matters: almost every branch was cut from `ea3c773`/`a935522`, and `redstone-render` is now
17 commits past `a935522` (29 past `ea3c773`). Nothing below is a clean "merge as-is" without a
rebase/conflict decision.

---

## 0. Verdict

| Branch | Tip reviewed | Own commits | Merge vs `5507f90` | Verdict |
|---|---|---|---|---|
| `swarm/bench-analysis` | `c42e6d4` | 1 | clean | **Already landed** — drop branch |
| `swarm/factory-cases` | `72d62ac` | 5 | clean | **Already landed** — drop branch |
| `swarm/shader-audit` | `226374d` | 1 | parity.rs add/add only (content already on main) | **Already landed** — drop branch |
| `swarm/nrc-dynamic` | `3fae7e7` | 1 | clean code; 2 doc conflicts | **Cherry-pick code after resolving docs**; needs in-world reset/promotion proof |
| `swarm/jni-perf` | `26e7d90` | 1 | clean | **Needs one fix** (oracle-equivalence of skipped array validation) then cherry-pick |
| `swarm/java-cleanup` | `031722e` | 1 | **conflict in `Dx12Config.java`** | **Needs rebase + Java build/test evidence** |
| `swarm/nrc-resync` | `4e9bd74` → rebased `870bdff` | 1 | clean after rebase | **Owner decision required** (edits frozen `native/`); technically correct |
| `swarm/multidraw` | `500f565` | 1 | clean | **Drop** — landed then reverted after in-world chunk loss |
| `swarm/w7-dryrun` | `08ae875` | 1 | 9 conflicts | **Drop/hold** — rehearsal only, owner gate, deletes frozen tree |
| `swarm/docs-audit` | `a935522` | 0 | — | **Not reviewable** — uncommitted WIP in its worktree |
| `swarm/perf`, `rdna`, `repro`, `security` | `a935522` | 0 | — | **Empty branches** — no commits; confirm no work was lost |
| `swarm/verify` | this commit | 1 | — | This report |

There is **no branch that should be merged as-is right now**. Three are already integrated, one was
proven wrong and reverted, one is a 129-file rehearsal, two carry ABI/renderer risk that deserves
either a test fix or an owner decision, and one is uncommitted WIP.

---

## 1. Already-landed branches (drop, do not re-cherry-pick)

### `swarm/bench-analysis` — `c42e6d4`
One commit adding `docs/PARITY-BENCH-ANALYSIS-2026-12-14.md` (477 lines). The same patch is already
on `redstone-render` as `e2a7ee0`; `git patch-id` is identical (`d9e3693…`) and the file diff between
`c42e6d4` and `e2a7ee0` is empty. The doc is an honest, useful audit (see §5 for its numbers), but
**the branch is redundant** — merging it again would only be a no-op or a conflict.

### `swarm/factory-cases` — `72d62ac`
Five commits adding the W6 CPU gates/cases. All five patch-ids match the main commits
`c9f1055…62488c1` exactly (`d0e577e…`, `8431fe9…`, `295da8c…`, `0d657bc…`, `88b4531…`), including the
last "re-audit sink log hash/size" fix. Already landed; drop the branch.

### `swarm/shader-audit` — `226374d`
Patch-id matches main `13906b3` exactly (`f7bf814…`); main then added `48d680d` (post-guide hash pin)
on top. The branch's only merge conflict is `renderer/crates/shaders/tests/parity.rs` (add/add against
the already-landed, later-modified copy). Nothing to merge; the audit's test counts are verified in
§4.

---

## 2. Cherry-pick candidates

### 2.1 `swarm/nrc-dynamic` — `3fae7e7` (recommended first code cherry-pick)
One commit: `renderer/crates/ffx/src/radiance_cache.rs` (+172/−24), `docs/STATUS.md`,
`renderer/docs/PARITY.md`, new `docs/NRC-DYNAMIC-PARITY-2026-12-14.md`.

What it gets right:
- Correctly refutes the earlier attribution of the ~6% `rt-radiance` delta to NRC: that line is written
  by the RR direct-diffuse prepare pass before `dx12NrcFrame`, and the same delta appears with NRC off.
- Four real oracle-parity fixes: learning-rate re-push schedules `FFX_RADIANCE_CACHE_RESET`; the
  five provider buffers get the one-time `COMMON → UNORDERED_ACCESS` promotion; engine working buffers
  are created in `UNORDERED_ACCESS`; the LR schedule counts the current frame the same way as
  `nrc_gi.cpp`.
- Adds CPU tests for reset scheduling and half-life math (`cargo test -p redstone-ffx --lib`: 90
  passed claimed; not re-run here). No Java/ABI/C++ change; the ABI is untouched.

Risks:
- Textual merge is clean for code but **conflicts in `docs/STATUS.md` and `renderer/docs/PARITY.md`**
  because main was edited after `ea3c773`. Resolve the docs by hand; do not drop main's newer text.
- Explicitly **not image-verified** (no client/GPU). The reset and buffer-state changes can only be
  proven by a leased `DX12_NRC_LIVE=1` run showing `RESET #n … reason=init` and the one-time promotion
  line. Until then it is code-verified, not parity-verified.
- Its doc records the NRC header asymmetry (old oracle header `eba62f2b…` vs source `ba30a880…`),
  which is the conflict in §2.3: do not land it together with a half-done header resync.

### 2.2 `swarm/jni-perf` — `26e7d90` (needs one fix, then cherry-pick)
One commit: `bridge.rs` lean push marshalling, Java `DX12_PROF_DRAW` phase counters,
`renderer/tools/jni-bench/` (standalone JNI benchmark), `docs/JNI-DRAW-OVERHEAD-2026-12-14.md`, and an
unimplemented `ABI-V2-CANDIDATE.md`. It merges cleanly and keeps ABI v1 at 199 exports.

The measurable claim is credible but narrow: removing six `GetArrayLength` round trips saves
~0.09–0.11 ms/frame of ~2.22 ms `drawIndexed`; the doc explicitly says it does **not** close the fps
gap and lists what remains unattributed. That is a good, honest report.

**Defect to fix before landing:** the old bridge pre-checked **all six** parallel arrays against
`count`, exactly like the frozen C++ oracle. The new code only reads/validates the arrays the decoded
binding kinds actually use, and only discovers a short array in `GetArrayRegion`. A short/null
`lengths`/`texelFormats`/`views` array in a CBV-only push is now accepted where the oracle rejected it.
The error message is preserved only for arrays that are read. This is low practical risk (the Java
caller always passes capacity-sized scratch arrays), but it is a behavioural divergence from the
frozen contract and the doc overstates "still rejected". Add a test that passes a short *unused*
array and asserts the oracle's `parallel array … has N entry/entries` message, or restore the preflight
(the measured saving is small relative to the contract risk).

Also: no in-client measurement. The instrumentation is opt-in and well contained (three clock reads
only when `DX12_PROF_DRAW=1`; counters reset in the existing block), so landing it does not affect the
default path.

### 2.3 `swarm/nrc-resync` — `4e9bd74`, rebased `870bdff` (owner decision, not routine)
One commit regenerating `native/src/nrc_gi_hlsl.h` from `native/shaders/nrc_gi.hlsl`, adjusting
`native/shaders/embed-nrc.ps1`, and flipping the catalog/test expectation from `HeaderSync::Stale` to
`InSync`. Independent verification of the committed content:

```
native/shaders/nrc_gi.hlsl            sha256 ba30a88076ae4fbf…  (51,534 B)
renderer/crates/shaders/hlsl/nrc_gi.hlsl sha256 ba30a88076ae4fbf…  (byte-identical)
header recorded source sha256          ba30a88076ae4fbf…
concatenated R"NzRcGi(...)NzRcGi" body 51,530 B, sha256 ba30a88076ae4fbf… (== source)
```

So the regeneration itself is correct, and the branch now merges cleanly into `5507f90` after its
rebase (the earlier conflict was resolved by rebasing onto `13906b3`).

But two things make this an owner decision, not a merge:
1. **It edits the frozen C++ tree.** `AGENTS.md` freezes `native/` at `cpp-reference-2026-12-13`
   ("no new C++ features"). This is a generated build artifact plus a generator comment change, not a
   feature, but after the edit the working tree no longer matches the tag it claims to be the oracle.
   The prebuilt oracle DLL still contains the old 1281-line body; a future C++ rebuild would silently
   produce a different oracle. That is a provenance decision (`docs/PROVENANCE.md` is changed by the
   commit) for the owner.
2. **It conflicts with the already-landed shader-audit position.** `13906b3` deliberately records the
   header as stale-but-self-consistent and pins `cpp_sha256 = eba62f2b…`; this branch replaces that
   with `ba30a880…` + `InSync`. Both are defensible; mixing them would leave the catalog, the header,
   and the test expectations disagreeing. Choose one:
   - keep the frozen header and the shader-audit state (status quo), or
   - approve the resync, land this branch, rebuild the oracle, and re-run the long-warm A/B.

Also note the branch was rebasing while this review ran (`4e9bd74` → `f8293c4` → `870bdff`); re-diff
after it settles. Its claim of `cargo test -p redstone-shaders` must be re-run post-rebase, together
with the already-landed `tests/parity.rs`.

### 2.4 `swarm/java-cleanup` — `031722e` (needs rebase + build evidence)
One new commit: remove the retired DLSS/XeSS/NGX config surface (13 files, +127/−288). It keeps the
frozen ABI declarations in `Dx12Native.java` — the diff there is 10 added comment lines and one comment
edit, no signature change (good; 197/199 preserved). Old properties are stripped before parsing and
disappear on save; `CfgCompatTest` is extended.

Blockers:
- **Merge conflict in `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java`** against main's
  `632e38b` (all-on fresh-install defaults + migration tests). This is exactly the file where the
  branch's stale base hurts most.
- No build/test evidence in the commit or tree (no `gradlew` output, no test log). Because the change
  touches `Dx12Backend`, `Dx12GpuSurface`, `Dx12LodRenderer`, `Dx12RtShadowDriver`, `DlssFrameCapture`,
  and three mixins, a Java build plus the config-compat test is required, not optional.
- The semantics ("retired keys are ignored, values never parsed") need a check that no live path still
  reads them after the field removal.

Do not land this on top of `632e38b` without re-running the migration tests.

---

## 3. Drop / reject

### 3.1 `swarm/multidraw` — `500f565` — **proven wrong, drop**
The branch sets `maxDrawIndirectDrawCount` from 0 to 65535. Main actually integrated it (`8116776`),
measured it in world, and reverted it (`3e46922`). The evidence is committed as `2d332fc`
(`docs/STATUS.md` + `docs/evidence/multidraw-chunkloss-2026-12-14.png`):

```
drawIndexedCalls/frame 1188 -> 8, native indirect drawCount=280, smoke 100.1 fps
BUT the capture shows a missing terrain chunk (the 26.3 chunk-loss signature) => speed invalid
```

The branch still contains the change and its commit message honestly calls the risk open. **Drop it**
or keep it only as an experiment; do not cherry-pick. Current `Dx12Device.java` correctly has
`maxDrawIndirectDrawCount = 0`.

### 3.2 `swarm/w7-dryrun` — `08ae875` — **rehearsal only, hold**
166 files changed: deletes the whole `native/` tree (78 source + 16 tests + 17 third-party + 11 shaders
+ 3 tools + build lane = ~129 files), moves 4 files into `renderer/`, and rewires build/deploy/factory
docs and policy. The doc is unusually thorough (release build, `cargo test --workspace`, 12/12 static
checks, unit run `RUN-20261214-124315-d756cc` 15/15, 29.9 s), and as a **dry run** it is valuable.

It is not a merge candidate: it conflicts in 9 files against `5507f90` (LICENSE, NOTICE, STATUS,
factory README/policy, shader catalog/tests, docs), it deliberately deletes the frozen C++ reference
before the owner's W7 gate, and it flips the factory shader tier from GPU to CPU. The W7 cutover needs
an owner decision and a clean rebase; until then this branch must not be merged.

### 3.3 `swarm/docs-audit` — no commit, WIP
At final snapshot its worktree has uncommitted edits to `docs/STATUS.md`,
`renderer/docs/PARITY.md`, and `docs/OWNER-DECISIONS.md` (roughly +219/−85 at the earlier snapshot).
This looks like an in-progress reconciliation with the bench audit; nothing is committed, so it cannot
be reviewed or cherry-picked. Its agent should commit or discard, not merge the worktree.

### 3.4 Empty branches — `perf`, `rdna`, `repro`, `security`
All four point at `a935522`, are clean, and contain **zero own commits**. Either their work was
applied directly to `redstone-render` by the lead (plausible: `632e38b` java/config, `92ff22b`
release/bundle, `183fcc5` scripts, `6f6578f` bench, `dc4c11c` ABI, `5507f90` parity gate) or it was
lost. Confirm with the owners before deleting the branches; there is nothing to cherry-pick here.

---

## 4. Verified counts and claims (independent)

### ABI v1 — verified
```
python renderer/tools/abi/gen_abi.py --check
  OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17 unaccounted=0
     signatures=197 cpp_sigs=197 cpp_sig_exceptions=1 doc=fresh regen=safe cpp_sources=13  (exit 0)
python renderer/tools/abi/stub_audit.py --json
  exports=199 implemented=182 stubs=17 intentional=17 unaccounted=[]  (exit 0)
javap -p -s Dx12Native.class | gen_abi.py --verify-javap -
  javap OK java=197 descriptors=197  (exit 0; JDK 25, class built 2026-12-14 12:52)
python -m unittest discover -s renderer/tools/abi -p test_gen_abi.py
  22 tests, OK
```
Direct counts: `Dx12Native.java` has **197** `public static native` declarations; the manifest has
**199** methods; the checked-in Java snapshot has **197** descriptors. The one documented C++/Java
divergence is real: `dx12AsyncSendCommandsReady` is declared `boolean` in Java (`Dx12Native.java:588`)
while the frozen bridge returns `void` (`native/src/jni_bridge_p3.cpp:405`); the only call site
discards it (`Dx12CommandEncoderBackend.java:746`), and the Rust bridge returns a real boolean.

Residual weaknesses in the new gate (not blockers, but the "no unverified edge" wording is too strong):
- `_cpp_type_matches` is deliberately type-erased for `jobject`/`jarray`: a `jobject` C++ bridge
  matches *any* object descriptor, and `jarray` any array descriptor. A ByteBuffer↔callback swap in
  the frozen bridge would pass.
- The exception file is keyed by **symbol name**, so any future mismatch on
  `dx12AsyncSendCommandsReady` is silently blessed by the existing entry.
- `--check` prints `cpp_sigs=197` but does not assert that it compared all 197 Java methods; a parser
  miss (e.g. a bridge written through a macro) would lower coverage without failing. Assert
  `checked_cpp == len(java)` (minus documented exceptions/orphans) and add a fixture for a missing
  bridge.

### Shader-audit test counts — verified statically
On current `redstone-render`: `src/catalog.rs` 12 + `src/artifacts.rs` 4 + `src/digest.rs` 4 +
`src/uniforms.rs` 5 = **25 unit**, `tests/catalog.rs` **12**, `tests/parity.rs` **8**, plus 1 doctest.
This exactly matches the shader-audit doc's "25 + 12 + 8 + 1". Not executed here (build-time DXC / CPU
test run); counts are structural, the pass claim is the branch's own.

### NRC header resync — verified byte-for-byte
See §2.3. The regenerated header's raw-string body equals `native/shaders/nrc_gi.hlsl` exactly
(51,530 B, sha `ba30a880…`), and the pinned Rust copy equals the same source. The one earlier
shader-audit claim that the old test parser dropped chunk-leading newlines is consistent with the two
hashes (`eba62f2b…` recorded old body vs `a3d64df8…` lossy extraction).

### Factory static gates — pass, with a self-attestation caveat
`python factory/cli.py check-static --json` on `5507f90`: **17 checks, fail 0** (one `context_budget`
warn), including `static.abi_stub_audit`, `static.validation_log_policy`, `static.parity_evidence`,
`static.lod_floor`, `static.feature_status`.

Two evidence-quality limits worth recording:
- `check_parity_evidence` does **not** recompute PSNR/MAE from the PNGs. It recomputes the pass
  boolean from the numbers declared in `renderer/tools/parity/evidence.json`, checks that the numbers
  meet the thresholds, and validates only that each capture is a PNG ≥1280×720. A fabricated
  `wallPsnr` with any valid capture passes. The doc's "recomputes … and verifies the captures" reads
  stronger than the code.
- `check_validation_log_policy` re-audits the local sink only if
  `dll-diag-validation-prehdrfg.log` is present relative to the repo root. In a clean checkout it
  trusts `evidence.json`. I did verify the pinned log: **1,909 bytes, sha256
  `684a493c…b1a9596d`**, exactly matching `renderer/tools/validation/evidence.json`, and the policy
  is 0 errors / 0 corruption / warning 820 only.
- CASE-0015…0018 were accepted against candidate `08fbb29` with run reports under ignored
  `factory/runs/`. The cases record run ids and check names, but a clean checkout cannot replay the
  acceptance reports; that is by design for runs/evidence, but it means the case history is a
  pointer, not self-contained evidence. Consider committing a compact report hash/row per case.

### Bench-analysis numbers — corpus drift, conclusions still stand
The doc pins 68 files / 77 rows / 42 rows ≥118 fps / 23 Rust DLL shas. The live working tree now has
**70 matrix files / 79 rows / 44 rows ≥118 / 25 distinct DLL shas**, because new runs were appended
after the audit. `bench/matrix-*.jsonl` is **gitignored**, so the audit's exact corpus is not
reproducible from a clean checkout. The central conclusion — **no `fps` value below the 120 cap is a
throughput measurement; 3× disagreements exist between identical recorded configs; dynamic A/A noise
(47.56 dB C++ vs 30.88 dB Rust) exceeds the 26.6 dB published C++↔Rust number** — is not affected by
the extra rows and is the most important context for any perf claim in the swarm (including
`jni-perf`'s 0.09–0.11 ms and `multidraw`'s 100.1 fps).

### Frozen C++ / user-instance path audit
- Branches touching `native/`: **only** `swarm/nrc-resync` (2 files, §2.3) and `swarm/w7-dryrun`
  (deletes/moves ~129 files, §3.2). No other branch touches `native/`.
- No branch writes a user-instance path. `swarm/factory-cases` uses a fake `TestUser`/`New World`
  fixture; `w7-dryrun` and `docs/PARITY-AUTOMATION.md` mention `DX12-26.4-factory` only as the
  dedicated factory instance. The landed `scripts/parity-gate.ps1` refuses any `-InstanceId` that is
  not the factory instance, checks `factoryInstanceDir` against the resolved `-PrismInstances`, requires
  the instance to be provisioned, and refuses on user hold/unowned clients/lease held — the safety
  design is correct on read, but I did not execute it (no client).
- Main uncommitted work (now landed) touched no `native/` paths.

---

## 5. Main uncommitted review (at 12:56; now `dc4c11c` + `5507f90`)

At review start the tracked diff was the ABI signature gate (`renderer/tools/abi/gen_abi.py`
+991/−83, new `data/java-signatures.txt`, `cpp-java-signature-exceptions.txt`, `test_gen_abi.py`,
`ABI.md`/manifest/docs/`PORTING-MANIFEST*`), `Dx12AsyncContext` comment, and the untracked
`scripts/parity-gate.ps1` + `docs/PARITY-AUTOMATION.md`. It then landed as `dc4c11c` (ABI) and
`5507f90` (parity runner); at final snapshot the only untracked path is `java-mod/logs/`.

Verified on the landed content: all ABI numbers above, 22 tests, javap 197/197, `--check` exit 0.
The `Dx12AsyncContext` diff is comments only: it corrects "default 4 workers" to **8**, and the code
already has `DEFAULT_WORKERS = 8` (`MAX_WORKERS` also 8), so no behavioural change.

`scripts/parity-gate.ps1` (1,497 lines) has good instance/lease/process guards and a `-DryRun` path
that validates the plan without acquiring a lease or launching; the doc says 8 launches for the
default cases. It has **no executed evidence in the repo** (`factory/evidence/` is ignored) and is a
large single script, so run `-DryRun` first and one live parity run (factory instance only) before
treating it as the W6 gate. `bench.ps1 -StableSettle` exists on main; the runner opts in explicitly.

Residual untracked item: `java-mod/logs/` (six ~666 B gzip files plus `latest.log`, 4 KB of JUnit
output). `.gitignore` has `*.log` but not `logs/`, so `git add -A` would commit test logs. Add
`java-mod/logs/` to `.gitignore` or delete the directory.

---

## 6. Top risks, rank-ordered

1. **`swarm/multidraw` can be re-merged by mistake.** It is a one-line device-limit change that looks
   harmless and the branch is still open, but it was already landed and reverted with a committed
   missing-chunk capture. Keep it out of every merge queue.
2. **NRC provenance split.** Three branches now encode different answers for the same header:
   shader-audit (landed) says stale-but-self-consistent; nrc-dynamic says the asymmetry is known and
   the oracle DLL must not be trusted for NRC A/Bs; nrc-resync regenerates the frozen header and flips
   `HeaderSync` to `InSync`. Landing nrc-resync without rebuilding the oracle changes what "the
   frozen oracle" means; keeping both is worse. Owner must pick, then re-run the long-warm A/B.
3. **JNI validation relaxation in `swarm/jni-perf`.** The frozen bridge validated all six parallel
   arrays up front; the new path validates only the arrays it reads. Low practical impact, real
   contract divergence, and the doc claims the oracle message is preserved for every short array. Fix
   the test/doc or restore the preflight before merging.
4. **Factory parity gate is partly self-attested.** `static.parity_evidence` trusts the numbers in
   `evidence.json` and checks only PNG existence/size; a clean checkout cannot re-derive the accepted
   case runs. This is weaker than "recomputes the gate" and should be tightened (hash the captures and
   recompute PSNR/MAE from them) before it is used to close cases.
5. **ABI gate overstatement.** `jobject`/`jarray` erasure and name-keyed exceptions limit the C++
   comparison, and a silent bridge-parser miss lowers `cpp_sigs` without failing `--check`. The
   contract is materially stronger than before, but "no unverified edge" should be softened or the
   gap closed with an explicit count assertion/fixture.
6. **Stale bases everywhere.** Active branches are 17–29 commits behind `redstone-render`; only three
   landed. `java-cleanup` already conflicts with main's config commit; `nrc-dynamic` conflicts only in
   docs; `jni-perf` merges today but its `bridge.rs` context may not survive the next W6 change. Rebase
   everything before the next review round.
7. **`java-mod/logs/`** is untracked and not ignored — an easy accidental commit of JUnit output.

---

## 7. Recommended order

1. Drop the three landed branches (`bench-analysis`, `factory-cases`, `shader-audit`); keep their
   commits as history. Drop `multidraw`.
2. Resolve the docs conflicts and cherry-pick **`nrc-dynamic`** code; then run the one leased
   `DX12_NRC_LIVE=1` proof (reset line + promotion line). Do not claim parity before it.
3. Decide NRC provenance. If the owner approves the frozen-tree resync, land **`nrc-resync`**, rebuild
   the C++ oracle, and re-run the long-warm A/B; otherwise keep the current stale-header pin and treat
   `nrc-resync` as parked.
4. Fix `jni-perf`'s array-validation test/doc, then cherry-pick and run one `DX12_PROF_DRAW=1` in-world
   pass to confirm `P3 drawpath` actually attributes the residual.
5. Rebase **`java-cleanup`** onto current `Dx12Config` and run the full Gradle build + config tests
   before considering it.
6. Keep **`w7-dryrun`** as the W7 rehearsal artifact; do not merge before the owner gate.
7. Ask `docs-audit`/`perf`/`rdna`/`repro`/`security` owners to commit or confirm empty before cleanup.
8. Tighten the two factory gates and add `java-mod/logs/` to `.gitignore`.

---

## 8. Open questions this review could not settle

- Which of `632e38b`, `183fcc5`, `92ff22b`, `6f6578f`, `dc4c11c`, `5507f90` came from the empty
  branches? Without that mapping, deleting `perf`/`rdna`/`repro`/`security` risks losing an agent's
  only output.
- `swarm/nrc-resync` was mid-rebase (tip moved `4e9bd74 → f8293c4 → 870bdff`) while this was written;
  its clean-merge and byte-identical-header results were verified on the pre-rebase commit and should
  be re-checked after it settles.
- No branch has in-client evidence for its renderer change (`nrc-dynamic`, `jni-perf`,
  `nrc-resync`); all are CPU/code-verified only. Only `multidraw` had in-world evidence, and it was
  negative.
- Exact PSNR/MAE re-derivation from the committed parity captures was not run (it needs the
  `parity_compare.py` ROI/PSNR recomputation over 5 PNGs; feasible, but out of scope for this
  read-only branch review). That is the correct next check for `static.parity_evidence`.
