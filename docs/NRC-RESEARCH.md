# AMD FSR Radiance Caching (NRC) 0.9.0 — per-sample buffer layout & integration

Research date: 2026-12-09. Target: `FidelityFX-SDK` tag `v2.4.0`
(`FFX_RADIANCECACHE_VERSION` = 0.9.0, see `Kits/FidelityFX/radiancecache/include/ffx_radiancecache.h:31-33`).

---

## 1. Verdict

**Yes — the layout is fully recoverable, and it is actually documented.** It is not in the
public headers (those really are opaque `FfxApiResource`), but it *is* in the SDK's own
technique documentation, and the SDK ships a complete reference sample that fills and consumes
every one of the five buffers.

| Question | Answer |
| - | - |
| Is the per-sample layout knowable? | **Yes.** |
| Evidence strength | Official prose spec **+** working reference implementation **+** C++ mirror struct in the same repo. All three agree exactly. |
| Where | `Kits/FidelityFX/docs/techniques/radiance-cache.md`, §"Data Layout and Packing" (lines 52–82) |
| Reference impl | `Samples/RadianceCaches/FidelityFX_NRC/dx12/` (a real, shippable DX12 sample) |
| Header docs? | **No.** `ffx_radiancecache.h:85-101` documents only that the buffers exist, not their contents. |
| DLL source? | Not public. `Kits/FidelityFX/signedbin/amd_fidelityfx_radiancecache_dx12.dll` is a signed binary; there is no C++ implementation in the repo. |

The layout is a **44-byte input record (11 × float32)** and a **12-byte output record
(3 × float32)**, plus an **8-byte counter buffer (2 × uint32)**.

> **Most important finding for your blocker is in §7.** Your measured
> `predictionOutputs` size of `2 + max(32, maxInferenceSampleCount/4)` float32 words is
> `≈ maxInferenceSampleCount` **bytes** — which is the exact signature of
> `FfxApiResource.description.stride` being left at its default value of **1**. The correct
> size is `12 × maxInferenceSampleCount` bytes = `3N` float32 words, **12× more words** than
> the `N/4` you measured. The sample
> sets that field by hand with a `FIXME` comment next to it
> (`RenderManager.cpp:96-97`). I believe this is the root cause of "identical dispatches differ
> in 10–20% of written words".

---

## 2. The layout

### 2.1 `predictionInputs` / `trainInputs` — `RadianceCacheInput`, 44 bytes, stride 44

| Offset (bytes) | Float index | Field (HLSL) | Field (doc) | Field (C++ sample) | Type | Meaning |
| -: | -: | - | - | - | - | - |
| 0 | 0–2 | `position` | `position` | `position[3]` | `float3` | surface position, **normalized to scene bbox** |
| 12 | 3–4 | `normal` | `normal` | `normal[2]` | `float2` | shading normal, **polar (r,φ)**, normalized |
| 20 | 5–6 | `viewDir` | `viewDir` | `viewDir[2]` | `float2` | incident ray view dir, **polar (r,φ)**, normalized |
| 28 | 7–9 | `diffuseAlbedo` | `albedo` | `diffuseAlbedo[3]` | `float3` | surface albedo, RGB |
| 40 | 10 | `roughness` | `roughness` | `roughness` | `float` | perceptual roughness (scalar) |
| **44** | **11** | — end of record — | | | | |

Sources:
* Prose spec: `Kits/FidelityFX/docs/techniques/radiance-cache.md:54-77` (DOCUMENTED)
* HLSL definition: `Samples/.../shaders/common/RadianceCache.hlsl:36-43` (SOURCE-CODE)
* C++ mirror: `Samples/.../RenderManager.h:45-52` (SOURCE-CODE) — note the literal
  `// This would have to be solved eventually...` comment above it, i.e. AMD themselves
  acknowledge this is an ad-hoc, duplicated definition.
* Field name drift: doc says `albedo`, code says `diffuseAlbedo`. Same slot, offset 28.

Stride is **44**, not 48. HLSL structured buffers pack tightly with no `float3`→16-byte
rounding (that rule is cbuffer-only), and the sample *proves* it: the UAV is created with
`StructureByteStride = sizeof(Type)` = 44 (`RenderManager.cpp:67`) while the shader reads a
tightly packed `RWStructuredBuffer<RadianceCacheInput>`. A 48-byte HLSL layout would index
every record 4 bytes further than the descriptor advertises and the sample could not work.

### 2.2 `predictionOutputs` / `trainTargets` — `RadianceCacheOutput`, 12 bytes, stride 12

| Offset | Float index | Field | Type | Meaning |
| -: | -: | - | - | - |
| 0 | 0–2 | `radiance` | `float3` | reflected/extant radiance along the ray in `CacheInput`, **RGB, not clamped by the API** |
| **12** | **3** | — end of record — | | |

Sources: `radiance-cache.md:77` (DOCUMENTED), `RadianceCache.hlsl:45-48`,
`RenderManager.h:54-57` (SOURCE-CODE).

### 2.3 `sampleCounters` — `uint32[2]`, stride 4

| Index | Offset | Meaning |
| -: | -: | - |
| `[0]` | 0 | number of **inference/query** samples valid in `predictionInputs`/`predictionOutputs` |
| `[1]` | 4 | number of **training** samples valid in `trainInputs`/`trainTargets` |

* Allocated as exactly 2 elements, typed `DXGI_FORMAT_R32_UINT` (raw buffer, **not** a
  structured buffer): `RenderManager.cpp:197`, and `:72` for the format selection.
* Both counters are appended to with `InterlockedAdd` and are the *sole* mechanism by which
  the library learns how many records to process: "the counters indicate the occupancy of the
  structured buffers and which training samples and queries are valid"
  (`radiance-cache.md:80`, DOCUMENTED).
* `RenderManager.cpp:197` passes `2` as the element count; `CreateRadianceCacheBuffer<uint32_t>`
  therefore sets `stride = 4` and `Format = R32_UINT`.

---

## 3. Exact encodings (the part the doc only half-describes)

The doc's table says `position` is "Cartesian, normalized to scene bounding box" and
`normal`/`viewDir` are "Polar form (r,φ)". The *exact* functions are in
`shaders/common/RadianceCache.hlsl`. These must be reproduced bit-for-bit-ish, because the
network learns in this space — a different normalization is a different input distribution,
not a formatting detail.

```hlsl
// RadianceCache.hlsl:28-31  — scene bounds are HARD-CODED in the sample
#define kRadianceCacheBoundLower float3(-1, -0.5, -0.5)
#define kRadianceCacheBoundUpper float3(1., 0.5, 0.5)
#define kRadianceCacheBoundPadding 0.05
#define kRadianceCacheRaySpreadThreshold 0.03

// RadianceCache.hlsl:79-82
float3 NormalizeCachePosition(float3 p)
{
    return (((p - kRadianceCacheBoundLower) / (kRadianceCacheBoundUpper - kRadianceCacheBoundLower) - 0.5))
           / (1 + kRadianceCacheBoundPadding) + 0.5;
}

// RadianceCache.hlsl:72-77
float2 NormCartesianToNormSpherical(float3 c)
{
    float theta = acos(c.z) / kHalfPi;                       // [0,1] for c.z>=0
    theta = (theta < 1) ? sqrt(theta) : 2 - sqrt(2 - theta);  // sqrt warp, folded for lower hemisphere
    return float2(theta * 0.5, atan2(c.y, c.x) / kTwoPi + 0.5);
}

// RadianceCache.hlsl:84-94
RadianceCacheInput ConstructRadianceCacheInput(float3 position, float3 normal, float3 viewDir,
                                               float3 albedo, float roughness)
{
    RadianceCacheInput i = {
        NormalizeCachePosition(position),
        NormCartesianToNormSpherical(normal),
        NormCartesianToNormSpherical(viewDir),
        albedo,
        roughness
    };
    return i;
}
```

| Claim | Label |
| - | - |
| `position` = bbox-normalized, then remapped: `(p_norm - 0.5)/(1.05) + 0.5` | **SOURCE-CODE** (`RadianceCache.hlsl:79-82`) |
| Bounds `[-1,-0.5,-0.5] .. [1,0.5,0.5]` are **the sample scene's bounds**, not an API constant | **SOURCE-CODE** + **INFERRED** (you must supply your own scene bbox; the padding factor 1.05 is AMD's choice) |
| `normal`/`viewDir` = `(0.5·θ_warped, φ/2π + 0.5)`, both components in [0,1] | **SOURCE-CODE** |
| The `sqrt` warp on θ is a non-obvious detail absent from the doc's "polar form" description | **SOURCE-CODE** |
| `viewDir` is the direction **toward** the previous vertex: called as `-ray.od.d` | **SOURCE-CODE** (`Renderer.hlsl:258`, `:282`) |
| `roughness` is the perceptual roughness fed to the GGX lobe (squared again inside `D_GGX`) — matches the field name | **SOURCE-CODE** (`Renderer.hlsl:258` passes `hit.alpha`; `GGX.hlsl:31-37` squares `alpha`) |

---

## 4. Sizing rules

From `RenderManager.cpp:193-198` and `:300-302`:

```cpp
// predictionInputs / predictionOutputs are sized by maxInferenceSampleCount
CreateRadianceCacheBuffer<RadianceCacheInput >(..., m_maxInferenceSampleCount, ...);
CreateRadianceCacheBuffer<RadianceCacheOutput>(..., m_maxInferenceSampleCount, ...);
// trainInputs / trainTargets are sized by maxTrainingSampleCount
CreateRadianceCacheBuffer<RadianceCacheInput >(..., m_maxTrainingSampleCount, ...);
CreateRadianceCacheBuffer<RadianceCacheOutput>(..., m_maxTrainingSampleCount, ...);
// counters are ALWAYS exactly 2 uint32
CreateRadianceCacheBuffer<uint32_t>(..., 2, ...);

m_maxInferenceSampleCount = m_width * m_height;     // :300
m_maxTrainingSampleCount  = 16384 * 2;              // :301  (= 32768, independent of resolution)
m_trainingRatio           = float(m_maxTrainingSampleCount) / float(m_maxInferenceSampleCount); // :302
```

| Buffer | Element type | Element count | Total bytes | Stride |
| - | - | - | - | - |
| `predictionInputs` | `RadianceCacheInput` | `maxInferenceSampleCount` | `44 × maxInferenceSampleCount` | 44 |
| `predictionOutputs` | `RadianceCacheOutput` | `maxInferenceSampleCount` | `12 × maxInferenceSampleCount` | 12 |
| `trainInputs` | `RadianceCacheInput` | `maxTrainingSampleCount` | `44 × maxTrainingSampleCount` | 44 |
| `trainTargets` | `RadianceCacheOutput` | `maxTrainingSampleCount` | `12 × maxTrainingSampleCount` | 12 |
| `sampleCounters` | `uint32` | 2 | 8 | 4 |

Documented guidance (`radiance-cache.md:197-199`, DOCUMENTED):
* `maxInferenceSampleCount` ≈ total viewport pixels (their example: 2073660 for 1920×1080).
  For multi-resolution engines, use the **largest** viewport that will ever need inference.
* `maxTrainingSampleCount` is resolution-independent, typically **1–5 %** of pixel count.
* These maxima only control how many compute dispatches the SDK enqueues per epoch; the
  *actual* per-frame valid counts come from `sampleCounters`.

---

## 5. What the app must generate, and how to shade with it

### 5.1 Sample emission (both query and training) — `Renderer.hlsl`

Both buffers receive records from the **same** constructor, so a query and a training sample
are the identical 44-byte struct:

```hlsl
// Renderer.hlsl:258  — inference/query sample
cachePredInputBuffer[renderCtx.pixelIdx] =
    ConstructRadianceCacheInput(PointAt(ray), hit.n, -ray.od.d, hit.albedo, hit.alpha);

// Renderer.hlsl:282  — training sample (compacted via the counter)
cacheTrainInputBuffer[slotIdx] =
    ConstructRadianceCacheInput(PointAt(ray), hit.n, -ray.od.d, hit.albedo, hit.alpha);
```

**A sample is a path vertex, not a pixel.** The strategy:

1. Trace a camera path from one pixel.
2. Depth 0 is the camera hit — record `cameraVertexSpread = t²/(4π·(n·−d))`.
3. Accumulate `pathSpread` from bounce to bounce. Once
   `sqrt(pathSpread)/(cameraSpread·kRadianceCacheRaySpreadThreshold) − 1 > rand()`, **stop
   tracing and emit the query at that vertex** (`Renderer.hlsl:249-265`). This is the
   "final gather": scatter a few times so the cache only replaces the expensive tail, hiding
   its bias behind real geometry/self-shadowing detail.
4. If the path is a designated training path, enqueue a training slot at **every** vertex that
   has enqueued a ray (`Renderer.hlsl:273-289`).

### 5.2 Indexing discipline — the subtle part

| Buffer | Index used | Counter |
| - | - | - |
| `predictionInputs` | **`pixelIdx`** = `y*width + x`, direct, *not* the counter's return value | `sampleCounters[0]` incremented once per pixel, unconditionally (`Renderer.hlsl:177-180`) |
| `trainInputs` | `slotIdx` returned from `InterlockedAdd(sampleCounters[1], 1)` → **densely packed** | `sampleCounters[1]` (`Renderer.hlsl:276`) |

Both work out to "counter == number of valid records". The query path is sparse in *content*
(pixels that never queried leave stale input) but dense in *index space*, because the counter
is bumped for every pixel regardless. The training path is dense in both, and overflow is
handled by incrementing then **decrementing** back when the slot exceeds
`kMaxTrainSamples` (`Renderer.hlsl:284-288`) — i.e. the counter never over-reports.

> Practical rule: whatever indexing you choose, `sampleCounters[i]` must equal the number of
> records the library should process, and the valid records must occupy `[0, counter)`.

`radiance-cache.md:80` states the counters are what "assign… a unique index", so the
counter-driven compaction is the documented contract; the sample's `pixelIdx` shortcut for
queries is consistent with it only because it increments per pixel.

### 5.3 What `trainTargets` contains

`trainTargets` is **extant radiance along the sampled direction, with the vertex's own albedo
factored out**, computed by re-integrating per-vertex stored radiance (`Renderer.hlsl:297-310`):

```hlsl
float3 LSubPath = kZero;
for (int i = pathDepth; i >= 0; --i)
{
    LSubPath += pt.path.LExtant[i];                       // radiance emitted/arriving at vertex i
    if (trainIdx[i] != INVALID_TRAINING_IDX)
        cacheTrainOutputBuffer[trainIdx[i]].radiance = ClampRadiance(LSubPath, 10.);
    LSubPath *= pt.path.weight[i];                        // weight[i] = albedo * brdfWeight
}
```

* `LExtant[i]` accumulates NEE/emitter radiance *and* a constant `0.001` skydome on escape
  (`PT.hlsl:106-117`) — so **the "sky model" you must match is a hard-coded `float3 skydome = .001;`**
  (`PT.hlsl:110`). That is a sample-specific stub, not an API requirement.
* `weight[i]` is `albedo × brdfWeight` at vertex `i` (`PT.hlsl:227`, `:241`).
* Radiance is clamped by **max component** to 10 (`Renderer.hlsl:152-157`, `ClampRadiance`) —
  AMD's firefly control. Not an API requirement, but a strongly recommended one.
* The doc describes the product as starting at `k = i+1` so the primary vertex albedo is
  factored out (`radiance-cache.md:103`); the sample's loop multiplies by `weight[i]` *after*
  storing, i.e. for the deeper terms it includes `weight[i]`. Treat the exact factorization
  boundary as **sample behaviour**, and note the doc's version is the idealized one.
* Doc's formula context: target = `L̂_d + f·(...)`, lit by a next-event estimator
  (`radiance-cache.md:97-103`, DOCUMENTED).

### 5.4 Shading with predictions

```hlsl
// Composite.hlsl:49
accumTexture[p] += float4(cachePredOutputBuffer[pixelIdx].radiance * cacheRenderState[pixelIdx].weight, 0);
```

where the weight is the **product of throughput weights up to and including the query vertex**,
built by walking the path back to the query depth (`Renderer.hlsl:318-330`):

```hlsl
L = 0;
for (int i = 0; i < radianceCacheQueryVertex; ++i) { weight *= pt.path.weight[i]; L += pt.path.LExtant[i] * weight; }
weight *= pt.path.weight[radianceCacheQueryVertex];   // <-- re-applies the factored-out albedo
```

So: `final = pathTracedL + prediction.radiance × Π weights`. This is exactly the
"element-wise multiply-add" the doc describes (`radiance-cache.md:140`, DOCUMENTED), and it is
where you undo the albedo factorization. Note the weight buffer is a **6th app-owned buffer**
(`cacheRenderState`, `float3` per inference sample, `RenderManager.h:59-62`) that the library
never sees — it is pure app state.

### 5.5 Descriptor / resource-state setup

```cpp
// RenderManager.cpp:53, 60 — buffer creation
resourceDesc.Width = numElements * sizeof(Type);
resourceDesc.Flags = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;

// :62-70 — UAV view
uavDesc.ViewDimension              = D3D12_UAV_DIMENSION_BUFFER;
uavDesc.Buffer.NumElements         = numElements;
uavDesc.Buffer.StructureByteStride = sizeof(Type);      // 44 / 12 for structs, 4 for counters
uavDesc.Buffer.Flags               = D3D12_BUFFER_UAV_FLAG_NONE;
// :72  counters get uavDesc.Format = DXGI_FORMAT_R32_UINT; structs get DXGI_FORMAT_UNKNOWN

// :95-97 — FFX resource handle  *** THE CRITICAL LINE ***
*ffxResource = ffxApiGetResourceDX12(d3dResource.Get(), FFX_API_RESOURCE_STATE_COMPUTE_READ, 0);
// FIXME: This shouldn't need to be set here.
ffxResource->description.stride = sizeof(Type);
```

Call order per frame (`RenderManager.cpp:379-442`):

1. Path-tracer compute pass writes `predictionInputs`, `trainInputs`, `sampleCounters`,
   app-side weight buffer.
2. (optional, stats) copy `sampleCounters` to a readback buffer — note this happens *before*
   dispatch, so stats are one frame stale.
3. Transition the library-owned buffers to `D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE`
   for the dispatch duration, then back to `UNORDERED_ACCESS`
   (`RenderManager.cpp:403-410`; `ScopedTransitionBarrier` transitions
   `baseState→scopedState` on construction and restores on destruction — `D3DBase.h:195-221`).
   `predictionInputs` is **not** in that list — it stays in `COMMON` and is implicitly promoted.
   Note the list even includes `predictionOutputs`, an *output* buffer, and is set to a
   read-only state — further evidence that these app-side barriers are bookkeeping and the
   library does its own internal UAV transitions.
4. One `ffx::Dispatch` with `INFERENCE | TRAINING | OVERRIDE_LEARNING_RATE |
   OVERRIDE_WEIGHT_SMOOTHING | CLEAR_ALL_COUNTERS` (`RenderManager.cpp:416-427`).
   `FFX_RADIANCE_CACHE_RESET` is OR'd in only on demand (`:421-425`).
5. Composite pass reads `predictionOutputs`.

Because `CLEAR_ALL_COUNTERS` is set, the library zeroes both counters after the dispatch, so
the app must re-accumulate from zero every frame. The `state` field handed to the library is
advisory — the library performs its own internal transitions (it must, in order to clear the
counters that the app only ever declares as `COMPUTE_READ`).

Platform: DX12 / SM 6.6 only. "There is no Vulkan radiance-cache DLL" — ship
`amd_fidelityfx_radiancecache_dx12.dll` next to `amd_fidelityfx_loader_dx12.dll`
([AMD FSR SDK page](https://gpuopen.com/amd-fsr-sdk/)).

---

## 6. Confidence summary

| # | Claim | Label | Source |
| - | - | - | - |
| 1 | Input record = `float3 position, float2 normal, float2 viewDir, float3 albedo, float roughness` | **DOCUMENTED** | `radiance-cache.md:56-63` |
| 2 | Output record = `float3 radiance` | **DOCUMENTED** | `radiance-cache.md:65-68` |
| 3 | Field semantics (bbox-normalized position; polar normal/viewDir; RGB albedo; scalar roughness) | **DOCUMENTED** | `radiance-cache.md:70-77` |
| 4 | Counters = 2 × uint32, atomic, define buffer occupancy | **DOCUMENTED** | `radiance-cache.md:80` |
| 5 | Sizing: inference buffers by `maxInferenceSampleCount`, training by `maxTrainingSampleCount` | **DOCUMENTED** + **SOURCE-CODE** | `radiance-cache.md:197-199`; `RenderManager.cpp:193-198` |
| 6 | Exact offsets 0/12/20/28/40, total 44 bytes | **SOURCE-CODE** | `RadianceCache.hlsl:36-43` + `RenderManager.h:45-52` + `:67` |
| 7 | Stride is 44 (no 16-byte padding) | **SOURCE-CODE** (proven by UAV stride 44 + working sample) | `RenderManager.cpp:67` |
| 8 | Exact position/spherical normalization functions | **SOURCE-CODE** | `RadianceCache.hlsl:72-94` |
| 9 | `description.stride` must be set by the app to the record size | **SOURCE-CODE** | `RenderManager.cpp:96-97` |
| 10 | `predictionInputs` indexed by `pixelIdx`, training densely by counter | **SOURCE-CODE** (sample-specific, doc says counters assign indices) | `Renderer.hlsl:179,258,276,282` |
| 11 | Targets = extant radiance, albedo-factored, clamped to 10 | **SOURCE-CODE** | `Renderer.hlsl:152-157,297-310` |
| 12 | Composite = `pathTrace + prediction × throughput product` | **DOCUMENTED** + **SOURCE-CODE** | `radiance-cache.md:140`; `Composite.hlsl:49` |
| 13 | Scene bbox `[-1,-0.5,-0.5]..[1,0.5,0.5]` is a sample constant you must replace | **INFERRED** (it is literally a `#define` in the sample; the doc only says "scene bounding box") | `RadianceCache.hlsl:28-29` |
| 14 | `skydome = .001` is a sample stub, not an API sky model | **SOURCE-CODE** + **INFERRED** | `PT.hlsl:110` |
| 15 | Doc's factorization starts at `k=i+1`; sample's loop effectively includes `weight[i]` for deeper terms | **SOURCE-CODE** vs **DOCUMENTED** — *they disagree*; follow the doc if you want the stated semantics | `radiance-cache.md:103` vs `Renderer.hlsl:300-310` |
| 16 | `roughness` is perceptual roughness (not GGX α) | **SOURCE-CODE** | `Renderer.hlsl:258` + `GGX.hlsl:31-37` |
| 17 | Your `stride` is probably unset (see §7) | **INFERRED** (strong) — testable | §7 |

I did **not** find, and AMD does **not** publish: a byte-offset table (I derived offsets from
the struct + stride), any statement about record alignment beyond natural float alignment, or
any source for the closed-source DLL. Everything above is either the SDK's prose, the SDK's
shipped sample, or explicitly labelled inference.

Cross-check: the same "Data Layout and Packing" prose is published publicly at
[gpuopen.com/manuals/fsr_sdk/techniques/radiance-cache](https://gpuopen.com/manuals/fsr_sdk/techniques/radiance-cache/),
so this is not merely a repo-internal doc. I found **no** third-party engine integration
write-up that independently documents the layout — the SDK sample is the only public
implementation.

---

## 7. Diagnosis of your "opaque buffers" symptom

Two independent facts line up:

**Fact A — the default stride is 1.** `ffxApiGetResourceDX12` initialises the description like
this (`Kits/FidelityFX/api/include/dx12/ffx_api_dx12.h:216-223`):

```cpp
if (desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER)
{
    res.description.flags  = FFX_API_RESOURCE_FLAGS_NONE;
    res.description.usage  = FFX_API_RESOURCE_USAGE_UAV;
    res.description.size   = static_cast<uint32_t>(desc.Width);
    res.description.stride = static_cast<uint32_t>(desc.Height);   // <-- D3D12 buffers always have Height == 1
    res.description.type   = FFX_API_RESOURCE_TYPE_BUFFER;
}
```

`D3D12_RESOURCE_DESC::Height` is mandated to be 1 for buffers, so **`stride` comes back as 1**.
The sample overwrites it with `sizeof(Type)` and leaves a `FIXME` saying it shouldn't be
necessary (`RenderManager.cpp:96-97`).

**Fact B — your measurement is exactly the stride-1 footprint.** With `stride = 1`, a
3-float write per sample telescopes into `(N−1)·1 + 12` bytes ≈ **N bytes** ≈
`N/4` float32 words — precisely your measured
`2 + max(32, maxInferenceSampleCount/4)` words. With the correct 12-byte stride it would be
`12·N` bytes = `3N` words, i.e. **12× larger**.

This also explains the 10–20 % nondeterminism, which no amount of black-box probing can
untangle: at stride 1 every sample overwrites its neighbours, so the observable buffer content
is a *superposition* of many samples, dominated by whichever threads wrote last. Any
scheduling or RNG variation reshuffles that superposition, so "identical dispatches" produce
10–20 % differing words. **That is a memory-layout collapse, not an unknown record format.**

### Concrete next experiment (smallest discriminating test)

Static, no GPU, no game:

1. **Grep your integration for the stride assignment.** If you never write
   `description.stride`, or you construct `FfxApiResource` yourself and leave the union zero,
   you have found it. Confirm the value is **44** for `predictionInputs`/`trainInputs`,
   **12** for `predictionOutputs`/`trainTargets`, **4** for `sampleCounters`. Also confirm the
   D3D12 UAV `StructureByteStride` matches the same numbers.

Dynamic, discriminating (run on your existing harness, not the game):

2. Allocate `predictionOutputs` at the **correct** size `12 × N` bytes, clear it to a poison
   pattern (`0x7FC00001`, a quiet NaN with a payload), fill `predictionInputs` with `K`
   identical constant records (`position = 0.5, normal = (0,0.5), viewDir = (0,0.5),
   albedo = 0.18 grey, roughness = 0.5`), set `sampleCounters[0] = K`, dispatch
   inference-only, no training. Then read back.

| Observation | Conclusion |
| - | - |
| Exactly `3K` words at indices `[0, 3K)` changed, all NaNs replaced, one 12-byte stride between records | stride + layout correct → **44/12 is right** |
| Only ~`K/4` words changed, or `~K` bytes dirty, or record *i*'s output appears at byte `i` rather than `i·12` | stride still 1 → fix `description.stride` |
| Clean `3K`-word dirty region but values look like garbage | stride is right; the *input encoding* is wrong → next test |
| Dirty region is `3K` words but interleaved / `4K` words | stride is 16 (`float4`), a very common wrong guess |

3. Then, **encoding** check: with the same constant-`K` setup, feed
   `position = (0,0,0)` vs `(0.5,0.5,0.5)` vs `(1,1,1)` and confirm the predicted radiance
   moves monotonically. If it is invariant to `position`, the position field is not where you
   think it is.
4. Localization check on `normal`: encode the six axis directions and compare against this
   hand-evaluated fixture. It is a sharp test because the `sqrt` fold has a
   `theta < 1 ? sqrt(theta) : 2 - sqrt(2 - theta)` branch and the equator sits exactly on the
   boundary (`theta == 1` takes the **second** branch):

| Direction | raw `acos(c.z)/(π/2)` | after fold | encoded `normal.xy` | why |
| - | - | - | - | - |
| `+Z` `(0,0,1)` | 0 | 0 | `(0.0, 0.5)` | pole → θ_enc 0 |
| `-Z` `(0,0,-1)` | 2 | 2 | `(1.0, 1.0)` | θ>1 → `2-sqrt(0)`; φ = atan2(0,−1) = π |
| `+X` `(1,0,0)` | 1 | 1 | `(0.5, 0.5)` | θ==1 → `2-sqrt(1)`; φ = 0 |
| `+Y` `(0,1,0)` | 1 | 1 | `(0.5, 0.75)` | φ = π/2 |
| `-X` `(-1,0,0)` | 1 | 1 | `(0.5, 1.0)` | φ = π |
| `-Y` `(0,-1,0)` | 1 | 1 | `(0.5, 0.25)` | φ = −π/2 |

(θ_enc = 0.5·fold(acos(c.z)/(π/2)), φ_enc = atan2(c.y,c.x)/2π + 0.5. Note the whole equator
collapses to θ_enc = 0.5 — if your probe shows equator directions spreading across θ, your
encoding is not AMD's.)

5. Finally, the **training** half: dispatch training-only with `trainTargets` pre-poisoned and
   `sampleCounters[1] = M`, and verify exactly `3M` target words are dirtied while
   `trainInputs` is left untouched. If `trainInputs` is written by the library, your buffer
   roles are swapped.

---

## 8. Source index

All paths relative to `https://raw.githubusercontent.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK/v2.4.0/`.

| File | What it gives you |
| - | - |
| `Kits/FidelityFX/docs/techniques/radiance-cache.md` | **The spec.** §Data Layout and Packing (52-82), §Querying (120-135), §Compositing (140), §Self-Training (147-155), §Context Creation (186-199), §Command Dispatch (209-232), version 0.9.0 dated 2025-12-10 (236-238) |
| `Kits/FidelityFX/radiancecache/include/ffx_radiancecache.h` | Opaque API surface; version macros 31-36; create desc 52-59; dispatch desc 85-101; flags 41-45, 66-80 |
| `Samples/RadianceCaches/FidelityFX_NRC/dx12/shaders/common/RadianceCache.hlsl` | **Structs + encodings** — the single most important file (36-94) |
| `.../shaders/scene/Renderer.hlsl` | Buffer decls 29-34; counter increments 177-180, 273-289; sample construction 258, 282; targets 297-310; weight/composite inputs 312-334 |
| `.../shaders/scene/Composite.hlsl` | Consuming predictions, line 49 |
| `.../shaders/common/integrator/PT.hlsl` | `LExtant`/`weight` stacks 69-76; weight accumulation 227, 241; skydome 106-117 |
| `.../shaders/common/bsdf/GGX.hlsl` | Confirms `alpha` is perceptual roughness (31-37) |
| `.../dx12/RenderManager.h` | C++ mirror structs 45-62; config defaults (lr 0.002, smoothing 0.99) 80-85 |
| `.../dx12/RenderManager.cpp` | Buffer creation & UAV/stride 45-98; allocation 193-198; counts 300-302; context create 311-312; frame dispatch 379-442 |
| `Kits/FidelityFX/api/include/ffx_api_types.h` | `FfxApiResourceDescription` 173-195 (`stride` in a union with `height`); `FfxApiResource` 199-204 |
| `Kits/FidelityFX/api/include/dx12/ffx_api_dx12.h` | `ffxApiGetResourceDX12` 204-223 — the `stride = desc.Height` default that bites you |
| `docs/samples/radiance-cache.md` | Sample landing page; points at the technique doc |
| `Kits/FidelityFX/signedbin/amd_fidelityfx_radiancecache_dx12.dll` | Closed-source implementation — no layout info recoverable from public source |

Related, non-authoritative:
* [AMD FSR Radiance Caching (Preview) — GPUOpen manual](https://gpuopen.com/manuals/fsr_sdk/techniques/radiance-cache/) — same prose, public web version
* [AMD FSR SDK page](https://gpuopen.com/amd-fsr-sdk/) — DLL shipping requirements, no Vulkan NRC
* [AMD FSR 'Redstone' SDK + the neural rendering future](https://gpuopen.com/learn/amd-fsr-redstone-developers-neural-rendering/) — product context only; contains no buffer layout
* Müller et al., *Neural Radiance Caching* — the NVIDIA ancestor. I did **not** need it: AMD's own
  sample is complete. Record semantic similarity (position/roughness/albedo in, radiance out) is
  **INFERRED** reasoning only and was not used for any claim above.
