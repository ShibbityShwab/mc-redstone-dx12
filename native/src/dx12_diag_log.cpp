#include "dx12_diag_log.h"

#include <chrono>
#include <cstdarg>
#include <cstdio>
#include <mutex>

namespace dx12mc {
namespace {

// 固定绝对路径（工作区根）。诊断用途，故意不可配置。
constexpr const char* kDiagPath =
    "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace\\dll-diag.log";

std::mutex gDiagMtx;

// 进程内单调计时起点（首次调用时初始化），用于每行的相对毫秒时间戳。
double diagNowMs() {
    using clock = std::chrono::steady_clock;
    static const clock::time_point sStart = clock::now();
    return std::chrono::duration<double, std::milli>(clock::now() - sStart).count();
}

FILE* diagFile() {
    static FILE* sFile = []() -> FILE* {
        FILE* f = std::fopen(kDiagPath, "a");
        if (f) {
            std::fprintf(f, "=== dx12_mc.dll diag log opened (append) ===\n");
            std::fflush(f);
        }
        return f;
    }();
    return sFile;
}

}  // namespace

const char* diagLogPath() {
    return kDiagPath;
}

void diagLogLine(const char* fmt, ...) {
    char msg[2048];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(msg, sizeof(msg), fmt, ap);
    va_end(ap);
    msg[sizeof(msg) - 1] = '\0';

    const double t = diagNowMs();

    std::lock_guard<std::mutex> lk(gDiagMtx);
    FILE* f = diagFile();
    if (!f) return;
    std::fprintf(f, "[t=%9.1fms] %s\n", t, msg);
    std::fflush(f);
}

}  // namespace dx12mc
