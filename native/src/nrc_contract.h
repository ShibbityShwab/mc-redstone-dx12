#pragma once

// ===========================================================================
// AMD FidelityFX Radiance Caching (NRC) 0.9.0 —— per-sample buffer contract.
//
// The layout below is the *proven* contract for
// amd_fidelityfx_radiancecache_dx12.dll (see NRC-BINARY-ANALYSIS.md §2 and
// NRC-RESEARCH.md §2): a 44-byte input record (11 x float32), a 12-byte output
// record (3 x float32) and a 2 x uint32 counter buffer.
//
// This header exists so the radiance-cache probe (fsr_radiance_cache.cpp) and
// the GI sampling loop (nrc_gi.cpp) share ONE definition of the record layout
// and ONE hardened bind helper. Duplicating either is how the stride-1 bug
// (NRC-RESEARCH.md §7) comes back.
//
//   struct NrcInput  { float3 position; float2 normal; float2 viewDir;
//                      float3 diffuseAlbedo; float roughness; };  // 44 B
//   struct NrcOutput { float3 radiance; };                        // 12 B
//
// Record offsets must be 0 / 12 / 20 / 28 / 40. HLSL structured buffers pack
// tightly: there is NO float3 -> 16-byte rounding (that rule is cbuffer-only),
// so the input record is 44 bytes and not 48.
// ===========================================================================

#include <cstdint>

#include "api/include/ffx_api_types.h"

namespace dx12mc {

constexpr uint32_t kNrcInputRecordBytes = 44;   // float3 + float2 + float2 + float3 + float
constexpr uint32_t kNrcOutputRecordBytes = 12;  // float3
constexpr uint32_t kNrcCounterRecordBytes = 4;  // uint32
constexpr uint32_t kNrcCounterElements = 2;     // [0] inference, [1] training

// Documented per-record mirror. Used for compile-time assertions and for the
// standalone hosts that fill/consume the buffers through a cheap memcpy path;
// the in-engine path writes the same bytes from HLSL.
struct NrcInputRecord {
    float position[3];   // offset  0
    float normal[2];     // offset 12
    float viewDir[2];    // offset 20
    float albedo[3];     // offset 28
    float roughness;     // offset 40
};
struct NrcOutputRecord {
    float radiance[3];   // offset 0
};

// The provider discovers the element stride ONLY through
// FfxApiResource.description.stride, and ffxApiGetResourceDX12() fills it from
// D3D12_RESOURCE_DESC.Height — which is mandated to be 1 for buffers. So the
// helper always hands back stride 1 and the caller MUST overwrite it.
//
// nrcBindBufferContract():
//   * overwrites description.stride with `expectedStride` and description.size
//     with expectedStride * expectedElements,
//   * reads both back and returns false (after logging) if either did not take,
//   * verifies the D3D12-side desc.Width is still exactly `allocBytes`, so a
//     buffer that was re-created at the wrong size cannot silently pass.
//
// A false return means "do not dispatch": a bad stride/size does NOT produce an
// ffx error code, it silently produces garbage and eventually removes the
// device (NRC-BINARY-ANALYSIS.md §3.4).
bool nrcBindBufferContract(const char* name, FfxApiResource& res,
    uint32_t expectedStride, uint32_t expectedElements, uint64_t allocBytes);

// roundUp128: the provider rounds its processing capacity up to a multiple of
// 128 records (max 1 -> 128, 129 -> 256, 1000 -> 1024). Measured, PROVEN.
constexpr uint32_t nrcRoundUp128(uint32_t n) {
    return 128u * ((n + 127u) / 128u);
}

}  // namespace dx12mc
