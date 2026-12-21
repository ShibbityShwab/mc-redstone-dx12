# Worker Isolation: Gradle/Loom Incident and Rollout (2026-12-21)

Status: tooling and this runbook are in place. No git commit was made by the tooling work.

This document records the shared-cache incident that broke a factory smoke build on
2026-12-21 and defines how parallel agents must isolate Gradle/Loom (and, by default,
Cargo) work from now on.

## 1. Incident postmortem

### 1.1 What happened

- Factory smoke attempts `RUN-20261221-185809-b6dcae` and `RUN-20261221-190321-ece1b8`
  both failed only at `smoke.check` (Java build and packaging). Their fps, image-mask,
  and guard checks had already passed; the failures were not a renderer regression.
- The build was reading a corrupted project-local Loom artifact:
  `java-mod/.gradle/loom-cache/minecraftMaven/net/minecraft/minecraft-client-11758013b2/26.4/minecraft-client-11758013b2-26.4.jar`.
  The incident log records its SHA-256 as `92a463...`; the verified expected artifact is
  `2957F82790A925CB2A6436ADCE506F7E900A6825E0043E967EF2FA942E5EF23B`
  (40,344,689 bytes). The incident record only preserves the `92a463...` prefix for the
  bad copy; do not invent a full hash for it.
- The repository-local Gradle/Loom cache (`<repo>/.gradle`) was corrupted or rebuilt
  during the same contention window.
- Recovery restored the verified Loom artifact from the clean worktree
  `dsh-95668fda-c3de`, reverted the machine-local `GRADLE_USER_HOME` to the repository
  cache, and rebuilt successfully. The subsequent smoke run
  `RUN-20261221-190859-c6bf7d` passed (`docs/FLEET-WAVE-2026-12-20.md`).

The golden caches were re-checked while writing this document (2026-12-21, after the
factories' final smoke pass):

| Artifact | SHA-256 | Size |
|---|---|---:|
| `java-mod/.gradle/.../minecraft-client-11758013b2-26.4.jar` | `2957F82790A925CB2A6436ADCE506F7E900A6825E0043E967EF2FA942E5EF23B` | 40,344,689 B |
| `.gradle/caches/fabric-loom/26.4/minecraft-CLIENT-only.jar` | `A890D2F6EABF5637BEE60309760BC79DA7AB735FD84C4D633C5C726606466828` | 40,341,056 B |

These are two different artifacts. `2957F8...` is the remapped client jar in the
project-local Loom cache that the incident calls out. `A890D2...` is the current
`minecraft-CLIENT-only.jar` in `repo/.gradle`; the incident did not record a historical
expected hash for that file. Both caches were read-only seed inputs for this work and
their complete contents were unchanged by the verification in section 6.

### 1.2 Mechanism and root cause

Concurrent agent worktrees were running Gradle builds while sharing mutable cache
locations:

1. `GRADLE_USER_HOME` pointed at the main checkout's `repo/.gradle`; and
2. Fabric Loom's project cache (`.gradle/loom-cache`) was shared through the same
   `java-mod/.gradle` tree.

Git worktrees isolate tracked source files, not ignored build/cache directories. Loom
re-remaps Minecraft jars and writes them into these caches. Two builds writing/remapping
the same jar while a third reads it can produce a torn or replaced artifact (here the
`92a463...` copy). The next dependency read or verification then fails. The failure is a
cache-coherency failure, not flaky Minecraft/renderer code.

### 1.3 Corrective actions

- Added `scripts/worker-isolation.ps1`: every worker gets persistent, private copies of
  the Gradle user home and project cache under `.agents/workers/<worker>/`, seeded read-only
  from the verified goldens. Java builds explicitly use those copies and the full JDK.
- Added `scripts/worker-lock.ps1`: an advisory named-mutex wrapper for truly exclusive
  non-cache resources (live client, GPU/bench runs, deployment windows), with a timeout.
- Published the decision matrix and the worktree/init/build/cleanup runbook below.
- Offline-verified init, status, reuse/reseed, Java build/test, error paths, and mutex
  contention; verified the golden caches were byte-for-byte unchanged (section 6).

## 2. Worker directory layout

Worker state is intentionally inside the main checkout's ignored `.agents/` tree. It is
not source and must never be committed.

```text
<main-checkout>/
  .agents/                              # ignored by .gitignore; never committed
    worktrees/
      <worker>/                         # git worktree (or an external linked worktree)
    workers/
      <worker>/
        gradle-user/                    # private GRADLE_USER_HOME
                                        #   seeded once from <repo>/.gradle
        project-gradle/                 # private Gradle --project-cache-dir
                                        #   seeded once from <repo>/java-mod/.gradle
                                        #   (contains Loom's loom-cache/)
        cargo-target/                   # private CARGO_TARGET_DIR by default
        tmp/                            # TMP/TEMP for worker builds
        logs/                           # timestamped build/test logs
        env.json                        # paths, branch/commit, seed state, action history
  .gradle/                              # GOLDEN: read-only seed source, never a worker home
  java-mod/.gradle/                     # GOLDEN: read-only seed source, never a worker
                                        #   project cache
```

The golden caches are copied into a worker only when that worker's destination directory
is absent (or on an explicit `-ForceReseed`). Copies are made into a staging directory and
renamed into place, so an interrupted copy does not leave a half-copied directory that
looks seeded. `env.json` records the seed sources, timestamps, durations, and whether the
seed was real, smoke-only, or skipped.

`RepoRoot` defaults to the main checkout (resolved through the git common dir, even if
the script is run from a linked worktree). `-Worktree` defaults to that main checkout;
production workers should always pass their own worktree explicitly.

## 3. Decision matrix

| Work / resource | Rule | How it is enforced or done | Notes |
|---|---|---|---|
| Git worktrees, branches, source edits | **Parallel-safe** | One worktree/branch per worker: `git worktree add .agents\worktrees\<worker> -b swarm/<worker>` | Keep write scopes disjoint; worktrees do not share untracked files. |
| Docs, review, browser/UI inspection, non-GPU tests | **Parallel-safe** | Normal git edits/reads; no exclusive lock for read-only/review work | Do not drive the live game/client from a review task. |
| Standalone Rust crates / Cargo tests | **Parallel-safe, isolated by default** | `worker-isolation.ps1 -Action init` creates a per-worker `cargo-target/`; `build-rust` sets `CARGO_TARGET_DIR` to it and `TMP/TEMP` to the worker tmp | Cargo's shared registry cache is locking-safe; the per-worker target avoids artifact and fingerprint races. |
| Gradle Java build / test | **Isolated per worker** | `worker-isolation.ps1 -Action init` then `-Action build-java` / `test-java`; `GRADLE_USER_HOME` = worker `gradle-user/`; `--project-cache-dir` = worker `project-gradle/` | Never share one Gradle user home or `java-mod/.gradle/loom-cache` between concurrent builds. This is the fix for the 2026-12-21 incident. |
| Golden `repo/.gradle` and `repo/java-mod/.gradle` | **Read-only shared seed** | Only `init` reads them (robocopy source); no script action targets them for writes | Quiesce all builds before seeding or reseeding so the snapshot is coherent. Never point `GRADLE_USER_HOME` at `repo/.gradle` for a worker. |
| Shared Rust target (`-ShareRustTarget`) | **Opt-in only; not for parallel variants** | `build-rust -ShareRustTarget` uses `<repo>/renderer/target` | Cargo locks the target for writes, so it is serialized, but different worktrees/profiles can thrash or overwrite each other's DLL/PDB. Use only when disk savings outweigh contention. |
| GPU benchmarks, GPU probes, live client, Prism deploy/save | **Exclusive** | Factory lease (`factory/cli.py lease acquire --kind gpu|client`) and/or `scripts/worker-lock.ps1 -Name gpu|client ...`; one agent owns the client at a time | Do not launch, stop, deploy to, or GPU-test the live client outside an assigned window. The lock helper is advisory and does not replace the factory lease. |
| ABI pins, export counts, factory policy/cases, main/release gates | **Exclusive** | Coordinator/owner only; workers report evidence, they do not change these lanes concurrently | Treat `renderer/docs/ABI.md`, factory policy, and merge/release decisions as serialized owner gates. |
| Worker caches | **Private per worker, persistent** | `.agents/workers/<worker>/` is reused across tasks for that worker; `clean` removes only that worker's directory | No automatic garbage collection; one copy is roughly 1.1 GiB before Rust artifacts. |

### 3.1 Lock names and scope

`scripts/worker-lock.ps1` uses `Global\DX12.WorkerLock.<Name>` and a timeout. Suggested
names: `gpu`, `client`, `gpu-client`, or a benchmark-specific name documented by the
coordinator. It is a cooperative mutex across processes in the same Windows session
namespace; it cannot stop an agent that does not use it. For factory-managed lanes the
factory lease remains the authority.

## 4. Tooling reference

### 4.1 `scripts/worker-isolation.ps1`

Windows PowerShell 5.1 compatible. Run with:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
  -Action <init|status|build-java|test-java|build-rust|clean> `
  -Worker <worker> [-Worktree <git-worktree-root>] [options]
```

Core parameters:

| Parameter | Meaning |
|---|---|
| `-Action` | `init`, `status`, `build-java`, `test-java`, `build-rust`, or `clean`. |
| `-Worker` | Safe id matching `^[a-z0-9_-]{1,64}$`; selects `.agents/workers/<worker>/`. |
| `-Worktree` | Git worktree root to build. Defaults to the main checkout. A non-git folder, a non-repository path, or a subdirectory is rejected with a clear error. |
| `-RepoRoot` | Optional main-checkout override (canonicalized through the git common dir). Normally omitted. |
| `-Mode` | `build-java`/`test-java`: optional space-separated Gradle task names (default `build` / `test`). `build-rust`: `release` (default) or `debug`. Not valid for `init`/`status`/`clean`. |
| `-JdkHome` | Full JDK 25 home containing `bin\java.exe` and `bin\javac.exe` (not the JRE-only `DX12_GRADLE_JDK_HOME`). Resolution order: `-JdkHome`, `DX12_JDK_HOME` process env, `DX12_JDK_HOME` in `factory/env.local.json` (or `FACTORY_ENV_FILE`). |
| `-DryRun` | Validate and print the plan; creates/copies/deletes/builds nothing and does not modify `env.json`. |
| `-SkipSeed` | `init` only: create the worker skeleton/env without copying caches. Java actions refuse until real caches are seeded. |
| `-SeedSmoke` | `init` only: seed tiny synthetic fixture trees instead of the goldens. For tooling tests only; `env.json` marks them and Java actions refuse to run against them. |
| `-ForceReseed` | `init` only: replace existing seed directories from the current verified goldens (or synthetic fixtures with `-SeedSmoke`). Existing copies are kept until the staged copy succeeds. |
| `-ShareRustTarget` | `init`/`build-rust` only: opt in to `<repo>/renderer/target` as `CARGO_TARGET_DIR` instead of the private `cargo-target/`. |
| `-VcVars` | Optional `vcvars64.bat` for `build-rust` (otherwise resolved through `scripts/common.ps1`: `DX12_VCVARS` or installed VS 2022 locations). |

Action details:

- **`init`**: creates `gradle-user/`, `project-gradle/`, `cargo-target/`, `tmp/`, `logs/`,
  and `env.json`. It copies a cache only when that destination directory is absent, so a
  second `init` reuses both and sets `seed.seededThisRun` to `false` for both. It updates
  the recorded worktree/branch/commit on every call. `-ForceReseed` replaces existing
  caches after a successful staged copy. A missing golden source or a robocopy exit code
  `>= 8` is an error, not a silent partial seed.
- **`status`**: read-only. Prints worker/worktree state, every path, byte/MiB/file counts
  for each cache/tmp/log directory and the worker total, plus `env.json` seed, source,
  timing, and Rust-target fields. It also works before `init` (`state: not initialized`).
- **`build-java` / `test-java`**: require an initialized worker with real seeded caches.
  They run `<worktree>\java-mod\gradlew.bat` from that `java-mod` directory with:
  `--offline --no-daemon --console=plain --gradle-user-home <worker>\gradle-user
  --project-cache-dir <worker>\project-gradle`, full JDK 25 `JAVA_HOME`/`PATH`, Gradle
  toolchain auto-detect/auto-download disabled with the JDK path pinned, and
  `TMP`/`TEMP` pointed at the worker `tmp/`. Output is teed to
  `<worker>\logs\<action>-<UTC timestamp>.log`; non-zero Gradle exit codes are propagated.
  `env.json` records the action, exit code, tasks, and log path.
- **`build-rust`**: sets `CARGO_TARGET_DIR` to the private `cargo-target/` (or the shared
  target with `-ShareRustTarget`), sets `TMP`/`TEMP`, loads MSVC `vcvars64.bat`, and runs
  `cargo build --release [--locked] --manifest-path <worktree>\renderer\Cargo.toml`
  for `-Mode release`, or `cargo build [--locked] --manifest-path ...` for
  `-Mode debug`, from `<worktree>\renderer`. On success it copies
  `<target>\<profile>\redstone_native.dll` to `<worktree>\renderer\out\dx12_mc.dll`,
  copies the PDB when present, and writes `renderer\out\dx12_mc.sha256` (lowercase hex,
  two spaces, `dx12_mc.dll`), matching `scripts/build-renderer.ps1`'s staging convention.
  The cargo log goes to `<worker>\logs\build-rust-<UTC timestamp>.log`. Unlike
  `build-renderer.ps1`, this path does not run the optional AMD bundle check; stage a
  release bundle through the release tooling when that gate is required.
- **`clean`**: safety-checks that the resolved path is exactly
  `.agents/workers/<worker>/` and removes only that worker directory. It does not remove a
  git worktree or branch; do those with `git worktree remove` / `git branch -d`.

Exit codes: `0` on success; `1` for script/validation/runtime errors; Java and Cargo
actions propagate the child build's non-zero exit code.

`env.json` is written atomically. Its main fields are `schemaVersion`, `worker`,
`repoRoot`, `worktree`, `branch`, `commit`, `createdAt`, `updatedAt`, `lastAction`,
`lastExitCode`, `paths` (worker root, Gradle homes, effective Cargo target, tmp, logs,
env file), `seed` (`mode`, `complete`, `smokeFixtures`, `skipped`, timestamps, sources,
durations, `seededThisRun`), `rust` (`isolated`, `cargoTargetDir`, `sharedTargetDir`), and
`history` (last 30 actions).

### 4.2 `scripts/worker-lock.ps1`

Windows PowerShell 5.1 compatible. Acquires `Global\DX12.WorkerLock.<Name>`, waits up to
`-TimeoutSeconds` (default 30; `0` probes/fails immediately), then runs the optional
command while holding the mutex and releases it in `finally`.

```powershell
# Wrap an exclusive benchmark / deployment window with a wait timeout.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-lock.ps1 `
  -Name gpu -TimeoutSeconds 300 -FilePath .\scripts\bench.ps1 `
  -ArgumentLine '-Mode matrix -Scenarios bench\scenarios\sun-times.json -Tag alice'

# Probe only: exit 0 if free, exit 3 if held.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-lock.ps1 `
  -Name client -TimeoutSeconds 0
```

- `-ArgumentLine` is one string parsed with Windows `CommandLineToArgvW` rules (quote
  values containing spaces). This avoids PowerShell's array-parameter binding when the
  helper is invoked via `powershell.exe -File`.
- A `.ps1` `-FilePath` is run in a child Windows PowerShell 5.1 process with `-NoProfile
  -ExecutionPolicy Bypass -File`, so `exit` in the child cannot skip mutex release and
  the child exit code is propagated. Other executables/scripts are invoked directly.
- `-HoldSeconds N` with no `-FilePath` holds the mutex for N seconds (manual window/probe).
- `-DryRun` prints the mutex and command without acquiring.
- Exit codes: `0` acquired and child succeeded (or hold/probe completed), `3` timeout
  waiting for the mutex, child's non-zero exit code if the child failed, `1` usage/lock
  error. An abandoned mutex from a crashed previous owner is acquired with a warning.

This helper is **advisory** and covers only cooperating processes using the same name. It
does not replace the factory GPU/client lease, does not serialize worker Gradle builds
(per-worker copies do that), and must not be used as a substitute for isolating caches.

## 5. Rollout: spawning a worker

Run these commands from the main checkout. The coordinator creates the worktree and
assigns a unique worker id; the worker owns edits in that worktree only.

1. **Create a worktree/branch** (skip if a registered worktree already exists):

   ```powershell
   git worktree add .agents\worktrees\<worker> -b swarm/<worker>
   ```

   External linked worktrees (for example `..\mc-redstone-dx12-swarm\<name>`) are also
   valid `-Worktree` paths; they must be actual git worktree roots, not plain folders.

2. **Initialize private caches once for this worker** (from the verified goldens):

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
     -Action init -Worker <worker> -Worktree .agents\worktrees\<worker>
   ```

   Preview without copying with `-DryRun`. Do this only while no process is rebuilding
   the golden caches. The first init copies roughly 1.1 GiB; subsequent inits for the
   same worker reuse the copies.

3. **Inspect**:

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
     -Action status -Worker <worker> -Worktree .agents\worktrees\<worker>
   ```

   Check that `seed.mode` is `copied` (not `smoke`/`skipped`), `seed.complete` is true, and
   all paths are under `.agents\workers\<worker>\`.

4. **Build/test Java**:

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
     -Action build-java -Worker <worker> -Worktree .agents\worktrees\<worker>
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
     -Action test-java -Worker <worker> -Worktree .agents\worktrees\<worker>
   ```

   Optional `-Mode "clean build"` (or another bare space-separated Gradle task list) is
   supported; Gradle options are rejected in `-Mode`. Check
   `.agents\workers\<worker>\logs\` for captured output. If the JDK location changed,
   pass `-JdkHome <full-jdk>` or update `factory/env.local.json`'s `DX12_JDK_HOME`.

5. **Optional Rust build** (CPU build only; no GPU probe or client):

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
     -Action build-rust -Worker <worker> -Worktree .agents\worktrees\<worker>
   # debug profile: add -Mode debug
   # opt-in shared target (not for concurrent variants): add -ShareRustTarget
   ```

6. **Exclusive resources** (only in a coordinator-assigned window): use the factory lease
   for factory lanes, and/or wrap the command with
   `worker-lock.ps1 -Name gpu|client -TimeoutSeconds <seconds> -FilePath <script>
   -ArgumentLine '<args>'` as in section 4.2. Never launch/stop/GPU-test the live client
   from an ordinary source worker.

7. **Cleanup after the worktree is done** (merge/abandon decision belongs to the
   coordinator):

   ```powershell
   git worktree remove .agents\worktrees\<worker>
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\worker-isolation.ps1 `
     -Action clean -Worker <worker>
   # after merge, when appropriate: git branch -d swarm/<worker>
   ```

   Cleanup of the worker directory is optional if the same worker will continue on
   another task; keeping it is the intended persistence model. Run `clean` only when no
   build/test for that worker is active.

### 5.1 Reseeding and cache maintenance

- Use `-ForceReseed` only when (a) a trusted golden cache has been updated and (b) all
  Gradle/Java work that could be writing the goldens is quiesced. The script stages a
  fresh copy before replacing the old worker copy, but it cannot make a moving golden
  snapshot consistent.
- After a suspicious Java failure, compare the key artifact hash before deleting or
  reseeding anything:
  `Get-FileHash -Algorithm SHA256 .\java-mod\.gradle\loom-cache\minecraftMaven\net\minecraft\minecraft-client-11758013b2\26.4\minecraft-client-11758013b2-26.4.jar`.
  Expected: `2957F82790A925CB2A6436ADCE506F7E900A6825E0043E967EF2FA942E5EF23B`.
- Never "fix" a worker by setting `GRADLE_USER_HOME` back to the main repository cache.
  That is exactly the shared-mutation bug. Use `clean` + a fresh `init`, or `-ForceReseed`
  after verifying goldens, and report the incident to the coordinator.
- `-SkipSeed` and `-SeedSmoke` are for offline tooling checks only. `env.json` records
  both states and Java actions refuse them; do not delete `env.json` to try to bypass the
  guard.

## 6. Offline verification evidence (2026-12-21)

All commands below were run through Windows PowerShell 5.1
(`$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile -ExecutionPolicy
Bypass -File ...`) unless noted. The live client (`javaw`, PID 6372) was left untouched;
no GPU test, launch, stop, or deploy was performed.

### 6.1 Syntax and validation

- Parser check of both scripts under PowerShell 5.1:
  `PARSE OK .\scripts\worker-isolation.ps1 tokens=6697` and
  `PARSE OK .\scripts\worker-lock.ps1 tokens=806`, exit 0. After the final log-format
  adjustment, `worker-isolation.ps1` re-parsed with `tokens=6744`, exit 0.
- `init -DryRun -Worker cache-test-worker`: exit 0; `.agents/workers/cache-test-worker`
  did not exist afterwards. It printed the planned seed/reuse decisions and wrote
  nothing.
- Pre-init `status -Worker cache-test-worker`: exit 0, `state: not initialized`,
  zero sizes, `env: missing env.json`.
- Validation: worker id `Bad/Worker` rejected (exit 1); a non-git directory used as
  `-Worktree` rejected with `Worktree is not a git working tree` (exit 1); a subdirectory
  (`.\scripts`) rejected with `Worktree must be the root of a git working tree` (exit 1);
  a non-git `-RepoRoot` rejected (exit 1).

### 6.2 Smoke, skip, and refusal paths

- `init -Worker cache-smoke-worker -SeedSmoke`: exit 0; synthetic fixtures seeded
  3 files/109 B (`gradle-user`) and 3 files/95 B (`project-gradle`); `seed.mode=smoke`,
  `smokeFixtures=true`. A second `init` without `-SeedSmoke` reused both caches
  (`seededThisRun` false) and kept the smoke marking.
- `build-java -Worker cache-smoke-worker`: exit 1 with
  `Worker 'cache-smoke-worker' holds synthetic -SeedSmoke fixtures... Refusing to run Gradle.`
- `init -Worker cache-smoke-worker -SeedSmoke -ForceReseed`: exit 0. `clean` exit 0,
  worker directory removed.
- `init -Worker cache-skip-worker -SkipSeed`: exit 0, `seed.mode=skipped`,
  `seed.complete=false`. `test-java -Worker cache-skip-worker`: exit 1 with the
  incomplete-seed refusal. `clean` exit 0, worker directory removed.
- `build-java -DryRun` and `build-rust -DryRun`: exit 0; printed full JDK, private cache
  paths, and the exact Gradle/Cargo command without creating or building anything.

### 6.3 Full real-cache verification

Setup: created a temporary detached worktree at
`.agents/worktrees/cache-verify-29423` from `HEAD ce4a02c` (no branch). Snapshotted
SHA-256 + length for all 6,019 files in `.gradle/` and `java-mod/.gradle/` (5.78 s)
before any worker action.

1. **Full `init`**:
   `-Action init -Worker cache-test-worker -Worktree .agents\worktrees\cache-verify-29423`
   -> exit 0, wall **3.11 s**.
   - `gradle-user`: **1.562 s**, 553.94 MiB / 580,851,248 B / 3,908 files.
   - `project-gradle`: **1.002 s**, 563.47 MiB / 590,841,005 B / 2,111 files.
   - `seed.mode=copied`, `complete=true`, `smokeFixtures=false`; worker total
     1,117.42 MiB / 1,171,696,298 B / 6,020 files (includes `env.json`).
   - `status` for the same worker: exit 0; printed the worktree branch (`HEAD` detached),
     commit `ce4a02cd...`, all paths, sizes, and env fields.

2. **`build-java`**:
   `-Action build-java -Worker cache-test-worker -Worktree .agents\worktrees\cache-verify-29423`
   -> exit 0, wall **20.4 s**. Gradle reported `BUILD SUCCESSFUL in 19s`, 7 tasks
   executed, and produced `<worktree>\java-mod\build\libs\redstonerender-1.6.jar`
   (1,426,667 B). Gradle used the full JDK from `factory/env.local.json`
   (`...\remixfeas\jdk\jdk-25.0.5.1+2`) and worker `gradle-user` / `project-gradle`
   paths. Log: `.agents\workers\cache-test-worker\logs\build-java-20261221-122409-217.log`.

3. **`test-java`**:
   `-Action test-java -Worker cache-test-worker -Worktree .agents\worktrees\cache-verify-29423`
   -> exit 0, wall **4.4 s**; Gradle `BUILD SUCCESSFUL in 3s`, `:test UP-TO-DATE`.
   After a log-format patch, `test-java -Mode test` again exited 0; log
   `test-java-20261221-122454-968.log` had clean Gradle lines and `BUILD SUCCESSFUL`.

4. **No project cache leaked into the worktree**: after the build/test,
   `<worktree>\.gradle` was absent and `<worktree>\java-mod\.gradle` was absent.
   Expected build outputs (`java-mod\build`, `java-mod\logs`) existed in the temp
   worktree only. The worker `project-gradle` Loom jar still hashed to
   `2957F82790A925CB2A6436ADCE506F7E900A6825E0043E967EF2FA942E5EF23B`.

5. **Golden integrity**: re-hashed all 6,019 files in `.gradle/` and `java-mod/.gradle/`
   after the first build and again after the post-patch test; both manifests were
   identical to the before manifest (`GOLDEN_SNAPSHOT_IDENTICAL=True`). The key
   `java-mod/.gradle/.../minecraft-client-11758013b2-26.4.jar` remained
   `2957F82790A925CB2A6436ADCE506F7E900A6825E0043E967EF2FA942E5EF23B`; the root
   `.gradle/.../minecraft-CLIENT-only.jar` remained
   `A890D2F6EABF5637BEE60309760BC79DA7AB735FD84C4D633C5C726606466828`.

6. **Reuse**: a second `init` for the same worker exited 0 and reported both caches
   `reused`; `env.json` recorded `seededThisRun = {gradleUser: false, projectGradle: false}`.

7. **Cleanup**: `clean -Worker cache-test-worker` exit 0 and the worker directory was
   gone; `git worktree remove --force .agents\worktrees\cache-verify-29423` exit 0 and
   the worktree was no longer registered (`cache-verify-29423` absent from
   `git worktree list --porcelain`); temp snapshot/test directories were removed. An
   empty `.agents/workers` directory (created during the runs) was also removed, leaving
   only pre-existing `.agents/worktrees` content.

### 6.4 Lock helper verification

- `worker-lock.ps1 -DryRun` printed the global mutex and parsed command, exit 0.
- Immediate probe `-Name probe-29423 -TimeoutSeconds 0` acquired and released with
  exit 0.
- Child success with quoted argument via `powershell.exe -File ... -ArgumentLine
  '-Text "hello world" -Count 2 -ExitWith 0'`: exit 0, child printed
  `CHILD text=<hello world> count=2`, lock acquired/released.
- Child failure: `-ExitWith 7` -> helper exit **7**, mutex released.
- Contention on `Global\DX12.WorkerLock.test-contention`: holder acquired and held 4 s;
  a contender with `-TimeoutSeconds 1` exited **3** after ~1 s while the holder was
  still active; a waiter with `-TimeoutSeconds 10` acquired after the holder released
  (about 2.8 s wall including PowerShell startup) and exited **0**. The holder exited 0.

### 6.5 Not executed end-to-end

`build-rust` was only exercised with `-DryRun` (which resolved `cargo.exe`,
`vcvars64.bat`, the private `CARGO_TARGET_DIR`, and the full command). The identical
`cmd.exe /d /c` chaining with `vcvars64.bat`, `cd /d <renderer>`, and the resolved
`cargo.exe` was smoke-tested with `cargo --version`: exit 0, output
`cargo 1.100.0 (3acc79c0c 2026-11-05)`. No real Cargo compile was run during this
tooling task: it would populate a new multi-GB target and is not needed to validate
cache isolation. The command construction mirrors `scripts/build-renderer.ps1`
(`--release --locked`, MSVC environment, PDB/SHA staging), but this path remains
untested against the full workspace until a worker uses it.

## 7. Residual risks and limits

- **Disk and time**: each seeded worker costs ~1.1 GiB; a first Rust build adds a large
  per-worker target. There is no automatic eviction. Use `clean` for retired workers and
  keep the default isolated Rust target unless disk pressure justifies `-ShareRustTarget`.
- **Seed snapshot coherence**: `init` reads the goldens while other processes may still
  be writing them. Quiesce all builds before seeding. The script does not pin or verify
  golden hashes itself; it records where the seed came from. If a golden is suspect,
  verify `2957F8...` before reseeding and investigate rather than propagating a bad
  snapshot.
- **Same-worker concurrency**: there is no per-worker mutex in `worker-isolation.ps1`.
  Run at most one init/build/test/clean for a given worker id at a time. Different worker
  ids have disjoint directories and can run in parallel. Staging protects against an
  interrupted copy, not against two commands deliberately targeting the same worker.
- **Tool behavior drift**: isolation relies on Gradle/Loom honoring
  `--gradle-user-home`, `GRADLE_USER_HOME`, and `--project-cache-dir` (verified here with
  Gradle 9.9.3 / Fabric Loom 1.19.7). A future Loom or build-script change that writes a
  cache outside those roots would need re-audit; after upgrades, check that the worker
  worktree still has no `java-mod/.gradle` and that golden manifests are unchanged.
- **Cargo sharing**: the shared `~/.cargo` registry is not copied; Cargo's own locking is
  relied on for downloaded crates. `-ShareRustTarget` intentionally shares a writable
  target directory and can cause serialized/rebuild-heavy or overwritten outputs between
  worktrees/profiles; it is not suitable for concurrent A/B measurement.
- **Advisory mutex**: `worker-lock.ps1` only excludes processes that use the same
  `Global\DX12.WorkerLock.<Name>` name. It does not replace the factory lease and cannot
  prevent an agent that ignores it from touching the live client or GPU. Use the
  coordinator/factory lanes for those resources.
- **Build-rust validation**: see section 6.5. Treat the first production use as the
  end-to-end smoke for that action and report its log/DLL hash.
- **Worktree cleanup**: `clean` deletes only `.agents/workers/<worker>/`; removing git
  worktrees and branches remains an explicit coordinator step.

## 8. References

- `docs/FLEET-WAVE-2026-12-20.md` (Phase 2 round 8 factory smoke incident and recovery;
  `RUN-20261221-185809-b6dcae`, `RUN-20261221-190321-ece1b8`, passing
  `RUN-20261221-190859-c6bf7d`).
- `AGENTS.md` sections 2 (one agent owns the client at a time), 3 (file ownership), 4
  (build commands), and 10 (factory lease/client rules).
- `scripts/worker-isolation.ps1`, `scripts/worker-lock.ps1`, `scripts/common.ps1`, and
  `scripts/build-renderer.ps1`.
