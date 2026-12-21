# Banner self-shadow fix — block-entity proxies opt-in (2026-12-22)

Status: **fix implemented in Java proxy capture; clean-world full29 shows banners colored and
29/29 warnings[]**. Default now excludes block-entity proxy boxes; env
`DX12_PT_BLOCK_ENTITY_PROXIES=1` restores them for diagnostics/rollback. No shipped visual
profile, ABI, or native DLL change.

## Defect

Standing/wall banners in Foundry and Vista alternated between colored and near-black across
identical fresh runs. Black banners persisted with `warnings=[]`. Disabling RT shadows
colored them (but produced diagnostic mask/settle warnings); keeping `rt_shadows=1` with
`DX12_PT_PROXIES=0` colored them with all5 warnings[]. A banner-only proxy exclusion
experiment colored banners in single/small runs but still failed on a fresh full29 pass
(`clean3`); that experiment was reverted.

## Fix (`PathTraceEntityCapture`)

- `captureBlockEntities` now returns zero boxes unless
  `DX12_PT_BLOCK_ENTITY_PROXIES=1`. Kind-3 block-entity AABB proxies (chests, signs, banners,
  bells, etc.) are therefore absent from the path-trace TLAS by default; entity, particle and
  held-item proxies remain enabled and unchanged.
- `blockEntityProxiesEnabled()` supplies the policy; new test
  `blockEntityProxiesAreOptInToAvoidBannerSelfShadowing`.
- Mechanism: block-entity proxy AABBs are inflated 1×1×1 cells that coincide with rendered
  block-entity geometry. In RT sun shadows, rays from banners could hit these proxy boxes
  (self or neighbouring), turning the cloth black. Removing all kind-3 proxies removes the
  proxy self-hit path; banner-only exclusion was insufficient because other block-entity
  proxies also participated. A native shadow-ray bias/self-proxy fix is still the cleaner
  long-term solution; this Java policy is the measured, reversible fix.

## Verification

- Isolated worker `lead-r15`: Java **BUILD SUCCESSFUL**, **197 tests**; deployed jar
  **3,033,353 B**, SHA-256 prefix `9f97ad9072f150a3` (DLL `02877688ed83ea3b` unchanged).
- `nobeproxy-foundry` (fresh reset + Foundry5): all5 captures OK/warnings[], banners
  **colored**; log `blockEntities=0`.
- `clean4-20261223` (fresh reset FrozenAB2, no pack, all-on cloud-pinned, default is now
  proxies-opt-in): **29/29 captures OK, 29/29 warnings[]**, log `blockEntities=0`, particles
  still proxied up to64. Foundry be-pan banners **colored**; Vista banners **colored**;
  Horde pure sky/no slabs. Versus canonical pack `pr110v3`: MAE mean6.03/min0.61/max17.04;
  per scene Atrium1.39/1.23/8.76/1.27/3.28; Forge1.26/3.10/8.44/9.92/1.96; Horde
  0.61/9.64/15.12/5.24/10.97; Foundry0.99/17.04/7.71/10.62/9.93; Cavern
  0.89/1.00/0.64/5.20/13.29; Vista6.99/0.74/16.65/0.90; mean luma109.75→109.96 (pack).
  Moving shots remain timing-dependent.
- Versus earlier `clean2` (block-entity proxies on, Foundry banners black): mean MAE5.08;
  static heroes mostly low (Atrium0.47–0.89, Foundry hero1.07, Horde0.85, Cavern0.46–0.94,
  Vista0.62/0.84), with moving/timing higher. No obvious new artifact observed in reviewed
  Foundry/Vista captures.

## Trade-off / limits

- Block-entity proxy boxes previously contributed flat-colour kind-3 proxies to primary,
  shadow, GI, reflection and transmission rays for path tracing. Default off removes those
  approximations for all block entities (not just banners). Hybrid raster still renders the
  real textured block entities; entity/particle/held proxies remain. Direct GI/reflection
  deltas around chests/signs were not separately isolated beyond the paired clean-world
  measurement above.
- Rollback: set `DX12_PT_BLOCK_ENTITY_PROXIES=1`; old proxy boxes return (and with them the
  intermittent banner self-shadow state).
- Evidence: `docs/evidence/pr110-pack-test-20261222/clean4-proxyoff-*.jsonl` (six scenes),
  `clean4-proxyoff-foundry-bepan-colored.png`, `clean4-proxyoff-vista-pan-colored.png`,
  updated summary.
