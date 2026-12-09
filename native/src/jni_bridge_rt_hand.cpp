// P71: hand denoiser (rt_hand_denoise) JNI entry points.
//
// Pairs with Dx12Native.dx12RtHandDenoise* and Dx12RtShadowDriver: the driver
// hands us the RT shadow visibility mask plus the per-frame camera block, we run
// the classical spatial + temporal filter and write the result into a
// caller-owned R16_FLOAT texture, which is then either fed to AMD FSR Ray
// Regeneration or composited directly (rt_denoise=0 comparison path).

#include <jni.h>

#include <cstdio>
#include <string>

#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "rt_hand_denoise.h"

namespace {

dx12mc::Dx12Object* fromHandle(jlong h) {
    return reinterpret_cast<dx12mc::Dx12Object*>(static_cast<uintptr_t>(h));
}

dx12mc::CommandContext* toContext(jlong h) {
    return reinterpret_cast<dx12mc::CommandContext*>(static_cast<uintptr_t>(h));
}

}  // namespace

extern "C" {

// enabled: 0/1 (rt_shadows=1 AND rt_hand_denoise=1).
// strengthPercent: rt_hand_denoise_strength * 100 (0..100).
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtHandDenoiseConfigure(
    JNIEnv*, jclass, jboolean enabled, jint strengthPercent) {
    dx12mc::RtHandDenoiseConfig cfg = dx12mc::rtHandDenoiseGetConfig();
    cfg.enabled = enabled != JNI_FALSE;
    const int pct = strengthPercent < 0 ? 0 : (strengthPercent > 100 ? 100 : strengthPercent);
    cfg.strength = (float)pct / 100.0f;
    dx12mc::rtHandDenoiseSetConfig(cfg);
}

// camera: the same 86-float block dx12RtDenoiseDispatch takes; only
//         [0,16) viewProj, [16,32) invViewProj and [80,83) cameraPos are used.
// Returns true when the filtered result was written into outHand.
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtHandDenoiseDispatch(
    JNIEnv* env, jclass, jlong ctx, jlong visibility, jlong outHand, jfloatArray camera,
    jint width, jint height) {
    if (!camera) {
        dx12mc::diagLogLine("rt-hand: dispatch without a camera block");
        return JNI_FALSE;
    }
    const jsize n = env->GetArrayLength(camera);
    if (n < 86) {
        dx12mc::diagLogLine("rt-hand: camera block too small (%d < 86)", (int)n);
        return JNI_FALSE;
    }
    float data[86];
    env->GetFloatArrayRegion(camera, 0, 86, data);

    dx12mc::RtHandCamera cam{};
    for (int i = 0; i < 16; ++i) {
        cam.viewProj[i] = data[i];
        cam.invViewProj[i] = data[16 + i];
    }
    for (int i = 0; i < 3; ++i) {
        cam.position[i] = data[80 + i];
    }

    std::string err;
    if (!dx12mc::rtHandDenoiseDispatch(toContext(ctx), fromHandle(visibility),
            fromHandle(outHand), cam, (UINT)width, (UINT)height, err)) {
        // Throttled inside the native module; never throws to Java.
        return JNI_FALSE;
    }
    return JNI_TRUE;
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtHandDenoiseStatus(
    JNIEnv* env, jclass) {
    const std::string s = dx12mc::rtHandDenoiseStatusText();
    return env->NewStringUTF(s.c_str());
}

// Offscreen measurement harness (real shaders, real denoiser, synthetic scene).
// Writes its numbers to dll-diag.log and returns the one-line summary.
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtHandDenoiseMeasure(
    JNIEnv* env, jclass) {
    const std::string prefix =
        "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace\\rt-hand-measure";
    const std::string r = dx12mc::rtHandDenoiseSmokeTest(prefix.c_str());
    return env->NewStringUTF(r.c_str());
}

}  // extern "C"
