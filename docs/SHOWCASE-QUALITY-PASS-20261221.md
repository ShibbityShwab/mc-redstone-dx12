# First two-client REDSTONE SHOWCASE quality pass — execution and defect report (2026-12-21)

Status: **suite executed end-to-end; all 6 jobs exit 0; 56 of 58 PNGs reviewed clean, 2 PNGs
are visibly invalid despite `capture.ok=true` and `warnings=[]`.** The parallel quality lane is
therefore not a trustworthy acceptance capture path yet. This is a harness/renderer concurrency
defect report as much as a capture result; it is not hidden by the green job exit codes.

## What ran

`python eval/evalctl.py run --suite eval/suites/showcase-quality.json --tag
showcase-quality-20261221c`, after lead fixed the suite/harness blockers in `a758c8b`/`8d78d70`:

- rejected `mode=parallel` + `pidScoped=true` at suite validation time;
- targeted `DX12-26.4-factory` explicitly (the original suite would have configured the user
  instance while the tracked client state points at the factory instance);
- sanitised `PSModulePath` for Windows PowerShell 5.1 children started from PowerShell 7/eval
  (otherwise `Get-FileHash` was missing in `deploy-dx12-26.4.ps1` and deploy aborted);
- kept parallel capture on the supported 640×360 small window, `render_scale=100`, two clients
  per scene via the bench parallel slots (`DX12-26.4-factory`, `DX12-26.4-factory-p2`).

The suite ran six jobs sequentially (qualityParallel=1) with two concurrent clients per job:

| Job | Duration s | Result |
|---|---:|---|
| showcase-quality-atrium | 71.672 | passed |
| showcase-quality-forge | 83.172 | passed |
| showcase-quality-horde | 86.688 | passed |
| showcase-quality-foundry | 81.485 | passed |
| showcase-quality-cavern | 78.109 | passed |
| showcase-quality-vista | 72.406 | passed |

Total job wall time 473.5 s. Two slots × 29 shots = **58 rows/PNGs**, all `capture.ok=true`,
all `warnings=[]`, all 640×360. Quality rows report no fps (`fps=null`, `fpsValid=false`) by
design. Small-window masks were clean (raw 1.0 everywhere; resolved 0.995–1.0; Horde
1.0/0.999–1.0). These masks are **not comparable** to the 2560×1440 serial baseline (Horde
baseline 0.836/0.835) and must not be substituted for the regression baseline.

## Visual/statistical review of all 58 images

The lead built per-scene paired contact sheets and measured every PNG (luma mean/p99,
dark/clip fractions, dimensions). Evidence copies: `docs/evidence/showcase-quality-20261221/`
(`contact-atrium.png`, `contact-forge.png`, `contact-vista.png`, `quality-image-stats.json`,
clean/corrupt frame pairs).

- **56/58 images are clean**: Atrium (10/10), Horde (10/10), Foundry (10/10), Cavern (10/10),
  Forge 9/10, Vista 7/8. They show the expected scene/camera content with normal textures and
  no visible ghost/blur.
- **Invalid #1 — Forge slot 2 shot 4 `forge-soul-anvil-closeup`**
  (`corrupt-forge-i2-anvil.png`): a blurred cyan-teal field with a tiny square icon at top-left
  and a solid-colour hand; luma mean **152.12**, p99 **254.0** vs slot 1's clean **74.34**,
  p99 154.5. The row reports `capture.ok=true`, `warnings=[]`, masks 1.0/0.995, geometry
  delta zero. The previous capture in that instance was clean.
- **Invalid #2 — Vista slot 2 shot 2 `vista-moving-pan-fg`**
  (`corrupt-vista-i2-moving-pan.png`): a blurred flat grey field with a tiny top-left icon and
  solid teal hand; luma mean **163.74**, p99 **184.0** vs clean slot 1 **197.93**, p99 223.6.
  Again `capture.ok=true`, `warnings=[]`, geometry nominal.
- Both invalid frames look like a low-detail/incorrectly resolved buffer with a solid-colour
  HUD/hand and a small icon in the extreme top-left, not like a normal showcase render. The
  rows' capture metadata cannot detect this.

## Additional probes and what they rule out

1. **2560×1440 two-client probe** (tag `showcase-quality-20261221b`, cancelled after Atrium and
   most of Forge): slot 1 produced multiple visibly invalid images with `warnings=[]` —
   green blurred hero (luma 129.4 vs slot 2 139.0), black/green triangular garbage in the glass
   vault (slot 1 luma 50.9 vs slot 2 112.1), cyan blurred Forge hero (luma 151.6 vs expected
   ~54). Slot 2 Atrium hero was clean. High-resolution concurrent capture is rejected; the
   suite remains on 640×360.
2. **AMD FG off probe** (tag `quality-fg0-*`, `amd_fg=0`, Forge only, then cancelled): Forge
   job passed with warnings empty, but visual review still found wrong block textures:
   stained-glass/warm blocks on slot 2's anvil closeup appeared with unrelated sprite patterns,
   and copper/gilded pillar textures on slot 2's hero were mismatched. HUD/hotbar also became
   visible in this mode. So disabling FG is **not** a clean fix; the concurrency failure is
   broader than FG.
3. The committed serial matrix baseline (one client at 2560×1440) has 29/29 clean captures.
   The single-client path is the only capture path currently trusted for acceptance.

## Hypothesis / next owner

The failure is reproducible only with two concurrent clients sharing the GPU and manifests as
whole-frame blur/tint (FG-on) or block-atlas/texture mismatches (FG-off), with valid capture
metadata and clean mask/counter telemetry. Prime suspects are concurrent D3D12/present/capture
state or a shared native/AMD/driver resource under parallel load; this is **not proven** and
needs a focused isolation slice (single-client repeated A/A at the same tags as a control,
then resource/validation/DRED instrumentation per process). Until that slice proves a fix,
treat `showcase-quality.json` as a diagnostic two-client smoke, not a source of visual
acceptance evidence, and keep visual acceptance on serial matrix captures.

No renderer default, ABI pin, or baseline evidence was changed by this pass. The suite and
factory targeting/PSModulePath fixes are committed independently (`a758c8b`, `8d78d70`).
