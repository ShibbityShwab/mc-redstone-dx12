# P-021c — Block-entity and first-person held-item proxies, capacity 32 → 64

Status: implemented in the Java/Rust/HLSL working tree on branch `redstone-render` (not run
live in a client; `rt_path_trace=1` stays opt-in and default-off). This document records the
extension of P-021b (`P-021b-TLAS-PROXIES.md`), the new kind codes, the shared capacity, the
tests that pin them and what the proxies still do not do.

## What changed

P-021b already turned every captured AABB into a main-TLAS instance of one shared unit-cube BLAS
(flat proxy hit attributes, traced by primary, shadow, GI, reflection and transmission rays).
The live capture only covered entities, dropped items and particles, with the particle queue
filling the whole 32-box budget (`particles=32 entities=0`). Block entities and the first-person
held item were absent, and a world with more than 32 relevant boxes could not represent them.

P-021c extends the **same** 16-float record format and TLAS path (no ABI signature change, no
new descriptor, no new root constant, no new SBT record):

| kind | source | Java capture bucket | flat tint | emission |
|---|---|---|---|---|
| 0 | entity | `ClientLevel.getEntities` (nearest-first, ≤24) | 0.72, 0.68, 0.62 | 0 |
| 1 | dropped item entity (`ItemEntity`) | same entity query | 0.80, 0.72, 0.46 | 0 |
| 2 | particle | `ParticleGroup` queue iteration, remaining slots | 0.92, 0.90, 0.84 | 0.10 |
| 3 | **block entity** (new) | loaded client chunks, nearest-first, ≤32 | block-state map colour × 0.8, neutral fallback | `lightEmission / 15` (0..1) |
| 4 | **first-person held item** (new) | non-empty main/off-hand stack, first person only, ≤2 | 0.80, 0.76, 0.68 | 0 |

Record layout is unchanged: word0 `(min.xyz, kind)`, word1 `(max.xyz, 0)`, word2
`(rgb, emission)`, word3 `(prevCentre.xyz, hasPrev)`.

### Capacity and selection

* Java `PathTraceEntityCapture.MAX_BOXES`: **32 → 64**; native `rtpso::ENTITY_BOX_CAPACITY`:
  **32 → 64**; RT `accel::ENTITY_PROXY_CAPACITY`: **32 → 64** (compile-time pinned equal to the
  native constant, and mirrored by the shader test). The box float stride stays 16.
* `state.rs` caps `dx12RtPathTraceSetEntityBoxes` at `ENTITY_BOX_CAPACITY * 16` = **1024 floats**
  (was 512) and 16 boxes is unchanged; the `t6` diagnostic buffer grows from
  `4 + 32*16 = 516` floats (2064 B) to `4 + 64*16 = 1028` floats (**4112 B**).
* The shader has no fixed-size proxy array to widen: it reads the six 112 B proxy face records
  through the dynamic hit-attribute instance table. The box index is the full `u32`
  `HitAttributeInstance.reserved1`; no bit-packed slot limit exists below 64.
* Java capture order and budgets: entities ≤24 → block entities ≤32 → held items ≤2 →
  particles fill the remaining slots. The three priority buckets total 58, so they always fit
  and at least **6 slots** remain for particles when every earlier bucket is full (more when
  entities/block entities are fewer or boxes are rejected).
* Entity and block-entity candidates are sorted **nearest-first** (squared distance from the
  camera; entity id / packed `BlockPos` tie-break), so a crowded scene keeps the closest
  proxies deterministically. Particles keep their existing group/queue order and fill whatever
  capacity is left.
* Both entity and block-entity loops still skip a box that contains the camera, and block
  entities use the same 48 XZ / 32 Y radius as the entity query. Invisible/spectator entities
  and removed/`getLevel() != level` block entities are skipped.

### Block-entity capture (MC 26.4 reality)

Minecraft 26.4 has **no** `BlockEntity.getRenderBoundingBox()` (javap over the client jar finds
no such symbol anywhere, and `BlockEntityRenderer` exposes only `shouldRender`/`getViewDistance`,
not a bounding box). The capture therefore does not call a nonexistent method:

* iterates loaded chunks overlapping the entity radius (`ClientLevel.hasChunk`, then
  `level.getChunk(cx, cz, ChunkStatus.FULL, false)` → `LevelChunk.getBlockEntities()` values);
* filters `null`, `isRemoved()`, wrong level, outside radius and camera-containing boxes;
* uses `blockEntityBounds(x, y, z)` = the 1×1×1 block cell inflated by **0.002 blocks** (2 mm).
  Double chests/beds that own block entities in both block cells are covered by both cells;
  renderers that extend beyond their block cell (e.g. only one half of a bed, long sign text,
  banner sway) are not modelled beyond the cell. This is a deliberate deterministic proxy,
  not an exact render-bounds function.
* flat tint = `BlockState.getMapColor(level, pos).col` (`0xRRGGBB`) channel × 0.8; zero/NONE
  falls back to neutral 0.72/0.68/0.62;
* emission = `BlockState.getLightEmission()` clamped to 0..15, divided by 15. The shader's
  existing ×4 proxy scale then reaches the same 4× ceiling as LabPBR emissive blocks; all
  proxy emission remains continuation-bounce-only.

### First-person held-item capture

Only when `mc.player` exists, the camera type is first person and the player is not a
spectator:

* a non-empty main-hand stack gets one kind-4 box; a non-empty off-hand stack gets a second;
* the box is a fixed-size world-axis AABB placed from the exact path-trace camera basis passed
  from `Dx12RtShadowDriver.tryPathTrace` (`right`, `up`, `forward`):
  centre = camera + forward × 0.72 + right × (±0.32) − up × 0.28, half extents
  0.14 × 0.18 × 0.14 (main hand right, off-hand left). The basis is normalised defensively and
  a degenerate/non-finite basis skips the proxy; the box never contains the camera.
* this is an **approximation of the first-person hand position**, not an item mesh, not the
  item's actual shape and not per-item coloured. Third-person cameras capture no held-item box.
  Switching items changes nothing until the stack becomes empty/non-empty.

### Shader shading

`rt_path_trace.hlsl` adds `RT_PATH_PROXY_KIND_BLOCK_ENTITY 3u` and
`RT_PATH_PROXY_KIND_HELD_ITEM 4u`, plus two flat-roughness defines:

* generic proxy / item: `RT_PATH_PROXY_ROUGHNESS` 0.62 (unchanged);
* block entity: `RT_PATH_PROXY_BLOCK_ENTITY_ROUGHNESS` 0.68;
* held item: `RT_PATH_PROXY_HELD_ITEM_ROUGHNESS` 0.55;
* particle: `RT_PATH_PROXY_PARTICLE_ROUGHNESS` 0.80 (unchanged);
* thin-box override (`thickness < 0.25`): `RT_PATH_PROXY_THIN_ROUGHNESS` 0.90 (unchanged).

`ResolveProxySurface` selects those values by kind. Every proxy still uses
`albedo = saturate(color)`, dielectric `f0 = 0.04`, `roughness` from the table and
`emission = albedo * emission * 4`; `ResolveHitSurface` still returns the flat proxy branch
before any atlas/LabPBR lookup. Kind 3/4 therefore behave exactly like the existing PRXY flat
opaque proxy for primary hits, RR guide/primary emission, NEE shadows, GI continuation, water
reflection and transmission. No textures, UVs or normals maps are introduced.

### Shader/CPU consistency

* `accel::ENTITY_PROXY_KIND_MAX` is now 4 (was 2); the parser clamps unknown kinds to 4 and
  keeps kinds 3/4 as distinct values. `from_record` still rejects short/non-finite/inverted/
  zero-extent boxes and clamps colour to [0,1] and emission to [0,64].
* The shader's `result.kind = (uint)max(rec.normal.w, 0.0)` reads the same kind value stored
  in `normal.w` of each proxy face record.
* The HLSL source test pins every kind define, both new roughness tokens and the exact
  capacity buffer formula, and checks there is no `[32]` proxy array.

## Evidence and expected runtime logs

Java (`latest.log`, `System.err`, every 300 capture ticks while path trace is on) now prints:

```
[rt-path-trace] entity proxies: entities=E blockEntities=B heldItems=H particles=P boxes=N cap=64
  (... capture budgets: entities<=24 blockEntities<=32 heldItems<=2 particles=remaining slots
  (at least 6), entity/block-entity candidates nearest-first; ... block-entity boxes=block-cell
  AABB+0.002 (MC 26.4 has no BlockEntity.getRenderBoundingBox), map-colour tint,
  block-light/15 emission; held-item boxes=first-person camera-basis AABB approximation for
  non-empty main/offhand stacks; ...)
```

Runtime expectations for the lead's verification (not yet observed live):

* looking at a chest/sign/bed/campfire cluster should show `blockEntities>0` and `boxes>B`
  with `boxes <= 64`; the counts are `entities/blockEntities/heldItems/particles` in capture
  order;
* first person with a non-empty hand should show `heldItems=1` (or 2 with an off-hand item);
  third person or empty hands should show `heldItems=0`;
* particles should no longer monopolise the upload when block entities/held items exist; they
  fill only the remaining slots (`particles <= 64 - entities - B - H`);
* Rust logs are unchanged in shape: `[rt-path-trace] TLAS entity proxy instances: proxies=N ...`
  and the shared cube-BLAS line; `proxyTris=12N` now includes kinds 3/4.
* FPS/TLAS rebuild cost and masks still need live measurement; this slice changes no GPU
  pipeline or root constant, only the box count/payload and the capture enumeration.

## Tests run for this slice (CPU only, no GPU/client launch)

* `cargo fmt --all` (in `renderer/`) — clean.
* `cargo test -p redstone-rt --lib --offline` — **220 passed, 0 failed, 1 ignored** (the ignored
  test is the existing DXC smoke test requiring a Gpu probe). New/updated:
  * `accel::tests::entity_proxy_capacity_and_kind_codes_cover_block_entities_and_held_items` —
    64 capacity, kind max 4, kinds 3/4 survive parsing, all 64 slots in order, 65th dropped.
  * `accel::tests::entity_proxy_records_parse_only_valid_boxes_and_clamp_the_payload` —
    updated to the raised cap (72 records → 63 valid after one dropped; last x = 63).
  * `accel::tests::entity_proxy_revision_rebuild_dirty_and_expiry_are_change_driven` etc.
    continue to exercise TLAS dirty/expiry semantics with the larger set.
  * `rtpso::tests::entity_box_upload_keys_track_revision_count_and_capacity` — 64 box key and
    4112-byte buffer formula pinned.
  * `path_trace::tests::proxy_kind_contract_covers_block_entities_and_held_items_within_capacity`
    — HLSL kind defines/roughness branches, CPU/native capacity equality, `t6` byte size, no
    fixed `[32]` proxy array, 32-bit box index.
  * Existing `path_trace::tests::tlas_proxy_cube_shader_tokens_pin_hit_attributes_and_flat_shading`
    still pins the PRXY tag, payload extraction and all four hit-family resolver sites.
* `cargo test -p redstone-shaders --offline` — 27 + 12 + 8 tests + 1 doctest passed; the build
  script compiled `rt_path_trace.hlsl` with DXC (`rt_path_trace.dxil`, 313820 bytes, DXC
  `1.10.2611.19`) without errors.
* `cargo test -p redstone-native --lib --offline` with `TEMP=TMP=<repo>/renderer/target/tmp-test`
  — **88 passed, 0 failed, 22 ignored** (GPU probes are `#[ignore]`d).
* Java (`JAVA_HOME` Temurin 25.0.5.1+2, `GRADLE_USER_HOME=<repo>/.gradle`,
  `TEMP=TMP=<repo>/renderer/target/tmp-test`):
  `gradlew.bat -p java-mod test build --offline --no-daemon --rerun-tasks` — BUILD SUCCESSFUL;
  `PathTraceEntityCaptureTest` 10 tests, 0 failures (all 24 suites: 152 tests, 0 failures).
  New Java tests:
  * `capacityConstantsKeepEveryProxyKindInsideSixtyFourSlots` — 64 slots, distinct kind codes
    0..4, budgets fit, ≥6 particle reserve, 64 contiguous writes and index 64 rejected.
  * `blockEntityBoundsAreInflatedBlockCellsAndUseTheEntityRadiusFilter` — inflated cell AABB,
    inclusive XZ/Y radius accept and horizontal/vertical rejections.
  * `blockEntityTintAndEmissionAreBoundedApproximations` — map-colour channel scaling, NONE
    fallback, light-emission/15 clamping.
  * `heldItemBoundsAreInFrontOfTheCameraAndNeverContainIt` — five orthonormal camera bases,
    extents, forward placement, off-hand mirror, defensive normalisation and degenerate basis
    rejection.
  * `allSixtyFourSlotsArePackedContiguouslyWithinCapacity` — replaced the 32-slot extended
    version (1024 floats).

## Remaining limitations / follow-ups

* Block entities use a conservative **block-cell** AABB, not a true per-renderer
  `getRenderBoundingBox` (does not exist in 26.4) and not the exact model silhouette; chests/
  signs/lanterns are not modelled as renderer meshes. `getMapColor` tint and `lightEmission`
  emission are coarse flat approximations. No block-entity texture/UV sampling.
* Held item is a camera-basis AABB approximation for non-empty hand stacks, not an item model;
  it is included as a main-TLAS opaque proxy, so it can cast a soft box shadow/reflection near
  the camera. Live visual/fps verification is required to confirm this is acceptable.
* Proxies increase main-TLAS instance count up to 64 (and rebuild the whole main TLAS when
  the captured set changes); per-frame rebuild cost is not measured in this slice.
* `renderer/docs/ABI.md`, `renderer/tools/abi/abi_manifest.json` and
  `renderer/tools/abi/data/java-signatures.txt` still carry the older "up to 32 / analytic"
  wording (ABI signature unchanged; those files were outside this slice's write scope).
  `renderer/crates/rt/src/hit_attributes.rs` has a comment listing only kinds 0..2 (out of
  scope for this slice; the code stores the full kind value).
* GPU probes in `renderer/crates/rt/tests/path_trace_gpu.rs` were compiled only (not run); the
  live client and benchmark are the lead's verification step.
