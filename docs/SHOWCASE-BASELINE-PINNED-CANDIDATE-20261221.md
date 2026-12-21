# Cloud-pinned showcase baseline refresh candidate (2026-12-21)

Status: **candidate evidence prepared and gate-validated; not promoted.** The original v1
baseline and `eval/showcase_gate.py` defaults are unchanged, pending owner approval to
refresh the baseline.

Candidate directory: `docs/evidence/showcase-baseline-pinned-20261221-candidate/`

## Contents

- `showcase-perf-{atrium,forge,horde,foundry,cavern,vista}.jsonl` — the 29 cloud-pinned
  current-build captures (`pinned-20261221-*`), renamed to the gate's baseline row layout.
- Six hero PNGs copied under the original baseline hero filenames
  (`01_lumen_atrium-hero.png` … `06_vista_skyloop-hero.png`) for reference/contact review.
- `showcase-baseline-image-envelope.json` — generated with the gate's own maintenance mode:
  `python eval/showcase_gate.py --baseline <candidate> --rows baseline --current bench
  --write-image-envelope <candidate>/showcase-baseline-image-envelope.json`.
  Result: **29 shots, 2560×1440**, 14,705 bytes; same envelope schema
  `redstone.showcase.image-envelope/1`.

## Gate validation

`python eval/showcase_gate.py --baseline docs/evidence/showcase-baseline-pinned-20261221-candidate
--current bench --rows perf --tag-prefix pinned-20261221 --image-health --json`

- exit **0**, verdict **pass**, `ok=true`; zero failures.
- expected shots **29** (5/5/5/5/5/4), checked shots **29**, unique rows **29**,
  **245 checks evaluated**, 0 failures; image-health decoding enabled (stdlib PNG decoder).
- This is a self-consistency check of candidate baseline rows/envelope against the same
  pinned pass; it proves the candidate is well-formed and usable by the deterministic gate.
  A fresh pinned capture should be compared against it before any promotion.

## Why refresh is proposed

- The pinned candidate is cloud-pinned (baseline determinism fix), uses the current build and
  includes the intentional Foundry hero v2 framing. The v1 baseline predates those changes
  and its Atrium shots 0/2/3/4 were shown to be stale/non-reproducible relative to current
  pinned runs; v1 Forge/Horde/Cavern/Vista otherwise matched the pinned pass closely.
- Original `docs/evidence/showcase-baseline-20261221/` evidence and gate defaults remain
  intact and authoritative until the owner approves promotion.

## If approved

1. Replace the committed baseline rows/envelope/hero images with this candidate (or point
   the gate default at it) and record the build/jar hashes plus cloud-pin harness version.
2. Run a fresh cloud-pinned 29-shot pass and confirm gate PASS against the promoted
   baseline, including image-health.
3. Keep exact-pixel gates on static shots only; moving shots remain tolerance-only
   (pose/crowd timing nondeterminism), as established by the Atrium repeat review.
