// 通用自检宿主（无 JVM）：加载 dx12_mc.dll 并调用任意导出的自检入口。
//
// 用法：dx12host.exe [dx12_mc.dll 路径] [导出名]
//   默认 dll = dx12_mc.dll，默认导出 = fsr4SmokeTestStandalone
//   例如：dx12host.exe .\dx12_mc.dll dxrSmokeTestStandalone
//
// 退出码透传自被调用的导出（0 = PASS）。
#include <windows.h>

#include <cstdio>
#include <string>

int main(int argc, char** argv) {
    std::string dllPath = (argc > 1) ? argv[1] : "dx12_mc.dll";
    std::string exportName = (argc > 2) ? argv[2] : "fsr4SmokeTestStandalone";

    HMODULE mod = LoadLibraryA(dllPath.c_str());
    if (!mod) {
        std::printf("[dx12host] LoadLibrary(%s) failed: err=%lu\n", dllPath.c_str(),
            GetLastError());
        return 1;
    }
    std::printf("[dx12host] loaded %s @ %p\n", dllPath.c_str(), (void*)mod);

    using Fn = int (*)();
    Fn fn = reinterpret_cast<Fn>(GetProcAddress(mod, exportName.c_str()));
    if (!fn) {
        std::printf("[dx12host] GetProcAddress(%s) failed: err=%lu\n",
            exportName.c_str(), GetLastError());
        return 1;
    }

    const int rc = fn();
    std::printf("[dx12host] %s returned %d\n", exportName.c_str(), rc);
    std::fflush(stdout);
    return rc;
}
