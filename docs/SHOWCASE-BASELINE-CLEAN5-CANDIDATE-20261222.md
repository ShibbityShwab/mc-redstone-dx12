# Clean5 showcase baseline candidate under corrected cloudStatus pin (2026-12-22)

Status: **candidate prepared and self-validated; not promoted.** Original v1 baseline and
gate defaults untouched pending owner approval.

Candidate directory: `docs/evidence/showcase-baseline-clean5-20261222-candidate/`

## Capture

- Fresh reset FrozenAB2 template (hash verified), no resource pack (`resourcePacks:[]`),
  cloud-pinned all-on 2560×1440, final hardened main (jar `58698790…`, DLL `02877688…`).
- Harness now pins the real MC 26.4 **`cloudStatus:"false"`** (plus legacy keys) and restores
  options afterwards (`docs/CLOUD-OPTION-PIN-FIX-20261222.md`). `clean5-20261223-*` was
  captured under this corrected pin.
- **29/29 captures OK, 29/29 warnings[]**; Foundry/Vista banners colored; log proxies
  `blockEntities=0`, particles proxied. No blue/beige cloud slabs in sky.
- One-pass fps scene means: Atrium43.8, Forge45.0, Horde53.8, Foundry59.5, Cavern56.6,
  Vista63.5 (serial matrix; not a baseline performance claim).
- Versus prior `clean4`: MAE mean6.01/min0.40/max26.02 (moving timing dominates); static
  heroes Atrium0.57, Forge1.04, Horde0.58, Foundry0.87, Cavern0.84, Vista static0.78/0.75.

## Contents / validation

- Six `showcase-perf-<scene>.jsonl` rows from clean5 renamed to gate baseline layout.
- Six hero PNGs under original baseline names.
- Image envelope **14,694 B**, 29 shots 2560×1440.
- Gate self-check `--tag-prefix clean5-20261223 --image-health` → exit0 **PASS**,
  expected/checked/unique **29/29/29**, **245 checks, 0 failures**.

## Supersession / promotion

- Supersedes `showcase-baseline-proxyfix-20261222-candidate` (clean4, captured before the
  cloudStatus pin defect was fixed) and `showcase-baseline-clean-20261222-candidate`
  (black-banner frames). Earlier directories remain historical evidence.
- If approved, promote this candidate's rows/hero PNGs/envelope and confirm with a fresh
  reset + cloud-pinned pass. Keep exact-pixel gating static-only; moving shots tolerance-only.
- Proxy policy remains `8f7c1be`: block-entity kind-3 proxies opt-in default off
  (`DX12_PT_BLOCK_ENTITY_PROXIES=1` rollback). Native shadow self-hit fix remains preferable
  long-term to restore block-entity proxies without banner blackening.
