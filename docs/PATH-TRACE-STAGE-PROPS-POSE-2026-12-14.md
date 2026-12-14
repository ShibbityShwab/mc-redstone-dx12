# `stage-props` populated entity/particle validation pose (opt-in showroom addendum)

Status: **new dedicated manifest, not part of the 27-row ultimate suite**; no client capture was run
by this worktree. Path trace remains opt-in/output-only (`rt_path_trace=1` row profile); default
shipped config unchanged. C8 remains reverted/unverified; NRC/per-signal HDR gaps unchanged.

## What was added

- `bench/showroom/showroom-1440p-stage-props.json` — a dedicated showroom manifest cloned from the
  verified ultimate manifest with exactly one pose, `stage-props`, and the same `allon` launch
  (six rows: `on`, `on-b`, `rr-off`, `nrc-off`, `pt-off`, `rt-off`). The main
  `showroom-1440p-ultimate.json` and its `stage`/`courtyard`/`waterline` poses are untouched, so the
  full ultimate suite remains 27 rows.
- `stage-props` starts from the exact `stage` setup commands (floor, water, glass, wool walls,
  pillar, forceload, `kill @e[type=!minecraft:player,distance=..128]`, then freeze ticks from the
  showroom defaults) and appends deterministic setup after the stage's `kill`:
  - `summon minecraft:armor_stand 2799.5 100.0 2802.0 {NoGravity:1b,ShowArms:1b,Invulnerable:1b,Tags:["rt_stage_props"]}`
  - `summon minecraft:armor_stand 2801.2 100.0 2803.5 {NoGravity:1b,ShowArms:1b,Invulnerable:1b,Tags:["rt_stage_props"]}`
  - `summon minecraft:item 2799.0 100.5 2801.2 {Item:{id:"minecraft:gold_ingot",count:1},NoGravity:1b,Age:-32768,PickupDelay:32767,Tags:["rt_stage_props"]}`
  - `summon minecraft:item 2800.3 100.5 2802.7 {Item:{id:"minecraft:diamond",count:1},NoGravity:1b,Age:-32768,PickupDelay:32767,Tags:["rt_stage_props"]}`
  - `particle minecraft:flame 2799.5 101.5 2802.0 0.3 0.3 0.3 0.0 24`
  - `particle minecraft:glow 2801.2 101.4 2803.5 0.3 0.3 0.3 0.0 24`
- These are row-level `commands` from the manifest, executed by `Dx12BenchEntrypoint` after the
  pose is applied (see `Dx12BenchEntrypoint.java` row apply around lines 698–705; showroom
  `build_launch_rows` copies pose commands and appends `tick freeze`). The stage `kill` runs before
  the summons in the same row command list, so each row starts with fresh props.
- `PathTraceEntityCapture.update` now honours `DX12_PT_PROXIES=0` as a **proxy-off control**:
  it logs `[rt-path-trace] entity proxies disabled by DX12_PT_PROXIES=0 (proxy-off control)` and
  uploads zero boxes. Default (env unset) remains normal proxy capture.

## Exact lead commands

Run from the worktree after building/deploying this tree:

```powershell
cd C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\mc-redstone-dx12-swarm\res-pathtrace

# A/B: on vs pt-off (all six ultimate states, 6 rows)
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-stage-props.json `
  --run-id showroom-1440p-stage-props `
  --instance-id DX12-26.4-factory --pid-scoped

python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-stage-props

# Proxy-off control: same manifest/scene, only entity/particle proxy upload disabled.
# Run in a fresh process/launch (clear the variable afterwards):
$env:DX12_PT_PROXIES = "0"
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-stage-props.json `
  --run-id showroom-1440p-stage-props-proxies-off `
  --instance-id DX12-26.4-factory --pid-scoped
Remove-Item Env:DX12_PT_PROXIES

python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-stage-props-proxies-off
```

`showroom.py plan --manifest bench\showroom\showroom-1440p-stage-props.json --launches allon
--poses stage-props` exits 0 with 6 rows and prints the exact bench command.

## Expected evidence / checks

- `latest.log` contains the row command application incl. summons/particles, and no
  `commands rejected` warning in report/diag. If the item NBT `count` field differs on this
  Minecraft build, the command warning will name it; the armor stands alone still prove non-empty
  `entities>0`. The particle command is separate from the summons and can be adjusted without
  touching the item commands.
- `latest.log` (Java `PathTraceEntityCapture`) logs periodically for the `on` rows:
  `[rt-path-trace] entity proxies: entities=2+ particles=... boxes=...` (expected at least the two
  armor stands and two dropped items; particles may be counted depending on freeze/render state).
  The `pt-off` rows in the same launch never call the path-trace hook, so zero proxy uploads/logs
  there are expected.
- Proxy-off control logs `[rt-path-trace] entity proxies disabled by DX12_PT_PROXIES=0 (proxy-off
  control)` and must have no `entity proxies: ... boxes>0` lines.
- Compare `stage-props/on` vs `stage-props/pt-off`: both should be bright/complete; the on row
  should show proxy-based path-trace modulation around the armor stands/items/particles while the
  hybrid scene carrier supplies their actual textures. Proxy-off control isolates whether any
  visible difference is attributable to the t6 analytic AABB proxies.
- Watch validation/DRED and fps for the extra primary-ray box loop and the added entity geometry.
  This validates alignment/occlusion of scoped AABB proxies only; it is not skinned/mesh-accurate
  entity geometry, not first-person held items, and not evidence for NRC retraining/per-signal HDR.
