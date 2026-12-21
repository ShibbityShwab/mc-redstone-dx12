# Two-client parallel capture probe — still corrupt with FG on/off (2026-12-22)

Status: **defect reproduced on current deterministic deploy/cloud-pinned build; not fixed.**
Parallel two-client capture remains diagnostic-only; serial matrix captures remain trusted.
This round added probe evidence/docs only; `eval/suites/showcase-quality.json` was not
modified or promoted.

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
