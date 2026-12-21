# Showcase stress scenes — notes (03 Crimson Horde, 04 Redstone Foundry)

Owner: stress-scene worker. Files in this directory owned by this worker:

| File | What it is |
|---|---|
| `03_crimson_horde.json` | Generated scenario matrix: 212 static mobs + 10 armour stands in a lava-lit nether colosseum at `(7800, 180, 6200)`. 5 rows, 5 captures. |
| `04_redstone_foundry.json` | Generated scenario matrix: static redstone, 570 lamps, logic rows, block-entity menagerie and a glass/water coolant tank at `(8600, 180, 6200)`. 5 rows, 5 captures. |
| `build_stress_scenes.py` | Deterministic builder **and** validator (stdlib only). Rewrites both JSON files byte-for-byte and validates everything below. Does not launch Minecraft, touch a save or use the GPU. |
| `notes-stress.md` | This file. |

No commit made. These files intentionally carry **no `profile` block** — launch-latched renderer knobs belong to the
evaluation suite (`overrides`), not to the scenario. Both files carry top-level metadata (`_comment`, `_generator`,
`_scene`, fallback `pose`) that `Dx12BenchEntrypoint.loadPlan()` ignores; only `pose`/`scenarios`/`settle`/`profile`
are read from the top level, and the rows use only the keys the entrypoint parses.

## Regenerate / validate

```powershell
python eval/scenarios/showcase/build_stress_scenes.py            # write + validate both files
python eval/scenarios/showcase/build_stress_scenes.py --check    # validate on-disk files only, write nothing
python eval/scenarios/showcase/build_stress_scenes.py --no-jar   # skip optional 26.4 client-jar ID check
```

By default the validator loads the Minecraft 26.4 client jar from
`%USERPROFILE%\.gradle\caches\fabric-loom\26.4\minecraft-client.jar` (override with `--jar`) and checks every block id
against `assets/minecraft/blockstates/*.json`, every block-state value used against that block's variant keys, and every
entity id against the `entity.minecraft.*` keys in `en_us.lang`. If the jar is absent a warning is printed and the id
check is skipped; all other checks still run.

## At a glance

| | 03 Crimson Horde | 04 Redstone Foundry |
|---|---|---|
| Site / floor top block | `x=7800, y=180, z=6200` | `x=8600, y=180, z=6200` |
| Cleared volume (air first, every launch) | x 7744..7856, y 136..260, z 6084..6316 = 3,291,125 blocks | x 8520..8660, y 140..260, z 6116..6284 = 2,883,309 blocks |
| `/forceload add` (block coords) | `7744 6084 7856 6316` → 8×15 = 120 chunks | `8520 6116 8660 6284` → 10×11 = 110 chunks |
| First-row commands | 1541 (fill 1148, fill-air 125, setblock 27, summon 222, kill 13, rule 5, forceload 1) | 356 (fill 90, fill-air 121, setblock 137, kill 2, rule 5, forceload 1) |
| Largest single `/fill` | 26,329 blocks (< 32,768) | 23,829 blocks (< 32,768) |
| Placed (non-air) block cells | 163,915 | 134,404 |
| Placed-block bbox (x,y,z) | (7753, 158, 6153) .. (7847, 197, 6247) | (8546, 170, 6146) .. (8654, 192, 6254) |
| Distinct block ids | 9 | 75 |
| Summons | 222 (212 mobs + 10 armour stands) | 0 |
| Rows / captures | 5 / 5 (`samples: 1`, `settle: "built"`, `capture: true`) | 5 / 5 (same) |

Only the **first row** of each file carries the build command list; rows 2–5 are camera-only and reuse the world state,
exactly like `bench/scenarios/flatbox-lab.json`. Run the file from its first row (or the whole matrix) in a freshly reset
benchmark world; running a single later row by itself in an empty world shows nothing.

## 03 Crimson Horde — build

Circular nether colosseum, centred on `(7800, 6200)`, floor top at `y=181` (top block `y=180`).

- Cylindrical plinth under the arena: radius 46, `y=158..168` blackstone, `y=169..179` polished blackstone bricks.
- Floor disc radius 46 at `y=180`, crimson nylium. Central **lava pool** radius 8 ringed by **magma blocks** (8 < r ≤ 10).
- 27 **shroomlight** inlays at y=180: 15 in a ring of radius 24 (angles 12° + 24°k), 12 in a ring of radius 16 (angles 15° + 30°k).
- Three concentric seating tiers, each rising one block:
  - T1: 30 < r ≤ 34, y=181, crimson planks (mobs stand at `y=182.02`)
  - T2: 34 < r ≤ 38, y=181..182, warped planks (feet `183.02`)
  - T3: 38 < r ≤ 42, y=181..183, polished blackstone bricks (feet `184.02`)
- Colosseum wall: 44 < r ≤ 46, y=181..186 polished blackstone bricks; cap ring 43 < r ≤ 47, y=187..188 crimson planks
  (top surface `y=189`). Wall is deliberately low so the south "balcony" cameras see the bowl over the rim.
- Four diagonal gate pillars at `(7800±32, 6200±32)`: 3×3 crimson stem y=181..194, 3×3 shroomlight y=195..196,
  3×3 polished blackstone brick cap at y=197.
- Floor walkable ring for the herd: radius 11..26 on the main floor (feet `181.02`); T1/T2/T3 hold 20/26/34 mobs and the
  10 armour stands.

### 03 entities (222 = 212 mobs + 10 armour stands)

| Type | Count | Type | Count |
|---|---:|---|---:|
| sheep (16 dye colours: three of each + two extra red/yellow) | 50 | villager (all 14 professions, levels 1–5, 7 biome types) | 14 |
| cow | 24 | zombified_piglin | 16 |
| pig | 26 | strider | 8 |
| chicken | 28 | magma_cube (Size NBT 0/1 → entity size 1/2) | 8 |
| rabbit (RabbitType 0..5) | 20 | armor_stand (3 with Small:1b, all ShowArms/NoBasePlate) | 10 |
| hoglin (IsImmuneToZombification:1b) | 18 | **total** | **222** |

Every summon carries `NoAI:1b,Silent:1b,Invulnerable:1b,PersistenceRequired:1b,NoGravity:1b` plus
`Rotation:[yaw,0.0f]` facing the lava core with a seeded jitter. Placement is seeded rejection sampling
(roster seed `0xC0FFEE`, placement `0xA11CE`, armour stands `0x57A7D`): region quotas floor 132 / T1 20 / T2 26 / T3 34
plus 10 stands on T3; minimum centre spacing = sum of half-widths + 0.20; no entity within 2.4 + half-width of a floor
camera column; the block cell under each entity's feet is checked to belong to its tier (the ring boundary is jagged in
block space, so radius alone is not enough).

Cleanup runs before any summon, scoped by absolute position and type — never players or unrelated types:

```
execute positioned 7800 180 6200 run kill @e[type=minecraft:<type>,distance=..64]
```

for each of `sheep, cow, pig, chicken, rabbit, hoglin, zombified_piglin, strider, magma_cube, villager, armor_stand`
plus `item` and `experience_orb` hygiene (13 kills). `difficulty normal` (not peaceful: peaceful despawn rules would
target the monster-class summons). `gamerule minecraft:advance_time/advance_weather/spawn_mobs false` and
`weather clear` use the exact 26.4 gamerule names the entrypoint's `applyBaselineCommands()` uses.

### 03 shots

`pose = [x, y(feet), z, yaw, pitch]`, camera eye = `y + 1.62`. All rows `samples: 1`, `settle: "built"`, `capture: true`.

| id | time | pose | warmup | motion (per rendered frame) | capture during motion | intent |
|---|---:|---|---:|---|---|---|
| `crimson-hero` | 6000 | `[7800.5, 199.0, 6126.5, 0.0, 23.5]` | 180 | — | no | Wide hero from the south balcony over the rim: whole bowl, lava core, horde, daylight colours. (First row: carries the build.) |
| `crimson-herd-pan` | 9000 | `[7800.5, 184.6, 6172.0, -22.0, 21.0]` | 160 | yaw +0.08°/f | yes | Close-up pan from the outer floor ring (r≈28) across the colourful herd towards the lava core and far tiers; golden-hour tint. |
| `crimson-crowd-sweep` | 6000 | `[7800.5, 184.0, 6182.5, -35.0, 14.0]` | 250 | yaw +0.22°/f | yes | Sweeping yaw through the crowd and across the lava pool (250-frame warm-up + fps/capture trail ≈ 80° sweep). |
| `crimson-balcony-dolly` | 12000 | `[7800.5, 201.0, 6116.5, 0.0, 22.0]` | 240 | dz +0.05, dy −0.015 | yes | Forward/down dolly from the balcony over the rim at sunset: translational parallax ghosting, far tiers reveal. |
| `crimson-lava-night` | 18000 | `[7792.0, 183.3, 6184.5, -27.0, 20.0]` | 200 | yaw +0.05°/f | yes | Final midnight lava-lit floor shot: emissive lava/shroomlight, warm bounce, HDR highlights, slow pan. |

Motion keeps advancing through the sample (1 frame), fps lead-in (10), fps window (90) and, with
`motionDuringCapture`, the capture frames. The validator budgets `warmup + 112` frames per row and walks **every frame**
(checking each frame is within the cleared volume and that feet and eye cells are not inside a placed block), so the
flyover/dolly end poses quoted above are conservative. The longest camera-to-entity distance (player feet to entity
feet at the most distant frame) is ≤ 124 blocks; the shortest `clientTrackingRange` among the summoned types in the
26.4 jar is 8 chunks = 128 blocks (rabbit, hoglin, zombified piglin) — hence the aerial cameras are lower than a
"50-storey" aerial would be. Raising them past this breaks the "all 222 entities visible" contract.

## 04 Redstone Foundry — build

Open-top rectangular foundry hall, `x 8550..8650`, `z 6150..6250`, floor top at `y=181`.

- Plinth `x 8546..8654, z 6146..6254, y 170..179`: deepslate bricks (170..175) + polished deepslate (176..179), 4-block
  ledge around the hall.
- Floor `x 8550..8650, z 6150..6250, y=180`: smooth stone.
- Perimeter wall at the four edges, y=181..186 deepslate bricks, y=187 waxed cut copper cap. 16 copper pillars
  (`waxed_copper_block` y=181..190, shroomlight y=191..192): 4 corners + 3 on each wall.
- **Lamp matrix**: 57 columns (x 8566..8622) × 10 rows (z 6160..6178, step 2) = **570 redstone lamps**. Even rows sit on
  a full line of `redstone_block` at y=180 and are **lit** (5 × 57 = 285 lit); odd rows sit on smooth stone and stay dark.
- **Copper-bulb strip**: 21 `copper_bulb` at z=6206, y=181 on a redstone-block line at y=180 (all powered/lit).
- **Logic rows** (feed-forward, no clocks; all at y=181):
  - z=6184: redstone block at x=8560 → 10 east-facing repeaters (delays 1,1,2,2,1,1,1,1,1,4)
  - z=6186: redstone block → 10 east-facing repeaters (eight delay 1, last two delay 3)
  - z=6188: redstone block → 6 compare-mode comparators → redstone block → 4 subtract-mode comparators
  - z=6190: 7 **observers facing east into air**, spaced every 3 blocks (each one's front block never changes → no pulses)
  - z=6192: pistons — 2 unpowered, 2 powered east-extending (normal + sticky, redstone block behind each), plus
    up-facing, south-facing sticky and west-facing normals
  - z=6194: 16 note blocks (unpowered, silent) on gold / iron / packed-ice / bone-block instrument bases at y=180
  - z=6196..6204: rails — plain, unpowered golden, powered golden (on a redstone-block line), detector, activator (21 each)
- **Block-entity menagerie** (rows at y=181, z=6208..6232):
  - z=6208: 10 chests + 11 trapped chests (spaced 2, so no double-chest merging)
  - z=6210: 16 barrels · z=6212: 17 coloured shulker boxes (all 17 colours) · z=6214: 15 hoppers
  - z=6216: 2 furnaces, 2 blast furnaces, 2 smokers, 3 brewing stands, 3 cauldrons
  - z=6218: 6 enchanting tables · z=6220: 4 bells (`attachment=floor,facing=north`) · z=6222: 6 anvils
    (anvil / chipped / damaged, all four facings) · z=6224: 3 beehives + 2 bee nests · z=6226: 8 decorated pots
  - z=6228: 13 coloured standing banners · z=6230: 4 lecterns · z=6232: 5 tripwire hooks
- **Cooling strip** on the east side: `blue_ice` column (x=8626) + `packed_ice` column (x=8627) + polished-deepslate
  curb (x=8628), all flush at y=180, z 6158..6238. Next to it an **enclosed glass/water tank**: glass at x=8630 and
  x=8634, glass lid at y=184 and glass end caps at z=6159 / 6239, glass top/bottom; water sources x=8631..8633,
  y=181..183, z=6160..6238. The tank shell is placed **before** the water, so the sources go into an already sealed
  cavity and cannot flow out or leave stray flowing blocks at the ends.

No clocks, no observer looking at a changing block, note blocks unpowered, furnaces unlit and fuelless, hoppers empty,
shulker boxes closed. Repeater/comparator chains settle in ~1.5 s (15 redstone ticks max), pistons extend once in
2 game ticks; `settle: built` + the 180–260 frame warm-up absorb that. Everything visible is then static except the
by-design ambient animations (enchanting-table books, banner cloth, water/lava textures, copper oxidation is avoided by
waxed copper, ice is packed/blue so it cannot melt).

Cleanup: the foundry summons no entities, so only two scoped hygiene kills are issued
(`execute positioned 8600 180 6200 run kill @e[type=minecraft:item,distance=..64]` and the same for
`experience_orb`). The validator requires that every summoned type in a scene has a scoped cleanup kill before the
first summon, so if entities are added later the check fails until cleanup is added.

### 04 shots

| id | time | pose | warmup | motion (per rendered frame) | capture during motion | intent |
|---|---:|---|---:|---|---|---|
| `foundry-hero` | 6000 | `[8594.5, 202.0, 6198.5, 180.0, 42.0]` | 180 | — | no | High-angle interior hero centred on the 570-lamp matrix (v2, 2026-12-21): whole matrix fills ~79% of frame width, all 570 lamp top centres unobstructed, logic rows and coolant tank visible. (First row: carries the build.) |
| `foundry-lamp-flyover` | 6000 | `[8590.5, 186.5, 6166.5, -78.0, 42.0]` | 260 | dx +0.06, dz +0.02 | yes | Macro flythrough east over the lamp matrix: emissive stripes, specular glints, translation ghosting over repeating geometry, ice strip and tank at the far edge. |
| `foundry-be-pan` | 9000 | `[8590.5, 184.0, 6207.5, -8.0, 24.0]` | 180 | yaw +0.10°/f | yes | Block-entity close-up pan: chests, barrels, coloured shulkers, hoppers, enchanting tables, bells, anvils, beehives, pots, banners, lecterns. |
| `foundry-coolant-pan` | 6000 | `[8620.5, 184.2, 6214.5, -141.0, 12.0]` | 200 | yaw +0.09°/f | yes | Glass/water tank pan over the ice channel towards the lamp grid: translucent sort, refraction/tint, reflection. |
| `foundry-night-glow` | 18000 | `[8564.5, 186.0, 6184.5, -116.0, 16.0]` | 220 | yaw +0.06°/f | yes | Final midnight low-angle shot from the logic corner across the warm lamp field, BE rows, ice strip and tank: emissive/HDR clipping and NRC noise at night. |

Camera eyes are all inside the cleared box, clear of placed blocks (checked every frame for moving rows), and never
inside the water/glass tank. The flyover ends at about `(8612, 186.5, 6174)` after the worst-case motion trail
(eye `y=188.12`), still 4.5+ blocks above the lamp tops and over the matrix.

## Bug surfaces these scenes are meant to expose

| Target | Where to look |
|---|---|
| Entity proxies / contact shadows / AO leaks | Horde: 222 entities over crimson nylium, shroomlight inlays and a full-moon night at 18000; crowded floor band; wide hero (small on-screen proxies) vs close pans (large proxies) |
| White / tint / ghost trails; FG, RR, FSR history | Horde `crimson-crowd-sweep`, `crimson-herd-pan`, `crimson-balcony-dolly`; Foundry `foundry-lamp-flyover`, `foundry-be-pan`, `foundry-coolant-pan`, `foundry-night-glow` — all captured **during** motion |
| Overdraw / transparency sorting | Horde: 212 overlapping mobs, striders/magma cubes, lava surface; Foundry: glass + water tank (two translucent layers) against lamps, ice, banners |
| Emissive / lights / light-count | Horde: lava, 27 shroomlights, 4 pillar tops; Foundry: 285 lit lamps + 21 copper bulbs + shroomlight pillar tops at midnight; lit vs unlit lamp rows in one frame |
| Block-entity proxy duplicates / stale BE state | Foundry BE menagerie: chests, trapped chests, barrels, 17 coloured shulkers, hoppers, brewing stands, enchanting tables (book), 4 bells, 6 anvils, beehives, pots, banners, lecterns, tripwire hooks |
| Glass / water / refraction / water mask | Foundry coolant tank and ice strip in `foundry-coolant-pan`, `foundry-night-glow`, hero |
| HDR clipping / bloom | `crimson-lava-night`, `foundry-night-glow`, lamp stripes against the sky |
| NRC / GI noise and additive black lift | Midnight shots (`crimson-lava-night`, `foundry-night-glow`) and the warm lamp bounce inside the hall |
| Repetition / aliasing / moiré | 570-lamp matrix from the hero, and the 10-row flyover |
| Shadow acne / peter-panning | Tier steps, pillar caps, chest/bell/anvil bases, rail lines |

## What the validator checks (and the evidence)

Run of 2026-12-21 in this workspace:

```
$ python eval/scenarios/showcase/build_stress_scenes.py
03_crimson_horde.json: scenarios=5 firstRowCommands=1541 kinds={'fill': 1148, 'fill-air': 125, 'forceload': 1, 'kill': 13, 'rule': 5, 'setblock': 27, 'summon': 222}
  maxFillVolume=26329 clearVolume=3291125 placedBlocks=163915 bbox=(7753, 158, 6153, 7847, 197, 6247) distinctBlocks=9
  summons=222 mobs=212 entities={'armor_stand': 10, 'chicken': 28, 'cow': 24, 'hoglin': 18, 'magma_cube': 8, 'pig': 26, 'rabbit': 20, 'sheep': 50, 'strider': 8, 'villager': 14, 'zombified_piglin': 16}
  shots=['crimson-hero', 'crimson-herd-pan', 'crimson-crowd-sweep', 'crimson-balcony-dolly', 'crimson-lava-night']
04_redstone_foundry.json: scenarios=5 firstRowCommands=356 kinds={'fill': 90, 'fill-air': 121, 'forceload': 1, 'kill': 2, 'rule': 5, 'setblock': 137}
  maxFillVolume=23829 clearVolume=2883309 placedBlocks=134404 bbox=(8546, 170, 6146, 8654, 192, 6254) distinctBlocks=75
  summons=0 mobs=0 entities={}
  shots=['foundry-hero', 'foundry-lamp-flyover', 'foundry-be-pan', 'foundry-coolant-pan', 'foundry-night-glow']

OK: wrote + validated 2 showcase scene files (IDs verified against C:\Users\ShibbityShwab\.gradle\caches\fabric-loom\26.4\minecraft-client.jar)
EXIT=0

$ python eval/scenarios/showcase/build_stress_scenes.py --check
OK: checked 2 showcase scene files (IDs verified against ...\fabric-loom\26.4\minecraft-client.jar)   EXIT=0
```

Checks performed by the script on every run:

- **JSON/schema**: parse round-trip; row keys limited to the entrypoint's parser keys; 5 rows; unique kebab-case ids;
  `time`/`warmup`/`samples` integer; `samples == 1`; `settle == "built"`; `capture is True`; pose = 5 finite numbers,
  pitch in [-90, 90], yaw in [-360, 360]; motion keys limited to the five supported deltas; `motionDuringCapture` only
  with motion.
- **Command grammar**: every command is one ASCII line with no leading `/` and matches one of fill / setblock / summon /
  scoped `execute positioned … run kill` / forceload / gamerule / difficulty / weather. Anything else is an error.
- **Fill limits**: corners ascending, every `/fill` ≤ 32,768 blocks (max 26,329 / 23,829), every fill and setblock lies
  inside the scene's own cleared box, and the air fills cover the cleared box exactly.
- **Forceload**: block-coordinate range equals the cleared box range (the 26.4 `ForceLoadCommand` takes
  `ColumnPosArgument` = block columns, confirmed from the jar), and the chunks it touches number ≤ 256 (120 / 110).
- **Cleanup**: kill selectors are `execute positioned <scene site> run kill @e[type=minecraft:<own type>,distance=..64]`;
  never `player`; every summoned type is cleaned; all kills precede the first summon; radius in [8, 64].
- **Entities**: per-type counts equal the declared roster (212 mobs, inside [150, 220]; +10 armour stands); every summon
  has all five `NoAI/Silent/Invulnerable/PersistenceRequired/NoGravity:1b` tags; summon position inside the tiers and on
  the right tier's block cell, with feet and head cells in air; every entity ≥ 2 blocks from any camera column.
- **Camera**: for every row, every frame from 0 to `warmup + 112` (all frames when motion is non-zero) keeps feet and eye
  inside the cleared box and out of every placed block; the eye is ≥ 124 blocks from no summon is violated (i.e. all
  summons within 124 blocks of every camera position, inside the shortest 128-block tracking range).
- **26.4 client jar** (optional, on by default when present): block ids exist as blockstates, block-state values used
  appear in that block's blockstate variant keys, entity ids exist in the `entity.minecraft.*` lang keys.

Extra evidence gathered while authoring (not required to rerun the generator):

- **Negative tests of the validator** (mutated copies in memory, no files written): an invented block id, an invalid
  `repeater[delay=9]` value, a forceload with chunk coordinates, a summon missing `NoAI:1b`, an unknown entity id and a
  removed sheep cleanup were each rejected with a specific error message.
- **26.4 NBT/command facts taken from the client jar**, not from memory: base entity tags `NoGravity`, `Silent`,
  `Invulnerable`, `Rotation` and mob tags `NoAI`, `PersistenceRequired`; `Sheep` stores `Color` through
  `DyeColor.LEGACY_ID_CODEC` (`Codec.BYTE`, so `Color:14b`) and `Sheared`; `Rabbit` stores `RabbitType` through
  `Rabbit.Variant.LEGACY_CODEC` (`Codec.INT`, so `RabbitType:0`); `AbstractCubeMob` stores `Size` as `getSize() - 1`
  (so NBT 0/1 → entity size 1/2); `VillagerData` is a compound with `type`, `profession` (registered names) and
  `level`; `ArmorStand` has `Small`, `ShowArms`, `NoBasePlate`; `Hoglin` has `IsImmuneToZombification`. Block-state
  property names/values were checked against the 26.4 blockstate JSONs (repeater `delay/facing/locked/powered`,
  comparator `facing/mode/powered`, observer `facing/powered`, piston `extended/facing`, rail/powered_rail
  `shape/powered`, bell `attachment/facing`, anvil `facing`, barrel/hopper `facing`, beehive `facing/honey_level`).
- **Layout and framing previews**: the occupancy implied by each first-row command list was expanded and drawn
  top-down and in cross-section (throwaway Pillow script outside the repo) to confirm the circular rings, tier steps,
  lava core, pillar/wall heights, lamp stripes, BE rows, tank and all camera positions. A second throwaway voxel
  ray-cast (400×225, 70° vertical FOV, entities splatted as dots, no textures/lighting) rendered every hero pose and
  the estimated capture-time pose of every moving shot (after `warmup + 104` frames of motion) to check that the hero
  and dolly see the whole bowl/hall, the herd pan starts outside the mob ring and looks inward, the lamp flyover
  frames the matrix rows rather than a single lamp, and the midnight shot includes lamps, BEs, ice and tank. Those
  previews are sanity aids only — they are not renderer output and say nothing about lighting/RT quality.

## Caveats / what was not done / residual risk

- **No Minecraft launch or GPU test was performed by this worker** (per assignment: the live client belongs to the
  lead, do not launch/stop/GPU-test). There are no captures, fps numbers or visual verdicts for these scenes yet. All
  evidence above is static validation. The first real run should read the bench log for `command timed out on server
  thread`, `settle timeout (TLAS never stopped growing)` and any `pose drift` warning.
- **Unmeasured runtime cost of the first row.** The arena's first row issues 1541 commands and clears 3.29 M blocks
  (125 fills of 26,329) plus forceloads 120 chunks of terrain generation; the foundry clears 2.88 M blocks and
  forceloads 110 chunks. Expected to be a few seconds on the server thread, but it was not timed here. The bench's
  settle phase is wall-clock limited (`bench_phase_timeout_sec`, default 45 s from scenario start); if a first run on a
  slow machine logs `settle phase timed out`, raise `bench_phase_timeout_sec` via the launch overrides rather than
  trimming the scene. Per-command timeout in `cmd()` is 10 s and only warns.
- **Piglins are not included.** In vanilla they zombify in the Overworld and the 26.4 `Piglin` bytecode only exposed
  `IsBaby` for this path; I did not verify an immunity NBT for them, so the nether cast is hoglins (with
  `IsImmuneToZombification:1b`), zombified piglins, striders and magma cubes instead. Villagers and armour stands are
  included.
- **Item frames are not included** (the requirement read "banners/item frames"); 13 coloured standing banners are the
  hanging-entity/BE stand-in. Adding item frames would need the entity `TileX/TileY/TileZ/Facing` NBT verified for 26.4.
- **No physical balcony geometry**: the "balcony" in `crimson-hero` / `crimson-balcony-dolly` is the elevated,
  pose-locked south viewpoint above the rim (the player is NoGravity while locked). The arena has a wall, cap ring,
  gate pillars and plinth, but no built viewing platform.
- **212 "mobs" + 10 armour stands = 222 entities.** The 150–220 target is met when counting living mobs only (includes
  14 villagers); total summons is 222.
- **Mobs are static** (`NoAI`), so there is no entity-walk motion; every trail/ghosting test in these files is driven
  by camera motion. Entity idle animation (e.g. chicken wing flap) and BE/time-based animation (enchanting-table book,
  banner cloth, lava/water texture scroll) continue by design, so two captures of those areas are not promised to be
  pixel-identical across unrelated runs even with identical camera state; the world state and camera paths are
  deterministic.
- **Arena is a floating sky build** (cleared volume from y=136/140 up). Very steep lower frame edges can show the
  void/terrain below the plinth; the cameras keep the bowl and all entities in frame but do not try to hide that.
- **Low rim is a deliberate compromise.** Cameras sit at eye heights 197–214 so the wall does not hide the bowl, while
  staying inside the 128-block entity-tracking range. Raising the hero/dolly cameras further would start dropping the
  farthest rabbit/hoglin/zombified-piglin summons from the client.
- **`samples: 1` on every row** keeps captures cheap; the fps figures the harness records for moving rows are measured
  while the camera is moving and are not steady-state fps numbers. These files define scenes/cameras, not a performance
  profile.
- Only the first row builds. If the showcase suite runs rows individually (each its own launch) instead of as a matrix,
  it must always run the first row of each file first; the later rows assume the build is already in the world.
- The JSON files are ASCII; the `_scene.shots` text is short; the long rationale lives here instead of inside the JSON
  `_comment` strings to keep the files readable.
