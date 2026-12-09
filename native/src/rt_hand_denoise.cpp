// rt_hand_denoise.cpp - classical spatiotemporal denoiser for the RT sun
// shadow visibility signal. See rt_hand_denoise.h for the contract.
//
// Pipeline (two compute dispatches, both at render resolution):
//
//   [spatial]   raw visibility (RGBA16F .r) + raw depth (R32F)
//                 -> cross-bilateral filter weighted by depth difference and
//                    the depth-derived surface normal
//                 -> spatial[slot]  (R16F)
//
//   [temporal]  spatial[slot] + raw MV (R16G16F, render-res pixels)
//                 + history (R16F, ping-pong)
//                 -> neighbourhood-clamped TAA accumulation
//                 -> outHand (R16F, caller owned) + history[next] (R16F)
//
// The two dispatches share one root signature but use two separate descriptor
// tables per command-list slot: D3D12 resolves descriptors at EXECUTION time,
// so reusing one table for pass B would clobber pass A's bindings before the
// GPU ever runs pass A.

#include "rt_hand_denoise.h"

#include <windows.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <mutex>
#include <string>
#include <vector>

#include <d3dcompiler.h>
#include <wrl/client.h>

#include "dx12_diag_log.h"
#include "dx12_device.h"
#include "ngx_dlss_render.h"
#include "rt_gbuffer.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

// Ring size for the per-command-list-slot intermediate. Same convention (and
// same reason) as the Ray Regeneration guide textures.
constexpr int kSlots = 3;

// Descriptors per table: 5 SRV (t0..t4) then 2 UAV (u0,u1).
constexpr UINT kTableSize = 7;
constexpr UINT kSrvInTable = 0;
constexpr UINT kUavInTable = 5;
// Two tables per slot (pass A, pass B).
constexpr UINT kTables = (UINT)kSlots * 2;

std::mutex gMtx;
RtHandDenoiseConfig gCfg;
bool gEnvApplied = false;

// ---- diagnostics -----------------------------------------------------------
long long gFrames = 0;        // successful dispatches
long long gFailures = 0;      // failed dispatches
long long gResets = 0;        // history drops (all causes)
long long gResetsViaMotion = 0;
long long gSkippedNoCapture = 0;
bool gLoggedFirst = false;
bool gLoggedFailure = false;
float gLastRelax = 1.0f;
float gLastMotionPx = 0.0f;
int gLastRadius = 1;
float gLastHistMax = 0.0f;
std::string gStatus = "rt-hand: idle (rt_hand_denoise=0)";

// ---- GPU objects -----------------------------------------------------------
ComPtr<ID3D12RootSignature> gRootSig;
ComPtr<ID3D12PipelineState> gPsoSpatial;
ComPtr<ID3D12PipelineState> gPsoTemporal;
ComPtr<ID3D12DescriptorHeap> gHeap;
UINT gHeapInc = 0;

struct Tex {
    ComPtr<ID3D12Resource> tex;
    UINT w = 0, h = 0;
    DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
};

Tex gSpatial[kSlots];   // per-slot intermediate (pass A -> pass B)
Tex gHistory[2];        // frame ping-pong, survives across frames
int gParity = 0;        // which history texture the next frame reads
UINT gTexW = 0, gTexH = 0;

bool gNeedsReset = true;   // first frame / resize / manual reset

// ---------------------------------------------------------------------------
// Config / env
// ---------------------------------------------------------------------------

void applyEnvOverridesOnce() {
    if (gEnvApplied) return;
    gEnvApplied = true;
    char buf[64] = {};
    // The env overrides exist so a build can be A/B tested without touching the
    // instance config; they win over the Java-side push.
    if (GetEnvironmentVariableA("DX12_RT_HAND_DENOISE", buf, 64) > 0) {
        gCfg.enabled = !(buf[0] == '0');
        diagLogLine("rt-hand: DX12_RT_HAND_DENOISE=%s -> enabled=%d (env override)",
            buf, gCfg.enabled ? 1 : 0);
    }
    if (GetEnvironmentVariableA("DX12_RT_HAND_STRENGTH", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v >= 0.0f) {
            gCfg.strength = std::min(1.0f, v);
            diagLogLine("rt-hand: DX12_RT_HAND_STRENGTH=%.3f (env override)",
                (double)gCfg.strength);
        }
    }
}

// Radius / history weight derived from `strength` (documented in the header).
int radiusForStrength(float s) {
    return (s >= 0.70f) ? 2 : 1;
}
float historyMaxForStrength(float s) {
    const float v = 0.50f + 0.45f * std::min(std::max(s, 0.0f), 1.0f);
    return std::min(std::max(v, 0.0f), 0.95f);
}

std::string hrText(HRESULT hr) {
    char b[32];
    std::snprintf(b, sizeof(b), "0x%08x", (unsigned)hr);
    return b;
}

void noteFailure(const char* what, const std::string& detail) {
    const long long n = ++gFailures;
    if (n == 1 || (n % 600) == 0) {
        diagLogLine("rt-hand FAILED #%lld: %s: %s", n, what, detail.c_str());
    }
    std::lock_guard<std::mutex> lk(gMtx);
    gStatus = std::string("rt-hand: ") + what + " failed: " + detail;
}

// ---------------------------------------------------------------------------
// Shaders
//
// Both passes share this cbuffer / binding layout:
//   b0                      : 48 root 32-bit constants
//   table [t0..t3 | u0,u1]  : 4 SRV then 2 UAV
// Which resource sits in t0 depends on the pass; unused registers are stripped
// by the compiler and simply keep a harmless stand-in descriptor.
// ---------------------------------------------------------------------------

const char* kCbuffer = R"(
cbuffer Params : register(b0)
{
    row_major float4x4 gInvVP;      // clip -> world (current)
    row_major float4x4 gCurVP;      // world -> clip (current)
    float4 gCameraPos;              // xyz = world camera position, w = 1
    float4 gSize;                   // x=W y=H z=1/W w=1/H
    float4 gFilter;                 // x=radiusPx y=depthSigma z=normalPower
                                    // w=1 -> read the shared G-buffer normal (P1)
    float4 gTemporal;               // x=historyMax y=clampScale z=reset w=-
};

// t1 is the raw depth in BOTH passes (shared prelude so the helpers below can
// live here). Unused in a pass -> stripped by the compiler.
Texture2D<float> tDepth : register(t1);

// P1: the shared G-buffer normal (octahedral RG, roughness B, material A) from
// rt_gbuffer. When present this is the SAME normal the Ray Regeneration stage
// sees, so the two denoisers can no longer disagree about where an edge is.
Texture2D<float4> tGbNormal : register(t4);

float3 NormalFromOctahedronUv(float2 e)
{
    e = e * 2.0 - 1.0;
    float3 N = float3(e.x, e.y, 1.0 - abs(e.x) - abs(e.y));
    float t = saturate(-N.z);
    N.x += (N.x >= 0.0) ? -t : t;
    N.y += (N.y >= 0.0) ? -t : t;
    return normalize(N);
}

float3 WorldFromPixel(int2 px, float depthValue)
{
    float2 uv = (float2(px) + 0.5) * gSize.zw;
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depthValue, 1.0);
    float4 w = mul(clip, gInvVP);
    if (abs(w.w) < 1e-7) return float3(0.0, 0.0, 0.0);
    return w.xyz / w.w;
}

// Surface normal for the bilateral weight. With the G-buffer available this is
// the shared guide (identical to what FSR Ray Regeneration is handed); without
// it we fall back to the depth-derived estimate this stage used to own.
float3 NormalAt(int2 px, int2 maxPx)
{
    if (gFilter.w > 0.5)
    {
        return NormalFromOctahedronUv(tGbNormal.Load(int3(px, 0)).rg);
    }
    int2 zero2 = int2(0, 0);
    int2 pxR = clamp(px + int2(1, 0), zero2, maxPx);
    int2 pxL = clamp(px - int2(1, 0), zero2, maxPx);
    int2 pxU = clamp(px + int2(0, 1), zero2, maxPx);
    int2 pxD = clamp(px - int2(0, 1), zero2, maxPx);
    float3 Pr = WorldFromPixel(pxR, tDepth.Load(int3(pxR, 0)));
    float3 Pl = WorldFromPixel(pxL, tDepth.Load(int3(pxL, 0)));
    float3 Pu = WorldFromPixel(pxU, tDepth.Load(int3(pxU, 0)));
    float3 Pd = WorldFromPixel(pxD, tDepth.Load(int3(pxD, 0)));
    float3 n = cross(Pu - Pd, Pr - Pl);
    float len = length(n);
    if (len < 1e-12) return float3(0.0, 1.0, 0.0);
    n /= len;
    float3 P = WorldFromPixel(px, tDepth.Load(int3(px, 0)));
    if (dot(n, gCameraPos.xyz - P) < 0.0) n = -n;
    return n;
}
)";

// ---- pass A: cross-bilateral spatial filter --------------------------------
const char* kSpatialShader = R"(
Texture2D<float4> tVisibility : register(t0);
RWTexture2D<float> uSpatial   : register(u0);

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint w = (uint)gSize.x;
    uint h = (uint)gSize.y;
    if (tid.x >= w || tid.y >= h) return;
    int2 px = int2((int)tid.x, (int)tid.y);
    int2 maxPx = int2((int)w - 1, (int)h - 1);

    float dC = tDepth.Load(int3(px, 0));
    float3 Pc = WorldFromPixel(px, dC);
    float4 curClip = mul(float4(Pc, 1.0), gCurVP);
    float zC = max(abs(curClip.w), 1e-3);
    float3 Nc = NormalAt(px, maxPx);
    float vC = saturate(tVisibility.Load(int3(px, 0)).r);

    float sigmaZ = max(gFilter.y, 1e-4);   // relative depth tolerance
    float normalPow = max(gFilter.z, 1.0);
    int R = (int)clamp(gFilter.x, 1.0, 2.0);

    float sumW = 1.0;
    float sumV = vC;
    [loop] for (int dy = -R; dy <= R; ++dy)
    {
        [loop] for (int dx = -R; dx <= R; ++dx)
        {
            if (dx == 0 && dy == 0) continue;
            int2 q = px + int2(dx, dy);
            if (q.x < 0 || q.y < 0 || q.x > maxPx.x || q.y > maxPx.y) continue;

            float dQ = tDepth.Load(int3(q, 0));
            float3 Pq = WorldFromPixel(q, dQ);
            float4 qClip = mul(float4(Pq, 1.0), gCurVP);
            float zQ = max(abs(qClip.w), 1e-3);

            // 1) depth weight: a relative tolerance, so far surfaces are not
            //    rejected just because 1 cm at 100 blocks is "bigger" than 1 cm
            //    at 1 block.
            float dz = abs(zQ - zC) / (sigmaZ * zC);
            float wD = exp(-dz * dz);

            // 2) normal weight: this is what keeps two surfaces that touch in
            //    screen space (floor / wall) from bleeding into each other even
            //    when their depth is similar.
            float3 Nq = NormalAt(q, maxPx);
            float wN = pow(saturate(dot(Nq, Nc)), normalPow);

            // 3) spatial falloff: 4-neighbours keep full weight, diagonals 0.5,
            //    the 5x5 ring a bit less.
            int rad = max(abs(dx), abs(dy));
            float wS = (rad == 1) ? ((dx == 0 || dy == 0) ? 1.0 : 0.60) : 0.35;

            // NOTE: no signal-space term on purpose. A visibility edge that lies
            // on ONE surface is exactly the penumbra we want to average.
            float wgt = wS * wD * wN;
            if (!(wgt >= 0.0)) wgt = 0.0;   // NaN guard: never poison the sum
            sumW += wgt;
            sumV += wgt * saturate(tVisibility.Load(int3(q, 0)).r);
        }
    }
    uSpatial[px] = sumV / max(sumW, 1e-6);
}
)";

// ---- pass B: motion-vector reprojection + neighbourhood clamp -------------
const char* kTemporalShader = R"(
Texture2D<float>  tSpatialCur : register(t0);
Texture2D<float2> tMotion     : register(t2);
Texture2D<float>  tHistory    : register(t3);
RWTexture2D<float> uOut       : register(u0);
RWTexture2D<float> uHistoryNext : register(u1);

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint w = (uint)gSize.x;
    uint h = (uint)gSize.y;
    if (tid.x >= w || tid.y >= h) return;
    int2 px = int2((int)tid.x, (int)tid.y);
    int2 maxPx = int2((int)w - 1, (int)h - 1);

    float cur = saturate(tSpatialCur.Load(int3(px, 0)));

    // --- neighbourhood box of THIS frame's spatial estimate (TAA clamp) -----
    float lo = cur, hi = cur;
    [unroll] for (int dy = -1; dy <= 1; ++dy)
    {
        [unroll] for (int dx = -1; dx <= 1; ++dx)
        {
            int2 q = px + int2(dx, dy);
            if (q.x < 0 || q.y < 0 || q.x > maxPx.x || q.y > maxPx.y) continue;
            float v = saturate(tSpatialCur.Load(int3(q, 0)));
            lo = min(lo, v);
            hi = max(hi, v);
        }
    }
    float mid = 0.5 * (lo + hi);
    float halfSpan = 0.5 * (hi - lo) * max(gTemporal.y, 1.0) + 1e-4;
    float clampLo = clamp(mid - halfSpan, 0.0, 1.0);
    float clampHi = clamp(mid + halfSpan, 0.0, 1.0);

    float2 mvPx = tMotion.Load(int3(px, 0)) * gSize.xy;   // UV -> pixels
    float resetFlag = gTemporal.z;
    bool inBounds = false;
    int2 prevPx = int2(0, 0);
    if (all(isfinite(mvPx)))
    {
        int2 cand = int2(floor(float2(px) + 0.5 + mvPx));
        if (cand.x >= 0 && cand.y >= 0 && cand.x <= maxPx.x && cand.y <= maxPx.y)
        {
            inBounds = true;
            prevPx = cand;
        }
    }

    float histMax = clamp(gTemporal.x, 0.0, 0.95);
    float alpha = 1.0;
    float result = cur;
    if (resetFlag < 0.5 && inBounds && histMax > 0.0)
    {
        float hist = tHistory.Load(int3(prevPx, 0));
        if (isfinite(hist))
        {
            hist = saturate(hist);
            float clamped = clamp(hist, clampLo, clampHi);
            // How far the reprojected history had to be dragged to become
            // plausible for this frame: a proxy for disocclusion / fast motion.
            float dev = abs(hist - clamped);
            float reject = saturate(dev * 8.0);
            float baseAlpha = 1.0 - histMax;
            alpha = saturate(baseAlpha + reject * (1.0 - baseAlpha));
            result = lerp(clamped, cur, alpha);
        }
    }
    result = saturate(result);
    uOut[px] = result;
    uHistoryNext[px] = result;
}
)";

// ---------------------------------------------------------------------------
// Resource helpers
// ---------------------------------------------------------------------------

bool createTex2D(ID3D12Device* dev, DXGI_FORMAT fmt, UINT w, UINT h,
    D3D12_RESOURCE_FLAGS flags, Tex& out, std::string& err) {
    D3D12_RESOURCE_DESC desc{};
    desc.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    desc.Width = std::max<UINT>(w, 1);
    desc.Height = std::max<UINT>(h, 1);
    desc.DepthOrArraySize = 1;
    desc.MipLevels = 1;
    desc.Format = fmt;
    desc.SampleDesc.Count = 1;
    desc.Flags = flags;

    D3D12_HEAP_PROPERTIES heap{};
    heap.Type = D3D12_HEAP_TYPE_DEFAULT;
    heap.CreationNodeMask = 1;
    heap.VisibleNodeMask = 1;

    const HRESULT hr = dev->CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
        D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(out.tex.GetAddressOf()));
    if (FAILED(hr)) {
        err = "rt-hand: CreateCommittedResource " + std::to_string(w) + "x"
            + std::to_string(h) + " fmt=" + std::to_string((int)fmt) + " failed "
            + hrText(hr);
        return false;
    }
    out.w = desc.Width;
    out.h = desc.Height;
    out.fmt = fmt;
    return true;
}

void releaseTextures() {
    for (int i = 0; i < kSlots; ++i) gSpatial[i].tex.Reset();
    gHistory[0].tex.Reset();
    gHistory[1].tex.Reset();
    gTexW = 0;
    gTexH = 0;
}

void shutdownLocked() {
    releaseTextures();
    gPsoSpatial.Reset();
    gPsoTemporal.Reset();
    gRootSig.Reset();
    gHeap.Reset();
    gHeapInc = 0;
}

// ---------------------------------------------------------------------------
// Pipeline creation
// ---------------------------------------------------------------------------

bool ensurePipeline(std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "rt-hand: device not initialized";
        return false;
    }
    if (gRootSig && gHeap && gPsoSpatial && gPsoTemporal) return true;

    if (!gRootSig) {
        D3D12_DESCRIPTOR_RANGE ranges[2]{};
        ranges[0].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        ranges[0].NumDescriptors = 5;
        ranges[0].BaseShaderRegister = 0;
        ranges[0].RegisterSpace = 0;
        ranges[0].OffsetInDescriptorsFromTableStart = kSrvInTable;
        ranges[1].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
        ranges[1].NumDescriptors = 2;
        ranges[1].BaseShaderRegister = 0;
        ranges[1].RegisterSpace = 0;
        ranges[1].OffsetInDescriptorsFromTableStart = kUavInTable;

        D3D12_ROOT_PARAMETER params[2]{};
        params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[0].Constants.ShaderRegister = 0;
        params[0].Constants.RegisterSpace = 0;
        // 3x16 floats of matrices + 4 float4 = 48 constants. (D3D12 hard limit
        // is 64 per root parameter.)
        params[0].Constants.Num32BitValues = 48;
        params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;
        params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
        params[1].DescriptorTable.NumDescriptorRanges = 2;
        params[1].DescriptorTable.pDescriptorRanges = ranges;
        params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_ALL;

        D3D12_ROOT_SIGNATURE_DESC rsDesc{};
        rsDesc.NumParameters = 2;
        rsDesc.pParameters = params;
        rsDesc.NumStaticSamplers = 0;
        rsDesc.pStaticSamplers = nullptr;
        rsDesc.Flags = D3D12_ROOT_SIGNATURE_FLAG_NONE;

        ComPtr<ID3DBlob> sigBlob, sigErr;
        HRESULT hr = D3D12SerializeRootSignature(&rsDesc, D3D_ROOT_SIGNATURE_VERSION_1_0,
            &sigBlob, &sigErr);
        if (FAILED(hr)) {
            err = "rt-hand: serialize root signature failed " + hrText(hr);
            return false;
        }
        hr = dc.device->CreateRootSignature(0, sigBlob->GetBufferPointer(),
            sigBlob->GetBufferSize(), IID_PPV_ARGS(gRootSig.GetAddressOf()));
        if (FAILED(hr)) {
            err = "rt-hand: CreateRootSignature failed " + hrText(hr);
            return false;
        }
    }

    if (!gHeap) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = kTables * kTableSize;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        const HRESULT hr = dc.device->CreateDescriptorHeap(&hd,
            IID_PPV_ARGS(gHeap.GetAddressOf()));
        if (FAILED(hr)) {
            err = "rt-hand: CreateDescriptorHeap failed " + hrText(hr);
            return false;
        }
        gHeapInc = dc.device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }

    auto compile = [&](const char* src, const char* entry, ID3D12RootSignature* rs,
                       ID3D12PipelineState** out) -> bool {
        std::string full = std::string(kCbuffer) + src;
        ComPtr<ID3DBlob> cs;
        ComPtr<ID3DBlob> errBlob;
        const HRESULT hr = D3DCompile(full.data(), full.size(), "rt_hand_denoise.hlsl",
            nullptr, nullptr, entry, "cs_5_1", D3DCOMPILE_OPTIMIZATION_LEVEL3, 0,
            cs.GetAddressOf(), errBlob.GetAddressOf());
        if (FAILED(hr) || !cs) {
            err = "rt-hand: D3DCompile failed: "
                + std::string(errBlob ? (const char*)errBlob->GetBufferPointer() : "?");
            return false;
        }
        D3D12_COMPUTE_PIPELINE_STATE_DESC pso{};
        pso.pRootSignature = rs;
        pso.CS.pShaderBytecode = cs->GetBufferPointer();
        pso.CS.BytecodeLength = cs->GetBufferSize();
        const HRESULT hr2 = dc.device->CreateComputePipelineState(&pso,
            IID_PPV_ARGS(out));
        if (FAILED(hr2)) {
            err = "rt-hand: CreateComputePipelineState failed " + hrText(hr2);
            return false;
        }
        return true;
    };

    if (!gPsoSpatial && !compile(kSpatialShader, "main", gRootSig.Get(),
            gPsoSpatial.GetAddressOf())) {
        return false;
    }
    if (!gPsoTemporal && !compile(kTemporalShader, "main", gRootSig.Get(),
            gPsoTemporal.GetAddressOf())) {
        return false;
    }

    diagLogLine("rt-hand: pipeline ready (spatial=joint-bilateral depth+normal, "
                "temporal=MV reprojection + 3x3 neighbourhood clamp)");
    return true;
}

bool ensureResources(UINT w, UINT h, std::string& err) {
    if (!ensurePipeline(err)) return false;
    if (gTexW == w && gTexH == h) return true;

    if (gTexW != 0) {
        std::string waitErr;
        deviceWaitIdle(waitErr);
    }
    releaseTextures();

    DeviceContext& dc = deviceContextForJni();
    const D3D12_RESOURCE_FLAGS ua = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    for (int i = 0; i < kSlots; ++i) {
        if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, w, h, ua, gSpatial[i],
                err)) {
            releaseTextures();
            return false;
        }
    }
    for (int i = 0; i < 2; ++i) {
        if (!createTex2D(dc.device.Get(), DXGI_FORMAT_R16_FLOAT, w, h, ua, gHistory[i],
                err)) {
            releaseTextures();
            return false;
        }
    }
    gTexW = w;
    gTexH = h;
    gParity = 0;
    gNeedsReset = true;
    diagLogLine("rt-hand: resources created %ux%u (spatial=R16F x%d slots, history=R16F x2)",
        w, h, kSlots);
    return true;
}

struct HandConstants {
    float invVP[16];
    float curVP[16];
    float cameraPos[4];
    float size[4];
    float filter[4];
    float temporal[4];
};
static_assert(sizeof(HandConstants) == 48 * 4, "root constants must be 48 dwords");

D3D12_CPU_DESCRIPTOR_HANDLE tableCpu(UINT tableIdx) {
    D3D12_CPU_DESCRIPTOR_HANDLE h = gHeap->GetCPUDescriptorHandleForHeapStart();
    h.ptr += (SIZE_T)gHeapInc * tableIdx * kTableSize;
    return h;
}
D3D12_GPU_DESCRIPTOR_HANDLE tableGpu(UINT tableIdx) {
    D3D12_GPU_DESCRIPTOR_HANDLE h = gHeap->GetGPUDescriptorHandleForHeapStart();
    h.ptr += (UINT64)gHeapInc * tableIdx * kTableSize;
    return h;
}
D3D12_CPU_DESCRIPTOR_HANDLE at(UINT tableIdx, UINT i) {
    D3D12_CPU_DESCRIPTOR_HANDLE h = tableCpu(tableIdx);
    h.ptr += (SIZE_T)gHeapInc * i;
    return h;
}

void writeSrv(UINT tableIdx, UINT slot, ID3D12Resource* res, DXGI_FORMAT fmt) {
    DeviceContext& dc = deviceContextForJni();
    D3D12_SHADER_RESOURCE_VIEW_DESC srv{};
    srv.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    srv.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    srv.Texture2D.MipLevels = 1;
    srv.Format = fmt;
    dc.device->CreateShaderResourceView(res, &srv, at(tableIdx, kSrvInTable + slot));
}

void writeUav(UINT tableIdx, UINT slot, ID3D12Resource* res) {
    DeviceContext& dc = deviceContextForJni();
    D3D12_UNORDERED_ACCESS_VIEW_DESC uav{};
    uav.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
    dc.device->CreateUnorderedAccessView(res, nullptr, &uav,
        at(tableIdx, kUavInTable + slot));
}

// ---------------------------------------------------------------------------
// Shared dispatch core, also used by the offscreen measurement harness.
// `forceReset` overrides the motion-policy decision (measurement only).
// ---------------------------------------------------------------------------
bool dispatchCore(CommandContext* ctx, ID3D12Resource* visibility, DXGI_FORMAT visFmt,
    ID3D12Resource* rawDepth, ID3D12Resource* rawMv, const RtHandCamera& cam,
    UINT renderW, UINT renderH, ID3D12Resource* outHand, bool forceReset,
    bool useMotionPolicy, std::string& err, RtHandDenoiseInfo* infoOut) {
    if (!ctx || !ctx->listOpen || !ctx->commandList) {
        err = "rt-hand: invalid command list";
        return false;
    }
    if (!visibility || !rawDepth || !rawMv || !outHand) {
        err = "rt-hand: missing visibility / depth / MV / output resource";
        return false;
    }
    if (renderW == 0 || renderH == 0) {
        err = "rt-hand: zero render size";
        return false;
    }
    if (!ensureResources(renderW, renderH, err)) {
        noteFailure("resources", err);
        return false;
    }

    float strength = 0.6f;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        strength = gCfg.strength;
    }
    const int radius = radiusForStrength(strength);
    const float histMaxStrength = historyMaxForStrength(strength);

    // ---- shared motion policy (rt_motion_policy.h) -----------------------
    bool reset = forceReset;
    bool resetViaMotion = false;
    float relax = 1.0f;
    float motionMaxPx = 0.0f;
    if (useMotionPolicy) {
        NgxDlssMotionSnapshot snap{};
        ngxDlssMotionSnapshot(snap);
        motionMaxPx = snap.maxPx;
        // Graduated part: identical ramp to rtMotionPolicyUpdate (1.0 at softPx
        // down to 0.5 at resetPx) so this stage reacts like every other one.
        const float soft = snap.softPx > 0.0f ? snap.softPx : snap.resetPx * 0.5f;
        if (snap.valid && snap.resetPx > 0.0f && motionMaxPx > soft) {
            const float span = std::max(snap.resetPx - soft, 1.0f);
            float t = (motionMaxPx - soft) / span;
            t = std::min(std::max(t, 0.0f), 1.0f);
            relax = 1.0f - 0.5f * t;
        }
        // The hard reset decision comes from the one shared policy state
        // machine, through the (backward compatible) hand-denoiser stage id.
        if (!reset && ngxDlssMotionTakeReset(NGX_MOTION_STAGE_HAND_DENOISE)) {
            reset = true;
            resetViaMotion = true;
        }
    }
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gNeedsReset) {
            reset = true;
            gNeedsReset = false;
        }
    }
    const float histMax = histMaxStrength * relax;

    const int slotIdx = (int)(ctx->currentListSlot % kSlots);
    Tex& spatial = gSpatial[slotIdx];
    const int readIdx = gParity;
    const int writeIdx = 1 - gParity;
    gParity = writeIdx;

    const UINT tSpatial = (UINT)slotIdx * 2u + 0u;
    const UINT tTemporal = (UINT)slotIdx * 2u + 1u;

    // ---- pass A: spatial ---------------------------------------------------
    writeSrv(tSpatial, 0, visibility, visFmt);
    writeSrv(tSpatial, 1, rawDepth, DXGI_FORMAT_R32_FLOAT);
    writeSrv(tSpatial, 2, visibility, visFmt);
    writeSrv(tSpatial, 3, rawDepth, DXGI_FORMAT_R32_FLOAT);
    {
        // P1: the shared G-buffer normal (nullptr -> stand-in, and gFilter.w is
        // cleared so the shader takes the old depth-derived path).
        const bool gbOk = gbufIsEnabled() && gbufIsReady();
        ID3D12Resource* gbN = gbOk ? gbufNormals() : nullptr;
        writeSrv(tSpatial, 4, gbN ? gbN : rawDepth,
            gbN ? DXGI_FORMAT_R16G16B16A16_FLOAT : DXGI_FORMAT_R32_FLOAT);
    }
    writeUav(tSpatial, 0, spatial.tex.Get());
    writeUav(tSpatial, 1, gHistory[readIdx].tex.Get());

    transitionTo(ctx, visibility, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, rawDepth, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, spatial.tex.Get(), D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    HandConstants pc{};
    std::memcpy(pc.invVP, cam.invViewProj, sizeof(pc.invVP));
    std::memcpy(pc.curVP, cam.viewProj, sizeof(pc.curVP));
    pc.cameraPos[0] = cam.position[0];
    pc.cameraPos[1] = cam.position[1];
    pc.cameraPos[2] = cam.position[2];
    pc.cameraPos[3] = 1.0f;
    pc.size[0] = (float)renderW;
    pc.size[1] = (float)renderH;
    pc.size[2] = 1.0f / (float)renderW;
    pc.size[3] = 1.0f / (float)renderH;
    pc.filter[0] = (float)radius;
    pc.filter[1] = 0.02f;      // relative depth tolerance
    pc.filter[2] = 24.0f;      // normal weight power
    // P1: read the shared G-buffer normal instead of re-deriving one here, so
    // this stage and FSR Ray Regeneration stop disagreeing about edges.
    pc.filter[3] = (gbufIsEnabled() && gbufIsReady()) ? 1.0f : 0.0f;
    pc.temporal[0] = histMax;
    pc.temporal[1] = 1.0f;     // clamp box scale
    pc.temporal[2] = reset ? 1.0f : 0.0f;
    pc.temporal[3] = 0.0f;

    ID3D12DescriptorHeap* heaps[] = { gHeap.Get() };
    ctx->commandList->SetDescriptorHeaps(1, heaps);
    ctx->commandList->SetComputeRootSignature(gRootSig.Get());
    ctx->commandList->SetPipelineState(gPsoSpatial.Get());
    ctx->commandList->SetComputeRoot32BitConstants(0, 48, &pc, 0);
    ctx->commandList->SetComputeRootDescriptorTable(1, tableGpu(tSpatial));
    ctx->commandList->Dispatch((renderW + 7) / 8, (renderH + 7) / 8, 1);
    {
        // UAV -> SRV visibility for pass B inside the same list.
        D3D12_RESOURCE_BARRIER ub{};
        ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        ub.UAV.pResource = spatial.tex.Get();
        ctx->commandList->ResourceBarrier(1, &ub);
    }

    // ---- pass B: temporal --------------------------------------------------
    writeSrv(tTemporal, 0, spatial.tex.Get(), DXGI_FORMAT_R16_FLOAT);
    writeSrv(tTemporal, 1, rawDepth, DXGI_FORMAT_R32_FLOAT);
    writeSrv(tTemporal, 2, rawMv, DXGI_FORMAT_R16G16_FLOAT);
    writeSrv(tTemporal, 3, gHistory[readIdx].tex.Get(), DXGI_FORMAT_R16_FLOAT);
    writeSrv(tTemporal, 4, rawDepth, DXGI_FORMAT_R32_FLOAT);   // unused stand-in
    writeUav(tTemporal, 0, outHand);
    writeUav(tTemporal, 1, gHistory[writeIdx].tex.Get());

    transitionTo(ctx, rawMv, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, spatial.tex.Get(), D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, gHistory[readIdx].tex.Get(), D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    transitionTo(ctx, outHand, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    transitionTo(ctx, gHistory[writeIdx].tex.Get(), D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS);

    ctx->commandList->SetPipelineState(gPsoTemporal.Get());
    ctx->commandList->SetComputeRoot32BitConstants(0, 48, &pc, 0);
    ctx->commandList->SetComputeRootDescriptorTable(1, tableGpu(tTemporal));
    ctx->commandList->Dispatch((renderW + 7) / 8, (renderH + 7) / 8, 1);
    {
        D3D12_RESOURCE_BARRIER ub{};
        ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        ub.UAV.pResource = outHand;
        ctx->commandList->ResourceBarrier(1, &ub);
    }

    // The AMD backend / later draws expect their own heap + PSO state back.
    rebindOwnDrawState(ctx);

    // ---- bookkeeping / evidence -------------------------------------------
    const long long n = ++gFrames;
    if (reset) ++gResets;
    if (resetViaMotion) ++gResetsViaMotion;
    gLastRelax = relax;
    gLastMotionPx = motionMaxPx;
    gLastRadius = radius;
    gLastHistMax = histMax;

    if (infoOut) {
        infoOut->enabled = true;
        infoOut->ok = true;
        infoOut->width = renderW;
        infoOut->height = renderH;
        infoOut->spatialRadius = radius;
        infoOut->historyMaxWeight = histMax;
        infoOut->relaxation = relax;
        infoOut->reset = reset;
        infoOut->resetViaMotion = resetViaMotion;
        infoOut->motionMaxPx = motionMaxPx;
        infoOut->frames = gFrames;
        infoOut->resets = gResets;
    }

    if (!gLoggedFirst) {
        gLoggedFirst = true;
        diagLogLine("rt-hand: first dispatch ok (%ux%u, spatial=%s, depth=REAL "
                    "mv=REAL(R16G16F) history=R16F x2, maxHistory=%.2f, resets=%lld, "
                    "normal=%s)",
            renderW, renderH, radius == 2 ? "5x5" : "3x3", (double)histMaxStrength,
            gResets, pc.filter[3] > 0.5f ? "REAL(shared G-buffer)" : "DERIVED(depth)");
    } else if ((n % 600) == 0) {
        diagLogLine("rt-hand ok #%lld: in=%ux%u out=%ux%u fmt=R16_FLOAT spatial=%s "
                    "depth=REAL(%ux%u,R32F) mv=REAL(%ux%u,R16G16F) historyMax=%.2f "
                    "normal=%s relax=%.2f frame=%lld resets=%lld(external-motion=%lld) "
                    "motion: maxPx=%.1f",
            n, renderW, renderH, renderW, renderH, radius == 2 ? "5x5" : "3x3", renderW,
            renderH, renderW, renderH, (double)histMax,
            pc.filter[3] > 0.5f ? "SHARED-GBUFFER" : "DERIVED-DEPTH",
            (double)relax, n, gResets,
            gResetsViaMotion, (double)motionMaxPx);
    }
    {
        std::lock_guard<std::mutex> lk(gMtx);
        char b[320];
        std::snprintf(b, sizeof(b),
            "rt-hand: ok %ux%u spatial=%s historyMax=%.2f reset=%d relax=%.2f frames=%lld",
            renderW, renderH, radius == 2 ? "5x5" : "3x3", (double)histMax, reset ? 1 : 0,
            (double)relax, n);
        gStatus = b;
    }
    return true;
}

}  // namespace

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

void rtHandDenoiseSetConfig(const RtHandDenoiseConfig& cfg) {
    applyEnvOverridesOnce();
    std::lock_guard<std::mutex> lk(gMtx);
    RtHandDenoiseConfig next = cfg;
    if (!(next.strength >= 0.0f) || !std::isfinite(next.strength)) next.strength = 0.6f;
    next.strength = std::min(next.strength, 1.0f);
    // An explicit env override always wins, so an A/B run is not undone by the
    // Java-side push that arrives on the first frame.
    char buf[8] = {};
    if (GetEnvironmentVariableA("DX12_RT_HAND_DENOISE", buf, 8) > 0) {
        next.enabled = !(buf[0] == '0');
    }
    char sbuf[32] = {};
    if (GetEnvironmentVariableA("DX12_RT_HAND_STRENGTH", sbuf, 32) > 0) {
        const float v = (float)std::atof(sbuf);
        if (v >= 0.0f) next.strength = std::min(1.0f, v);
    }

    const bool changed = next.enabled != gCfg.enabled
        || std::fabs(next.strength - gCfg.strength) > 1e-4f;
    if (!changed) {
        gCfg = next;
        return;
    }
    gCfg = next;
    if (!gCfg.enabled) {
        // Flag off: drop history so a later enable cannot sample stale frames.
        gNeedsReset = true;
        gStatus = "rt-hand: disabled by rt_hand_denoise=0";
        return;
    }
    gStatus = "rt-hand: enabled, waiting for first dispatch";
    diagLogLine("rt-hand: config enabled=1 strength=%.2f -> spatial=%s maxHistory=%.2f",
        (double)gCfg.strength, radiusForStrength(gCfg.strength) == 2 ? "5x5" : "3x3",
        (double)historyMaxForStrength(gCfg.strength));
}

RtHandDenoiseConfig rtHandDenoiseGetConfig() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg;
}

bool rtHandDenoiseIsActive() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg.enabled && gFrames > 0;
}

void rtHandDenoiseReset() {
    std::lock_guard<std::mutex> lk(gMtx);
    gNeedsReset = true;
}

void rtHandDenoiseShutdown() {
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gTexW != 0) {
            std::string waitErr;
            deviceWaitIdle(waitErr);
        }
        shutdownLocked();
        gNeedsReset = true;
    }
    gLoggedFirst = false;
}

std::string rtHandDenoiseStatusText() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gStatus;
}

bool rtHandDenoiseLastInfo(RtHandDenoiseInfo& out) {
    std::lock_guard<std::mutex> lk(gMtx);
    out.enabled = gCfg.enabled;
    out.ok = gFrames > 0;
    out.width = gTexW;
    out.height = gTexH;
    out.spatialRadius = gLastRadius;
    out.historyMaxWeight = gLastHistMax;
    out.relaxation = gLastRelax;
    out.reset = false;
    out.resetViaMotion = false;
    out.motionMaxPx = gLastMotionPx;
    out.frames = gFrames;
    out.resets = gResets;
    return out.ok;
}

bool rtHandDenoiseDispatch(CommandContext* ctx, Dx12Object* visibility,
    Dx12Object* outHand, const RtHandCamera& camera, UINT renderW, UINT renderH,
    std::string& err) {
    if (!visibility || !visibility->resource) {
        err = "rt-hand: no visibility texture";
        noteFailure("dispatch", err);
        return false;
    }
    if (!outHand || !outHand->resource) {
        err = "rt-hand: no output texture";
        noteFailure("dispatch", err);
        return false;
    }
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (!gCfg.enabled) {
            err = "rt-hand: disabled by rt_hand_denoise=0";
            return false;
        }
    }
    if (!ctx || !ctx->listOpen || !ctx->commandList) {
        err = "rt-hand: invalid command list";
        noteFailure("dispatch", err);
        return false;
    }

    // Guide inputs: the ONE depth / motion-vector capture the FSR 4 upscaler and
    // Ray Regeneration already consume. No second capture path exists.
    NgxDlssCapturedInputs inputs{};
    if (!ngxDlssGetCapturedInputs(ctx, inputs) || !inputs.depth || !inputs.mv) {
        ++gSkippedNoCapture;
        err = "rt-hand: no depth/motion-vector capture for this frame";
        noteFailure("guide inputs", err);
        return false;
    }
    if (inputs.renderW != renderW || inputs.renderH != renderH) {
        char b[160];
        std::snprintf(b, sizeof(b), "capture is %ux%u but render is %ux%u",
            inputs.renderW, inputs.renderH, renderW, renderH);
        err = std::string("rt-hand: ") + b;
        noteFailure("guide inputs", err);
        return false;
    }
    // A synthesised (depth-only) capture writes an all-zero MV texture while the
    // camera may be moving: reprojection would be a lie for those frames, so the
    // history is dropped exactly like the other temporal stages do.
    // (`inputs.syntheticMv` is passed as forceReset below.)

    const DXGI_FORMAT visFmt = visibility->resource->GetDesc().Format;
    return dispatchCore(ctx, visibility->resource.Get(), visFmt, inputs.depth, inputs.mv,
        camera, renderW, renderH, outHand->resource.Get(), inputs.syntheticMv, true, err,
        nullptr);
}

// ---------------------------------------------------------------------------
// Internal (non-public) entry point for the offscreen measurement harness in
// rt_hand_denoise_measure.cpp. Declared in rt_hand_denoise_detail.h.
// ---------------------------------------------------------------------------
namespace detail {

bool handDenoiseDispatchRaw(CommandContext* ctx, ID3D12Resource* visibility,
    DXGI_FORMAT visFmt, ID3D12Resource* rawDepth, ID3D12Resource* rawMv,
    const RtHandCamera& cam, UINT renderW, UINT renderH, ID3D12Resource* outHand,
    bool forceReset, bool useMotionPolicy, std::string& err) {
    return dispatchCore(ctx, visibility, visFmt, rawDepth, rawMv, cam, renderW,
        renderH, outHand, forceReset, useMotionPolicy, err, nullptr);
}

}  // namespace detail

}  // namespace dx12mc
