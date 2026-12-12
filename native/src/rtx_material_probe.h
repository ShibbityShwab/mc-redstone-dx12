// rtx_material_probe.h - classify render geometry against the LabPBR block grids.
#pragma once

#include <cstddef>
#include <cstdint>
#include <vector>

namespace dx12mc {

// Counts triangles of a translucent section whose block cell is glass-flagged.
// Positions are world-space (x,y,z per vertex). Returns the number of glass
// triangles, or -1 when the section has no material grid yet.
int rtxGlassTriangleCount(int bx, int by, int bz, const float* positions, std::size_t verts,
                          const std::uint32_t* indices, std::size_t indexCount);

int rtxCollectGlassTriangles(int bx, int by, int bz, const float* positions, std::size_t verts,
                             const std::uint32_t* indices, std::size_t indexCount,
                             std::vector<float>& out);

}  // namespace dx12mc
