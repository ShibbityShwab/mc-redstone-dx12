# DX12 Ultimate roadmap — the latest AMD path-traced showroom on an RX 9070 XT (2026-12-14)

**Branch:** `swarm/res-dx12-ultimate` (base `a954704`, Rust-only tree after W7).
**Scope:** audit what the owner's RX 9070 XT + Windows 11 26H2 host can actually do beyond the
current hybrid RT stack; compare with RTX Remix 1.6 for Minecraft; a prioritized P0/P1 roadmap;
and one small, safe, opt-in prototype. **No Minecraft client, no GPU device and no GPU work were
started by this worktree.** One live capability line was read from the shared workspace
`dll-diag.log` produced by the deployed renderer; the probe added here is for the lead to run
under the factory GPU lease.

**Question answered:** *"Can we reach a latest-AMD, path-traced, DirectX 12 Ultimate showroom on
Minecraft 26.4 / RX 9070 XT — not just the old hybrid parity target — and how?"*

**Verdict in one line:** the large win is **not** a newer DX12 runtime: it is a **real opt-in path
tracer using the DXR 1.1 + SM 6.8 + FSR Redstone stack already on the host**, closed with
material-aware hit shading and fixed guides. A newer runtime **is plausibly loadable from inside
`javaw.exe`** via the D3D12 Independent Devices API (not via exe exports), but on RDNA4 the two
flagship DXR 1.2 features are poor buys (OMM unsupported, SER does not reorder). The one
DX12-Ultimate-class feature with a vendor-published path-tracing win is 1.722-**preview**
Clustered Geometry / Partitioned TLAS, which is a dev-lab item, not shippable. Enhanced barriers
are **already available today** on the inbox runtime — the old "blocked" note is stale.

---

## 0. Top findings

1. **The host reports more than the old docs assumed.** The shared `dll-diag.log` line (27
   matching `[dx12-caps]` lines in the log; first at line 8,780,878) is:

   ```text
   [dx12-caps] fl=12_2 sm=6.8 dxr=1.1 mesh=1 vrs=2 samplerFeedback=1.0
   shaderCache=0x7F(single-pso,library,auto-inproc,auto-disk,driver-managed,control-clear,session-delete)
   cachePlan=library options12=yes enhancedBarriers=yes(agility) relaxedFormatCasting=yes
   waveOps=yes wave=32..64 totalLanes=4096 uma=no cacheCoherentUma=no tileBased=no isolatedMmu=yes
   agility=off preview=off gate=ok notes=none adapter="AMD Radeon RX 9070 XT" luid=0001477600000000
   ```

   `options12=yes`, `enhancedBarriers=yes`, and `relaxedFormatCasting=yes` are **runtime facts**
   on the OS inbox runtime: no `D3D12Core.dll` sits next to `javaw.exe`, no Agility folder is
   beside it, and `javaw.exe` exports neither `D3D12SDKVersion` nor `D3D12SDKPath` (binary
   search). `agility=off` is a **product** flag ("this renderer does not use Agility SDK
   features"), not a statement about the runtime. Enhanced barriers are available **now**; the
   renderer still records legacy barriers because nobody migrated it yet.
   `System32\D3D12Core.dll` is file version `10.0.26100.9818`, modified 2026-11-12; OS is build
   `26300.9974` (26H2); GPU driver is `32.0.32029.2010` (AMD Adrenalin 26.11.2, 2026-11-18).

2. **The "a plugin DLL cannot select a newer D3D12 runtime" conclusion is too strong.**
   The classic exe-export route really is unavailable (verified above). `SetSDKVersion` is
   Developer Mode + an exe-relative path — not shippable. But the **D3D12 Independent Devices
   API** — `D3D12GetInterface(CLSID_D3D12SDKConfiguration)` →
   `ID3D12SDKConfiguration1::CreateDeviceFactory(sdkVersion, sdkPath)` →
   `ID3D12DeviceFactory::CreateDevice` — is documented to load a **side-by-side `D3D12Core.dll`
   and "does not require developer mode"** ([Independent Devices spec](https://github.com/microsoft/directx-specs/blob/master/d3d/IndependentDevices.md)).
   wgpu 30.0.1 uses exactly this path (`dx12/device_creation.rs`, `Dx12AgilitySDK`) specifically
   because components/mapping layers cannot export from the exe; Dawn switched its SDK path from
   the process working directory to **its own module directory** for third-party-library
   embedding. Caveats: one Microsoft Learn page still says `D3D12GetInterface` selects an SDK "in
   Windows Developer Mode", Dawn checks Developer Mode for preview features, and a
   vkd3d-proton test remarks it works without. **This must be measured on the host**; the
   opt-in probe in §8 does exactly that and never touches the product device path.

3. **Unlocking Agility for path tracing on RDNA4 buys much less than the version table
   suggests.** Microsoft's own SM 6.9 hardware table says **Opacity Micromaps: not supported on
   AMD (`–`)** and **SER: "AMD Radeon RX 9000 series supports API but doesn't reorder"**
   ([SM 6.9 retail blog, Appendix](https://devblogs.microsoft.com/directx/shader-model-6-9-retail-and-more/)).
   DXR 1.2 = OMM + SER (+ SM 6.9 language features). On an RX 9070 XT, Agility 1.619 would add
   SM 6.9 shader language surface and SM 6.10 linear algebra (RX 9000-only), not OMM/SER
   speedups. The genuine 1.619/1.620/1.621 wins are **tooling and infrastructure**: increased
   dispatch grid, revised view creation, fence barriers, batched async commands, shader-cache
   sessions, DirectX Dump Files, Extended PIX markers, partial graphics programs, SM 6.10
   `linalg` for a possible neural denoiser.

4. **Work graphs are retail, not preview — the repo's `UNUSED_RUNTIME_FEATURES` reason was
   wrong.** Work Graphs 1.0 and Shader Model 6.8 shipped retail in **Agility SDK 1.613.3
   (2024-03-11)**; AMD enabled Work Graphs on **RX 9000 with Adrenalin 25.10.2 (2025-10-30)**
   (RX 7000 since 23.40.14.01 with a 2024 OS build). The inbox runtime already reports SM 6.8, so
   `D3D12_FEATURE_D3D12_OPTIONS21::WorkGraphsTier` may be **1.0 on this host already**. No probe
   existed; this commit adds one (`workGraphs=` in the caps line; `execIndirect=` too). No
   consumer exists yet; do not gate a feature on it before the lead runs the probe.

5. **The only large, vendor-published DXR win for RX 9070 is 1.722-preview.**
   Microsoft measured its `D3D12RaytracingClusteredGeometry` sample on an RX 9070:
   **1.2 FPS → 79 FPS**, acceleration-structure preparation **788 ms → 3.11 ms**, total AS memory
   **7,519 MiB → 774 MiB** (single configuration; Microsoft warns not to generalise). AMD lists
   Clustered Geometry, Partitioned TLAS and indirect AS builds as **1.722-preview, RX 9000 /
   AI PRO R9000 only**, requiring Agility SDK 1.722-preview, preview DXC SM 6.10, **Windows
   Developer Mode**, `D3D12ExperimentalShaderModels` + `D3D12RaytracingPreview`, and the AMD
   *Developer Preview* driver 26.20.12.01. That is a showroom **research lane**, not a shippable
   dependency. Sources: [AMD GPUOpen, updated 2026-12-03](https://gpuopen.com/learn/amd-directx12-agility-sdk-october-2026/),
   [Agility downloads](https://devblogs.microsoft.com/directx/directx12agility/).

6. **The gap to RTX Remix-like path tracing is content and algorithm, not API version.**
   RTX Remix 1.6 (2026-10-28) + its new Minecraft: Java Edition beta is **NVIDIA-only, Minecraft
   1.21.1, RTX 30-series or RTX Spark, driver 616.92+**; it ships path-traced dynamic illumination
   with "thousands" of shadow-casting lights, up to four-bounce RTXGI, PBR packs, refraction,
   caustics, subsurface scattering, volumetrics, DLSS 5 neural rendering and up to 6× multi-frame
   generation ([NVIDIA, 2026-10-28](https://www.nvidia.com/en-us/geforce/news/remix-1-6-dlss-5-comfyui-2-0-minecraft-rtx-beta/)).
   Remix is not a 26.4 or AMD path. The third-party AMD-patched 26.3 fork did reach path tracing
   on this RX 9070 XT, but with residual grain (missing guides) and horizontal scanline artefacts
   ([remix-amd-26.3-report](remix-amd-26.3-report.md)). Our AMD equivalent is the FSR
   "Redstone" stack (FSR 4.1.2 upscaling, Ray Regeneration denoiser 1.2.1, Radiance Caching
   0.9.0, Frame Generation) — already integrated and all-on. What is missing is **our own
   full-scene path tracer + material-aware hits + many-light shading + cutout/water handling +
   per-object motion vectors**, not a newer API version.

7. **What to build, in order.** P0: (a) this caps/Agility probe; (b) an opt-in full-scene DXR
   1.1 path tracer behind a new flag (single path per pixel, up to 2–4 bounces, NEE sun cone +
   block-light grid, outputs RR's four signals, then FSR 4 + FG) — the sibling `res-pathtrace`
   worktree is already prototyping this; (c) material-aware hit shading (LabPBR at hit),
   (d) the RR guide-contract and cutout/water fixes already identified in
   [PRIOR-ART-RT-2026-12-14](PRIOR-ART-RT-2026-12-14.md); (e) local-light/water/sky wiring;
   (f) per-object MVs + temporal stability + 1440p budget. P1: Independent Devices Agility
   1.621 runtime + fence barriers/batched async/shader-cache sessions/Dump Files; enhanced-barrier
   migration (available today); DXR 1.1 GPU-driven raytracing (`ExecuteIndirect`); work graphs
   only if the probe says tier 1.0; mesh-shader terrain if raster becomes the limiter. Preview
   Clustered Geometry stays a lab experiment until it ships retail.

---

## 1. Method and evidence labels

* **Host facts** are either read from the live shared `dll-diag.log` (quoted above), the OS/GPU
  registry/driver query, the binary search of `javaw.exe`, or the filesystem (`System32` DLL
  version). They are labelled **MEASURED**.
* **Code facts** are from this worktree at `a954704` + the changes in this commit. Labelled
  **CODE**.
* **External facts** are from the vendor documents linked in §9, retrieved 2026-12-14. Labelled
  **DOCUMENTED**.
* **Expectations** that no one has run yet are labelled **UNVERIFIED** and turned into a probe or
  an acceptance gate. Nothing in this document claims a feature works because the API exists.
* This worktree did **not** launch Minecraft or create a D3D12 device. CPU verification for the
  prototype is in §8.2; GPU verification is deliberately handed to the lead.

---

## 2. Measured host state vs what the old docs assumed

| Item | Measured (2026-12-14) | Where | Old assumption / consequence |
|---|---|---|---|
| Adapter | AMD Radeon RX 9070 XT, vendor 0x1002, did 0x7550, 16191 MiB VRAM, LUID 0001477600000000 | live `[dx12-device] adapter selected` / `[dx12-caps]` | RDNA4 target, correct |
| Feature level | 12_2 | `fl=12_2` | correct |
| Shader model | **6.8** | `sm=6.8` | correct; OS inbox ceiling |
| DXR tier | **1.1** | `dxr=1.1` | correct; DXR 1.2 requires newer runtime (Agility 1.619 + SM 6.9) |
| Mesh shader tier | 1 | `mesh=1` | available, unused |
| VRS tier | **2** | `vrs=2` | available, unused |
| Sampler feedback | 1.0 | `samplerFeedback=1.0` | available, unused |
| Shader cache | flags **0x7F** incl. control-clear / session-delete | `shaderCache=0x7F(...)` | PSO library available; session bits are newer than the 0x1F fake |
| `OPTIONS12` | **present** | `options12=yes` | old docs expected `options12=unsupported` on the OS runtime |
| Enhanced barriers | **`EnhancedBarriersSupported = TRUE`** | `enhancedBarriers=yes` (now rendered `yes(runtime)`) | old docs: "unavailable without Agility 1.6" — **wrong for this OS build** |
| Relaxed format casting | **yes** | `relaxedFormatCasting=yes` | old fake was `no` |
| Wave | wave32..64, ops yes, total lanes 4096 | `wave=32..64 totalLanes=4096` | matches RDNA4 |
| Architecture | discrete, isolated MMU | `uma=no ... isolatedMmu=yes` | matches |
| Product Agility/preview use | off / off | `agility=off preview=off` | still true: no Agility SDK or preview feature is used by the product |
| OS | build **26300.9974**, DisplayVersion 26H2 | `Win32_OperatingSystem` / registry | — |
| `System32\D3D12Core.dll` | **10.0.26100.9818**, modified 2026-11-12 | file version | inbox runtime is recent; explains OPTIONS12/0x7F |
| GPU driver | **32.0.32029.2010** (AMD Adrenalin 26.11.2), 2026-11-18 | `Win32_VideoController` | newer than the Agility 1.619/1.620/1.621 driver floors |
| `javaw.exe` Agility exports | `D3D12SDKVersion` absent, `D3D12SDKPath` absent, no `D3D12\` folder | binary search of the running JDK's `javaw.exe` | classic Agility loading is off |
| Other `D3D12Core.dll` | none in Prism instances; one **1.615.1** in `remixfeas\opti\D3D12_Optiscaler\` | filesystem search | usable for a first `--probe-agility` smoke, but predates SM 6.9 |

**Stale statements to correct when this is merged:**

* [D3D12-CAPS-2026-12-14.md](D3D12-CAPS-2026-12-14.md) §2/§3/§5 predicted `enhancedBarriers=no` and
  `notes=no-agility`; the actual host line says `enhancedBarriers=yes`, `options12=yes`,
  `notes=none`. That dated report is the fake-caps acceptance string, not the host measurement.
* [PRIOR-ART-D3D12-2026-12-14.md](PRIOR-ART-D3D12-2026-12-14.md) §7.2 ("Enhanced barriers are not
  a candidate", "OPTIONS12 is false without Agility"), risk R1, and
  `UNUSED_RUNTIME_FEATURES`' "work-graphs = preview runtime" are superseded by §2/§3 of this
  document. `RDNA4_ASSUMPTIONS.enhanced_barriers=false` remains a product policy, not a fact
  about the runtime.
* The `agility=off` token in the caps line is a **product-use** flag. It can coexist with
  `enhancedBarriers=yes(runtime)`.

### 2.1 What the renderer actually uses (CODE)

| Layer | What is there | What is *not* used, though the host has it |
|---|---|---|
| Device creation | `D3D12CreateDevice` at FL 12_2 then 12_1 (`renderer/crates/gpu/src/device.rs`); one direct queue + fence | no `D3D12GetInterface`, no `ID3D12SDKConfiguration1`, no `ID3D12DeviceFactory` |
| Caps | `DeviceCaps::query` probes `OPTIONS5/6/7/12/1`, `SHADER_MODEL`, `SHADER_CACHE`, `ARCHITECTURE1` (`gpu/src/caps.rs`) | this commit adds `OPTIONS21` (work graphs). No `OPTIONS22` (new 1D dispatch limit), no raytracing-options query |
| Barriers | legacy `ResourceBarrier` only; `ResourceStateTracker` / `BarrierQueue`; `finish_list` returns tracked resources to `COMMON` (`gpu/src/resource.rs`, `gpu/src/cmd.rs`) | **enhanced barriers** (`ID3D12GraphicsCommandList7::Barrier`, sync/access) are reported supported by the host and unused |
| Geometry / raster | classic indexed/non-indexed draws + `ExecuteIndirect`; 26.4 terrain currently ~1,188 draws/frame, the MDI batch is additive (see [MDI-BATCH-2026-12-14](MDI-BATCH-2026-12-14.md)); `maxDrawIndirectDrawCount` was reverted after a chunk-loss capture | **mesh shaders** (tier 1), **VRS tier 2** (`RSSetShadingRate` absent), **sampler feedback 1.0** — all available, no use found (`git grep`) |
| Ray tracing | DXR state objects (`lib_6_3` RTPSOs) + `DispatchRays`: sun-cone mask (default `rt_samples=4`, `rt_sun_angle=0.267`), opt-in direct radiance pass (`rt_lighting=0`), opt-in water reflections (`rtx_reflections=0`), surface-class mask (opt-in); inline `RayQuery` inside NRC compute (`nrc_gi.hlsl`, `cs_6_5`) | no DXR 1.1 `ExecuteIndirect` ray tracing / GPU-driven builds; BLAS built `PREFER_FAST_TRACE`, no `ALLOW_UPDATE` refit; TLAS rebuilt into a 4-slot ring (`rt/src/accel.rs`) |
| RT guides / denoise | G-buffer (normals/albedo/linear depth/motion), hand denoiser, FSR RR 1.2.1 (`rt_denoise=1`), NRC 0.9.0 (`rt_nrc=1`, `nrc_res_div=2`), FSR 4.1.2 upscale, FSR FG (`amd_fg=1`), HDR10 | several guide-contract defects documented in `PRIOR-ART-RT`: `3e-4` depth-band bug (166.7-block cutoff in reversed-Z), DIRECT_DIFFUSE includes albedo, linear depth not view-space z, material type raw 2.0, `Sample` instead of `Load` on 1:1 composites; hand denoiser unused when G-buffer+RR active |
| Path tracing | **none shipped**. `rt_lighting` is direct sun + sky dome + up to 8 block lights per pixel (experimental, default off); NRC is an indirect radiance cache, not full path tracing | no material-aware ray hits, no GGX secondary bounce, no caustics/refraction, no volumetrics, no entity/particle TLAS |
| RT scene | per-`(node,layer)` BLAS from packed 26.4 face records; main TLAS excludes water; separate 4-slot water TLAS; 32-byte SBT records at 64-byte table starts | CUTOUT (leaves/grass) uploaded as **opaque** quads because the RT stream has no sprite UV/alpha; water reflection geometry/palette work is still open (`RT-REFLECTIONS-WATER-SCENE-SPEC.md`); no entity/particle/held-item instances |
| Local lights | `rtx_lights` store: 256 lights, camera-centred 16³ candidate grid, 8-light cap in NRC cbuffer (`rt/src/lights.rs`); `Dx12Config` default **0**; no UI | not in the shipped preset; thousands-of-lights parity absent |
| Sky / PBR | `rtx_sky` scaffold, default 0, no UI; LabPBR consumer landed but gated; estimated G-buffer albedo/roughness | no texture-accurate hit materials (albedo/roughness/normal/emission) |
| Shaders / DXC | build-time DXC `1.9.2602.17` (host Windows Kits); RT libraries `lib_6_3`, NRC `cs_6_5`, most compute `cs_6_0` (`renderer/crates/shaders/build.rs`, `src/catalog.rs`) | no SM 6.9/6.10 target; DXC 1.9.2602.17 already supports SM 6.9 retail (`1.9.2602.16+`); SM 6.10 needs newer DXC |
| FFX | `redstone-ffx`: FSR upscaling 4.1.2, denoiser/RR 1.2.1, radiance cache 0.9.0, frame generation; neutral capture; SEH guard | — |

---

## 3. How a Fabric mod / JNI DLL inside `javaw.exe` can (or cannot) select a newer runtime

`dx12_mc.dll` is a plugin inside the JVM process. The D3D12 loader (`d3d12.dll`) chooses a
side-by-side `D3D12Core.dll` at process level in three documented ways.

### 3.1 Route A — main-executable exports (unavailable, verified)

The classic Agility SDK setup exports `D3D12SDKVersion` and `D3D12SDKPath` from the **main
executable** and places `D3D12Core.dll`+`d3d12core.dll` under that relative path. A plugin DLL
cannot add exports to `javaw.exe`. Verified on this machine: the running JDK's `javaw.exe`
contains neither string (ASCII binary search), there is no `D3D12` folder beside it, and no
`D3D12Core.dll` in the Prism instances. **Verdict: unavailable without a launcher/host shim.**

### 3.2 Route B — `ID3D12SDKConfiguration::SetSDKVersion` (not shippable)

Callable before device creation, but Microsoft's docs say: **"This method can be used only in
Windows Developer Mode"**, the path is **relative to the process exe of the caller**, and if the
OS-installed `D3D12Core.dll` is newer than the requested SDK the OS version is used instead
([SetSDKVersion docs](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12sdkconfiguration-setsdkversion)).
Calling it after device creation removes the device. A release Fabric mod cannot require
Developer Mode or write next to the user's JDK. **Verdict: lab-only.**

### 3.3 Route C — D3D12 Independent Devices (`ID3D12SDKConfiguration1::CreateDeviceFactory`)

This is the path the Microsoft **D3D12 Independent Devices** spec introduced for components
that cannot own the executable's configuration
([spec](https://github.com/microsoft/directx-specs/blob/master/d3d/IndependentDevices.md)):

```text
D3D12GetInterface(CLSID_D3D12SDKConfiguration, IID_PPV_ARGS(&sdkConfig1))
sdkConfig1->CreateDeviceFactory(619 /* or 621 */, "<dir with D3D12Core.dll>", IID_PPV_ARGS(&factory))
factory->CreateDevice(adapter, D3D_FEATURE_LEVEL_12_2, IID_PPV_ARGS(&device))
```

What the spec and real implementations say:

* `CreateDeviceFactory`: *"allows loading a side-by-side D3D12Core to provide this device
  factory. **This API does not require developer mode.**"* A device created by the factory is
  an **independent device** on that `D3D12Core`, not the global singleton. Per-device
  configuration is available through `ID3D12DeviceFactory::GetConfigurationInterface`
  (`CLSID_D3D12Debug`, `CLSID_D3D12Tools`, `CLSID_D3D12DeviceRemovedExtendedData`) and
  `EnableExperimentalFeatures`; per-device exports through `ID3D12DeviceConfiguration`.
* **wgpu 30.0.1** (`Dx12AgilitySDK`, `wgpu-hal/src/dx12/device_creation.rs`) uses precisely
  `get_interface(CLSID_D3D12SDKConfiguration)` → `CreateDeviceFactory` → `factory.CreateDevice`.
  Its docs say the Independent Devices API allows specifying path/version at runtime *"without
  requiring exported constants or developer mode"*; `sdk_version` must match the DLL's
  `D3D12SDKVersion` exactly; failure falls back to the system runtime
  ([wgpu-types/backend.rs v30.0.1](https://raw.githubusercontent.com/gfx-rs/wgpu/v30.0.1/wgpu-types/src/backend.rs)).
* **Dawn (Chromium/WebGPU)** does the same (`CreateDeviceFactory(D3D12_PREVIEW_SDK_VERSION,
  sdkPath.c_str(), …)`) and constructs `sdkPath` from **its own module directory**, after a
  fix whose commit message says the process working directory caused silent Agility load
  failures when Dawn was loaded as a third-party library. That is exactly our DLL-in-`javaw`
  situation. Dawn additionally checks **Developer Mode** before enabling preview features and
  falls back, so for preview features treat Developer Mode as required.
* **OS prerequisite** (wgpu docs): the Independent Devices API needs the Aug/Sep 2023 Windows
  update — Windows 11 21H2+ KB5029332, Windows 10 22H2+ KB5029331, Server 2022+ KB5030216.
  The host is build 26300.9974 with `D3D12Core` 26100.9818 → satisfied.
* **Documentation conflict to resolve by measurement:** the Learn page for `D3D12GetInterface`
  still says it "selects an SDK version at runtime when the system is in Windows Developer
  Mode"; the more specific Independent Devices spec says `CreateDeviceFactory` does not require
  it. wgpu relies on the latter; Dawn still checks for preview; a vkd3d-proton test comment says
  it works without. **Do not ship on this until `--probe-agility` succeeds without Developer
  Mode on the real host.**

**What integrating it would require (if the probe succeeds):**

1. Ship the Agility SDK redistributable payload: `D3D12Core.dll` (and `d3d12core.dll` if the
   package has both casing forms) somewhere owned by the mod, and confirm the NuGet package's
   redistribution terms/notices before distributing. `sdk_version` must equal the DLL's
   exported `D3D12SDKVersion`; use the **newest retail** `1.621.0` (version `621`) so an older
   shipped runtime cannot lose to the newer inbox runtime.
2. Replace `D3D12CreateDevice` in `redstone-gpu::device::Device::create` with
   `ID3D12DeviceFactory::CreateDevice` from an independent factory. Do not call the global
   `D3D12CreateDevice` earlier in the process, and do not mix objects from the inbox core with
   objects from the Agility core. If another component already created a singleton D3D12 device
   on the adapter, the spec allows `CreateDevice` to fail with `DXGI_ERROR_ALREADY_EXISTS` unless
   the driver supports independent devices (flags control this).
3. Route debug/DRED/tools/experimental configuration through the factory's
   `GetConfigurationInterface` / `EnableExperimentalFeatures` (the existing global
   `D3D12GetDebugInterface` wiring in `device.rs` would otherwise configure the wrong runtime).
4. Re-run caps on the factory-created device (the new line would report SM 6.9/6.10, OPTIONS12,
   OPTIONS21, etc. from that device).
5. Revalidate FFX providers (FSR/RR/NRC/FG), external swapchain, FFX callbacks, PSO cache blobs
   (driver/runtime version is already part of the PSO cache header), validation layer, and DRED
   against the new runtime; keep automatic fallback to today's `D3D12CreateDevice` path.
6. Driver floor: SM 6.9/DXR 1.2 needs AMD 26.2.1+; Agility 1.620 features need the AMD
   "Agility SDK Retail Edition 26.20.12.02" (or 26.20.12.04 for 1.621); the host's 26.11.2
   (32.0.32029.2010) is newer. Check per-feature availability on the device anyway.

**The probe added here** (`renderer/crates/gpu/src/agility.rs`, `dx12host --probe-agility`)
performs steps 1–4 once and prints exactly what the independent device reports; it is not
called from the renderer. See §8.

### 3.4 Runtime / feature ladder (retrieved 2026-12-14)

| Runtime | D3D12SDKVersion | Release | Features that matter here | Reached from today's product? |
|---|---|---:|---|---|
| OS inbox `D3D12Core` 10.0.26100.9818 (26H2) | n/a | serviced 2026-11-12 | **measured:** FL 12_2, SM 6.8, DXR 1.1, mesh 1, VRS 2, SF 1.0, **OPTIONS12 / enhanced barriers / relaxed cast**, shader-cache 0x7F; work graphs = probe pending | **yes** (current path) |
| Agility **1.613.3** | 613 | 2024-03-11 | Work Graphs 1.0 retail, SM 6.8 retail, GPU upload heaps | already covered by inbox SM 6.8; work graphs may already be on inbox |
| Agility **1.619.6** | 619 | 1.619: 2026-02-26; .6: 2026-09-14 | **SM 6.9** (long vectors, 16-bit float specials, 16/64-bit ops required), **DXR 1.2** (OMM, SER), revised view creation, periodic trim notifications, increased 1D dispatch grid, CPU timeline query resolves, tight-alignment fixes (.4) | no; Independent Devices probe; AMD driver 26.2.1+ |
| Agility **1.620.2** | 620 | 2026-11-09 | batched async commands, **fence barriers tier 1**, **DX Dump Files**, **Extended PIX markers**, partial graphics programs, **shader cache sessions** (`ID3D12ShaderCacheSession1` FILE/REGISTERED), GUID texture layouts, castable-format query, DxcGC, ray-query OMM opt-in flags for pre-SM 6.9 | no; AMD Retail Edition 26.20.12.02/26.20.12.04 |
| Agility **1.621.0** | 621 | 2026-12-02 | **SM 6.10 retail** (group wave index, variable group shared memory, `TriangleObjectPositions`/`ClusterID`, `linalg::Matrix`), UAVs of depth/stencil retail, ASD device-wide default PSDBs | no; AMD driver 26.20.12.04 |
| Agility **1.722.1-preview** | 722 | 2026-11-09 | DXR **Clustered Geometry**, **Partitioned TLAS**, **indirect AS builds**, GPU-timeline `CopyDescriptors`; SM 6.10 preview additions | no — preview; Developer Mode + experimental features + preview driver 26.20.12.01 + DXC SM 6.10 preview |

Sources: [Agility downloads](https://devblogs.microsoft.com/directx/directx12agility/),
[SM 6.9 retail blog](https://devblogs.microsoft.com/directx/shader-model-6-9-retail-and-more/),
[1.613.3 blog](https://devblogs.microsoft.com/directx/agility-sdk-1-613-0/),
[AMD GPUOpen Agility update](https://gpuopen.com/learn/amd-directx12-agility-sdk-october-2026/),
[AMD Adrenalin 25.10.2 notes](https://www.amd.com/en/resources/support-articles/release-notes/RN-RAD-WIN-25-10-2.html).

### 3.5 What DXR 1.2 actually gives an RX 9070 XT

Microsoft's SM 6.9 feature-support table (same blog) is decisive for prioritisation:

| 1.619 feature | AMD support (Microsoft table) | Value for our path-traced showroom |
|---|---|---|
| Long vectors / 16-bit float specials | RX 9000 series | shader convenience; not a path-tracing lever |
| **Opacity Micromaps** | **not supported (`–`)** | cannot use the hardware fast path for alpha-tested foliage; we must solve cutouts in our own shaders/geometry |
| **Shader Execution Reordering** | **RX 9000 "supports API but doesn't reorder"** | no coherence win on this GPU; compile-only/no-op |
| Revised view creation | RX 7000/9000 | descriptor management cleanup, not core path tracing |
| Periodic trim notifications | not listed for AMD | n/a |
| Increased 1D dispatch grid | RX 7000/9000 (`UINT_MAX` compute, 64k mesh) | minor: lets very large dispatch dims be one call |
| CPU timeline query resolves | RX 7000/9000 | profiling convenience |

SM 6.10: AMD's table says group wave index, variable group shared memory, `ClusterID`,
`TriangleObjectPositions` etc. are RX 7000/9000 with the 1.722-preview driver, while **linear
algebra is RX 9000-only**. That makes SM 6.10's `linalg` the only RDNA4-specific ML acceleration
candidate (e.g. for a custom denoiser) — unproven for our pipeline, and the AMD "Redstone"
neural denoiser (RR 1.2.1) already runs.

---

## 4. What is actually missing for a path-traced showroom

The current renderer is a **hybrid**: raster Minecraft scene, DXR sun-cone visibility mask
denoised by FSR RR, optional direct radiance pass, optional water reflection pass, an NRC
radiance cache (0.9.0), LabPBR scaffolding, FSR 4 upscale + FG. The prior-art RT audit lists the
concrete gaps; the path tracer must close them in a new opt-in pass rather than rewriting the
default chain.

### 4.1 Gaps ranked by visual impact (CODE + prior audits)

1. **There is no full-scene path tracer.** `rt_lighting` casts sun-cone + a few block-light
   shadow rays and writes direct radiance only; NRC predicts indirect radiance from a cache;
   reflections are a separate water-only pass. A path-traced showroom needs a real integrator:
   primary rays against main (+ water) TLAS, cosine/GGX sampling, NEE for sun + many lights,
   2–4 bounces with Russian roulette, material-aware shading, firefly clamp, and multiple RR
   signals. The sibling `res-pathtrace` worktree has the first executable prototype
   (`rt_path_trace.hlsl` / `path_trace.rs`) — not part of this commit; this roadmap defines the
   integration gates it must meet.
2. **Material-aware hits (LabPBR at the hit).** Today's G-buffer albedo is estimated from the
   displayed colour; the RT face records carry positions/colour/brightness/baked-quad index but
   **no sprite UV/alpha** (`PRIOR-ART-RT` §3.2). A real path tracer needs per-hit albedo,
   roughness, normal/bump, emission and alpha. This needs a side channel (atlas SRV + per-face
   UV/alpha reference from the section stream) or a pre-baked material lookup. This is the
   single biggest visual gap vs Remix's PBR materials.
3. **CUTOUT/foliage geometry is opaque to rays.** Leaves/grass are solid quads; canopy shadows
   and RR guides are wrong. OMM is not available on AMD, so any-hit alpha test (once UVs are in
   the stream) or pre-filtered cutout geometry is the route.
4. **Guide contract defects** (already documented in `PRIOR-ART-RT-2026-12-14` §0/§5–§6):
   the `3e-4` reversed-Z epsilon is a 166.7-block distance cutoff (`near/3e-4`), so RR/NRC
   neutralise guides for far terrain (RR removes the direct shadow there); DIRECT_DIFFUSE
   includes first-bounce albedo while the resolve divides by it; linear depth is `clip.w` rather
   than view-space z; material type is raw 2.0 instead of `materialType / 3.0`; 1:1 composites
   use `Sample` instead of `Load`; the hand denoiser output is dead when G-buffer+RR is active.
   These are cheap correctness wins that also improve any path-traced signal.
5. **Water classification and geometry.** `rtx_reflections` relies on a frontend water mask that
   is not reliably bound; a GPU coverage mask or the water TLAS should drive the class. The
   water BLAS decode is documented (`RT-REFLECTIONS-WATER-SCENE-SPEC.md`: per-face stream, palette
   splice) with a known missing palette piece. Refraction/caustics/SSS are absent.
6. **Local lights.** 256-light store + 16³ candidate grid (~24 lights/cell per the spec) + 8
   lights in the NRC cbuffer, all behind `rtx_lights=0` with no UI. Remix's "thousands of
   shadow-casting lights" needs a per-cell light grid in the path tracer's NEE plus emissive
   block detection; the data structures mostly exist.
7. **Temporal/motion.** Motion vectors are camera-only; clouds/skinned entities have no
   per-object MV; there is no path-history accumulation buffer. Path tracing at 1 spp needs
   temporal accumulation and correct guides for RR/FG; ghosting risks are high without MVs.
8. **Sky and atmosphere.** `rtx_sky` is a scaffold, default off; the path tracer should feed on
   the same sun/sky model (physical sky, clouds, sun disc) for radiance and background.
9. **Scene scope.** TLAS covers terrain chunks only; no entities, particles, held items or
   break-progress overlays. RTGGI bounce count is whatever NRC learned, not a controllable path
   length. Volumetrics, caustics and SSS do not exist.
10. **Runtime/API extras.** Enhanced barriers (available now), DXR 1.1 GPU-driven submissions,
    work graphs (probe), mesh shaders (raster), VRS (raster/post only) — useful plumbing, but
    none substitutes for items 1–7.

### 4.2 Performance envelope (measured baseline, for planning)

* Shipped all-on baseline: **79.1 fps mean at 1280×720** with `render_scale=67`, HDR10, FSR 4
  + RR + NRC + FG (9-row matrix, 2026-12-13; [STATUS.md](STATUS.md) §1).
* 2560×1440 all-on measured **118.49 fps** at the surface configure log after W7
  ([STATUS.md](STATUS.md) §2, 2026-12-14).
* Sun mask: 4 cone samples per pixel; NRC at `nrc_res_div=2` (half-resolution grid);
  `rtx_lights=256` cap; TLAS is rebuilt into a 4-slot ring; BLAS are `PREFER_FAST_TRACE`.
* Path tracer budget target: single path per pixel at render resolution (67% of 1440p before
  FSR 4), 2 bounces, NEE with 1 sun cone + up to 4–8 lights via the grid, temporal accumulation
  + RR four signals; keep the ≥60 fps 1440p owner gate and the no-regression rule
  (`rtx_*`/path-trace flags default 0, shipped profile unchanged).

---

## 5. RTX Remix 1.6 vs AMD "Redstone" and what parity means now

| Capability | RTX Remix 1.6 + Minecraft beta (2026-10-28) | Redstone Renderer today | Gap / plan |
|---|---|---|---|
| Game/version | Minecraft: Java Edition **1.21.1** beta; RTX 30-series+/RTX Spark; driver 616.92+/621.01+ | Minecraft Java **26.4**, Fabric, RX 9070 XT | Remix not a 26.4 or AMD path; its AMD use is third-party and artifact-ridden |
| Path tracing | full path-traced renderer (DXR on NVIDIA) | hybrid: sun mask + RR, NRC GI, optional direct radiance/water reflections; no integrator | **P0.2 path tracer** |
| Direct lighting | RTX Dynamic Illumination, "thousands of shadow-casting lights" | 256-light store, 8-light NRC cap, `rtx_lights=0` | **P0.6 many-light NEE + light grid** |
| GI | RTX Global Illumination up to 4 bounces | NRC 0.9.0 radiance cache, quarter-res, all-on; experimental `rt_lighting` | **P0.2/P0.4**: real bounces + fix guides; NRC may stay as cache |
| Materials | PBR resource packs (albedo/normal/roughness/emission), bump, extra geometry | LabPBR consumer landed, gated; G-buffer estimates from colour; RT hits lack UVs | **P0.3 material-aware hits**; adopt LabPBR as the format (already strategy) |
| Reflections | on/off-screen reflections, water, refraction, caustics | water-reflection pass implemented but gated; relies on missing mask; water BLAS WIP; no refraction/caustics | **P0.7** reflections/refraction; caustics later |
| Volumetrics / SSS | volumetric fog/god rays, subsurface scattering | none | P1 visual research |
| Denoise | NRD / DLSS Ray Reconstruction (DLSS 5 3D-guided neural rendering in 1.6) | FSR Ray Regeneration 1.2.1 (+ hand denoiser) | AMD equivalent present; fix guides (P0.4) |
| Upscale / FG | DLSS 4/5 + DLSS MFG up to 6× | FSR 4.1.2 + FSR Frame Generation (2×) | present; if owner wants 3×/4× FG, it is an AMD FG SDK capability question, not DX12 |
| Caching / denoise extras | SHaRC, Sparse Rendering | FSR Radiance Caching 0.9.0 | equivalent role; tune/measure |
| Licensing / vendor | NVIDIA proprietary stack; not AMD-supported | AMD FidelityFX SDK 2.4 signed DLLs, private distribution | own the path on AMD |

**Evidence that Remix on AMD is not the answer:** the 26.3 fork + AMD patch `v0.1.1-amd.4`
booted path tracing on this RX 9070 XT at 2560×1440, but residual grain/smear (guides absent)
persisted with all denoisers, and raw-tracer horizontal scanlines survived all post/denoiser/
sparse options; both are in the bridge/runtime interop, not config
([remix-amd-26.3-report.md](remix-amd-26.3-report.md)). Remix 1.6's own requirements are GeForce
RTX 30+ / RTX Spark and Java 1.21.1. Conclusion stands: **copy the feature set, not the
runtime**; the AMD equivalent stack is FSR "Redstone" + our DXR passes.

---

## 6. Prioritized roadmap

Effort: S ≤ 1 day, M = a few days, L ≥ a week (rough, for one engineer familiar with the tree).
Risk is delivery/quality risk. Every item keeps the shipped default unchanged until its own
evidence lands.

### P0 — get a real, measured path-traced showroom on the stack we already have

| ID | Change | Why / evidence | Effort | Risk | Acceptance gate | Depends on |
|---|---|---|---|---|---|---|
| **P0.1** | **This commit:** `OPTIONS21` caps probe (`workGraphs=`, `execIndirect=`), corrected runtime facts in code/docs, opt-in `dx12host --probe-agility` Independent Devices probe; no product behavior change | stale "enhanced barriers blocked", "work graphs preview", "no in-process Agility path" | S | low | CPU tests green (§8.2); lead runs `--probe-device` and `--probe-agility` under GPU lease and records the lines | none |
| **P0.2** | **Opt-in full-scene path tracer** (`rt_path_trace`, default 0) built on the existing main/water TLAS + material buffer + light grid; 1 spp primary path, cosine/GGX, NEE sun cone + light grid, 2–4 bounces, firefly clamp; outputs RR's four signals (direct/indirect diffuse/specular) and composits before FSR 4 + FG. Reuse the sibling prototype; keep `rt_lighting=0` and current mask path untouched | no integrator exists; Remix-class look needs real bounces and specular; DXR 1.1 + SM 6.8 already available | L | med-high (BVH/material correctness, perf, ghosting) | mechanism log line with bounces/lights; A/B screenshots vs current all-on at fixed poses; stable static-camera convergence with RR; ≥60 fps at 1440p with FSR 4 (FG noted); gate PASS with flag 0; no regressions in §5 of AGENTS | P0.3/P0.4/P0.6 can land incrementally; flag off by default |
| **P0.3** | **Material-aware hit shading**: per-hit LabPBR albedo/roughness/normal/emission (+ alpha for P0.5) from the atlas; add a UV/atlas side channel to the RT section upload or a material lookup keyed by face | current hits have no UVs; Remix's PBR packs are a major look driver | L | med (data path, memory, atlas lifetime) | A/B at fixed poses shows texture-driven albedo/roughness (coloured bleed, glossy stone reflections); material ids logged; memory budget recorded | part of P0.2 design |
| **P0.4** | **Fix the RR/NRC guide contracts** from `PRIOR-ART-RT-2026-12-14` §0 items 2–6: surface-class mask replaces the `3e-4` depth sentinel; DIRECT_DIFFUSE without first-bounce albedo / resolve without division; true view-space linear depth; material type normalised; `Load` instead of `Sample` for 1:1 composites; skip the dead hand denoiser when G-buffer+RR is active | documented correctness bugs with image impact; needed before trusting path-traced guides | S–M | low–med | before/after fixed-pose image delta; RR output statistics; gate PASS; no guide contract regression | separate small commits |
| **P0.5** | **Cutout/foliage fidelity for rays**: any-hit alpha test using the atlas + sprite UVs, or pre-filtered cutout hulls; never treat leaf cards as solid quads; fix the G-buffer leaf/background mixing | canopy shadows/RR wrong; OMM unsupported on AMD so software test is the only path | L | med | leaf-heavy pose: shadow coverage vs forward alpha; no solid-card canopy darkness; screenshot A/B | P0.3 UV side channel |
| **P0.6** | **Local lights into the path tracer**: wire `rtx_lights` (default 0) into NEE via the 16³ cell grid; raise the 8-light cbuffer limit; detect emissive blocks (torch, lantern, glowstone, lava, campfire); expose it as a showroom config | Remix has thousands of lights; our store exists but is unused and capped | M | med (perf) | night pose shows coloured light pools + shadows; mechanism `lights=N cells=...`; daytime no regression; fps budget | grid already exists; P0.2 NEE |
| **P0.7** | **Water/glass**: finish the water BLAS palette splice from `RT-REFLECTIONS-WATER-SCENE-SPEC.md`; generate the water mask from the water TLAS, not a frontend texture; Fresnel reflection + refraction/roughness into the path tracer | reflection pass is implemented but gated/inert; no refraction/caustics | M–L | med | non-degenerate water triangles + reflection coverage tracking the water area; A/B at water pose; two-frame consistency | P0.2 |
| **P0.8** | **Physical sky/environment** for the showroom: finish `rtx_sky`, feed the same sun/sky model to path tracer background and sampling | Remix has volumetric atmosphere; ours is a scaffold | S–M | low | sunrise/noon/sunset A/B; brightness table; `rtx_sky=0` unchanged | — |
| **P0.9** | **Temporal stability & motion**: path-history accumulation buffer; per-object motion vectors for dynamic geometry/clouds; handle disocclusion; keep RR jitter wiring intact | camera-only MVs today; 1 spp path tracing needs accumulation; RR/FG quality depends on MVs | M–L | med-high | static-camera noise converges over frames; moving-camera ghosting score vs baseline; FG stats unchanged (`prepareFail=0`) | P0.2 |
| **P0.10** | **Showroom harness and budget**: deterministic showroom cameras/poses, A/B against the committed 1440p baseline, fps + image metrics; knobs for render scale, bounces, spp, light count; VRAM telemetry | "numbers or it didn't happen"; owner's 1440p ≥60 fps gate | S–M | low | harness JSON + screenshots; budget table; default profile unchanged | sibling `res-showroom` harness |
| **P0.11** | **Entity/particle/held-item RT instances** into the TLAS (after terrain path tracer works) | Remix path-traces all geometry; ours is terrain-only | M–L | med | entities cast shadows/reflect in fixed pose; TLAS instance counts logged | P0.2 |

### P1 — API ceiling: unlock and measure, only after P0 is useful

| ID | Change | Why / evidence | Effort | Risk | Gate |
|---|---|---|---|---|---|
| **P1.1** | **Agility 1.621.0 via Independent Devices**: run `--probe-agility`; if OK without Developer Mode, add an opt-in device-creation path (factory `CreateDevice`, factory-scoped debug/DRED/tools), ship/verify `D3D12Core.dll` with its licence/notice, fall back to inbox on any failure | documented in-process route (§3.3); unlocks SM 6.9/6.10, 1.620 features; probe not yet run | M | med-high (mixed runtime, FFX/swapchain, PSO cache, validation) | probe output on host; then A/B: same caps/scene, FSR/RR/NRC/FG all report OK, validation clean, fallback path tested; keep flag default off until proven |
| **P1.2** | **Enhanced-barrier migration** (available **now** on inbox, no Agility): port `ResourceStateTracker` to `ID3D12GraphicsCommandList7::Barrier` sync/access with a gate; keep legacy fallback; measure barrier/flush cost first | OPTIONS12 + EnhancedBarriersSupported=TRUE measured; current tracker flushes to COMMON in `finish_list` | M | med | barrier count/flush telemetry before/after; no validation errors; fps/CPU time delta; no change if no measured win |
| **P1.3** | **1.620/1.621 features once runtime is selectable**: fence barriers (tier 1), batched async commands for copies/clears, shader-cache sessions (`ID3D12ShaderCacheSession1` FILE/REGISTERED), DX Dump Files crash dumps, Extended PIX markers, partial graphics programs; SM 6.10 `linalg` only as denoiser research | AMD supports on RX 9000; mostly tooling/perf; no DXR 1.2 benefit (OMM unsupported, SER no reorder) | S–M each | low–med | each behind a flag with an evidence line and an A/B where applicable |
| **P1.4** | **Work graphs** only if `OPTIONS21 workGraphs=1.0` on host: evaluate GPU-driven light sampling / BLAS refit / culling in a showroom prototype | retail since 1.613.3; AMD RX 9000 since 25.10.2; probe added; no consumer | M–L research | med | probe first; prototype must show a measured win over the compute-shader equivalent |
| **P1.5** | **DXR 1.1 GPU-driven raytracing**: `ExecuteIndirect` for `DispatchRays` and acceleration-structure build indirect; refit/update TLAS/BLAS instead of full rebuild where legal (`ALLOW_UPDATE`) | DXR 1.1 is tier 1.1 on host; current TLAS is a rebuilt 4-slot ring; scales dynamic geometry in the showroom | M | med | mechanism + instance/ray counts; frame time delta; correctness under rising edges |
| **P1.6** | **Mesh-shader terrain / GPU culling** (showroom): meshlet pipeline replacing the 1,188-draw terrain stream if raster/geometry becomes the limiter after path tracing | mesh=1 host; MDI batching exists; `maxDrawIndirectDrawCount` chunk loss is a caution | L | med-high | render-parity images; draw/CPU time; no chunk loss |
| **P1.7** | **VRS tier 2 / sampler feedback**: only if profiling shows raster/post fill cost or texture streaming matters | VRS does not apply to `DispatchRays`; sampler feedback is streaming/LOD only | S–M | low | measure first; likely deferred |

### P2 — research / watch (not shippable now)

* **DXR 1.722-preview Clustered Geometry, Partitioned TLAS, indirect AS builds** for the
  Minecraft streaming world. Vendor-published RX 9070 sample gain is huge (1.2→79 fps,
  788→3.11 ms, 7.5 GiB→774 MiB, single config), and the voxel/streaming geometry case is a good
  fit in principle — but it requires preview Agility 1.722.1, AMD Developer Preview driver
  26.20.12.01, Windows Developer Mode, `D3D12ExperimentalShaderModels` + `D3D12RaytracingPreview`,
  DXC SM 6.10 preview, `ClustersAndPTLASSupported` from `D3D12_FEATURE_D3D12_OPTIONS_RAYTRACING2`.
  Keep behind an explicit dev flag; never a product dependency until retail.
* **DXR 1.2 / OMM / SER on RDNA4**: no OMM; SER no reorder. Do not prioritise beyond compiling
  to SM 6.9 once Agility is available.
* **RTX Remix runtime on AMD**: unsupported third-party path with unresolved guide/scanline
  defects and Java 1.21.1 lock-in; not a roadmap item.
* **Agility preview features** (UAV depth, GPU-timeline CopyDescriptors, SM 6.10 preview
  additions): follow only if a concrete showroom need appears.

---

## 7. Risks and mitigations

| Risk | Mitigation |
|---|---|
| `--probe-agility` shows `CreateDeviceFactory` fails on the host / requires Developer Mode | then treat Agility as a launcher-controlled option only; do not ship; P0 does not depend on it. The inbox runtime's enhanced barriers stay usable |
| Mixing independent Agility device with inbox-runtime objects (DXGI is fine, other D3D12 components are not) | create the device only through the factory from the start; never call `D3D12CreateDevice`; fall back wholesale; document that a pre-existing D3D12 singleton in the process can block it (`DXGI_ERROR_ALREADY_EXISTS`) |
| D3D12Core redistribution/licence | verify NuGet licence allows bundling with the Fabric mod; include notices; owner gate before shipping the DLL |
| Path tracer quality/perf blow-up | opt-in flag default 0; fixed showroom scenes; 1 spp + accumulation + RR four signals; firefly clamp; render-scale knob; gate ≥60 fps and no regression for shipped config |
| Cutout/water/material fidelity work balloons | phase it: per-instance material rows first (sibling prototype), then atlas UV side channel, then alpha test; measure image deltas each step |
| Guide fixes change the shipped look | land as separate commits with fixed-pose A/B and gate; owner decides default switch |
| Preview DXR 1.722 leaks into product | require an explicit dev flag + Developer Mode check; never auto-enable; record `preview=off` in the shipped caps line |
| Stale docs keep driving decisions | this document + the caps-line change supersede the specific stale bullets listed in §2; update `PRIOR-ART-D3D12`/`RDNA4` notes when the lead confirms the probes |

---

## 8. Prototype in this commit (small, opt-in, CPU-verified)

### 8.1 What changed

| File | Change |
|---|---|
| `renderer/crates/gpu/src/caps.rs` | `Options21` + `query_options21` (`D3D12_FEATURE_DATA_D3D12_OPTIONS21`: work-graphs tier, execute-indirect tier, sample-cmp gradient/bias, extended command info); `DeviceCaps.options21: Option<Options21>`; caps line gains `workGraphs=<tier|none|unsupported> execIndirect=<tier|none|unsupported>`; `Options12::enhanced_barriers_text` now prints `yes(runtime)` (the runtime supports it, no Agility loaded); `UNUSED_RUNTIME_FEATURES` reasons corrected (enhanced barriers not migrated; work graphs retail/SM 6.8 measured by OPTIONS21); advisory wording no longer claims "no Agility 1.6"; tests updated/added |
| `renderer/crates/gpu/src/agility.rs` (new) | Opt-in **not-product** probe for the Independent Devices API: env config (`DX12_AGILITY_SDK_VERSION`, `DX12_AGILITY_SDK_PATH`), validation that the directory has `D3D12Core.dll`, `D3D12GetInterface(CLSID_D3D12SDKConfiguration) -> ID3D12SDKConfiguration1`, `CreateDeviceFactory(version, path) -> ID3D12DeviceFactory`, `CreateDevice(preferred DXGI adapter, FL 12_2) -> ID3D12Device`, then `CheckFeatureSupport` for SHADER_MODEL/DXR/OPTIONS12/OPTIONS21. Logs one `[dx12-agility-probe] …` evidence line; drops the device on return. Pure-CPU unit tests for config parsing/validation |
| `renderer/tools/dx12host/src/main.rs` | `--probe-agility` command (prints each step's result; exit 2 on missing env, 1 on probe failure); usage/docs + parse test |
| `renderer/crates/gpu/src/lib.rs` | exports `agility`, `Options21`, `AgilityProbeConfig`, `AgilityProbeReport`, `probe_independent_device` |
| `renderer/docs/DEVICE.md` | documents OPTIONS21 in the caps line, the corrected enhanced-barrier fact, `--probe-agility` inputs/usage |

No product path calls the new probe; `Device::create` still uses `D3D12CreateDevice`; no shipped
default changed; no new dependency; no FFX/JNI/Java change.

### 8.2 CPU verification already run (this worktree, no GPU, no client)

With MSVC via `vcvars64.bat` and `--offline`:

| Command | Result |
|---|---|
| `cargo check -p redstone-gpu -p dx12host` | clean |
| `cargo test -p redstone-gpu --lib` | **257 passed; 0 failed; 6 ignored** (includes new `options21_work_graphs_are_reported_without_becoming_a_gate`, `enhanced_barrier_text_distinguishes_runtime_support_from_agility`, `probe_config_*`) |
| `cargo test -p dx12host` | **2 passed; 0 failed** |
| `cargo clippy -p redstone-gpu -p dx12host --all-targets -- -D warnings` | clean |
| `cargo fmt -p redstone-gpu -p dx12host -- --check` | clean |

### 8.3 Commands for the lead (GPU lease; no client launch needed)

Build `dx12host` from this branch (or let the lead's normal build produce it), then:

```powershell
# from the repo root, GPU lease held:
python factory/cli.py lease acquire --kind gpu --owner dx12-ultimate --ttl 600 --json
$env:DX12_WORKSPACE = (Get-Location).Path        # write the evidence to the shared log
.\renderer\target\release\dx12host.exe --probe-device

# Independent Devices probe — a prerequisite smoke with the 1.615.1 D3D12Core already on this machine:
$env:DX12_AGILITY_SDK_VERSION = "615"
$env:DX12_AGILITY_SDK_PATH    = "C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace\remixfeas\opti\D3D12_Optiscaler"
.\renderer\target\release\dx12host.exe --probe-agility

# Then the real target: Agility SDK 1.621.0 (or 1.619.6 for SM 6.9/DXR 1.2-only) NuGet payload
# extracted to a directory; version must match its D3D12Core.dll D3D12SDKVersion:
$env:DX12_AGILITY_SDK_VERSION = "621"
$env:DX12_AGILITY_SDK_PATH    = "<extracted ...\Microsoft.Direct3D.D3D12.1.621.0\bin\x64 or D3D12 folder>"
.\renderer\target\release\dx12host.exe --probe-agility
python factory/cli.py lease release --kind gpu --id <leaseId from the acquire output>
```

What to look for:

* `--probe-device` caps line now contains `workGraphs=<tier>` and `execIndirect=<tier>` (and
  `enhancedBarriers=yes(runtime)`). This settles whether Work Graphs are already usable on the
  inbox runtime **without** Agility.
* `--probe-agility` with 615 is a mechanism smoke (likely SM 6.8/DXR 1.1 only — 1.615 predates
  SM 6.9). With 621, a success prints `shaderModel: 6.10` (or 6.9/6.10 as the runtime reports),
  `raytracingTier: 1.2` (if the driver exposes it), OPTIONS12/21 from the independent device,
  and writes `[dx12-agility-probe] sdk=621 … getInterface=ok createDeviceFactory=ok createDevice=ok …`.
  A failure names the exact HRESULT and step. Record both lines in this document or next to it.
* Do not add `--probe-agility` to any automated shipped path; it is a diagnostic only.

---

## 9. Sources (retrieved 2026-12-14)

External:

* DirectX 12 Agility SDK downloads (versions/dates/features): https://devblogs.microsoft.com/directx/directx12agility/
* D3D12 Independent Devices spec (CreateDeviceFactory, no developer mode, side-by-side D3D12Core): https://github.com/microsoft/directx-specs/blob/master/d3d/IndependentDevices.md
* `ID3D12SDKConfiguration::SetSDKVersion` (Developer Mode, exe-relative path): https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12sdkconfiguration-setsdkversion
* `D3D12GetInterface` (Learn wording about Developer Mode): https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-d3d12getinterface
* Getting started with Agility SDK: https://devblogs.microsoft.com/directx/gettingstarted-dx12agility/
* Announcing Shader Model 6.9 Retail (features + hardware table incl. OMM `–`, SER no-reorder): https://devblogs.microsoft.com/directx/shader-model-6-9-retail-and-more/
* Agility SDK 1.613.3 retail Work Graphs / SM 6.8: https://devblogs.microsoft.com/directx/agility-sdk-1-613-0/
* AMD GPUOpen — AMD supports the latest DX12 Agility SDKs (1.620 retail, 1.722-preview, driver table, Clustered Geometry sample numbers): https://gpuopen.com/learn/amd-directx12-agility-sdk-october-2026/
* AMD Adrenalin 25.10.2 release notes — Work Graphs on RX 9000: https://www.amd.com/en/resources/support-articles/release-notes/RN-RAD-WIN-25-10-2.html
* NVIDIA — RTX Remix 1.6 available now, Minecraft Java 1.21.1 beta (requirements, features): https://www.nvidia.com/en-us/geforce/news/remix-1-6-dlss-5-comfyui-2-0-minecraft-rtx-beta/
* wgpu 30.0.1 `Dx12AgilitySDK` docs (Independent Devices, no exports/developer mode, OS prerequisite): https://raw.githubusercontent.com/gfx-rs/wgpu/v30.0.1/wgpu-types/src/backend.rs
* wgpu-hal D3D12 `device_creation.rs` (CreateDeviceFactory → factory.CreateDevice, scoped debug interface): https://raw.githubusercontent.com/mozilla-firefox/firefox/79223b6429f6d8844435cfdbf68ad699367bfec5/third_party/rust/wgpu-hal/src/dx12/device_creation.rs
* D3D12 workload / Work Graphs tier spec: https://microsoft.github.io/DirectX-Specs/d3d/WorkGraphs

Repository (this worktree unless noted):

* Host evidence: shared workspace `dll-diag.log` `[dx12-caps]` line, quoted in §0/§2 (not committed; workspace log); OS/driver/DLL versions from the host queries in §2.
* [D3D12-CAPS-2026-12-14.md](D3D12-CAPS-2026-12-14.md) — caps probe design/predicted fake line; [PRIOR-ART-D3D12-2026-12-14.md](PRIOR-ART-D3D12-2026-12-14.md) — D3D12 core audit; [PRIOR-ART-RT-2026-12-14.md](PRIOR-ART-RT-2026-12-14.md) — RT/guide audit; [RDNA4-AUDIT-2026-12-14.md](RDNA4-AUDIT-2026-12-14.md); [remix-amd-26.3-report.md](remix-amd-26.3-report.md); [RTX-REMIX-FEASIBILITY-2026-12-10.md](RTX-REMIX-FEASIBILITY-2026-12-10.md); [STRATEGY-REALMS-AMD-REMIX-LOOK.md](STRATEGY-REALMS-AMD-REMIX-LOOK.md); [RTGI-RADIANCE-SPEC.md](RTGI-RADIANCE-SPEC.md); [RT-REFLECTIONS-WATER-SCENE-SPEC.md](RT-REFLECTIONS-WATER-SCENE-SPEC.md); [STATUS.md](STATUS.md); [PRODUCT.md](PRODUCT.md); [MDI-BATCH-2026-12-14.md](MDI-BATCH-2026-12-14.md).
* Code: `renderer/crates/gpu/src/{caps,agility,device,resource,cmd,lib}.rs`, `renderer/crates/rt/src/{accel,rtpso,sun_mask,radiance,reflections,surface_class,lights}.rs`, `renderer/crates/rt/src/dxr/{gpu,dxc}.rs`, `renderer/crates/shaders/{build.rs,src/catalog.rs}`, `renderer/crates/shaders/hlsl/{rt_sun_cone_shadow,rt_lighting,rt_reflections,rt_surface_class,rt_gbuffer,nrc_gi,rr_gbuffer_prepare,rr_gbuffer_resolve}.hlsl`, `renderer/crates/ffx/src/{loader,upscale,rayregen,radiance_cache,framegen}.rs`, `renderer/crates/native/src/state.rs`, `java-mod/src/main/java/com/xgdt/dx12/config/Dx12Config.java`, `java-mod/src/main/java/com/xgdt/dx12/dx12/Dx12RtShadowDriver.java`.

## 10. Open questions — what would settle them

1. **Work Graphs on this host** — run `dx12host --probe-device` (now prints `workGraphs=`).
2. **Independent Devices from inside `javaw.exe`** — the `--probe-agility` output; also test from
   a JNI load of `dx12_mc.dll` if the standalone exe succeeds, because the `.exe` is `dx12host`,
   not `javaw.exe` (the deviceless `D3D12GetInterface` call should behave identically; the host's
   JVM may already have a D3D12 singleton if another mod uses one — check).
3. **Do we need Developer Mode for `CreateDeviceFactory` on this build?** The spec says no;
   probe without it, and record whether the OS asks for it.
4. **Which AMD driver floor** — host driver is 32.0.32029.2010 (26.11.2); if 1.619/1.620/1.621
   features are missing after Agility loads, note which cap failed.
5. **D3D12Core redistribution licence** for bundling with the Fabric mod — owner/legal gate.
6. **Path-tracer quality/perf** — decided by P0.2/P0.9 showroom evidence, not by this document.
7. **Enhanced barrier win** — count barriers/flushes and A/B; only then migrate.
8. **`D3D12_FEATURE_D3D12_OPTIONS22` / increased dispatch grid, SM 6.10 LinAlg, 1.620 shader
   cache sessions** — evaluate only after Agility 1.621 loads; no current evidence they matter
   for this renderer.

---

## Addendum (same day, after the lead's probes) — measured Agility 1.619.6 / 1.621.0 and opt-in renderer wiring

The lead's first probe on current main and the follow-up runs recorded here answer the three
open questions from §10.1–10.3. All GPU runs below were `dx12host` one-shot probes under a
factory **GPU lease** (`owner=dx12-ultimate`), no Minecraft client, no GPU work submitted.
The Agility payloads were downloaded from the official NuGet flat container
(`Microsoft.Direct3D.D3D12` **1.619.6** and **1.621.0**) into the git-ignored
`.tmp/agility/` and extracted; they are **not committed**.

### A.1 Measured runtime matrix (RX 9070 XT, driver 32.0.32029.2010)

| Runtime (D3D12Core) | D3D12SDKVersion | Highest SM | DXR tier | workGraphs | execIndirect | enhancedBarriers | Device created |
|---|---:|---|---|---|---|---|---|
| OS inbox, no Agility | n/a | **6.8** | **1.1** | **1.0** | 1.1 | **yes(runtime)** | yes |
| Agility 1.615.1 (existing OptiScaler copy, 3,351,064 B) | 615 | 6.8 | 1.1 | 1.0 | 1.1 | yes(runtime) | yes |
| Agility **1.619.6** (`D3D12Core.dll` 5,035,320 B, file version 1.619.6.0.20260914.1) | 619 | **6.9** | **1.1** | 1.0 | 1.1 | yes(runtime) | yes |
| Agility **1.621.0** (`D3D12Core.dll` 4,949,312 B, file version 1.621.0.0.20261130.2) | 621 | **6.9** | **1.1** | 1.0 | 1.1 | yes(runtime) | yes |

SHA-256 of the downloaded packages / runtime DLLs:

* 1.619.6 nupkg `08F0489281401AA430FC37322D6C3FC98A8025175AACD714C10D562F4963F1E9`;
  `D3D12Core.dll` `37FA14281A58CC834076971873006FEB8A8D25CDDC908D1A345BDA1B149FFC7D`.
* 1.621.0 nupkg `560FB6B1904812529FB505A71840674EC1F34BBE48FBA47729170370CDAF0141`;
  `D3D12Core.dll` `156098A8827828F378FC62D1A148B44CD062429E7DEC14F109540F7B5B2048DF`.
* Package licence: `LICENSE.txt` has a `DISTRIBUTABLE CODE` section; bundling with the mod
  still needs the owner/legal check against the distributables list. The packages also carry
  `d3d12SDKLayers.dll`, the debug layer paired with that runtime.

`dx12host --probe-agility` evidence (`.tmp/probe-ws/dll-diag.log` and the stdout captured
above):

```text
[dx12-agility-probe] sdk=619 ... getInterface=ok sdkConfiguration1=yes createDeviceFactory=ok
createDevice=ok adapter="AMD Radeon RX 9070 XT" sm=6.9 dxr=1.1 options12=yes
enhancedBarriers=yes(runtime) relaxedFormatCasting=yes workGraphs=1.0 execIndirect=1.1 queue=none gpuWork=0
[dx12-agility-probe] sdk=621 ... sm=6.9 dxr=1.1 ... workGraphs=1.0 execIndirect=1.1 ...
```

**What this settles:**

* The Independent Devices API works on this host **without evidence of Developer Mode**
  (lead's 615 run; my 615/619.6/621.0 runs all succeeded as a normal process). No exe exports,
  no launcher shim.
* **SM 6.9 is unlocked** by Agility 1.619.6/1.621.0. **DXR tier stays 1.1** and **SM 6.10 is
  not reported** on driver 32.0.32029.2010, so on this driver the unlock is the SM 6.9
  language/compiler surface — **not DXR 1.2, OMM or SER**. This matches the vendor table
  (§3.5) and removes DXR 1.2 from any near-term plan.
* **Work Graphs 1.0 and ExecuteIndirect 1.1 are already available on the OS inbox runtime**
  (`workGraphs=1.0`, `execIndirect=1.1` with no Agility loaded). No Agility is needed for them.
* **Enhanced barriers can be used without Agility**: the inbox runtime reports
  `options12=yes`, `enhancedBarriers=yes(runtime)` with `agility=off preview=off`. There is no
  separate enable switch beyond using the enhanced-barrier API; the migration of
  `ResourceStateTracker` to `ID3D12GraphicsCommandList7::Barrier` is what remains (P1.2).

### A.2 Opt-in side-by-side Agility device factory in the renderer (default off, fallback kept)

Implemented in `renderer/crates/gpu/src/{agility,device,caps}.rs` and documented in
`renderer/docs/DEVICE.md` §3.3:

* `DX12_AGILITY_SDK=1` (`true/on/yes` accepted) opts in; unset/0 = today's OS path. It also
  needs `DX12_AGILITY_SDK_VERSION` and `DX12_AGILITY_SDK_PATH` (directory with the matching
  `D3D12Core.dll`).
* `Device::create` resolves the `ID3D12DeviceFactory` via
  `D3D12GetInterface(CLSID_D3D12SDKConfiguration)` → `ID3D12SDKConfiguration1::CreateDeviceFactory`
  before configuring validation/DRED. Factory-scoped `ID3D12Debug` and
  `ID3D12DeviceRemovedExtendedDataSettings` are obtained with
  `ID3D12DeviceFactory::GetConfigurationInterface`; the global `D3D12GetDebugInterface` is not
  used for an independent device.
* Device creation uses `ID3D12DeviceFactory::CreateDevice(adapter, FL 12_2 then 12_1)`.
  Any failure (config, factory, device with/without debug layer) logs a `[dx12-device]` line
  and **falls back to `D3D12CreateDevice`** — the historical path is untouched.
* Evidence: new `[dx12-device] Agility SDK runtime active: version=N path="..."` and
  `[dx12-device] ID3D12DeviceFactory::CreateDevice ok FL=12_2` lines; the `[dx12-caps]` line
  gains `runtime=os` or `runtime=agility(N)`. `agility=off` keeps its product-feature meaning.
* `agility.rs` also exposes the shared `create_device_factory`; `--probe-agility` uses it.

GPU-validated wiring results (same lease session, `dx12host --probe-device`, which runs
`Device::create` + queue + fence + command signatures and submits **no** GPU work):

| Run | Caps line (abridged) | Result |
|---|---|---|
| no opt-in | `sm=6.8 … workGraphs=1.0 … runtime=os gate=ok` | smoke OK |
| `DX12_AGILITY_SDK=1`, 619.6 | `sm=6.9 dxr=1.1 … workGraphs=1.0 … runtime=agility(619) gate=ok` | `Agility SDK runtime active: version=619`, `ID3D12DeviceFactory::CreateDevice ok FL=12_2`, smoke OK |
| `DX12_AGILITY_SDK=1`, 621.0 | `sm=6.9 dxr=1.1 … workGraphs=1.0 … runtime=agility(621) gate=ok` | `Agility SDK runtime active: version=621`, smoke OK |
| `DX12_AGILITY_SDK=1`, bad SDK path | `sm=6.8 … runtime=os gate=ok` | one fallback line, `D3D12CreateDevice ok`, smoke OK |
| `DX12_AGILITY_SDK=1` 619.6 + `DX12_DEBUG_LAYER=1` | `sm=6.9 … runtime=agility(619)` | factory debug layer + DRED enabled (`debug_layer=true dred=true info_queue=true`), smoke OK |

CPU verification after the wiring: `cargo check --workspace --all-targets` clean;
`cargo test -p redstone-gpu --lib` **259 passed / 0 failed / 6 ignored**; `cargo test -p dx12host`
**2 passed**; clippy `-D warnings` clean; fmt clean. New tests cover opt-in flag parsing,
`runtime=os|agility(N)` rendering, and the earlier probe config validation.

**Still open / not exercised:** full Minecraft client with the Agility runtime active (FFX
FSR/RR/NRC/FG, external swapchain, present callbacks, PSO cache blobs, JNI env propagation);
`DX12_DEBUG_GPU_VALIDATION=1` under Agility; DRED-only; debug layer with 1.621.0; fallback
when `CreateDevice` itself fails after a successful factory (code path exists, not provoked);
and a pre-existing D3D12 singleton in `javaw.exe` (`DXGI_ERROR_ALREADY_EXISTS` per spec).
Recommended client flags for the lead's first run:
`DX12_AGILITY_SDK=1 DX12_AGILITY_SDK_VERSION=621 DX12_AGILITY_SDK_PATH=<...\pkg-1.621.0\build\native\bin\x64>`
(use 619.6 first if wanting the already debug-layer-proven payload), with automatic fallback
to `runtime=os` if anything fails.
