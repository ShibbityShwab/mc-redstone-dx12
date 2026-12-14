# PRIOR-ART-ILLUSION-2026-12-14 - Illusion/DXRMC verified

Status: read-only prior-art audit for the Rust rewrite (W0/W1). **No client, GPU, build, code, shader
or benchmark change**; the only artifact is this document. Baseline: branch `swarm/prior-illusion`,
commit `3ef65ab`, 2026-12-14. External sources were opened and checked on 2026-12-14; every commit,
tag and licence below is pinned to an exact URL. This document closes the "review Illusion/DXRMC's
architecture and licence" item that `docs/PRIOR-ART-2026-12-14.md` left open (P2-5, §4.4, §6.1, §9).

Marks used in this document:

| Mark | Meaning |
|---|---|
| **reuse-as-is** | consume the public artifact unchanged (vendor binary/header, crate, platform API) |
| **adapt (idea)** | independently implement a public *design/state machine* with attribution; no copied expression |
| **reference-only** | read for verification or design; no code, shader, asset or document text copied |
| **genuinely bespoke** | no suitable public implementation for this exact contract; keep in-house |

Short names used below:

- `IL@main` = `DXEGP/Illusion` at `3b7b3f6b28887e6dbd55da9a6562249073fa3fcf` (2026-11-15).
- `IL@tag` = the `v2630.0.3-alpha` release tag at `fd3cb1db0d5419ced2944b39a610a1fe676c8e5c`
  (release published 2026-10-25).
- `MCDR@main` = `NTS-Official/MCDR` at `e58b9f5b2110a2f8b5ee0178331f0cd677bedfde` (2026-11-15).
- `FFX@2.3` = `FidelityFX-SDK` submodule `60f4ea81909200d8542eca14dccb2628b763a9a3`
  ("AMD FSR SDK 2.3.0 - Redstone").
- `FFX@2.4` = the SDK tag `v2.4.0` at `7539ae8b6568ad29ed78a753404351daf3b5cca7` (our pinned SDK).

---

## 0. Verdict in brief

1. **The actual repositories are two, not one.** The JVM mod is
   [`DXEGP/Illusion`](https://github.com/DXEGP/Illusion); the native C++23 DLL is
   [`NTS-Official/MCDR`](https://github.com/NTS-Official/MCDR). `DXRMC` is the project/mod name
   (the mod id is `dxr_mc`), not a repository; `DXEGP/MCDR` is a 404 and
   `NTS-Official/Illusion` resolves to the same `main` as `DXEGP/Illusion`. The release page and
   `origin` use `DXEGP/Illusion`; README badges and the issue tracker use `NTS-Official`.
2. **The licence is LGPL-2.1, not "unknown".** Both repositories' `LICENSE` files are the GNU
   Lesser General Public License Version 2.1 text, and `IL@main`'s `gradle.properties` declares
   `mod_license=GNU Lesser General Public License, version 2.1` (`IL@tag` says `LGPLv2.1`).
   The README's separate "CC0" acknowledgement for portions from DirectXMod does **not** override
   the repository licence. Treat Illusion/MCDR code as **reference-only** for this MIT project;
   adapting a state machine as an independent implementation is allowed, copying or translating
   source is not without an LGPL compliance plan or upstream permission.
3. **The published release is 0.3-alpha for Minecraft 26.3 + NeoForge 26.3.0.95, and it has no ray
   tracing.** The release tag's README says "ray tracing (not implemented)"; the release notes list
   D3D12 backend integration, the 26.3 switch, SMAA/TAA/DLAA, DLSS-SR/DLSS-MFG, a full mesh-shader
   pipeline and VRS tier 2. The RT design docs and the "FSR Redstone 2.3" badge are on `IL@main`;
   the RT code is in `MCDR@main`; both repositories are post-release `main`, unreleased. **Do not
   describe the release as an RT renderer.**
4. **The release is effectively NVIDIA-first, not an AMD/RDNA4 comparator.** It requires shader
   model 6.9 with no SM 5.1 fallback; the release note says "Theoritically only available for RTX
   40s and 50s". FSR upscaling and FSR frame generation are integrated, but AMD FSR Ray
   Regeneration and AMD Radiance Caching are only *probed* (DLL presence/version), not used; the
   denoisers are NVIDIA NRD and DLSS Ray Reconstruction.
5. **No 26.4 and no Fabric evidence.** `minecraft_version=26.3`, `minecraft_version_range=[26.3]`,
   NeoForge `26.3.0.95`, Kotlin for Forge `[6.4.0,6.99.999)`, Java 25. The README's
   "26.4-snapshot-5 already introduced a native DXGI-wrapped presentation path" is a forward-looking
   motivation, not a support claim. There is no 26.4 branch or tag in the public ref list.
6. **The Java/native boundary is Java FFM, and it is well engineered.** At `IL@main` the contract is
   268 `MCDR_API` export declarations, ABI version 47, 43 structure layouts and 255 binding sites
   (`skip` + `skipOptional`), with a version handshake and a two-way field-by-field layout report.
   The docs still say 257 exports / 252 bindings / ABI 44; the header and Kotlin code are the truth.
7. **FFM is not demonstrably a *faster* integration path than our JNI ABI.** It is a *safer,
   more explicit* ABI. Illusion publishes no FFM-vs-JNI microbenchmark; our own measured JNI cost is
   189-276 ns per `pushDescriptors` and about 35 ns per transition, and the larger win is fewer
   crossings (our packed push+draw candidate measures 71-94 ns). Keep JNI v1 for the rewrite;
   prototype a new packed entry point over a C ABI/FFM only if ABI v2 is greenlit.
8. **Our differentiators remain real, but narrower than the prior audit implied.** Illusion is a
   public D3D12 Minecraft backend on NeoForge 26.3, so "first D3D12 renderer" is false. What is
   still unique in evidence: **Fabric + 26.4 + Rust + JNI + RDNA4-only gate + FFX 2.4 with RR 1.2.1
   and Radiance Caching 0.9.0 + factory/bench**. Illusion is ahead on mesh shaders, VRS, three FG
   providers, DLSS RR/NRD, PIX capture and a documented offline-check practice (the `_port/` scripts
   are referenced by the docs but are not committed); it is behind on 26.4,
   Fabric, AMD RR/NRC and an AMD-first release.

---

## 1. Provenance: exact repositories, commits, tags, licences

| Project | Role | URL | Exact revision | Date | Licence |
|---|---|---|---|---|---|
| **Illusion** | JVM mod (Kotlin + mixins) | <https://github.com/DXEGP/Illusion> | `main` = `3b7b3f6b28887e6dbd55da9a6562249073fa3fcf` | 2026-11-15 21:41 +0800 | LGPL-2.1 (`LICENSE`) |
| **Illusion 0.3-alpha** | published pre-release | <https://github.com/DXEGP/Illusion/releases/tag/v2630.0.3-alpha> | tag `v2630.0.3-alpha` = `fd3cb1db0d5419ced2944b39a610a1fe676c8e5c` | 2026-10-25 15:09 UTC | LGPL-2.1 |
| **MCDR** | native C++23 DLL (`MCDR.dll`) | <https://github.com/NTS-Official/MCDR> | `main` = `e58b9f5b2110a2f8b5ee0178331f0cd677bedfde` | 2026-11-15 21:42 +0800 | LGPL-2.1 (`LICENSE`) |
| **FFX 2.3 (Illusion submodule)** | AMD FSR SDK | <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK> | `60f4ea81909200d8542eca14dccb2628b763a9a3` | SDK readme: "AMD FSR SDK 2.3.0 - Redstone" | AMD binary licence (runtime) / MIT (samples) |
| **FFX 2.4 (ours)** | AMD FSR SDK | <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/releases/tag/v2.4.0> | `7539ae8b6568ad29ed78a753404351daf3b5cca7` | 2.4.0 | same split |

### 1.1 The release and `main` are not the same artifact

| Evidence | `IL@tag` (0.3-alpha) | `IL@main` (0.4-alpha) |
|---|---|---|
| `mod_version` in `gradle.properties` | `2630.0.2-alpha` | `2630.0.4-alpha` |
| Release title | "0.3-alpha pre-release for minecraft 26.3+neoforge 0.95" | no release |
| Files in the repository tree | 152 | 293 |
| `docs/` tree | **0 files** | 14 Markdown files, ~8,099 lines |
| README RT wording | "ray tracing (not implemented)" | "Hybrid RT/PT solution is still in very early development" |
| README FSR badge | generic "Powered by Fidelity FX" | "FSR Redstone 2.3" |
| Kotlin files | 76 | 215 |
| ABI version / binding sites | **2 / 167** (`MCDR_ABI.kt` under the old `dev.nts.expdxr` package) | **47 / 255** (`MCDR_ABI.kt:543`, `io.github.dxegp` package) |
| JVM package | `dev.nts.expdxr.*` | `io.github.dxegp.*` |

Two provenance gaps follow:

1. **The tag cannot reproduce the release build by itself.** `MCDR` is an independently managed
   repository; `build.gradle.kts:349-394` stages `../MCDR` when a built DLL exists and **never fails**
   when it does not (`copyNative` "skips (never fails)"). There is no git submodule and no pinned
   `MCDR` commit in the Illusion repo. The release JAR's actual native source commit is therefore
   unknown from the tag alone.
2. **The tag and the advertised release disagree on the version string** (`2630.0.2-alpha` vs
   0.3-alpha). Without the release asset and its build metadata, do not assume the tag is the exact
   binary that was published.

### 1.2 Licence details that matter

- `IL@main` `LICENSE` and `MCDR@main` `LICENSE` are the **GNU Lesser General Public License
  Version 2.1, February 1999** text.
- `IL@main` `gradle.properties:15`: `mod_license=GNU Lesser General Public License, version 2.1`.
  `IL@tag` says `mod_license=LGPLv2.1`.
- The README acknowledgements say "Part code of this project was modified from DirectXMod" under a
  "CC0" heading. That is a credit statement, not a repository licence. No per-file SPDX headers were
  found. The safe reading is: **the repository is LGPL-2.1; the CC0 note is ambiguous and is a legal
  review item if anyone wants to reuse those portions.**
- Our project is MIT (root `LICENSE`) with Apache-2.0-derived portions from DirectXmod (`NOTICE`).
  Do not paste or mechanically translate LGPL-2.1 source into `dx12_mc.dll` or the Rust crates.
  Independent reimplementation of an idea/state machine is the only defensible reuse mode here.

---

## 2. Supported versions and platform reality

| Dimension | Verified value | Evidence |
|---|---|---|
| Minecraft | **26.3 only** | `gradle.properties:9-10` (`minecraft_version=26.3`, `minecraft_version_range=[26.3]`) |
| NeoForge | **26.3.0.95+** | `gradle.properties:21`; `neoforge.mods.toml` dependency `versionRange="[26.3.0.95,)"` |
| Kotlin for Forge | `[6.4.0,6.99.999)` | `gradle.properties:20` |
| Java | **25** | `build.gradle.kts` toolchain 25; README FFM note |
| Kotlin | 2.5.0-Beta2 | `build.gradle.kts` plugin |
| Fabric | **not supported** | No Fabric metadata; NeoForge `modLoader="kotlinforforge"` |
| 26.4 | **not supported / not evidenced** | `[26.3]` range; no 26.4 branch/tag; release title 26.3 |
| Shader model | **6.9 hard requirement, no SM 5.1 fallback** | `MCDR@main` `src/core/d3d12_device.cpp:5920-5942` |
| D3D12 runtime | Agility SDK 619 `D3D12Core.dll` next to `MCDR.dll`; DXC 1.9.2502+ | same comment, `:5932-5942` |
| Release hardware claim | "Theoritically [sic] only available for RTX 40s and 50s" | release Atom text, 2026-10-25 |

Do not write "Illusion supports 26.4" anywhere. The only 26.4 mention is a forward-looking note in
the README about Minecraft's new native DXGI-wrapped presentation path; it is not a release or a
branch. The public ref list at the audit time is `main`, `rebuild/rtx-pipeline` and the
`v2630.0.3-alpha` tag.

---

## 3. Architecture map

```
JVM (Kotlin, 215 .kt files, ~45.8k Kotlin+Java lines)
  io.github.dxegp.d3d12.backend.*            D3D12Backend / Device / CommandEncoder / RenderPass
  io.github.dxegp.d3d12.extern.MCDR_ABI.kt   255 downcall bindings, 43 MemoryLayout mirrors
  io.github.dxegp.experimental.{raytracing,superresolution,framegen}.*
        |  java.lang.foreign (FFM), SymbolLookup.libraryLookup + invokeExact
        v
MCDR.dll (C++23 modules, 54 source/header files, ~48k lines)
  include/mcdr_abi.h                          268 extern "C" exports, ABI 47, POD bridge
  src/c_abi/abi_*.cpp                         validation, POD packing, error translation
  src/module/** + src/core/**                 D3D12 device, surface, async, RT, SR, FG
  src/advanced/**                             DLSS/DLSS-G, FSR/FSR-FG, XeSS/XeSS-FG, NRD
        v
ID3D12Device / queues / swapchain / DXR state objects / DispatchRays
```

Native source layout is visible at
<https://github.com/NTS-Official/MCDR/tree/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/src>:
`core/` (device, surface, async, descriptor allocator, RT frame), `advanced/` (vendor SDKs),
`c_abi/` (11 translation units), `module/` (C++23 interface units).

The JVM side is a Kotlin implementation of the Blaze3D GPU abstraction (`GpuDevice`,
`CommandEncoder`, `RenderPass`, etc.) under the `io.github.dxegp` namespace. It is not a mixin-only
present hook: the whole renderer is replaced, like this repo.

---

## 4. Java/native boundary: FFM at 268 exports, not JNI

### 4.1 The contract

`IL@main/docs/misc/ffm-abi.md` and `MCDR@main/docs/c_abi/README.md` describe one C ABI with seven
hard rules:

| Rule | Implementation |
|---|---|
| C linkage only | Every export is `extern "C"` + `MCDR_API` + `MCDR_CALL` (`__cdecl` on Windows) |
| One aggregate definition | `MemoryLayout.structLayout` mirrors each cross-boundary struct, including every `_padN` |
| Opaque handles | `mcdr_object*`, `mcdr_command_ctx*`, `uint64_t`; never dereferenced across the boundary |
| Caller-allocated UTF-8 strings | two-phase probe (needed length, then buffer); native writes `size-1` + NUL |
| No exceptions across the boundary | bool/tri-state `int32_t`; details in thread-local `mcdrLastError()` |
| Arrays are `(pointer, count)` | no JNI arrays; no length hidden in an element |
| One upcall type | `mcdr_fence_callback_fn` with an integer user handle; native never holds JVM objects |

The ABI version is dual: compile-time `MCDR_ABI_VERSION` (47u at `MCDR@main`
`include/mcdr_abi.h:46`) and runtime `mcdrABIVersion()`. Both must match, or loading fails hard.

### 4.2 Actual scale (code, not the stale docs)

| Metric | Docs claim | Actual at `IL@main` / `MCDR@main` |
|---|---|---|
| Native exports | 257 | **268** `MCDR_API` declarations in `mcdr_abi.h` |
| Kotlin bindings | 252 | **255** `= skip(...)` / `= skipOptional(...)` sites (182 required, 73 optional) |
| ABI version | 44 | **47** (`mcdr_abi.h:46`; `MCDR_ABI.kt:543`) |
| Mirrored structs | 40 checked (38 field-checked, 425 fields) | **43** `structLayout(...)` declarations in `MCDR_Layout.kt` |
| Signature mismatches | 0 | not re-run here; the docs describe a machine-local `_port/abi_check.py` (not in the public tree) |

`MCDR@main/docs/c_abi/README.md` is even further behind: it says 205 exports and
`MCDR_ABI_VERSION 7u`. **Do not use either doc as the contract; the header and Kotlin code are the
only current truth.**

The release tag is an earlier ABI generation: `IL@tag`'s `MCDR_ABI.kt` lives under
`src/main/kotlin/dev/nts/expdxr/d3d12/extern/`, declares `MCDR_ABI_VERSION = 2`, and has 167
`skip`/`skipOptional` sites. The 47/255 numbers above are post-release `main`, not the published
0.3-alpha. Any "what does Illusion do" statement must say which of the two it means.

### 4.3 Self-check design (the genuinely good part)

Two levels, both worth imitating conceptually:

1. **Before the DLL exists:** `MCDRLayout` class-init asserts `EXPECTED_C_SIZES` against hand-written
   constants. This catches a wrong mirror without a native build.
2. **At load:** `mcdrABILayout(&fields, &count)` returns a `(name, offset, size)` table for every
   field; `verify()` compares it with the Kotlin `describe()` output in both directions and reports
   all problems at once, not just the first. `mcdr_dlss_constants` is still only size-checked, not
   field-checked, so an internal offset error in that struct would pass.

The docs record four real padding bugs that this scheme caught: `mcdr_input_element_desc` (pointer at
32, not 28), `mcdr_depth_state_desc` (2 load-bearing trailing pad bytes), `mcdr_fg_dispatch`
(92 vs 96 bytes), and `mcdr_sr_caps`/`mcdr_fg_caps` (`char note[28]` must be one named sequence).

### 4.4 Threading and lifetime rules

- `Arena.ofShared()` holds the library lookup and upcall stubs for the process lifetime; it is never
  closed.
- Per-call `Arena.ofConfined()` cannot cross threads; frame-path scratch is `ThreadLocal` per worker.
- The fence upcall runs on a native `std::thread`, not a JVM thread; an exception escaping it kills
  the JVM, so it catches `Throwable` itself.
- Native RT frame resources are borrowed handles owned by native; the JVM must not destroy them.

### 4.5 Is FFM a better integration path than our JNI ABI?

**Short answer: not for this rewrite.** FFM is a better *boundary design*, not a proven faster
mechanism.

What FFM genuinely buys:

- No `JNIEnv*`, `jclass`, `GetMethodID`, `RegisterNatives`, local/global refs, or mangled `Java_*`
  symbols. The contract can be one C header.
- A typed `FunctionDescriptor` + `invokeExact` call site, bound once; missing optional exports can
  degrade a single feature instead of failing the whole class.
- A layout report that can be checked field-by-field at runtime; this is the strongest single idea in
  Illusion's ABI and is independent of FFM (we could add the same report over JNI).
- No exception can cross the boundary by construction; errors are values.

What it does not buy:

- **No demonstrated speed win.** Illusion publishes no per-call FFM number, and this audit ran none.
  The dominant cost is the number of crossings, not the JNI-vs-FFM trampoline. Our own measured JNI
  path is 189-276 ns per guarded `pushDescriptors` and about 35 ns per transition; the packed v2
  candidate is 71-94 ns. A wholesale FFM migration would not touch the 1,188 draws/frame problem.
- **Migration risk is large.** Our frozen contract is 197 Java natives / 199 `Java_*` exports
  (`renderer/docs/ABI.md:10-13`), with 197 pinned descriptors and a package name embedded in every
  symbol. `docs/ABI-V2-PLAN.md` records "no FFM/jextract consumer, and none planned before parity".
- **New failure modes.** `invokeExact` signature errors are runtime `WrongMethodTypeException`s, not
  compile errors; confined arenas cannot cross the render worker threads; upcall exceptions kill the
  JVM. Illusion's docs spend a whole section on these traps.

Recommendation: **keep JNI v1** for the Rust rewrite. If ABI v2 is approved, prototype a **new
packed push+draw entry point** with a C header + FFM shim behind a flag, measure it against the JNI
packed shape, and keep the existing 199 exports untouched. Also consider adding a runtime
name/offset/size layout report to the JNI surface (a small new export) because that is the part of
Illusion's design with the clearest payoff and the least migration cost.

---

## 5. FSR/FG/RR/NRC: what is actually implemented

This is the section where the marketing badge and the code diverge most.

| Feature | Illusion (`IL@main` / `MCDR@main`) | Status | Ours (`renderer/`, `native/`) |
|---|---|---|---|
| FSR upscaling | `amd_fidelityfx_upscaler_dx12.dll`, `ffx_upscale.h`, `ffxCreateContextDescUpscale`; flags DEPTH_INVERTED, MV jitter cancellation, HDR; no `ffxCreateContextDescUpscaleVersion` in the desc chain | **implemented, but generation not evidenced.** FFX 2.3 ships FSR Upscaler 3.1.5 and ML-Upscaler 4.1.1; without the version descriptor the code is consistent with the FSR 3.1.5 path, not FSR 4 ML. Do not claim FSR 4 | FFX 2.4 ML upscaler **4.1.2**, version descriptor set (`renderer/crates/ffx/src/api.rs:73-74, 299-302`) |
| FSR Frame Generation | `amd_fidelityfx_framegeneration_dx12.dll`; ML FG **4.0.1** + swapchain **3.1.7**; `ffxCreateContextDescFrameGenerationSwapChainWrapDX12` + `...SwapChainVersionDX12`; UI resource registration with premul alpha + internal double buffering | **implemented** | FFX 2.4 FG **4.0.2** + swapchain **4.0.0** (`api.rs:729-731`); `amd_fg.cpp` carries both version descs |
| AMD FSR Ray Regeneration | `amd_fidelityfx_denoiser_dx12.dll` appears only in the capability probe (`d3d12_rtx_probe.cpp:682, 703`); no ABI export, no context, no dispatch | **not implemented** | FFX 2.4 RR **1.2.1** integrated (`api.rs:379-382`; `native/src/fsr_ray_regeneration.cpp`) |
| AMD Radiance Caching / NRC | `amd_fidelityfx_radiancecache_dx12.dll` appears only in the probe (`d3d12_rtx_probe.cpp:683, 708-711`); `external/nrc` (NVIDIA NRC) has no non-`external/` source references | **not implemented** | FFX 2.4 Radiance Caching **0.9.0** integrated (`api.rs:637-729`; `native/src/fsr_radiance_cache.cpp`) |
| DLSS Ray Reconstruction | Streamline `sl::DLSSDOptions` / `slEvaluateFeature` in `d3d12_dlss.cpp:2986-3041`; RT docs §§24-25 | **implemented (NVIDIA)** | out of scope (AMD product) |
| NRD | `external/nrd`; `nrd::Denoiser::REBLUR_DIFFUSE` + `REBLUR_SPECULAR` (`d3d12_nrd.cpp:34-36`); `mcdr_dx12RtFrameDenoise` | **implemented (NVIDIA)** | not used (we use FSR RR/NRC) |
| Mesh shader terrain / VRS | meshlet terrain, VRS tier 2, SM 6.9 | **implemented; NVIDIA-first release** | our terrain is IMR; no mesh shader path |

Key consequence: the badge **"FSR Redstone 2.3" means the SDK version, not that AMD RR/NRC run**. The
project's denoising stack is DLSS-D/NRD on the NVIDIA path; AMD's ray-regeneration and radiance-cache
DLLs are detected so the UI can report them, but they are never created. This is the single most
important correction to the brief's phrasing "FSR/FG/RR/NRC implementation".

### 5.1 FSR upscaling details worth comparing

`d3d12_fsr.cpp:512-536` builds:

```
ffxCreateContextDescUpscale
  -> ffxCreateBackendDX12AllocationCallbacksDesc (heap allocator callbacks)
     -> ffxCreateBackendDX12Desc (ID3D12Device*)
```

It does **not** append `ffxCreateContextDescUpscaleVersion`. Our `fsr4_upscale.cpp:653-657` does, and
our Rust `loader.rs:699-716` does. FFX 2.3's header still defines the version descriptor, and the
docs say it "must be set to FFX_UPSCALER_VERSION"; the absence is therefore a real behavioural
question, not a style difference. Flag it for an in-game probe if anyone wants to know whether
Illusion's FSR path is FSR 3.1.5 or FSR 4 4.1.1.

The dispatch mapping is conventional and matches ours in the important places: reverse-Z depth
(`DEPTH_INVERTED`), render-resolution motion vectors with `motionVectorScale=1`, jitter cancellation
only when the MV is unjittered, HDR flag from `hdrInput`, `preExposure`, `reset`, near/far/FOV,
`viewSpaceToMeters=1`. The output is UAV, then restored to `RENDER_TARGET` for the GUI/blit. Known
defects include `caps.externalHeap = 0` despite the heap callback, a requirement that the output be a
`USAGE_STORAGE` texture (otherwise `Close()` returns `E_INVALIDARG 0x80070057`), and a jitter-phase
formula instead of querying the runtime.

### 5.2 FSR-FG details worth comparing

`d3d12_fsffg.cpp`:

- Loads `amd_fidelityfx_framegeneration_dx12.dll` by absolute module-directory path first, then by
  bare name (`:101-105`).
- Wraps the app's DXGI chain; `ffxCreateContextDescFrameGenerationSwapChainVersionDX12` at `:611-617`,
  `ffxCreateContextDescFrameGenerationVersion` at `:629-635`, `...Hudless` at `:640-647`.
- Registers the UI-only texture with `FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_USE_PREMUL_ALPHA |
  ...ENABLE_INTERNAL_UI_DOUBLE_BUFFERING` (`:233-243`).
- `numGeneratedFrames` is clamped to 0..3 and `presented = generated + 1` (`:182`).
- Destroy order is `Configure(enabled=false)` -> `WaitForPresents` -> destroy FG -> destroy swapchain
  (`:738`). Calling only `shutdown` leaves the context in the process and poisons the next provider.
- The host refreshes a per-frame `chainOwner` snapshot atomically because `fillCaps` is called under
  the registry lock and `fgChainOwner()` would otherwise self-deadlock (`d3d12_framegen.cpp:86-88`).

Our `native/src/amd_fg.cpp` is the same family of solution but with FFX 2.4: it has
`ffxCreateContextDescFrameGenerationSwapChainVersionDX12`, `...ForHwndDX12`, a 4-slot HUD shadow ring,
and a callback that composes the HUD after interpolation (`docs/AMD-FG-INTEGRATION.md:106-145`;
`docs/FRAMEGEN-26.4-COLDSTART-FIX.md`). The Illusion state machine is still a useful checklist; see
§9.

### 5.3 The three FG providers

Illusion supports DLSS-G, FSR-FG and XeSS-FG behind one `IFrameGenProvider` registry:

| | DLSS-G | FSR-FG | XeSS-FG |
|---|---|---|---|
| Chain ownership | Streamline proxy (`SL_PROXY`) | wraps app chain (`FSR_WRAP`) | wraps app chain (`XESS_WRAP`) |
| Needs independent world layer | no | yes | yes |
| Needs UI texture | no | yes | yes |
| Needs depth/MV | SL-provided | yes | yes |
| Latency | Reflex | Anti-Lag 2 (header only, no DLL) | XeLL |
| Max generated per submit | 5 | 2 | SDK-reported |
| Runtime in release JAR | no | no | yes |

The provider abstraction is `FgRegistry` + `IFrameGenProvider` in `d3d12_framegen.cpp`; the vendors'
headers are confined to one TU each. This is a clean design, but it is broader than our AMD-only
product needs. The reusable part is the **state machine**, not the three-provider table.

---

## 6. Swapchain, present and DXGI

### 6.1 Native swapchain

`MCDR@main` `docs/surface/README.md` §2 and `src/core/d3d12_surface.cpp`:

| Property | Value |
|---|---|
| Back buffers | **3** (`kSurfaceBufferCount = 3`, `src/module/core/mcdr_device.cppm:1352`) |
| Format | `R16G16B16A16_FLOAT` when HDR, else `R8G8B8A8_UNORM` |
| Swap effect | `FLIP_DISCARD` (tiers 0/1) or `FLIP_SEQUENTIAL` (tier 2/composition) |
| Flags | tier 0 `ALLOW_TEARING`; tier 1/2 zero |
| Scaling | `DXGI_SCALING_STRETCH` (1:1 client area) |
| Alpha | `UNSPECIFIED` for HWND; `PREMULTIPLIED` for composition |
| Fallback | tier 0 -> tier 1 -> tier 2 -> `CreateSwapChainForComposition` + DirectComposition |
| Window association | only `DXGI_MWA_NO_ALT_ENTER` (`d3d12_surface.cpp:478`) |
| Present modes exposed | `{0, 2, 3}`; mode 1 becomes FIFO because flip model has no mailbox equivalent |
| Tearing conditions | allow-tearing opt-in, non-composition, tier 0, `presentMode=0`, not exclusive |
| Resize flags | must match creation flags, or `ResizeBuffers` returns `DXGI_ERROR_INVALID_CALL` |

The blit is a full-screen triangle draw, not `CopyTextureRegion`, because it handles size mismatch,
format mismatch and sRGB->scRGB encoding in one path. Readback is broken on HDR chains (fixed
`w*4` / `R8G8B8A8_UNORM` footprint), so do not copy that code.

### 6.2 FG chain ownership and present ordering

This is the most transferable state machine in the project. `IL@main/docs/framegen/README.md`
§§1.2-2.6:

```
desiredMode / desiredFrames   (what the user wants; settings layer)
        |
        v  (next frame start, never inside Present)
picked  -> applied -> chainOwner (APP_NATIVE | SL_PROXY | FSR_WRAP | XESS_WRAP)
        |
        v
fgBeforePresent -> Reflex sleep -> swapChain->Present -> Reflex after -> fgAfterPresent
```

- `picked` = chosen backend; `applied` = provider actually built; `chainMode` = chain built for
  no-FG vs FG; `chainOwner` = who owns the chain. The UI must show failure reasons, not "ready".
- Three frame IDs: `appFrameId` (per render frame), `backendFrameId` (strictly +1 per SDK
  submission), `presentId` (only real presents; not reset by resize/backend switch). Losing
  continuity makes the SDK drop generated frames.
- Retry cadence: `ENSURE_RETRY_FRAMES = 30` present intervals (~0.5 s at 60 fps).
- Warning grace: `USABLE_GRACE_FRAMES = 300` (~5 s) before the first "desired but not built" warning.
- Rollback: `ROLLBACK_FRAMES = 60` consecutive unavailable presents -> shutdown, clear `applied` and
  `desiredMode`, set `rebuildPending`; the chain returns to native at the next frame start.
- Rebuild triggers: chain mode crossing 0, resize, rollback, or a failed wrap. Rebuild is at frame
  start, never mid-Present.
- `fgState()` packs `desiredMode | chainMode << 8 | active << 16 | rebuilds << 24` into one int so a
  status read is one call and atomic.
- Exclusive fullscreen + FG rebuild is explicitly refused; the code documents that the chain is
  already detached and the screen freezes until fullscreen exits. Do not copy that failure; treat it
  as a test case.

### 6.3 HUD-less / UI composition contract

- The UI texture is the **GUI target at window size**, `RGBA8`, cleared to `(0,0,0,0)`, drawn with
  premultiplied alpha; the backend is told `USE_PREMUL_ALPHA`.
- The handle is pushed only when the GUI target is created/rebuilt, and unregistered when it goes
  away. Pushing a stale handle is a use-after-free; the FSR path probes it with
  `resourceIsUsable()`/`__try/__except` and logs `frame inputs were released under us`.
- Hudless mode is decided on the JVM side at frame boundaries; `setUiComposition(1)` means "the next
  backbuffer is world-only, compose the UI once"; `0` means "do not compose again or the HUD doubles".

Our `docs/AMD-FG-INTEGRATION.md` solves the same problem differently: a native 4-slot HUD shadow copy
is taken before the callback, and the callback arms only after its first successful compose. That is
safer than borrowing a GUI target across queues, and it is a place where **we are ahead**; the
Illusion contract is still a good checklist for unregister-on-rebuild and premul alpha.

### 6.4 Our DXGI surface vs theirs

| Aspect | Illusion | Ours |
|---|---|---|
| Back buffers | 3 | **4** (`native/src/dx12_device.h:839`) |
| Tiers | FLIP_DISCARD+tearing -> FLIP_DISCARD -> FLIP_SEQUENTIAL -> composition | same family in `native/src/dx12_surface.cpp:137-141, 185-188` |
| HDR | scRGB `R16G16B16A16_FLOAT` | HDR10 PQ + paper-white (`docs/HDR10-2026-12-13.md`) |
| 26.4 `isDXGI` | not applicable (26.3 API) | `Dx12GpuSurface.isDXGI()` exists (`Dx12GpuSurface.java:61`); the adapter still names the 26.4 `dxgiSurface` feature `vsync` and ignores it (prior audit) - verify/fix |
| FG wrap | `ffxCreateContextDescFrameGenerationSwapChainWrapDX12` (+ version) | same, plus `...ForHwndDX12`; `amd_fg.cpp:523-535` |
| Present modes | 0/2/3; mode 1 falls to FIFO | see our surface/probe |

Do not change the back-buffer count on the strength of this comparison. Four vs three is a
trade-off, not a defect; any change must be measured with the steady-state harness.

---

## 7. RT scene

### 7.1 What `main` actually contains

`IL@main/docs/rt/README.md` (3,392 lines) and `MCDR@main/docs/advanced/rt-frame.md` (989 lines)
describe a large, working-in-progress DXR path:

- **Geometry export** from the Minecraft section meshes: 28-byte vertex stride, u16/u32 indices,
  per-quad data; immutable geometry snapshots; content identity and reuse; staging upload; a 256 MiB
  vertex / 64 MiB index / 8 MiB quad budget.
- **Acceleration structures**: per-section/layer BLAS with a key, TLAS instance table, refit/rebuild,
  a scene candidate/publish/local-invalidation state machine, and a coverage protocol with bounded
  and unbounded (`unknown`) flags. Unproven space is not treated as empty.
- **G-Buffer pass**: five color attachments plus depth; replay/capture tokens so the original pass
  can be replayed in the RT frame; separate motion-vector pass after the main hit-depth update.
- **Tracing**: DXR state object + SBT + `DispatchRays`; `RAW` path skips denoise; `RR` tries DLSS-D
  and falls back to NRD; `NRD_SR` uses REBLUR diffuse/specular; an experimental Work Graph path
  exists with a DXR fallback.
- **SBT layout** (`docs/rt/README.md` §16.4): 64-byte record stride, raygen at 0, miss at 64, hit
  groups at 128/192/256, 320 bytes total; each record is 32-byte identifier + 32-byte local root
  arguments; identifiers are taken from the hit-group export names (`HITOPAQUE`, `HITCUTOUT`,
  `HITINVALID`), not the closest-hit function names. A wrong identifier silently invalidates the
  whole SBT.
- **Root signature** is the same as the compute root signature deliberately; SBT is an upload-heap
  buffer; state object and SBT are recreated per shader pack.
- **Denoise/upscale**: NRD guides (packed normals, roughness, viewZ, motion), DLSS RR, independent
  SR after NRD, composite with the original color. The doc is careful that "dispatch happened" is
  not "visual quality passed".

At `IL@tag` none of this exists: the README says "ray tracing (not implemented)" and the `docs/` tree
is empty. The RT work is post-release.

### 7.2 Our RT vs theirs

| Aspect | Illusion | Ours |
|---|---|---|
| API | DXR 1.1 state object + SBT; Work Graph experiment | DXR state object + SBT (`renderer/crates/rt`) |
| Terrain | mesh-shader/meshlet path; no IMR fallback | IMR; packed 26.4 face decode (`renderer/docs/VERTEX-DECODE.md`) |
| Denoise | NVIDIA NRD REBLUR + DLSS RR; AMD RR/RC probe only | FSR RR 1.2.1 + Radiance Caching 0.9.0 integrated |
| Scene model | immutable snapshots, candidate/publish/local invalidation, coverage flags | per-section/layer BLAS, water TLAS, sun mask, gbuffer/replay |
| SBT | 64 B records, 320 B table, hit-group export identifiers | same 64 B-start hazard documented in `AGENTS.md`; keep a unit test |
| Shader model | 6.9 hard, no fallback | our product gate/Agility path; no need to copy |

The reusable value is the **list of hard-won invariants**, not code: SBT start alignment, hit-group
export names, sky depth as `0`/sentinel (never far-plane linear depth), packed face stride, motion
vector sign and units (`current -> previous`, pixels), jitter and content offset separation, NRD/FSR
viewZ being projection distance not radial distance, and "unknown space is not empty space".

### 7.3 Known limitations (consolidated)

This is the list that matters when someone asks "can we just use Illusion?" The sections above give
the code evidence; this table is the summary. It is deliberately conservative: if a limitation is
only in the release, in `main`, or in a doc, the "where" column says so.

| # | Limitation | Where / evidence | Impact |
|---|---|---|---|
| 1 | **0.3-alpha has no ray tracing** | `IL@tag` README: "ray tracing (not implemented)"; no `docs/` tree | the published release is a raster/upscaling mod; RT is unreleased `main` work |
| 2 | **SM 6.9 hard requirement, no SM 5.1 fallback** | `MCDR@main/src/core/d3d12_device.cpp:5920-5942`; release note says "Theoritically [sic] only available for RTX 40s and 50s" | not a general AMD/RDNA4 release; old GPUs get an error, not a fallback |
| 3 | **No 26.4, no Fabric** | `gradle.properties:9-10,21`; NeoForge metadata | cannot be used as a 26.4/Fabric comparator in the shipped form |
| 4 | **AMD FSR RR and NRC are not integrated** | `d3d12_rtx_probe.cpp:682-711` only; no ABI export/context | the "FSR Redstone" badge is an SDK version; denoising is DLSS RR/NRD |
| 5 | **FSR 4 ML generation not evidenced** | `d3d12_fsr.cpp:512-536` has no `ffxCreateContextDescUpscaleVersion` | likely FSR 3.1.5 path; do not claim FSR 4 |
| 6 | **DLSS/FFX runtimes are not shipped** | README; `build.gradle.kts:559-606`; `docs/framegen/README.md` §1.5 | release build reports DLSS/FSR unavailable until the user installs vendor DLLs |
| 7 | **Native source is not pinned; release tag is not reproducible** | `build.gradle.kts:349-394` uses `../MCDR` and skips if absent; no submodule; tag `mod_version=2630.0.2-alpha` vs 0.3-alpha | cannot audit the exact DLL that shipped from the tag |
| 8 | **ABI docs are stale** | Illusion docs: 257/252/ABI 44; actual 268/255/47. MCDR docs: 205/ABI 7; actual 268/47 | do not trust the docs as a contract |
| 9 | **Surface state-machine defects** | `docs/surface/README.md` §7: exclusive fullscreen + FG rebuild freezes; HDR readback wrong stride; direct backbuffer/clear does not set `blittedThisFrame`; `ResizeBuffers` failure can leave `backBuffers` empty; 250 ms destroy wait; one host window; minimized path unused | real freeze/black-screen/freeze-on-resize failure modes |
| 10 | **Device/descriptor defects** | `docs/device/README.md` §10: descriptor ring exhaustion silently reuses the previous SRV table; RTV heap never reclaims; debug layer and Agility are mutually exclusive; unsupported VRS can black-screen; self-sampling only logged | silent wrong bindings and hard failures at scale |
| 11 | **FG defects** | `docs/advanced/framegen.md` §8: XeSS `presented_` is non-atomic; FSR-FG ignores view/projection constants; "dynamic" mode has no auto algorithm; switching FG backend requires restart; `uiCompositionReady` semantics differ; Anti-Lag 2 is header-only | state/latency bugs that only show under load or switch |
| 12 | **Generic multi-draw is still per-draw** | `D3D12RenderPassBackend.kt:625-639,1259-1266` | MDI does not remove the per-draw call cost; only terrain uses the meshlet indirect path |
| 13 | **Terrain is mesh-shader-only, no IMR fallback** | `D3D12RenderPassBackend.kt:641-...`; release notes | unsupported mesh shaders mean missing terrain, not a slower path |
| 14 | **RT/hybrid path is early and main-only** | `IL@main` README warning; `docs/rt/README.md`; no release | RT quality/performance is not a shipped claim |
| 15 | **Project status is explicitly experimental** | README: "may never be introduced to a real production environment"; "vibe coding"; "Hybrid RT/PT ... very early development" | treat as a research comparator, not a stability oracle |
| 16 | **Probe DLLs are never unloaded; adapter-switch cache must be reset manually** | `docs/advanced/rt-probe.md` §9 | stale capability data after a GPU switch until `resetRtxSupportCache()` |

## 8. Render pass, subpass, multi-draw and DXGI handling

### 8.1 Render pass / subpass

| | Illusion (26.3) | Ours (26.4) |
|---|---|---|
| API shape | `createRenderPass(RenderPassDescriptor)` reads `colorAttachments()`, `depthAttachment()`, `renderArea`; no `RenderPassLayout` | `createRenderPass` reads `descriptor.attachments()` + `layout.subpass(0)` (`Dx12CommandEncoderBackend.java:198-213`) |
| Subpasses | no concept | `nextSubpass()` warns and keeps drawing in subpass 0 (`Dx12RenderPassBackend.java:209-216`) |
| Viewport | `setViewport()` override; native pass opens at full attachment, scissor = render area | same policy, with a one-time warning (`Dx12RenderPassBackend.java:199-207`) |
| Verdict | a 26.4 port would have to build the layout/subpass model from scratch | **we are ahead but incomplete**: subpass 0 only; 26.4 OIT's three `OitStage` subpasses would render into subpass 0 with only a one-time warning |

The immediate action is ours, not Illusion's: either implement the OIT subpasses
(`DEPTH_BOUNDS`/`TRANSMITTANCE`/`ACCUMULATE`) or turn the silent fusion into a hard diagnostic. The
prior audit already flags this; this document confirms that Illusion is no help here because it
predates the API.

### 8.2 Multi-draw

Both projects have the same *generic* weakness and different *terrain* strategies:

| | Illusion | Ours |
|---|---|---|
| `multiDrawIndexed(IntBuffer, ...)` | loops `drawIndexed` per entry (`D3D12RenderPassBackend.kt:625-632`) | loops `drawIndexed` per entry through JNI (`Dx12RenderPassBackend.java:921-929`) |
| separate-index multi-draw | throws `UnsupportedOperationException` (`:635-639`) | throws (`:932-936`) |
| non-indexed `multiDraw` | loops `draw` (`:1259-1266`) | loops `draw` (`:1090-1099`) |
| terrain | `drawIndexedIndirect` -> meshlet path; no IMR fallback (`:641-...`) | `maxDrawIndirectDrawCount=0`; vanilla per-draw/interleaved strategy (`Dx12Device.java:988-995`) |
| non-terrain batches | `drawMultipleIndexed` with parallel bundle recording (min 24 draws, max 512 draws/bundle) (`:1211-1250`) | async bundle path exists in C++; the prior audit recommends retiring it from the product; JNI per-draw remains |

The transferable idea is **not** the meshlet code (SM 6.9, NVIDIA-first release, no fallback). It is
the argument-buffer/indirect shape: build one draw-argument buffer and issue one native call per
batch. Our own packed push+draw candidate already measures 71-94 ns vs 189-276 ns for the guarded
six-array shape, and the transition is ~35 ns, so the next win is fewer calls, not a different
trampoline.

### 8.3 DXGI presentation

Illusion's DXGI model is a clean 4-state machine (`APP_NATIVE`, `SL_PROXY`, `FSR_WRAP`,
`XESS_WRAP`) around a 3-backbuffer flip chain with a composition fallback. Ours is a 4-backbuffer
flip chain with a 26.4 `isDXGI` surface flag and an FFX 2.4 FG wrapper. The comparison yields three
concrete checks, not a rewrite:

1. Ensure every chain rebuild happens at frame start and clears `bufferHeld` / `blittedThisFrame`
   exactly as `presentSurface` does; Illusion documents the freeze that follows getting this wrong.
2. Ensure the FG UI resource is unregistered when the GUI target is recreated, or the callback will
   sample a freed texture; Illusion's `resourceIsUsable` SEH probe is evidence that this is a real
   failure mode.
3. Ensure present counts (`rendered` vs `presented`) are reported separately so FG uplift is not
   double-counted; both projects use a present callback and both need PresentMon/frame-type
   validation.

---

## 9. FFX 2.3 vs 2.4: exact differences

Illusion pins `FFX@2.3` ("AMD FSR SDK 2.3.0 - Redstone"); our repo pins `FFX@2.4`. The technique
versions are:

| Technique | FFX 2.3 (Illusion) | FFX 2.4 (ours) | Change that matters |
|---|---|---|---|
| FSR Temporal (2.x) | 2.3.4 | 2.3.4 | none |
| FSR Upscaler (3.x) | 3.1.5 | 3.1.6 | precision/reprojection fix in 2.4 |
| FSR Upscaling (ML, 4.x) | 4.1.1 | **4.1.2** | 4.1.2 adds RX 6000/RDNA2, Strix Halo/Gorgon Halo and an optimized model for Ryzen AI; not a documented image-quality claim for RDNA4 |
| FSR Frame Generation (3.x) | 3.1.6 | 3.1.6 | none |
| FSR FG Swapchain (3.x) | 3.1.7 | 3.1.7 | same family |
| **FSR Frame Generation (Swapchain) 4.0.0** | **absent** | **present** | driver-assisted frame pacing (RX 9000/RDNA4 + Adrenalin 26.10.1+), PresentMon integration, Vulkan parity |
| FSR Frame Generation (ML, 4.x) | 4.0.1 | **4.0.2** | refactoring/stability; fixes in 4.0.1 for MV pre-processing and camera binding |
| FSR Ray Regeneration | 1.2.0 | **1.2.1** | 1.2.1 adds standalone AO/specular-occlusion denoising, fixes memory-usage queries, adds `NON_ENCODED_ALBEDO` alias |
| Radiance Caching (preview) | present | present | 0.9.0 preview in 2.4 |

API/build-level 2.4 notes:

- 2.4 adds shader-blob decompression (currently Vulkan-only), SDK-driver communication
  improvements, **effect DLL lookup next to the loader DLL** in addition to the executable folder,
  and automatic driver override for FG swapchain for games on SDK 2.1+ / FG-swapchain 3.1.6+.
- 2.3 introduced breaking RR 1.2.0 API changes (matrix API, signal API, signed linear depth,
  removal of fused mode) and deprecated all SDK v1 effects.
- 2.4's known-issues list explicitly says FSR RR and NRC samples are unsupported on Vulkan; 2.3's
  readme only says Vulkan is not supported for samples generally.

Consequences for us:

1. **Do not copy Illusion's FFX host code into our FFX 2.4 host.** The structs and descriptor chains
   changed; our `renderer/crates/ffx/src/api.rs` has the 2.4 sizes and version constants
   (`4.1.2`, `1.2.1`, `0.9.0`, `4.0.2`, `4.0.0`).
2. **Keep the 4.0.0 FG swapchain.** It is the RDNA4-specific driver-paced path; Illusion's 3.1.7
   chain cannot use it. This is a real product advantage, not a patch-level difference.
3. **Keep RR 1.2.1's standalone AO/specular-occlusion option in mind.** Our RR host currently runs
   the full RR path; the 1.2.1 standalone signals could reduce cost for an AO-only mode, but that is
   a new feature, not a port.
4. **Do not upgrade/downgrade the SDK without an owner gate.** The 2.4 provider versions are pinned
   in `renderer/crates/ffx/src/api.rs`; changing them changes descriptor sizes and must update the
   compile-time asserts.

---

## 10. Signed DLLs and loading patterns

### 10.1 Illusion's pattern

- **Release JAR ships only XeSS + Microsoft D3D12Core/DXC**; DLSS (`nvngx_*.dll`, `sl.*.dll`) and
  AMD FidelityFX (`amd_fidelityfx_*.dll`) are **not** redistributed. `build.gradle.kts:559-606`
  separates `vendorJarLibs` (redistributable) from `vendorDevLibs` (development only).
- Everything extracts to `<user.dir>/dxrmc/` **before** `libraryLookup`; extraction compares content,
  not timestamps, because JAR entry timestamps are pinned to 1980. A missing vendor DLL degrades one
  feature, never fails the mod load.
- Search order is **module directory first, bare name second**; for NGX it also calls
  `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS | LOAD_LIBRARY_SEARCH_USER_DIRS)`,
  `SetDllDirectoryW`, and `AddDllDirectory` (all logged with return values). There is no `FreeLibrary`
  in the probe path, so loaded SDK DLLs stay resident for the process.
- FFX probe reads the **file version resource** even if the loader fails (`fileVersionOf`), so the UI
  can report "file present, 2.3.0.0" vs "not found". The loader DLL's five entrypoints must all
  resolve, or the probe reports an SDK/header mismatch rather than "loaded".

### 10.2 Our pattern

- We **do** ship five AMD-signed FFX 2.4 DLLs (binary redistribution is allowed by the AMD binary
  licence, with notice; `docs/DLL-BUNDLE-NOTICES.md`). Our Rust loader
  (`renderer/crates/ffx/src/loader.rs:1-25`) is stricter than Illusion's: explicit env dirs, then the
  `dx12_mc.dll` directory, then the canonical `amd_fidelityfx_loader_dx12.dll`; bare-name/system
  lookup is disabled unless `DX12_ALLOW_SYSTEM_FFX=1`; every candidate with a directory is loaded by
  absolute path; the provider is preloaded next to the loader.
- We already version-gate and hash-pin the five DLLs; keep that. The 2.4 SDK's "effect DLLs next to
  the loader" lookup is compatible with our order.

### 10.3 What to adapt

- Add a **file-version report even on load failure** (read the version resource, do not load) and an
  **all-or-nothing entrypoint check**. Both are cheap and make support logs decisive.
- Add a "provider matrix" probe that prints loader/upscaler/FG/RR/RC file and runtime versions,
  matching the five-DLL world. We already do part of this; make it an acceptance line.
- Do **not** adopt Illusion's no-FFX shipping policy; our product is RDNA4/FFX 2.4 and the signed
  DLLs are part of the deliverable. Do not copy their vendor-DLL code or notices verbatim.
- Keep the AMD binary-licence rules: binary redistribution only, no reverse engineering,
  decompilation or disassembly. The existing `docs/NRC-BINARY-ANALYSIS.md` exposure remains the
  more serious compliance issue; Illusion's file-version probe is a safe pattern, disassembly is not.

---

## 11. What we do differently / better (and what Illusion does better)

| Axis | Illusion (`IL@main` / `MCDR@main`) | Redstone Render (this repo) | Evidence |
|---|---|---|---|
| Loader / mod platform | NeoForge + Kotlin for Forge | **Fabric 0.20.1 + Fabric API 0.169.2+26.4** | `IL@main/gradle.properties`; our `java-mod/gradle.properties:4-6` |
| Minecraft | **26.3 only** | **26.4** | `[26.3]` vs our `26.4` |
| Native language | C++23 modules (MSVC v145) | **Rust rewrite in progress**, C++ frozen oracle | `renderer/` 104.6k lines vs `native/` 47.3k; `docs/PROVENANCE.md` says release still defaults to the C++ DLL |
| Java boundary | FFM, 268 exports / ABI 47 | **JNI, 197 natives / 199 exports** | `renderer/docs/ABI.md:10-13`; `MCDR_ABI.kt:543` |
| GPU gate | cross-vendor, NVIDIA-first release, SM 6.9 | **RDNA4-only product gate with explicit refusal** | `docs/RDNA4-GATE-2026-12-14.md` |
| FFX | 2.3; FSR upscaler generation not evidenced; RR/RC probe only | **2.4: FSR4 4.1.2 + FG 4.0.2/swapchain 4.0.0 + RR 1.2.1 + RC 0.9.0** | `renderer/crates/ffx/src/api.rs:73,382,713,729,731` |
| RT denoise | DLSS RR + NRD (NVIDIA) | **FSR RR + FSR Radiance Caching (AMD)** | `native/src/fsr_ray_regeneration.cpp`, `fsr_radiance_cache.cpp` |
| Terrain | mesh shaders + VRS tier 2 | IMR; packed 26.4 face decode | `MCDR` `d3d12_mesh_base.cpp`; `renderer/docs/VERTEX-DECODE.md` |
| FG backends | 3 (DLSS-G / FSR-FG / XeSS-FG) | AMD only | `IL@main/docs/framegen/README.md`; our `amd_fg.cpp` |
| HUD after FG | borrows GUI target, SEH-probes released handles | **4-slot native HUD shadow copy, arm-after-first-compose** | `docs/AMD-FG-INTEGRATION.md:106-145` |
| Back buffers | 3 | 4 | `MCDR` `mcdr_device.cppm:1352`; our `dx12_device.h:839` |
| Offline self-checks | docs reference machine-local `_port/abi_check.py`, `rt_sbt_check.py`, RT frame/jitter checks (scripts not committed) | `gen_abi.py`, factory sensors, GPU probes, bench harness | `factory/README.md`, `scripts/bench.ps1`; `IL@main/docs/` |
| Release state | playable 0.3-alpha on 26.3 | experimental 26.4; Rust W3 raster/HUD passes still a 2-line stub; release defaults to the C++ DLL | `renderer/crates/passes/src/lib.rs`; `docs/PROVENANCE.md:31-32` |
| Documentation | 14 design docs, ~8.1k lines, excellent defect lists | extensive docs, but prior-art claims needed correction | this document vs `docs/PRIOR-ART-2026-12-14.md` |

Honest summary:

- **We are ahead on the product combination**: Fabric, 26.4, Rust/JNI, RDNA4 gate, FFX 2.4 with
  AMD RR/NRC, factory/bench. None of those is a superset of Illusion; the combination is the claim.
- **Illusion is ahead on shipped breadth**: a released 26.3 mod, mesh shaders, VRS tier 2, three FG
  providers, DLSS RR/NRD, PIX capture, and an unusually honest documented self-check discipline. Its
  architecture docs are a better review checklist than most vendor samples.
- **Neither is "the first D3D12 Minecraft renderer".** The defensible claim is the combination above,
  not the backend category.

---

## 12. Reuse / adapt / reference table

No row is **reuse-as-is**. The repositories are LGPL-2.1 and our project is MIT; even a mechanical
translation of code would carry LGPL obligations into `dx12_mc.dll`.

| # | Artifact / idea | Exact evidence | Mark | Concrete action |
|---|---|---|---|---|
| 1 | Version + layout handshake (compile-time size asserts, runtime name/offset/size report, both directions) | `IL@main/docs/misc/ffm-abi.md` §§1.2-1.3; `MCDR_ABI.kt` `verifyABI()`; `mcdr_abi.h` `mcdrABILayout` | **adapt (idea)** | Add a runtime layout report to our ABI surface if cheap; keep `gen_abi.py` static checks; do not migrate to FFM |
| 2 | C-ABI hygiene: `__cdecl`, opaque handles, `(ptr,count)`, two-phase UTF-8, thread-local error, no exceptions across | `MCDR@main/docs/c_abi/README.md` §§1.1-4.6 | **adapt (idea)** | Audit our JNI bridge against the same seven rules; most already hold; use as review checklist |
| 3 | FG state machine: desired/picked/applied/chainOwner/chainMode, 3 frame IDs, 30/300/60 cadence, packed state word, rebuild at frame start | `IL@main/docs/framegen/README.md` §§2.3-2.6; `d3d12_framegen.cpp:35-41,68-71` | **adapt (idea)** | Review our `amd_fg.cpp`; add tests for present-ID continuity, rollback, grace, rebuild; map 4 states to our AMD-only 2 |
| 4 | HUD-less contract: window-size RGBA8, transparent clear, premul alpha, push once, unregister on target rebuild, no double composition | `IL@main/docs/framegen/README.md` §§1.3-1.4; `d3d12_fsffg.cpp:233-243` | **adapt (idea)** | Keep our 4-slot shadow copy; add an unregister-on-rebuild test and a premul-alpha check |
| 5 | Swapchain tiers + composition fallback + tearing conditions + resize flag consistency | `MCDR@main/docs/surface/README.md` §§2.1-2.3; `d3d12_surface.cpp:429-478` | **reference-only** | Compare our 4-backbuffer path; add composition-fallback/resize probes if missing; no change without harness |
| 6 | SM 6.9 hard refusal text (no silent fallback) | `MCDR@main/src/core/d3d12_device.cpp:5920-5942`; release notes | **adapt (idea)** | Ensure our RDNA4 gate refuses with a similarly explicit reason and no OpenGL/Vulkan fallback |
| 7 | RT scene state machine: immutable snapshots, candidate/publish/local invalidation, coverage flags, G-buffer replay/capture tokens | `MCDR@main/docs/advanced/rt-frame.md`; `IL@main/docs/rt/README.md` §§16.9-16.10 | **reference-only** | Use as a checklist for our Rust `rt` crate; do not port the scene code |
| 8 | SBT layout: 64 B record stride, raygen 0 / miss 64 / hit 128/192/256, 320 B, hit-group export identifiers | `IL@main/docs/rt/README.md` §16.4 | **reference-only** | Add a Rust unit test/gate for record stride and 64 B starts; our AGENTS.md already records the 64 B start bug |
| 9 | RT motion/jitter/guide rules: current->previous, pixels, content offset separate from jitter, viewZ = projection distance, oct normals, signed linear depth | `IL@main/docs/rt/README.md` §§19-23; `MCDR@main/docs/advanced/nrd.md` | **reference-only** | Checklist for FSR RR 1.2.1 input conversion; NRD-specific packing does not transfer |
| 10 | DLSS RR / Streamline path | `MCDR@main/src/advanced/d3d12_dlss.cpp:2986-3041`; `IL@main/docs/rt/README.md` §§24-25 | **reference-only** | Out of scope (NVIDIA); do not copy |
| 11 | Mesh shader terrain + VRS tier 2 | `MCDR@main/src/advanced/d3d12_mesh_base.cpp`; release notes | **reference-only** | Out of scope (SM 6.9, NVIDIA-first release, no IMR fallback); do not port |
| 12 | FFX loader pattern: loader DLL, five all-or-nothing entrypoints, file-version probe on failure, module-dir before bare name | `MCDR@main/src/advanced/d3d12_rtx_probe.cpp:660-740`; `d3d12_fsffg.cpp:101-105` | **adapt (idea)** | Add file-version reporting + all-or-nothing entrypoint check to our Rust loader; keep absolute-path-first |
| 13 | Vendor DLL packaging split (redistributable vs dev-only) and `dxrmc/` content-compare extraction | `IL@main/build.gradle.kts:559-606`; `docs/misc/ffm-abi.md` §3.2 | **reference-only** | Our policy differs (we ship AMD signed DLLs); keep notices/hashes; no code copy |
| 14 | Offline gates: docs reference `_port/abi_check.py` (symbols + layouts, no DLL/GPU), `rt_sbt_check.py`, RT frame/jitter checks; the scripts themselves are not committed | `IL@main/docs/` (main-only; not in the 0.3-alpha tag) | **adapt (idea)** | Add static ABI/FFX-struct/SBT checks to factory or Rust tests; our `gen_abi.py` is the template |
| 15 | PIX capture controller | `IL@main/src/main/kotlin/.../D3D12PixCaptureController.kt`; `docs/misc/debug-and-crash.md` | **reference-only** | Our factory has a PIX sensor; no action |
| 16 | Documentation style: design docs, file navigation, explicit "known defects" sections | `IL@main/docs/` (~8.1k lines); `MCDR@main/docs/` (~6.9k lines) | **reference-only** | Keep our docs style; add "known defects" sections per subsystem; no text copy |

---

## 13. Prioritized action list

### P0 - correct the record (docs only, before the next acceptance)

| # | Action | Files | Acceptance |
|---|---|---|---|
| P0-1 | Replace the "licence unknown" statements with **LGPL-2.1**, and record that Illusion/MCDR are **reference-only** for this MIT project | `docs/PRIOR-ART-2026-12-14.md` §1.2/§4.4/§6.1/§9; this document | grep finds no "licence unknown"; no code copied; legal review item recorded |
| P0-2 | Separate **release 0.3-alpha (26.3, no RT, SM 6.9/NVIDIA-first)** from **main 0.4-alpha (RT docs, unreleased)** in every future comparison | this document; `docs/PRIOR-ART-2026-12-14.md` §4.4 | no "Illusion supports 26.4" or "Illusion has RR/NRC" claim; release-vs-main distinction present |
| P0-3 | Do not claim "first/only D3D12 Minecraft renderer"; keep the combination claim (RDNA4 + FFX 2.4 + Fabric + 26.4 + Rust/JNI) | `docs/PRODUCT.md` §1; `docs/PRIOR-ART-2026-12-14.md` §8 | wording matches this document |

### P1 - cheap hardening with evidence from Illusion

| # | Action | Files | Acceptance |
|---|---|---|---|
| P1-1 | Review our AMD FG state machine against the desired/picked/applied/chainOwner/chainMode model; add tests for present-ID continuity, 30/300/60 cadence, rebuild at frame start, and HUD unregister on rebuild | `native/src/amd_fg.cpp`, `renderer/crates/ffx/src/framegen.rs`, `docs/AMD-FG-INTEGRATION.md` | probe/test shows one owner, no duplicate present, no stale HUD; documented |
| P1-2 | Add a runtime FFX provider matrix: loader/upscaler/FG/RR/RC file + runtime versions, all-or-nothing entrypoints, file-version report on failure | `renderer/crates/ffx/src/loader.rs`, `native/src/fsr_*.cpp` | one log line per provider; missing DLL reports version/not-found, not a crash |
| P1-3 | Add static gates for FFX struct sizes/versions and SBT 64 B/320 B (Rust unit tests or factory static sensor) | `renderer/crates/ffx/src/api.rs` compile-time asserts; `renderer/crates/rt` tests; `factory/` | `cargo test`/factory unit tier fails on a size/stride change |
| P1-4 | 26.4 subpass: implement OIT subpasses or make the subpass-0 fusion a hard diagnostic; do not leave it silent | `java-mod/**/Dx12RenderPassBackend.java`, `Dx12CommandEncoderBackend.java`, `renderer/crates/passes` | OIT test or explicit error; no silent mis-render |

### P2 - later, only with measured value

| # | Action | Files | Acceptance |
|---|---|---|---|
| P2-1 | Multi-draw/indirect: prefer the packed push+draw v2 candidate or an argument-buffer `drawIndexedIndirect` path over per-draw JNI; **do not** port the meshlet path | `renderer/crates/native/src/bridge.rs`, `gpu/src/cmd.rs`, `java-mod/**/Dx12RenderPassBackend.java` | measured ns/draw and ms/frame improvement; contract tests pass; feature-gated |
| P2-2 | RT checklist pass: SBT starts, sky depth sentinel, packed 26.4 face decode, coverage flags, motion/jitter units, FSR RR input conventions | `renderer/crates/rt/**`, `renderer/docs/CONTRACTS.md` | unit/GPU probes pass; no new hazard |
| P2-3 | Swapchain review: 4 vs 3 backbuffers, composition fallback, HDR readback, `isDXGI` semantic mismatch | `renderer/crates/gpu/src/{surface,swapchain}.rs`, `java-mod/**/Dx12GpuSurface.java` | harness resize/fullscreen/HDR evidence; no behavior change without it |
| P2-4 | Add a "release vs main" note to the prior-art doc and link this document as the canonical Illusion reference | `docs/PRIOR-ART-2026-12-14.md` | one link; no duplicated tables |

---

## 14. Claims to avoid

| Claim someone might make | Evidence | Say instead |
|---|---|---|
| "Illusion supports 26.4" | `minecraft_version_range=[26.3]`; no 26.4 branch/tag; release title 26.3 | "Illusion is 26.3/NeoForge; 26.4 is not evidenced" |
| "Illusion supports Fabric" | NeoForge `modLoader="kotlinforforge"`; no Fabric metadata | "Illusion is NeoForge-only" |
| "Illusion is an AMD/RDNA4 renderer" | release SM 6.9, no SM 5.1 fallback, release note says RTX 40/50; DLSS/NRD/DLSS RR are NVIDIA paths | "Illusion is a cross-vendor-capable D3D12 mod whose release is SM 6.9/NVIDIA-first; FSR is integrated, AMD RR/NRC are not" |
| "Illusion implements FSR RR / NRC" | `amd_fidelityfx_denoiser_dx12.dll` and `amd_fidelityfx_radiancecache_dx12.dll` appear only in the probe; no ABI exports/context | "Illusion probes AMD RR/RC but uses DLSS RR and NVIDIA NRD" |
| "Illusion runs FSR 4 ML upscaling" | no `ffxCreateContextDescUpscaleVersion` in the context chain; SDK 2.3 contains both 3.1.5 and 4.1.1 | "Illusion pins FFX 2.3; which upscaler generation actually runs is not evidenced" |
| "The 0.3-alpha release has ray tracing" | `IL@tag` README: "ray tracing (not implemented)"; no `docs/` tree | "RT is post-release `main` work, not in 0.3-alpha" |
| "Illusion is Apache-2.0 / CC0" | repository `LICENSE` is LGPL-2.1; README CC0 note is an acknowledgement | "LGPL-2.1; CC0 portions are ambiguous and a legal review item" |
| "FFM is faster than JNI" | no published FFM microbenchmark; our JNI measurements are 189-276 ns/push, packed candidate 71-94 ns | "FFM is a safer boundary; the measured win is fewer crossings, not the trampoline" |
| "Our 26.4 subpass support is complete" | `Dx12CommandEncoderBackend.java:198-213` reads subpass 0; `nextSubpass` warns | "partial: subpass 0 only; OIT subpasses are a known gap" |
| "Our Rust renderer is complete" | `renderer/crates/passes/src/lib.rs` is 2 lines; `docs/PROVENANCE.md:31-32` says the release defaults to the C++ DLL | "Rust rewrite in progress; W3 passes still stubs" |
| "Illusion's release is reproducible from the tag" | native MCDR is a separate repo with no submodule/pin; tag `mod_version=2630.0.2-alpha` vs release 0.3-alpha | "the tag does not pin the native source or prove the published binary" |

---

## 15. Open questions (what would settle them)

1. **Which FSR upscaler generation runs in Illusion?** Add a one-line probe of
   `ffxQuery(GetVersions)` / the upscaler DLL version, or read the FSR context log. Without it, do not
   claim FSR 4 ML.
2. **Does RDNA4 report SM 6.9 and pass Illusion's mesh path?** The release note says RTX 40/50; an
   RX 9070 run with the 0.3-alpha JAR would settle it. No such evidence was found.
3. **What native MCDR commit did the 0.3-alpha JAR use?** The release asset's `MCDR.dll` file
   version/hash against `MCDR@main` history would identify it; the tag alone cannot.
4. **Is the `v2630.0.3-alpha` JAR actually built from the tag?** The `mod_version` mismatch
   (`2630.0.2-alpha`) suggests no; compare the JAR manifest/hash.
5. **Is `libxess` used?** The release note says "currently the libxess haven't being used so far";
   confirm with the release JAR contents and a runtime log.
6. **Are `external/nrc` and `external/sharc` used?** No non-`external/` source references were found;
   confirm with a build/link trace before assuming NVIDIA NRC/SHARC integration.
7. **What is the exact LGPL/CC0 scope?** No SPDX headers; a legal review or upstream clarification is
   needed before any reuse beyond reading.

---

## 16. Evidence index

### 16.1 Pinned URLs

- Illusion main: <https://github.com/DXEGP/Illusion/tree/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf>
- Illusion 0.3-alpha release: <https://github.com/DXEGP/Illusion/releases/tag/v2630.0.3-alpha>
- Illusion release feed (date/text): <https://github.com/DXEGP/Illusion/releases.atom>
- Illusion licence: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/LICENSE>
- Illusion `gradle.properties`: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/gradle.properties>
- Illusion FFM ABI doc: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/docs/misc/ffm-abi.md>
- Illusion FG doc: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/docs/framegen/README.md>
- Illusion SR doc: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/docs/superresolution/README.md>
- Illusion RT doc: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/docs/rt/README.md>
- Illusion backend doc: <https://github.com/DXEGP/Illusion/blob/3b7b3f6b28887e6dbd55da9a6562249073fa3fcf/docs/misc/backend-and-device.md>
- Illusion tag README (RT not implemented): <https://github.com/DXEGP/Illusion/blob/v2630.0.3-alpha/README.md>
- MCDR main: <https://github.com/NTS-Official/MCDR/tree/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde>
- MCDR licence: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/LICENSE>
- MCDR ABI header: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/include/mcdr_abi.h>
- MCDR C ABI doc: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/docs/c_abi/README.md>
- MCDR RT frame doc: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/docs/advanced/rt-frame.md>
- MCDR surface doc: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/docs/surface/README.md>
- MCDR FG doc: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/docs/advanced/framegen.md>
- MCDR SR doc: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/docs/advanced/upscalers.md>
- MCDR device doc: <https://github.com/NTS-Official/MCDR/blob/e58b9f5b2110a2f8b5ee0178331f0cd677bedfde/docs/device/README.md>
- FFX 2.3 submodule: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/60f4ea81909200d8542eca14dccb2628b763a9a3>
- FFX 2.4 tag: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/releases/tag/v2.4.0>
- FFX 2.4 commit: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/tree/7539ae8b6568ad29ed78a753404351daf3b5cca7>
- FFX 2.3 what's new: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/60f4ea81909200d8542eca14dccb2628b763a9a3/Kits/FidelityFX/docs/whats-new/index.md>
- FFX 2.4 what's new: <https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/blob/7539ae8b6568ad29ed78a753404351daf3b5cca7/Kits/FidelityFX/docs/whats-new/index.md>

### 16.2 Local evidence (repo)

| Path | What it shows |
|---|---|
| `java-mod/gradle.properties:4-6` | Minecraft 26.4, Fabric loader 0.20.1, Fabric API 0.169.2+26.4 |
| `renderer/docs/ABI.md:10-13` | 197 Java natives, 199 `Java_*` exports, frozen C++ oracle, v1 contract |
| `renderer/crates/ffx/src/api.rs:73-74` | `FFX_UPSCALER_VERSION` = 4.1.2 |
| `renderer/crates/ffx/src/api.rs:379-382` | FSR Ray Regeneration 1.2.1 |
| `renderer/crates/ffx/src/api.rs:637-729` | Radiance Caching 0.9.0 / SDK 2.4 |
| `renderer/crates/ffx/src/api.rs:729-731` | FG 4.0.2, FG swapchain 4.0.0 |
| `native/src/amd_fg.cpp:523-535` | FFX 2.4 swapchain/FG version descriptors |
| `native/src/dx12_device.h:839` | 4 swapchain back buffers |
| `native/src/dx12_surface.cpp:137-141,185-188` | composition fallback + flip tiers |
| `java-mod/**/Dx12CommandEncoderBackend.java:198-213` | 26.4 `layout.subpass(0)` only |
| `java-mod/**/Dx12RenderPassBackend.java:199-216` | `setViewport`/`nextSubpass` warnings |
| `java-mod/**/Dx12RenderPassBackend.java:921-929,1090-1103` | per-entry multi-draw loops |
| `java-mod/**/Dx12Device.java:988-995` | `maxDrawIndirectDrawCount=0`, `maxTexelBufferElements=2^27`, `dxgiSurface` |
| `renderer/crates/passes/src/lib.rs` | 2-line W3 raster/HUD/blit stub |
| `docs/PROVENANCE.md:31-32` | release pipeline still defaults to the C++ DLL |
| `docs/JNI-DRAW-OVERHEAD-2026-12-14.md:38-54` | measured JNI overhead and packed v2 candidate |
| `docs/AMD-FG-INTEGRATION.md:106-145` | HUD shadow ring and callback composition |
| `docs/PRIOR-ART-2026-12-14.md` §4.4/§6.1/§8/§9 | the prior audit this document corrects/closes |

### 16.3 Method

- `git ls-remote --heads --tags` for `DXEGP/Illusion` and `NTS-Official/MCDR`; shallow clones into a
  temporary directory (not the repository) for source/doc inspection; the release tag was fetched
  separately to separate `IL@tag` from `IL@main`.
- The FFX SDK submodule commit was resolved from `MCDR@main` `.gitmodules`/`git ls-tree`; the readme
  at that commit identifies 2.3.0, and the 2.4 tag identifies 2.4.0.
- Counts were measured with `Select-String`/`git show` on the exact revisions, not copied from the
  docs; the doc-vs-code discrepancies in §4.2 are deliberate evidence.
- No client, GPU, build, deployment or benchmark was run. No external code, doc text, shader or asset
  was committed; this document is the only artifact.
