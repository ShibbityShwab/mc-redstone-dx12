// fg_probe_host — loads our dx12_mc.dll and calls the exported
// dx12AmdFgProbeStandalone() entry point. No JVM, no Minecraft.
//
// Used by native/tests/build-and-run-fg-hdr-probe.ps1 to exercise the
// production Frame Generation path (amdFgCreateSwapchainForHwnd +
// amdFgEnsureContext + amdFgPrepare + present callbacks) on real hardware.
//
//   fg_probe_host.exe [strategy]
//     0 = wrap (version desc) then context, 1 = wrap without version desc,
//     2 = context before wrap, 3 = composition swapchain, 4 = wrap + backend desc,
//     5 = FFX-created FI swapchain (ForHwnd), 6 = 5 + HDR10 (R10G10B10A2/PQ/FG HDR),
//     -1 = run 0 and 3.
#include <windows.h>

#include <cstdio>
#include <cstdlib>

int main(int argc, char** argv) {
    const int strategy = (argc > 1) ? std::atoi(argv[1]) : 0;
    std::printf("[host] dx12 FG probe host (strategy=%d)\n", strategy);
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
