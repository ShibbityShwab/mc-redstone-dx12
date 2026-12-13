# Factory benchmark world (2026-12-13)

The factory no longer benchmarks on the user-derived `FrozenAB2` terrain. Client tiers
install a factory-owned, resettable world template before every launch
(`guard.world_install`, `scripts/world-template.ps1`).

## World

- Fixed seed: **20261213** (stored in `data/minecraft/world_gen_settings.dat`).
- Derived from the safe factory save template (creative player, safe spawn at
  `(20, 71, -382)`, peaceful, no mobs/weather/daylight, keep-inventory, fall damage off),
  with all generated `dimensions/`, `players/` and maps removed and the seed replaced.
- Generated once by the client (smoke scenario at the committed baseline pose plus a
  `save-all flush` row), then snapshotted as the template:
  - tree `eafb3de89ac86778ed85ce01d63ea318cf35146dfb082eccf2868808f58a43a9`
  - 36 files, 9,484,368 bytes
- Template lives beside the Prism instance
  (`<instances>/DX12-26.4-factory/bench-template/FrozenAB2`), not in git (world files are
  machine-local); `bench/worlds/FrozenAB2.manifest.json` is the committed hash manifest.
  The previous user-derived world template was kept as `FrozenAB2.legacy` beside it.
- The factory client still opens the save named `FrozenAB2`; only its contents are now
  the factory-owned world. The user's own `New World` is never touched (save guard
  fingerprints it on every run).

## Baseline re-record

The committed mask/fps baseline was re-recorded on the new world because the geometry
changed. `bench/baseline-matrix.jsonl` is now the **per-row median of three complete
`core`-lane matrices** (fps only; masks/image from the first complete run), matching the
method documented in `scripts/baseline-median.ps1` (individual rows can measure 10–15%
slow under background load):

- source runs: `RUN-20261213-002527-adf97a`, `RUN-20261213-003603-11d51e`,
  `RUN-20261213-003731-91b139` (9 rows each; matrix JSONLs under `bench/`, gitignored)
- new median fps: 66.23, 67.15, 74.48, 80.63, 80.83, 82.05, 76.18, 76.97, 77.48
- smoke verification on the new template + baseline: `RUN-20261213-003914-40b1b0`,
  verdict pass in 51.8 s (`guard.world_install` pass, `smoke.check` pass,
  `guard.client_watch` pass, save guard unchanged).

This is a measurement change, not a shipped-default change: the renderer payload,
shipped profile and user save are untouched. Any future engine change that alters
geometry cost should re-record the baseline with the same median method and a case.
