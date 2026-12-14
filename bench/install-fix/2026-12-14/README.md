# install-fix evidence - 2026-12-14 (Redstone Render 1.6, Rust product)

Non-client release-install QA for the F1/F2/F3 fixes in
[../../docs/INSTALL-FIX-2026-12-14.md](../../docs/INSTALL-FIX-2026-12-14.md). No Minecraft launch,
no GPU, no client, no save; every instance is a scratch root under `%TEMP%`.

| | |
|---|---|
| Command | `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\qa-install.ps1 -BundleDir <bundle> -ScratchRoot %TEMP%\install-fix-qa -SkipBuild` |
| Bundle | pinned FidelityFX SDK 2.4.0 signed bin, 5 files / 97,176,912 B, AMD Authenticode `Valid` |
| Product DLL | `renderer/out/dx12_mc.dll`, 3,126,272 B, sha256 `07dcabc89f7c750e...` |
| Base jar | `redstonerender-1.6.jar`, 1,339,783 B, sha256 `4a6499ffc0a79d4a...` |
| Result | **PASS - 77 checks, 0 failed, 0 bugs** (finding run: FAIL, 62 checks, 3 bugs) |

Files:

| File | Content |
|---|---|
| `qa-summary.json`, `qa-checks.txt`, `run-console.txt` | machine record of every check |
| `deploy-nomods.txt` | fresh instance with no `mods\` (F1 fixed: directory created, exit 0) |
| `deploy-modsfile.txt` | a **file** named `mods` (F1 fixed: exit 1, nothing installed) |
| `deploy-upgrade.txt`, `deploy-recover.txt` | normal upgrade + recovery deploy |
| `deploy-locked-denoiser.txt` | locked destination DLL (F2 fixed: exit 1, full rollback) |
| `deploy-crash-recover.txt` | simulated kill mid-commit (journal recovery) |
| `deploy-tampered-bundle.txt` | wrong-hash bundle rejected before the install |
| `loader-no-system32.txt` | production loader refuses a System32 copy; opt-in restores it (F3 fixed) |
| `loader-sdk-name-bundle.txt` | raw SDK-name bundle resolves inside the bundle, not System32 |
| `loader-module-dir.txt`, `loader-bundle-dir.txt`, `loader-missing-provider.txt`, `loader-typed-missing.txt` | installed-layout loader checks |

Note on provenance: `qa-summary.json` records `gitHead = 7cfea31`, the fix commit that precedes this
evidence commit; the run used that exact checkout (`-SkipBuild`, so the DLL and jar are the ones
described above). The scratch instances under `%TEMP%` are deleted after inspection; the committed
copies are the evidence of record.
