# Final RedstonePBR 1.1.0 zip — first live test on current main (round 56)

Status: **tested end-to-end, not acceptable as-is; branch shading/tooling not yet merged.**
This is the first live-client run of the pack archive from the separate user resource-pack
worktree, not a helper-rebuilt derivative.

## Artifact and branch

- Branch `feat/redstone-pbr-1.1`, unique commit `64adcaf` on top of older main (`9c8b3ba`);
  at test start it was **ahead 1 / behind main 47** commits.
- Archive `.agents/worktrees/dsh-95668fda-c3de/dist/RedstonePBR-1.1.0.zip`:
  **8,202,794 B**, SHA-256 `a466b0eafc3bac6d21f13e7044a64e90ceeb448ddce7dd621fa76686c8456cc1`,
  14,433 entries, 1,428 PNGs under `textures/block`, 2,644 relocated sidecars under
  `textures/labpbr/block` (zero `_s`/`_n` under block), all 14 environment textures retained.
- Branch files relative to current main: pack tools/tests/docs/branding plus renderer/Java
  shading changes in four files (`rt_path_trace.hlsl` +143/−?; `path_trace.rs` +331,
  `rtpso.rs` +31, `BlockMaterialLibrary.java` +540 lines changed). `git merge-tree
  --write-tree main feat/redstone-pbr-1.1` exited **0** with clean tree
  `b3a446d806e6115a768e8f22a00275a1c589a610` — no textual merge conflicts.

## Live test — raw final zip on main `9325617` (jar58698790 / DLL02877688)

Installed the archive raw (no helper recalibration) in factory `resourcepacks`, pointed
`options.txt` at it, reset FrozenAB2 template, ran focused serial Atrium5 + Foundry5
(`finalzip-20261223-*`):

- Both jobs passed; **10/10 captures OK, all warnings[]**.
- Startup mechanism: `path-trace LabPBR sidecar atlases: sprites=1332 labpbr_s=1322
  labpbr_n=1322 decodeFail=0 flags=3 size=2048x2048 _s.emissiveTexels=67014
  _s.alpha255=0` — the relocated sidecars load correctly on current main.
- **Atrium visibly clips:** hero luma126.2, p99 253.3, all≥245 **1.1313%**; glass-vault
  p99 254.0/all≥245 1.2947%; ember-apse p99 254.1/all≥245 2.2193%; reflection-closeup p99
  237.9/.0501%. Hero shows blown chandelier/lamps plus white flame-like streaks on walls/floor.
- **Foundry:** hero luma142.0, p99 220.5, all≥245 .1796%; night-glow p99 222.5; but
  **be-pan shows banners black again** with warnings[] and dark<8 1.443% (other shots
  ≤.108%). Raw final zip is therefore not visually acceptable yet.

Evidence: `docs/evidence/redstone-pbr-1.1-final-zip-20261222/` (summary.json, four raw
JSONLs, hero/be-pan/glass-vault/Foundry-hero PNGs, branch-vs-main shader diff, merge-tree
output).

## What the branch adds (not yet in main)

From `branch-vs-main-rt_path_trace.diff` and branch docs (claims are branch-side until
independently tested):

- `_s.B` split properly: B≤64 porosity; B>64 subsurface `sss=(B·255−65)/190`.
- Porosity nudges roughness: `roughness = saturate(roughness + 0.08·porosity·(1−roughness))`.
- SSS sun-diffuse wrap: `wrap=0.10·sss`, `ndlDiffuse=saturate((rawNdotL+wrap)/(1+wrap))`;
  specular stays ordinary cosine; shadow gates light.
- `_n.A` height decoded; material AO `saturate(ao + 0.10·height·(1−ao))`; AO attenuates
  local block-light diffuse and primary diffuse indirect lobe only; direct sun/specular/
  emission untouched. No parallax.
- Neutral defaults when sidecars absent: AO1/SSS0/porosity0/height1.
- Emission formula is unchanged (`saturate(baseAlbedo) * emissive * 4.0`), so the raw zip's
  clipping is not fixed by the branch shader alone. AI material proposals assigned full
  emission alpha; helper calibration (1/32) previously needed for the PR artifact may be
  needed for this final archive too.

## Next steps (lead-owned, no user technical decisions needed)

1. Bring branch `64adcaf` onto a current-main integration worktree (clean merge), build
   Java+Rust isolated, run tests/gates.
2. Produce a calibrated final archive (e.g. fixed helper `--factor 0.03125` on this final
   zip) and compare raw vs calibrated on Atrium/Foundry; separately diagnose black banners
   under the full final pack (block-entity proxies already default off).
3. Run full29 on merged shading + calibrated final pack; judge visible PBR benefit
   (porosity/SSS/AO/height metadata effects) and choose before/after images for the user.
4. Only then promote as canonical; raw final zip must not ship as-is.
