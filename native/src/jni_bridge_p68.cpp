// P68：世界几何光追的 JNI 入口（对应 Dx12Native 的 dx12Rt* 方法）。
//
// 区块几何在 worker 线程上送（dx12RtUpdateSection），加速结构构建与
// DispatchRays 在渲染线程执行（dx12RtBuildScene / dx12RtDispatch）。

#include <jni.h>

#include <cstdio>
#include <string>

#include "dx12_device.h"
#include "dx12_diag_log.h"
#include "dx12_rt_scene.h"

namespace {

dx12mc::Dx12Object* fromHandle(jlong h) {
    return reinterpret_cast<dx12mc::Dx12Object*>(h);
}

jboolean failQuiet(JNIEnv*, const std::string& what, const std::string& err) {
    dx12mc::dbgLog("%s: %s", what.c_str(), err.c_str());
    return JNI_FALSE;
}

}  // namespace

extern "C" {

// 上传/替换一个 section 的几何。返回 false 表示跳过（几何为空或 DXR 不可用），
// 不抛异常：区块构建线程上抛异常会打断整个批次。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtUpdateSection(
    JNIEnv* env, jclass, jlong key, jint layer, jint cx, jint cy, jint cz,
    jobject vertexBuffer, jint vertexStride, jint vertexCount,
    jobject indexBuffer, jint indexCount, jboolean index32) {
    if (!vertexBuffer || !indexBuffer) {
        return JNI_FALSE;
    }
    auto* vptr = static_cast<const unsigned char*>(env->GetDirectBufferAddress(vertexBuffer));
    auto* iptr = static_cast<const unsigned char*>(env->GetDirectBufferAddress(indexBuffer));
    jlong vcap = env->GetDirectBufferCapacity(vertexBuffer);
    jlong icap = env->GetDirectBufferCapacity(indexBuffer);
    if (!vptr || !iptr || vcap <= 0 || icap <= 0) {
        return failQuiet(env, "dx12RtUpdateSection",
            "几何 ByteBuffer 不是 direct buffer");
    }

    int vertexBytes = (int)(vertexStride * vertexCount);
    int indexBytes = (int)(indexCount * (index32 ? 4 : 2));
    if (vertexBytes > vcap) vertexBytes = (int)vcap;
    if (indexBytes > icap) indexBytes = (int)icap;

    std::string err;
    if (!dx12mc::rtUpdateSection(key, layer, cx, cy, cz, vptr, vertexBytes, vertexStride,
            vertexCount, iptr, indexBytes, indexCount, index32 != JNI_FALSE, err)) {
        return failQuiet(env, "dx12RtUpdateSection", err);
    }
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtRemoveSection(
    JNIEnv*, jclass, jlong key) {
    return dx12mc::rtRemoveSection(key) ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtClearScene(
    JNIEnv*, jclass) {
    dx12mc::rtResetScene();
}

// 每帧在命令列表录制状态下调用：分帧建 BLAS + 脏时重建 TLAS。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtBuildScene(
    JNIEnv* env, jclass, jlong ctx) {
    auto* context = reinterpret_cast<dx12mc::CommandContext*>(ctx);
    std::string err;
    if (!dx12mc::rtBuildAccelerationStructures(context, err)) {
        return failQuiet(env, "dx12RtBuildScene", err);
    }
    return JNI_TRUE;
}

JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDispatch(
    JNIEnv* env, jclass, jlong ctx, jlong depthView, jlong outTexture,
    jlong uniformBuffer, jint uniformOffset, jint width, jint height) {
    auto* context = reinterpret_cast<dx12mc::CommandContext*>(ctx);
    std::string err;
    if (!dx12mc::rtDispatch(context, fromHandle(depthView), fromHandle(outTexture),
            fromHandle(uniformBuffer), uniformOffset, width, height, err)) {
        return failQuiet(env, "dx12RtDispatch", err);
    }
    return JNI_TRUE;
}

JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtStats(
    JNIEnv* env, jclass) {
    dx12mc::RtStats s = dx12mc::rtGetStats();
    char buf[192];
    snprintf(buf, sizeof(buf),
        "sections=%d built=%d tris=%d tlas=%s",
        s.sections, s.builtSections, s.triangles, s.tlasReady ? "yes" : "no");
    return env->NewStringUTF(buf);
}

// 内置阴影模式开关（rt_shadows=1 时由 Java 驱动调用）。只写诊断日志：
// 不分配任何 GPU 资源，因此 flag=0 时不存在副作用。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtSetBuiltinMode(
    JNIEnv*, jclass, jboolean enabled) {
    dx12mc::rtSetBuiltinMode(enabled != JNI_FALSE);
}

// 太阳圆锥软阴影参数（rt_sun_angle 度 / rt_samples 每像素光线数）。
// 只记录期望值：着色器把两者当编译期宏，所以真正生效在 RTPSO 创建时。
// 不分配 GPU 资源，rt_shadows=0 时不会被调用。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtSetSunCone(
    JNIEnv*, jclass, jfloat angleDeg, jint samples) {
    dx12mc::rtSetSunCone((float)angleDeg, (int)samples);
}

// 只创建 RTPSO（不录任何命令）：主菜单没有世界几何时用它证明光追管线可用。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtEnsurePipeline(
    JNIEnv* env, jclass) {
    std::string err;
    if (!dx12mc::rtEnsurePipeline(err)) {
        return failQuiet(env, "dx12RtEnsurePipeline", err);
    }
    return JNI_TRUE;
}

// 一次性诊断：读回 RT 太阳可见性掩码并输出统计 + rt-shadow-mask.pgm
// （以及带 label 的 rt-shadow-mask-<label>.pgm）。阻塞（deviceWaitIdle），
// 确认掩码"受光≈1 / 遮挡=0 / 半影连续"，并保留每个采样标签的文件。
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtMaskStats(
    JNIEnv* env, jclass, jlong texHandle, jstring tag, jstring label) {
    const char* ctag = tag ? env->GetStringUTFChars(tag, nullptr) : nullptr;
    const char* clabel = label ? env->GetStringUTFChars(label, nullptr) : nullptr;
    std::string summary;
    const bool ok = dx12mc::rtMaskStats(fromHandle(texHandle), ctag ? ctag : "rt-mask",
        clabel ? clabel : "", summary);
    if (ctag) env->ReleaseStringUTFChars(tag, ctag);
    if (clabel) env->ReleaseStringUTFChars(label, clabel);
    if (!ok) {
        dx12mc::diagLogLine("rt-shadow mask stats: FAILED (%s)", summary.c_str());
        return nullptr;
    }
    dx12mc::diagLogLine("rt-shadow mask stats: %s", summary.c_str());
    return env->NewStringUTF(summary.c_str());
}

// RTGI radiance pass (rt_lighting=1).  Writes the shadowed radiance and the
// unshadowed reference into two caller-owned RGBA16F UAV textures; the camera
// position is the origin of the light grid the shader looks up per pixel.
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDispatchRadiance(
    JNIEnv* env, jclass, jlong ctx, jlong depthView, jlong radianceTex, jlong referenceTex,
    jlong uniformBuffer, jint uniformOffset, jint width, jint height,
    jfloat camX, jfloat camY, jfloat camZ) {
    auto* context = reinterpret_cast<dx12mc::CommandContext*>(ctx);
    std::string err;
    if (!dx12mc::rtDispatchRadiance(context, fromHandle(depthView), fromHandle(radianceTex),
            fromHandle(referenceTex), fromHandle(uniformBuffer), uniformOffset, width, height,
            (float)camX, (float)camY, (float)camZ, err)) {
        return failQuiet(env, "dx12RtDispatchRadiance", err);
    }
    return JNI_TRUE;
}

// RT water reflections (rtx_reflections=1). The water mask and scene-colour
// views are the Java-side SRVs of the frontend mask and the world-colour copy.
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtDispatchReflections(
    JNIEnv* env, jclass, jlong ctx, jlong depthView, jlong outTex, jlong sceneColorView,
    jlong uniformBuffer, jint uniformOffset, jint width, jint height,
    jfloat camX, jfloat camY, jfloat camZ) {
    auto* context = reinterpret_cast<dx12mc::CommandContext*>(ctx);
    std::string err;
    if (!dx12mc::rtDispatchReflections(context, fromHandle(depthView), fromHandle(outTex),
            fromHandle(sceneColorView), fromHandle(uniformBuffer), uniformOffset, width, height,
            (float)camX, (float)camY, (float)camZ, err)) {
        return failQuiet(env, "dx12RtDispatchReflections", err);
    }
    return JNI_TRUE;
}

// One-shot 5-band reflection readback (deviceWaitIdle; diagnostics cadence only).
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtReflectionStats(
    JNIEnv* env, jclass, jlong texHandle, jstring tag, jstring label) {
    const char* ctag = tag ? env->GetStringUTFChars(tag, nullptr) : nullptr;
    const char* clabel = label ? env->GetStringUTFChars(label, nullptr) : nullptr;
    std::string summary;
    const bool ok = dx12mc::rtRadianceStats(fromHandle(texHandle),
        ctag ? ctag : "rt-reflection", clabel ? clabel : "", summary);
    if (ctag) env->ReleaseStringUTFChars(tag, ctag);
    if (clabel) env->ReleaseStringUTFChars(label, clabel);
    if (!ok) {
        dx12mc::diagLogLine("[rt-reflection] band stats: FAILED (%s)", summary.c_str());
        return nullptr;
    }
    dx12mc::diagLogLine("[rt-reflection] band stats: %s", summary.c_str());
    return env->NewStringUTF(summary.c_str());
}

// One-shot 5-band radiance readback (deviceWaitIdle; diagnostics cadence only).
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtRadianceStats(
    JNIEnv* env, jclass, jlong texHandle, jstring tag, jstring label) {
    const char* ctag = tag ? env->GetStringUTFChars(tag, nullptr) : nullptr;
    const char* clabel = label ? env->GetStringUTFChars(label, nullptr) : nullptr;
    std::string summary;
    const bool ok = dx12mc::rtRadianceStats(fromHandle(texHandle),
        ctag ? ctag : "rt-lighting", clabel ? clabel : "", summary);
    if (ctag) env->ReleaseStringUTFChars(tag, ctag);
    if (clabel) env->ReleaseStringUTFChars(label, clabel);
    if (!ok) {
        dx12mc::diagLogLine("[rt-lighting] radiance band stats: FAILED (%s)", summary.c_str());
        return nullptr;
    }
    dx12mc::diagLogLine("[rt-lighting] radiance band stats: %s", summary.c_str());
    return env->NewStringUTF(summary.c_str());
}

JNIEXPORT jint JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12RtGlassMask(
    JNIEnv* env, jclass, jfloatArray camera, jint width, jint height) {
    if (!camera) {
        return -1;
    }
    if (env->GetArrayLength(camera) < 16) {
        return -1;
    }
    float viewProj[16];
    env->GetFloatArrayRegion(camera, 0, 16, viewProj);
    return (jint)dx12mc::rtGlassMaskRaster(viewProj, (int)width, (int)height);
}
}  // extern "C"
