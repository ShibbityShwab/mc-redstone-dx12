# Clean-template showcase baseline refresh candidate (2026-12-22)

Status: **candidate prepared and self-validated; not promoted.** Original v1 baseline,
`eval/showcase_gate.py` defaults, and the round-18 drifted-world candidate are unchanged;
owner approval is required to promote this clean-template candidate.

**Superseded (round 32):** this candidate's no-pack frames include black-banner Foundry/Vista
states; use `docs/SHOWCASE-BASELINE-PROXYFIX-CANDIDATE-20261222.md` and
`docs/evidence/showcase-baseline-proxyfix-20261222-candidate/` (clean4, proxy opt-in fix,
29/29 warnings[], banners colored, gate PASS) instead. This directory remains historical
evidence of the banner defect.

Candidate directory: `docs/evidence/showcase-baseline-clean-20261222-candidate/`

## World reset

The factory benchmark save drifted across repeated scene builds: Horde hero showed extra
beige cloud/terrain slabs and Foundry hero showed horizon hills even with **no pack loaded**.
Round 26 reset the factory benchmark save from the hash-verified template:

```powershell
python factory/cli.py world install --json
```

Result: `FrozenAB2` installed from `bench-template/FrozenAB2`, treeSha256
`eafb3de89ac86778ed85ce01d63ea318cf35146dfb082eccf2868808f58a43a9`, 36 files, 9,484,368 B.
Only the factory instance's benchmark save was replaced; the user's save was not touched.

## Clean no-pack control (`cleanctrl-20261222-*`)

- Cloud-pinned all-on 2560×1440, `resourcePacks:[]`, default emission1.0.
- **29/29 captures OK, 29/29 `warnings=[]`.**
- Visual: Horde hero pure sky with no slabs; Foundry hero pure sky with no horizon hills.
- Old `pinned-20261221` vs clean reset: MAE mean6.15 / max25.89; static shots mostly close
  (Atrium0.76/0.95/0.69/2.71, Horde hero0.58, Vista static0.57/0.54, Cavern0.69/0.90/0.62),
  moving/animated shots dominated by timing (Foundry flyover25.89, Cavern pan22.99).
- Drifted `r20ctrl-20261222` vs clean reset: MAE mean5.48 / max26.46; Horde hero3.57 (drift
  slabs), Vista static1.02/0.79, dark<8 mean .2689 vs clean .3888 — showing the drift.
- This clean control supersedes both the stale pinned pass and the drifted r20 control for
  pack comparisons and baseline refresh.

## Candidate contents / validation

- `showcase-perf-{atrium,forge,horde,foundry,cavern,vista}.jsonl` — clean-control rows renamed
  to the gate baseline layout.
- Six hero PNGs under original baseline names (`01_lumen_atrium-hero.png` …
  `06_vista_skyloop-hero.png`).
- `showcase-baseline-image-envelope.json` — generated with gate maintenance mode: **29 shots,
  2560×1440, 14,789 bytes**, schema `redstone.showcase.image-envelope/1`.
- Gate self-check:
  `python eval/showcase_gate.py --baseline docs/evidence/showcase-baseline-clean-20261222-candidate --current bench --rows perf --tag-prefix cleanctrl-20261222 --image-health --json`
  → exit **0**, verdict **pass**, expected/checked/unique **29/29/29**, **245 checks evaluated,
  0 failures** with image-health on.

## Promotion notes

- If approved, replace the committed baseline rows/envelope/hero PNGs (or point gate defaults)
  with this clean candidate, record the build/jar hashes, and confirm with a fresh reset +
  cloud-pinned pass. The round-18 candidate remains historical drift evidence and should not
  be promoted over this one.
- Keep exact-pixel gating on static shots only; moving shots are tolerance-only due
  pose/crowd/frame timing.
- **Banner state caution (round 28):** inspecting this `cleanctrl` candidate's Foundry/Vista
  frames against a pack-enabled clean-world run showed the no-pack control rendered colored
  standing banners **black** in those shots (whereas the pack arm rendered them colored);
  earlier drifted-world `r20ctrl` no-pack rendered them colored. Banner rendering appears
  order/cache dependent independent of the pack. **Do not promote this candidate as-is**;
  first fix banner stability, then recapture a clean no-pack pass and regenerate the
  envelope. The candidate remains useful drift/baseline evidence and its gate self-check
  proves mechanical validity, not visual finality.
  - **Round 29 follow-up:** banner blackness is non-deterministic even on fresh resets:
    `ctrlfoundry1` (reset + Foundry only) rendered banners colored, then `clean2-20261223`
    (reset + full29) rendered Foundry be-pan banners black again while Vista banners were
    colored. No fully stable no-pack reset pass exists yet; baseline promotion stays blocked
    until banner texture/order state is fixed and a fresh pass is verified with colored
    banners in every shot.
  - **Round 30 mechanism:** black banners color correctly with `rt_shadows=0` or
    `DX12_PT_PROXIES=0` (the latter keeps `rt_shadows=1`, all5 warnings[]). Strong evidence
    of path-trace block-entity proxy boxes self-shadowing banners; dedicated proxy/shadow
    fix needed, then clean baseline recapture.
- Do not base a baseline on a pack-enabled run: full RedstonePBR 1.1.0 still shows residual
  extra slabs/horizon geometry and a Horde settle warning on the clean world; minimal
  relocated+calibrated pack is the clean non-vanilla test vector (see
  `docs/PR110-RESOURCEPACK-TEST-20261222.md`).
