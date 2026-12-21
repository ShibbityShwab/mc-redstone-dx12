# Material showcase scenes — Lumen Atrium & Soul Forge

Owner: materials showcase worker. Scope: `eval/scenarios/showcase/01_lumen_atrium.json`,
`02_soul_forge.json`, the generator `build_materials_scenes.py`, and this note. No other files were
edited and nothing was launched, stopped, built, or GPU-tested (the live client was left alone).

## Files

| File | Purpose |
|---|---|
| `01_lumen_atrium.json` | Bright colonnade / water / glass / metal / emissive showcase, 5 shots |
| `02_soul_forge.json` | Dark volcanic forge with lava, soul fire, furnaces, anvils, smoke, 5 shots |
| `build_materials_scenes.py` | Deterministic generator + offline validator (`--check` validates checked-in files) |
| `notes-materials.md` | This note |

Regenerate / validate:

```powershell
python eval/scenarios/showcase/build_materials_scenes.py            # rewrites both JSON files, then validates
python eval/scenarios/showcase/build_materials_scenes.py --check    # validates the files on disk without writing
python eval/scenarios/showcase/build_materials_scenes.py --no-jar   # skip block id / blockstate jar checks
```

Both JSON files are **full bench scenario files**: top-level `_comment`, `pose` (== first shot's pose)
and `scenarios[]`; scenario keys are only ones `Dx12BenchEntrypoint.loadPlan()` reads. There is
deliberately **no `profile` block** in either file so the evaluation suite launch overrides own every
renderer knob. Commands have no leading slash (the entrypoint feeds them to
`performPrefixedCommand` with ALL_PERMISSIONS and suppressed output). No redstone, no random-tick
blocks, no mob spawning; weather is cleared and `minecraft:advance_time`, `minecraft:advance_weather`,
`minecraft:spawn_mobs` are frozen with the same 26.4 gamerule names the entrypoint's own baseline uses.
`samples: 1`, `settle: "built"`, `capture: true` on every shot.

## Arena coordinates (the only blocks touched)

Both arenas are isolated sky-build boxes; commands only touch their own box. `fill ... minecraft:air`
runs first (three slabs per box), then everything is rebuilt.

| Arena | Centre | Edit box x / y / z | Forceload | Resolved chunks | Floor surface top |
|---|---|---|---|---|---|
| Lumen Atrium | (6200, 6200) | 6172..6228 / 180..205 / 6172..6228 | `forceload add 6172 6172 6228 6228` | x 385..389, z 385..389 (25) | y = 183.0 (floor block layer y = 182) |
| Soul Forge | (7000, 6200) | 6972..7028 / 180..205 / 6172..6228 | `forceload add 6972 6172 7028 6228` | x 435..439, z 385..389 (25) | y = 183.0 (floor block layer y = 182) |

* Actual extents written (excluding the air reset): Atrium x 6172..6228, y 180..201, z 6172..6228;
  Forge x 6972..7028, y 180..199, z 6172..6228 — every edit stays inside the assigned box.
* The air reset is split into three fills per box so no single command approaches the 32768 limit:
  57×10×57 = 32,490 and 57×6×57 = 19,494. **Largest single fill in either file is 3,249 blocks**
  (a 57×57 substrate layer); the validator rejects anything over 32,768.
* `pose = [x, y(feet), z, yaw, pitch]`; the camera eye is at `y + 1.62` (same convention as
  `readCamPose()` in the entrypoint). Floor top is y = 183.0 in both arenas, so the eye is always
  above the floor (lowest eye is 184.62 at crane frame 0; lowest *static* eye is 185.27 in the Atrium
  reflection close-up, 2.27 blocks above the floor).
* Two `kill @e[type=...,x=..,y=..,z=..,dx=..,dy=..,dz=..]` commands at the start remove **only**
  `minecraft:armor_stand` and `minecraft:item_frame` inside the box (re-run hygiene; no `@e` wide kill,
  no player or mob kill).

## Shot lists

All shots: `samples: 1`, `settle: "built"`, `capture: true`. Static shots use warmup 120. "default
max frame" is the worst-case motion frame index for the default 90-frame fps window plus 120 capture
frames when `motionDuringCapture` is true; the validator also walks a 900-frame fps override budget.
The `gaze` and air checks below were run over every frame of those ranges.

### `01_lumen_atrium.json`

| # | Scenario id | Time | Pose `[x, y, z, yaw, pitch]` | Warmup | Motion (per frame) | Default max frame | Eye y |
|---|---|---|---|---|---|---|---|
| 1 | `atrium-hero-colonnade` | 6000 | 6200.5, 188.0, 6220.5, 180.0, 4.0 | 120 | static | — | 189.62 |
| 2 | `atrium-reflection-closeup` | 10000 | 6204.4, 183.65, 6194.5, 78.0, 22.0 | 120 | static | — | 185.27 |
| 3 | `atrium-pan-flythrough` | 6000 | 6200.5, 187.2, 6216.5, 170.0, 3.0 | 180 | yaw −0.09°/f, dz −0.012 b/f; `motionDuringCapture: true` | 404 | 188.82 |
| 4 | `atrium-glass-vault` | 9000 | 6200.5, 185.4, 6202.5, 180.0, −30.0 | 120 | static | — | 187.02 |
| 5 | `atrium-ember-apse` | 12000 | 6200.5, 185.0, 6193.5, 180.0, 5.0 | 120 | static | — | 186.62 |

1. **Hero, wide static** from the south entrance looking north down the whole nave: two rows of six
   2×2 columns (quartz pillar, gold block, copper block, oxidised copper, prismarine bricks, red
   concrete / deepslate tiles, polished basalt, amethyst block, purpur pillar, cyan concrete, iron block),
   polished blackstone plinths and chiseled-quartz/gold entablature, two glowing chandeliers on iron
   chains, smooth-quartz nave with gold inlay strips and a gold/lapis/polished-blackstone medallion,
   two sea-lantern-lit flush water channels, lit apse dais, rose window and the glass vault.
2. **Reflective close-up, low static**: smooth quartz / gold inlay / polished blackstone in the
   foreground, sea-lantern-lit water channel and the copper column at the left, gold wall band, stained
   glass and the brass-coloured polished basalt aisles behind.
3. **Material pan / fly-through, moving**: yaw 170° → 153.8° at the end of warm-up, 133.6° at the
   default worst-case frame (60.7° at the extreme override); z 6216.5 → 6212.7 (default max) /
   6201.9 (extreme). Stays in the nave centreline, in air, for all 1,215 checked frames. Captured moving.
4. **Upward glass-vault static**: chandelier core, arms, end rods and chains against the light-blue /
   tinted-glass skylight, stepped stained-glass vault (light blue, cyan, purple, magenta), rose window
   with froglights and item frames.
5. **Ember / glow close-up static** at sunset: chiseled-quartz top step, gold altar with orange
   candles, 8 coloured candles, two soul campfires, two normal campfires, pearlescent froglight blocks,
   ochre/verdant froglight columns, rose window and banners.

Built content (Atrium): ~30 distinct vanilla block types, 12 different column materials; emissives =
glowstone, shroomlight, sea lanterns, ochre/verdant/pearlescent froglights, end rods, 8 lit coloured
candles, lit campfires and soul campfires; glass = 8 stained-glass colours, clear/tinted glass, copper
grate and oxidised copper grate; liquids = two contained water channels; block entities = enchanting
table, chest, barrel, lectern, potted plant, banners, 3 item frames; entities = 4 armor stands.

### `02_soul_forge.json`

| # | Scenario id | Time | Pose `[x, y, z, yaw, pitch]` | Warmup | Motion (per frame) | Default max frame | Eye y |
|---|---|---|---|---|---|---|---|
| 1 | `forge-hero-lava` | 12100 | 7000.5, 186.5, 6220.5, 180.0, 2.0 | 240 | static | — | 188.12 |
| 2 | `forge-pool-closeup` | 12100 | 7000.5, 184.6, 6200.5, 180.0, 12.0 | 120 | static | — | 186.22 |
| 3 | `forge-pan-smelters` | 12100 | 7000.5, 186.0, 6212.5, 200.0, 3.0 | 180 | yaw +0.10°/f, dz −0.012 b/f; `motionDuringCapture: true` | 404 | 187.62 |
| 4 | `forge-crane-soulrise` | 12100 | 7003.5, 183.0, 6209.5, 205.0, 12.0 | 180 | yaw +0.07°/f, pitch −0.07°/f, dy +0.008 b/f; capture static | 284 | 184.62 → 186.90 (→ 193.37 extreme) |
| 5 | `forge-soul-anvil-closeup` | 12100 | 6995.5, 184.6, 6201.5, 86.0, 5.0 | 120 | static | — | 186.22 |

1. **Hero, wide static**: blackstone/deepslate hall, 7-wide lava curtain falling from a
   polished-blackstone-brick monolith into a 13×15 flush lava pool edged by polished-blackstone-brick
   rim, crying-obsidian pylons on both sides, four 2×2 pillars with gilded bands and blackstone beams,
   three cross beams with emissive strips, six hanging pendants (soul lanterns west, warm lanterns east),
   two flush side lava rills, east furnace/blast-furnace/smoker bank, west soul-campfire bench, anvil
   pedestal, banners, skulls and the iron-bar smoke vent in the roof. Time 12100 = low sunset light
   through the stained glass.
2. **Lava pool close-up, low static**: warm-up 120; looks across the pool straight into the falling
   lava curtain, pylons, rim and monolith base with the furnace bank at right.
3. **Pan to smelters, moving**: yaw 200° → 218° (warm-up end) → 240.4° (default worst case) /
   321.4° (extreme); z 6212.5 → 6207.7 (default) / 6197.9 (extreme). Stays in air at x=7000.5, 1,215
   frames checked. Passes over the central anvil with >2 blocks clearance. Captured moving.
4. **Rising crane / rotating shot**: starts just east of the central anvil (x=7003.5, z=6209.5, gaze
   clearance checked over all 1,095 frames, including the 900-frame fps override: eye 184.62 → 193.37,
   still below the y=197 roof); yaw drifts toward the furnace bank, pitch drifts from +12° (down) to
   −7.9° (up) at the default worst case; capture is frozen at the end-of-fps pose.
5. **Soul & anvil close-up, static**: looks west across the rim at two soul campfires on the
   polished-blackstone-brick bench, with normal/chipped/damaged anvils, smithing table, stonecutter,
   soul lanterns and the altar-side soul lanterns in frame.

Built content (Forge): ~40 distinct vanilla block types. Liquids: one lava fall (7×11 source cells),
one 13×15 pool and two 2×21 rills, all contained by the floor/monolith/cheeks/rim/pylons. Emissives:
7 soul campfires, shroomlight and ochre-froglight strips, 2 warm froglights + 1 gold-coloured copper
bulb, 3 hanging lanterns + 3 hanging soul lanterns, 2 pedestal soul lanterns, two magma-block corner
tiles, crying obsidian, lava.
Block entities: furnace, blast furnace, smoker, anvils, chest, barrel, skulls, banners. **No water and
no redstone** in this arena — its reflective surfaces are polished blackstone, cut copper
and the lava itself.

## Bug surfaces the shots target (also embedded in each file's `_comment`)

* **Emissive atlas / LabPBR `_s` alpha / primary emission**: emitters placed directly next to neutral
  stone or metal (glowstone/shroomlight/froglights/end rods/candles/campfires against quartz, gold,
  blackstone) so emissive-only bleed, alpha-misread darkening or missing additive primary emission is
  visible; Atrium shot 4 looks straight through end rods into a bright glass vault (atlas alpha/bloom
  edge cases). Without a LabPBR resource pack the block-average fallback is the reference; with the
  synthetic pack the same surfaces exercise the t12/t14 path.
* **HDR clipping / NRC additive black lift**: stacked emitters over gold and smooth quartz (Atrium 1, 4,
  5) and over blackstone beside lava (Forge 1–5); sun/sky-lit gold band vs. sunset sky at time 12000
  (Atrium 5).
* **Coloured-metal F0 guide**: gold_block, copper_block, oxidized_copper, iron_block columns, cut_copper
  aisle borders, copper_bulb, iron chains/iron bars vs. dielectric quartz, prismarine, purpur, concrete,
  deepslate, blackstone.
* **RR/NRC ghosting & reprojection**: moving pan captures (`atrium-pan-flythrough`,
  `forge-pan-smelters`) where bright emitters pass high-contrast stained glass, gold/lapis medallions and
  black pillars; crane shot adds vertical translation + pitch drift.
* **Water mask / caustics / SSR**: Atrium's two flush sea-lantern-lit water channels plus smooth-quartz,
  gold and polished-blackstone floor reflections (shots 1–3); water is absent in Forge by design.
* **Glass translucency / cutout alpha / sky holes**: stained-glass windows & roof, clear glass, tinted
  glass (opaque to light), copper grate / oxidized copper grate, glass vault, iron-bar vent, amethyst
  clusters/buds, empty item frames, armor stands.
* **Shadow acne / light leaks**: quartz plinth rails, chiseled capitals, dais steps, underground
  sea-lantern light under water, lava edges/rim/vent bars, hanging cages of emissives near solid walls.
* **Fire / smoke / soul-flame particles**: seven soul campfires plus two normal campfires (smoke and
  flame particles) against dark walls, chains, glass and lava; particle sorting and soft-depth tests.

## Offline validation performed (no Minecraft launch)

`python eval/scenarios/showcase/build_materials_scenes.py` and `... --check` both exit 0 and print
`RESULT: PASS` for both files. The validator checks:

1. JSON parses; top-level has `_comment`, `pose`, `scenarios`; every scenario uses only keys the
   bench loader reads, with `_comment` > 80 chars and no `profile` block anywhere.
2. Every command is one of the modelled forms: `forceload add`, `fill`, `setblock`, `summon`,
   the two restricted `kill @e[type=...]` selectors, or an allow-listed rule/weather/difficulty/time
   command; no leading `/`; coordinates are min..max ordered.
3. Every `fill` and `setblock` stays inside the arena box; every fill volume ≤ 32768 (max seen 3,249).
4. Every block id and every explicit block-state property/value is checked against the local
   **Minecraft Java 26.4 client jar** `assets/minecraft/blockstates/*.json` (1,313 blockstate ids).
   This caught two 26.4 changes: `chain` no longer exists (uses `iron_chain[axis=y]`) and
   block-attached entities use `block_pos` NBT, not `TileX/TileY/TileZ` (item frames summon with
   `{Facing:2b,block_pos:[x,190,6176]}`; verified against `BlockAttachedEntity`/`ItemFrame` bytecode
   read with `javap` from the 26.4 jar).
5. A voxel simulation replays the build and walks every frame of every motion path — 1,215 frames for
   the Atrium pan, 1,215 for the Forge pan, 1,095 for the crane — including the worst-case capture-motion
   and 900-frame fps override budgets. At each frame it checks eye and feet cells and a 0.5-block cube
   around the eye are `air`, the camera stays in the arena box, pitch ∈ [−90, 90], the look ray is not
   blocked within 3 blocks, and reports the air cells below the feet. All pass.

Command counts (from the validator):

| File | First scenario commands | of which fills | of which setblock | of which summon | Preamble / rules / kills | Total commands over 5 shots |
|---|---|---|---|---|---|---|
| `01_lumen_atrium.json` | 140 | 93 (incl. 3 air-reset fills) | 32 | 7 | 11 | 160 |
| `02_soul_forge.json` | 133 | 90 (incl. 3 air-reset fills) | 35 | 0 | 11 | 153 |

Shots 2–5 in each file carry only the five rules commands (gamerules, difficulty, weather) and reuse
the arena built by shot 1. **Caveat:** this is above the rough "40–100 build commands" guideline —
it is 90/87 content fills plus 32/35 setblocks and 7/0 summons; every command is a coarse
fill/setblock (no per-block loops), the largest fill is 3,249 blocks, and the entrypoint awaits each
command on the server thread with a 10 s cap and no phase timer during commands.

## Caveats / residual risk

* **Not run in Minecraft.** Per the assignment I did not launch/stop the client, run a GPU test, or
  execute the bench. Visual composition, actual per-command latency and in-game command acceptance
  (especially the `summon` NBT and `kill @e[dx/dy/dz]` selectors) are unverified in-world. The
  generator/validator evidence is static only.
* Block ids and explicit blockstate properties are validated against the 26.4 jar; blocks placed
  without properties (banners, chest, skulls) rely on vanilla defaults, and block-entity behaviour
  (e.g. whether `copper_bulb[lit=true]` stays lit without power, whether furnaces stay unlit) is
  vanilla's to decide. Those blocks are decorative; the main light comes from lava, campfires,
  froglights, glowstone, shroomlight, sea lanterns, end rods and candles whose states are fixed.
* Fluid behaviour is reasoned, not simulated: water channels are flush source blocks surrounded at
  the same level by solid floor, and Forge lava is source blocks in a solid-floored pool/enclosed fall
  with rim, cheeks, lintel and pylons. A little natural lava spreading/falling at the front of the
  fall is expected and looks intentional; the hero warm-up is 240 frames so it settles before capture.
  No flammable blocks sit next to lava and no fire blocks (`fire`/`soul_fire`) are placed.
* Campfire smoke and soul-flame particles are stochastic client-side; PNGs and fps can differ
  slightly run-to-run from particle noise even though poses, times, weather and world edits are fixed.
* Item frames depend on 26.4 `block_pos` + legacy `Facing:2b` NBT (confirmed from class bytecode). If a
  future build changes that NBT, the frames simply drop as items and do not affect the camera paths or
  lighting; the file still runs.
* Time-of-day values are per shot (Atrium 6000/10000/6000/9000/12000; Forge 12100 for every shot) and
  are set through the scenario `time` field; `advance_time` is frozen by both the entrypoint baseline
  and the first commands, so the sky does not drift during the build.
* These files make no claims about renderer settings or pass/fail thresholds; they are self-contained
  scenes and camera scripts. A suite should choose the launch overrides.
