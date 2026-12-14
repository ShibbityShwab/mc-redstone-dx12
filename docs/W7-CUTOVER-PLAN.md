# W7 cutover plan — delete the frozen C++ renderer, ship Rust-only

**Status: PLAN. W7 is BLOCKED — do not execute any step in §4 until the owner accepts §3 and the
W6 items in §8 are closed or explicitly waived.** This document changes no default and deletes
nothing; it is the ordered, verifiable procedure for the cutover.

| | |
|---|---|
| Branch | `redstone-render` (HEAD `ea3c773` when written, 2026-12-14, Asia/Bangkok) |
| Frozen oracle | tag `cpp-reference-2026-12-13` = `8e07de9` |
| Product contract | `docs/PRODUCT.md` §0.2, §7 (W7 = "delete C++ and the C++ build lane, one native tree") |
| Wave contract | W6 = integration/parity/fix; W7 = cutover (`docs/PRODUCT.md:169-176`, `docs/STATUS.md:61-62`) |
| This session | read-only w.r.t. code, configs, scripts, existing docs and STATUS; this file is the only write |
| Gate owner | owner (shipped defaults, visual quality, dependencies/SDKs, merge to `main` — `factory/policy.json:70-75`) |

The cutover is a **one-way door for measurement**: the moment `native/` is deleted, the project can
no longer produce a fresh C++ capture, a fresh C++ benchmark row, or a fresh
`dumpbin /exports` of the oracle DLL. Every gate that needs an oracle artifact must be closed
(or its artifact archived) *before* §4 step 7.

---

## 1. Current state (verified 2026-12-14)

| Item | Value | How verified |
|---|---|---|
| C++ DLL (untracked) | `native/out/dx12_mc.dll` = also `native/build-native/bin/dx12_mc.dll`, **1,942,528 B**, sha256 `8036c52a2346f7ae135ebc1e8de5585377977f3f68e7148b7c4a648ef5b075ed` | `Get-FileHash`; same hash as `bench/baseline-matrix.jsonl` rows and `docs/STATUS.md:35` |
| Rust DLL | `renderer/out/dx12_mc.dll` = `renderer/target/release/redstone_native.dll`, **3,101,184 B**, sha256 `f2423626a363f0478745712314c6e35216f6e2b03b7236c0d71035e861fd8889` | `Get-FileHash` |
| Factory instance payload | `DX12-26.4-factory`: `dx12mod/dx12_mc.dll` **and** the jar entry `dx12_mc.dll` both = Rust `f2423626…`; jar `redstonerender-1.6-ourDLL.jar` sha256 `50b63ce8dca0330a…` | 3-way hash check (Appendix A.5) |
| ABI | Java declarations **197**, `Java_*` exports **199**, orphan exports **2**, manifest **199**; source-side gate reads **13** `native/src/jni_bridge*.cpp` | `gen_abi.py --check` → `OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17 unaccounted=0 doc=fresh cpp_sources=13` |
| DLL export diff | **199/199**, `missing=0 extra=0` | `gen_abi.py --verify-dll renderer/out/dx12_mc.dll` |
| Stub audit | **199 exports, 182 implemented, 17 intentional stubs, 0 unaccounted** | `stub_audit.py --json` |
| Committed baseline | 9 rows, run tag `hdr-default`, DLL `8036c52a…`, jar `DirectXmod-1.6-ourDLL.jar` (pre-rebrand name) | `bench/baseline-matrix.jsonl` |
| Factory instance | `DX12-26.4-factory` (`factory/policy.json:6`); 5 AMD signed DLLs + `dx12_mc.dll` in `dx12mod/` | directory listing |
| Factory case board | 14 cases = 13 done + 1 cancelled; owner queue only; 0 workable (`docs/STATUS.md:375-390`; `factory/cli.py next --json`) | ledger + `next --json` |

Machine facts that affect every command: Windows PowerShell 5.1 with execution policy **Restricted**
(run scripts through `powershell.exe -NoProfile -ExecutionPolicy Bypass -File`); the system `python`
has **no numpy/Pillow**, so `parity_compare.py` must use the workspace Python from
`Resolve-Dx12Python` (Appendix A.1). GPU/client work is serialized through the factory lease
(`AGENTS.md` §10), and no unowned client may be stopped (`factory/policy.json` `client_kill_scope`).

**Snapshot and concurrency.** Every `file:line` in this document was taken at HEAD `ea3c773` on
2026-12-14. The working tree at that moment also contained other agents' uncommitted edits — visible
in `git status` — including a `-StableSettle` switch in `scripts/bench.ps1`, a substantial in-flight
rework of `renderer/tools/abi/*` and `renderer/docs/ABI.md`, and a `Dx12BenchEntrypoint` change. Two
consequences: (a) line numbers in those files can shift before the cutover — anchor on the named
symbol/function as well as the line; (b) re-run every gate command on the actual cutover checkout
rather than trusting the literals below. The ABI observables (197/199/2, 17 stubs, 0 unaccounted)
still held in the working tree when re-checked.

---

## 2. Inventory of live C++ references

Three classes. **S = shipped-product reference** (must be changed or removed at W7).
**O = frozen-oracle reference** (keep; it is the provenance of the port, not a shipped path).
**P = DLL-provenance surface** (must keep pointing at the build actually being shipped). There is no
hosted CI in this repository (no `.github/`); "CI/checks" means `scripts/check.ps1`, the factory
`static.*` checks, `renderer/tools/abi/gen_abi.py --check` and `stub_audit.py`.

### 2.1 Shipped-product references (break at W7)

| # | File:line | What it does | Class | W7 disposition |
|---|---|---|---|---|
| 1 | `scripts/build-native-26.4.ps1:1,8` | the C++ build lane; output `native/build-native/bin/dx12_mc.dll` + `native/out/dx12_mc.dll` | S | delete the file (step 7) |
| 2 | `scripts/build-native-26.4.ps1:30,36` | `$native = <repo>\native`, `$BuildDir = native\build-native` | S | deleted with #1 |
| 3 | `scripts/build-native-26.4.ps1:32,65` | `-DNGX_ROOT` CMake configure (hard dependency, `native/CMakeLists.txt:35-44` `FATAL_ERROR`) | S | deleted with #1; removes the NGX SDK prerequisite (`docs/PRODUCT.md:107-110`) |
| 4 | `scripts/build-native-26.4.ps1:114-118` | copies the built DLL to `native/out` | S | deleted with #1 |
| 5 | `scripts/deploy-dx12-26.4.ps1:51-52` | default DLL candidates: `native\build-native\bin\dx12_mc.dll`, then `native\out\dx12_mc.dll` | S | **repoint to `renderer\out\dx12_mc.dll`** (step 1) |
| 6 | `scripts/deploy-dx12-26.4.ps1:53-59` | resolves the default; error text "run scripts\build-native-26.4.ps1 first" | S | repoint + reword to `build-renderer.ps1` |
| 7 | `scripts/deploy-dx12-26.4.ps1:138-140` | embeds `$ourDll` into the jar as `dx12_mc.dll` | P | keep; source becomes Rust (step 1) |
| 8 | `scripts/deploy-dx12-26.4.ps1:238` | copies `$ourDll` to `<instance>\dx12mod\dx12_mc.dll` | P | keep; source becomes Rust |
| 9 | `scripts/common.ps1:86-105` | `Resolve-Dx12Ngx`: NGX SDK search incl. `native/third_party/dlss` (L90) | S | delete the function with the C++ lane; `build-renderer.ps1` does not use it |
| 10 | `scripts/common.ps1:189-208` | `Find-Dx12FsrDll`: AMD signed-DLL search incl. `native/runtime` (L193) | S | remove the `native/runtime` candidate; keep `DX12_FSR_DLL_DIR`, `tools/fsr-sdk-2.4/signedbin`, instance copy (see risk R8) |
| 11 | `scripts/common.ps1:210-232` | `Resolve-Dx12FabricApi`: fallback `native/runtime/fabric-api-<ver>.jar` (L226) | S | remove the candidate; instance copy and `DX12_FABRIC_API_JAR` remain |
| 12 | `scripts/check.ps1:82-90` | "build native" step calls `build-native-26.4.ps1`, then deploy | S | call `build-renderer.ps1` instead (step 1) |
| 13 | `scripts/check.ps1:162-169` | numeric gate skips any row whose mask series is null | S | see gate G8: decide fix vs reduced gate before regenerating the baseline |
| 14 | `scripts/check.ps1:203-215` | no-regression patterns (7 + 6 in `-Fast` vs full) | S | three patterns are C++-only text (gate G9); retarget from one verified Rust `dll-diag` run |
| 15 | `scripts/bench.ps1:16` | usage example passes `-DllPath renderer\out\dx12_mc.dll` (already Rust) | S | keep, update wording only |
| 16 | `scripts/bench.ps1:83` | comment: diag workspace derives from `native/src/dx12_diag_log.h` | S | reword to the Rust sink (`renderer/docs/DIAG.md`) |
| 17 | `scripts/bench.ps1:48,460-461` | `-DllPath` passthrough to deploy; **no default of its own** → inherits #5 | P | after step 2 the inherited default is Rust |
| 18 | `scripts/symbolize.ps1:5,13,24` | `llvm-symbolizer` over `native\build-native\bin\dx12_mc.dll` + its PDB | S | delete (or repoint to `renderer\out\dx12_mc.pdb`, `build-renderer.ps1:64-67`, if offline symbolisation is still wanted) |
| 19 | `scripts/gen-tags.ps1:18-20` | ctags index over `native\src java-mod\src` | S | drop `native\src`; keep Java (`tags` is gitignored/local) |
| 20 | `factory/cli.py:66-78` | `REQUIRED_SCRIPTS` includes `build-native-26.4.ps1` + 5 `native/tests/*.ps1` | S | replace with the Rust equivalents (step 3) |
| 21 | `factory/cli.py:56-60,1240-1268` | `static.hlsl_embed_drift` hashes `native/shaders/*.hlsl` against `native/src/*_hlsl.h` (3 embeds) | S | retarget to the Rust catalog (`renderer/crates/shaders`, `hlsl/` 9 files; `build.rs` + `artifacts.rs`) or drop with a replacement check |
| 22 | `factory/cli.py:1423-1457` | `static.sensors` requires `native/tests/build-and-run-dx12host.ps1`, `...-pix-capture.ps1`, `native/tools/pix_present_test.cpp` | S | retarget to `renderer/tools/dx12host` (Rust) and drop/retire the PIX fixture (PIX sensor is report-only, `factory/policy.json:156`) |
| 23 | `factory/cli.py:2235-2250` | `static_steps()` runs in **every** tier → any missing native file fails all tiers | S | must be green before step 7 |
| 24 | `factory/cli.py:2301-2302` | `unit.motion_harness`, `unit.tex_copy_math` ← `native/tests/build-and-run*.ps1` | S | port the two CPU harnesses or retire them with a documented replacement |
| 25 | `factory/cli.py:2313-2322` | `shader.dx12host`, `shader.pix_capture`, `shader.sun_cone` | S | `dx12host` → `cargo run -p dx12host -- --probe-device/--command-smoke`; sun-cone harness is report-only (`factory/policy.json:118`) |
| 26 | `factory/cli.py:2342-2346` | `gfx.build_native` → `build-native-26.4.ps1`, then deploy | S | `build-renderer.ps1` |
| 27 | `factory/cli.py:2372-2376` | `opt.build_native` → same | S | `build-renderer.ps1` |
| 28 | `factory/cli.py:2258` | comment: `native/src/dx12_device.cpp` reads `DX12_DRED` | S | reword (Rust reads it in `redstone-gpu`; the env contract is unchanged) |
| 29 | `factory/cli.py:1081-1089` | tier write scopes include `native/` | S | replace with `renderer/` |
| 30 | `factory/cli.py:2924-2925` | `doctor` "built DLL" check = `native/build-native/bin/dx12_mc.dll` | P | repoint to `renderer/out/dx12_mc.dll` + `build-renderer.ps1` hint |
| 31 | `factory/policy.json:140,152-153` | sensor scripts/target under `native/` | S | update to the Rust sensor |
| 32 | `factory/README.md:127-136,175,179` | documents the C++ sensors/fixture | S | rewrite with the sensor retarget |
| 33 | `factory/tests/test_cli.py:113-119` | asserts the current `REQUIRED_SCRIPTS` list | S | update with #20 |
| 34 | `AGENTS.md:84-92` | build block: `build-native-26.4.ps1`, NGX/CMake/Ninja prerequisites | S | replace with the Rust build block (step 9) |
| 35 | `README.md:114-115,125,132,165` | C++ build command, `native/third_party/dlss` NGX default, "packages the DLL", tree map | S | rewrite for Rust-only (step 9) |
| 36 | `native/CMakeLists.txt:35-44,58,102-110` | NGX `FATAL_ERROR`, target `dx12_mc`, NGX link, PDB | S | deleted with the tree (step 7) |

### 2.2 Frozen-oracle references (keep as provenance; do not delete)

| # | File:line | What it is | Why it stays |
|---|---|---|---|
| 1 | `renderer/docs/ABI.md:10-14` | oracle DLL path, 197/199/2/208 counts, tag | the ABI contract's provenance |
| 2 | `renderer/docs/ABI.md:147-163` | orphan policy; regeneration recipe (`--dump-exports` from `native/out`, `--verify-dll`) | documents why the export set is frozen; recipe must be reworded (see step 4) |
| 3 | `renderer/tools/abi/gen_abi.py:8-9,649,653` | reads `native/out/dx12_mc.dll` and `native/src/jni_bridge*.cpp` | the *checked-in* dump `renderer/tools/abi/data/cpp-exports.txt` is the surviving oracle datum; `--dump-exports` must be documented as unavailable after W7 |
| 4 | `renderer/tools/abi/data/cpp-exports.txt` | 199-export raw `dumpbin` snapshot | **the only machine-readable oracle export set after deletion** — never delete |
| 5 | `renderer/docs/PARITY.md:25-45` | the C++/Rust capture recipe with `-DllPath native\out\dx12_mc.dll` | the parity method; after W7 only the archived C++ PNGs are comparable (see gate G4) |
| 6 | `renderer/docs/JNI-BRIDGE.md:610,1051-1053,1531,1754,2319,2456` | oracle build/verify recipes and per-build DLL hashes | provenance history |
| 7 | `renderer/docs/FFX.md:1572` | C++ parity capture command (`-DllPath native\out\dx12_mc.dll`) | same as #5 |
| 8 | `renderer/docs/PORTING-MANIFEST*.md`, `CONTRACTS.md`, `VERTEX-DECODE.md`, `*.md` hazard tables | oracle citations by `native/src/<file>:<line>` | the porting contract and its line-level provenance |
| 9 | `renderer/crates/**/*.rs` comments citing `native/src/…:line` and `dx12_*.cpp:line` | port lineage | permanent; deleting source files does not invalidate the citation |
| 10 | `docs/STATUS.md:13-14` | tag `cpp-reference-2026-12-13` = `8e07de9`, oracle role | product history |
| 11 | `docs/PRODUCT.md:15-17,124-128,169-176` | freeze/rewrite decision and W0-W7 waves | product contract |
| 12 | `AGENTS.md:15-16,61` | "C++ tree frozen, no new features" + ownership row | working agreement |
| 13 | `renderer/README.md:3-4,53` | "C++ tree is the oracle; keep it runnable until W7" | must be rewritten at W7 (step 9), not silently ignored |
| 14 | `factory/cases/*.json` write scopes (e.g. `CASE-0003:42`, `CASE-0004:99-101`, `CASE-0006:54-55`) | closed-case evidence captured against C++ files | ledger history; not live paths |
| 15 | `docs/archive/*` | dated reports, incl. `STATUS-26.4-2026-12-09.md` | history |
| 16 | `native/out/dx12_mc.dll` + `native/build-native/` | the oracle **binary** (untracked, `.gitignore` `*.dll`, `build-native/`, `out/`) | must be archived outside git before step 7; `git rm` cannot restore it |

### 2.3 DLL provenance surfaces

| # | File:line | Surface | Post-W7 requirement |
|---|---|---|---|
| 1 | `scripts/build-native-26.4.ps1:120-121` / `scripts/build-renderer.ps1:69-70` | build prints `dx12_mc.dll: <bytes> <time> sha256=<16>` | the Rust build must print the same line |
| 2 | `scripts/deploy-dx12-26.4.ps1:71` | deploy prints `dll : <path> sha256=<16>` | must print `renderer\out\dx12_mc.dll` |
| 3 | `scripts/deploy-dx12-26.4.ps1:144` | `jar packaged: <bytes> sha256=<16>` | unchanged |
| 4 | `java-mod/.../Dx12BenchEntrypoint.java:1374,1392` | every bench row records `build.dllSha256` (from `user.dir/dx12mod/dx12_mc.dll`) and `build.jarSha256` | rows must carry the Rust hash |
| 5 | `docs/HARNESS.md:226,251-256` | baseline validity compares DLL/jar/adapter/config; mismatch marks every verdict `CHECK` | a new Rust baseline is mandatory (§4 step 6, not a precondition gate) |
| 6 | `docs/STATUS.md:35` | baseline build hash | update with the cutover baseline |
| 7 | `factory/cli.py:2924-2925` | `doctor` "built DLL" | repoint (step 1) |
| 8 | `renderer/tools/abi/data/cpp-exports.txt` | frozen export snapshot | keep; it is now the only oracle datum for `--check` |
| 9 | `java-mod/.../Dx12Native.java:57-79` | byte-compares the jar DLL with `dx12mod/dx12_mc.dll`; **copies the jar DLL over the local file when they differ** | the one-DLL invariant (risk R1) |
| 10 | `.gitignore` (`*.dll`, `build-native/`, `out/`, `renderer/out/`) | no DLL is tracked in git | rollback must use an out-of-git archive (§5, step 0) |

### 2.4 Not references

`java-mod/` contains **no** filesystem reference to `native/` or the C++ build; `Dx12Native.java`
only knows the DLL file name and the `dx12mod` extraction directory. The Java adapter therefore needs
no change for a drop-in Rust DLL. `scripts/gfx-suite.py`, `scripts/factory-client.ps1`,
`scripts/offline-*.ps1`, `scripts/world-template.ps1` and `scripts/client-watch.ps1` are
renderer-agnostic. `renderer/tools/abi/stub_audit.py` is Rust-only.

---

## 3. Preconditions and gates

Every gate is a command with an expected result. G1-G3 were re-verified on 2026-12-14; the rest are
recorded from the committed evidence and must be re-run on the cutover build.

| Gate | Requirement | Command (see Appendix A for `$py`) | Expected | State 2026-12-14 |
|---|---|---|---|---|
| **G1** | ABI contract 199/199 | `& $py renderer/tools/abi/gen_abi.py --check`; `& $py renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll` | `OK java=197 exports=199 manifest=199 orphans=2 implemented=182 stubs=17 unaccounted=0 cpp_sources=<13 now, 0 after step 7>`; `expected=199 actual=199 missing=0 extra=0` | **PASS** |
| **G2** | Stub audit 0 unaccounted | `& $py renderer/tools/abi/stub_audit.py --json` | `exports=199 implemented=182 stubs=17 intentional=17 unaccounted=[]` | **PASS** |
| **G3** | Validation errors zero, 820 under policy | run one `DX12_DEBUG_LAYER=1` client run; count from `dll-diag-validation.log` (Appendix A.3) | `ERROR` lines 0; `id=527/538/654` 0; last `[val-totals]` `corruption=0 error=0`; 820 count recorded | **PASS on errors** (STATUS 2026-12-14: 527/538/654 = 0). 820 = **3,678 WARNINGs**, policy open (G6) |
| **G4** | Static and all-on parity | `parity_compare.py --mode static` against archived oracle PNGs (Appendix A.4) | core static: wall PSNR **≥50 dB**, wall MAE **≤0.002** (measured 58.75 dB / 0.00031; whole 53.45 dB); all-on static: wall **50.30 dB** (whole 51.01); HDR10+FG: wall **≥49 dB** (measured 49.82/49.59; whole 50.64/50.15); all `pass=true` | **PASS** on the static gates. Dynamic all-on 37.02-37.50 dB is **informational** (`renderer/docs/PARITY.md:11-13`), not a gate |
| **G5** | LOD decision | read `lod_enabled` default and record the owner call | `lod_enabled=0` (`Dx12Config.java:179,1109`) → LOD off by default; if v1 claims LOD-on parity, the measured **66.1 fps vs C++ 91.1** must be accepted in writing (`docs/STATUS.md:321-334`) | **OPEN (owner)** |
| **G6** | 820 policy | record the count and the disposition | 0 validation errors; 820 is perf-only clear-hint debt (`renderer/docs/JNI-BRIDGE.md:2190`), count stated in STATUS; no unreported 820 | **OPEN (owner)** |
| **G7** | Owner sign-off: name / v1 / AMD DLL distribution | written acceptance in `docs/STATUS.md` §5 or an owner note | all three decided (`docs/PRODUCT.md:245-257`; `docs/STATUS.md:391-398`); also the shipped all-on-vs-clean default (`docs/PRODUCT.md:69-70`, `docs/STATUS.md:46-52`) | **OPEN (owner)** — W7 cannot start without it |
| **G8** | Bench mask coverage (found by this plan) | inspect a fresh Rust row's `maskRaw/maskHand/maskResolved` and `warnings[]` | non-empty mask series, or a written reduced-gate decision | **FAIL today**: Rust rows at `rt_shadows=1` carry empty mask series and 3 × "no mask texture available for sampling" (e.g. `bench/matrix-rust-long-allon.jsonl`, DLL `f2423626…`); C++ rows carry them. `check.ps1:162-169` silently skips null series → mask regression coverage disappears |
| **G9** | No-regression log contract (found by this plan) | one full Rust `dll-diag.log` + `latest.log` from a real run, patterns re-derived | every semantic assertion in `scripts/check.ps1:194-216` has a matching Rust line | **FAIL today** for 3 patterns (risk R5): `rt-hand ok #N` vs Rust `[rt-hand] ok #N`; `rt-denoise ok #N: … signal=direct-diffuse` vs Rust `[rt-denoise] dispatch ok: …`; `presentCallback stats: … fails=0` has no Rust emitter (Rust reports `hudFailures=0`) |

**Interpretation rule (from `AGENTS.md` §9):** a clean negative with numbers is acceptable; an
unmeasured "verified" is not. G4's dynamic number is reported, never gated. G8/G9 are the two gates
this plan adds because they fail *silently or for the wrong reason* at cutover.

---

## 4. Cutover steps (ordered)

Order is deliberate: make the shipped path point at Rust **before** anything is deleted; make the
gates correct **before** deleting what they read; regenerate the baseline **after** the deploy default
changes; delete last; document last; then run the full matrix.

Each step is its own commit on `redstone-render` (the branch is frozen for this session; the executor
commits). Rollback granularity = step granularity (§5).

### Step 0 — Freeze and build the rollback kit (before any edit)

1. Confirm no unowned client is running; take the client lease (`python factory/cli.py lease acquire
   --kind client --owner <name> --ttl 3600 --json`, `client hold --reason "W7"`).
2. Archive, outside git (e.g. `%USERPROFILE%\redstone-w7-rollback\`):
   `native/out/dx12_mc.dll`, `native/build-native/bin/dx12_mc.dll`, the PDB beside it, and a jar
   containing the C++ DLL. The reliable way to get that jar is one packaging-only run before step 1:
   `deploy-dx12-26.4.ps1 -NoLaunch -DllPath native\out\dx12_mc.dll -InstanceId DX12-26.4-factory`,
   then copy the resulting `*-ourDLL.jar` (it embeds the C++ DLL exactly as the baseline build did).
   Record size + sha256 for each file.
3. Archive the oracle evidence inside the repo, in a path the `.gitignore` does **not** cover
   (`bench/*.png` only ignores direct children; `bench/archive/` is not ignored):
   - C++ baseline: `bench/baseline-matrix.jsonl` → `bench/archive/baseline-matrix-cpp-2026-12-14.jsonl`
     (9 rows, DLL `8036c52a…`);
   - the three C++ parity PNGs + JSONL from step 0.4 (below), under `bench/archive/w7-oracle/`.

   **Verification:** `Get-FileHash` of each archive equals the recorded hash;
   `git check-ignore bench/archive/w7-oracle` exits 1 (not ignored).
4. Capture the oracle set **once, now** (requires GPU/client lease, ~10 min):
   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 `
     -Mode matrix -Scenarios bench\scenarios\parity-static.json -Tag w7-oracle-static `
     -PidScoped -InstanceId DX12-26.4-factory -NoBuild -DllPath native\out\dx12_mc.dll `
     -Overrides "amd_fg=0;hdr=0;render_scale=100;hud_native=0;rt_shadows=0;rt_denoise=0;rt_hand_denoise=0;rt_nrc=0" `
     -NoReport
   # repeat with no -Overrides (all-on) -> tag w7-oracle-allon
   # repeat with -Overrides "hdr=2;amd_fg=1" -> tag w7-oracle-hdrfg
   ```
   Copy the `matrix-<tag>-parity-wall-09000.png` and its `.jsonl` from each tag into
   `bench/archive/w7-oracle/` and commit.
   **Expected:** 1/1 row per tag (3 runs total), C++ DLL hash `8036c52a…` in every row;
   PNG size = window size.

### Step 1 — Retarget the build/deploy decision to Rust (no deletion)

Change only the shipped-path resolution:

- `scripts/deploy-dx12-26.4.ps1:51-59`: first candidate `renderer\out\dx12_mc.dll`; keep
  `native\...` as a last-resort fallback **only for this commit** (so an intermediate state still
  works), or drop it now if step 0's archive exists; error text → "run scripts\build-renderer.ps1".
- `scripts/check.ps1:85`: `build-native-26.4.ps1` → `build-renderer.ps1`.
- `factory/cli.py:2342-2346,2372-2376`: `build-native-26.4.ps1` → `build-renderer.ps1`.
- `scripts/bench.ps1:16,83`: usage/comment wording only.
- `scripts/baseline-median.ps1:1-22`: add `-InstanceId` / `-PidScoped` / `-ClientStateFile` passthrough
  to the inner `bench.ps1` call and replace the `Get-Process javaw,prismlauncher | Stop-Process`
  cleanup with the PID-scoped stop (see Step 6 and risk R12).
- `factory/cli.py:2924-2925`: doctor DLL → `renderer/out/dx12_mc.dll`.

**Verify (packaging only, no launch):**
```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\deploy-dx12-26.4.ps1 `
  -NoLaunch -InstanceId DX12-26.4-factory
```
**Expected:** `dll : …\renderer\out\dx12_mc.dll sha256=f2423626…` (or the new build's hash);
`jar packaged: …`; `dx12mod:` lines for the 5 AMD DLLs either copy or "keeping installed";
exit 0. **Failure action:** do not proceed; the default still resolves the C++ path.

### Step 2 — Prove the one-DLL invariant on the factory instance

The jar DLL is authoritative (`Dx12Native.java:57-79` overwrites `dx12mod/dx12_mc.dll` when the bytes
differ), so a stale `dx12mod` copy is invisible until it is not.

**Verify:** run Appendix A.5 (3-way hash). **Expected:** build output = `dx12mod` = jar entry, all
`f2423626…`; jar contains exactly **one** `dx12_mc.dll` entry; the instance `mods/` contains exactly
one `redstonerender-*.jar` plus `fabric-api-*.jar` (deploy deletes `redstonerender*`/`DirectXmod*`,
`scripts/deploy-dx12-26.4.ps1:194-196`), and the 5 AMD signed DLLs are present in `dx12mod/`.
**Failure action:** delete the stale jar/DLL and re-deploy; never "fix" it by copying a DLL only —
the jar will overwrite it on the next load.

### Step 3 — Retarget the gates and factory sensors

- `scripts/check.ps1:194-216`: re-derive the patterns from one verified Rust run, preserving the
  **semantics** (backend up, RT first dispatch, hand denoise, sun-cone ratio, FSR4 blit path, HUD
  composite, TLAS `tlasFail=0`, `rt-shadow ok #N spp/sunAngle`, `rt-hand` depth/mv, RR direct-diffuse,
  FG uplift, HUD callback failures, NRC metric). Do not simply delete a failing gate.
- `scripts/check.ps1:162-169` + gate G8: either restore a mask handle to the Rust path
  (`Dx12BenchEntrypoint.java:899-907`; `dx12RtMaskStats` itself is implemented in Rust,
  `renderer/crates/native/src/exports/w4.rs:348`) or add a replacement mask gate and record the
  reduced numeric gate. **Do not regenerate the baseline while the mask series is empty without
  deciding this** — otherwise `check.ps1` passes with no mask coverage.
- `factory/cli.py:56-78,1081-1089,1240-1268,1423-1457,2235-2250,2301-2302,2313-2322,2258`;
  `factory/policy.json:140,152-153`; `factory/README.md:127-136,175,179`;
  `factory/tests/test_cli.py:113-119`: `static.hlsl_embed_drift` → Rust shader catalog or explicit
  waiver; `static.sensors` → `renderer/tools/dx12host`; unit motion/tex-copy harnesses → port or
  retire; `shader.dx12host` → `cargo run -p dx12host` (PASS-line contract stays); PIX sensor
  report-only → retire with a note; doctor/sensor tests updated.

**Verify:**
```powershell
& $py factory/cli.py check-static --json
& $py factory/cli.py doctor --json
& $py factory/cli.py run start --tier unit
```
**Expected:** `check-static` all `static.*` pass with no path under `native/`;
`doctor` `"built DLL"` points at `renderer/out/dx12_mc.dll`; unit run pass, and
`& $py factory/cli.py selftest` exit 0.
**Failure action:** a `static.*` failure blocks every tier — fix it here, not later.

### Step 4 — Freeze the ABI evidence and make the generator survivable

If the in-flight ABI tooling work (see the snapshot note in §1) has already made full regeneration
independent of `native/`, verify that and skip the options below. Otherwise: `gen_abi.py --check`
reads `native/src/jni_bridge*.cpp` for the doc/stub path; after deletion `cpp_sources` becomes 0 and
the two orphan exports have **no signature** in `renderer/tools/abi/abi_manifest.json`, so a **full
regeneration** (`emit_rust`) fails even though `--check` still passes. Choose one:

1. Add explicit orphan signatures to the manifest (preferred; keeps `ABI.md` regenerable), then
   verify the regeneration is byte-identical:
   `& $py renderer/tools/abi/gen_abi.py && git diff --exit-code renderer/docs/ABI.md renderer/crates/native/src/exports`
2. Freeze `renderer/docs/ABI.md` as a generated artifact and document that regeneration requires the
   archived export snapshot; then remove the `--dump-exports` recipe from the docs.

Also: keep `renderer/tools/abi/data/cpp-exports.txt` and `--verify-dll`; mark
`gen_abi.py --dump-exports` as requiring the archived oracle DLL (it reads
`native/out/dx12_mc.dll`, `gen_abi.py:649`).

**Verify:** `--check` → `OK java=197 exports=199 manifest=199 orphans=2 cpp_sources=<n>`;
`--verify-dll renderer/out/dx12_mc.dll` → `199/199 missing=0 extra=0`;
`& $py renderer/tools/abi/stub_audit.py --json` → `unaccounted=[]`.
**Expected:** no ABI change at cutover — same 199 symbols, same 2 orphans, same 17 intentional stubs.
**Failure action:** if the symbol set changed, stop: that is an ABI change, not a cutover.

### Step 5 — Cut the client over (factory instance first, user instance only in an owner window)

- Deploy Rust with no `-DllPath` (default now Rust) and launch:
  `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\deploy-dx12-26.4.ps1 -InstanceId DX12-26.4-factory`
- Do **not** touch `DX12-26.4` (the user's instance; `AGENTS.md` §2.1/§10) except inside an agreed
  window; the factory instance is `DX12-26.4-factory` (`factory/policy.json:6`).

**Verify (from `latest.log` + `dll-diag.log`):**
```
[dx12] Native library loaded from: <instance>\dx12mod\dx12_mc.dll   (Java, printed by Dx12Native)
Using graphics backend DX12, using drivers: D3D12 driver
[dx12-java] configureSurface: 1280x720 mode=FIFO ok=true
[dx12-hud] composite ok hud=1280x720 backbuf=1280x720
[dx12-fsr] blit-path dispatch ok #...: src=... out=... inputs=depth=REAL mv=REAL
rt-shadow scene: sections=... built=... tris=... tlasSlot=... tlasFail=0
```
**Expected:** the loaded path is `<instance>\dx12mod\dx12_mc.dll` and Appendix A.5 shows the Rust
hash; DX12 (not an OpenGL fallback); validation session present (`DX12_DEBUG_LAYER=1`) with 0 errors;
no `D3D12 self-test failed`.
**Failure action:** a GL fallback invalidates every measurement — read
`docs/STATUS-26.3-d3d12.md` §validation-first and `renderer/docs/FFX.md:1626-1635`.

### Step 6 — Regenerate the baseline against the Rust DLL

Gate G8 decides first (LOD is not part of the harness profile); then record, do not hand-edit.

**Before running it:** `scripts/baseline-median.ps1` today takes no instance/PID-scoped arguments and
its inter-run cleanup is `Get-Process javaw,prismlauncher | Stop-Process -Force`
(`scripts/baseline-median.ps1:22`) — a name/wildcard kill that would take the **user's** client and
launch the user instance `DX12-26.4`, because `bench.ps1` then inherits its default instance. Extend
the script with `-InstanceId`, `-PidScoped` and `-ClientStateFile` passthrough and replace that kill
with the PID-scoped stop (`scripts/factory-client.ps1 -Action stop`) **in step 1**, then use:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\baseline-median.ps1 `
  -Runs 3 -InstanceId DX12-26.4-factory -PidScoped `
  -ClientStateFile bench\w7-baseline-client-state.json
```
This runs `sun-times.json` three times through `bench.ps1` (so it inherits the Rust deploy default),
medians `fps` per row, takes mask/image fields from the first run, and writes
`bench/baseline-matrix.jsonl` (`scripts/baseline-median.ps1:1-44`). Then gate it on the factory lane:
```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -SkipBuild `
  -InstanceId DX12-26.4-factory -PidScoped -ClientStateFile bench\w7-check-client-state.json
```
**Expected:** 9/9 rows; every row `build.dllSha256` = the Rust hash; jar name `redstonerender-*`;
`maskRaw/maskHand/maskResolved` non-empty (or the G8 decision recorded); `CHECK RESULT: PASS`.
**Failure action:** if `check.ps1` fails, fix the *cause* before step 7 — the baseline is the gate
every later change is measured against.

### Step 7 — Delete the C++ tree and the C++ build lane (the irreversible step)

Only after steps 0-6 and all gates green:

- `git rm -r native/` (131 tracked files, 3.19 MB; the untracked `native/out` + `native/build-native`
  are already archived in step 0);
- `git rm scripts/build-native-26.4.ps1 scripts/symbolize.ps1` (or repoint `symbolize.ps1` in the same
  commit if the Rust PDB is wanted);
- remove `Resolve-Dx12Ngx` and the `native/*` candidates in `scripts/common.ps1:86-105,189-208,210-232`;
- `scripts/gen-tags.ps1`: drop `native\src`;
- update `renderer/README.md:3-4,53`, `README.md`, `AGENTS.md` in step 9 (same PR series).

**Verify (code lanes must be empty; docs are updated in step 9):**
```powershell
git grep -n -E 'native[\\/](src|tests|tools|shaders|third_party|out|build-native|runtime)|build-native' `
  -- scripts factory
# allowlist: renderer/tools/abi/data/cpp-exports.txt is named by ABI docs, not matched by this regex
```
**Expected:** no output. **Failure action:** any hit is a live path — fix it before committing the
deletion. (Frozen-oracle citations under `renderer/docs`, `renderer/crates/**` and `docs/` are
intentionally **not** in this grep's paths; `AGENTS.md`, `README.md` and `renderer/README.md` are
checked in step 9.)

### Step 8 — Provenance / licences

- `cargo deny check licenses` if the tool is installed (it is **not** installed on this host as of
  2026-12-14); otherwise `cargo metadata --format-version 1` plus a written review. The workspace is
  `license = "MIT"` (`renderer/Cargo.toml`), which must be reconciled with the mod metadata and
  `LICENSE`/`NOTICE` (`docs/PRODUCT.md:215-217`; `docs/STATUS.md:64-65`).
- AMD signed DLLs: not committed (`README.md:103`); the bundle-vs-download decision is G7. Record the
  chosen policy and the exact provider versions the installed run reports (STATUS records
  4.1.2 / 3.1.6 / 2.3.4, FG 4.0.2, RR 1.2.1, NRC 0.9.0) in `NOTICE` + STATUS.
- Remove the NVIDIA NGX SDK from every build prerequisite (`scripts/build-native-26.4.ps1` deleted;
  `docs/PRODUCT.md:107-110` done for the Rust tree).
- Record DLL provenance for the shipped build in STATUS: commit, DLL sha256, jar sha256, cargo
  `--locked` build.

**Verify:** `& $py factory/cli.py doctor --json` has no missing NGX/CMake/Ninja C++ prerequisite;
`git grep -n -i 'ngx_root\|DSDK_NGX\|nvsdk_ngx' -- scripts` is empty;
`NOTICE` names the Rust deps and the AMD DLL versions. (Doc mentions of NGX are removed in step 9.)

### Step 9 — Docs and STATUS

- `README.md`: C++ build section → Rust-only; tree map loses `native/`; DLL lineage section explains
  the Rust cdylib and the AMD signed DLLs.
- `AGENTS.md` §3 map/§4 build/§6 hazards: remove C++ build/ownership rows, keep the hazards (they are
  renderer invariants, not C++ trivia); keep the oracle tag as history.
- `renderer/README.md`: remove "keep the C++ oracle runnable until W7".
- `docs/PRODUCT.md`: §8.2 names `build-native.ps1` / `deploy.ps1`, which **do not exist** (actual:
  `build-native-26.4.ps1`, `deploy-dx12-26.4.ps1`); fix while editing. `ARCHITECTURE.md`,
  `TESTING.md`, `NAMING.md` are named in §8.4 but absent — either write them or stop citing them.
- `docs/STATUS.md`: update §2 wave row (`W6/W7 not started` is already stale — §2 logs W6 parity work),
  `Last verified`, oracle role → "deleted at W7, tag retained", baseline hash, factory state, and the
  owner decisions in §5. **Do not** claim W7 complete before step 10 passes.
- Keep the oracle provenance pages (`renderer/docs/ABI.md`, `PARITY.md`, `JNI-BRIDGE.md`) with an
  explicit note that `native/` is gone and their commands require the archived snapshot/DLL.

**Verify:** `git grep -n -E 'build-native-26\.4|native[\\/]' -- README.md AGENTS.md renderer/README.md docs/PRODUCT.md docs/STATUS.md`
returns only intentional history lines; every relative link in the touched docs resolves
(`Select-String` for `](` targets is enough for a first pass).

### Step 10 — Post-cutover gate run

Run the matrix in §7 in order. **W7 is complete only when every row passes or has a written waiver**
and `docs/STATUS.md` records the evidence. Any failure reopens the step that caused it; do not
patch the test.

---

## 5. Rollback

**Assets (created in step 0; keep until the owner accepts the merge):**

| Asset | Identity |
|---|---|
| C++ DLL | 1,942,528 B, sha256 `8036c52a2346f7ae135ebc1e8de5585377977f3f68e7148b7c4a648ef5b075ed` |
| C++ PDB | `native/build-native/bin/dx12_mc.pdb` (or `native/out/dx12_mc.pdb`) |
| C++ jar | a jar whose `dx12_mc.dll` entry is the C++ DLL and whose `fabric.mod.json` matches the pre-cutover identity |
| C++ baseline | `bench/archive/baseline-matrix-cpp-2026-12-14.jsonl` (9 rows, `DirectXmod-1.6-ourDLL.jar`) |
| Oracle PNGs | `bench/archive/w7-oracle/*.png` + JSONL |

**Triggers:** DLL fails to load / OpenGL fallback; device removal, hang or crash in the smoke matrix;
static parity below gate; FSR4/FG/RR/NRC unavailable; `check.ps1` regression against the new baseline;
any reproducible visual regression the owner rejects.

**Procedure (≈10 minutes with the kit):**

1. Stop the factory client through the PID-scoped path (`python factory/cli.py client stop ...` or
   `scripts/factory-client.ps1 -Action stop`); never `Stop-Process -Name`.
2. Restore the baseline: `Copy-Item bench\archive\baseline-matrix-cpp-2026-12-14.jsonl
   bench\baseline-matrix.jsonl -Force`. Do **not** use `git show … >` in PowerShell 5.1: the
   redirection writes UTF-16 and the harness expects UTF-8 (the same BOM class of bug as
   `AGENTS.md` §2.3).
3. Restore the jar and `dx12mod/dx12_mc.dll` from the kit **together** (a lone DLL copy is
   overwritten by the jar on the next load; a lone jar copy still extracts over `dx12mod`).
4. Deploy with the archived DLL explicitly:
   `deploy-dx12-26.4.ps1 -DllPath <kit>\dx12_mc.dll -InstanceId DX12-26.4-factory -SkipBuild`.
5. Verify: Appendix A.5 shows the C++ hash in all three places; `latest.log` shows
   `[dx12] Native library loaded from`; `check.ps1 -SkipBuild -InstanceId DX12-26.4-factory -PidScoped
   -ClientStateFile bench\w7-rollback-client-state.json` passes against the C++ baseline.
6. Revert the cutover commits (`git revert <range>`): this restores the **sources** (including
   `native/`), but **not** the deleted DLLs/PDB (gitignored) — step 3 is still required.

**Limits:** rebuilding from tag `cpp-reference-2026-12-13` after deletion is possible but needs the
NVIDIA NGX SDK + CMake + Ninja + MSVC (`native/CMakeLists.txt:35-44`), a toolchain the Rust-only
tree no longer requires; do not plan a rollback on it. Once the owner accepts the cutover and it
merges, PRODUCT §0.2 rules out a long-lived C++ fallback: a later rollback is a product decision, not
a procedure.

---

## 6. Risks

| # | Risk | Mechanism | Mitigation / verification |
|---|---|---|---|
| **R1** | jar extraction overwrites the DLL | `Dx12Native.java:57-79` compares bytes and copies the jar entry over `dx12mod/dx12_mc.dll` whenever they differ | always write both (deploy does); verify the 3-way hash (A.5) **after** a launch, not only after deploy |
| **R2** | one-DLL invariant broken | stale `*-ourDLL.jar`, a second copy in another instance, or a manual `Copy-Item` into `dx12mod` | one jar, one `dx12_mc.dll`, one hash; deploy deletes only `redstonerender*`/`DirectXmod*` (`scripts/deploy-dx12-26.4.ps1:194-196`) — check the mods dir listing, not just the name pattern |
| **R3** | shared capture regresses silently | one depth/MV capture feeds FSR4, FG, RR and NRC (`renderer/docs/PORTING-MANIFEST-ffx.md:81-106,194-196`); a failure degrades to bilinear/synthetic MVs | gate `[dx12-capture] depth=REAL mv=REAL`, `[dx12-fsr] … inputs=depth=REAL mv=REAL`, FG `prepareFail=0`, RR dispatch, NRC metric in the smoke matrix |
| **R4** | tests that depend on the C++ oracle | `gen_abi.py` source parse (13 files), `static.hlsl_embed_drift`, `static.sensors`, unit/shader sensors, parity (needs both DLLs), doctor, required-scripts — all fail or silently weaken after deletion | steps 3-4 retarget them; `--check` still passes against the checked-in snapshot; regenerate `ABI.md` only from the manifest |
| **R5** | no-regression gate tests the wrong thing | `check.ps1:203-204` states "no square brackets in the native log", true for C++; Rust emits `[rt-hand] ok #N`, `[rt-denoise] dispatch ok:`, `hudFailures=0` | gate G9: re-derive patterns from one verified Rust run; keep the semantic assertions |
| **R6** | mask regression gate disappears | Rust bench rows have empty mask series (`Dx12BenchEntrypoint.java:899-907` handle = 0; `check.ps1:162-169` skips null) | gate G8: fix the handle or add a replacement gate **before** step 6 |
| **R7** | 820 warnings normalise into "clean" | 3,678 perf-only WARNINGs in the last accepted SDR run (`docs/STATUS.md:227-230`); 0 errors is the real gate | gate G6: written policy, count recorded every acceptance run; do not report "validation clean" without the 820 count |
| **R8** | AMD DLLs unavailable on a clean install | no `native/runtime` fallback after deletion; the factory instance is the only current source (`scripts/common.ps1:193`, `scripts/deploy-dx12-26.4.ps1:232-233`) | G7 distribution decision; verify a fresh instance deploy with `-FsrDllDir` or a bundled notice set; expect the deploy WARNING otherwise |
| **R9** | ABI drifts at cutover | the two orphans have no Java signature; dropping them changes the contract; keeping them is 2 no-op stubs | step 4: same 199 symbols, same 17 stubs, `--verify-dll` 199/199; owner decision only if the ABI is deliberately changed |
| **R10** | oracle loss | `native/` + untracked DLL are the only source of fresh C++ captures and `dumpbin` | step 0 archive; `bench/archive/` is not gitignored; verify with `git check-ignore` |
| **R11** | toolchain assumptions change | the Rust build needs MSVC + DXC for the build-time shader catalog (`renderer/README.md:39-45`); runtime compute pipelines still use `D3DCompile` (`renderer/docs/PIPELINE.md:241`); the C++ lane needed NGX/CMake/Ninja | `doctor` must show the Rust prerequisites; the smoke matrix exercises `createComputePipeline` (LOD/indirect) and the DXC-built artifacts |
| **R12** | baseline recorder touches the user client | `scripts/baseline-median.ps1:22` kills every `javaw`/`prismlauncher` by name and calls `bench.ps1` without `-InstanceId`, so it targets `DX12-26.4` (the user's instance); `static.client_kill_scope` does not scan this script (`factory/cli.py:1386-1415` covers `factory-client.ps1` + the three pid-scoped scripts only) | Step 1 adds factory passthrough and the PID-scoped stop; run only in a window where no user client is live; verify with `client status` before and after |

---

## 7. Post-cutover smoke / bench matrix

Run in this order; serialized GPU/client lease; record every command's exit code and the artifact path.

| # | What | Command | Pass |
|---|---|---|---|
| 1 | Offline Rust tests | `cargo test --workspace --manifest-path renderer/Cargo.toml`; `cargo clippy --workspace -- -D warnings` | all pass, 0 warnings (baseline ~430 tests, `docs/STATUS.md:347-349`) |
| 2 | ABI | G1/G2 commands | 199/199, `unaccounted=[]` |
| 3 | Offscreen device + command | `cargo run -p dx12host --manifest-path renderer/Cargo.toml -- --probe-device`; `-- --command-smoke` (GPU lease) | probe reports FL 12_2/DXR 1.1; smoke `validation 0/0`, readback expected bytes |
| 4 | Static contracts | `& $py factory/cli.py check-static --json` | every `static.*` pass, no `native/` path |
| 5 | Unit tier | `& $py factory/cli.py run start --tier unit` → `run wait --id <id>` → `run report --id <id> --json` | verdict pass, all cases green |
| 6 | Smoke tier | `run start --tier smoke` (check.ps1 `-Fast`, one in-world launch) | `CHECK RESULT: PASS`; DX12 backend; Rust DLL hash in row; no GL fallback |
| 7 | Static parity vs archived oracle | Appendix A.4, `parity-static` (effects off) | wall PSNR ≥50 dB, MAE ≤0.002, `pass=true` (oracle: 58.75 dB / 0.00031; whole 53.45) |
| 8 | All-on parity | same scenario, shipped profile, Rust capture vs archived C++ PNG | wall ≥50 dB, `pass=true` (oracle: 50.30 / whole 51.01) |
| 9 | HDR10 + FG parity | `-Overrides "hdr=2;amd_fg=1"` | wall ≥49 dB (`--min-wall-psnr 49`), 0.00% pixels >0.05 (oracle: 49.82/49.59) |
| 10 | Bench + committed baseline | `bench.ps1 -Mode matrix -Scenarios sun-times.json -Tag w7-cutover -NoBuild -InstanceId DX12-26.4-factory -PidScoped -ClientStateFile bench\w7-cutover-client-state.json` then `check.ps1 -SkipBuild` with the same factory flags | 9/9 rows; new baseline hash; fps within 15%, masks within 10% (`check.ps1:149-150`); masks non-empty (G8) |
| 11 | Validation gate | one `DX12_DEBUG_LAYER=1` run; Appendix A.3 | 0 ERROR, 527/538/654 = 0, 820 count recorded per G6 |
| 12 | Core tier + 10-min soak | `run start --tier core` (matrix + `case-0003-soak.json`) | 0 device removals/hangs, soak rows complete, DRED breadcrumbs 0 |
| 13 | Integration tier | `run start --tier integration` | refusal proofs + save guard + PID-scoped smoke pass; user save hash unchanged |
| 14 | LOD decision check | read `lod_enabled` default; if on, run `lod_enabled=1` with RT/FG/HDR off | default 0 ships; if on, the 66.1-vs-91.1 residual is owner-accepted in writing |
| 15 | Clean install | `factory instance provision --force`, deploy, launch, uninstall | jar + 5 AMD DLLs + `dx12_mc.dll` only; FSR4 available; uninstall leaves no C++ DLL |
| 16 | Provenance record | `docs/STATUS.md` update | commit, Rust DLL sha256, jar sha256, baseline tag, gate results |

---

## 8. Why W7 is blocked, and what W6 still owes

**W7 is blocked until the owner accepts §3 (especially G7) and the W6 items below are closed or
waived in writing.** Deleting `native/` while any of these is open converts a measurable gap into an
unmeasurable one.

| W6 item | Evidence | Impact on W7 |
|---|---|---|
| Dynamic all-on RTGI/shadow radiance ~6% low | `docs/STATUS.md:293-297`: RT radiance raw mean 0.3654 vs 0.3439; all-on dynamic 37.02-37.50 dB (informational) | **Waivable** as a post-cutover fix **only if** step 0 archives the oracle captures and STATUS records the gap. If the owner wants dynamic parity first, block: it needs fresh C++ captures |
| LOD performance 66.1 (and 62.6-62.9 after per-draw work) vs C++ 91.1 fps | `docs/STATUS.md:321-334`: drawIndexed 2.22 vs 1.24 ms, ~1 ms Java/JNI residual; `lod_enabled=0` default (`Dx12Config.java:179,1109`) | **Waivable by shipping LOD off** and recording the perf item. Block only if v1 claims LOD-on parity |
| 820 clear-hint WARNINGs | 3,678 in the last accepted SDR run (`docs/STATUS.md:227-230`); perf-only, `renderer/docs/JNI-BRIDGE.md:2190` | **Waivable** with a written policy (gate G6). Not an error; must be counted, not hidden |
| 17 intentional ABI stubs; 2 orphan exports | `renderer/tools/abi/intentional_stubs.txt:1-20`; `renderer/docs/ABI.md:147-149` | **Not a blocker** (0 unaccounted). Keep both orphan **symbols** in the 199-export contract — whether each is implemented or a documented stub is W6 scope (the working tree at writing implements one and stubs the other). Removing symbols at cutover would change the ABI |
| NGX/XeSS Java surface (`DlssFrameCapture` rename, deprecated config fields, permanent false stubs) | `renderer/docs/PORTING-MANIFEST-ffx.md:104`; `docs/STATUS.md:372`; stubs 4-15 | **Should be closed with W7** (name and product identity); not a measurement gate |
| Bench mask readback (G8) | empty `maskRaw/…` in Rust rows at `rt_shadows=1`; `check.ps1:162-169` skips null | **Blocking decision** before step 6: fix or reduce the gate explicitly |
| Log contract (G9) | `check.ps1:209,212,214` vs Rust emit sites (`hand_denoise.rs:722-734`, `ffx/rayregen.rs:1007`, `state.rs:2934-2963`) | **Blocking decision** before step 10: retarget the patterns or the core tier fails for the wrong reason |

Owner decisions still open (not W6 engineering, and required by G7): public name, v1 scope, AMD DLL
distribution, and the shipped all-on-vs-clean default (`docs/PRODUCT.md:69-70,245-257`;
`docs/STATUS.md:46-52,391-398`).

**Bottom line:** W7 is a *deletion*, and deletion is cheap. The expensive part is proving, before the
deletion, that the Rust renderer is measured by gates that test the Rust renderer. This plan keeps
that distinction explicit: steps 1-6 make the shipped path and the gates Rust; step 7 removes the
oracle; step 10 proves the result.

---

## Appendix A — command cookbook

**A.1 Python.** The system `python` has no numpy/Pillow; use the workspace runtime (verified
2026-12-14):
```powershell
$repo = (Get-Location).Path
$py   = Join-Path $env:USERPROFILE '.dsh\dsh-runtimes\dsh-primary-runtime\dependencies\python\python.exe'
& $py -c "import numpy, PIL; print('ok')"
```
(`scripts/common.ps1` `Resolve-Dx12Python` resolves the same path; `factory/cli.py` runs on stdlib
and works with either.)

**A.2 ABI + stubs.**
```powershell
& $py renderer/tools/abi/gen_abi.py --check
& $py renderer/tools/abi/gen_abi.py --verify-dll renderer/out/dx12_mc.dll
& $py renderer/tools/abi/stub_audit.py --json
```

**A.3 Validation counts** (after a `DX12_DEBUG_LAYER=1` run; sink format in
`renderer/docs/DIAG.md:122-156`):
```powershell
$val = Join-Path $repo 'dll-diag-validation.log'
"ERROR      : " + @(Select-String -Path $val -Pattern 'sev=ERROR').Count
"527/538/654: " + @(Select-String -Path $val -Pattern 'id=(527|538|654)').Count
"820        : " + @(Select-String -Path $val -Pattern 'id=820').Count
Select-String -Path $val -Pattern '\[val-totals\]' | Select-Object -Last 1 | ForEach-Object Line
```
Expected: `ERROR = 0`, `527/538/654 = 0`, last totals `corruption=0 error=0`; 820 recorded (G6).

**A.4 Parity gate** (oracle images archived in step 0):
```powershell
& $py renderer/tools/parity_compare.py `
  --cpp  bench/archive/w7-oracle/matrix-w7-oracle-static-parity-wall-09000.png `
  --rust bench/matrix-w7-rust-static-parity-wall-09000.png --mode static
# HDR/FG variant: add --min-wall-psnr 49
```
Exit 0 and `gate={"...","pass":true}` = pass; print the whole/wall/sky lines in the report.

**A.5 One-DLL invariant (build vs `dx12mod` vs jar).**
```powershell
$inst = Join-Path $env:APPDATA 'PrismLauncher\instances\DX12-26.4-factory\.minecraft'
$dll  = Join-Path $inst 'dx12mod\dx12_mc.dll'
$jar  = (Get-ChildItem (Join-Path $inst 'mods') -Filter 'redstonerender-*.jar' | Select-Object -First 1).FullName
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip  = [System.IO.Compression.ZipFile]::OpenRead($jar)
$entry = @($zip.Entries | Where-Object FullName -eq 'dx12_mc.dll')
$ms = New-Object System.IO.MemoryStream; $s = $entry[0].Open(); $s.CopyTo($ms); $s.Dispose()
$jarSha = (Get-FileHash -InputStream $ms -Algorithm SHA256).Hash.ToLower(); $ms.Dispose(); $zip.Dispose()
"build  : " + (Get-FileHash (Join-Path $repo 'renderer\out\dx12_mc.dll')).Hash.ToLower()
"dx12mod: " + (Get-FileHash $dll).Hash.ToLower()
"jar    : " + $jarSha
"entries: " + $entry.Count
```
Expected: three equal hashes, `entries: 1`.

**A.6 No-live-reference proof after step 9.**
```powershell
git grep -n -E 'native[\\/](src|tests|tools|shaders|third_party|out|build-native|runtime)|build-native' `
  -- scripts factory AGENTS.md README.md renderer/README.md
```
Expected: no output (frozen-oracle citations under `renderer/docs`, `renderer/crates/**`, `docs/` are
intentionally outside the path list).

**A.7 Rollback smoke.** Deploy the archived C++ DLL with `-DllPath` on the factory instance, then:
```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\check.ps1 -SkipBuild `
  -InstanceId DX12-26.4-factory -PidScoped -ClientStateFile bench\w7-rollback-client-state.json
```
Expected: `CHECK RESULT: PASS` against the archived C++ baseline; A.5 shows `8036c52a…` in all three
places.
