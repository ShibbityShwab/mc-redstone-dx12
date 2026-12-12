#pragma once

// ===========================================================================
// P68：世界几何光追场景（DXR）
//
// Java 侧在区块网格上传时把 CPU 顶点/索引字节交给这里，按 section 建独立
// BLAS；每帧把这些 BLAS 以平移实例组成 TLAS。光追 pass 用深度缓冲重建
// 像素世界位置，向太阳发 shadow ray，输出可见性纹理给后续 pass 使用。
//
// 顶点格式沿用原版地形 BLOCK：stride 40，position = RGB32_FLOAT @ offset 0。
// 顶点位置是 section 局部坐标（0..16），世界位置由实例变换给出。
// ===========================================================================

#include "dx12_device.h"

#include <string>

namespace dx12mc {

// 上传/替换一个 section 某一渲染层的几何。key 由 Java 侧生成（SectionPos.asLong）。
// layer 是 ChunkSectionLayer 的 ordinal（0=SOLID 1=CUTOUT 2=TRANSLUCENT）——
// 同一 section 的不同层是互相独立的网格，各自一份 BLAS。
// cx/cy/cz 是 section 坐标（1 section = 16 格）。index32=false 时索引按 uint16。
// 线程安全：可在区块构建 worker 线程调用。
bool rtUpdateSection(long long key, int layer, int cx, int cy, int cz,
    const void* vertices, int vertexBytes, int vertexStride, int vertexCount,
    const void* indices, int indexBytes, int indexCount, bool index32,
    std::string& err);

bool rtRemoveSection(long long key);
void rtResetScene();

struct RtStats {
    int sections = 0;       // 已登记的 section 数
    int builtSections = 0;  // 已建好 BLAS 的 section 数
    int triangles = 0;      // 已建 BLAS 的三角形总数
    bool tlasReady = false;
};

// 在命令列表上录制尚未构建的 BLAS，以及（脏时）重建的 TLAS。
// 必须在渲染线程、command list 录制状态下调用。
bool rtBuildAccelerationStructures(CommandContext* ctx, std::string& err);

RtStats rtGetStats();

// 光追管线（懒初始化）。
bool rtEnsurePipeline(std::string& err);

// 内置阴影模式开关（无光影包时的 Java 驱动）。只用于诊断日志措辞：
// 真正的资源分配仍然只由 rtBuildAccelerationStructures / rtDispatch 触发，
// 因此关闭时（Java 侧标志 = 0）调用一次不会产生任何 GPU 资源。
void rtSetBuiltinMode(bool on);

// 太阳圆锥软阴影参数（配置项 rt_sun_angle / rt_samples）。
//   angleDeg  太阳角半径（度）。半影半宽 = 遮挡物到接收面的距离 * tan(angleDeg)，
//             所以半影真正随距离变宽；0 退化为旧硬阴影（圆锥塌成一条方向）。
//   samples   每像素光线数 1..8（编译期宏 RT_SUN_CONE_SAMPLES）。
// 两者都只在建 RTPSO 时生效（着色器编译期常量），取值越界会自动夹紧。
// 不分配任何 GPU 资源，因此在 rt_shadows=0 时调用同样无副作用。
void rtSetSunCone(float angleDeg, int samples);

// 执行 DispatchRays。
//   depthView       深度纹理的 TextureView（Dx12Object::Kind::TextureView）
//   outTex          输出纹理（创建时必须带 UAV 标志）
//   uniformBuffer   ShaderPackUniforms 常量缓冲
//   uniformOffset   该 CB 在 buffer 内的字节偏移（256 对齐）
bool rtDispatch(CommandContext* ctx, Dx12Object* depthView,
    Dx12Object* outTex, Dx12Object* uniformBuffer, long long uniformOffset,
    int width, int height, std::string& err);

// ---------------------------------------------------------------------------
// RTGI radiance pass (rt_lighting=1; docs/RTGI-RADIANCE-SPEC.md).
//
// The legacy path (rt_lighting=0, shipped default) traces the sun-only cone and
// writes a visibility mask.  The radiance pass writes a LINEAR radiance signal
// instead - sun cone * N.L * visibility + sky dome + the Horizon-style light
// grid's block lights - plus a second "unshadowed reference" texture with the
// same model minus visibility.  Radiance / reference is the scale-invariant
// fraction of light that reaches the pixel; the FSR Ray Regeneration
// DIRECT_DIFFUSE denoiser filters the radiance and the composite uses the ratio.
//
// Both targets are RGBA16F with UAV usage at render resolution.  The pass is
// lazy: nothing is compiled or allocated until rt_lighting=1 actually dispatches
// it, so the shipped mask path is untouched.
// ---------------------------------------------------------------------------

// Latch the requested lighting mode (0 = legacy mask, 1 = radiance pass).
// Logs `[dx12-lighting] mode=N ...` on change; no GPU resources are touched.
void rtSetLightingMode(int mode);
int rtGetLightingMode();

// Dispatch the radiance pass.  cameraPos is the SAME origin the light grid is
// built around (the Java driver passes the live camera position), so a pixel
// can find its own grid cell in the shader.
bool rtDispatchRadiance(CommandContext* ctx, Dx12Object* depthView, Dx12Object* radianceTex,
    Dx12Object* referenceTex, Dx12Object* uniformBuffer, long long uniformOffset,
    int width, int height, float cameraX, float cameraY, float cameraZ, std::string& err);

// RT water reflections (rtx_reflections=1). One reflection ray per water pixel
// against the live TLAS; the water surface comes from the frontend R32_FLOAT
// water mask, and hits are shaded by sampling the world-colour copy at the hit's
// projected screen position. Writes (reflected colour, Fresnel weight) into the
// caller-owned RGBA16F UAV. The scene colour, water mask and uniform buffer are
// the same ones the post pass already uses, so the shipped path is untouched.
bool rtDispatchReflections(CommandContext* ctx, Dx12Object* depthView, Dx12Object* outTex,
    Dx12Object* sceneColorView, Dx12Object* uniformBuffer, long long uniformOffset, int width, int height, float cameraX, float cameraY,
    float cameraZ, std::string& err);

// One-shot diagnostic: read back 5 full rows (10/30/50/70/90% down the frame)
// from an RGBA16F radiance target and report per-band mean luminance/RGB.  It
// answers "is the radiance nonzero, spatially varying, and in a sane range"
// without a full-frame readback.  Blocking (deviceWaitIdle) - call once.
bool rtRadianceStats(Dx12Object* tex, const char* tag, const char* label,
    std::string& summary);

// One-shot diagnosis of the RT sun-visibility mask (diagnostics only).
//
//   tex      RGBA16_FLOAT or R16_FLOAT visibility texture
//   tag      label used in the log line ("rt-mask")
//   label    optional file label; the decoded mask is written to
//            <workspace>\rt-shadow-mask-<label>.pgm (and always to the canonical
//            rt-shadow-mask.pgm). Pass the sample identity, e.g. "raw-f0120",
//            so a sampling series or a live A/B never overwrites a leg.
//   summary  filled with a one-line min/mean/max + shadowed/lit/penumbra summary
//
// Reads the whole texture back (deviceWaitIdle) and reports whether the mask
// has real content: non-zero on lit ground, exactly 0 under an occluder, and a
// non-empty penumbra band in between.  Blocking — diagnostics cadence only.
bool rtMaskStats(Dx12Object* tex, const char* tag, const char* label, std::string& summary);

// ---------------------------------------------------------------------------
// NRC GI 采样循环用的只读访问器（见 nrc_gi.h）。
//
// rtActiveTlas：当前可遍历的 TLAS（没有则 nullptr）。与 rtDispatch 用的是同一个
// 加速结构，所以 GI 的辐射光线和阴影光线看到的是完全相同的几何。
//
// rtSceneBounds：所有已建 BLAS 的 section 的并集包围盒（世界坐标）。GI 用它把
// 采样点位置归一化到 [0,1]（AMD 的 NormalizeCachePosition 要求场景 bbox）。
// 没有任何 section 时返回 false，调用方自行退化为「相机 ±48 格」。
// ---------------------------------------------------------------------------
ID3D12Resource* rtActiveTlas();
bool rtSceneBounds(float lower[3], float upper[3]);

// 设备重建时释放全部资源。
void rtResetAll();

// CPU raster of the collected glass triangles into a screen coverage mask.
// viewProj is the row-major 16-float world->clip matrix from the frame camera
// block. Returns the covered pixel count (0 = no glass, -1 = bad input).
int rtGlassMaskRaster(const float* viewProj, int width, int height);

}  // namespace dx12mc
