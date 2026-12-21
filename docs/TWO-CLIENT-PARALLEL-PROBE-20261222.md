# Two-client parallel capture probe — still corrupt with FG on/off (2026-12-22)

Status (updated round 42): **capture corruption fixed; stability not fully clean.** 45-frame presented-frame settle
fixed blurred/icon garbage; `scripts/bench.ps1` now rebuilds each slot fresh from the
primary and waits for the prior slot javaw to exit before replacing it, fixing stale or
intermittent wrong palettes. Hardened full pass `q-settle6`: **58/58 captures OK, all
warnings[], max slot luma gap1.54, mean slot MAE4.07**, Vista wing159.84/159.72 MAE0.99.
Parallel lane remains quality-only (no fps claims); serial matrix remains trusted fps lane.
Earlier sections record pre-fix evidence and the round37 correction. Round42 second
hardened full pass `q-settle7`: 58 captures OK but5 Horde settle timeout warnings and
Cavern i2 darker reflection/tunnel divergence (max luma gap7.84, mean MAE5.74), while
Vista wing stayed clean; intermittent TLAS/history behavior remains, so parallel stays
diagnostic-only.

Evidence: `docs/evidence/two-client-probe-20261222/` (focused FG-on Forge/Vista JSONLs,
full FG-off 12 JSONLs, five visually inspected corrupt PNGs, per-shot stats, summary).

## FG-on focused probe (Forge + Vista, two parallel clients, 640×360)

- Forge: 5/5 both slots capture OK/warnings[], slot-consistent (hero MAE0.71, pool1.71,
  pan9.30, crane6.33, anvil2.48).
- **Vista `vista-moving-pan-fg`: both slots corrupt** although `capture.ok=true`,
  `warnings=[]`:
  - i1 luma43.1/p9996.2 — blurred red/purple texture with tiny icon top-left;
  - i2 luma197.7/p99206.6 — mostly sky/roof, wrong frame;
  - slot MAE153.38, p99diff249.
  - Other three Vista shots were consistent (MAE0.86–5.19).

## FG-off probes

- Focused Vista-only rerun with `amd_fg=0`: appeared clean (both slots, 4/4, MAE0.69–4.03,
  including moving-pan2.34). This was a single lucky/clean pass.
- **Full six-scene suite with `amd_fg=0`:** 58 rows (29×2), all `capture.ok=true`,
  all `warnings=[]`, 640×360 — but **visually confirmed corrupt frames remain**:
  - Horde `crimson-balcony-dolly` i2: luma31.69 vs i1 124.30, MAE98.94 — garbled/fragmented
    geometry with hotbar visible.
  - Vista `vista-moving-pan-fg` i1: luma109.28 vs i2 196.39, MAE98.26 — blurred grey/orange
    blocks with tiny icon/hotbar.
  - Cavern `cavern-pan-moving-capture` i2: luma140.53 vs i1 80.74, MAE73.61 — stretched
    icon/missing-texture-looking orange frame.
  - Other large slot differences (possible motion-timing confound, visually suspect):
    Foundry lamp-flyover MAE29.15 (luma103.37 vs110.03, p99diff216), Vista wing-waterfall15.30,
    Atrium reflection/apse14.53/14.16, Forge crane15.91, Cavern reflection14.58.

## Findings

- Corruption is **not specific to AMD Frame Generation**: it persists with `amd_fg=0`.
- Deterministic jar packaging and cloud-pinned harness did not remove it.
- `capture.ok=true` and empty warnings do not detect these corrupt frames; numeric slot
  agreement varies from ~0.7 MAE on clean shots to 70–150 MAE on corrupt pairs.
- The tiny-icon/blurred/duplicated-HUD appearance points at the parallel capture/present
  path reading a wrong/stale/intermediate presented surface or shared capture state when two
  clients render concurrently; narrowing this requires inspecting the parallel capture/
  swapchain-dump path (e.g. whether slot 1/2 share a staged surface or capture lock lifetime).
- Until fixed, use serial matrix/quality captures for visual acceptance; keep parallel suite
  diagnostic-only. Do not lower quality gates to accept these frames.

## Round 35 follow-up — `hud_native=0` probe

Parallel two-client Vista quality job with `hud_native=0` (native HUD callback disabled,
vanilla HUD), `amd_fg=1`: 8 rows capture OK, warnings[]. Static frames looked valid, but
`vista-moving-pan-fg` remained **corrupt in both slots**: i1 blurred icon/image-like frame
(luma151.0), i2 blurred cyan slabs with icon-like overlay (luma150.5), MAE67.28. Disabling
the native HUD does not fix parallel capture corruption. Evidence:
`q-nohud-vista-i{1,2}.jsonl`, `q-nohud-vista-i{1,2}-moving-pan-corrupt.png`, updated summary.
Parallel lane remains diagnostic-only; serial captures trusted.

## Round 36 fix — 45-frame presented-frame settle window

Root cause: parallel slots skipped the serial FPS phase and captured on the very first
post-warm-up frame, reading a not-yet-settled presented swapchain. `Dx12BenchEntrypoint`
now sets `captureStartFrame = frames + 45` for parallel slots and `tickCapture` waits until
that frame before starting capture. Java build **198 tests**; final jar `58698790…`.

- Focused Vista (intermediate jar): 8 rows warnings[]; moving pan191.3/189.7 MAE13.62, both
  valid scene frames; static rings MAE0.74.
- **Full six-scene two-client quality** (`q-settle-20261223-*`): **58/58 rows capture OK,
  all warnings[]**; max slot luma gap6.24; moving-shot differences are pan/frame timing.
  Visually inspected worst pairs (Foundry lamp-flyover, Cavern pan) both valid frames.
- Focused Vista with final jar `58698790…`: 8 rows warnings[]; avenue178.0/178.2 MAE6.24,
  rings184.2/184.4 MAE0.99, moving pan190.0/190.6 MAE5.69, wing159.8/159.7 MAE1.06.

Evidence `q-settle-*` JSONLs/PNGs/stats under `docs/evidence/two-client-probe-20261222/`.

## Round 37 correction — stale slot + residual

Round36's "all58 valid" inspection missed wrong block palettes in slot2. An old p2 copy
kept stale instance-side state; fresh rebuild from primary in `New-InstanceCopy` fixes it
(`q-freshp2b` focused Vista: wing160.4/160.4 MAE0.86). Full fresh-rebuild `q-settle5`:
58 captures OK, 57/58 warnings[], mean slot MAE4.74; Atrium/Forge/Horde/Foundry/Cavern
heroes MAE0.84–1.36 and Vista rings0.83. Residual: Vista wing i2 purple palette in that
full run (159.91/136.30 MAE16.38) despite matching when focused; likely animated/world-state
timing, not fully isolated. Evidence `q-settle5-*`, `q-freshp2b-*`, updated summary.

## Round 39 validation — clean full pass

Exit-wait hardening (`f34eb0f`) followed by full `q-settle6`: 58/58 captures OK, all58
warnings[], max slot luma gap1.54, mean slot MAE4.07; max MAE21.72 on Cavern moving pan
(both valid same-scene frames visually checked, slight timing); Vista wing159.84/159.72
MAE0.99 and moving pan191.01/191.47 MAE1.53. q-settle5 palette divergence did not reproduce.
Evidence `q-settle6-*` JSONLs/stats/PNGs and updated summary.
