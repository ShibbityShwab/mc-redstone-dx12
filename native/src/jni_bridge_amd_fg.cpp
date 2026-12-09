// AMD FSR Frame Generation 4.0.2（swapchain 变体）JNI 入口。
//
// 与 Java 侧的分工：
//   Dx12Config.amd_fg（默认 0）→ Dx12Backend.pushAmdFgConfig()
//     → dx12SetAmdFgConfig(true/false) → amdFgSetConfig()
//   原生 surface 配置路径据此决定是否接管 swapchain / 建 FG context；
//   blit 路径每帧喂深度+运动矢量+相机，Present 由 FI swapchain 完成插值。
//
// 全部入口在 amd_fg=0 时都是空操作（不加载 DLL、不建 context），保证关闭时与
// 未接入该特性前逐字节一致。

#include <jni.h>

#include <string>

#include "amd_fg.h"
#include "dx12_device.h"
#include "dx12_diag_log.h"

extern "C" {

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetAmdFgConfig(
    JNIEnv*, jclass, jboolean enabled) {
    dx12mc::amdFgSetConfig(enabled != JNI_FALSE);
}

// 运动闸门阈值（Dx12Config.fg_interp_gate_px，默认 0 = 关闭）。
// >= 该值（逐帧像素位移）时不生成插值帧；环境变量 DX12_FG_INTERP_GATE_PX 覆盖。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12SetAmdFgInterpGatePx(
    JNIEnv*, jclass, jint px) {
    dx12mc::amdFgSetInterpGatePx((float)px);
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12AmdFgIsActive(
    JNIEnv*, jclass) {
    return dx12mc::amdFgIsActive() ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12AmdFgReset(
    JNIEnv*, jclass) {
    dx12mc::amdFgReset();
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12GetAmdFgStatus(
    JNIEnv* env, jclass) {
    const std::string s = dx12mc::amdFgStatusText() + " | " + dx12mc::amdFgStatsLine();
    return env->NewStringUTF(s.c_str());
}

}  // extern "C"
