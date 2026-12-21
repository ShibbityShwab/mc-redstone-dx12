# Flight scenes — Crystalline Cavern and Vista Skyloop

Authoring notes for the two flight-scene showcases. **Authored only: nothing in this
change was launched, deployed, sampled, or GPU-tested, and the live client was not
touched.** All geometry and camera-safety claims below are static checks over the
generated command set, not screenshots.

| File | Role |
|---|---|
| [`05_crystalline_cavern.json`](05_crystalline_cavern.json) | 5-shot enclosed crystal palace / underwater-grotto hybrid |
| [`06_vista_skyloop.json`](06_vista_skyloop.json) | 4-shot sky-island avenue with three arches and two colossal hoops |
| [`build_flight_scenes.py`](build_flight_scenes.py) | Single source of truth for both JSON files and their invariant checks |
| [`notes-flight.md`](notes-flight.md) | This file |

Regenerate / validate without a client:

```powershell
python eval/scenarios/showcase/build_flight_scenes.py
python eval/scenarios/showcase/build_flight_scenes.py --check
```

The generator reads/writes only the two JSON files beside it. `--check` rewrites
nothing. Neither command touches the network, the game, the GPU, or the save.

## Schema and launch policy

Both files use only fields read by `Dx12BenchEntrypoint.loadPlan` /
`Dx12BenchEntrypoint.advanceMotionPerFrame`:
`pose`, `time`, `samples`, `warmup`, `settle: "built"`, `capture: true`, `commands`,
and (where moving) `motion` / `motionDuringCapture`. There is **no `profile` block**,
so launch overrides remain authoritative and a quality matrix can ablate renderer
features without the scene silently changing them.

Commands are plain strings (no leading slash), executed by the entrypoint through
`server.createCommandSourceStack().withPermission(PermissionSet.ALL_PERMISSIONS).withSuppressedOutput()`
on the integrated-server thread. `time` is applied by the entrypoint (`time set`);
every row also re-asserts gamerules and `weather clear` before its shot.

`settle: "built"` is deliberate: `stable` settle can warn/time out while flowing
water and campfire smoke keep counters moving, and the historic `built` contract is
what these scenes need. Camera motion advances only during warmup/sample/fps (and
during capture only when `motionDuringCapture: true`); the settle phase never moves.

## 05 — Crystalline Cavern

**Arena / bounds**

- Center `x=9400, z=6200`; floor block layer `y=180` (deck top `y=181`).
- Enclosed hall: `x=9377..9423`, `z=6177..6223`, walls `y=181..200`, stepped stained-glass
  dome `y=201..215` with a white oculus. Interior air is `x=9379..9421`, `z=6179..6221`.
- Built solids overall: `x=9377..9423`, `y=178..215`, `z=6177..6223` (pool bottom is `y=178`).
- **Own-volume clear envelope:** `x=9374..9426`, `y=178..221`, `z=6174..6226`
  (53 × 44 × 53 = **123,596 cells**), cleared by four `fill ... air` commands of
  **30,899** cells each. A 1–6 block air cushion surrounds the hall on every side.
- `forceload add 9374 6174 9426 6226` (~16 chunks).

**What is built**

- 5-tier **stepped stained-glass dome** in alternating cyan / light-blue / blue /
  white glass, built as non-overlapping rectangular rings (no hidden inner shell)
  with a solid blue cap and 5×5 white oculus.
- Four **quartz pillars** (`quartz_pillar[axis=y]`, 3×3, `y=181..197`) with
  prismarine capitals and sea-lantern soffits, plus two short prismarine pilasters
  under the southern aqueduct lip.
- A continuous **sea-lantern frieze** at `y=192` on all four inner wall faces.
- **Amethyst**: four geode spires flanking the pool (amethyst blocks + clusters;
  inner-facing large buds on the two north spires), clusters and a medium bud on
  the ice islets.
- **Ice islands**: three packed-ice / blue-ice islets in the pool (`y=180..181`).
- **Water**: a 17 × 23 sunken pool `x=9392..9408, z=6190..6212`, bottom `y=178`,
  water `y=179..180`. Its second layer is sealed sideways by a one-cell prismarine
  collar at `y=179` under the `y=180` floor. A southern prismarine aqueduct shelf
  (`y=195, z=6211..6221`) carries a shallow, walled water sheet with **upstand walls
  on both shelf edges**; the only exit is north over the `z=6211` lip and down into
  the pool. No `/fill` water is used for the fall itself; the 9-wide × 7-long source
  bed is 63 source cells.
- **Dripstone**: two hanging base+tip pairs inside the west tunnel; four hanging
  base+tip stalactites under the aqueduct lip, out of the falling sheet.
- **Glass skywalks**: light-blue north–south walkway (`x=9399..9401, y=184,
  z=6179..6221`) and cyan east–west arm (`x=9385..9421, y=184, z=6199..6201`).
  The east–west arm deliberately begins at `x=9385`, leaving the tunnel shell
  (`x<=9383`) and its mouth (`x=9384`) empty.
- **Dark west entry tunnel**: deepslate interior `x=9380..9383, y=181..186,
  z=6197..6201`, back wall at `x=9379`, 2-thick roof/walls at `y=187..188`.
- **Planting / light accents**: 4 sea-pickle clusters (`pickles=4, waterlogged=true`),
  4 waterlogged coral fans (tube / brain / fire / bubble), 2 two-tall kelp columns
  (kelp body below, age-25 head above), glow lichen with explicit attached faces, one
  hanging lantern on a 14-block `iron_chain`, and two stacked wall banners on each
  side of the south wall.

**Budget (first row = rebuild shot)**

| Item | Count |
|---|---|
| Row setup (`gamerule` ×4, `difficulty`, `weather`, `forceload`) | 7 |
| Air fills (4 clear + 1 pool carve) | 5 |
| Non-air fills | 62 |
| `setblock` commands | 46 |
| **First row commands** | **120** (hard cap, no spare) |
| Later rows | 7 each (gamerules + weather only) |
| Largest fill (air clear slice) | 30,899 cells (≤ 32,768) |
| Largest non-air fill (`dark_prismarine` floor) | 2,209 cells |
| Unique solid cells after rebuild | 18,581 |

**Shots**

| # | id | time | warmup | pose `[x,y,z,yaw,pitch]` | motion | What it exercises |
|---|---|---|---:|---|---|---|
| 1 | `cavern-hero-bridge` | 6000 | 600 | `[9400.5,185.0,6185.5,0.0,-10.0]` | none | Wide hero from the glass bridge: dome, pillars, frieze, pool, waterfall, ice, amethyst. |
| 2 | `cavern-reflection-low` | 6000 | 90 | `[9396.5,181.0,6186.5,-10.0,9.0]` | none | Low eye (1.62 above deck) over the pool for reflection/refraction and glass sorting. |
| 3 | `cavern-tunnel-exposure` | 6000 | 90 | `[9381.5,181.0,6199.5,-90.0,0.0]` | none | Inside the dark tunnel looking east (+X) into bright hall: exposure/HDR and dark-region noise. |
| 4 | `cavern-prism-glide` | 6000 | 30 | `[9400.5,185.0,6182.5,0.0,-4.0]` | `dz=0.03, dy=0.002, yaw=-0.05/frame`; `motionDuringCapture:false` | Forward glide along the glass causeway with slow yaw/height drift; static at capture. |
| 5 | `cavern-pan-moving-capture` | 6000 | 24 | `[9400.5,185.0,6200.5,165.0,-2.0]` | `yaw=+1.8°, pitch=+0.02°/frame`; `motionDuringCapture:true` | Continuous pan while the presented frame is dumped: FG guard, RR/NRC history, TAA ghosting. |

Warmup 600 on the first row is intentional: with `settle:"built"` the scene can be
declared settled before water has fallen all 15 blocks; the long warmup lets the
aqueduct reach the pool before the hero capture. Later rows inherit the already
flowing water from row 1.

**Camera safety (checked frame-by-frame, see generator)**

- All static eyes have ≥ 1.25 blocks clearance from every solid block (the checker's
  scan radius is 1.25 and reports 2.25 when nothing is inside it). The tunnel eye is
  2.5 blocks inside its mouth with 1.5 blocks to the rear wall.
- `cavern-prism-glide` is checked on every frame 0…1090. It stays at `x=9400.5`
  over the glass causeway, moves only to about `z=6215.2` (causeway ends at `z=6222`)
  at the 900-fps-frames + 120-capture-timeout extreme, and remains below the
  aqueduct shelf. Default-bench (matrix) nominal capture is near frame 118:
  `[9400.5, 185.24, 6186.04]`, yaw ≈ `-5.9°`; parallel nominal capture is frame 33:
  `[9400.5, 185.07, 6183.49]`, yaw ≈ `-1.65°`.
- `cavern-pan-moving-capture` is a fixed-point rotation at the centre of the glass
  cross, 4+ blocks from the nearest column and ~11 blocks below the lantern chain;
  it is checked for all 1085 frames. Default-bench matrix nominal capture is frame
  115 at yaw ≈ `+12°` (toward the pool/waterfall); parallel frame 30 is yaw ≈ `-141°`
  (toward the tunnel side). Every intermediate yaw is safe because the point is
  fixed and its clearance is independent of yaw.

## 06 — Vista Skyloop

**Arena / bounds**

- Centerline `x=10200`, `z=6200`; deck levels `y=179` (landing/sanctuary) and
  raised avenue `y=180` (top `y=181`).
- **Own-volume clear union** = exact construction envelope:
  - Main: `x=10168..10232`, `y=177..225`, `z=6112..6271` — **16 fills of 31,850**
    cells each (`z` chunks of 10).
  - Left wing: `x=10155..10167`, `y=174..202`, `z=6188..6216` — one 10,933-cell fill.
  - Right wing: `x=10233..10245`, `y=174..202`, `z=6188..6216` — one 10,933-cell fill.
  - Near-hoop lower slice: `x=10173..10227`, `y=166..176`, `z=6248..6249` — one
    1,210-cell fill (the rest of the hoop lies inside the main envelope).
  - Total cleared: **532,676 cells**, 19 air fills, 16+2+1 command grouping.
- Built solids overall: `x=10155..10245`, `y=171..225`, `z=6122..6268`.
- `forceload add 10152 6112 10247 6271` (60 chunks; under the 256-chunk limit).

**What is built**

- Three-section floating avenue: north landing (`x=10178..10222, z=6122..6158`),
  grand plaza (`x=10168..10232, z=6158..6242`), south sanctuary
  (`x=10178..10222, z=6242..6268`), with deepslate foundations, prismarine deck,
  stone-brick south deck and a raised prismarine avenue with quartz centre line.
- Two detached **wing islands** (`x=10155..10167` and `10233..10245`,
  `z=6190..6214`, top `y=178`), each carrying a hay-stack campfire beacon.
- **Three gate arches** at `z=6160..6163`, `6196..6199`, `6232..6235`: 3×4
  quartz-pillar piers from `y=180..204` (`x=10190..10192` and `10208..10210`),
  prismarine lintel `y=205..207` spanning `x=10190..10210`, stepped prismarine
  crown `y=208..210`, and a glowing sea-lantern cell in the lintel underside at
  `y=205`. Clear opening is `x=10193..10207` (15 wide), `y=181..204`.
- **Wall banners**: four per arch (two stacked banners on each pier's north face,
  `y=194` and `196`), colored cyan/light-blue, light-blue/blue, blue/white.
- **Lantern rows**: 4 rows of floor-supported lanterns at `x=10183` and `x=10217`:
  north landing `z=6128..6154` (27 each) and south sanctuary `z=6244..6264`
  (21 each). They sit at `y=180` directly on the prismarine deck top (`y=179`).
- **Smoke beacons**: six hay stacks topped by lit campfires — four on the plaza at
  `(10187,6146)`, `(10213,6146)`, `(10187,6218)`, `(10213,6218)` and two on the
  wings at `(10161,6202)`, `(10239,6202)`. Campfire sits **on** hay (hay below
  campfire is the vanilla tall-smoke mechanic).
- **Water**: two symmetric 5-wide × 17-long spillway channels at
  `x=10170..10174` / `x=10226..10230`, `z=6170..6186`, `y=180`, each with
  prismarine walls on both z sides (extending down to `y=179` so runoff cannot run
  along the island edge) and an inner side wall on the avenue side. The only open
  side is the outer island edge; water steps over it and falls into open sky. No
  water fill is larger than 85 source cells.
- **Colossal hoops**: two axis-aligned stepped-octagon rings in the X/Y plane:
  - near `z=6248..6249`: prismarine, centre `(10200,198)`, outer radius 27,
    corner cut 12, tube 2, 3 stair steps per corner (16 fills), two sea-lantern
    cells on its north crown face at `(10200,224..225,6248)`;
  - far `z=6260..6261`: quartz, centre `(10200,198)`, radius 21, cut 9, tube 2,
    2 steps per corner (12 fills).
  The near hoop's lower arc dips below the island (`y=171..176`); the far hoop's
  bottom beam is embedded in the south sanctuary deck and its upper arc rises
  through the deck edge. Both are centered on the camera axis.

**Budget (first row = rebuild shot)**

| Item | Count |
|---|---|
| Row setup (gamerules ×4, `difficulty`, `weather`, `forceload`) | 7 |
| Air fills (16 + 2 + 1) | 19 |
| Non-air fills | 70 |
| `setblock` commands | 23 |
| **First row commands** | **119** (cap 120; 1 spare) |
| Later rows | 7 each (gamerules + weather only) |
| Largest fill (air clear slice) | 31,850 cells (≤ 32,768) |
| Largest non-air fill (grand-plaza foundation) | 11,050 cells |
| Unique solid cells after rebuild | 34,888 |

**Shots**

| # | id | time | warmup | pose `[x,y,z,yaw,pitch]` | motion | What it exercises |
|---|---|---|---:|---|---|---|
| 1 | `vista-avenue-glide` | 6000 | 90 | `[10200.5,186.0,6128.5,0.0,-3.0]` | `dz=0.055, dy=0.012, yaw=+0.02/frame`; `motionDuringCapture:false` | High-altitude +Z glide toward the hero arch: LOD, horizon/sky, arch AO, parallax history. |
| 2 | `vista-colossal-rings-static` | 6000 | 90 | `[10200.5,195.0,6137.5,0.0,-4.0]` | none | Static telescope through all three arches to both hoops: LOD, sky holes, AO, far silhouette. |
| 3 | `vista-moving-pan-fg` | 9000 | 24 | `[10200.5,192.0,6150.5,180.0,-2.0]` | `yaw=+1.6°, pitch=+0.01°/frame`; `motionDuringCapture:true` | Golden-hour full yaw pan at a fixed point in front of the hero arch: FG guard, RR/NRC reset, TAA ghosting, sky exposure sweeps. |
| 4 | `vista-wing-waterfall` | 12000 | 90 | `[10188.5,185.0,6176.5,55.0,14.0]` | none | Oblique frame on the west spillway, wing island, brazier smoke and open sky: water mask/refraction, sky hole under a floating island, particle edges. |

**Camera safety (checked frame-by-frame)**

- Every eye stays inside the cleared/built union and ≥ 1.25 blocks from all solids.
- `vista-avenue-glide`: fixed `x=10200.5`, nominal parallel capture at frame 93
  (`z≈6133.61, y≈187.12, yaw≈1.86°`), nominal default-bench matrix capture at frame
  178 (`z≈6138.29, y≈188.14, yaw≈3.56°`). Checked on every frame 0…1150; at the
  900-fps-frames + 120-capture-timeout extreme it is only at `z≈6191.8`, still
  4.2 blocks north of the second arch, with eye ≈ `y=201.4`, 3.6 blocks below the
  `y=205` lintel. It passes through the hero arch opening at `x≈10200.5`, which is
  7.5 blocks clear of each pier and 2+ blocks below the lintel.
- `vista-moving-pan-fg`: fixed-point rotation at `(10200.5, 6150.5)`, 7.5 blocks
  north of the hero arch's pier plane and clear of all other geometry; checked on
  every frame 0…1084. Matrix nominal frame 115 is yaw ≈ `+4°` (down the avenue
  through the hero arch to the hoops); parallel frame 30 is yaw ≈ `-132°` (toward
  the open north-east sky/wings). Because it only rotates, all yaw values are safe.

## Per-shot target issues

| Shot | Primary target issues |
|---|---|
| `cavern-hero-bridge` | LabPBR coloured F0/emissive (stained glass, amethyst, sea lantern, prismarine); glass sort order across five dome tiers; water mask/refraction in the pool; path-trace noise on caustics/glass and sky through the dome; HDR highlight balance (lanterns vs dark floor). |
| `cavern-reflection-low` | Water mask/refraction at grazing incidence; mirror reflection stability/ragged edges at the waterline; glass sorting where the skywalk overlaps the pool; path-trace noise in coherent reflections; TAA subtle crawl on bright reflections. |
| `cavern-tunnel-exposure` | HDR exposure / auto-exposure handoff from near-black tunnel to bright crystal hall; dark-noise growth vs clipped highlights; RT GI/shadows through the tunnel mouth; guard behaviour at the high-contrast opening edge. |
| `cavern-prism-glide` | TAA/FG ghosting under forward parallax; RR/NRC history during translation; glass sort order changes as the dome/causeway move; specular/highlight stability on the chain lantern and frieze. |
| `cavern-pan-moving-capture` | FG interpolation guard/mask during a continuous pan (capture phase motion, not just post-motion stop); RR reset/disocclusion on passing pillars; NRC history lag; TAA ghost trails on lanterns and stained glass; rendered-vs-presented capture caveat. |
| `vista-avenue-glide` | LOD handoff on arches/hoops as distance closes; horizon/sky holes around the floating island; AO under lintels and in arch recesses; FG/RR history under +Z translation plus slight climb/yaw; HDR sky-to-shadow balance. |
| `vista-colossal-rings-static` | LOD/seams on the two receding hoops; sky holes/pixel cracks against clouds/horizon; AO in deep arch soffits; LabPBR emissive on sea-lantern accents; waterfall water-mask/refraction at distance. |
| `vista-moving-pan-fg` | FG guard leakage at pier silhouettes during 1.6°/frame yaw; RR history reset on sky/pillar disocclusion; NRC temporal lag; TAA ghosting on high-contrast sky/lantern edges; exposure/HDR adaptation as the sun side sweeps through frame. |
| `vista-wing-waterfall` | Water mask/refraction and ragged sheet edges on the spillway; sky holes beneath the detached wing; LOD transitions on the wing/island; AO under the wing; campfire smoke particle edges and emissive lanterns; HDR on bright sky. |

## Determinism / water / timing caveats

1. **Authored, not run.** No client, save, GPU, or in-world command execution was
   used. Syntax is checked structurally, block IDs/properties were matched against
   the locally extracted 26.4 blockstate data, and survival-critical state defaults
   were read from the 26.4 block sources. That is not the same as observing every
   command succeed in game.
2. **Rebuild lives on row 1.** Row 1 clears and rebuilds; later rows only re-assert
   gamerules + weather. A whole-file run is deterministic from an unknown prior
   state over the cleared union. Running only a later row in isolation assumes row 1
   already ran in this session/world. Re-running the file rebuilds cleanly.
3. **Water is contained by geometry, as far as block updates go.** Cavern: pool has
   a solid `y=180` floor rim and a `y=179` prismarine collar; aqueduct has walled
   sides and upstands, so the only exit is the north lip into the pool. Vista:
   channels have both z-walls and an inner-wall, with the outer side open to the
   sky; runoff falls down the island's outer face, so it leaves the built volume
   only vertically (no pool/ground beneath it). The vista fall has no receiving
   pool; it is an open-sky waterfall by design.
4. **Water formation is frame/tick dependent.** Water fluid ticks are scheduled by
   the game at 20 TPS, while `warmup` counts rendered frames. Row 1 of the cavern
   uses `warmup: 600` so the 15-block aqueduct fall reaches the pool at the default
   120 fps bench cap. At much higher frame rates it may still be descending in the
   very first capture; later rows start from already-flowing water. Vista row 1
   uses `warmup: 90` for the same reason (first spill visible before capture).
5. **Particles are not deterministic.** Campfire smoke (and any ambient water
   particles) are vanilla random per-frame effects. Geometry, lighting, time and
   weather are fixed, but PNG pixel parity across runs is not guaranteed around the
   smoke beacons. `randomTickSpeed 0` stops kelp growth/random block ticks; it does
   not stop fluid ticks or campfire smoke.
6. **Moving-capture pose depends on mode.** `cavern-pan-moving-capture` and
   `vista-moving-pan-fg` rotate during both warmup and capture. With bench defaults
   (samples=1, stride 14, 75 fps frames) matrix capture lands near yaw `+12°` /
   `+4°` respectively; parallel capture lands near `-141°` / `-132°`. Other
   `-FpsFrames` values shift those angles continuously; the camera never translates
   in these rows, so every angle is safe and still shows the scene.
   `cavern-prism-glide` and `vista-avenue-glide` keep `motionDuringCapture:false`;
   their static capture positions likewise differ by a few blocks between
   matrix and parallel (see nominal poses above).
7. **No in-scene `profile`.** Feature coverage (FG on/off, RR, NRC, path trace,
   LOD, HDR) is controlled by the evaluation job's overrides, not baked here.
   Sea-lantern emissive/LabPBR response therefore depends on the asset pack and
   launch config in the GPU lane.
8. **World side effects.** `doDaylightCycle`, `doWeatherCycle`, `doMobSpawning`,
   `randomTickSpeed`, `difficulty`, `weather`, and the forceload region persist
   after the rows (this is how the existing lab scenarios operate). Use a dedicated
   benchmark world/copy and restore gamerules/forceload afterwards. The two arenas
   are 800 blocks apart from each other and far from the existing benchmark poses.
9. **Scope omissions.** No item frames (they would need entity/NBT commands that
   are more version-sensitive than block states), no conduit (optional in the brief
   and easy to get subtly inactive), and no `tinted_glass`/glass-pane railings (not
   needed). Banners are wall banners mounted on existing solid walls/pillars.
10. **Budget headroom.** Cavern row 1 is exactly 120 commands (7 setup + 113
    build/clear), Vista row 1 is 119. Any addition requires removing another
    command. The largest fill is **31,850** blocks versus the 32,768 limit.

## Verification actually run (authoring lane only)

- `python eval/scenarios/showcase/build_flight_scenes.py` → exit 0; writes both JSON
  files and prints invariant reports.
- Structural checks in the generator: every build block is covered by a
  `fill ... air` cleared cell; every row ≤ 120 commands; every fill ≤ 32,768; JSON
  round-trip via `--check`; slash-free command strings; one `motionDuringCapture`
  row per scene and only rotation-only motion for those rows.
- Camera checks: all static eyes and all motion frames through
  `warmup + 1 + 10 + 900 + 120 + 40` are tested against the final solid occupancy;
  every shot reports the checker's 2.25 sentinel, meaning nothing is inside the
  1.25-block scan radius on any checked frame.
- Block/state checks: all 40 unique block specifications have a matching 26.4
  blockstate JSON; state keys not encoded in blockstate variants (wall-banner
  `facing`, coral-fan `waterlogged`, kelp `age`) were confirmed in the extracted
  26.4 block sources; glow lichen explicitly names its attached face because its
  default state has all faces false.
- No runtime, screenshot, FPS, log, water-mask, denoiser, or GPU evidence exists
  for this change; that remains for the client/GPU owner once the live client is
  free.
