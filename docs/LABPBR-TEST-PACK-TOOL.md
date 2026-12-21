# LabPBR synthetic test pack tool

`scripts/labpbr_test_pack.py` reproduces the ad-hoc synthetic LabPBR resource packs used by the
P-020c runtime probes in rounds 15–25 (see
[`renderer/docs/P-020c-LABPBR.md`](../renderer/docs/P-020c-LABPBR.md) §12). It builds a
self-contained `LabPBRTest.zip` from the vanilla 26.4 client jar, installs it into an explicitly
named Prism/MultiMC instance, reports its state, and uninstalls it without leaving residue.

> **Synthetic material only.** Every sidecar value in this tool is a fixed probe constant or a
> by-category guess. `mild`, `metallic` and `emissive` are deliberately uniform extremes;
> `realistic` is a selected subset with hand-picked smoothness codes and no metal or emission.
> None of it is photometric ground truth, a PBR authoring reference, or a production resource pack.

The tool does **not** launch, stop, deploy to, or render with Minecraft. It reads the client jar and
(only for `install`/`uninstall`) edits `options.txt`, its backup, and
`resourcepacks/LabPBRTest.zip` in the game directory you name. It never opens a world save.

## Requirements

* Python 3.10+ (verified with CPython 3.12.10 on Windows).
* [Pillow](https://python-pillow.org/) (`PIL`) for reading base PNG dimensions and encoding RGBA
  sidecar PNGs (verified with Pillow 13.0.0). `numpy` is **not** required.
* Standard-library `unittest` for the tests; `pytest` is not required.
* The Minecraft 26.4 Fabric client jar in the Gradle cache, or a path passed with `--jar`.

Run the commands below from the repository root. On Windows, `python scripts\labpbr_test_pack.py`
works the same as the forward-slash form shown here.

## Quick start

```powershell
# 1. Build the default (mild) pack into temp/test-packs/LabPBRTest.zip.
python scripts/labpbr_test_pack.py build --mode mild

# Other presets:
python scripts/labpbr_test_pack.py build --mode metallic
python scripts/labpbr_test_pack.py build --mode emissive
python scripts/labpbr_test_pack.py build --mode realistic

# 2. Install into a Prism instance (or pass --minecraft-dir <game dir> directly).
python scripts/labpbr_test_pack.py install --instance-dir "C:\path\to\PrismLauncher\instances\DX12-26.4-factory"

# 3. Inspect.
python scripts/labpbr_test_pack.py status --instance-dir "C:\path\to\PrismLauncher\instances\DX12-26.4-factory"

# 4. Remove the pack and restore options.
python scripts/labpbr_test_pack.py uninstall --instance-dir "C:\path\to\PrismLauncher\instances\DX12-26.4-factory"
```

`install` takes the zip from `temp/test-packs/LabPBRTest.zip` by default; use
`--zip <path>` to install a zip built elsewhere. `status`/`uninstall` need no zip argument.

Close the client (or use the shared client window) before installing or uninstalling: Minecraft
rewrites `options.txt` when it saves options/exits, which can undo a change made while it is
running. The tool itself never touches a running process. This unit did **not** install into,
restart, or GPU-test the live instance.

## Input: discovering the vanilla block PNGs

`build` looks for the client jar in this order:

1. `--jar <path>` when given;
2. otherwise the newest non-`-sources`/non-`-javadoc` `*.jar` under
   `%GRADLE_USER_HOME%` (or `$GRADLE_USER_HOME`, else `~/.gradle`) followed by
   `caches/fabric-loom/minecraftMaven/net/minecraft/minecraft-client-deobf/26.4/`.

On this machine the discovered jar is
`C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\minecraftMaven\net\minecraft\minecraft-client-deobf\26.4\minecraft-client-deobf-26.4.jar`.
Use `--gradle-user-home <dir>` to point discovery at a different Gradle home.

Only top-level `assets/minecraft/textures/block/<name>.png` entries are read. Nested directories
(`block/<sub>/...`), item textures, non-PNG files, and non-block assets are ignored. The 26.4 jar
contains **1322** such block PNGs. Base PNG bytes are copied into the pack verbatim (never decoded
and re-encoded); Pillow only reads their width/height so each sidecar has the same dimensions
(including vertical animated strips, where the whole strip is emitted and the renderer uses its
first frame).

If a vanilla block name would collide with another block's `_s`/`_n` sidecar (for example a block
literally named `foo_s` next to `foo`), `build` fails before writing any output instead of silently
overwriting an entry.

## Output: `LabPBRTest.zip`

The default output directory is `temp/test-packs/` at the repository root; override it with
`--output-dir <dir>`. The directory is scratch space and is not meant to be committed (it is not
currently listed in `.gitignore`).

Layout inside the zip:

```
pack.mcmeta
assets/minecraft/textures/block/<name>.png       # vanilla base, bytes copied from the jar
assets/minecraft/textures/block/<name>_s.png     # LabPBR specular / smoothness / metal / emission
assets/minecraft/textures/block/<name>_n.png     # LabPBR normal map
```

`pack.mcmeta` for Minecraft 26.4:

```json
{
  "pack": {
    "pack_format": 104,
    "min_format": [104, 0],
    "max_format": [104, 0],
    "description": "LabPBRTest synthetic test pack (mode: <mode>); generated by scripts/labpbr_test_pack.py for renderer testing only - not a realistic PBR pack."
  }
}
```

All three format fields are required by 26.4; `pack_format` alone is rejected as incompatible and
a loose folder or a zip without a root `pack.mcmeta` is not discovered. Entries are written in
deterministic order with fixed ZIP timestamps (1980-01-01) and fixed permissions, so rebuilding the
same mode from the same jar and Pillow version yields a byte-identical zip.

Entry counts: the three all-block modes write `1 + 3 × 1322 = 3967` entries (1322 base PNGs,
1322 `_s`, 1322 `_n`); `realistic` writes `1 + 3 × 117 = 352`.

## Modes and sidecar values

`_s` is RGBA8: `R` = LabPBR perceptual smoothness (0 rough … 255 smooth), `G` = dielectric F0
code or metalness (≥230 is metal), `B` = porosity/SSS (unused here, 0), `A` = linear emission
(0 = none, 100 = synthetic emission, 255 = no emission/sentinel). `_n` is RGBA8: `R`/`G` = normal
XY around 128, `B` = ambient occlusion (255 = none), `A` = height (255 = none/default).

| mode | blocks included | `_s` RGBA (uniform per texture) | `_n` R/G sine amplitude | purpose |
|---|---|---|---|---|
| `mild` | all 1322 | `(120, 128, 0, 0)` | ±24 around 128 | non-emissive, smoother-than-neutral dielectric; the A=0 control for the emission A/B |
| `metallic` | all 1322 | `(230, 245, 0, 0)` | ±72 around 128 | smooth metal (G=245 ≥ 230), strong bump; round-15 style positive control |
| `emissive` | all 1322 | `(120, 128, 0, 100)` | ±24 around 128 | same material as `mild` plus A=100 linear emission; round-22/25 style emissive probe |
| `realistic` | selected 117 of 1322 | `(R_category, 128, 0, 0)`, all dielectric, non-emissive | ±12 around 128 | plausible terrain look-dev subset; **still synthetic** |

Every sidecar `_n` has `B = 255` (no baked AO) and `A = 255` (no height data) and is neutral
`(128, 128, 255, 255)` at texel `(0, 0)`. The bump map is a tileable sine: `R = 128 + round(A *
sin(2πx/width))`; `G = 128 + round(A * sin(2πy/periodY))`, where `periodY` is `width` for vertical
animation strips whose height is a multiple of the width, otherwise the texture height. `_s` alpha
is therefore `0` for `mild`, `metallic` and `realistic`, and `100` for `emissive`; `_n` alpha is
always `255`.

### `realistic` selection (26.4 jar)

The subset is chosen by the anchored name rules in `REALISTIC_RULES`; the roughness/smoothness
code is a per-category guess, not measured photometry. Metalness and emission are deliberately
**none** for every entry (`G=128`, `B=0`, `A=0`). Everything else in the jar is skipped.

| category | rule summary | count in 26.4 jar | `_s.R` (smoothness) |
|---|---|---|---|
| grass and grass-like | `grass_block_top/side/side_overlay/snow`, short/tall grass, `fern`, `moss_block` | 9 | 64 |
| leaves | names ending `_leaves` | 16 | 50 |
| planks | names ending `_planks` | 13 | 150 |
| logs, wood, stems | names ending `_log`, `_log_top`, `_wood`, `_stem`, `_hyphae` | 54 | 100 |
| water | `water_still`, `water_flow` | 2 | 240 |
| stone-like | `stone`, `smooth_stone`, `cobblestone`, `mossy_cobblestone`, `granite`, `diorite`, `andesite`, `deepslate`, `cobbled_deepslate`, `tuff`, `netherrack`, `gravel`, `obsidian` | 13 | 90 |
| dirt-like | `dirt`, `coarse_dirt`, `rooted_dirt`, `podzol_top`, `mycelium`, `mud`, `clay`, `sand`, `red_sand`, `soul_sand`, `soul_soil` | 10 | 80 |
| **total selected** | | **117** (1205 skipped) | |

The actual counts depend on the jar; the rules are the source of truth. This preset is intended for
soft look-dev comparisons (stone/planks/leaves/wood/water/grass/dirt only), not for validating
metal or emissive paths.

## Command reference

### `build`

```
python scripts/labpbr_test_pack.py build --mode {mild,metallic,emissive,realistic}
    [--jar PATH] [--gradle-user-home DIR] [--output-dir DIR]
```

Prints the output path and size, mode, jar path and block-PNG count, included/skipped textures,
sidecar image count, and zip entry count. Rebuilding replaces the output atomically.

### `install`

```
python scripts/labpbr_test_pack.py install (--instance-dir DIR | --minecraft-dir DIR)
    [--zip PATH] [--force]
```

1. Validates that `--zip` (default `temp/test-packs/LabPBRTest.zip`) is a readable pack with root
   `pack.mcmeta`, `pack_format:104`, `min_format`/`max_format` `[104,0]`, and block PNG entries.
   Nothing in the instance is touched if this fails.
2. Reads `options.txt`, parses its single `resourcePacks:` JSON list, and computes
   `["vanilla", <other existing packs in order>, "file/LabPBRTest.zip"]`. `vanilla` is inserted at
   the front if missing; existing non-LabPBR entries are preserved; our entry is appended last.
   For the normal `resourcePacks:["vanilla"]` or `resourcePacks:[]` case the result is exactly
   `resourcePacks:["vanilla","file/LabPBRTest.zip"]`. Only that line is rewritten; all other lines,
   the file's LF/CRLF style, a possible BOM, and any non-ASCII pack names are preserved.
3. Creates `options.txt.pre-labpbr-test` next to `options.txt` from the pre-install bytes if no
   backup exists and the install changes `resourcePacks` (exclusive create; original bytes, not a
   re-serialization). If our entry is already listed, an existing backup is left untouched and a
   reinstall writes nothing when the pack list is already in the target form; if the entry was
   already listed without a backup, no backup is created, so `uninstall` simply removes the entry.
4. Atomically copies the zip to `<game dir>/resourcepacks/LabPBRTest.zip` (skipped when the bytes
   already match) and, if needed, atomically replaces `options.txt`.

Backup guard: if `options.txt.pre-labpbr-test` already exists, our entry is not currently listed,
and the existing backup differs from the current `options.txt`, `install` refuses with exit code 2
before changing anything. `--force` replaces that backup with the current `options.txt` and then
installs. A backup that already equals the current `options.txt` (for example after an interrupted
install) is reused without being rewritten. An existing backup whose pack is already installed is
preserved by reinstalls, including with `--force`.

### `uninstall`

```
python scripts/labpbr_test_pack.py uninstall (--instance-dir DIR | --minecraft-dir DIR)
```

* If `options.txt.pre-labpbr-test` exists, restores its bytes over `options.txt` and deletes the
  backup. This is the exact original file for a normal install/uninstall roundtrip.
* Otherwise, edits `options.txt` safely: removes **only** `file/LabPBRTest.zip` from
  `resourcePacks`, preserving other entries and every other line; leaves `vanilla` in place.
* Deletes `<game dir>/resourcepacks/LabPBRTest.zip` if present.
* Safe and idempotent: a second run changes nothing and exits 0. A missing `options.txt` with no
  backup is treated as already uninstalled.

### `status`

```
python scripts/labpbr_test_pack.py status (--instance-dir DIR | --minecraft-dir DIR)
```

Read-only. Prints the resolved `options.txt`, the current `resourcePacks` JSON list, whether
`file/LabPBRTest.zip` is listed, whether the `options.txt.pre-labpbr-test` backup is present, and
whether the installed zip is present. Example:

```
options: <game dir>\options.txt
resourcePacks: ["vanilla","file/LabPBRTest.zip"]
pack entry file/LabPBRTest.zip: present
backup options.txt.pre-labpbr-test: present (<game dir>\options.txt.pre-labpbr-test)
installed zip: present (<game dir>\resourcepacks\LabPBRTest.zip)
```

### Target directory resolution

`install`, `uninstall` and `status` require exactly one of `--instance-dir` or `--minecraft-dir`:

* `--instance-dir <instance>` is a Prism/MultiMC instance folder. The tool looks for
  `<instance>/minecraft/options.txt` (Prism), then `<instance>/.minecraft/options.txt` (MultiMC),
  then `<instance>/options.txt`.
* `--minecraft-dir <dir>` is the game directory itself, containing `options.txt` and
  `resourcepacks/` directly.

There is no implicit default instance: a missing or ambiguous target is an error, never a guess.

## Files the tool may touch

| path | when |
|---|---|
| `<output-dir>/LabPBRTest.zip` (default `temp/test-packs/LabPBRTest.zip`) | `build` |
| `<game dir>/options.txt` | `install` (atomic replace) and `uninstall` |
| `<game dir>/options.txt.pre-labpbr-test` | `install` (created once or replaced only with `--force`), `uninstall` (removed) |
| `<game dir>/resourcepacks/LabPBRTest.zip` | `install` (atomic copy), `uninstall` (removed) |

Nothing under `saves/` is read or written; no other file in the instance is modified. Temp files
created during atomic writes live beside their destination and are removed on failure.

Exit codes: `0` success; `2` an expected `PackError` (missing jar/zip, invalid metadata, unsafe
backup, bad `options.txt`, missing target) with the reason on stderr. Argparse usage errors also
exit 2.

## Tests and verification

Unit tests live in `scripts/tests/test_labpbr_test_pack.py` (stdlib `unittest`, 17 tests, all on
disposable temp directories). Command run from the repository root:

```powershell
python -m unittest discover -s scripts/tests -p "test_labpbr_test_pack.py" -v
```

Result:

```
Ran 17 tests in 0.293s

OK
```

Coverage includes: `pack.mcmeta` fields, exact entry layout, verbatim base bytes and deterministic
rebuild; per-mode `_s` RGBA values (including alpha 0/0/100), `_n` alpha/B=255, neutral origin and
sine amplitude; realistic subset inclusion/exclusion and slight bump; jar discovery/override and
`GRADLE_USER_HOME`; `--instance-dir`/`--minecraft-dir` layouts; `options.txt` parser/writer edge
cases (CRLF, BOM, missing line, malformed JSON, non-ASCII); install/status/uninstall roundtrip with
byte-exact restore; empty and extra `resourcePacks` entries; pre-existing backup refusal and
`--force` replacement; backup preservation on idempotent reinstalls; reuse of an equal backup;
uninstall without a backup; and rejection of missing/wrong-format zips before touching options.
No existing test or assertion was changed or skipped by this unit.

Actual real-jar builds in a scratch directory (not the live instance), 2026-12-21, Pillow 13.0.0:

| mode | block PNGs in jar | included | skipped | sidecar images | zip entries | zip bytes |
|---|---|---|---|---|---|---|
| `mild` | 1322 | 1322 | 0 | 2644 | 3967 | 1,368,870 |
| `metallic` | 1322 | 1322 | 0 | 2644 | 3967 | 1,376,676 |
| `emissive` | 1322 | 1322 | 0 | 2644 | 3967 | 1,374,147 |
| `realistic` | 1322 | 117 | 1205 | 234 | 352 | 115,760 |

All four built zips passed `ZipFile.testzip()` and carried `pack_format=104`,
`min_format=[104,0]`, `max_format=[104,0]`. A real `emissive` zip was also installed into, reported
with `status`, and uninstalled from a disposable temp instance through the CLI: install exited 0
and created the backup, status printed `resourcePacks: ["vanilla","file/LabPBRTest.zip"]` with the
backup present, and uninstall exited 0 restoring the original `options.txt` SHA-256 with the backup
and zip removed. No live Prism instance or world save was touched, and no client launch, GPU run,
deploy, or renderer build was performed by this unit.

## Limitations / residual risk

* The pack is synthetic; it does not validate rendering quality or photometric correctness. Only
  the runtime probes in the P-020c round notes (with the client launched by the lead) can show the
  in-world effect.
* The tool was tested on Windows/CPython 3.12/Pillow 13; other Pillow versions may produce
  different PNG/zlib bytes (the material values remain the same, and rebuilds with one environment
  are deterministic).
* A running Minecraft client can overwrite `options.txt` on exit; install/uninstall while the
  client is stopped or use the factory's client window protocol. The tool deliberately does not
  manage processes.
* `realistic` category choices and roughness codes are hand-picked from block names only; it has
  no metal, emission, or per-texel artwork, and is still synthetic.
* `temp/test-packs/` is local scratch and is not currently in `.gitignore`; do not commit built
  zips.

See [`renderer/docs/P-020c-LABPBR.md`](../renderer/docs/P-020c-LABPBR.md) §12 for how these modes
map to the round-15–25 probes.
