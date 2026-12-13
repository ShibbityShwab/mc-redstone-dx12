cmake_minimum_required(VERSION 3.20)
project(dx12_mc LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

# ---- 输出 ----
set(CMAKE_RUNTIME_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/bin)
set(CMAKE_LIBRARY_OUTPUT_DIRECTORY ${CMAKE_BINARY_DIR}/bin)

# ---- JNI 头文件（JDK）----
# scripts/build-native-26.4.ps1 resolves the JDK (param > env > auto-detect) and
# passes -DJAVA_HOME=<path>.  Override by hand with -DJAVA_HOME=... if building
# outside the scripts.
set(JAVA_HOME "$ENV{JAVA_HOME}" CACHE PATH "JDK 25 home (JNI headers)")
if(NOT EXISTS "${JAVA_HOME}/include/jni.h")
    message(FATAL_ERROR
        "JAVA_HOME must point at a JDK 25 that has include/jni.h (got '${JAVA_HOME}'). "
        "Pass -DJAVA_HOME=<path>, or use scripts/build-native-26.4.ps1 which resolves it.")
endif()
include_directories("${JAVA_HOME}/include" "${JAVA_HOME}/include/win32")

# ---- DirectX / Windows SDK ----
# d3d12.lib、dxgi.lib 由 MSVC 的 Windows SDK 环境自动提供。

# ---- NVIDIA NGX（DLSS）SDK ----
# 头文件 + 动态 CRT 版加载器库（nvsdk_ngx_d.lib）：本工程用 /MD，静态 CRT 版
# （nvsdk_ngx_s.lib）会触发 LNK2038 运行库不匹配。加载器把 NGX 链进 dx12_mc.dll，
# 未配置 App ID 时不会产生额外 DLL 依赖，只在显式初始化时返回失败。
#
# The SDK is not committed (NVIDIA license): scripts/build-native-26.4.ps1 resolves
# it from -NgxRoot / $env:DX12_NGX_ROOT / repo-relative defaults and passes
# -DNGX_ROOT=<path>.  Required: include/nvsdk_ngx.h and
# lib/Windows_x86_64/x64/nvsdk_ngx_d.lib.
set(NGX_ROOT "${CMAKE_SOURCE_DIR}/../DLSS" CACHE PATH "NVIDIA NGX (DLSS) SDK root")
if(NOT EXISTS "${NGX_ROOT}/include/nvsdk_ngx.h")
    message(FATAL_ERROR
        "NVIDIA NGX (DLSS) SDK not found at NGX_ROOT='${NGX_ROOT}'. "
        "Pass -DNGX_ROOT=<sdk-root> or set DX12_NGX_ROOT; the directory must contain "
        "include/nvsdk_ngx.h and lib/Windows_x86_64/x64/nvsdk_ngx_d.lib.")
endif()
if(NOT EXISTS "${NGX_ROOT}/lib/Windows_x86_64/x64/nvsdk_ngx_d.lib")
    message(FATAL_ERROR
        "NGX_ROOT='${NGX_ROOT}' has no lib/Windows_x86_64/x64/nvsdk_ngx_d.lib.")
endif()
include_directories("${NGX_ROOT}/include")

# ---- Intel XeSS SDK（超分） ----
# 只使用头文件；libxess.dll 运行时动态加载（LoadLibraryW），不产生链接依赖。
include_directories("${CMAKE_SOURCE_DIR}/third_party/xess/include")

# ---- AMD FidelityFX SDK v2.4.0（FSR 4 超分） ----
# 只使用头文件；amd_fidelityfx_dx12.dll（ffx-api loader）与
# amd_fidelityfx_upscaler_dx12.dll（FSR 模块）运行时动态加载，不产生链接依赖。
# 目录结构保持 SDK 原样，因为 ffx_upscale.h 用相对路径引用 ../../api/include/。
include_directories("${CMAKE_SOURCE_DIR}/third_party/fsr4")

add_library(dx12_mc SHARED
    src/dx12_diag_log.cpp
    src/dx12_descriptor_allocator.cpp
    src/dx12_hdr.cpp
    src/dx12_device.cpp
    src/ngx_dlss.cpp
    src/ngx_dlss_render.cpp
    src/xess_render.cpp
    src/fsr4_upscale.cpp
    src/amd_fg.cpp
    src/fsr_ray_regeneration.cpp
    src/rt_gbuffer.cpp
    src/rt_hand_denoise.cpp
    src/rt_hand_denoise_measure.cpp
    src/rt_motion_policy.cpp
    src/fsr_radiance_cache.cpp
    src/nrc_contract.cpp
    src/nrc_gi.cpp
    src/nrc_gi_selftest.cpp
    src/dx12_raytracing.cpp
    src/dx12_rt_scene.cpp
    src/dx12_async_executor.cpp
    src/dx12_async_bundle.cpp
    src/dx12_async_descriptor.cpp
    src/dx12_async_fence.cpp
    src/jni_bridge.cpp
    src/jni_bridge_p3.cpp
    src/jni_bridge_p4.cpp
    src/dx12_surface.cpp
    src/jni_bridge_p5.cpp
    src/jni_bridge_p6.cpp
    src/jni_bridge_p33.cpp
    src/jni_bridge_p68.cpp
    src/jni_bridge_p69.cpp
    src/jni_bridge_p70.cpp
    src/jni_bridge_gbuffer.cpp
    src/jni_bridge_rt_hand.cpp
    src/jni_bridge_amd_fg.cpp
    src/jni_bridge_nrc.cpp
)

# d3dcompiler：D3DCompile 把 HLSL 编译为 DXBC（vs_5_1/ps_5_1）
# version：fsr_ray_regeneration.cpp 读 denoiser DLL 的 FileVersion 以证明加载的
#          是 FSR Ray Regeneration 1.2.1 而不是别的构建。
target_link_libraries(dx12_mc PRIVATE d3d12 dxgi d3dcompiler version dxguid
    "${NGX_ROOT}/lib/Windows_x86_64/x64/nvsdk_ngx_d.lib")

# 警告级别 + 强制源文件按 UTF-8 解析（源码含中文注释，避免 GBK 代码页误读）
if(MSVC)
    target_compile_options(dx12_mc PRIVATE /W3 /utf-8 /Zi)
    # PDB: keep symbols next to the DLL so hs_err/dump offsets resolve
    # (scripts/symbolize.ps1 uses llvm-symbolizer against dx12_mc.pdb).
    target_link_options(dx12_mc PRIVATE /DEBUG /PDB:${CMAKE_BINARY_DIR}/bin/dx12_mc.pdb)
endif()

# clangd / tooling: emit compile_commands.json on every configure.
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
