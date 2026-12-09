// JNI 入口：NRC GI 采样循环（对应 Dx12Native 的 dx12Nrc* 方法）。
//
// 全部在渲染线程、命令列表录制状态下调用。rt_nrc=0 时 Java 侧一次都不会调进来，
// 所以"关闭 = 零分配、零 dispatch、零日志"这条硬规则由调用方保证，native 侧
// 每个入口再自己早退一次（防御式，避免以后有人绕过判断）。

#include <jni.h>

#include <cstdio>
#include <cstring>
#include <string>

#include "dx12_device.h"
#include "dx12_rt_scene.h"
#include "nrc_gi.h"

namespace {

dx12mc::Dx12Object* fromHandle(jlong h) {
    return reinterpret_cast<dx12mc::Dx12Object*>(h);
}

jboolean failQuiet(const char* what, const std::string& err) {
    // 失败只记一次：Java 侧看到 false 就关掉 NRC 整个功能，不再每帧刷日志。
    static std::string last;
    if (last != err) {
        last = err;
        dx12mc::dbgLog("%s: %s", what, err.c_str());
        std::fprintf(stderr, "[dx12-nrc-jni] %s: %s\n", what, err.c_str());
        std::fflush(stderr);
    }
    return JNI_FALSE;
}

}  // namespace

extern "C" {

// 配置（rt_nrc 及其调参项）。Java 侧在配置加载/变更时调用；DX12_NRC_LIVE=1
// 时同一入口也用于在线调参（改变学习率三项会重置缓存、重启调度，见
// nrcGiConfigure）。rt_nrc=0 时仍然只是写 cfg，不碰设备。
JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcConfigure(
    JNIEnv*, jclass, jint enabled, jint resDiv, jint trainSamples, jint trainEvery,
    jint holdoutSamples, jint debugView, jfloat gain, jfloat albedo,
    jfloat roughness, jfloat learningRate, jint lrHalfLife, jfloat lrFloor,
    jfloat bboxSnap, jfloat resetBbox, jfloat resetCamera, jfloat resetSun,
    jint resetCooldown, jfloat giFraction, jfloat giMaskDepth,
    jfloat giMaskNormal, jfloat displayGamma, jfloat albedoPrior) {
    dx12mc::NrcGiConfig cfg;
    cfg.enabled = enabled;
    cfg.resDiv = resDiv;
    cfg.trainSamples = trainSamples;
    cfg.trainEvery = trainEvery;
    cfg.holdoutSamples = holdoutSamples;
    cfg.debugView = debugView;
    cfg.gain = gain;
    cfg.albedo = albedo;
    cfg.roughness = roughness;
    cfg.learningRate = learningRate;
    cfg.lrHalfLife = lrHalfLife;
    cfg.lrFloor = lrFloor;
    cfg.bboxSnapBlocks = bboxSnap;
    cfg.resetBboxNorm = resetBbox;
    cfg.resetCameraBlocks = resetCamera;
    cfg.resetSunDeg = resetSun;
    cfg.resetCooldown = resetCooldown;
    cfg.giFraction = giFraction;
    cfg.giMaskDepth = giMaskDepth;
    cfg.giMaskNormal = giMaskNormal;
    cfg.displayGamma = displayGamma;
    cfg.albedoPrior = albedoPrior;
    dx12mc::nrcGiConfigure(cfg);
}

// 预热点：ffx context 的创建在进程内第一次要 ~20 s（驱动编译 provider 的
// 展开版 kernel），必须在拿到渲染尺寸之后就地在后台线程做，绝不能落在首帧。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcPrewarm(
    JNIEnv*, jclass, jint width, jint height) {
    const dx12mc::NrcGiConfig cfg = dx12mc::nrcGiGetConfig();
    if (cfg.enabled == 0) {
        return JNI_FALSE;
    }
    dx12mc::DeviceContext& dev = dx12mc::deviceContextForJni();
    if (!dev.device) {
        return JNI_FALSE;
    }
    dx12mc::nrcGiPrewarm(dev.device.Get(), width, height);
    return JNI_TRUE;
}

// 缓冲区 + kernel 准备（渲染线程）。prewarm 还没完成时返回 false 并带一条
// "还在等"的原因；调用方每帧重试即可。
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcEnsure(
    JNIEnv*, jclass, jint width, jint height) {
    if (dx12mc::nrcGiGetConfig().enabled == 0) {
        return JNI_FALSE;
    }
    dx12mc::DeviceContext& dev = dx12mc::deviceContextForJni();
    if (!dev.device) {
        return JNI_FALSE;
    }
    std::string err;
    if (!dx12mc::nrcGiEnsure(dev.device.Get(), width, height, err)) {
        return failQuiet("dx12NrcEnsure", err);
    }
    return JNI_TRUE;
}

// 每帧录制：Stage A（发射 NrcInput）→ Stage B（追辐射目标）→ Stage C（推理 +
// 训练）→ Stage D（预测写入 predTex）→ Stage D2（双边升采样 + albedo + 标定，
// 合成项写入 giTex）。
//   ctx          CommandContext*
//   depthView    深度纹理的 TextureView（状态必须已是 NON_PIXEL_SHADER_RESOURCE，
//                rt_nrc 只在 rt_shadows=1 下生效，此时 rtDispatch 已经把它转过）
//   predTex      预测辐射纹理（Java 侧创建的 RGBA16F，带 UAV）
//   giTex        合成项纹理（Java 侧创建的全分辨率 RGBA16F，带 UAV）
//   sceneColor   世界颜色副本（RGBA8_UNORM，dx12CopyTextureToTexture 之后处于
//                COMMON；本阶段自己包 COMMON→NPSR→COMMON）
//   camera       86 个 float 的相机块，与 dx12RtDenoiseDispatch 完全相同
JNIEXPORT jboolean JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcFrame(
    JNIEnv* env, jclass, jlong ctx, jlong depthView, jlong predTex, jlong giTex,
    jlong sceneColor, jfloatArray camera, jint width, jint height) {
    if (dx12mc::nrcGiGetConfig().enabled == 0) {
        return JNI_FALSE;
    }
    if (!ctx || !depthView || !predTex || !giTex || !sceneColor || !camera) {
        return failQuiet("dx12NrcFrame", "null argument");
    }
    dx12mc::CommandContext* context =
        reinterpret_cast<dx12mc::CommandContext*>(ctx);
    dx12mc::DeviceContext& dev = dx12mc::deviceContextForJni();
    if (!context->commandList || !dev.device) {
        return failQuiet("dx12NrcFrame", "no command list or device");
    }
    ID3D12Resource* tlas = dx12mc::rtActiveTlas();
    if (!tlas) {
        return failQuiet("dx12NrcFrame", "no TLAS yet (no chunk geometry built)");
    }
    dx12mc::Dx12Object* depthObj = fromHandle(depthView);
    if (!depthObj->sourceTexture || !depthObj->sourceTexture->resource) {
        return failQuiet("dx12NrcFrame", "depth view has no backing texture");
    }
    dx12mc::Dx12Object* predObj = fromHandle(predTex);
    if (!predObj->resource) {
        return failQuiet("dx12NrcFrame", "prediction texture has no resource");
    }
    dx12mc::Dx12Object* giObj = fromHandle(giTex);
    if (!giObj->resource) {
        return failQuiet("dx12NrcFrame", "composite-term texture has no resource");
    }
    dx12mc::Dx12Object* colorObj = fromHandle(sceneColor);
    if (!colorObj->resource) {
        return failQuiet("dx12NrcFrame", "scene colour texture has no resource");
    }

    float cam[86] = {};
    const jsize n = env->GetArrayLength(camera);
    if (n < 86) {
        return failQuiet("dx12NrcFrame", "camera block shorter than 86 floats");
    }
    env->GetFloatArrayRegion(camera, 0, 86, cam);

    dx12mc::NrcGiFrameParams p;
    p.depth = depthObj->sourceTexture->resource.Get();
    p.queue = dev.queue.Get();
    p.predTex = predObj->resource.Get();
    p.giTex = giObj->resource.Get();
    p.sceneColor = colorObj->resource.Get();
    p.sceneTlas = tlas->GetGPUVirtualAddress();
    // 与 dx12RtDenoiseDispatch 同一份相机块布局：
    //   [0,16) viewProj  [16,32) invViewProj  [32,48) prevViewProj
    //   [48,64) view     [64,80) projection   [80,83) cameraPos  [83,86) 光源方向
    std::memcpy(p.invViewProj, cam + 16, sizeof(float) * 16);
    p.cameraPos[0] = cam[80];
    p.cameraPos[1] = cam[81];
    p.cameraPos[2] = cam[82];
    p.sunDir[0] = -cam[83];
    p.sunDir[1] = -cam[84];
    p.sunDir[2] = -cam[85];
    p.renderW = width;
    p.renderH = height;
    {
        float lo[3] = { 0, 0, 0 };
        float hi[3] = { 0, 0, 0 };
        if (dx12mc::rtSceneBounds(lo, hi)) {
            p.haveSceneBounds = true;
            for (int i = 0; i < 3; ++i) {
                p.sceneLower[i] = lo[i];
                p.sceneUpper[i] = hi[i];
            }
        }
    }

    std::string err;
    if (!dx12mc::nrcGiRecordFrame(context->commandList, p, err)) {
        return failQuiet("dx12NrcFrame", err);
    }
    return JNI_TRUE;
}

// 一行状态（周期性日志用）。rt_nrc=0 时返回固定短串，不会触发任何工作。
JNIEXPORT jstring JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcStatus(
    JNIEnv* env, jclass) {
    const std::string s = dx12mc::nrcGiStatus();
    return env->NewStringUTF(s.c_str());
}

// 非阻塞诊断（计数器 + 误差指标）。rt_nrc=0 时返回 null。
// 返回：counters[0], counters[1], 保留数, 网格数 | holdout relL1, absL1,
//       meanTarget, n | train relL1, absL1, meanTarget, n | canary
//       | resets, learningRate, rolling relL1  （后三项 2026-12-09 追加）
JNIEXPORT jfloatArray JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcDiag(
    JNIEnv* env, jclass) {
    dx12mc::NrcGiDiag d;
    if (!dx12mc::nrcGiPollDiag(d)) {
        return nullptr;
    }
    const int kCount = 33;
    jfloat buf[kCount] = {
        (jfloat)d.counterInference,
        (jfloat)d.counterTraining,
        (jfloat)d.gridSamples,
        (jfloat)d.nHeldout,
        (jfloat)d.relL1Heldout,
        (jfloat)d.absL1Heldout,
        (jfloat)d.meanTargetHeldout,
        (jfloat)d.relL1Train,
        (jfloat)d.absL1Train,
        (jfloat)d.meanTargetTrain,
        (jfloat)d.nTrain,
        (jfloat)d.canaryClear,
        (jfloat)d.resets,
        (jfloat)d.learningRate,
        (jfloat)d.relL1HeldoutRolling,
        (jfloat)d.relDriftHeldout,
        (jfloat)d.nDrift,
        // ---- Stage D2 (GI composite), appended 2026-12-09 ----------------
        (jfloat)d.giRatio,
        (jfloat)d.giKAmb,
        (jfloat)d.giKSun,
        (jfloat)d.giTermFlat,
        (jfloat)d.giSceneFlat,
        (jfloat)d.giTermShadow,
        (jfloat)d.giSceneShadow,
        (jfloat)d.giTermSide,
        (jfloat)d.giSceneSide,
        (jfloat)d.giTermCorner,
        (jfloat)d.giSceneCorner,
        (jfloat)d.giMeanSceneLit,
        (jfloat)d.giMeanSceneShadow,
        (jfloat)d.giCalSamples,
        (jfloat)d.giCalGroups,
    };
    jfloatArray out = env->NewFloatArray(kCount);
    if (!out) return nullptr;
    env->SetFloatArrayRegion(out, 0, kCount, buf);
    return out;
}

JNIEXPORT jfloat JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcIndirectGain(
    JNIEnv*, jclass) {
    return (jfloat)dx12mc::nrcGiIndirectGain();
}

JNIEXPORT void JNICALL Java_com_xgdt_dx12_dx12_Dx12Native_dx12NrcShutdown(
    JNIEnv*, jclass) {
    dx12mc::nrcGiShutdown();
}

}  // extern "C"
