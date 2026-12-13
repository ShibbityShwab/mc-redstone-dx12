# Offline factory client — always on (2026-12-13)

Factory client tiers no longer sign in to Prism/Microsoft. **There is no online
fallback.** Renderer evaluation needs no account, and an online session adds
login/session variance without adding benchmark signal. Owner play on the normal
`DX12-26.4` instance is unchanged.

## How it works

1. `guard.world_install` resets the dedicated factory save from the hash-verified
   benchmark-world template (manifest in `bench/worlds/`).
2. `client launch` starts javaw directly through `scripts/offline-launch.ps1`
   (`CreateProcessW` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`), replaying the
   captured Prism `EntryPoint` launch:
   - JVM/classpath arguments from the template,
   - Minecraft arguments (`username/uuid/token/gameDir/assets`) piped on stdin,
   - dummy account (`FactoryBench`, zero uuid/token, legacy auth) — **no real
     credentials**.
3. Only the three redirected stdio file handles are inherited, so bench/deploy
   capture callers return immediately instead of waiting on inherited pipes.

A missing template is a **refusal** (`offline lane template missing …`), not a
Prism launch. Fresh clean-checkout verifiers must set
`DX12_OFFLINE_TEMPLATE` to the machine-local template, for example:

```powershell
$env:DX12_OFFLINE_TEMPLATE = "<primary-repo>\factory\offline-launch.json"
```

## Template provisioning (one time per machine/instance/JDK change)

The template is machine-local and gitignored (`factory/offline-launch.json`).
Provision it from a normal Prism launch once, then all factory runs are offline:

```powershell
# one deliberate Prism/factory-client launch, then capture the sanitized template
python factory/cli.py client template --json
```

The capture drops account/token material and records only the dummy account. Re-run
`client template` after changing the JDK, Prism instance, loader, or game version.

## Startup UI skipped (faster launches)

`scripts/bench-v2.ps1` pins these in the factory instance's `options.txt` for every
bench/client run:

```
onboardAccessibility:false     # no first-run accessibility onboarding screen
tutorialStep:none              # no tutorial/tooltip steps
narrator:0                     # narrator off
skipMultiplayerWarning:true    # no multiplayer/online warning splash
skipRealms32bitWarning:true
guiScale:0  pauseOnLostFocus:false  inactivityFpsLimit:"minimized"
```

Measured effect on the offline smoke path: **61.9 s → 46.7 s** (same world reset,
same checks), with no PrismLauncher process observed in the launch trace.

## Evidence

| run | result |
|---|---|
| `RUN-20261213-102004-0897fc` | offline smoke pass 61.9 s; trace `launch begin offline=1`, game pid 27832, no PrismLauncher |
| `RUN-20261213-102315-be4b0c` | offline smoke pass **46.7 s** after startup-UI pinning; world sha `eafb3de89ac8`, 0 device removals, save guard unchanged |
| `RUN-20261213-101248-2641bb` / `RUN-20261213-101558-3dc7af` | opt-tier CASE-0002 runs on the offline lane (watchdog clean) |

Commits: `244ca4d` (offline default when template exists), `bea8936` (always
offline + startup UI), `6ab5734` (docs).

## Caveats

- Template files live outside git; they are not reproducible from the repo alone.
  A machine without the template cannot run client tiers until one is provisioned.
- Offline mode intentionally skips online-only paths (realms, account services,
  multiplayer handshakes). Those are out of scope for renderer evaluation and are
  not claimed to be tested by the factory.
- The offline launcher never touches `accounts.json`; the static contract
  `static.offline_launch` asserts the template remains credential-free and the
  dummy account is used.
