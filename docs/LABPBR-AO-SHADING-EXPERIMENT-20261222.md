# LabPBR material-AO shading experiment — not merged (round 46)

Status: **reverted, main unchanged.** A bounded shader experiment tested consuming the
already-decoded `_n.B` material AO as a diffuse albedo multiplier; the focused A/B did not
show a clear measurable win beyond run noise, so it is not shipped.

## Experiment

- Single shader edit in `rt_path_trace.hlsl` `ApplyLabPbrTextures`: after normal-map N was
  applied, `albedo *= saturate(texel.ao);`. Metal F0 (captured from base albedo before AO)
  and emission (built before AO) were intentionally left untouched. No normal sidecar =
  no albedo change. No Java/ABI/default config change.
- Isolated `build-rust` succeeded in ~19 s; experimental DLL 3,871,744 B sha
  `2ab8acb63e08dcd1…`; packaged jar 3,032,353 B sha `9e2e475b…`.
- Focused canonical `noenv-v3` pack A/B: Atrium5 + Foundry5, old = `pr110final` canonical
  DLL `02877688…` / jar `58698790…`, new = same source + AO shader. All 10 new rows
  passed with warnings[].

| Shot | old luma | AO luma | MAE old↔new |
|---|---:|---:|---:|
| atrium-hero-colonnade | 123.04 | 123.20 | 1.04 |
| atrium-reflection-closeup | 117.71 | 117.60 | 0.57 |
| atrium-pan-flythrough | 113.59 | 113.81 | 6.07 (timing) |
| atrium-glass-vault | 107.55 | 107.67 | 1.16 |
| atrium-ember-apse | 137.01 | 137.51 | 2.63 |
| foundry-hero | 140.49 | 140.44 | 1.22 |
| foundry-lamp-flyover | 111.95 | 111.75 | 17.34 (timing) |
| foundry-be-pan | 122.64 | 121.69 | 8.75 |
| foundry-coolant-pan | 144.44 | 144.62 | 10.45 |
| foundry-night-glow | 83.48 | 83.50 | 4.93 |

The AO signal is small and mixed in sign on luma; moving-shot MAE is dominated by timing.
Without a ground-truth or a broader repeated A/B showing a clear win, this cannot be
claimed as a measured improvement, and it would change the default all-on look for a
material feature. **Reverted** (`rt_path_trace.hlsl` restored from main).

## Revert/restore note

- Rebuilding the reverted Rust source produced a different native hash (`8aa49890…`,
  3,868,160 B) from the canonical deployed DLL `02877688…` even with identical source;
  native release packaging is not byte-reproducible here. The rebuild was therefore
  **not** left as the live artifact. Known-good canonical jar `58698790…` and DLL
  `02877688…` were restored to the factory instance, the default DX12-26.4 instance, and
  `renderer/out/dx12_mc.dll` from the preserved slot copy; verified hashes and live logs.
- Evidence: `docs/evidence/pr110-pack-test-20261222/aoexperiment-{atrium,foundry}.jsonl`,
  summary key `labpbr_ao_shading_experiment_round46`.

## What remains for material completeness

- AO: needs terrain-only mapping (exclude `sga_n` particle AO 0.141), a principled shading
  term (diffuse vs multi-bounce/ambient weighting), and repeated pack A/B with visual
  review before any default change.
- SSS/porosity: 17.51% of specular texels carry B>64 (currently dropped); requires a real
  scattering approximation, not a remap.
- Height/parallax (`_n.A`) remains undecoded.
