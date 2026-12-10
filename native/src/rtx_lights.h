#pragma once

// ===========================================================================
// RTX-Remix-style local block lights - shared native storage (Remix port phase 1).
//
// Java (RtxLightCollector) discovers light-emitting blocks near the player and
// pushes them through JNI (dx12RtxLightsSet). This header owns the storage so the
// consumers (NRC GI sampling, RT shadow scene) can include it without a separate
// translation unit. C++17 inline variables: one shared instance across all TUs.
//
// Layout per light (8 floats): world position xyz, linear colour rgb, intensity,
// range in blocks. Zero-initialised; disabled by default.
// ===========================================================================

#include <cstring>

namespace dx12mc {

inline constexpr int kRtxMaxLights = 256;
inline constexpr int kRtxFloatsPerLight = 8;

// Feature switch pushed from Java (`rtx_lights`, shipped default 0).
inline bool gRtxLightsNativeEnabled = false;
// Hard cap pushed from Java (0 = native default of kRtxMaxLights).
inline int gRtxLightsNativeMax = 0;

// Packed light data, exactly count * kRtxFloatsPerLight valid floats.
inline float gRtxLightData[kRtxMaxLights * kRtxFloatsPerLight] = {};
inline int gRtxLightCount = 0;

// Replaces the buffer contents. Returns the number of lights stored.
inline int rtxLightsSet(const float* packed, int count, int cap) {
    const int limit = (cap > 0 && cap < kRtxMaxLights) ? cap : kRtxMaxLights;
    if (count < 0) count = 0;
    if (count > limit) count = limit;
    if (packed && count > 0) {
        std::memcpy(gRtxLightData, packed,
            (size_t)count * kRtxFloatsPerLight * sizeof(float));
    }
    gRtxLightCount = count;
    return count;
}

inline void rtxLightsClear() {
    gRtxLightCount = 0;
    std::memset(gRtxLightData, 0, sizeof(gRtxLightData));
}

}  // namespace dx12mc
