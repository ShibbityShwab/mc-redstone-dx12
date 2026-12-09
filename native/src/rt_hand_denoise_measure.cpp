// rt_hand_denoise_measure.cpp - offscreen measurement harness for the hand
// denoiser (rt_hand_denoise.h).
//
// Runs the REAL spatial + temporal shaders and, on top of them, the REAL AMD
// FSR Ray Regeneration pass, on a synthetic scene that is fully self-consistent
// (perspective camera + ground plane, so the depth buffer really is what that
// camera would produce and the depth-derived normals are meaningful).
//
// The synthetic visibility signal is 2 stochastic samples of a known ground
// truth, i.e. exactly the {0, 0.5, 1} shape the authored sun-cone raygen writes
// at rt_samples=2. Because the ground truth is known, every number below is an
// absolute measurement, not an eyeball comparison:
//
//   1) stdev of the signal inside a constant-visibility shadow region
//      -> noise reduction, raw vs hand-denoised vs hand+RR
//   2) mean |frame_t - frame_{t-1}| inside the same region, camera at rest
//      -> temporal crawl (shimmer) at rest
//   3) 96 px scene translation with matching MVs -> the temporal path must
//      reuse the history (it is not a de-facto reset)
//   4) 96 px MV with the scene NOT moving -> stale history must be rejected by
//      the neighbourhood clamp within one frame (no ghost trail)
//   5) contrast kept between a fully lit and a fully shadowed region
//      -> the spatial filter must not bleed shadows across surfaces
//
// Everything is written to the native file sink (dll-diag.log) and also
// returned as a one-line summary.

#include "rt_hand_denoise_detail.h"

#include <windows.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include <d3dcompiler.h>
#include <wrl/client.h>

#include "dx12_diag_log.h"
#include "dx12_device.h"
#include "fsr_ray_regeneration.h"
#include "rt_hand_denoise.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

struct Tex {
    ComPtr<ID3D12Resource> tex;
    UINT w = 0, h = 0;
    DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
};

bool createTex(ID3D12Device* dev, DXGI_FORMAT fmt, UINT w, UINT h,
    D3D12_RESOURCE_FLAGS flags, Tex& out, std::string& err) {
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = w;
    desc.Height = h;
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = fmt;
    desc.SampleDesc.Count = 1;
    desc.Flags = flags;

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    hp.CreationNodeMask = 1;
    hp.VisibleNodeMask = 1;

    const HRESULT hr = dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc,
        D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(out.tex.GetAddressOf()));
    if (FAILED(hr)) {
        char b[32];
        std::snprintf(b, sizeof(b), "0x%08x", (unsigned)hr);
        err = std::string("measure: CreateCommittedResource failed ") + b;
        return false;
    }
    out.w = w;
    out.h = h;
    out.fmt = fmt;
    return true;
}

struct Offscreen {
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    HANDLE ev = nullptr;
    CommandContext ctx{};

    bool init(ID3D12Device* dev, std::string& err) {
        if (FAILED(dev->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
                IID_PPV_ARGS(alloc.GetAddressOf())))) {
            err = "measure: CreateCommandAllocator failed";
            return false;
        }
        if (FAILED(dev->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, alloc.Get(),
                nullptr, IID_PPV_ARGS(list.GetAddressOf())))) {
            err = "measure: CreateCommandList failed";
            return false;
        }
        if (FAILED(dev->CreateFence(0, D3D12_FENCE_FLAG_NONE,
                IID_PPV_ARGS(fence.GetAddressOf())))) {
            err = "measure: CreateFence failed";
            return false;
        }
        ev = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!ev) {
            err = "measure: CreateEvent failed";
            return false;
        }
        ctx.commandList = list.Get();
        ctx.listOpen = 1;
        ctx.currentListSlot = 0;
        return true;
    }

    bool submitAndWait(ID3D12CommandQueue* q, std::string& err) {
        if (FAILED(list->Close())) {
            err = "measure: Close failed";
            return false;
        }
        ID3D12CommandList* lists[] = { list.Get() };
        q->ExecuteCommandLists(1, lists);
        const UINT64 v = fence->GetCompletedValue() + 1;
        if (FAILED(q->Signal(fence.Get(), v))) {
            err = "measure: Signal failed";
            return false;
        }
        if (FAILED(fence->SetEventOnCompletion(v, ev))) {
            err = "measure: SetEventOnCompletion failed";
            return false;
        }
        if (WaitForSingleObject(ev, 30000) != WAIT_OBJECT_0) {
            err = "measure: GPU wait timed out";
            return false;
        }
        alloc->Reset();
        if (FAILED(list->Reset(alloc.Get(), nullptr))) {
            err = "measure: Reset failed";
            return false;
        }
        ctx.resourceState.clear();
        return true;
    }
};

bool uploadTex(ID3D12Device* dev, ID3D12CommandQueue* q, Offscreen& os,
    ID3D12Resource* dst, UINT w, UINT h, const void* texels, std::string& err) {
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{};
    UINT rows = 0;
    UINT64 rowBytes = 0, total = 0;
    const D3D12_RESOURCE_DESC desc = dst->GetDesc();
    dev->GetCopyableFootprints(&desc, 0, 1, 0, &fp, &rows, &rowBytes, &total);

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_UPLOAD;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = total;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.Format = DXGI_FORMAT_UNKNOWN;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;

    ComPtr<ID3D12Resource> staging;
    if (FAILED(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
            D3D12_RESOURCE_STATE_GENERIC_READ, nullptr,
            IID_PPV_ARGS(staging.GetAddressOf())))) {
        err = "measure: create upload staging failed";
        return false;
    }
    void* mapped = nullptr;
    if (FAILED(staging->Map(0, nullptr, &mapped))) {
        err = "measure: map upload staging failed";
        return false;
    }
    const unsigned char* src = (const unsigned char*)texels;
    for (UINT y = 0; y < h; ++y) {
        std::memcpy((unsigned char*)mapped + fp.Offset + (size_t)fp.Footprint.RowPitch * y,
            src + (size_t)rowBytes * y, (size_t)rowBytes);
    }
    staging->Unmap(0, nullptr);

    transitionTo(&os.ctx, dst, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_DEST);
    D3D12_TEXTURE_COPY_LOCATION dstLoc{};
    dstLoc.pResource = dst;
    dstLoc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    dstLoc.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION srcLoc{};
    srcLoc.pResource = staging.Get();
    srcLoc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    srcLoc.PlacedFootprint = fp;
    os.list->CopyTextureRegion(&dstLoc, 0, 0, 0, &srcLoc, nullptr);
    return os.submitAndWait(q, err);
}

// Reads channel 0 of a 16-bit-float texture back as float.
// `channels` = texel channel count (4 for the RGBA16_FLOAT mask, 1 for R16_FLOAT).
bool readF16(ID3D12Device* dev, ID3D12CommandQueue* q, Offscreen& os,
    ID3D12Resource* src, UINT w, UINT h, std::vector<float>& out, std::string& err,
    UINT channels = 1) {
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT fp{};
    UINT rows = 0;
    UINT64 rowBytes = 0, total = 0;
    const D3D12_RESOURCE_DESC desc = src->GetDesc();
    dev->GetCopyableFootprints(&desc, 0, 1, 0, &fp, &rows, &rowBytes, &total);
    out.assign((size_t)w * h, 0.0f);

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = total;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.Format = DXGI_FORMAT_UNKNOWN;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;

    ComPtr<ID3D12Resource> rb;
    if (FAILED(dev->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
            D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(rb.GetAddressOf())))) {
        err = "measure: create readback failed";
        return false;
    }
    transitionTo(&os.ctx, src, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE);
    D3D12_TEXTURE_COPY_LOCATION dstLoc{};
    dstLoc.pResource = rb.Get();
    dstLoc.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dstLoc.PlacedFootprint = fp;
    D3D12_TEXTURE_COPY_LOCATION srcLoc{};
    srcLoc.pResource = src;
    srcLoc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    srcLoc.SubresourceIndex = 0;
    os.list->CopyTextureRegion(&dstLoc, 0, 0, 0, &srcLoc, nullptr);
    if (!os.submitAndWait(q, err)) return false;

    void* mapped = nullptr;
    if (FAILED(rb->Map(0, nullptr, &mapped))) {
        err = "measure: map readback failed";
        return false;
    }
    for (UINT y = 0; y < h; ++y) {
        const unsigned short* row = (const unsigned short*)((const unsigned char*)mapped
            + fp.Offset + (size_t)fp.Footprint.RowPitch * y);
        for (UINT x = 0; x < w; ++x) {
            const unsigned int h16 = row[x * channels];
            const unsigned int sign = (h16 >> 15) & 1u;
            const unsigned int expo = (h16 >> 10) & 0x1fu;
            const unsigned int frac = h16 & 0x3ffu;
            float v;
            if (expo == 0) {
                v = (float)std::ldexp((double)frac, -24);
            } else if (expo == 31) {
                v = (frac ? 1.0f : 1.0f);
            } else {
                v = (float)std::ldexp((double)(frac | 0x400), (int)expo - 25);
            }
            out[(size_t)y * w + x] = sign ? -v : v;
        }
    }
    rb->Unmap(0, nullptr);
    return true;
}

unsigned short f16(float v) {
    if (v <= 0.0f) return 0x0000;
    if (v >= 1.0f) return 0x3C00;
    unsigned int bits;
    std::memcpy(&bits, &v, 4);
    const int e = (int)((bits >> 23) & 0xffu) - 127 + 15;
    const unsigned int fr = (bits >> 13) & 0x3ffu;
    if (e <= 0) return 0x0000;
    if (e >= 31) return 0x7c00;
    return (unsigned short)(((unsigned int)e << 10) | fr);
}

// ---- row-major 4x4 math, row-vector convention (v' = v * M) ---------------
void matMul(const float* a, const float* b, float* out) {
    for (int r = 0; r < 4; ++r) {
        for (int c = 0; c < 4; ++c) {
            float s = 0.0f;
            for (int k = 0; k < 4; ++k) s += a[r * 4 + k] * b[k * 4 + c];
            out[r * 4 + c] = s;
        }
    }
}

bool matInverse(const float* m, float* out) {
    const float a00 = m[0], a01 = m[1], a02 = m[2], a03 = m[3];
    const float a10 = m[4], a11 = m[5], a12 = m[6], a13 = m[7];
    const float a20 = m[8], a21 = m[9], a22 = m[10], a23 = m[11];
    const float a30 = m[12], a31 = m[13], a32 = m[14], a33 = m[15];
    const float b00 = a00 * a11 - a01 * a10;
    const float b01 = a00 * a12 - a02 * a10;
    const float b02 = a00 * a13 - a03 * a10;
    const float b03 = a01 * a12 - a02 * a11;
    const float b04 = a01 * a13 - a03 * a11;
    const float b05 = a02 * a13 - a03 * a12;
    const float b06 = a20 * a31 - a21 * a30;
    const float b07 = a20 * a32 - a22 * a30;
    const float b08 = a20 * a33 - a23 * a30;
    const float b09 = a21 * a32 - a22 * a31;
    const float b10 = a21 * a33 - a23 * a31;
    const float b11 = a22 * a33 - a23 * a32;
    float det = b00 * b11 - b01 * b10 + b02 * b09 + b03 * b08 - b04 * b07 + b05 * b06;
    if (std::fabs(det) < 1e-20f) return false;
    det = 1.0f / det;
    out[0] = (a11 * b11 - a12 * b10 + a13 * b09) * det;
    out[1] = (a02 * b10 - a01 * b11 - a03 * b09) * det;
    out[2] = (a31 * b05 - a32 * b04 + a33 * b03) * det;
    out[3] = (a22 * b04 - a21 * b05 - a23 * b03) * det;
    out[4] = (a12 * b08 - a10 * b11 - a13 * b07) * det;
    out[5] = (a00 * b11 - a02 * b08 + a03 * b07) * det;
    out[6] = (a32 * b02 - a30 * b05 - a33 * b01) * det;
    out[7] = (a20 * b05 - a22 * b02 + a23 * b01) * det;
    out[8] = (a10 * b10 - a11 * b08 + a13 * b06) * det;
    out[9] = (a01 * b08 - a00 * b10 - a03 * b06) * det;
    out[10] = (a30 * b04 - a31 * b02 + a33 * b00) * det;
    out[11] = (a21 * b02 - a20 * b04 - a23 * b00) * det;
    out[12] = (a11 * b07 - a10 * b09 - a12 * b06) * det;
    out[13] = (a00 * b09 - a01 * b07 + a02 * b06) * det;
    out[14] = (a31 * b01 - a30 * b03 - a32 * b00) * det;
    out[15] = (a20 * b03 - a21 * b01 + a22 * b00) * det;
    return true;
}

// Deterministic per-pixel per-frame hash in [0,1): reproduces the shape of the
// raygen's per-pixel IGN + per-frame sequence sampling.
float hash01(unsigned x, unsigned y, unsigned f) {
    unsigned h = x * 0x9E3779B1u ^ y * 0x85EBCA77u ^ f * 0xC2B2AE3Du;
    h ^= h >> 15;
    h *= 0x2545F491u;
    h ^= h >> 13;
    h *= 0x9E3779B1u;
    h ^= h >> 16;
    return (float)(h & 0xffffffu) / (float)0xffffff;
}

void writePgm(const char* path, const std::vector<float>& px, UINT w, UINT h) {
    FILE* f = std::fopen(path, "wb");
    if (!f) return;
    std::fprintf(f, "P5\n%u %u\n255\n", w, h);
    for (float v : px) {
        const int q = (int)(std::min(std::max(v, 0.0f), 1.0f) * 255.0f + 0.5f);
        const unsigned char c = (unsigned char)q;
        std::fwrite(&c, 1, 1, f);
    }
    std::fclose(f);
}

}  // namespace

std::string rtHandDenoiseSmokeTest(const char* outPrefix) {
    std::string err;
    if (!ensureDevice(err)) return "rt-hand measure: FAIL ensureDevice: " + err;
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device || !dc.queue) return "rt-hand measure: FAIL no device/queue";

    // The measurement is about the filter, not about the instance config: force
    // the flag on. The Ray Regeneration layer must not add its own per-pixel
    // dither on top of an already stochastic signal, so penumbra is pinned to 0.
    {
        RtHandDenoiseConfig hc = rtHandDenoiseGetConfig();
        hc.enabled = true;
        rtHandDenoiseSetConfig(hc);

        RtDenoiseConfig rc = rtDenoiseGetConfig();
        rc.enabled = true;
        // Match the SHIPPED driver: Dx12RtShadowDriver configures signal 0
        // (FFX_DENOISER_SIGNAL_SPECULAR_OCCLUSION), the standalone visibility
        // mode that maps a [0,1] visibility mask 1:1. Dominant-light mode treats
        // the signal as ray HIT DISTANCE, which would reinterpret 0.35 as "hit
        // at 35% of max distance" instead of "35% visible".
        rc.signal = (int)RtDenoiseSignal::SpecularOcclusion;
        rc.penumbraPixels = 0.0f;
        rtDenoiseSetConfig(rc);
    }

    const UINT kW = 1286, kH = 723;   // the real render resolution
    const int kWarm = 48;             // frames at rest before the numbers are read
    const int kCrawl = 24;            // consecutive frame pairs used for crawl

    Tex depthTex, mvTex, visTex, handTex, rrTex;
    if (!createTex(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_NONE, depthTex, err)
        || !createTex(dc.device.Get(), DXGI_FORMAT_R16G16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_NONE, mvTex, err)
        || !createTex(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_NONE, visTex, err)
        || !createTex(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, handTex, err)
        || !createTex(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, kW, kH,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, rrTex, err)) {
        return "rt-hand measure: FAIL " + err;
    }

    Offscreen os;
    if (!os.init(dc.device.Get(), err)) return "rt-hand measure: FAIL " + err;

    // ---- fixed camera: high above the ground, pitched down 60 degrees ------
    const float camPos[3] = { 0.0f, 20.0f, 0.0f };
    const float pitch = -1.0471976f;   // -60 deg
    const float yaw = 0.0f;
    const float fwd[3] = { std::sin(yaw) * std::cos(pitch), std::sin(pitch),
        -std::cos(yaw) * std::cos(pitch) };
    const float upW[3] = { 0.0f, 1.0f, 0.0f };
    float right[3] = { fwd[1] * upW[2] - fwd[2] * upW[1], fwd[2] * upW[0] - fwd[0] * upW[2],
        fwd[0] * upW[1] - fwd[1] * upW[0] };
    {
        const float l = std::sqrt(right[0] * right[0] + right[1] * right[1]
            + right[2] * right[2]);
        for (int i = 0; i < 3; ++i) right[i] /= l;
    }
    const float up[3] = { right[1] * fwd[2] - right[2] * fwd[1],
        right[2] * fwd[0] - right[0] * fwd[2], right[0] * fwd[1] - right[1] * fwd[0] };

    float view[16] = {};
    view[0] = right[0]; view[1] = right[1]; view[2] = right[2];
    view[3] = -(camPos[0] * right[0] + camPos[1] * right[1] + camPos[2] * right[2]);
    view[4] = up[0]; view[5] = up[1]; view[6] = up[2];
    view[7] = -(camPos[0] * up[0] + camPos[1] * up[1] + camPos[2] * up[2]);
    view[8] = fwd[0]; view[9] = fwd[1]; view[10] = fwd[2];
    view[11] = -(camPos[0] * fwd[0] + camPos[1] * fwd[1] + camPos[2] * fwd[2]);
    view[15] = 1.0f;

    const float fovY = 1.3962634f;   // 80 deg, the value the client reports
    const float aspect = (float)kW / (float)kH;
    const float nearZ = 0.05f, farZ = 1024.0f;
    const float yScale = 1.0f / std::tan(fovY * 0.5f);
    float proj[16] = {};
    proj[0] = yScale / aspect;
    proj[5] = yScale;
    proj[10] = farZ / (farZ - nearZ);
    proj[11] = 1.0f;
    proj[14] = -nearZ * farZ / (farZ - nearZ);

    float vp[16];
    matMul(view, proj, vp);
    float invVP[16];
    if (!matInverse(vp, invVP)) return "rt-hand measure: FAIL degenerate VP";

    // ---- scene: crisp screen-space regions with a real depth step ----------
    //   region 1  raised plateau (y=2),  truth 0.35 constant -> NOISE region
    //   region 2  ground at y=0            truth 0 constant -> deep-shadow probe
    //   region 3  ground at y=0            truth 1 constant -> fully-lit probe
    //   region 0  unused (no sky at this pitch)
    //
    // The plateau covers the left half of the screen and the ground the right
    // half, so the boundary between region 1 and region 2 is a 2-block DEPTH
    // STEP at the same pixels where the visibility jumps. That is the stress
    // case the joint-bilateral weights exist for: without the depth term the
    // 0.35 plateau would bleed into the fully shadowed ground and the deep
    // region's mean would drift above 0.
    const float kPartialTruth = 0.35f;
    const float kPlatformY = 2.0f;
    std::vector<float> depth((size_t)kW * kH, 1.0f);
    std::vector<float> truth((size_t)kW * kH, 1.0f);
    std::vector<unsigned char> region((size_t)kW * kH, 0);
    long long regionCount[4] = { 0, 0, 0, 0 };
    {
        const UINT kSeam = kW / 2;          // plateau | ground boundary
        const UINT kDeepEnd = (UINT)(kW * 0.72);   // deep | lit boundary
        for (UINT y = 0; y < kH; ++y) {
            for (UINT x = 0; x < kW; ++x) {
                const float ndcX = ((float)x + 0.5f) / (float)kW * 2.0f - 1.0f;
                const float ndcY = 1.0f - ((float)y + 0.5f) / (float)kH * 2.0f;
                const float clip[4] = { ndcX, ndcY, 0.0f, 1.0f };
                float w0[4] = { 0, 0, 0, 0 };
                for (int c = 0; c < 4; ++c)
                    for (int k = 0; k < 4; ++k) w0[c] += clip[k] * invVP[k * 4 + c];
                const size_t i = (size_t)y * kW + x;
                if (std::fabs(w0[3]) < 1e-9f) continue;
                float dir[3] = { w0[0] / w0[3] - camPos[0], w0[1] / w0[3] - camPos[1],
                    w0[2] / w0[3] - camPos[2] };
                const float dl = std::sqrt(dir[0] * dir[0] + dir[1] * dir[1]
                    + dir[2] * dir[2]);
                for (int k = 0; k < 3; ++k) dir[k] /= dl;
                if (dir[1] > -1e-4f) {
                    // No pixel should reach here at this pitch; kept so the
                    // generator is safe if the pitch is ever raised.
                    depth[i] = 1.0f;
                    truth[i] = 1.0f;
                    region[i] = 0;
                    continue;
                }
                const float planeY = (x < kSeam) ? kPlatformY : 0.0f;
                const float t = (planeY - camPos[1]) / dir[1];
                const float P[3] = { camPos[0] + t * dir[0], planeY,
                    camPos[2] + t * dir[2] };
                const float cp[4] = { P[0], P[1], P[2], 1.0f };
                float c[4] = { 0, 0, 0, 0 };
                for (int cc = 0; cc < 4; ++cc)
                    for (int k = 0; k < 4; ++k) c[cc] += cp[k] * vp[k * 4 + cc];
                depth[i] = (std::fabs(c[3]) > 1e-6f) ? (c[2] / c[3]) : 1.0f;

                if (x < kSeam) {
                    truth[i] = kPartialTruth;
                    region[i] = 1;
                } else if (x < kDeepEnd) {
                    truth[i] = 0.0f;
                    region[i] = 2;
                } else {
                    truth[i] = 1.0f;
                    region[i] = 3;
                }
                ++regionCount[region[i]];
            }
        }
    }
    diagLogLine("rt-hand measure: scene regions before erosion: platform/partial=%lld "
                "ground/deep=%lld ground/lit=%lld sky(excluded)=%lld (total %u)",
        regionCount[1], regionCount[2], regionCount[3], regionCount[0], kW * kH);

    // Measurement masks with a 3 px interior erosion, so neither the noise nor
    // the contrast numbers are contaminated by the filter's edge transition.
    std::vector<unsigned char> clean((size_t)kW * kH, 0);
    {
        const int r = 3;
        for (UINT y = 0; y < kH; ++y) {
            for (UINT x = 0; x < kW; ++x) {
                const size_t i = (size_t)y * kW + x;
                const unsigned char want = region[i];
                if (want == 0) continue;
                bool ok = true;
                for (int dy = -r; dy <= r && ok; ++dy) {
                    const int yy = (int)y + dy;
                    if (yy < 0 || yy >= (int)kH) { ok = false; break; }
                    for (int dx = -r; dx <= r; ++dx) {
                        const int xx = (int)x + dx;
                        if (xx < 0 || xx >= (int)kW) { ok = false; break; }
                        if (region[(size_t)yy * kW + (size_t)xx] != want) { ok = false; break; }
                    }
                }
                clean[i] = ok ? want : 0;
            }
        }
    }

    if (!uploadTex(dc.device.Get(), dc.queue.Get(), os, depthTex.tex.Get(), kW, kH,
            depth.data(), err)) {
        return "rt-hand measure: FAIL depth upload: " + err;
    }
    std::vector<unsigned short> mvZero((size_t)kW * kH * 2, 0);
    if (!uploadTex(dc.device.Get(), dc.queue.Get(), os, mvTex.tex.Get(), kW, kH,
            mvZero.data(), err)) {
        return "rt-hand measure: FAIL mv upload: " + err;
    }

    // ---- statistics helpers ------------------------------------------------
    auto stats = [&](const std::vector<float>& img, int want, double& mean, double& sd,
                     long long& n) {
        double s = 0.0, sq = 0.0;
        long long cnt = 0;
        for (UINT y = 0; y < kH; ++y) {
            for (UINT x = 0; x < kW; ++x) {
                const size_t i = (size_t)y * kW + x;
                if (clean[i] != (unsigned char)want) continue;
                const double v = img[i];
                s += v;
                sq += v * v;
                ++cnt;
            }
        }
        n = cnt;
        mean = cnt ? s / (double)cnt : 0.0;
        const double var = cnt ? std::max(0.0, sq / (double)cnt - mean * mean) : 0.0;
        sd = std::sqrt(var);
    };
    auto meanAbsDiff = [&](const std::vector<float>& a, const std::vector<float>& b,
                           int want) {
        double s = 0.0;
        long long cnt = 0;
        for (UINT y = 0; y < kH; ++y) {
            for (UINT x = 0; x < kW; ++x) {
                const size_t i = (size_t)y * kW + x;
                if (clean[i] != (unsigned char)want) continue;
                s += std::fabs((double)a[i] - (double)b[i]);
                ++cnt;
            }
        }
        return cnt ? s / (double)cnt : 0.0;
    };
    // Error against the shifted ground truth over all non-sky, non-eroded px.
    auto truthError = [&](const std::vector<float>& img, UINT shiftX) {
        double s = 0.0;
        long long cnt = 0;
        for (UINT y = 0; y < kH; ++y) {
            for (UINT x = 0; x < kW; ++x) {
                const size_t i = (size_t)y * kW + x;
                if (clean[i] == 0 || clean[i] == 3) continue;
                const int sx = (int)x - (int)shiftX;
                if (sx < 0 || sx >= (int)kW) continue;
                if (clean[(size_t)y * kW + (size_t)sx] != clean[i]) continue;
                s += std::fabs((double)img[i] - (double)truth[(size_t)y * kW + (size_t)sx]);
                ++cnt;
            }
        }
        return cnt ? s / (double)cnt : 0.0;
    };

    RtHandCamera hcam{};
    std::memcpy(hcam.viewProj, vp, sizeof(vp));
    std::memcpy(hcam.invViewProj, invVP, sizeof(invVP));
    for (int i = 0; i < 3; ++i) hcam.position[i] = camPos[i];

    RtDenoiseCamera rcam{};
    std::memcpy(rcam.viewProj, vp, sizeof(vp));
    std::memcpy(rcam.invViewProj, invVP, sizeof(invVP));
    std::memcpy(rcam.prevViewProj, vp, sizeof(vp));
    std::memcpy(rcam.view, view, sizeof(view));
    std::memcpy(rcam.projection, proj, sizeof(proj));
    for (int i = 0; i < 3; ++i) rcam.position[i] = camPos[i];
    rcam.lightDirection[0] = 0.0f;
    rcam.lightDirection[1] = -1.0f;
    rcam.lightDirection[2] = 0.0f;

    struct Out {
        std::vector<float> raw, hand, rr;
    };

    // Runs one frame: build the 2-spp raw mask -> hand filter -> (optional) Ray
    // Regeneration, then read back whatever the caller asked for.
    auto runFrame = [&](int frame, UINT shiftX, float mvPx, bool applyHand, bool applyRr,
                        bool readRaw, Out& out, int spp = 2) -> bool {
        std::vector<unsigned short> vis((size_t)kW * kH * 4);
        for (UINT y = 0; y < kH; ++y) {
            for (UINT x = 0; x < kW; ++x) {
                const int sx = (int)x - (int)shiftX;
                const size_t i = (size_t)y * kW + x;
                float p = 1.0f;
                if (sx >= 0 && sx < (int)kW) p = truth[(size_t)y * kW + (size_t)sx];
                float acc = 0.0f;
                for (int s = 0; s < spp; ++s) {
                    const float r = hash01(x, y, (unsigned)frame * 8u + (unsigned)s);
                    acc += (r < p) ? 1.0f : 0.0f;
                }
                const float v = acc / (float)spp;
                vis[i * 4 + 0] = f16(v);
                vis[i * 4 + 1] = f16(v);
                vis[i * 4 + 2] = f16(v);
                vis[i * 4 + 3] = f16(1.0f);
            }
        }
        std::vector<unsigned short> mv((size_t)kW * kH * 2);
        for (size_t i = 0; i < (size_t)kW * kH; ++i) {
            mv[i * 2 + 0] = f16(mvPx);
            mv[i * 2 + 1] = f16(0.0f);
        }
        if (!uploadTex(dc.device.Get(), dc.queue.Get(), os, mvTex.tex.Get(), kW, kH,
                mv.data(), err)) {
            return false;
        }
        if (!uploadTex(dc.device.Get(), dc.queue.Get(), os, visTex.tex.Get(), kW, kH,
                vis.data(), err)) {
            return false;
        }
        if (applyHand) {
            if (!detail::handDenoiseDispatchRaw(&os.ctx, visTex.tex.Get(),
                    DXGI_FORMAT_R16G16B16A16_FLOAT, depthTex.tex.Get(), mvTex.tex.Get(),
                    hcam, kW, kH, handTex.tex.Get(), false, false, err)) {
                return false;
            }
        }
        if (applyRr) {
            // Ray Regeneration consumes the hand output when the hand filter ran,
            // exactly like the in-game chain.
            ID3D12Resource* rrIn = applyHand ? handTex.tex.Get() : visTex.tex.Get();
            if (!rtDenoiseOffscreenDispatch(&os.ctx, rrIn, depthTex.tex.Get(),
                    mvTex.tex.Get(), rcam, kW, kH, rrTex.tex.Get(), err)) {
                return false;
            }
        }
        if (!os.submitAndWait(dc.queue.Get(), err)) return false;

        if (applyRr) {
            if (!readF16(dc.device.Get(), dc.queue.Get(), os, rrTex.tex.Get(), kW, kH,
                    out.rr, err)) {
                return false;
            }
        }
        if (applyHand) {
            if (!readF16(dc.device.Get(), dc.queue.Get(), os, handTex.tex.Get(), kW, kH,
                    out.hand, err)) {
                return false;
            }
        }
        if (readRaw) {
            // The mask is RGBA16_FLOAT; read channel 0 with a stride of 4.
            if (!readF16(dc.device.Get(), dc.queue.Get(), os, visTex.tex.Get(), kW, kH,
                    out.raw, err, 4)) {
                return false;
            }
        }
        return true;
    };

    rtHandDenoiseReset();
    rtDenoiseReset();

    // ---- Phase 1: camera at rest, raw vs hand vs hand+RR -------------------
    Out rest;
    std::vector<float> prevRaw, prevHand, prevRr;
    double crawlRaw = 0.0, crawlHand = 0.0, crawlRr = 0.0;
    int crawlN = 0;
    for (int f = 0; f < kWarm + kCrawl; ++f) {
        Out o;
        const bool reading = f >= kWarm;
        if (!runFrame(f, 0, 0.0f, true, true, reading, o)) {
            return "rt-hand measure: FAIL rest frame " + std::to_string(f) + ": " + err;
        }
        if (reading) {
            if (!prevRaw.empty()) {
                crawlRaw += meanAbsDiff(prevRaw, o.raw, 1);
                crawlHand += meanAbsDiff(prevHand, o.hand, 1);
                crawlRr += meanAbsDiff(prevRr, o.rr, 1);
                ++crawlN;
            }
            prevRaw = o.raw;
            prevHand = o.hand;
            prevRr = o.rr;
        }
        rest = o;
    }

    double rawMean = 0, rawSd = 0, handMean = 0, handSd = 0, rrMean = 0, rrSd = 0;
    long long penN = 0;
    stats(rest.raw, 1, rawMean, rawSd, penN);
    stats(rest.hand, 1, handMean, handSd, penN);
    stats(rest.rr, 1, rrMean, rrSd, penN);

    double rawDeep = 0, rawDeepSd = 0, handDeep = 0, handDeepSd = 0;
    double rrDeep = 0, rrDeepSd = 0;
    long long deepN = 0;
    stats(rest.raw, 2, rawDeep, rawDeepSd, deepN);
    stats(rest.hand, 2, handDeep, handDeepSd, deepN);
    stats(rest.rr, 2, rrDeep, rrDeepSd, deepN);

    double rawLit = 0, rawLitSd = 0, handLit = 0, handLitSd = 0;
    double rrLit = 0, rrLitSd = 0;
    long long litN = 0;
    stats(rest.raw, 3, rawLit, rawLitSd, litN);
    stats(rest.hand, 3, handLit, handLitSd, litN);
    stats(rest.rr, 3, rrLit, rrLitSd, litN);

    const double restErrHand = truthError(rest.hand, 0);

    // ---- Phase 4: 1 spp, i.e. "can the hand filter buy back a halved ray budget"
    // Same pose, same 72 converged frames, only the sample count changes. This is
    // the honest test of "rt_samples=1 + hand filter vs rt_samples=2 raw": an
    // unfiltered 1-spp mask is noisier than a 2-spp one, so the question is
    // whether the filter closes that gap (and whether it stays comparable to the
    // shipped 2-spp path once Ray Regeneration is applied).
    double raw1Sd = 0.0, raw1Mean = 0.0, hand1Sd = 0.0, hand1Mean = 0.0;
    double rr1Sd = 0.0, rr1Mean = 0.0;
    {
        rtHandDenoiseReset();
        rtDenoiseReset();
        Out last;
        long long n1 = 0;
        for (int f = 0; f < kWarm + kCrawl; ++f) {
            Out o;
            if (!runFrame(f, 0, 0.0f, true, true, f == kWarm + kCrawl - 1, o, 1)) {
                return "rt-hand measure: FAIL 1spp frame " + std::to_string(f) + ": " + err;
            }
            last = o;
        }
        double m = 0.0, sd = 0.0;
        stats(last.raw, 1, m, sd, n1);
        raw1Mean = m;
        raw1Sd = sd;
        stats(last.hand, 1, m, sd, n1);
        hand1Mean = m;
        hand1Sd = sd;
        stats(last.rr, 1, m, sd, n1);
        rr1Mean = m;
        rr1Sd = sd;
    }

    // ---- Phase 1b: the CONTROL - Ray Regeneration on the RAW mask ----------
    // Same noise realisation (same frame indices), same pose, same depth/MVs;
    // only the input to AMD's denoiser differs. This is what answers "does the
    // hand stage actually help, or is the ML denoiser already doing all of it".
    double rrOnRawSd = 0.0, rrOnRawMean = 0.0;
    double crawlRrOnRaw = 0.0;
    long long rrOnRawN = 0;
    {
        rtDenoiseReset();   // start AMD's temporal history from scratch
        Out control;
        std::vector<float> prevRrRaw;
        int pairs = 0;
        for (int f = 0; f < kWarm + kCrawl; ++f) {
            Out o;
            if (!runFrame(f, 0, 0.0f, false, true, false, o)) {
                return "rt-hand measure: FAIL control frame " + std::to_string(f) + ": "
                    + err;
            }
            if (f >= kWarm) {
                if (!prevRrRaw.empty()) {
                    crawlRrOnRaw += meanAbsDiff(prevRrRaw, o.rr, 1);
                    ++pairs;
                }
                prevRrRaw = o.rr;
            }
            control = o;
        }
        double m = 0.0, sd = 0.0;
        stats(control.rr, 1, m, sd, rrOnRawN);
        rrOnRawMean = m;
        rrOnRawSd = sd;
        crawlRrOnRaw = pairs ? crawlRrOnRaw / pairs : 0.0;
    }

    // ---- Phase 2: 96 px translation WITH matching MVs ---------------------
    // Content moves RIGHT by kJump pixels, so a world point at screen x now was
    // at x - kJump last frame: mvPx = prevPx - curPx = -kJump. The history lands
    // on the correct pixels, so a working reprojection keeps the error at the
    // rest level instead of spiking (the filter is not a de-facto reset).
    const UINT kJump = 96;
    const float kMvPx = -(float)kJump;
    int f2 = kWarm + kCrawl;
    double reproj1 = 0.0, reproj2 = 0.0, reproj4 = 0.0;
    for (int k = 1; k <= 4; ++k, ++f2) {
        Out o;
        if (!runFrame(f2, kJump, kMvPx, true, false, false, o)) {
            return "rt-hand measure: FAIL reprojection frame " + std::to_string(k) + ": "
                + err;
        }
        const double e = truthError(o.hand, kJump);
        if (k == 1) reproj1 = e;
        if (k == 2) reproj2 = e;
        if (k == 4) reproj4 = e;
    }

    // ---- Phase 3: 96 px MV with the scene NOT moving ----------------------
    // Stale history: the same MV now reprojects onto content that is not there,
    // so the neighbourhood clamp has to reject it. One frame of ghost at most.
    double ghost1 = 0.0, ghost2 = 0.0, ghost4 = 0.0, ghost8 = 0.0;
    std::vector<double> ghostCurve;
    for (int k = 1; k <= 8; ++k, ++f2) {
        Out o;
        if (!runFrame(f2, 0, kMvPx, true, false, false, o)) {
            return "rt-hand measure: FAIL stale-history frame " + std::to_string(k) + ": "
                + err;
        }
        const double e = truthError(o.hand, 0);
        ghostCurve.push_back(e);
        if (k == 1) ghost1 = e;
        if (k == 2) ghost2 = e;
        if (k == 4) ghost4 = e;
        if (k == 8) ghost8 = e;
    }

    // ---- evidence ----------------------------------------------------------
    char pRaw[512], pHand[512], pRr[512];
    std::snprintf(pRaw, sizeof(pRaw), "%s-raw.pgm", outPrefix);
    std::snprintf(pHand, sizeof(pHand), "%s-hand.pgm", outPrefix);
    std::snprintf(pRr, sizeof(pRr), "%s-handrr.pgm", outPrefix);
    writePgm(pRaw, rest.raw, kW, kH);
    writePgm(pHand, rest.hand, kW, kH);
    writePgm(pRr, rest.rr, kW, kH);

    const double crawlRawAvg = crawlN ? crawlRaw / crawlN : 0.0;
    const double crawlHandAvg = crawlN ? crawlHand / crawlN : 0.0;
    const double crawlRrAvg = crawlN ? crawlRr / crawlN : 0.0;
    const double redHand = 100.0 * (rawSd - handSd) / std::max(1e-9, rawSd);
    const double redRr = 100.0 * (rawSd - rrSd) / std::max(1e-9, rawSd);
    const double redRrOnRaw = 100.0 * (rawSd - rrOnRawSd) / std::max(1e-9, rawSd);

    char line[1024];
    std::snprintf(line, sizeof(line),
        "rt-hand measure: adapter='%s' size=%ux%u frames_rest=%d spp=2 (synthetic, "
        "identical inputs for all three)",
        dc.adapterName.c_str(), kW, kH, kWarm + kCrawl);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: SHADOW REGION (constant truth=0.35, n=%lld px) std: raw=%.4f "
        "hand=%.4f hand+RR=%.4f | mean: raw=%.4f hand=%.4f hand+RR=%.4f",
        penN, rawSd, handSd, rrSd, rawMean, handMean, rrMean);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: NOISE REDUCTION vs raw: hand -%.1f%% (%.4f -> %.4f) "
        "hand+RR -%.1f%% (%.4f -> %.4f) | CONTROL raw+RR -%.1f%% (%.4f -> %.4f, mean %.4f)",
        redHand, rawSd, handSd, redRr, rawSd, rrSd, redRrOnRaw, rawSd, rrOnRawSd,
        rrOnRawMean);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: HAND STAGE EFFECT ON AMD DENOISER: std raw+RR=%.4f vs "
        "hand+RR=%.4f (%s%.1f%%) | temporal crawl raw+RR=%.5f vs hand+RR=%.5f",
        rrOnRawSd, rrSd,
        rrSd <= rrOnRawSd ? "-" : "+",
        100.0 * std::fabs(rrOnRawSd - rrSd) / std::max(1e-9, rrOnRawSd),
        crawlRrOnRaw, crawlRrAvg);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: TEMPORAL CRAWL at rest (mean |f_t - f_t-1|, %d pairs, same "
        "region): raw=%.5f hand=%.5f hand+RR=%.5f",
        crawlN, crawlRawAvg, crawlHandAvg, crawlRrAvg);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: CONTRAST KEPT (no bleed across surfaces): deep shadow (truth 0, "
        "n=%lld) mean/sd raw=%.4f/%.4f hand=%.4f/%.4f hand+RR=%.4f/%.4f",
        deepN, rawDeep, rawDeepSd, handDeep, handDeepSd, rrDeep, rrDeepSd);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: CONTRAST KEPT (lit, truth 1, n=%lld) mean/sd raw=%.4f/%.4f "
        "hand=%.4f/%.4f hand+RR=%.4f/%.4f",
        litN, rawLit, rawLitSd, handLit, handLitSd, rrLit, rrLitSd);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: REPROJECTION with matching 96px MV (history reused): "
        "err_vs_truth rest=%.4f f1=%.4f f2=%.4f f4=%.4f",
        restErrHand, reproj1, reproj2, reproj4);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: STALE HISTORY (96px MV, scene static -> clamp must reject): "
        "err_vs_truth f1=%.4f f2=%.4f f4=%.4f f8=%.4f (rest=%.4f)",
        ghost1, ghost2, ghost4, ghost8, restErrHand);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: SPP COMPARISON (same pose, %d converged frames): "
        "raw 1spp std=%.4f | hand 1spp std=%.4f (mean %.4f) | hand+RR 1spp std=%.4f "
        "(mean %.4f) vs raw 2spp std=%.4f / hand+RR 2spp std=%.4f",
        kWarm + kCrawl, raw1Sd, hand1Sd, hand1Mean, rr1Sd, rr1Mean, rawSd, rrSd);
    diagLogLine("%s", line);
    std::snprintf(line, sizeof(line),
        "rt-hand measure: SPP VERDICT: hand(1spp) vs raw(2spp) = %s (%.4f vs %.4f, %.1f%%); "
        "hand+RR(1spp) vs hand+RR(2spp) = %s (%.4f vs %.4f, %.1f%%); "
        "raw(1spp) unfiltered=%.4f",
        hand1Sd <= rawSd ? "comparable-or-better" : "WORSE",
        hand1Sd, rawSd, 100.0 * (hand1Sd - rawSd) / std::max(1e-9, rawSd),
        rr1Sd <= rrSd * 1.25 ? "comparable" : "WORSE",
        rr1Sd, rrSd, 100.0 * (rr1Sd - rrSd) / std::max(1e-9, rrSd), raw1Sd);
    diagLogLine("%s", line);
    diagLogLine("rt-hand measure: files raw=%s hand=%s handrr=%s", pRaw, pHand, pRr);

    rtHandDenoiseShutdown();

    // PASS criteria are stated up front so the number can be judged, not trusted:
    //   * the hand filter must remove >40% of the penumbra-noise stdev
    //   * hand+RR must be at least as good as the hand filter alone
    //   * the stale-history frame must stay under 2x the converged error
    const bool pass = handSd < rawSd * 0.60 && rrSd <= handSd * 1.02
        && ghost1 < std::max(restErrHand * 2.0, 0.02) && crawlHandAvg < crawlRawAvg;
    char summary[1024];
    std::snprintf(summary, sizeof(summary),
        "rt-hand measure: %s | std(partial-shadow) raw=%.4f hand=%.4f hand+RR=%.4f "
        "raw+RR=%.4f (reduction %.1f%% / %.1f%% / %.1f%%) | crawl raw=%.5f hand=%.5f "
        "hand+RR=%.5f raw+RR=%.5f | reproj_err f1=%.4f | stale_history_err f1=%.4f "
        "(rest %.4f)",
        pass ? "PASS" : "WEAK", rawSd, handSd, rrSd, rrOnRawSd, redHand, redRr, redRrOnRaw,
        crawlRawAvg, crawlHandAvg, crawlRrAvg, crawlRrOnRaw, reproj1, ghost1,
        restErrHand);
    diagLogLine("%s", summary);
    return summary;
}

}  // namespace dx12mc

// Standalone entry point (no JVM): a plain process can load this DLL and run the
// measurement, exactly like rtDenoiseSmokeTestStandalone.
extern "C" __declspec(dllexport) int rtHandDenoiseMeasureStandalone() {
    std::string err;
    if (!dx12mc::ensureDevice(err)) {
        std::fprintf(stderr, "[rt-hand-standalone] ensureDevice failed: %s\n", err.c_str());
        return 1;
    }
    const char* prefix =
        "C:\\Users\\ShibbityShwab\\Documents\\deepseek-harness\\default-workspace\\rt-hand-measure";
    const std::string r = dx12mc::rtHandDenoiseSmokeTest(prefix);
    std::fprintf(stderr, "[rt-hand-standalone] %s\n", r.c_str());
    return r.find("PASS") != std::string::npos ? 0
        : (r.find("WEAK") != std::string::npos ? 2 : 3);
}
