#include "dx12_diag_log.h"

#include <windows.h>

#include <chrono>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <mutex>
#include <string>

namespace dx12mc {
namespace {

std::mutex gDiagMtx;

// 进程内单调计时起点（首次调用时初始化），用于每行的相对毫秒时间戳。
double diagNowMs() {
    using clock = std::chrono::steady_clock;
    static const clock::time_point sStart = clock::now();
    return std::chrono::duration<double, std::milli>(clock::now() - sStart).count();
}

std::string wideToUtf8(const wchar_t* w, size_t n) {
    if (!w || n == 0) return std::string();
    const int need = ::WideCharToMultiByte(CP_UTF8, 0, w, static_cast<int>(n), nullptr, 0,
                                           nullptr, nullptr);
    if (need <= 0) return std::string();
    std::string out(static_cast<size_t>(need), '\0');
    ::WideCharToMultiByte(CP_UTF8, 0, w, static_cast<int>(n), &out[0], need, nullptr, nullptr);
    return out;
}

std::string computeWorkspace() {
    // 1. 显式覆盖：脚本在启动客户端前设置，随环境到达 JVM/DLL。
    const char* env = std::getenv("DX12_WORKSPACE");
    if (env && env[0]) {
        return std::string(env);
    }
    // 2. dx12_mc.dll 所在目录。
    HMODULE mod = nullptr;
    if (::GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
                                 GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                             reinterpret_cast<LPCWSTR>(&computeWorkspace), &mod)) {
        wchar_t buf[MAX_PATH] = {};
        const DWORD n = ::GetModuleFileNameW(mod, buf, MAX_PATH);
        if (n > 0 && n < MAX_PATH) {
            std::wstring dir(buf, n);
            const size_t slash = dir.find_last_of(L"\\/");
            if (slash != std::wstring::npos) {
                dir.resize(slash);
                return wideToUtf8(dir.c_str(), dir.size());
            }
        }
    }
    // 3. 工作目录。
    return std::string(".");
}

const std::string& workspacePath() {
    static const std::string sWorkspace = computeWorkspace();
    return sWorkspace;
}

std::string joinPath(const std::string& dir, const char* leaf) {
    std::string out = dir;
    if (!out.empty() && out.back() != '\\' && out.back() != '/') {
        out += '\\';
    }
    out += leaf ? leaf : "";
    return out;
}

FILE* diagFile() {
    static FILE* sFile = []() -> FILE* {
        FILE* f = std::fopen(diagLogPath(), "a");
        if (f) {
            std::fprintf(f, "=== dx12_mc.dll diag log opened (append) workspace=%s ===\n",
                         diagWorkspace());
            std::fflush(f);
        }
        return f;
    }();
    return sFile;
}

}  // namespace

const char* diagWorkspace() {
    return workspacePath().c_str();
}

std::string diagArtifactPath(const char* leaf) {
    return joinPath(workspacePath(), leaf);
}

const char* diagLogPath() {
    static const std::string sPath = joinPath(workspacePath(), "dll-diag.log");
    return sPath.c_str();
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
