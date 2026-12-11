// P70: AMD FSR Ray Regeneration (FSR SDK 2.4 denoiser) JNI entry points.
//
// Pairs with Dx12Native.dx12RtDenoise* and Dx12RtShadowDriver: the driver hands
// us the RT shadow visibility mask plus the per-frame camera block, we prepare
// the denoiser guide inputs and write the denoised visibility into a
// caller-owned R16_FLOAT texture.

#include <jni.h>

#include <cstdio>
#include <string>
#include <vector>

#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "fsr_ray_regeneration.h"

namespace {

dx12mc::Dx12Object* fromHandle(jlong h) {
    return reinterpret_cast<dx12mc::Dx12Object*>(static_cast<uintptr_t>(h));
}

dx12mc::CommandContext* toContext(jlong h) {
    return reinterpret_cast<dx12mc::CommandContext*>(static_cast<uintptr_t>(h));
}

}  // namespace

extern "C" {

// enabled: 0/1 (rt_shadows=1 AND rt_denoise=1). signal: 0=specular-occlusion,
// 1=ambient-occlusion, 2=dominant-light-visibility - the FALLBACK contract used
// only when the shared G-buffer is unavailable. penumbraTenths: radius of the
// dithered disk tap in tenths of a render pixel (0 disables it).
//
// The direct-diffuse contract is automatic: the Java driver builds rt_gbuffer's
// guides immediately before this dispatch whenever the denoiser is active, and
// the native side selects FFX_DENOISER_SIGNAL_DIRECT_DIFFUSE from their
// presence. There is no useGbuffer switch any more.
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseConfigure(
    JNIEnv*, jclass, jboolean enabled, jint signal, jint penumbraTenths) {
    dx12mc::RtDenoiseConfig cfg = dx12mc::rtDenoiseGetConfig();
    cfg.enabled = enabled != JNI_FALSE;
    cfg.signal = (int)signal;
    cfg.penumbraPixels = penumbraTenths <= 0 ? 0.0f : (float)penumbraTenths / 10.0f;
    dx12mc::rtDenoiseSetConfig(cfg);
}

// camera: 86 floats — [0,16) viewProj, [16,32) invViewProj, [32,48) prevViewProj,
//         [48,64) view, [64,80) projection, [80,83) cameraPos, [83,86) lightDir.
// Returns true when the denoised result was written into outDenoised.
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseDispatch(
    JNIEnv* env, jclass, jlong ctx, jlong visibility, jlong outDenoised,
    jfloatArray camera, jint width, jint height) {
    if (!camera) {
        dx12mc::diagLogLine("rt-denoise: dispatch without a camera block");
        return JNI_FALSE;
    }
    const jsize n = env->GetArrayLength(camera);
    if (n < 86) {
        dx12mc::diagLogLine("rt-denoise: camera block too small (%d < 86)", (int)n);
        return JNI_FALSE;
    }
    float data[86];
    env->GetFloatArrayRegion(camera, 0, 86, data);

    dx12mc::RtDenoiseCamera cam{};
    for (int i = 0; i < 16; ++i) {
        cam.viewProj[i] = data[i];
        cam.invViewProj[i] = data[16 + i];
        cam.prevViewProj[i] = data[32 + i];
        cam.view[i] = data[48 + i];
        cam.projection[i] = data[64 + i];
    }
    for (int i = 0; i < 3; ++i) {
        cam.position[i] = data[80 + i];
        cam.lightDirection[i] = data[83 + i];
    }

    std::string err;
    if (!dx12mc::rtDenoiseDispatch(toContext(ctx), fromHandle(visibility),
            fromHandle(outDenoised), cam, (UINT)width, (UINT)height, err)) {
        // Throttled inside the native module; never throws to Java.
        return JNI_FALSE;
    }
    return JNI_TRUE;
}

// Radiance mode (rt_lighting=1): identical camera block, but the signal fed to
// the denoiser is the RTGI radiance pass's radiance/reference pair instead of
// the sun visibility mask. The output is still the resolved visibility the
// linear composite reads.
JNIEXPORT jboolean JNICALL
Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseRadianceDispatch(
    JNIEnv* env, jclass, jlong ctx, jlong visibility, jlong radiance, jlong reference,
    jlong outDenoised, jfloatArray camera, jint width, jint height) {
    if (!camera) {
        dx12mc::diagLogLine("rt-denoise: radiance dispatch without a camera block");
        return JNI_FALSE;
    }
    const jsize n = env->GetArrayLength(camera);
    if (n < 86) {
        dx12mc::diagLogLine("rt-denoise: radiance camera block too small (%d < 86)", (int)n);
        return JNI_FALSE;
    }
    float data[86];
    env->GetFloatArrayRegion(camera, 0, 86, data);

    dx12mc::RtDenoiseCamera cam{};
    for (int i = 0; i < 16; ++i) {
        cam.viewProj[i] = data[i];
        cam.invViewProj[i] = data[16 + i];
        cam.prevViewProj[i] = data[32 + i];
        cam.view[i] = data[48 + i];
        cam.projection[i] = data[64 + i];
    }
    for (int i = 0; i < 3; ++i) {
        cam.position[i] = data[80 + i];
        cam.lightDirection[i] = data[83 + i];
    }

    std::string err;
    if (!dx12mc::rtDenoiseRadianceDispatch(toContext(ctx), fromHandle(visibility),
            fromHandle(radiance), fromHandle(reference), fromHandle(outDenoised), cam,
            (UINT)width, (UINT)height, err)) {
        return JNI_FALSE;
    }
    return JNI_TRUE;
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseStatus(
    JNIEnv* env, jclass) {    const std::string s = dx12mc::rtDenoiseStatusText() + " | last: "
        + dx12mc::rtDenoiseLastDispatchSummary();
    return env->NewStringUTF(s.c_str());
}

// P2 diagnostic: read back the radiance ring (input signal + denoised output)
// and report their means / transfer ratio. Blocking; mask-evidence cadence only.
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseRadianceStats(
    JNIEnv* env, jclass) {
    std::string summary;
    std::string probe;
    const bool haveProbe = dx12mc::rtDenoiseProbeStats(probe);
    if (!dx12mc::rtDenoiseRadianceStats(summary)) {
        // Legacy visibility path: the radiance ring does not exist. The probe
        // is then the only evidence of what the denoiser was given.
        std::string out = summary;
        if (haveProbe) out += " || " + probe;
        return env->NewStringUTF(out.c_str());
    }
    dx12mc::diagLogLine("rt-denoise radiance stats: %s", summary.c_str());
    if (haveProbe) summary += " || " + probe;
    return env->NewStringUTF(summary.c_str());
}

// Standalone self-test (no JVM): used by build/deploy scripts to prove the
// denoiser chain end to end and to emit the raw-vs-denoised evidence images.
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDenoiseSmokeTest(
    JNIEnv* env, jclass) {
    const std::string prefix = dx12mc::diagArtifactPath("rt-denoise-smoke");
    std::string err;
    if (!dx12mc::ensureDevice(err)) {
        return env->NewStringUTF(("ensureDevice failed: " + err).c_str());
    }
    const std::string r = dx12mc::rtDenoiseSmokeTest(prefix.c_str());
    return env->NewStringUTF(r.c_str());
}

}  // extern "C"
