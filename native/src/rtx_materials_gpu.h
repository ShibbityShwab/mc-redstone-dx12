// rtx_materials_gpu.h - GPU view of the LabPBR block-material table and the
// per-section block-id grids. Filled by the material upload path (jni_bridge_p5.cpp)
// and consumed by the G-buffer compute shader.
#pragma once

#include <d3d12.h>

namespace dx12mc {

struct RtxMaterialsGpuView {
    ID3D12Resource* table = nullptr;      // StructuredBuffer<uint4>: (blockId, r, g, b)
    ID3D12Resource* tableHash = nullptr;  // StructuredBuffer<uint4>: (id, row, pad, valid)
    ID3D12Resource* grids = nullptr;      // StructuredBuffer<uint> : per-section 16^3 cells
    ID3D12Resource* sectionHash = nullptr;// StructuredBuffer<uint4>: (nodeLo, nodeHi, idx, valid)
    unsigned tableRows = 0;
    unsigned tableHashSlots = 0;
    unsigned gridCells = 0;
    unsigned sectionHashSlots = 0;
};

// Snapshot of the current GPU resources; null members mean "not uploaded yet".
RtxMaterialsGpuView rtxMaterialsGpuView();

}  // namespace dx12mc
