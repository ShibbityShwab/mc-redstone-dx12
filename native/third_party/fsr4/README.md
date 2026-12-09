# FidelityFX SDK（AMD FSR 4）vendored 头文件

本目录只包含 **AMD FidelityFX SDK v2.4.0 的公开头文件**，不含任何二进制。

## 来源

- 仓库：<https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK>
- 标签：`v2.4.0`（= "FSR SDK v2.4.0"，2026-10-28 发布；对应 FSR Upscaling 4.1.2、
  loader 2.3.0）
- 许可证：见 `LICENSE-FidelityFX-SDK.md`（MIT 风格）

逐文件对应上游路径（目录结构**刻意**与 SDK 一致，因为 `ffx_upscale.h` 用
`../../api/include/...` 相对路径引用 API 头）：

| 本地路径 | 上游路径 |
| --- | --- |
| `api/include/ffx_api.h` | `Kits/FidelityFX/api/include/ffx_api.h` |
| `api/include/ffx_api_types.h` | `Kits/FidelityFX/api/include/ffx_api_types.h` |
| `api/include/ffx_api_loader.h` | `Kits/FidelityFX/api/include/ffx_api_loader.h` |
| `api/include/dx12/ffx_api_dx12.h` | `Kits/FidelityFX/api/include/dx12/ffx_api_dx12.h` |
| `upscalers/include/ffx_upscale.h` | `Kits/FidelityFX/upscalers/include/ffx_upscale.h` |

头文件内容保持上游原样，未做任何修改。

## 为什么不提交二进制

`amd_fidelityfx_dx12.dll`（loader，约 39 KB）与
`amd_fidelityfx_upscaler_dx12.dll`（FSR upscaler 模块，约 55 MB）由 AMD 签名分发，
**不要提交进仓库**。运行时由 `native/src/fsr4_upscale.cpp` 用 `LoadLibraryW` 动态加载：

1. `DX12_FSR4_DLL_DIR` 指定的目录（测试/自定义部署用）；
2. `dx12_mc.dll` 所在目录（生产部署：`<instance>/.minecraft/dx12mod/`）；
3. 裸文件名 → 系统搜索路径。**注意**：装了 AMD 驱动的机器上
   `C:\Windows\System32\amd_fidelityfx_dx12.dll` 由驱动安装，会命中这一步，
   此时 FSR 由**驱动提供的** provider 实现（版本名带 ` *`）。

把两个 DLL 放在 `dx12_mc.dll` 同目录即可把 SDK 2.4.0 的实现钉死（loader 的模块查找
顺序是「已加载模块 → exe 目录 → loader 自身目录」，我们还会显式预加载 upscaler 模块，
把目录钉死）。

二进制可从 SDK 归档 `Kits/FidelityFX/signedbin/` 获取，或直接复制本机
`remix-sdk` 里的同版本文件（SHA256 与上游 signedbin 一致）。
