#pragma once

#include <string>

// ---------------------------------------------------------------------------
// diagLogLine —— 一定会落到磁盘的诊断日志（FSR4 呈现路径专用）。
//
// 为什么需要它：原生的 C 运行时输出（std::fprintf(stderr, ...)、printf）
// **不会**被 Minecraft 的日志系统捕获——游戏只收集 Java 层的 System.out /
// System.err。因此原生侧的 [dx12-fsr] / [dx12-blit] 探针在 latest.log 里
// 恒为 0 行，看起来像"没执行"，实际上只是"写到了没人读的句柄"。
//
// 路径解析（2026-12-09：不再写死作者机器的 default-workspace）：
//   1. $DX12_WORKSPACE  —— scripts/deploy-dx12-26.4.ps1 与 scripts/bench-v2.ps1
//      在启动客户端前设置它，环境变量会传给 JVM 和 DLL；
//   2. 否则 dx12_mc.dll 所在目录（模组把它解压进 instance 的 dx12mod\）；
//   3. 否则进程工作目录。
// 所有诊断产物（dll-diag.log / dll-diag-validation.log / PGM/BIN dump / smoke
// 输出）共用这个 workspace 根目录，所以证据永远在同一处。
// ---------------------------------------------------------------------------

namespace dx12mc {

// 追加一行到诊断文件（自动补时间戳 + 换行 + fflush）。
void diagLogLine(const char* fmt, ...);

// 诊断文件路径（供启动时打印一次，方便确认写到了哪里）。进程生命周期内有效。
const char* diagLogPath();

// 诊断产物根目录（解析顺序见文件头）。进程生命周期内有效。
const char* diagWorkspace();

// "<workspace>\<leaf>"；返回副本，调用方可随意保存/捕获。
std::string diagArtifactPath(const char* leaf);

}  // namespace dx12mc
