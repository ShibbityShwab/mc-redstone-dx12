# Deterministic deploy packaging — jar hash fix (2026-12-21)

Status: **fixed and verified byte-identical across repeated deploys.** This removes the
per-launch `jarSha256` drift that made NRC deadband r8 fail `comparability.build` even though
every arm ran the same DLL and jarName.

## Problem

`scripts/deploy-dx12-26.4.ps1` copies the Gradle base jar and repacks
`redstonerender-1.6-ourDLL.jar` on every bench launch (even with `-NoBuild`). Each run:

- created new zip entries (`fabric.mod.json`, `dx12_mc.dll`, four `META-INF` FidelityFX
  files, `LICENSE`, `NOTICE`) with the wall-clock time as `LastWriteTime`; and
- regenerated both FidelityFX manifests with `generatedAtUtc = (Get-Date)`.

Result: identical code produced different file hashes each launch — r8 arms recorded
`222c821e…`, `f26af59a…`, `01905bdb…` for the same DLL `02877688…`.

## Fix (`scripts/deploy-dx12-26.4.ps1`)

- All newly created zip entries are stamped with fixed
  `$jarEntryStamp = [DateTimeOffset]::new(2026, 12, 21, 0, 0, 0, [TimeSpan]::Zero)`.
  Existing copied base-jar entries retain their original timestamps.
- Both manifest `generatedAtUtc` fields use
  `$provenanceStamp = $ourDllFile.LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ssZ')` instead
  of wall clock. Repackaging the same DLL is now reproducible; a rebuilt DLL still changes the
  provenance timestamp and hash.

## Verification

Two consecutive `powershell.exe -NoProfile -ExecutionPolicy Bypass -File
scripts/deploy-dx12-26.4.ps1 -SkipBuild -NoLaunch` runs:

- both printed `jar packaged: 3033083 bytes sha256=1102bc5e29c31275`;
- full SHA-256 `1102bc5e29c312758af8eecff60653e4c310bb8b82b946c1efaf988e0c9a3ca8` both;
- jar bytes **identical**, 179 entries, same order, zero metadata/content diffs;
- staged/installed `dx12mod\FIDELITYFX-MANIFEST.json` both
  `sha256=6be8cb05d5a6be2f`, size 3397, `generatedAtUtc=2026-12-21T15:08:51Z`
  (the DLL provenance stamp).

Evidence: `docs/evidence/deploy-determinism-20261221/` (`result.json`, two deploy logs).
Regression guard: `eval/tests/test_deploy_reproducibility.py` (source contract for fixed
entry stamps and manifest provenance). NRC deadband tests **39 PASS**, deploy test **1 PASS**;
full eval suite **120 tests, 1 skipped, PASS**.

## Scope / follow-up

- r8's recorded rows still carry the old differing jar hashes and its **FAIL** verdict is
  unchanged; this fix applies to future bench/NRC runs.
- An unmodified Gradle rebuild can still produce a different base jar; comparability is for
  repeated launches/repackaging of the same built base jar and DLL, which is exactly the
  per-arm bench path.
- Next deadband attempt also benefits from the driver's corrected `-FpsFrames 480` window
  (fits the harness's fixed 8 s fps limit) and scenario `hdr` key removal; remaining r8
  blockers (scene streaming warnings, B target-mode mismatch, non-finite training metrics,
  missing flicker burst) are still open.
