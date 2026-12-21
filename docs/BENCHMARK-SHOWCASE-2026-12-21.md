# REDSTONE SHOWCASE — flagship deterministic benchmark tour

The evaluation loop's original three-stop garden tour is only a smoke test. **REDSTONE SHOWCASE** is the
flagship benchmark: six authored environments, **27 captured shots**, built deterministically from server
commands inside isolated sky volumes, traversed by fixed cameras and scripted pans/dollies/cranes. Every
scene is deliberately hostile to a different renderer subsystem so regressions surface as pictures and
fps deltas, not adjectives.

All scenes live in `eval/scenarios/showcase/`, have no `profile` block (suite launch overrides own every
renderer knob), rebuild only their own far-away volume, and were statically checked against the local
Minecraft 26.4 client jar for block/entity IDs, block-state properties, fill sizes, camera clearance and
motion paths.

## Run

```powershell
# Visual/parity pass: two parallel clients per scene (no fps claims)
python eval/evalctl.py run --suite eval/suites/showcase-quality.json

# FPS/GPU-timing pass: strictly serial exclusive lane, 2560x1440, maxFps 240
python eval/evalctl.py run --suite eval/suites/showcase-performance.json

# Plan only / single scene
python eval/evalctl.py plan --suite eval/suites/showcase-quality.json
powershell.exe -NoProfile -ExecutionPolicy Bypass -File scripts/bench.ps1 -Mode matrix `
  -Scenarios eval/scenarios/showcase/05_crystalline_cavern.json -Tag my-scene -NoBuild -DryRun
```

Use a quiet GPU/client window; run through the factory-owned world where possible so the hash-verified
world template is reset first. Direct `bench.ps1` runs modify the dedicated factory world only in the
assigned arena boxes; the user's own save is never targeted.

## The tour

| # | Scene | Shots | What is intentionally hostile | Primary bugs it should catch early |
|---|---|---|---|---|
| 01 | **Lumen Atrium** — `01_lumen_atrium.json` | 5 | 12-column varied-material colonnade; quartz/deepslate/copper/oxidised copper/gold/prismarine/purpur/amethyst/basalt/concrete/lapis/iron; 8 stained-glass colours + tinted glass vault; water channels; glowstone/shroomlight/sea lanterns/froglights/end rods/candles/campfires; banners, armor stands, item frames, three block entities | Emissive atlas/LabPBR alpha & primary emission, coloured-metal F0 guide, tinted glass/translucency, water mask/caustics/SSR, HDR clipping, NRC additive lift, shadow acne, RR/NRC ghost on the moving pan |
| 02 | **Soul Forge** — `02_soul_forge.json` | 5 | Blackstone/copper gothic forge, 7-wide lava curtain into pool, side rills, 7 soul campfires, furnaces/blast furnaces/smokers, anvils, iron chains, crying obsidian, stained glass, soul/warm lanterns, skulls, banners; smoke/churning lava | Lava emissive & high-dynamic-range clipping, fire/smoke particles, coloured light vs RR, dark-material shadow detail, glass cutout/occlusion, moving crane/pan ghosting |
| 03 | **Crimson Horde** — `03_crimson_horde.json` | 5 | Circular crimson/warped colosseum with lava core, tiered seating, 27 shroomlights; **212 static mobs + 10 armor stands = 222 entities** (50 sheep in all 16 colours, 24 cows, 26 pigs, 28 chickens, 20 rabbits, 18 hoglins, 16 zombified piglins, 8 striders, 8 magma cubes, 14 villagers with professions); four moving camera shots incl. midnight finale | Entity proxy/capture correctness, tint/colour, shadows/AO leaks, duplicate/missing block-entity boxes, overdraw and CPU/GPU density cost, FG guard under camera sweep, RR/NRC history trails, white/ghost overlay on crowd edges |
| 04 | **Redstone Foundry** — `04_redstone_foundry.json` | 5 | **570 redstone lamps** (285 lit / 285 unlit), 21 powered copper bulbs, comparators/repeaters/observers/pistons/note blocks/rails, 10 chests + 11 trapped chests, 16 barrels, 17 coloured shulkers, 15 hoppers, furnaces/brew stands/cauldrons, 6 enchanting tables, 4 bells, 6 anvils, beehives/bees nests, pots, banners, lecterns; sealed glass water tank + blue/packed ice strip | Warm emissive lamp rows and HDR bloom/clipping, block-entity proxy duplicates/missing shapes, coloured metal/F0 guides, glass/water tank ordering, redstone geometry aliasing, macro flyover motion history, midnight emissive shot |
| 05 | **Crystalline Cavern** — `05_crystalline_cavern.json` | 5 | Prismatic glass-domed hall; quartz/prismarine/amethyst geode spires, packed/blue ice islets, sea pickles/coral/kelp/glow lichen, huge wall banners, hanging lanterns, dark dripstone tunnel opening into bright hall, 17×23 pool + walled aqueduct fall | Glass sorting/translucency and sky holes, water mask/refraction/caustics, animated water timing, dark-to-bright auto exposure/HDR, LabPBR emissive, path-trace noise/ragged edges, fast pan ghosting in moving capture |
| 06 | **Vista Skyloop** — `06_vista_skyloop.json` | 4 | Floating avenue, two wing islands, three quartz-prismarine arches, stacked banners, lantern rows, six hay+campfire beacons, contained spillway waterfalls, receding stepped-octagon rings; +Z glide, colossal rings static, moving FG pan and wing waterfall | Sky/atmosphere/horizon seams, LOD/distance and floating-island silhouettes, water falls, tall smoke particles, high-altitude darkness/ambient, FG guard & RR/NRC motion trails, exposure to sky |

Each scene folder includes a deterministic generator + `--check` validator and a `notes-*.md` with full
bounds, shot tables, build counts, target-bug lists and caveats. Re-running a generator rewrites its JSON
byte-for-byte.

## Determinism contract

- World: **FrozenAB2** template (`bench/worlds/FrozenAB2.manifest.json`, tree SHA-256
  `eafb3de89ac86778ed85ce01d63ea318cf35146dfb082eccf2868808f58a43a9`, 36 files, 9,484,368 bytes);
  factory client tiers install this fresh before every run. Player files excluded.
- Arena assignment: Atrium `6200/6200`, Forge `7000/6200`, Horde `7800/6200`, Foundry `8600/6200`,
  Cavern `9400/6200`, Vista `10200/6200` (x/z; base y≈180). Every scene clears its own volume with
  bounded `fill … air`, rebuilds with fixed commands, scopes entity cleanup to its own arena/type, and
  never touches another scene or spawn.
- Rules: fixed creative/peaceful/weather clear/daylight cycle off where set; static mobs `NoAI,Silent,
  Invulnerable,PersistenceRequired,NoGravity`; no redstone clocks; beds/bells/banners etc. default states.
- Camera: every static pose and moving path is authored, with `motion{ yaw/pitch/dx/dy/dz }` applied per
  rendered frame. Moving captures use `motionDuringCapture:true` only where intended to stress FG/RR/NRC
  history; other shots hold static during capture. Eye clearance is validated through the worst-case
  frame budget.
- Renderer: one common launch override set (2560×1440, render scale100, all-on path trace/NRC-only auto/
  FG interactive guard, shadows8spp, RR/hand denoise, RTGI selectors, HDR, LOD1024 quality2) with
  `-NoBuild -PidScoped`, prebuilt artifacts. Performance rows use `-GpuTiming`, maxFps240 and exclusive
  serial lane; quality rows use two parallel clients for image/mask captures only.

### Not perfectly bit-deterministic

Campfire smoke/flames, flowing lava/water ticks, animated mob parts and GPU/FG/NRC stochastic noise vary
frame-to-frame. Determinism means **same world geometry, commands, camera path, rules and render profile**;
image comparisons should use the existing parity thresholds rather than requiring identical PNG bytes.
FrozenAB2 has terrain below the sky builds; intentionally steep downward frames may see it/void.

## First-run cautions

- These files are **statically validated, not yet captured in-game** (authored 2026-12-21 while a user
  client was running). First real pass should watch `latest.log` for `command timed out on server thread`,
  `settle timeout`, `pose drift` and bench warnings. The Horde builds 3.29M air blocks + 1,541 commands
  in row 1 and Foundry clears 2.88M blocks + 356 commands; allow settle time and check server-thread
  command latency. Vista/Cavern water warmups assume the default ~120fps cap; higher frame rates may need
  larger warmup on the first row.
- If a command or settle warning occurs, fix the scene file/generator and re-run its `--check`; do not
  weaken evidence thresholds.
- Record the first clean performance pass as the showcase regression baseline (per-scene fps/masks/warnings),
  then retest after every renderer change through the command center. Quality runs compare captures for
  ghosting/colour/emissive/glass/water/ragged edges and should be reviewed by scene/shot id.

## First real pass — baseline recorded 2026-12-21

After the user closed Minecraft and PrismLauncher, all six scenes ran in the factory-owned world on the
quiet GPU with DLL `8522e5373d84ccbe…` + jar and the common all-on launch overrides. **27/27 shots
captured, 27/27 rows `warnings=[]`, all capture.ok=true.** Every scene built its arena, every summon
executed, every motion path stayed in bounds, and no command/settle/pose warning was emitted.

| Scene | Shots | fps per shot | Mean fps | Mask raw / resolved |
|---|---:|---|---:|---|
| 01 Lumen Atrium | 5 | 52.3, 40.3, 41.1, 45.2, 40.5 | **43.9** | 1.000 / 1.000 |
| 02 Soul Forge | 5 | 46.8, 41.1, 38.8, 41.7, 43.9 | **42.5** | 1.000 / 0.995 |
| 03 Crimson Horde | 5 | 64.2, 52.1, 49.5, 50.5, 48.1 | **52.9** | 0.836 / 0.835 |
| 04 Redstone Foundry | 5 | 73.7, 38.9, 40.8, 57.4, 55.9 | **53.3** | 1.000 / 0.997 |
| 05 Crystalline Cavern | 5 | 61.3, 56.0, 57.3, 52.1, 53.4 | **56.0** | 1.000 / 0.992 |
| 06 Vista Skyloop | 4 | 64.1, 73.9, 43.1, 61.7 | **60.7** | 1.000 / 1.000 |

Moving shots applied the expected deterministic motion frames: Atrium pan 270; Forge smelters pan 270
and soulrise crane 268; Horde pans 256/343/334/299; Foundry flyovers 353/273/295/314; Cavern glide 119
and moving capture 117; Vista glide 184 and moving pan 117. Each row's `motion` block records applied
yaw/pitch/delta and start/end pose. `frameTimesMs` p50/p95 and complete GPU timing pass data are in the
JSONL evidence copies.

### Evidence

- `docs/evidence/showcase-baseline-20261221/showcase-baseline-contact-sheet.png` — six real hero captures.
- Six `*-hero.png` (2560×1440 real frames) and six `showcase-perf-*.jsonl` row files in the same folder.
- Raw bench rows/captures: `bench/matrix-showcase-perf-{atrium,forge,horde,foundry,cavern,vista}*.jsonl`
  and matching PNGs.

### First-pass observations to investigate

- **Lumen Atrium is heavily washed out / over-bright** in the hero and related shots even with bright
  white quartz and gold under the all-on path-trace/NRC/FG profile; this is a genuine visual finding
  for the backlog (exposure/clipping vs NRC additive lift), not a command failure. Keep the baseline
  frame for before/after comparison.
- Crimson Horde raw/resolved masks are ~0.836/0.835 while every other scene is ≥0.992 resolved. That is
  a scene-specific signal worth checking (large unlit dark colosseum silhouette/covers much of the frame
  and bossbar/player hand); do not silently compare it to the old garden mask baseline.
- Foundry hero is a dark aerial with the 570-lamp matrix appearing small/far; the lamp flyover and night
  shots are the closer stress views. Consider tightening the hero framing in a later iteration, but keep
  this row set as the original baseline.
- These fps numbers are single-pass baseline observations on the all-on profile, not yet repeated
  counterbalanced A/Bs. Quality-suite parallel captures have not been run yet; this pass used the
  serial matrix path for every scene.

## Two-client quality pass attempted (2026-12-21, later)

Lead fixed the suite's invalid `parallel`+`pidScoped` combination, factory targeting and
Windows PowerShell module-path handling, then ran `showcase-quality.json` end-to-end on the
supported 640×360 small-window parallel path: **6/6 jobs passed, 58 PNGs/rows, all
`capture.ok=true`, all `warnings=[]`, masks clean** (job wall 473.5 s). However visual review
found **2/58 invalid PNGs on slot 2** (Forge anvil closeup blurred cyan, Vista moving pan
blurred grey) with no warning. A 2560×1440 parallel probe produced invalid slot-1 frames, and
an `amd_fg=0` probe still showed mismatched block textures. Full evidence and conclusions:
`docs/SHOWCASE-QUALITY-PASS-20261221.md` and `docs/evidence/showcase-quality-20261221/`.

Consequence: the two-client quality suite is marked diagnostic only; serial matrix captures at
2560×1440 remain the trusted acceptance path. Do not treat quality-row masks/fps as the
baseline (small-window masks and motion frame counts differ by construction).

## Foundry hero v2 (2026-12-21, later)

Foundry's hero camera was reframed (generator + JSON + offline framing gate) so the 570-lamp
matrix fills the frame instead of appearing as a dark distant aerial. Runtime validation on the
factory serial lane (`foundry-hero-v2`, 71.5 s job): **68.18 fps**, luma mean 139.6, p99 220.5,
`warnings=[]`, `captureDelta` all zero; new hero clearly shows the full lit/unlit matrix, logic
rows and coolant tank. Other four shots keep their camera and luma within ~2 units.
Evidence: `docs/evidence/showcase-foundry-hero-v2-20261221/` and
`docs/FOUNDRY-HERO-FRAMING-2026-12-21.md`. The v1 row set/captures are preserved as the
original baseline; a future baseline refresh should regenerate the Foundry hero and the
optional image-health envelope.

## Atrium exposure A/B (2026-12-21, later)

A five-arm geometry-settled serial hero A/B established that the Atrium washout is the raw
raster carrier shown through the path-trace passthrough route, not additive primary emission
(`DX12_PT_PRIMARY_EMISSION_SCALE=0`: luma 140.06 vs control 140.11), NRC (`rt_nrc=0`: 140.02,
CPU/GPU frame 16.51→9.68 ms, fps 59.68→75.35) or `rtx_lights=0` (140.08). `rt_path_trace=0`
changes the route to the darker legacy hybrid chain (luma 114.16, MAE 27.53). No default was
changed. Details: `docs/ATRIUM-EXPOSURE-AB-20261221.md`.
