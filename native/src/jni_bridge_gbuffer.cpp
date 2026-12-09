// P1: G-buffer JNI entry points.
//
// Pairs with Dx12Native.dx12RtGbuffer* and Dx12RtShadowDriver. The driver calls
// dx12RtGbufferFrame once per frame, after the RT sun-visibility dispatch and
// the world-colour copy, and before the hand denoiser / Ray Regeneration. Both
// of those then read the very same guide textures from native, which is the
// point of P1: one G-buffer, not three reconstructions.

#include <jni.h>

#include <cstdio>
#include <string>

#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "rt_gbuffer.h"

namespace {

dx12mc::CommandContext* toContext(jlong h) {
    return reinterpret_cast<dx12mc::CommandContext*>(static_cast<uintptr_t>(h));
}

ID3D12Resource* toResource(jlong h) {
    if (h == 0) return nullptr;
    dx12mc::Dx12Object* obj = reinterpret_cast<dx12mc::Dx12Object*>(
        static_cast<uintptr_t>(h));
    if (!obj || obj->kind != dx12mc::Dx12Object::Kind::Texture) return nullptr;
    return obj->resource.Get();
}

constexpr int kCameraFloats = 86;

}  // namespace

extern "C" {

// enabled: driver-controlled. The shared G-buffer is an automatic internal part
// of the rt_denoise=1 path; the driver enables it exactly while the denoiser
// needs the guides and leaves it off for the shipped rt_denoise=0 profile.
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtGbufferConfigure(
    JNIEnv*, jclass, jboolean enabled) {
    dx12mc::GbufConfig cfg = dx12mc::gbufGetConfig();
    cfg.enabled = enabled != JNI_FALSE;
    dx12mc::gbufSetConfig(cfg);
}

// Records the water mask the frontend bound for terrain_translucent (R32_FLOAT,
// render resolution). 0 clears it. Used for material class 2 / roughness .05.
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtGbufferWaterMask(
    JNIEnv*, jclass, jlong handle) {
    dx12mc::gbufSetWaterMask((long long)handle);
}

// colour: the world-colour copy (post-tonemap). visibility: the raw RT sun mask.
// waterMask: the R32_FLOAT water mask for THIS frame (0 = unavailable).
// camera: the same 86-float block dx12RtDenoiseDispatch takes.
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtGbufferFrame(
    JNIEnv* env, jclass, jlong ctx, jlong colour, jlong visibility, jlong waterMask,
    jfloatArray camera, jint width, jint height) {
    if (!camera) {
        dx12mc::diagLogLine("gbuffer: frame without a camera block");
        return JNI_FALSE;
    }
    const jsize n = env->GetArrayLength(camera);
    if (n < kCameraFloats) {
        dx12mc::diagLogLine("gbuffer: camera block too small (%d < %d)", (int)n,
            kCameraFloats);
        return JNI_FALSE;
    }
    float data[kCameraFloats];
    env->GetFloatArrayRegion(camera, 0, kCameraFloats, data);

    dx12mc::GbufCamera cam{};
    for (int i = 0; i < 16; ++i) {
        cam.viewProj[i] = data[i];
        cam.invViewProj[i] = data[16 + i];
        cam.prevViewProj[i] = data[32 + i];
    }
    for (int i = 0; i < 3; ++i) {
        cam.position[i] = data[80 + i];
        cam.lightDirection[i] = data[83 + i];
    }

    std::string err;
    // The water mask is passed as a raw Dx12Object handle and validated inside
    // gbufFrame every frame (it belongs to the level target bundle, so it can be
    // closed when the level unloads).
    if (waterMask != 0) {
        dx12mc::gbufSetWaterMask((long long)waterMask);
    }
    if (!dx12mc::gbufFrame(toContext(ctx), toResource(colour), toResource(visibility),
            cam, (UINT)width, (UINT)height, err)) {
        return JNI_FALSE;
    }
    return JNI_TRUE;
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtGbufferStatus(
    JNIEnv* env, jclass) {
    std::string s = dx12mc::gbufStatusText() + " | "
        + dx12mc::gbufProvenanceLine();
    // One-shot guide readback. The status text is the only evidence channel that
    // exists without adding a new Dx12Native declaration, and the Java driver
    // already calls it at the mask-evidence cadence, so the probe rides along.
    std::string guides;
    if (dx12mc::gbufGuideStatsIfDue(guides)) {
        s += " | " + guides;
    }
    return env->NewStringUTF(s.c_str());
}

}  // extern "C"
