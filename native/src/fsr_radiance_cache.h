#pragma once

#include <string>

namespace dx12mc {

// ---------------------------------------------------------------------------
// AMD FidelityFX Radiance Caching (NRC) 0.9.0 —— API 去风险探针。
//
// 这不是 GI 实现，也不参与任何渲染路径：它自建 D3D12 设备 / 命令列表 / 缓冲区，
// 只回答一个问题——"这套 ffx-api 能不能在这台机器上真的跑起来"。
//
// 覆盖：加载 loader+provider → ffxQuery(GetVersions) → CreateContext（分别带
// 与不带 FFX_RADIANCE_CACHE_CONTEXT_TRY_FORCE_WMMA）→ 一次推理 dispatch →
// fence 等待 → 读回 predictionOutputs 证明 GPU 真的写了东西。
//
// 返回 HRESULT 语义（S_OK(0) = PASS），供宿主程序判定。
// summaryOut 收到一行 PASS/FAIL 摘要（不含换行）。
// ---------------------------------------------------------------------------
int runNrcSmokeTest(std::string& summaryOut);

// ---------------------------------------------------------------------------
// 资源步长（stride）证明 —— 只验证"缓冲区布局/步长"这一层管线修复，不建 GI
// 采样管线。检查项：
//   1) 五个缓冲区的 FFX description.stride 显式设成文档值 44 / 12 / 4，
//      并硬断言（ffxApiGetResourceDX12 对 buffer 默认给 stride = desc.Height = 1）
//   2) predictionOutputs 写入规模 = 3 word/采样（12 B），不是旧的 2 + max(32, N/4)
//   3) 相同输入连续两次 dispatch 逐 word 完全一致（旧 stride 下 10–20% 不一致）
//   4) predictionOutputs[0..11] 作为 3 个 float3 辐射值的合理性
// 返回 HRESULT 语义（S_OK(0) = PASS）。
// ---------------------------------------------------------------------------
int runNrcStrideTest(std::string& summaryOut);

}  // namespace dx12mc
