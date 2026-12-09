// 一次性宿主程序：LoadLibrary 我们的 dx12_mc.dll，直接调 dx12AmdFgProbeStandalone()。
// 目的：验证 AMD FSR Frame Generation 4.0.2（swapchain 包装 + context + prepare +
// present）在本机可用，全程不碰正在运行的 Minecraft。
//
// 用法：fg_probe_host.exe [strategy]
//   strategy：0=先包装再建 context（默认），1=包装不链版本 desc，
//             2=先建 context 再包装，3=composition swapchain，-1=自动跑 0 与 3。
#include <windows.h>

#include <cstdio>
#include <cstdlib>

int main(int argc, char** argv) {
    const int strategy = (argc > 1) ? std::atoi(argv[1]) : 0;
    std::printf("[host] AMD FSR Frame Generation probe host (strategy=%d)\n", strategy);
    std::fflush(stdout);

    HMODULE h = LoadLibraryW(L"dx12_mc.dll");
    if (!h) {
        std::printf("[host] LoadLibraryW(dx12_mc.dll) FAILED err=%lu\n", GetLastError());
        return 3;
    }
    std::printf("[host] LoadLibraryW(dx12_mc.dll) ok\n");
    std::fflush(stdout);

    using Pfn = int (*)(int);
    auto fn = reinterpret_cast<Pfn>(GetProcAddress(h, "dx12AmdFgProbeStandalone"));
    if (!fn) {
        std::printf("[host] GetProcAddress(dx12AmdFgProbeStandalone) FAILED err=%lu\n",
            GetLastError());
        return 4;
    }

    std::printf("[host] calling dx12AmdFgProbeStandalone(%d) ...\n", strategy);
    std::fflush(stdout);
    const int rc = fn(strategy);
    std::printf("[host] dx12AmdFgProbeStandalone(%d) = %d -> %s\n", strategy, rc,
        rc == 0 ? "PASS" : "FAIL");
    std::fflush(stdout);

    FreeLibrary(h);
    return rc == 0 ? 0 : 2;
}
