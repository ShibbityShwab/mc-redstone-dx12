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

#include <cmath>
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


// ---------------------------------------------------------------------------
// Light-source candidate grid (RTGI radiance-pass support).
//
// Horizon-style design (see docs/RTGI-RADIANCE-SPEC.md): instead of aiming a
// shadow ray at every block light for every pixel, build an 8-block cell grid
// over the area around the camera and record which lights reach each cell
// (at most kCellCap, nearest first). The radiance pass can then gather only the
// few candidate lights for its cell.
//
// Built on the CPU when the light list changes (cheap: ~250 lights, ranges
// <= ~12 blocks). Camera-centred, 16x16x16 cells = 128 blocks across.
// ---------------------------------------------------------------------------
inline constexpr int kRtxCellSize = 8;
inline constexpr int kRtxGridCells = 16;                      // per axis
inline constexpr int kRtxGridSpan = kRtxGridCells * kRtxCellSize;  // 128 blocks
inline constexpr int kRtxCellCap = 24;

inline int gRtxCellFirst[kRtxGridCells * kRtxGridCells * kRtxGridCells] = {};
inline int gRtxCellCount[kRtxGridCells * kRtxGridCells * kRtxGridCells] = {};
inline int gRtxCellLights[kRtxGridCells * kRtxGridCells * kRtxGridCells * kRtxCellCap] = {};

inline int rtxCellIndex(int cx, int cy, int cz) {
    if (cx < 0 || cy < 0 || cz < 0 || cx >= kRtxGridCells || cy >= kRtxGridCells
        || cz >= kRtxGridCells) {
        return -1;
    }
    return (cy * kRtxGridCells + cz) * kRtxGridCells + cx;
}

// camXYZ = camera world position. Rebuilds the cell tables in place.
inline int rtxLightsBuildGrid(float camX, float camY, float camZ) {
    for (int i = 0; i < kRtxGridCells * kRtxGridCells * kRtxGridCells; ++i) {
        gRtxCellCount[i] = 0;
        gRtxCellFirst[i] = 0;
    }
    if (!gRtxLightsNativeEnabled) return 0;
    int stored = 0;
    for (int li = 0; li < gRtxLightCount; ++li) {
        const float* d = gRtxLightData + li * kRtxFloatsPerLight;
        const float range = d[7] > 0.0f ? d[7] : 8.0f;
        const float minX = d[0] - range, maxX = d[0] + range;
        const float minY = d[1] - range, maxY = d[1] + range;
        const float minZ = d[2] - range, maxZ = d[2] + range;
        auto cellOf = [&](float w, float origin) {
            const float local = w - origin + 0.5f * (float)kRtxGridSpan;
            return (int)std::floor(local / (float)kRtxCellSize);
        };
        const int cx0 = cellOf(minX, camX), cx1 = cellOf(maxX, camX);
        const int cy0 = cellOf(minY, camY), cy1 = cellOf(maxY, camY);
        const int cz0 = cellOf(minZ, camZ), cz1 = cellOf(maxZ, camZ);
        for (int cz = cz0; cz <= cz1; ++cz) {
            for (int cy = cy0; cy <= cy1; ++cy) {
                for (int cx = cx0; cx <= cx1; ++cx) {
                    const int ci = rtxCellIndex(cx, cy, cz);
                    if (ci < 0) continue;
                    const int at = gRtxCellCount[ci];
                    if (at >= kRtxCellCap) continue;
                    gRtxCellLights[ci * kRtxCellCap + at] = li;
                    gRtxCellCount[ci] = at + 1;
                    ++stored;
                }
            }
        }
    }
    return stored;
}
}  // namespace dx12mc
