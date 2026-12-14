# PRODUCT.md — What we are building

**Status: owner-approved 2026-12-13 for platform and Rust direction.** Public name, v1 scope and AMD
DLL distribution remain open (§10). This file is the single source of truth; the product statements in
`README.md`, `AGENTS.md` and `docs/STRATEGY-REALMS-AMD-REMIX-LOOK.md` are reduced to links to this file.

Public name: **Redstone Renderer** (owner decision 2026-12-14; internal id/package retained). It collides with
Minecraft's redstone mechanic and with AMD's "Redstone" codename, so any public release carries a
"not affiliated with AMD" note and may switch to a neutral public name.

## 0. Owner decisions (2026-12-13)

1. **Platform: confirmed.** Official Minecraft Java 26.4 + Fabric + Realms + existing mods is a hard
   requirement. No standalone client, no Horizon base.
2. **Native migration: full big-bang freeze-and-rewrite in Rust.** The W7 cutover is prepared as a
   merge candidate (2026-12-14, `swarm/w7-final`, the final refresh onto current main
   `redstone-render` @ `b6f00dc`, successor of `swarm/w7-refresh`/`swarm/w7-merge`): the C++
   renderer is deleted from the working
   tree and remains only at tag `cpp-reference-2026-12-13` as provenance/oracle. There is no
   dual-implementation shim and no long-lived C++ fallback; one small C++ translation unit
   (`renderer/crates/ffx/shim/ffx_guard.cpp`, an MSVC `__try/__except` boundary) is compiled into
   the Rust DLL and is covered by [`FFX-SEH-WAIVER-2026-12-14.md`](FFX-SEH-WAIVER-2026-12-14.md)
   with CPU proof; owner sign-off on that waiver is still open.
   Completion (merge to `main`) waits on the owner gates in `docs/W7-CUTOVER-PLAN.md`.
   The native tree is Rust; the Java adapter stays (Minecraft is Java).
3. **Hardware: RDNA4 only** with the AMD FidelityFX "Redstone" SDK. No NVIDIA/NGX/DLSS/DLSS-G/Reflex,
   no Intel XeSS. Non-RDNA4 GPUs are unsupported on this product line (clear unsupported message, not
   a fallback renderer).
4. Open: public name, v1 scope, AMD signed-DLL distribution.

---

## 1. One paragraph

Redstone Renderer is the **AMD-native graphics stack for Minecraft: Java Edition**. It is a client-side
Fabric mod that swaps the official 26.4 client's GPU backend for our own native D3D12 renderer through
Mojang's `renderpearl` abstraction, and implements the full AMD FidelityFX "Redstone" stack — FSR 4
upscaling, Frame Generation, Ray Regeneration and Radiance Caching — plus our own hardware ray-traced
lighting (sun shadows, reflections, GI, physical sky) and LabPBR materials. The real Java client stays:
vanilla worlds, Realms, saves, gameplay and the Fabric mod ecosystem are inherited, not rebuilt. It is
**not** a client rewrite, **not** a Bedrock/RTX port, **not** a shader pack and **not** an NVIDIA
product.

## 2. Platform decisions (and why)

| Decision | Choice | Why |
|---|---|---|
| Client | Official Minecraft: Java Edition 26.4 | Realms, saves, auth and Fabric mods come for free. A third-party client forfeits all four (Horizon evidence: 26.3-only, own mod system, no Fabric, Realms greyed out). |
| Loader | Fabric | The supported way to add a RenderPearl backend + mixins to the official client. Not required by "DirectXmod"; required by Minecraft. |
| Renderer seam | Mojang `com.mojang.renderpearl.*` / `GpuBackend` | Mojang's own backend abstraction (OpenGL + Vulkan backends ship in 26.3+). Adding a backend is the intended extension point; replacing the renderer wholesale (VulkanMod) or intercepting GL (APIRender) is not. |
| Graphics API | **D3D12 primary**, no Vulkan rewrite now | FSR SDK 2.4's signed binaries include `denoiser_dx12` and `radiancecache_dx12` **only for DX12**. Ray Regeneration + Radiance Caching — our differentiator — are DX12-only today. Upscaling/FG also exist on Vulkan, but a Vulkan rewrite would forfeit RR/NRC. |
| Java/native split | Keep. Java adapter (thin) + native renderer | Minecraft is Java; world/entities/UI/network are vanilla. The adapter is the unavoidable price of the official client; the renderer is the product. |
| Third-party base | None at runtime | The repo is a **source-level port** of DirectXmod (Apache-2.0, upstream `366862732/DirectXmod`; the URL in our LICENSE is dead). There is no registry dependency and nothing external loads. We already own this tree. Do not blind-sync upstream: it vendors the NGX SDK/Voxy and is alleged to contain game source. |
| Horizon client | Rejected as a base; design reference only | Rust but 26.3-only, wgpu/Vulkan-first (DX12 is a fallback backend, not a hand-written one), own mod system (no Fabric), Realms disabled, no third-party renderer plug-in. |
| Distribution | Fabric mod jar + native DLL + AMD signed DLLs | AMD binaries are not committed today and are loaded at runtime; licence allows binary redistribution with notices, but whether we bundle or fetch them is an owner decision (§10). |

The closest existing work is **Radiance/MCVR** (Vulkan C++ + Fabric, RT + FSR/DLSS, 26.x in progress) and
**Illusion/DXRMC** (D3D12 C++/FFM on NeoForge 26.3, FSR Redstone 2.3, experimental). Neither is a
superset of this product: no project found does an **RDNA-native, RR+NRC, Fabric, 26.4** renderer.
That is the differentiator.

## 3. Target user and supported systems

* Windows 11 x64 with an AMD **RDNA 4** GPU (Radeon RX 9000 series or Radeon AI PRO R9700) and
  the AMD FidelityFX SDK 2.4 runtime. **RDNA4 only** (§0.3): every other GPU — RDNA 1/2/3,
  NVIDIA, Intel, WARP — is refused with an explicit unsupported-GPU message before the renderer
  starts; there is no OpenGL/Vulkan fallback renderer (porting-manifest tier R0). The single
  override, `DX12_ALLOW_UNSUPPORTED_ADAPTER=1`, exists for the frozen-oracle/parity lane and
  offscreen probes; it is not a supported configuration.
* Minecraft Java **26.4**, Fabric Loader 0.20.1, Fabric API 0.169.2+26.4, JDK 25.
* Realms with friends is a first-class use case; singleplayer and normal Fabric modpacks work.
  Client-only: no server component, no Realms/server behaviour change.
* Optional HDR10 display (HDR10 auto is already implemented).

## 4. Product promise for v1

1. **One install, one settings screen.** Jar + DLL + AMD signed DLLs; an AMD-focused settings UI with
   presets (Quality / Balanced / Performance / Compatibility) and an Advanced fold-out. No inert
   NVIDIA/Intel controls, no Chinese warning text, no missing menu classes.
2. **All AMD Redstone features available**: FSR 4 upscaling, Frame Generation, Ray Regeneration,
   Radiance Caching. Default preset must not ship known artifacts (today's clean profile is RR/NRC off;
   "all-on" still has the NRC veil and RR pop-in — see `docs/archive/ARTIFACTS-2026-12-10.md`).
   **Owner waiver 2026-12-14:** v1 ships all-on by default despite these known artifacts; see
   `docs/OWNER-DECISIONS.md` D2/D3. This clause is waived for v1, not treated as satisfied.
3. **Natural Minecraft look.** RT shadows, reflections, GI, physical sky and LabPBR materials used to
   deepen the vanilla art direction — not a photoreal conversion, not a texture-pack look. Adopt the
   LabPBR standard so existing PBR packs work; do not invent a material format.
4. **Performance**: no regression against the committed baseline; all-on target is ≥60 fps at 1440p on
   an RX 9070 XT (today: ~74 fps mean, 1280x720, render_scale 67, all-on; ~119.5 all-off). Measure, do
   not claim.
5. **Stability**: 10-minute soak with 0 device removals/hangs/crashes; clean install/uninstall; the
   user's save is never touched.
6. **One canonical benchmark** (`scripts/bench.ps1`, unversioned) and one committed baseline.

## 5. RTX feature parity ladder

| RTX Minecraft / Remix capability | Our equivalent | Status today |
|---|---|---|
| RT sun shadows | DXR sun-cone shadows + Ray Regeneration denoise | Shipped (RR on) |
| RT ambient occlusion / GI | NRC/RTGI radiance path | Experimental; all-on, artifact-prone (CASE-0002) |
| RT reflections | Water/glass reflection pass | Implemented, default off; glass path incomplete |
| PBR materials | LabPBR `_n`/`_s` ingestion (no authoring) | Experimental; consumer landed, gated |
| Neural denoiser | FSR Ray Regeneration (+ hand denoiser) | Shipped |
| Upscaling | FSR 4 | Shipped |
| Frame generation | FSR Frame Generation | Shipped |
| HDR output | HDR10 auto (PQ / Rec.2020) | Shipped |
| Physical sky/atmosphere | `rtx_sky` (Rayleigh/Mie) | Scaffolded, default off |
| Per-object motion vectors | Camera-only today | Missing — prerequisite for RR/FG quality |
| RT entities/particles/held items | Terrain TLAS only | Missing |
| Water waves / caustics | Water mask + reflections | Partial |

v1 = make the current feature set stable and playable at one preset. v1.x = LabPBR, physical sky,
reflections. v2 = real radiance/GI, per-object MVs, entity RT.

**Honest ceiling:** feature parity with RTX Minecraft on Java is achievable; pixel parity with RTX Remix
is not promised. Remix's image quality leans on NVIDIA-only DLSS Ray Reconstruction/NRD/NRC; on AMD we
use FSR RR/RC (one of which is still a technical preview) and a host renderer we do not fully own.

## 6. Non-goals (do not spend time here)

* NVIDIA DLSS/NGX/DLSS-G/Reflex/RTX Remix runtime. **Remove NGX from the build**: it is a hard build
  dependency today (CMake `FATAL_ERROR` without the SDK), 1,878 native LOC + 344 Java lines. The shared
  depth/motion-vector capture inside `ngx_dlss_render.*` is AMD infrastructure — extract it and rename
  (e.g. `frame_capture.*`), then delete the DLSS/XeSS paths.
* Intel XeSS (521 native LOC + UI); not the target.
* Standalone client / Horizon base (no Realms, no Fabric, 26.3-only, no renderer plug-in).
* Server-side changes; Realms stays client-only.
* Custom shader-pack loader (Iris owns that niche; interoperate via LabPBR only).
* Chunk meshing/LOD/occlusion rewriting (Sodium owns it; keep the current LOD work, do not fork).
* Rebuilding upscaling/FG plumbing from scratch: use AMD's signed DLLs and adopt integration patterns
  from MIT projects (FSR Reloaded, Salt's AA).
* A GLSL→HLSL translator replacement; the inherited shader chain stays until a proven DXC-based
  replacement lands with the Rust renderer.
* Supporting NVIDIA/Intel GPUs, multiple Minecraft versions, or multiple renderers in one tree.

## 7. Native rewrite: Rust decision and shape

**Decision: rewrite the entire native renderer in Rust as a greenfield project (owner choice,
2026-12-13), freeze the C++ renderer as a reference/oracle, and cut over when the Rust renderer passes
the factory gates.** The Java adapter stays; Minecraft is Java. "All Rust" means the entire native
side, not the mod. There is no shipped C++ fallback and no per-module dispatch shim: the Rust DLL
replaces `dx12_mc.dll` at the ABI level.

**One exception-boundary TU remains (waiver requested).** `renderer/crates/ffx/shim/ffx_guard.cpp`
(34 lines) is compiled by `cc` and statically linked into `dx12_mc.dll`: two `__try/__except`
wrappers around `ffxDispatch`/`ffxCreateContext`, because Rust cannot install an SEH frame on a Rust
function and the AMD provider access-violates on an invalid descriptor. It is not a renderer path, a
fallback or an ABI export; the DLL still exports 199 `Java_*` symbols. The alternatives (a Rust
vectored-exception-handler boundary, a guard thread, abort/process isolation, deletion), the CPU-only
proof tests and the risk register are in
[`FFX-SEH-WAIVER-2026-12-14.md`](FFX-SEH-WAIVER-2026-12-14.md). The waiver itself is an owner gate.

**Why Rust is worth it here:** ownership makes resource/fence lifetime explicit; `Send`/`Sync` catches
render-thread mistakes; enums make state/feature switches exhaustive; refactors are compiler-checked;
`unsafe` becomes a countable, reviewable surface; dependency and build hygiene is much better for
agentic work.

**What Rust does not fix (important):** this renderer's actual incidents were semantic contract bugs —
packed-vertex stride, SBT 64-byte alignment, reversed-Z sky sentinel, descriptor-table offsets,
`Height`-as-stride, foreign root signatures. Rust only catches those if we turn each contract into a
type/test (`StrideBytes`, `SbtAddress`, `SkyDepth`, descriptor-range builders) plus the existing harness
gates. The FFI/COM/FFX boundary stays `unsafe` either way. The rewrite is justified by long-term
maintainability and agent throughput, not by "the compiler will fix our D3D12 bugs".

**Target architecture**

```
Minecraft Java 26.4 official client
  └─ Fabric mod: renderpearl backend + mixins + settings UI   (Java, thin; Redstone Renderer identity)
       └─ stable JNI ABI v1 (199 exports, generated + CI symbol-diffed)
            └─ dx12_mc.dll  (Rust cdylib; same exports, same Java contract)
                 renderer/ workspace:
                   redstone-abi     JNI exports + boundary types
                   redstone-gpu     device, queues, heaps, PSO cache, barriers, copies, swapchain
                   redstone-passes  raster, HUD, blit, LOD, shader-pack bridge
                   redstone-rt      BLAS/TLAS, SBT, sun shadows, G-buffer, hand denoise, motion
                   redstone-ffx     FSR4, FG, Ray Regeneration, Radiance Caching (+ ffx-sys)
                   redstone-shaders HLSL compile/embed (DXC)
                   redstone-diag    file-sink logging, counters, validation/DRED
                   dx12host         offscreen GPU self-tests
```

* **Keep JNI v1 as the contract** (drop-in cdylib, same 197 natives/199 exports). The ABI is currently
  undocumented and drifted: docs say 173 exports; the tree has 197 natives / 199 exports and two orphan
  exports. Phase 0 generates the real ABI inventory, adjusts the Java declarations/orphans, and adds a
  CI symbol diff. FFM stays a later, independent option; it is not a prerequisite for the rewrite.
* **FFX is the hard part**: C++ inline helpers must be reimplemented (notably
  `ffxApiGetResourceDX12`, which contains the buffer-stride trap), and FFX leaves its root
  signature/descriptor heap bound — the `rebindOwnDrawState` discipline must be a must-call wrapper.
  Existing Rust bindings (`fidelityfx-rs` / `fsr-sdk-sys`) are at SDK 2.3; verify/regenerate for 2.4 or
  write a small `ffx-sys` + `extern "C"` shim TU.
* **Waves** (acceptance per wave): W0 freeze C++ + ABI contract + Rust scaffold + porting manifest →
  W1 pure leaves (math, 26.4 packed-vertex decode, config, diagnostics, descriptor/stride contract
  types) → W2 device/heaps/PSO/barriers/swapchain/surface → W3 raster/HUD/blit/LOD passes → W4 DXR/RT →
  W5 FFX (upscale → FG → RR → NRC) → W6 integration/parity/fix → W7 cutover: delete C++ and the C++
  build lane, one native tree (rehearsed on `swarm/w7-dryrun`, merge candidate on
  `swarm/w7-merge`, refreshed as `swarm/w7-refresh`, final candidate `swarm/w7-final` @ `9fa4e1f`
  (current main `b6f00dc` merged), 2026-12-14; `docs/W7-FINAL-CANDIDATE-2026-12-14.md`,
  `docs/W7-MERGE-CANDIDATE-2026-12-14.md`, `docs/W7-CUTOVER-2026-12-14.md`).
* **Verification is the bottleneck, not code generation.** The factory's unit tier is the inner loop;
  gfx/core tiers need the one GPU/client lease; differential C++/Rust captures and the 10-minute soak
  are the serious gates. This is why the "100 agents write the renderer" plan is not the right shape.

**Agent-swarm shape:** the DSH harness caps *concurrent* subagents at 8 in this profile; the API may
allow more, but the harness and the one-GPU/client lease are the real limits. The plan uses 8
concurrent writers per wave, 100+ scoped function/module tasks across waves, one ABI/integrator owner,
factory fixer/verifier cases, disjoint crate scopes and serialized GPU verification. Function-level
agents are used where a function is pure and its signature is fixed by the porting manifest;
state-machine modules are owned at module level because Rust's shared type system makes isolated
function rewrites merge-hostile.

**Tooling:** `windows` crate (raw D3D12 COM; wgpu cannot host FFX/RT), `jni` crate, DXC via
`hassle-rs`/`windows` DXC or `dxc.exe` in `build.rs`, `rust-analyzer`/SCIP/Glean, CodeQL Rust (GA),
clippy `-D warnings`, nextest, proptest, Miri/Kani for pure logic, cargo-deny/vet/semver-checks,
`#![forbid(unsafe_code)]` outside `ffi`/`ffx-sys`, and an unsafe-block budget in CI.

**Effort reality:** ~9–15 engineer-months to full parity is a defensible human estimate; the agent
swarm can compress calendar time only as far as verification allows. Big-bang meant there was no
partially shipped Rust renderer during the rewrite; the C++ tree remains in git at tag
`cpp-reference-2026-12-13` for provenance and tag-checkout A/B evidence, but is no longer in HEAD or
the build lane (W7).

## 8. Naming and standardization (the "one bench" rule)

1. **One bench**: `scripts/bench.ps1` — one harness, one spec (`docs/HARNESS.md`), one committed
   baseline. The deprecated single-pass wrapper was deleted and its v1 spec archived as
   `docs/archive/HARNESS-26.4.md`; the sweep covered `factory/cli.py`, its tests, scenarios, the s5
   scripts and every live doc (done 2026-12-13).
2. **Tools are unversioned**: `build-renderer.ps1`, `deploy.ps1` (Minecraft/Fabric versions come from
   `java-mod/gradle.properties`, not filenames). No `v1/v2/v3` suffixes except third-party SDK
   versions; history lives in git.
3. **One product identity**: mod id `redstonerender`, name "Redstone Renderer", jar
   `redstonerender-<version>.jar`, config `redstonerender.properties` (with one-time migration from
   `gl4dx12.properties`), asset/lang/mixin namespaces renamed. Remove `gl4dx12`, `DirectXmod`,
   `xgdt` branding from user-visible surfaces (§10 for naming).
4. **Docs**: one current doc per topic — `PRODUCT.md`, `ARCHITECTURE.md`, `STATUS.md`, `HARNESS.md`,
   `TESTING.md`, `NAMING.md`; dated evidence/reports under `docs/archive/`; no "V2" docs.
5. **Code**: delete `.bak` files (6 native, 12 Java), scratch shaders/asm, dead JNI exports, dead
   config keys; no patch-stack filenames (`jni_bridge_p33` etc. disappear with the Rust ABI); fix
   mojibake comments and the `fabric.mod.json` description; fix the declared-but-missing
   `ModMenuIntegration` entrypoint.
6. **Compliance**: fix `LICENSE`/`NOTICE` (upstream is Apache-2.0; reproduce notices, state changes,
   correct the dead `quantumaidasan` URL); reconcile repo MIT vs mod-metadata Apache-2.0; pin/archive
   the FSR SDK licence; never commit AMD binaries.
7. **Repo hygiene**: delete the 2,463 root PGMs (1.42 GB) and `dll-diag.log` (368 MB); prune 22 stale
   worktrees (`.agents/` 6.97 GB); clean bench artifacts (2.41 GB); target a workspace under ~1.5 GB
   with the tracked repo ~110 MB. Add `.gitignore` coverage for harness artifacts under a single
   `bench/_artifacts/` directory.

## 9. Immediate execution plan (Phase 0 — after sign-off)

0. Freeze C++ native feature work and tag the reference; publish this file + one canonical `STATUS.md`
   (today AGENTS says all-on is shipped, HANDOFF/ARTIFACTS say the playable profile is RR/NRC off — that
   contradiction is itself a bug).
1. Fix provenance/licensing and the `fabric.mod.json` metadata bugs.
2. Standardize the bench (`bench.ps1`), factory references, docs. Acceptance: factory `unit` pass;
   `gfx` pass on the factory client; no change to the baseline numbers.
3. Rebrand to the working identity with a one-time config migration; remove DLSS/XeSS controls from the
   Java config/UI so the AMD target has no inert switches. Acceptance: clean install opens the world.
4. Clean workspace/docs/worktrees as above. Acceptance: no tracked junk; `git status` clean; factory
   green.
5. Generate the ABI inventory + export-diff gate; create the `renderer/` Rust workspace, boundary
   types, DXC shader build and JNI stubs; build a no-op Rust `dx12_mc.dll` that loads in the client and
   logs. Acceptance: symbol set matches, title screen reached.
6. Write the W0 porting manifest (every C++ translation unit → target crate/module, dependencies,
   hazards, tests) and mirror it into factory cases/write scopes.
7. Start W1 in 8-agent waves; keep the frozen C++ renderer deployable for A/B until the Rust DLL is
   benchmarkable, then cut over (W7). The C++ tree is now tag-only.

Owner gates that remain yours: shipped defaults, visual quality, SDK/dependency changes, merge to main.

## 10. Open owner decisions

1. **Platform constraint — DECIDED 2026-12-13:** official Java + Fabric + Realms with existing mods is
   a hard requirement.
2. **Rust shape — DECIDED 2026-12-13:** full big-bang freeze-and-rewrite. C++ frozen as reference; no
   fallback/dispatch shim; Rust native tree from scratch. One MSVC-compiled SEH exception-boundary TU
   (`renderer/crates/ffx/shim/ffx_guard.cpp`) is the only C++ in the shipped DLL; its waiver is
   [`FFX-SEH-WAIVER-2026-12-14.md`](FFX-SEH-WAIVER-2026-12-14.md) and owner sign-off is still open.
3. **Name — final public name Redstone Renderer** (owner decision 2026-12-14; `redstonerender` id/package retained).
   A neutral public alias can still be published later without an internal rename.
4. **v1 scope — TBD.** Default: Rust parity with the current feature set and stability first; new
   RTX-look features after parity.
5. **AMD DLL distribution — TBD:** bundle the signed DLLs with notices for one-click install, or keep
   requiring the SDK download.

## 11. Evidence index

* Architecture/current state: `README.md`, `AGENTS.md`, `docs/STATUS.md`
* Product constraints: `docs/STRATEGY-REALMS-AMD-REMIX-LOOK.md`, `docs/RTX-REMIX-FEASIBILITY-2026-12-10.md`
* Remix gap: `docs/REMIX-ARCHITECTURE-PORT.md`
* Rust porting contracts: `renderer/README.md`, `renderer/docs/PORTING-MANIFEST.md`,
  `renderer/docs/ABI.md`, `renderer/docs/CONTRACTS.md`
* Bench: `docs/HARNESS.md`, `docs/BENCHMARKING-2026-12-12.md` (the gfx eval spec)
* Shipped profile/cost: `docs/ALL-REDSTONE-ON-2026-12-09.md`; artifacts: `docs/archive/ARTIFACTS-2026-12-10.md`
* Factory: `factory/README.md`; current ledger: 14 cases (13 done, 1 cancelled), recent runs pass.
* External evidence (2026-12-13): RenderPearl is Mojang's abstraction (OpenGL/Vulkan backends);
  FSR SDK 2.4 signed-bin manifest has `denoiser_dx12`/`radiancecache_dx12` only; Horizon has no
  Fabric/Realms/renderer plug-in and is 26.3-only; DirectXmod upstream is `366862732/DirectXmod`
  (Apache-2.0, active), not the dead URL in our LICENSE.
