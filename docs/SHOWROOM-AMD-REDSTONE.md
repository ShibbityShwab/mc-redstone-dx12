# Showroom - AMD Redstone 1440p experience test (Ultimate path-traced target + hybrid fallback)

Status: design + runner + manifests committed 2026-12-14. **No client or GPU run was made for this
document** - the lead runs the final captures. All statements about what the renderer does are from
the code/docs in this checkout; all statements about external references were checked on 2026-12-14
and are cited. No visual-superiority claim is made anywhere here.

Owner priority (2026-12-14): the showroom must demonstrate the **best latest AMD path-traced DX12
Ultimate experience** - full path-traced GI/reflections + RR/NRC/FSR4/FG/HDR, all-on, 1440p, >=60 on an
RX 9070 XT - compared honestly to RTX Remix. The current shipped hybrid captures remain as
**fallback / ablation**. The ultimate opt-in key is the proposed `rt_path_trace=1` (agreed with
`swarm-res-pathtrace`, pending wiring). In this checkout it is **not wired**, so the ultimate suite is
**UNAVAILABLE/INCOMPLETE by design** until it lands; the runner refuses to launch it. See
[section 9](#9-what-is-actually-available-today).

---

## 1. Files

| File | Role |
|---|---|
| `bench/showroom/showroom-1440p-ultimate.json` | **Primary target.** Ultimate path-traced suite: `rt_path_trace=1` + RT shadows + RR + hand denoise + NRC + `rtx_lights=1` + FSR4 Quality (render_scale 67) + FG + HDR10 auto, at 2560x1440. Poses: new `stage` hero, `courtyard` continuity, `waterline`. 4 launches, 27 rows. |
| `bench/showroom/showroom-1440p.json` | **Shipped hybrid fallback / Redstone ablation.** Current all-on profile (RT sun shadows + RR/hand + NRC + FSR4 + FG + HDR10), 4 launches + native-AA launch, 27 rows. Poses: `courtyard`, `sky`, `waterline` (all committed FrozenAB2 poses). |
| `bench/showroom/scenarios/<suite>/*.json` | Materialized per-launch scenario JSONs (generated from the manifests; do not hand-edit). |
| `scripts/showroom.py` | `plan`, `materialize`, `run`, `report`, `selftest`. Drives `scripts/bench.ps1`; builds contact sheets, blind A/B sheet, `run.json`, `report.md`; validates config/captures/diag. |
| `bench/showroom/rubric.json` | Candid rubric, DX12 Ultimate feature-visibility table, gates, verdict rules, user-review steps. Embedded in every report. |
| `bench/showroom/references.json` | Verified external reference registry with URLs and caveats. Embedded in every report. |
| `docs/SHOWROOM-AMD-REDSTONE.md` | This document. |

Runs land under `bench/showroom/runs/<run-id>/` (ignored artifacts under `bench/`): `manifest.json`,
`plan.json`, `launches.json`, `scenarios/`, `rows-<launch>.jsonl`, `diag/<launch>.log`,
`logs/<launch>.log`, `contact.png`, `contact-<pose>.png`, `blind-<primaryPose>.png`, `run.json`,
`report.md`.

> The script needs only the standard library for `plan` / `materialize` / `run`. Pillow is needed for
> metrics and contact sheets (the repo's `python.exe` has Pillow 13). No numpy dependency.

---

## 2. Research: what actually exists (verified 2026-12-14)

Full URLs and caveats are in [`bench/showroom/references.json`](../bench/showroom/references.json).
The short version:

### 2.1 RTX Remix for Minecraft - Java Edition (this is "Remix", not Bedrock)

* **It is an official NVIDIA beta, a full path tracer, and it targets Minecraft Java 1.21.1** - not
  our 26.4, and not a texture pack. NVIDIA's announcement "RTX Remix 1.6 Available Now..." announces
  "RTX Remix for Minecraft (Beta) Available Now - Java Edition v1.21.1 through RTX Remix ... DLSS-
  accelerated path tracing", with a sample world from BlockWorks and a physically based materials
  pack from NVIDIA Lightspeed Studios: [NVIDIA GeForce news](https://www.nvidia.com/en-my/geforce/news/remix-1-6-dlss-5-comfyui-2-0-minecraft-rtx-beta/).
* The upstream repo [NVIDIAGameWorks/rtx-remix-minecraft](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft)
  describes a Fabric/Forge/NeoForge beta where "every block, mob, and item is lit by a path tracer"
  (bounced light through glass, torch light, shadows, reflections), running on GeForce RTX 30-series
  or newer with NVIDIA driver 616.92+, requiring about 3 GB installed and Java 1.21.1. It is
  Apache-2.0; the bundled Remix runtime has NVIDIA's own terms.
* **Reference packs that genuinely exist** and are published by NVIDIA (also mirrored on CurseForge):
  * **RTX Remix Materials 0.61.0** - 64x LabPBR textures with normal, specular and the mod's own
    `_sss` subsurface maps; Java 1.21.1; recommended pack for the Remix mod
    ([CurseForge page](https://www.curseforge.com/minecraft/texture-packs/rtx-remix-materials),
    search-index metadata; direct fetch returned a Cloudflare 403; release asset below).
  * **RTX Remix Showcase World v0.11.2** - BlockWorks-built showcase map ("NVIDIA RTX Demo" in
    singleplayer), tuned for path tracing on the Remix mod
    ([CurseForge page](https://www.curseforge.com/minecraft/worlds/rtx-remix-showcase-world), same
    403 note).
  * Both are release assets of
    [v0.1.1, published 2026-11-06](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft/releases/tag/v0.1.1)
    (GitHub Releases API read): Materials `19,942,316 B` sha256 `c9c85438...`, Showcase World
    `216,325,990 B` sha256 `cbd99b7a...`; the 0.1.1 notes say DLSS Frame Generation is on by default
    on supported GPUs. v0.1.0 first shipped 2026-10-23.
* **We cannot run it in this showroom.** Java 1.21.1 vs our 26.4; RTX-30+ requirement on an RX 9070
  XT; completely different world, materials and hardware path. Neither pack is applied to FrozenAB2:
  our shipped profile has no LabPBR material graph, and loading a 1.21.1 pack in 26.4 is unverified.
  It is a **look/capability reference**, not a controlled A/B.

### 2.2 Minecraft RTX / Bedrock - a different product and a different pack format

* **Minecraft RTX is the Windows Bedrock Edition ray-tracing graphics mode**, unlocked by a resource
  pack with `raytraced` capability ([Minecraft Wiki: Ray Tracing](https://minecraft.wiki/w/Ray_Tracing)).
  It supports NVIDIA RTX 20-series and **AMD Radeon RX 6000** series, DLSS 2.0, 8-24 chunk ray-tracing
  distance, volumetric fog, water refraction/caustics/reflections. Official NVIDIA-collaboration
  Marketplace maps include Of Temples and Totems RTX, Color, Light and Shadow RTX, Aquatic Adventure
  RTX, Crystal Palace RTX and more. Since Vibrant Visuals (1.21.90) no further ray-tracing changes
  are planned but it stays compatible.
* The original 2020 [Minecraft with RTX beta announcement](https://www.nvidia.com/en-us/geforce/news/minecraft-with-rtx-beta-out-now-download-play/)
  launched Windows 10/Bedrock "fully path-traced rendering, physically based materials, DLSS 2.0"
  with six Marketplace worlds and NVIDIA HD Decorative / HD Foundational packs plus third-party
  Muddle RTX / RazzleCore RTX.
* **Bedrock packs are not Java Remix packs.** Bedrock uses MER texture sets (`metalness_emissive_
  roughness`) and `capabilities: ["pbr", "raytraced"]` in `manifest.json`; in ray-traced modes PBR
  textures are supported for blocks only ([Microsoft Learn: Overview of PBR](https://learn.microsoft.com/en-us/minecraft/creator/documents/rtxpbrintro?view=minecraft-bedrock-stable)).
  RTX Remix uses LabPBR sidecars (`_n`, `_s`) plus `_sss` for cutout foliage. Neither runs in our
  Java 26.4 client, and Bedrock is not RTX Remix.

### 2.3 The community AMD Remix route - exists, not a gold image

* [kazumasa200/rtx-remix-minecraft-26-3](https://github.com/kazumasa200/rtx-remix-minecraft-26-3)
  is a public unofficial fork of the NVIDIA mod to Java 26.3, developed on an RTX 5090; README says
  it still requires GeForce RTX 30-series+ / NVIDIA driver 616.92+. It adds a physical sky,
  volumetric clouds (Unbound), lens effects and rain, and is **not maintained by NVIDIA**.
* [TheAutomatic/rtx-remix-minecraft-amd-patch](https://github.com/TheAutomatic/rtx-remix-minecraft-amd-patch)
  is a source-available (PolyForm Noncommercial 1.0.0) compatibility bridge using OptiScaler +
  OpenRR so the Java Remix mod can boot on AMD. Its README reports ~59 fps at **4K DLSS Performance
  (1920x1080 -> 3840x2160)** with Ray Reconstruction + Wave32 sparse tracing at the RTX Demo start
  point on an RX 9070 XT, after tuning. That is the author's configuration, not our 1440p test.
* **Our own experiment** with the 26.3 fork v0.3.0 + AMD patch v0.1.1-amd.4 + OptiScaler + OpenRR
  ([remix-amd-26.3-report.md](remix-amd-26.3-report.md)) booted and path-traced at 2560x1440 on the
  RX 9070 XT, but grain/smear did not converge in 5-10 s and a horizontal scanline artifact survived
  even at raw tracer output. So an AMD Remix run on this machine is currently **not an artifact-free
  reference**. Any comparison must disclose that.

### 2.4 What "all-on Redstone" is on AMD

AMD's FSR "Redstone" SDK has four neural rendering features optimised for RDNA 4: **FSR Upscaling
(FSR4), FSR Frame Generation, FSR Ray Regeneration (denoiser) and FSR Radiance Caching**; the ML
features require RDNA 4 ([GPUOpen: FSR Redstone](https://gpuopen.com/learn/amd-fsr-redstone-developers-neural-rendering/),
[FSR SDK 2.2](https://gpuopen.com/learn/amd-fsr-sdk-2-2-now-available/)). None of these is a path
tracer, a material graph or a reflection system. They are exactly what our hybrid all-on profile
turns on, on top of RT sun shadows.

---

## 3. Feature truth table (hybrid today vs ultimate target vs RTX Remix)

| Capability | Hybrid all-on (shipped) | Ultimate target (`rt_path_trace=1`) | RTX Remix for Minecraft Java (reference) |
|---|---|---|---|
| Primary rays / DXR | DXR 1.1 RT sun-cone shadow mask at render res; shared G-buffer for RR | + DXR path-traced primary/indirect/specular rays (offscreen prototype in `renderer/crates/rt` at time of writing) | Full path tracer |
| Direct light / shadows | RT sun shadows (+ hand denoise); block-light collector off by default | Path-traced NEE sun + block-light grid + soft shadows | Path-traced sun, local lights, emissive surfaces, soft shadows |
| Indirect diffuse / GI | NRC radiance cache (sun/ambient), experimental/artifact-prone; additive composite | Path-traced multi-bounce indirect diffuse | Multi-bounce GI |
| Specular / reflections | **None RT** in shipped profile (`rtx_reflections` is a probe-phase water pass, default off, composite incomplete) | Path-traced direct/indirect specular, water/glass reflections | Path-traced reflections, glass, water, caustics in Bedrock |
| Material model | Estimated/texture-free G-buffer guides; block-material library (LabPBR-ish albedo/roughness) is experimental (`rt_lighting/rtx_lights` only) | Path tracer per-instance material rows (albedo/roughness; no LabPBR full graph yet per prototype comment) | LabPBR + `_sss`, normal/specular/emission, parallax; authored RTX Remix Materials pack |
| Water / glass / emissive | Vanilla translucent water + glass, block glow; no RT reflection/transmission; block glow not sampled as light by default | Path-traced pool/glass reflection + transmission (water refraction not yet in prototype), emissive/local lights via `rtx_lights` | Full path-traced water, glass, emissives |
| Denoise | FSR Ray Regeneration 1.2.1 + hand denoise (direct-diffuse/radiance) | RR on path-traced direct/indirect diffuse/specular signals | NVIDIA denoiser/DLSS RR |
| Upscale / FG | FSR4 Quality at render_scale 67; FSR FG 2x (startup-latched) | Same + path-traced render | DLSS SR/RR + DLSS FG (v0.1.1 default on supported GPUs) |
| HDR | HDR10 auto (PQ/P2020, paper white 203 nits) when Windows HDR is on; else SDR | Same | Not independently verified here |
| Sky / clouds | Vanilla sky + clouds; `rtx_sky` experimental, off | Path tracer sky gradient/prototype; clouds still an open gap | Procedural sky + clouds (26.3 fork adds more) |
| Mesh shaders | **Not used** - capability probed only (`caps.rs` reports MeshShaderTier) | Not required by this showroom; would need evidence if added | Not applicable to our claim |
| VRS | **Not used** - capability probed only (`caps.rs` reports VariableShadingRateTier) | Not required; would need evidence if added | Not applicable to our claim |

Consequences for the rubric, stated up front:

* **Hybrid is not path tracing.** It cannot win a path-traced-fidelity axis against Remix and must
  never be presented as the ultimate experience.
* The **ultimate target is the only suite allowed to contest GI/specular/reflections/water/glass/
  emissive vs Remix**, and only if it is COMPLETE and user-reviewed.
* **Mesh shaders and VRS are capability-probed only on the RX 9070 XT** (the D3D12 caps doc records
  `fl=12_2 sm=6.8 dxr=1.1 mesh=1 vrs=1`; the renderer has no mesh/VRS pipeline). They are N/A, not
  wins. DXR is used and must show mechanism lines.
* **`rt_path_trace=1` is wired as an opt-in Stage-C materials-slice prototype switch.** Java config/bench
  parsing, native dispatch and the default-off path hold; the current preview is hybrid-guided
  partial (materials slice only: no four-signal AMD RR consumption, no full per-hit material/entity
  ray geometry). Do not advertise it as full Remix-class path tracing.

---

## 4. Suites and scenes

### 4.1 Ultimate target suite (primary)

Manifest: `bench/showroom/showroom-1440p-ultimate.json`.

* Pins (`profile_pins`, live per row): `rt_path_trace=1`, `rt_shadows=1`, `rt_denoise=1`,
  `rt_hand_denoise=1`, `rt_nrc=1`, `rtx_lights=1`, `rt_samples=4`, `rt_sun_angle=0.267`,
  `rt_shadow_strength=55`, `hud_native=1`, and `rt_lighting=0`, `rtx_sky=0`, `rtx_reflections=0`
  (the path tracer owns GI/sky/reflections; legacy probe passes stay off to avoid double work).
* Latched at launch through `bench.ps1 -Overrides`: `amd_fg=1;hdr=1` (all-on launch). `render_scale`
  stays at the shipped 67 (FSR4 Quality). `pins` never set latched keys.
* Poses: **`stage` (new hero, sunset, time 12000)**, `courtyard` (existing 09:00 pose, continuity),
  `waterline` (existing open-water pose, 09:00).
* States / launches:

| Launch | Latched overrides | Rows (states x poses) | Purpose |
|---|---|---|---|
| `allon` | `amd_fg=1;hdr=1` | on, on-b, rr-off, nrc-off, pt-off, rt-off (6 x 3 = 18) | ultimate all-on heart + A/A + RR/NRC/path-trace/RT ablations |
| `fg-off` | `amd_fg=0;hdr=1` | fg-off (3) | FG off (startup-latched) |
| `hdr-off` | `amd_fg=1;hdr=0` | hdr-off (3) | SDR control for HDR10 |
| `all-off` | `amd_fg=0;hdr=0;render_scale=100` | all-off (3) | all-off control (FSR4 Native AA 1:1, no PT/RT/RR/NRC/lights/FG/HDR) |

* States: `on` (ultimate all-on), `on-b` (A/A repeat), `rr-off` (`rt_denoise=0`), `nrc-off`
  (`rt_nrc=0`), `pt-off` (`rt_path_trace=0` - the hybrid fallback inside the ultimate launch; the
  primary evidence that the path-traced contribution is real), `rt-off` (path trace + RT shadows +
  RR/hand + NRC + block lights off), `fg-off`, `hdr-off`, `all-off`.
* Defaults: warm-up 900 frames, 5 samples, `tick freeze` (clouds/water animation frozen so repeated
  captures isolate renderer noise). `MaxFps 240` so the default 120 option cap does not bind.
* Automatic target checks: `minMedianRenderedFps = 60` for state `on` at 2560x1440. If the median of
  the all-on rows is below 60, `performance_target_missed` makes the report INCOMPLETE.
* Required mechanism: `required_diag` `path_trace` - a diag line matching `(?i)path[ _-]?trac` in
  the `allon` launch. The pattern is deliberately broad pending the res-pathtrace diag tag; tighten
  it when the implementation lands. Missing = `required_feature_not_observed` gap.
* Optional env: `DX12_RT_COMPOSITE=1` (the res-rt-options opt-in for exact 1:1 Load reads + AMD's
  unmodulated direct-diffuse RR contract). Set it in the shell before the run once that work is
  merged; it is not a substitute for `rt_path_trace`.

**New `stage` hero scene** (documented new pose; first capture validates it). Position
`[2800.5, 100.0, 2800.5, 45.0, 0.0]`, time 12000, far from the FrozenAB2 baseline area and the gfx
arena. Every stage row re-runs the same idempotent commands before settle:

```text
gamerule doMobSpawning false / doDaylightCycle false / doWeatherCycle false
gamerule keepInventory true / doImmediateRespawn true / fallDamage false
difficulty peaceful ; weather clear
forceload add 2784 2784 2816 2816                           # BLOCK coords -> chunks 174..176
fill 2790 99 2790 2810 99 2810 minecraft:stone_bricks       # 21x21 platform, top y=99
fill 2790 100 2790 2810 108 2810 minecraft:air              # clear above
fill 2797 99 2800 2803 99 2808 minecraft:polished_andesite  # polished walkway (specular)
fill 2792 99 2790 2796 99 2790 minecraft:packed_ice         # glossy accent strip
fill 2791 100 2802 2797 100 2808 minecraft:stone_bricks     # pool rim at y=100
fill 2792 100 2803 2796 100 2807 minecraft:water            # 5x5 reflecting pool
fill 2792 100 2802 2796 100 2802 minecraft:sea_lantern      # glowing pool rim
fill 2791 100 2809 2799 103 2809 minecraft:red_wool         # coloured wall -> GI bleed
fill 2791 100 2791 2799 103 2799 minecraft:blue_wool        # coloured wall -> GI bleed
fill 2800 100 2807 2800 102 2807 minecraft:glowstone        # emissive light pillar
fill 2798 100 2802 2798 102 2802 minecraft:quartz_block     # specular pillar / shadow caster
fill 2804 100 2804 2808 104 2808 minecraft:glass            # glass pavilion (5x5x5)
fill 2805 100 2805 2807 103 2807 minecraft:air              # hollow it
fill 2806 100 2806 2806 100 2806 minecraft:sea_lantern      # lit inside the glass
effect give @s minecraft:resistance 999999 4 true ; regeneration 999999 4 true
kill @e[type=!minecraft:player,distance=..128] ; setworldspawn/spawnpoint to baseline
tick freeze                                                 # appended by the generator
```

What it should show: sunset sky/terrain behind a compact lit stage with **water reflections, glass
transmission/reflection, emissive local light, coloured GI bleed (red/blue wool), specular
highlights (polished andesite, packed ice, quartz) and RT shadows**. It uses only classic block ids
used elsewhere in the repo's scenarios (`glass`, `stone_bricks`, `water`, `glowstone`, `wool`,
`polished_andesite`, `packed_ice`, `quartz_block`, `sea_lantern` are stable Minecraft ids). It is a
NEW pose: if a command is rejected, the log shows it and the reviewer must fix the manifest before
treating the stage as valid. No ROI boxes are committed for `stage`/`waterline` until the first
capture; use full-frame deltas + human review.

### 4.2 Hybrid fallback suite (current shipped all-on)

Manifest: `bench/showroom/showroom-1440p.json`. Poses `courtyard` (09:00, core pose incl. wall,
treeline, water, clouds), `sky` (noon, pitch -35, clouds/sky), `waterline` (09:00 open-water pose).
Launches: `allon` (`amd_fg=1;hdr=1`; states on, on-b, rr-off, nrc-off, rt-off - 15 rows), `fg-off`
(`amd_fg=0;hdr=1`; 3 rows), `hdr-off` (`amd_fg=1;hdr=0`; 3 rows), `native-aa`
(`amd_fg=1;hdr=1;render_scale=100`; 3 rows), `all-off` (`amd_fg=0;hdr=0;render_scale=100`; 3 rows).
Not part of this manifest: the experimental `rt_lighting/rtx_lights/rtx_sky/rtx_reflections`
selectors. They are default-off probes, not the shipped all-on profile, and not full path tracing.

### 4.3 Why some ablations are separate launches

The harness applies only live keys inside a scenario row (`Dx12BenchEntrypoint.applyOverrides`).

| Axis | Live in a row? | How the showroom toggles it |
|---|---|---|
| `rt_shadows`, `rt_denoise`, `rt_hand_denoise`, `rt_nrc`, `rt_lighting`, `rtx_lights`, `rtx_sky`, `rtx_reflections`, `rt_samples`, `rt_sun_angle`, `rt_shadow_strength`, `hud_native`, `rt_path_trace` (once wired) | yes | row `profile` |
| `amd_fg` | **no** - chooses the FFX FrameInterpolation swapchain at surface creation; startup-latched | separate launch `-Overrides "amd_fg=0;hdr=1"` |
| `hdr` | **no** - swapchain format/colour space fixed at surface creation | separate launch `-Overrides "hdr=0"` |
| `render_scale` | **no for ablation** - harness honours only the first per-session override | separate launch `-Overrides "render_scale=100"` (`native-aa`) |
| `rt_sun_cone_live` | pinned 0 by `bench.ps1` during runs | not a user feature |

`bench.ps1 -Overrides` accepts only keys in its `$profileKeys`; the showroom passes exactly those.
The generated `rows` never set `amd_fg`/`hdr`/`render_scale` from a row profile - the manifest
validator rejects latched keys in a state profile.

### 4.4 FrozenAB2 compositions (unchanged poses, documented)

* `courtyard` `[20.17, 68.62, -381.82, 45.0]`, time 9000 - the shipped baseline pose. From the
  committed evidence frame: dirt/stone wall right (~x 0.50-0.97, y 0.12-0.68), treeline left-middle
  (x 0.00-0.42, y 0.36-0.60), water lower-left (x 0.00-0.23, y 0.60-0.87), clouds/sky upper-left
  (x 0.01-0.42, y 0.01-0.34). These four normalized ROI boxes are the only committed ones and are
  used for the wall temporal-noise proxy, water, foliage and cloud metrics.
* `sky` `[20.17, 68.62, -381.82, 45.0, -35.0]`, time 6000 - looking up at noon sky (from
  `bench/scenarios/sky.json`).
* `waterline` `[-25.5, 64.0, -400.5, 200.0, -15.0]`, time 9000 - open water, top block y=62, nearest
  bank within 12 blocks (from `bench/scenarios/water-pose.json`).

No user save is touched: the harness uses the `FrozenAB2` harness copy; the stage is built far away
in that copy and is idempotent. Running the factory lane resets the world from the template anyway.

---

## 5. Objective comparison criteria (numbers, not adjectives)

Everything below is computed per run by `scripts/showroom.py report` and written to `run.json` +
`report.md`. Units: luma in 0..1 unless `pp` = percentage points; MAE/RMS are mean |difference| of
8-bit luma /255; `*_pct` are relative changes of a metric.

### 5.1 Mechanical validity (hard)

* **Completeness**: every planned row exists in its launch's `rows-<launch>.jsonl`; launch exit 0; no
  duplicate/unexpected rows.
* **Capture chain**: `capture.ok == true`, PNG exists, decodes, and is exactly **2560x1440**. (Caveat:
  the committed 1440p evidence before this showroom is a one-row `smoke` run with `capture=false` and
  "no mask texture available" warnings; the row does not record `MaxFps` and the harness default is
  120, so it proves a launch at 2560x1440, not captures or uncapped throughput. This showroom
  requires real PNGs and runs with `MaxFps 240`.)
* **Config**: `effectiveConfig` read back after setters must equal the manifest expectation for
  every pinned key + latched override + state override (`render_scale`, `amd_fg`, `hdr`, `rt_*`,
  `rtx_*`, `rt_path_trace`). Any mismatch (including a missing `rt_path_trace`) is a hard gap.
* **Pose/time**: x/z and yaw/pitch within 1 degree/0.5 block of requested; feet-y may differ when the
  player stands on terrain (recorded as a caveat). `worldTime == time`. `playerAlive`; low health is
  a caveat. `settle.timedOut`/not-settled is a caveat.
* **Masks**: if RT shadows are on, at least one of maskRaw/maskResolved must be non-empty; mask
  means and across-sample spread are reported.
* **Build consistency**: one (DLL sha, jar sha, adapter) across all rows, else gap.
* **Diag**: no `DEVICE_REMOVED`/`DEVICE_HUNG`/OOM/panic markers; FSR4 blit line every launch; all-on
  launch shows rt-shadow + RR provider + NRC metric + FG stats (FG on) + HDR fmt/hdr; off launches
  show the disabled features absent. `hdr=1` auto resolving to SDR (Windows HDR off) is a hard gap
  for HDR evaluation (`hdr_not_active`). Missing diag is a gap.
* **Ultimate target checks**: `rt_path_trace` accepted by the running entrypoint; value 1 in
  `effectiveConfig`; `required_diag` path-trace line observed; median all-on **rendered** fps >= 60
  at 2560x1440; else report is INCOMPLETE.

`run.json.mechanical_ok` is true only with zero gaps. A report generated for a refused ultimate
attempt does not exist - the runner exits 2 before creating a run dir.

### 5.2 Mechanism evidence (per launch, from the appended `dll-diag.log` tail)

Parsed counts + last sample for: `[dx12-fsr] blit-path dispatch ok` (src/out), `rt-shadow ok`/
`first dispatch` (size, spp), `[rt-denoise] dispatch ok` (size, route, provider), `[dx12-fg] stats`
(rendered/generated/presented, prepareFail, uplift, interpolation), `[dx12-nrc-gi] metric`,
`[dx12-blit] present mode hdr=... paperWhite=... variant=...`, `createSurface ok ... fmt=24 hdr=1`,
`configureSurface ok ... WxH`, `[dx12-hdr] FI swapchain ... PQ/P2020`, plus the experimental selector
counts (`[rt-lighting]` pass, `[rt-reflection]` pass, `[rt-water] TLAS`, `rtx_sky first pass ok`) and
the generic path-trace line count. The all-on launch must show each required feature; `all-off` must
show none of rt-shadow/RR/NRC.

### 5.3 Feature visibility by ablation (per pose, vs `on`)

For every non-reference state with a capture: signed `Δluma` (pp), full-frame `MAE`/`RMS`/p95/p99,
and for each committed ROI: `luma_delta_pp`, `MAE`, `HF Δ%` (high-pass RMS via luma minus
GaussianBlur 1.5), `grad Δ%` (mean |dx|+|dy|), `sat_delta_pp`, plus `fps Δ%` from row fps. `*` marks
cross-launch (latched) comparisons. Pairs:

| Pair | What a positive result proves (above the A/A floor) |
|---|---|
| `on` vs `on-b` (same session, ticks frozen) | **A/A floor**: in-session temporal noise / frame-selection floor per ROI and full frame. Any other pair not clearly above this is not credibly visible. |
| `rr-off` vs `on` | Ray Regeneration changes the resolved image: should reduce grain/smear without softening edges. Look at wall-ROI MAE and HF, masks raw/hand/resolved. |
| `nrc-off` vs `on` | Radiance Caching contributes indirect light: check wall/floor luma shift, coloured bleed; a large darkening/brightening (>|3 pp| in wall ROI) triggers a neutral inspect-for-black-lift observation. |
| `rt-off` vs `on` (hybrid) | RT sun shadows + hand/RR + NRC stack's total contribution; shadow contact/definition. |
| `pt-off` vs `on` (ultimate) | The path-traced GI/specular/reflection contribution: full-frame and stage differences, then human check of wool bleed, specular, pool/glass reflections, emissives. Must be above the A/A floor. |
| `native-aa` vs `on` (hybrid) | FSR4 Quality (67%) vs Native AA (100%) sharpness/noise trade-off; HF/grad deltas + human edge/HUD check. |
| `fg-off` vs `on` | FG off vs on: row fps delta is rendered fps only; diag FG stats show presented/generated counts and uplift. |
| `hdr-off` vs `on` | SDR control: PNGs are decoded to SDR by the present dump, so deltas should be small; the real HDR check is diag `fmt=24 hdr=1` + on-display review. |
| `all-off` vs `on` | Total shipped feature + FSR4-geometry effect; not a substitute for the per-feature pairs. |

No automated threshold declares a win; thresholds only flag gaps/caveats. `run.json` also stores
neutral observations (e.g. "wall ROI MAE 0.00xx, ratio to A/A floor x.x") that the user reads.

### 5.4 Sharpness / noise / colour metrics

* **Sharpness**: `grad_mean` = mean absolute horizontal/vertical luma gradient /255; `hf_rms` =
  RMS of luma minus Gaussian-blurred (radius 1.5) luma /255. Higher = sharper **or** noisier, so
  always read with `on/on-b` noise floor and visually.
* **Noise / temporal stability**: A/A pair MAE/RMS/p95/p99 per ROI + full frame; mask series spread
  across the 5 steady-state samples.
* **Colour / tonemapping**: luma mean/std/p01/p50/p99, clipped-dark fraction (luma <=5) and
  clipped-bright fraction (luma >=250), saturation mean, RGB channel means; ablation Δsaturation and
  Δluma. HDR is judged from diag + live display, never from a PNG alone.

### 5.5 DX12 Ultimate feature visibility criteria (see rubric table for full wording)

| Feature | Required evidence in this showroom | Not accepted as evidence |
|---|---|---|
| DXR 1.1 | `rt-shadow ok` dispatch line; ultimate also path-trace line; caps gate log `dxr=1.1`; ablation delta above A/A floor | adapter name, spec sheet, or "it uses D3D12" |
| Mesh shaders | none in shipped build - **capability probed only**, N/A | `mesh=1` caps line alone, or "DX12 Ultimate means mesh shaders" |
| VRS | none in shipped build - **capability probed only**, N/A | `vrs=1` caps line alone |
| HDR10 | diag `fmt=24 hdr=1` + PQ/P2020; UTF/user live check at paper white 203; contrast/highlight/banding review | SDR PNG looking nice; Windows HDR "on" without diag |
| Temporal stability | A/A (ticks frozen) ROI/full MAE + user motion check; RR/NRC/path-trace ablations vs floor | a single still without repeat or motion check |
| GI / specular | ultimate `pt-off` delta > A/A floor; visible coloured bleed on red/blue walls, specular on quartz/ice/polished, reflections in pool/glass; `rt_path_trace=1`; human sign-off | hybrid NRC alone; `rtx_reflections` probe counts without a visible composite |
| Water / glass / emissive | stage + waterline contact sheets at 1440p; pool/glass reflections, glowstone/lantern lighting, clean edges; human sign-off | vanilla water looking blue; glass being present but opaque; claiming RT reflections when `rtx_reflections=0` |
| RR / NRC / FSR4 / FG | diag mechanism lines + rr-off/nrc-off/native-aa/fg-off ablations + A/A floor + diag FSR src/out + FG uplift | "all features are on" without mechanism lines or visible effect |

---

## 6. Commands

Run from the worktree root (PowerShell). `bench.ps1` is the only benchmark entrypoint. Hold the
client lease / use the factory instance exactly as for any client lane; the showroom never launches
anything itself except through `bench.ps1`.

```powershell
# 0. What will run / availability (no client, cheap)
python scripts\showroom.py selftest                     # offline synthetic self-test
python scripts\showroom.py plan                         # hybrid: all accepted by this checkout
python scripts\showroom.py plan --manifest bench\showroom\showroom-1440p-ultimate.json
#   -> "AVAILABILITY: UNAVAILABLE ... live profile key 'rt_path_trace' is not accepted" today
python scripts\showroom.py materialize                  # write bench\showroom\scenarios\hybrid\*.json
python scripts\showroom.py materialize --manifest bench\showroom\showroom-1440p-ultimate.json
```

### 6.1 Hybrid fallback - final 1440p all-on + toggles (runs today)

```powershell
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p.json `
  --run-id showroom-1440p-hybrid `
  --instance-id DX12-26.4-factory --pid-scoped
```

Notes:

* Omit `--no-build` on the first launch so `bench.ps1` builds/deploys through the normal path; the
  runner adds `-NoBuild` to every later launch automatically (pass `--build-every-launch` to
  rebuild each time, `--no-build` if you already built and deployed). `--dll-path
  renderer\out\dx12_mc.dll` forwards `-DllPath`; `--instance-id` forwards `-InstanceId`; with
  `--pid-scoped` the runner creates `factory\tmp\<tag>-state.json` and passes `-ClientStateFile`.
* It calls, per launch: `scripts\bench.ps1 -Mode matrix -Scenarios <run>/scenarios/<launch>.json
  -Tag <run-id>-<launch> -WinWidth 2560 -WinHeight 1440 -MaxFps 240 -NoReport -TimeoutSec 900
  -Overrides "<latched>" [-NoBuild] [-DllPath ...] [-InstanceId ...] [-PidScoped -ClientStateFile ...]`.
* 27 rows (3 poses x [on, on-b, rr-off, nrc-off, rt-off, fg-off, hdr-off, native-aa, all-off]) at
  warm-up 600 / 5 samples. `--poses courtyard,sky` or `--launches allon` shortens a run; `--warmup
  1200` / `--samples 5` override. A full run is ~5 launches x (launch + world load) + 27 rows -
  expect several minutes, not seconds.
* The runner writes `bench\showroom\runs\showroom-1440p-hybrid\report.md` (+ `run.json`,
  `contact.png`, `contact-<pose>.png`, `blind-courtyard.png`, diag, logs). Exit code 0 only when
  `mechanical_ok`; otherwise 1 with the gap list. Re-run the report offline at any time:
  `python scripts\showroom.py report --run-dir bench\showroom\runs\showroom-1440p-hybrid`.
* `bench.ps1` leaves `options.txt maxFps` at 240 (it does not restore maxFps); restore it yourself
  if the owner plays afterwards. It restores the shipped profile and `inactivityFpsLimit`.

### 6.2 Ultimate path-traced target (Stage-C eight: four-signal RR + PBR values + water/glass entry/exit multi-bounce-TIR transport + history preview; `rt_path_trace=1` wired, runnable)

```powershell
# Stage-C eight: four-signal RR + PBR values + water/glass entry/exit multi-bounce-TIR transport + history preview: rt_path_trace=1 dispatches the DXR prototype; the preview
# preserves the hybrid texture/entity/water carrier and modulates it with path-traced diffuse,
# indirect/local-light and specular signals. Full RR consumption/materials/entities remain
# Stage-C work. Maturity is stage-c8-multibounce-tir-preview; COMPLETE is a mechanical capture gate, not a
# full-Remix-parity claim.
$env:DX12_RT_COMPOSITE = "1"        # optional: res-rt-options opt-in, only after it is merged
python scripts\showroom.py run `
  --manifest bench\showroom\showroom-1440p-ultimate.json `
  --run-id showroom-1440p-ultimate `
  --instance-id DX12-26.4-factory --pid-scoped
```

What must be true before the ultimate suite can report COMPLETE:

1. `Dx12BenchEntrypoint.java` accepts the live key `rt_path_trace` (and `Dx12Config` applies it;
   `plan` / preflight says "all manifest keys are accepted"). Done in Stage A.
2. The all-on launch logs a diag line matching `required_diag.path_trace`
   (`\[rt-path-trace\] dispatch ok:`) and `effectiveConfig.rt_path_trace == 1` on every ultimate
   all-on row.
3. Every capture is 2560x1440 and complete; diag mechanism lines for FSR4, rt-shadow, RR, NRC, FG and
   HDR10 fmt=24 hdr=1 are present; off launches behave.
4. Median rendered fps of the all-on rows is >= 60 at 2560x1440 with MaxFps 240 not binding.
5. User review signed. Until all of these hold the report is INCOMPLETE and no path-traced claim may
   be made.

The suite is now runnable without `--allow-unavailable`. An older DLL/checkout that does not accept
the key still refuses preflight; do not interpret an `--allow-unavailable` probe as an ultimate
capture. Mechanical COMPLETE does not close the Stage-C gaps documented in
`docs/PATH-TRACE-STAGE-C-2026-12-14.md` (and the Stage-A wiring record).

### 6.3 Manual one-launch commands (equivalent, for a targeted re-run)

`<run>` is a directory containing the materialized scenarios; `<tag>` must be unique (bench clears
artifacts per tag). These are the exact shapes the runner issues:

```powershell
# hybrid all-on launch: on, on-b, rr-off, nrc-off, rt-off at 1440p
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\scripts\bench.ps1 -Mode matrix `
  -Scenarios <run>\scenarios\allon.json -Tag hyv-allon -WinWidth 2560 -WinHeight 1440 `
  -MaxFps 240 -NoReport -Overrides "amd_fg=1;hdr=1" -NoBuild -DllPath renderer\out\dx12_mc.dll `
  -InstanceId DX12-26.4-factory -PidScoped -ClientStateFile factory\tmp\hyv-allon-state.json

# FG off (startup-latched)
... -Scenarios <run>\scenarios\fg-off.json -Tag hyv-fgoff ... -Overrides "amd_fg=0;hdr=1" ...
# HDR off / SDR control (startup-latched)
... -Scenarios <run>\scenarios\hdr-off.json -Tag hyv-hdroff ... -Overrides "amd_fg=1;hdr=0" ...
# FSR4 Native AA (render_scale 100, startup/launch-latched)
... -Scenarios <run>\scenarios\native-aa.json -Tag hyv-aa ... -Overrides "amd_fg=1;hdr=1;render_scale=100" ...
# all-off control (no RT/RR/NRC, no FG, SDR, FSR4 Native AA 1:1)
... -Scenarios <run>\scenarios\all-off.json -Tag hyv-off ... -Overrides "amd_fg=0;hdr=0;render_scale=100" ...
```

RR off / NRC off / RT-stack off are in-session rows in `allon.json` (`rt_denoise=0`, `rt_nrc=0`,
`rt_shadows=0 + rt_denoise=0 + rt_hand_denoise=0 + rt_nrc=0`). Never try to ablate `amd_fg`, `hdr` or
`render_scale` with a row override - it will not change the created swapchain and yields a
misleading `effectiveConfig`. `rt_path_trace=1` is NOT a `-Overrides` key and is rejected there; it
is a live row key once wired.

### 6.4 Report-only / rerun report

```powershell
python scripts\showroom.py report --run-dir bench\showroom\runs\<run-id>
python scripts\showroom.py selftest          # synthetic rows/images/diag; no client/GPU
```

---

## 7. Contact-sheet and report format

`report.md` sections: (1) launches actually executed incl. latched overrides/exit/rows/surface,
suite target checks, required mechanisms; (2) mechanism evidence table + experimental/path-trace
selector counts; (3) captured rows (fps rendered, mask raw/hand/resolved, luma, HF, sat, capture
size, flag counts); (4) per-pose objective deltas vs all-on; (5) A/A repeat floor; (6) mechanical
gaps; (7) caveats + neutral numeric observations; (8) external reference table (with why not
controlled); (9) rubric incl. DX12 Ultimate feature table + blind key + **User review block**;
(10) artifacts. `run.json` carries all numbers, pair/ROI deltas, blind key, target/required checks,
preflight and gaps for machine consumption.

Contact sheets (Pillow, labels drawn by the script):

* `contact.png` - rows = poses, columns = every captured state in canonical order; each tile shows
  `pose / state`, rendered fps, luma, HF RMS / grad, wall-ROI MAE vs all-on and the A/A floor where
  available, mask raw/hand/resolved means, gap/caveat counts. Missing captures are drawn as
  `MISSING CAPTURE` - never silently omitted.
* `contact-<pose>.png` - one larger (640x360) sheet per pose with the same labels.
* `blind-<primaryPose>.png` - **blind A/B** for the primary pose (`courtyard` in hybrid, `stage` in
  ultimate): for each comparator state a pair of tiles labelled only **A** / **B**, order chosen by
  SHA-256(runId|pose|state)-seeded RNG. Mapping is in `run.json.blind_ab` and in report.md section 9
  under "do not read until after choosing". Review the blind sheet first, record choices in the User
  review block, then reveal the key.

Everything in a run dir is reproducible: `manifest.json`, `plan.json`, `scenarios/`, exact commands
in `launches.json`, raw harness rows in `rows-<launch>.jsonl`, appended diag in `diag/<launch>.log`.

---

## 8. Candid rubric for "better than RTX Remix"

The full text lives in `bench/showroom/rubric.json` and is rendered into every report. The short,
uncomfortable truths:

* **Default verdict: NO CLAIM.** Automatic metrics are evidence inputs; the blind sheet and review
  block exist so a human, not the agent, makes the preference call.
* **Gates**: G0 mechanically complete + target checks; G1 mechanism evidence (incl. DX12 Ultimate
  table and ultimate path-trace line); G2 user review signed; G3 scope honesty (suite, build, GPU,
  driver, resolution, render_scale, ticks, comparison, axis).
* **Axes (weights)**: scene composition (10), feature visibility incl. DX12 Ultimate (15), RT
  fidelity vs Remix's path tracer (15), temporal stability/noise/ghosting (15), sharpness/upscaling
  (10), colour/tonemapping/HDR10 (10), water/glass/emissive/cloud/foliage (10), performance >=60
  target (10), scoped user preference (5). The weights guide attention; they do not override gates.
* **What could legitimately count as "better"**: for a **COMPLETE ultimate suite** only, after user
  review, a scoped statement such as "for Minecraft Java 26.4 Fabric/Realms on an RX 9070 XT at
  2560x1440 with render_scale 67, this path-traced experience is preferable to the available Remix
  alternative because ...". Even then it is a preference + evidence statement with named conditions,
  never a universal "looks better" claim: Remix's world/materials/RTX hardware path is different.
* **What cannot count**:
  * Hybrid captures claiming path-traced GI/reflections or overall visual superiority over Remix.
  * A report marked UNAVAILABLE/INCOMPLETE for the ultimate suite (missing `rt_path_trace`, missing
    path-trace diag, any gap, median rendered fps < 60, missing user review).
  * Mesh shaders/VRS capability probes as wins; HDR judged from PNGs; DXR inferred from the GPU name.
  * Vanilla water/glass presence as RT reflections/transmission; NRC's additive lift or a denoiser's
    smear as "GI quality" without the ablation vs the A/A floor and human sign-off.
  * External reference stills/trailers compared pixel-wise to our FrozenAB2 frames; the community
    AMD Remix run's author-reported ~59 fps at 4K Performance as a 1440p result.
* **What Redstone can honestly win on today**: native D3D12/Rust on AMD RDNA4 with no NVIDIA runtime
  or spoofing stack; Minecraft Java 26.4 Fabric / Realms-compatible client; HDR10 + FSR4 + FG + RR + NRC
  integrated on AMD; likely performance headroom vs a community-spoofed Remix (must be measured, not
  assumed); and preservation of the vanilla look. Those are **integration/fit wins**, not visual
  superiority over path tracing.
* **What Remix is expected to win**: path-traced GI, reflections/refraction, water/glass/emissive
  richness, LabPBR+`_sss` material response, authored showcase composition. Until a complete
  ultimate capture + review shows otherwise, say so plainly.

### What to compare against which external reference (and what not to)

| External reference | Compare in kind / expectation | Do NOT compare |
|---|---|---|
| Official RTX Remix for Minecraft beta (Java 1.21.1, RTX 30+) - [NVIDIA announcement](https://www.nvidia.com/en-my/geforce/news/remix-1-6-dlss-5-comfyui-2-0-minecraft-rtx-beta/), [GitHub](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft) | Full-path-traced baseline capability: multi-bounce GI colour bleed, reflections/refraction in water/glass, emissive/local lights, soft sun shadows; judge whether our **COMPLETE ultimate** stage/waterline frames show these effects cleanly; DLSS/FG as NVIDIA counterparts to FSR4/FG. | Pixel metrics or same-scene A/B: different Minecraft version (1.21.1 vs 26.4), world, materials, GPU vendor and API path. Hybrid captures may not be entered here for GI/reflections. |
| RTX Remix Materials 0.61.0 (64x LabPBR + `_sss`) and Showcase World v0.11.2 (BlockWorks "NVIDIA RTX Demo") - release assets [v0.1.1](https://github.com/NVIDIAGameWorks/rtx-remix-minecraft/releases/tag/v0.1.1) | Material/PBR expectations: normal-map relief catching light, roughness/metal specular shape, edge emission, subsurface foliage; composition quality of an authored showcase. Use public NVIDIA/CurseForge media as look reference only (not redistributed here). | Loading the 1.21.1 pack into 26.4 (`rtx_remix` rule paths / `_sss` not verified in our client); comparing our FrozenAB2 stage to their authored world as if same difficulty. |
| Minecraft RTX / Bedrock (Windows) - official Marketplace RTX maps and NVIDIA HD Decorative/HD Foundational, third-party Muddle RTX/RazzleCore RTX (2020) - [Minecraft Wiki](https://minecraft.wiki/w/Ray_Tracing), [NVIDIA 2020](https://www.nvidia.com/en-us/geforce/news/minecraft-with-rtx-beta-out-now-download-play/), [Microsoft Learn PBR](https://learn.microsoft.com/en-us/minecraft/creator/documents/rtxpbrintro?view=minecraft-bedrock-stable) | Effect expectations only: volumetric fog/light shafts, caustics, water/glass refraction, emissive light, PBR blocks. A reminder of what a different engine exposes. | Treating it as RTX Remix, as Java, or as pack-compatible with our showroom. MER texture sets != LabPBR sidecars. |
| Community Java 26.3 Remix fork + AMD patch - [fork](https://github.com/kazumasa200/rtx-remix-minecraft-26-3), [AMD patch](https://github.com/TheAutomatic/rtx-remix-minecraft-amd-patch), [our experiment record](remix-amd-26.3-report.md) | The closest AMD-native Remix look reference on this machine: full path tracing, physical sky/clouds per fork README; our own 1440p record found residual grain/smear and scanlines, so it is not a clean gold image. Use its reported ~59 fps at **4K DLSS Performance** only as context. | Calling the fork supported/first-party; comparing its 4K author numbers to our 1440p rows, or assuming our frames are cleaner without A/A + user review. |
| AMD FSR Redstone docs ([GPUOpen](https://gpuopen.com/learn/amd-fsr-redstone-developers-neural-rendering/)) | Feature definitions only: FSR4 upscaling, FSR FG, RR denoiser, NRC radiance caching optimised for RDNA4. | Treating these SDK features as path-traced GI/reflections or as a Remix parity claim. |

No third-party screenshots, packs, or media are copied into this repo; only URLs and metadata are
recorded in [`bench/showroom/references.json`](../bench/showroom/references.json).

### User review step (required, done by the user - not an agent)

1. Open `report.md`; confirm the suite line and that mechanical gates say COMPLETE with 0 gaps. If
   ultimate is UNAVAILABLE/INCOMPLETE, stop: review hybrid only as a labelled fallback.
2. View `contact.png` and every `contact-<pose>.png` at full resolution. For ultimate, verify the
   stage really contains pool, glass pavilion, glowstone/lanterns, red/blue wool, quartz and ice; look
   for rejected stage commands in the logs.
3. View `blind-<primaryPose>.png` before reading the key; choose A/B/tie per pair; note artifacts.
4. Reveal the blind key; record wins/ties.
5. Review the DX12 Ultimate feature table: DXR evidenced; mesh shaders/VRS N/A; HDR diag fmt=24
   hdr=1; temporal A/A numbers read with the stills.
6. On the HDR display with Windows HDR on, run/observe one all-on row; check HDR10 present mode and
   paper-white 203; judge banding, highlights, colour live (the PNG cannot carry HDR).
7. Play 2-3 minutes in-world: temporal shimmer, ghosting, path-trace/RR noise, FG pacing, input
   responsiveness; view GI colour bleed, specular, pool/glass reflections and emissive lights.
8. Score each axis 1-5 for this suite and for the named external reference separately; write scope.
9. Only then write a scoped verdict. The allowed general claim requires a COMPLETE ultimate suite
   and blind user review; hybrid never qualifies. Default remains NO CLAIM.

---

## 9. What is actually available today (no overclaiming)

* **No client/GPU captures were produced for this work.** The lead runs final captures. Everything
  in sections 4-8 is design + tested tooling, not a screenshot result.
* **Hybrid suite**: preflight says all manifest keys are accepted by the current
  `Dx12BenchEntrypoint` (`hud_native rt_shadows rt_samples rt_sun_angle rt_denoise rt_hand_denoise
  rt_shadow_strength rt_nrc rt_lighting rtx_lights rtx_sky rtx_reflections`) and `bench.ps1`
  `-Overrides` (`amd_fg hdr render_scale ...`). It is runnable with the command in 6.1 once a built
  DLL/jar and the factory instance are available.
* **Ultimate suite - Stage-C eight: four-signal RR + PBR values + water/glass entry/exit multi-bounce-TIR transport + history preview, now runnable**: `rt_path_trace` is accepted by
  `Dx12BenchEntrypoint.java`/`Dx12Config`, and the default-off path is wired through
  `Dx12RtShadowDriver` -> `Dx12Native.dx12RtDispatchPathTrace` -> `redstone_rt::path_trace` into the
  four RGBA16F signals on the existing main/water TLASes. A Stage-C eight: four-signal RR + PBR values + water/glass entry/exit multi-bounce-TIR transport + history preview
  keeps the hybrid world-colour carrier (textures, entities, water, sky) and uses the four
  path-traced signals for exposure-calibrated diffuse gain, bounded coloured-GI tint, ambient
  fill and specular highlights, fixing the grey/dark Stage-A replacement. **Full AMD RR
  consumption of the four signals, per-hit LabPBR textures/materials baked into ray hits,
  entities/particles in the TLAS, water refraction and final BRDF are not done yet.** Mechanical COMPLETE
  requires the exact `[rt-path-trace] dispatch ok:` diag line and all-on median rendered fps >= 60
  at 2560x1440; it certifies capture/completeness of those gates, not full Remix-class visual
  completeness. See `docs/PATH-TRACE-STAGE-C-2026-12-14.md` (and the Stage-A wiring record).
* **Hybrid is what the shipped profile actually is**: RT sun-cone shadows, hand/RR denoise, NRC
  sun/ambient cache, FSR4 upscale, FG, HDR10 auto. RT lighting, block lights, physical sky and RT
  reflections are experimental/default-off; `rtx_reflections` is a probe-phase pass without a
  finished composite. The existing `rt_lighting` radiance path is experimental and the perf audit
  calls the canonical baseline's 120-frame warm-up insufficient for NRC/RR steady state; that is
  why this showroom defaults to 600/900-frame warm-up, MaxFps 240 and A/A repeats.
* **Existing 1440p evidence is thin**: `docs/STATUS.md` quotes 118.49 fps all-on at 2560x1440 from a
  one-row smoke run with `capture=false`, empty mask series and "no mask texture available"
  warnings; the row does not record `MaxFps` and the harness default is 120, so it cannot be read
  as an uncapped throughput result. It is launch proof, not a showroom capture or a performance
  verdict. This showroom exists to replace that gap with real 2560x1440 PNGs, a
  named config per row, mechanism lines, A/A floors and ablations.
* **Self-test evidence** (offline, no client/GPU): `python scripts/showroom.py selftest` builds
  synthetic rows/images/diag logs for an all-on launch + FG-off launch, runs the full report path
  (metrics, pairs, A/A, contact sheet, blind sheet, report text), asserts `mechanical_ok`, checks the
  NRC-off luma shift, runs a negative control (removed capture -> `capture_missing` +
  `capture_not_ok`, `mechanical_ok=false`), and unit-checks the diag regexes (2560x1440 formats,
  RR provider, FG uplift 2.10x, NRC, HDR fmt=24). Output in this worktree: `SELFTEST OK`.
* **First-capture risks**: the new `stage` pose and its ~25 commands have never been rendered in
  this checkout (no client launch allowed here). If a block id/command or the geometry is wrong,
  the stage capture will look wrong or the log will show a rejected command; fix the manifest and
  re-run. `stage`/`waterline` have no ROI boxes yet; add normalized boxes after the first good
  capture if automated ROI metrics are wanted there. Ultimate's `required_diag` regex is broad
  pending the actual diag tag (now tightened to `[rt-path-trace] dispatch ok:` for ultimate).
  `bench.ps1` leaves `maxFps` at 240 after a run. The `DX12_RT_COMPOSITE` env opt-in is only useful
  after res-rt-options merges and is not required for hybrid.

## 10. Open items for the lead

1. Run the now-runnable ultimate Stage-C materials-slice suite (1440p, `rt_path_trace=1`) and inspect mechanical
   gaps plus `pt-off` vs `on` deltas. Do not describe its COMPLETE as full path-traced Remix parity:
   the four signals are not yet RR-consumed and materials/entities/water are Stage-C work.
2. Run the hybrid suite final captures at 1440p all-on on the RX 9070 XT with Windows HDR on (check
   diag fmt=24 hdr=1); review `contact.png`, `contact-*.png`, `blind-courtyard.png`, the report gaps
   and the user review block. The lead/owner is the reviewer; agent visual judgment is advisory.
3. After the first ultimate capture: validate the stage geometry/commands, add ROI boxes for stage
   and waterline, and check median rendered fps >= 60 (if below 60, tune/reduce render_scale or
   path-trace cost, record it as a gap - do not lower MaxFps/raise cap to hide it; MaxFps 240 is
   already non-binding).
4. Only after a COMPLETE ultimate run + signed user review may a scoped "better than Remix"
   statement be considered. Anything less stays a hybrid fallback report with **NO CLAIM**.
