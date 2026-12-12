// rt_gbuffer.cpp - the canonical G-buffer (see rt_gbuffer.h for the contract,
// the layout and the provenance of every guide).
//
// One compute dispatch per frame at render resolution:
//
//   t0 raw depth (R32F, reversed-Z)      -> linear depth, world position
//   t1 motion vectors (R16G16F, px)      -> UV motion + linear depth delta
//   t2 RT sun visibility (RGBA16F/R16F)  -> illuminant term of the albedo estimate
//   t3 world colour copy (RGBA8/... )    -> albedo estimate
//   t4 water mask (R32F, optional)       -> material class 2 / roughness .05
//
//   u0 normals (RGBA16F)  u1 diffuse albedo  u2 specular albedo
//   u3 linear depth (R32F)  u4 motion (RGBA16F)
//
// Everything downstream (fsr_ray_regeneration's prepare pass, rt_hand_denoise)
// binds THESE textures; nothing re-derives the guides from depth any more.

#include "rt_gbuffer.h"

#include <windows.h>

#include <algorithm>
#include <cmath>
#include <cstdint>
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
#include "rtx_materials_gpu.h"
#include "ngx_dlss_render.h"

using Microsoft::WRL::ComPtr;

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

std::mutex gMtx;
GbufConfig gCfg;
long long gWaterMaskHandle = 0;

// One guide set per command-list slot: a frame still in flight is never
// rewritten (same ring convention as the denoiser's own guide textures).
constexpr int kSlots = 3;

struct GbufTex {
    ComPtr<ID3D12Resource> tex;
    UINT w = 0, h = 0;
    DXGI_FORMAT fmt = DXGI_FORMAT_UNKNOWN;
};

struct GbufSlot {
    GbufTex normals;         // RGBA16F
    GbufTex diffuseAlbedo;   // RGBA16F
    GbufTex specularAlbedo;  // RGBA16F
    GbufTex linearDepth;     // R32F
    GbufTex motion;          // RGBA16F
};

GbufSlot gSlots[kSlots];
UINT gW = 0, gH = 0;
// Slot written by the most recent successful gbufFrame. Every consumer in the
// same frame (denoiser prepare, hand denoiser) reads exactly this set, so there
// is one G-buffer per frame, not one per consumer.
int gCurrentSlot = 0;

ComPtr<ID3D12Resource> gDummyWhite;   // 1x1 RGBA16F = 1 (missing colour)
ComPtr<ID3D12Resource> gDummyBlack;   // 1x1 R32F    = 0 (missing mask)
ComPtr<ID3D12Resource> gDummyStruct;  // 16 B zeroed structured buffer (missing material data)
ComPtr<ID3D12Resource> gMatHitCounter;   // u5: pixels whose diffuse albedo came from the table
ComPtr<ID3D12Resource> gMatHitReadback;  // CPU-readable copy of the counter
UINT64 gMatHitFrames = 0;

ComPtr<ID3D12RootSignature> gRootSig;
ComPtr<ID3D12PipelineState> gPipeline;
ComPtr<ID3D12DescriptorHeap> gHeap;
UINT gHeapInc = 0;
constexpr UINT kSrvBase = 0;
constexpr UINT kSrvCount = 10;  // t0..t4 guides + t5..t9 LabPBR material data
constexpr UINT kUavBase = kSrvCount;
constexpr UINT kUavCount = 6;   // u5 = LabPBR material-albedo hit counter

std::string gStatus = "gbuffer: idle";
long long gFrames = 0;
long long gFailures = 0;
// Diagnostics for the one-shot guide readback (gbufGuideStatsIfDue). The frame
// counter resets whenever the feature is (re-)enabled, so a session that starts
// with the automatic guide pass reads the guides back after the pass has run, never on
// its first frame (which would report zero-initialised textures).
long long gFramesSinceEnable = 0;
bool gStatsDone = true;                 // true = no readback pending
float gLastSunDir[3] = { 0.0f, 1.0f, 0.0f };   // towards-the-sun, normalized
float gLastSunStrength = 0.85f;
bool gWaterAvailable = false;
bool gEnvApplied = false;
float gGammaOverride = -1.0f;

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

void applyEnvOverridesOnce() {
    if (gEnvApplied) return;
    gEnvApplied = true;
    char buf[64] = {};
    if (GetEnvironmentVariableA("DX12_GBUF_GAMMA", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v > 0.0f) gGammaOverride = v;
    }
    if (GetEnvironmentVariableA("DX12_GBUF_DEFAULT_ROUGHNESS", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v > 0.0f) gCfg.defaultRoughness = v;
    }
    if (GetEnvironmentVariableA("DX12_GBUF_AMBIENT", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v >= 0.0f) gCfg.ambient = v;
    }
    if (GetEnvironmentVariableA("DX12_GBUF_SUN", buf, 64) > 0) {
        const float v = (float)std::atof(buf);
        if (v >= 0.0f) gCfg.sunStrength = v;
    }
}

// ---------------------------------------------------------------------------
// GPU helpers
// ---------------------------------------------------------------------------

std::string hrText(HRESULT hr) {
    char b[32];
    std::snprintf(b, sizeof(b), "0x%08x", (unsigned)hr);
    return b;
}

bool createGbufTexture(ID3D12Device* dev, DXGI_FORMAT fmt, UINT w, UINT h,
    D3D12_RESOURCE_FLAGS flags, GbufTex& out, std::string& err) {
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
        err = "gbuffer: CreateCommittedResource(" + std::to_string(w) + "x"
            + std::to_string(h) + " fmt=" + std::to_string((int)fmt) + ") failed "
            + hrText(hr);
        return false;
    }
    out.w = desc.Width;
    out.h = desc.Height;
    out.fmt = fmt;
    return true;
}

void releaseResources() {
    for (int i = 0; i < kSlots; ++i) {
        gSlots[i].normals.tex.Reset();
        gSlots[i].diffuseAlbedo.tex.Reset();
        gSlots[i].specularAlbedo.tex.Reset();
        gSlots[i].linearDepth.tex.Reset();
        gSlots[i].motion.tex.Reset();
    }
    gW = 0;
    gH = 0;
}

// ---------------------------------------------------------------------------
// The pass
// ---------------------------------------------------------------------------
//
// Bindings, matching the root signature below:
//   SRV table t0..t4, UAV table u0..u4 (one table, UAVs start at descriptor 5).
const char* kGbufShader = R"(
cbuffer Params : register(b0)
{
    // Only the W row of each world->clip matrix is needed (clip.w IS view-space
    // z), so the root-constant block stays well inside the 64-dword limit that
    // a single root parameter allows.
    row_major float4x4 gInvVP;      // clip -> world (current)
    float4 gCurW;                   // W row of the current  world->clip
    float4 gPrevW;                  // W row of the previous world->clip
    float4 gCameraPos;              // xyz = world camera position, w = 1
    float4 gSun;                    // xyz = towards the sun (unit), w = sun strength
    float4 gSize;                   // xy = render size, zw = 1/size
    float4 gMat;                    // x = default roughness
                                    // y = water roughness
                                    // z = colour gamma of the world target
                                    // w = ambient weight of the illuminant model
    float4 gFlags;                  // x = colour available
                                    // y = visibility available
                                    // z = water mask available
                                    // w = water material type
    uint gMaterialRows;             // LabPBR: table rows (0 = not uploaded)
    uint gTableHashSlots;           // blockId -> row hash slots
    uint gSectionHashSlots;         // section node -> grid index hash slots
    uint gMaterialPad;              // keeps the 16-byte alignment
};

Texture2D<float>   tDepth  : register(t0);
Texture2D<float2>  tMv     : register(t1);
Texture2D<float4>  tVis    : register(t2);
Texture2D<float4>  tColour : register(t3);
Texture2D<float>   tWater  : register(t4);

// LabPBR 1b: block material table, blockId hash, per-section 16^3 grids, section-node hash.
StructuredBuffer<uint4> gMatTable      : register(t5);
StructuredBuffer<uint4> gMatTableHash  : register(t6);
StructuredBuffer<uint>  gGrids         : register(t7);
StructuredBuffer<uint4> gSectionHash   : register(t8);
StructuredBuffer<uint>  gMatFlags      : register(t9);   // bit2 = glass-like

RWTexture2D<float4> uNormals  : register(u0);
RWTexture2D<float4> uDiffAlb  : register(u1);
RWTexture2D<float4> uSpecAlb  : register(u2);
RWTexture2D<float>  uLinDepth : register(u3);
RWTexture2D<float4> uMotion   : register(u4);
RWStructuredBuffer<uint> gMatHits : register(u5);   // material-albedo hit counter

float3 WorldFromPixel(int2 px, float depthValue)
{
    float2 uv = (float2(px) + 0.5) / gSize.xy;
    float4 clip = float4(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depthValue, 1.0);
    float4 w = mul(clip, gInvVP);
    if (abs(w.w) < 1e-7) return float3(0.0, 0.0, 0.0);
    return w.xyz / w.w;
}

// Octahedral encoding exactly as documented by AMD (denoising.md 5.3.1).
float2 NormalToOctahedronUv(float3 N)
{
    N.xy /= abs(N.x) + abs(N.y) + abs(N.z);
    float2 k = sign(N.xy);
    if (N.z < 0.0) N.xy = (1.0 - abs(N.yx)) * k;
    return N.xy * 0.5 + 0.5;
}

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    const uint w = (uint)gSize.x;
    const uint h = (uint)gSize.y;
    if (tid.x >= w || tid.y >= h) return;
    const int2 px = int2((int)tid.x, (int)tid.y);
    const int2 zero2 = int2(0, 0);
    const int2 maxPx = int2((int)w - 1, (int)h - 1);

    const float d = tDepth.Load(int3(px, 0));
    const bool isSky = !(d > 1e-6);

    // ---- signed linear depth (clip.w IS view-space z) -----------------------
    // Sky (reversed-Z depth exactly 0) has NO surface: pushing 0 through the
    // inverse projection gives the FAR-PLANE point (far = 1024 here), i.e. a
    // huge finite depth INSIDE the denoiser's bounds, which makes it emit 0 for
    // every sky texel. 0 is the "no surface" sentinel: abs(linearDepth) is then
    // outside linearDepthBounds and ffx_denoiser.h's documented passthrough
    // applies (ray hit distance -> visibility). Same rule as the legacy prepare.
    const float3 P = WorldFromPixel(px, d);
    const float linZ = isSky ? 0.0f : dot(gCurW, float4(P, 1.0));
    const float prevLinZ = isSky ? 0.0f : dot(gPrevW, float4(P, 1.0));
    uLinDepth[px] = linZ;

    // ---- motion: XY verbatim from the FSR4 capture, Z derived --------------
    const float2 mvPx = tMv.Load(int3(px, 0));
    uMotion[px] = float4(mvPx * gSize.zw, prevLinZ - linZ, 0.0);

    // ---- normals -----------------------------------------------------------
    // Depth-derived (the P1 brief's sanctioned fallback), but silhouette
    // guarded: a neighbour separated by a depth jump is discarded instead of
    // being folded into the cross product, which is what used to produce
    // garbage normals along every edge and let the denoiser smear across them.
    const int2 pxR = clamp(px + int2(1, 0), zero2, maxPx);
    const int2 pxL = clamp(px - int2(1, 0), zero2, maxPx);
    const int2 pxU = clamp(px + int2(0, 1), zero2, maxPx);
    const int2 pxD = clamp(px - int2(0, 1), zero2, maxPx);
    const float dR = tDepth.Load(int3(pxR, 0));
    const float dL = tDepth.Load(int3(pxL, 0));
    const float dU = tDepth.Load(int3(pxU, 0));
    const float dD = tDepth.Load(int3(pxD, 0));

    float3 N = float3(0.0, 1.0, 0.0);
    float3 V = -float3(0.0, 0.0, 1.0);
    if (!isSky)
    {
        // P is camera-RELATIVE (gInvVP = inverse(projection * viewRotation), see
        // the renderer's camera-relative convention). The camera is at the
        // ORIGIN of this space, so the camera->point vector is just P.
        // Subtracting gCameraPos (the ABSOLUTE world position) mixed the two
        // spaces: the facing test then flipped normals per pixel depending on
        // where the camera happened to be in the world, and the denoiser's
        // guide stopped describing the real surface orientation.
        V = normalize(P);
        float3 dX = float3(0.0, 0.0, 0.0);
        float3 dY = float3(0.0, 0.0, 0.0);
        bool okX = false;
        bool okY = false;
        if (dR > 1e-6) { float3 a = WorldFromPixel(pxR, dR) - P; dX = a; okX = true; }
        if (dL > 1e-6) { float3 b = P - WorldFromPixel(pxL, dL);
                         if (!okX || dot(b, b) < dot(dX, dX)) { dX = b; okX = true; } }
        if (dU > 1e-6) { float3 a = WorldFromPixel(pxU, dU) - P; dY = a; okY = true; }
        if (dD > 1e-6) { float3 b = P - WorldFromPixel(pxD, dD);
                         if (!okY || dot(b, b) < dot(dY, dY)) { dY = b; okY = true; } }
        float3 n = float3(0.0, 0.0, 0.0);
        if (okX && okY)
        {
            n = cross(dY, dX);
        }
        else if (okX)
        {
            n = cross(dX, V);
        }
        else if (okY)
        {
            n = cross(dY, V);
        }
        float len = length(n);
        if (len < 1e-12)
        {
            n = -V;
            len = length(n);
        }
        N = n / len;
        if (dot(N, -V) < 0.0) N = -N;   // always face the camera
    }

    // ---- material class / roughness ---------------------------------------
    // 0 = default opaque block, 1 = reserved (foliage, no per-pixel signal yet),
    // 2 = water. Water is the one material class this client can identify from a
    // REAL per-pixel signal: the R32_FLOAT water mask the frontend already binds
    // for terrain_translucent.
    float materialType = 0.0;
    float roughness = gMat.x;
    if (!isSky && gFlags.z > 0.5)
    {
        const float wm = tWater.Load(int3(px, 0));
        // The mask stores the water SURFACE depth (reversed-Z, 0 = no water at
        // this pixel). Water is at or in front of the opaque surface.
        if (wm > 0.0 && wm >= d)
        {
            materialType = gFlags.w;
            roughness = gMat.y;
        }
    }
    if (isSky)
    {
        roughness = 1.0;
        N = float3(0.0, 1.0, 0.0);
    }
    uNormals[px] = float4(NormalToOctahedronUv(N), roughness, materialType);

    // ---- albedo estimate ---------------------------------------------------
    // Illuminant model: a lit pixel is sun * (N.S) * visibility + ambient.
    // Dividing the (de-gamma'd) rendered colour by that recovers a reflectance
    // field with the right per-pixel chroma and luminance structure.  It is an
    // ESTIMATE, not the block-atlas texel - see rt_gbuffer.h and the report.
    float3 albedo;
    if (isSky)
    {
        albedo = float3(1.0, 1.0, 1.0);
    }
    else
    {
        float3 c = float3(0.4, 0.4, 0.4);
        if (gFlags.x > 0.5)
        {
            c = saturate(tColour.Load(int3(px, 0)).rgb);
            c = pow(c, float3(gMat.z, gMat.z, gMat.z));   // de-gamma
            const float3 S = normalize(gSun.xyz);
            const float ndl = saturate(dot(N, S));
            float vis = 1.0;
            if (gFlags.y > 0.5) vis = saturate(tVis.Load(int3(px, 0)).x);
            const float illum = saturate(gSun.w) * ndl * vis + gMat.w;
            c = saturate(c / max(illum, 0.10));
        }
        albedo = c;
        if (materialType > 1.5)
        {
            // Water is a tinted translucent block: the colour behind it is not
            // the water's own reflectance, so the table wins.
            albedo = float3(0.10, 0.20, 0.30);
        }
    }
    // LabPBR 1b: replace the estimate with the true block albedo when the material grid
    // covers this pixel. SM5.1 has no 64-bit integers, so the section node is handled as a
    // (lo, hi) pair matching SectionPos.asLong: x<<42 | z<<20 | y.
    if (!isSky && gMaterialRows > 0u && gSectionHashSlots > 0u && gTableHashSlots > 0u)
    {
        // WorldFromPixel is CAMERA-RELATIVE (see the note above): add the camera position
        // before quantising to a block coordinate, or every section lookup misses.
        const float3 W = WorldFromPixel(px, d) + gCameraPos.xyz;
        const int3 wb = (int3)floor(W);
        const uint z22 = (uint)(wb.z >> 4) & 0x3FFFFFu;
        const uint y20 = (uint)(wb.y >> 4) & 0xFFFFFu;
        const uint x22 = (uint)(wb.x >> 4) & 0x3FFFFFu;
        const uint lo = (z22 << 20) | y20;
        const uint hi = (x22 << 10) | (z22 >> 12);
        uint slot = (lo ^ (hi * 2654435761u)) & (gSectionHashSlots - 1u);
        int gridIdx = -1;
        [loop] for (uint probe = 0u; probe < 8u; ++probe)
        {
            const uint4 e = gSectionHash[slot];
            if (e.w == 0u) break;
            if (e.x == lo && e.y == hi) { gridIdx = (int)e.z; break; }
            slot = (slot + 1u) & (gSectionHashSlots - 1u);
        }
        if (gridIdx >= 0)
        {
            InterlockedAdd(gMatHits[1], 1u);
            const int lx = wb.x & 15;
            const int ly = wb.y & 15;
            const int lz = wb.z & 15;
            const uint cell = (uint)((ly * 16 + lz) * 16 + lx);
            const uint id = gGrids[(uint)gridIdx * 4096u + cell];
            if (id != 0u)
            {
                InterlockedAdd(gMatHits[2], 1u);
                uint tslot = (id * 2654435761u) & (gTableHashSlots - 1u);
                [loop] for (uint p2 = 0u; p2 < 8u; ++p2)
                {
                    const uint4 te = gMatTableHash[tslot];
                    if (te.w == 0u) break;
                    if (te.x == id)
                    {
                        const uint4 row = gMatTable[te.y];
                        albedo = float3(asfloat(row.y), asfloat(row.z), asfloat(row.w));
                        InterlockedAdd(gMatHits[3], 1u);
                        break;
                    }
                    tslot = (tslot + 1u) & (gTableHashSlots - 1u);
                }
            }
        }
    }
    uDiffAlb[px] = float4(sqrt(albedo), 1.0);

    // ---- specular albedo ---------------------------------------------------
    // Dielectrics: F0 = 0.04, attenuated by roughness (rough surfaces put less
    // energy into the specular lobe).  Approximated from the roughness class -
    // there is no metallic/ORM signal in this renderer.
    // HLSL has no single-argument vector constructor (that is a C++ habit):
    // splat with an explicit cast or an implicit scalar->vector conversion.
    const float3 f0 = (float3)(0.04 * (1.0 - 0.5 * roughness));
    uSpecAlb[px] = float4(sqrt(f0), 1.0);
}
)";

// Prepare-pass constants; laid out exactly like the HLSL cbuffer above.
// 44 dwords, under the 64-dword limit of a single 32-bit root-constant param.
struct GbufConstants {
    float invVP[16];
    float curW[4];
    float prevW[4];
    float cameraPos[4];
    float sun[4];
    float size[4];
    float mat[4];
    float flags[4];
    unsigned materialRows;
    unsigned tableHashSlots;
    unsigned sectionHashSlots;
    unsigned materialPad;
};

bool ensurePipeline(std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!dc.device) {
        err = "gbuffer: device not initialized";
        return false;
    }
    if (gPipeline && gRootSig && gHeap) return true;

    if (!gRootSig) {
        D3D12_DESCRIPTOR_RANGE ranges[2]{};
        ranges[0].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
        ranges[0].NumDescriptors = kSrvCount;
        ranges[0].BaseShaderRegister = 0;
        ranges[0].RegisterSpace = 0;
        ranges[0].OffsetInDescriptorsFromTableStart = 0;
        ranges[1].RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_UAV;
        ranges[1].NumDescriptors = kUavCount;
        ranges[1].BaseShaderRegister = 0;
        ranges[1].RegisterSpace = 0;
        ranges[1].OffsetInDescriptorsFromTableStart = kUavBase;

        D3D12_ROOT_PARAMETER params[2]{};
        params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
        params[0].Constants.ShaderRegister = 0;
        params[0].Constants.RegisterSpace = 0;
        params[0].Constants.Num32BitValues = (UINT)(sizeof(GbufConstants) / 4);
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
            err = "gbuffer: serialize root signature failed " + hrText(hr);
            return false;
        }
        hr = dc.device->CreateRootSignature(0, sigBlob->GetBufferPointer(),
            sigBlob->GetBufferSize(), IID_PPV_ARGS(gRootSig.GetAddressOf()));
        if (FAILED(hr)) {
            err = "gbuffer: CreateRootSignature failed " + hrText(hr);
            return false;
        }
    }

    if (!gHeap) {
        D3D12_DESCRIPTOR_HEAP_DESC hd{};
        hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        hd.NumDescriptors = kSrvCount + kUavCount;
        hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
        const HRESULT hr = dc.device->CreateDescriptorHeap(&hd,
            IID_PPV_ARGS(gHeap.GetAddressOf()));
        if (FAILED(hr)) {
            err = "gbuffer: CreateDescriptorHeap failed " + hrText(hr);
            return false;
        }
        gHeapInc = dc.device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
    }

    if (!gPipeline) {
        ComPtr<ID3DBlob> cs;
        ComPtr<ID3DBlob> errBlob;
        const HRESULT hr = D3DCompile(kGbufShader, std::strlen(kGbufShader),
            "rt_gbuffer.hlsl", nullptr, nullptr, "main", "cs_5_1",
            D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, cs.GetAddressOf(), errBlob.GetAddressOf());
        if (FAILED(hr) || !cs) {
            err = "gbuffer: D3DCompile failed: "
                + std::string(errBlob ? (const char*)errBlob->GetBufferPointer() : "?");
            return false;
        }
        D3D12_COMPUTE_PIPELINE_STATE_DESC pso{};
        pso.pRootSignature = gRootSig.Get();
        pso.CS.pShaderBytecode = cs->GetBufferPointer();
        pso.CS.BytecodeLength = cs->GetBufferSize();
        const HRESULT hr2 = dc.device->CreateComputePipelineState(&pso,
            IID_PPV_ARGS(gPipeline.GetAddressOf()));
        if (FAILED(hr2)) {
            err = "gbuffer: CreateComputePipelineState failed " + hrText(hr2);
            return false;
        }
    }
    return true;
}

bool ensureDummies(std::string& err) {
    DeviceContext& dc = deviceContextForJni();
    if (!gDummyWhite) {
        GbufTex t;
        if (!createGbufTexture(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, 1, 1,
                D3D12_RESOURCE_FLAG_NONE, t, err)) {
            return false;
        }
        gDummyWhite = t.tex;
    }
    if (!gDummyBlack) {
        GbufTex t;
        if (!createGbufTexture(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, 1, 1,
                D3D12_RESOURCE_FLAG_NONE, t, err)) {
            return false;
        }
        gDummyBlack = t.tex;
    }
    return true;
}

bool ensureResources(UINT w, UINT h, std::string& err) {
    if (!ensurePipeline(err)) return false;
    if (!ensureDummies(err)) return false;
    if (gW == w && gH == h && gSlots[0].normals.tex) return true;

    if (gW != 0) {
        std::string waitErr;
        deviceWaitIdle(waitErr);
    }
    releaseResources();

    DeviceContext& dc = deviceContextForJni();
    const D3D12_RESOURCE_FLAGS ua = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
    for (int i = 0; i < kSlots; ++i) {
        GbufSlot& s = gSlots[i];
        if (!createGbufTexture(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, ua,
                s.normals, err)
            || !createGbufTexture(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, ua,
                s.diffuseAlbedo, err)
            || !createGbufTexture(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, ua,
                s.specularAlbedo, err)
            || !createGbufTexture(dc.device.Get(), DXGI_FORMAT_R32_FLOAT, w, h, ua,
                s.linearDepth, err)
            || !createGbufTexture(dc.device.Get(), DXGI_FORMAT_R16G16B16A16_FLOAT, w, h, ua,
                s.motion, err)) {
            releaseResources();
            return false;
        }
    }
    gW = w;
    gH = h;

    // The albedo estimate is the only guide whose source can be missing; say so
    // once instead of silently degrading.
    diagLogLine("gbuffer: resources created %ux%u x%d slots (normals=R16G16B16A16F "
                "diffuseAlbedo=R16G16B16A16F specularAlbedo=R16G16B16A16F "
                "linearDepth=R32F motion=R16G16B16A16F; %.1f MB total)",
        w, h, kSlots, (double)((UINT64)w * h * 36 * kSlots) / (1024.0 * 1024.0));
    return true;
}

void writeDescriptors(GbufSlot& s, ID3D12Resource* depth, ID3D12Resource* mv,
    ID3D12Resource* visibility, ID3D12Resource* colour, ID3D12Resource* water) {
    DeviceContext& dc = deviceContextForJni();
    ID3D12Device* dev = dc.device.Get();
    const D3D12_CPU_DESCRIPTOR_HANDLE cpu = gHeap->GetCPUDescriptorHandleForHeapStart();
    auto at = [&](UINT index) {
        return D3D12_CPU_DESCRIPTOR_HANDLE{ cpu.ptr + (SIZE_T)gHeapInc * index };
    };

    auto srv = [&](UINT index, ID3D12Resource* res) {
        if (!res) res = gDummyBlack.Get();
        D3D12_SHADER_RESOURCE_VIEW_DESC d{};
        d.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
        d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        d.Texture2D.MipLevels = 1;
        d.Format = res->GetDesc().Format;
        dev->CreateShaderResourceView(res, &d, at(kSrvBase + index));
    };
    srv(0, depth);
    srv(1, mv);
    srv(2, visibility);
    srv(3, colour ? colour : gDummyWhite.Get());
    srv(4, water ? water : gDummyBlack.Get());

    // LabPBR material data. When the material upload has not run (shipped denoise path),
    // bind a 1-element zero buffer and set materialRows=0 so the shader never reads it.
    if (!gMatHitCounter) {
        DeviceContext& dc3 = deviceContextForJni();
        auto makeBuf = [&](UINT64 bytes, D3D12_HEAP_TYPE type,
                           D3D12_RESOURCE_STATES state,
                           D3D12_RESOURCE_FLAGS flags) -> Microsoft::WRL::ComPtr<ID3D12Resource> {
            D3D12_HEAP_PROPERTIES hp{};
            hp.Type = type;
            D3D12_RESOURCE_DESC rd{};
            rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
            rd.Width = bytes;
            rd.Height = 1;
            rd.DepthOrArraySize = 1;
            rd.MipLevels = 1;
            rd.Format = DXGI_FORMAT_UNKNOWN;
            rd.SampleDesc.Count = 1;
            rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
            rd.Flags = flags;
            Microsoft::WRL::ComPtr<ID3D12Resource> b;
            if (FAILED(dc3.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
                    state, nullptr, IID_PPV_ARGS(&b)))) {
                return nullptr;
            }
            return b;
        };
        gMatHitCounter = makeBuf(256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        gMatHitReadback = makeBuf(256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_FLAG_NONE);
    }
    if (!gDummyStruct) {
        DeviceContext& dc2 = deviceContextForJni();
        D3D12_HEAP_PROPERTIES hp{};
        hp.Type = D3D12_HEAP_TYPE_UPLOAD;
        D3D12_RESOURCE_DESC rd{};
        rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        rd.Width = 16;
        rd.Height = 1;
        rd.DepthOrArraySize = 1;
        rd.MipLevels = 1;
        rd.Format = DXGI_FORMAT_UNKNOWN;
        rd.SampleDesc.Count = 1;
        rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        dc2.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
            D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&gDummyStruct));
    }
    auto bufferSrv = [&](UINT index, ID3D12Resource* res, UINT numElements, UINT stride) {
        if (!res || numElements == 0) { res = gDummyStruct.Get(); numElements = 1; stride = 16; }
        if (!res) return;
        D3D12_SHADER_RESOURCE_VIEW_DESC d{};
        d.Format = DXGI_FORMAT_UNKNOWN;
        d.ViewDimension = D3D12_SRV_DIMENSION_BUFFER;
        d.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
        d.Buffer.NumElements = numElements;
        d.Buffer.StructureByteStride = stride;
        dev->CreateShaderResourceView(res, &d, at(kSrvBase + index));
    };
    const RtxMaterialsGpuView matView = rtxMaterialsGpuView();
    bufferSrv(5, matView.table, matView.tableRows, 16);
    bufferSrv(6, matView.tableHash, matView.tableHashSlots, 16);
    bufferSrv(7, matView.grids, matView.gridCells, 4);
    bufferSrv(8, matView.sectionHash, matView.sectionHashSlots, 16);
    bufferSrv(9, matView.flags, matView.flagCount, 4);

    auto uav = [&](UINT index, ID3D12Resource* res) {
        D3D12_UNORDERED_ACCESS_VIEW_DESC d{};
        d.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
        dev->CreateUnorderedAccessView(res, nullptr, &d, at(kUavBase + index));
    };
    uav(0, s.normals.tex.Get());
    uav(1, s.diffuseAlbedo.tex.Get());
    uav(2, s.specularAlbedo.tex.Get());
    uav(3, s.linearDepth.tex.Get());
    uav(4, s.motion.tex.Get());
    if (gMatHitCounter) {
        // Buffer UAV: the uav() helper above creates a Texture2D view and is invalid here.
        D3D12_UNORDERED_ACCESS_VIEW_DESC hud{};
        hud.Format = DXGI_FORMAT_UNKNOWN;
        hud.ViewDimension = D3D12_UAV_DIMENSION_BUFFER;
        hud.Buffer.NumElements = 64;
        hud.Buffer.StructureByteStride = 4;
        dev->CreateUnorderedAccessView(gMatHitCounter.Get(), nullptr, &hud, at(kUavBase + 5));
    }
}

}  // namespace

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

void gbufSetConfig(const GbufConfig& cfg) {
    applyEnvOverridesOnce();
    std::lock_guard<std::mutex> lk(gMtx);
    GbufConfig next = cfg;
    if (!(next.defaultRoughness >= 0.0f)) next.defaultRoughness = 0.70f;
    if (!(next.waterRoughness >= 0.0f)) next.waterRoughness = 0.05f;
    if (!(next.colourGamma > 0.0f)) next.colourGamma = 2.2f;
    if (!(next.ambient >= 0.0f)) next.ambient = 0.30f;
    if (!(next.sunStrength >= 0.0f)) next.sunStrength = 0.85f;
    if (gGammaOverride > 0.0f) next.colourGamma = gGammaOverride;
    const bool enabledChanged = next.enabled != gCfg.enabled;
    const bool changed = enabledChanged
        || next.defaultRoughness != gCfg.defaultRoughness
        || next.waterRoughness != gCfg.waterRoughness
        || next.colourGamma != gCfg.colourGamma
        || next.ambient != gCfg.ambient
        || next.sunStrength != gCfg.sunStrength;
    gCfg = next;
    if (enabledChanged) {
        // A fresh enable starts a fresh guide readback window.
        gFramesSinceEnable = 0;
        gStatsDone = false;
    }
    if (changed) {
        diagLogLine("gbuffer: config enabled=%d defaultRoughness=%.2f waterRoughness=%.2f "
                    "gamma=%.2f ambient=%.2f sun=%.2f",
            (int)gCfg.enabled, (double)gCfg.defaultRoughness, (double)gCfg.waterRoughness,
            (double)gCfg.colourGamma, (double)gCfg.ambient, (double)gCfg.sunStrength);
    }
}

GbufConfig gbufGetConfig() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg;
}

bool gbufIsEnabled() {
    std::lock_guard<std::mutex> lk(gMtx);
    return gCfg.enabled;
}

bool gbufIsReady() {
    std::lock_guard<std::mutex> lk(gMtx);
    // Resources existing is not enough: the guides are only meaningful once at
    // least one frame has actually been built into them, AND only while a
    // consumer still needs them. Without the enabled check a disabled pass left
    // `ready` true forever, so the hand denoiser kept reading the last
    // direct-diffuse frame's guides after rt_denoise went back to 0 - i.e. a
    // stale-guide leak into the shipped profile.
    return gCfg.enabled && gSlots[0].normals.tex != nullptr && gFrames > 0;
}

void gbufSetWaterMask(long long handle) {
    std::lock_guard<std::mutex> lk(gMtx);
    if (handle != 0 && gWaterMaskHandle != handle) {
        gWaterMaskHandle = handle;
        diagLogLine("gbuffer: water mask handle recorded 0x%llx (material class 2 enabled)",
            (unsigned long long)handle);
    }
}

bool gbufFrame(CommandContext* ctx, ID3D12Resource* colour, ID3D12Resource* visibility,
    const GbufCamera& cam, UINT w, UINT h, std::string& err) {
    applyEnvOverridesOnce();
    bool enabled = false;
    GbufConfig cfg;
    long long waterHandle = 0;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        enabled = gCfg.enabled;
        cfg = gCfg;
        waterHandle = gWaterMaskHandle;
    }
    if (!enabled) {
        err = "gbuffer: not enabled for this frame (no consumer active)";
        return false;
    }
    if (!ctx || !ctx->listOpen || !ctx->commandList) {
        err = "gbuffer: invalid command list";
        return false;
    }
    if (w == 0 || h == 0) {
        err = "gbuffer: zero render size";
        return false;
    }
    if (!colour) {
        // The albedo estimate needs the world colour; without it we still build
        // the rest of the guide set (documented degradation, not a failure).
        cfg.enabled = true;
    }
    if (!ensureResources(w, h, err)) {
        const long long n = ++gFailures;
        if (n == 1 || (n % 600) == 0) {
            diagLogLine("gbuffer FAILED #%lld: %s", n, err.c_str());
        }
        return false;
    }

    // Depth and motion vectors must come from the same capture FSR 4 uses: one
    // depth/MV source, no second path.
    NgxDlssCapturedInputs inputs{};
    if (!ngxDlssGetCapturedInputs(ctx, inputs) || !inputs.depth || !inputs.mv) {
        err = "gbuffer: no depth/motion-vector capture for this frame";
        const long long n = ++gFailures;
        if (n == 1 || (n % 600) == 0) {
            diagLogLine("gbuffer FAILED #%lld: %s", n, err.c_str());
        }
        return false;
    }
    if (inputs.renderW != w || inputs.renderH != h) {
        char b[160];
        std::snprintf(b, sizeof(b), "capture is %ux%u but render is %ux%u",
            inputs.renderW, inputs.renderH, w, h);
        err = std::string("gbuffer: ") + b;
        const long long n = ++gFailures;
        if (n == 1 || (n % 600) == 0) {
            diagLogLine("gbuffer FAILED #%lld: %s", n, err.c_str());
        }
        return false;
    }

    ID3D12Resource* water = nullptr;
    if (waterHandle != 0) {
        // The handle is a Dx12Object* (the same thing every other JNI handle
        // is), NOT the ID3D12Resource. Resolving it through the object also lets
        // us reject anything that is not a live Texture2D, which matters
        // because the water mask belongs to the level target bundle and can be
        // recreated when the level changes.
        Dx12Object* obj = reinterpret_cast<Dx12Object*>(static_cast<uintptr_t>(waterHandle));
        if (obj && obj->kind == Dx12Object::Kind::Texture && obj->resource) {
            const D3D12_RESOURCE_DESC wd = obj->resource->GetDesc();
            if (wd.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
                && wd.Format == DXGI_FORMAT_R32_FLOAT) {
                water = obj->resource.Get();
            }
        }
    }
    bool firstFrame = false;
    bool waterWasAvailable = false;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        waterWasAvailable = gWaterAvailable;
    }

    const int slotIdx = (int)(ctx->currentListSlot % kSlots);
    GbufSlot& slot = gSlots[slotIdx];
    writeDescriptors(slot, inputs.depth, inputs.mv, visibility, colour, water);
    GbufConstants pc{};
    std::memcpy(pc.invVP, cam.invViewProj, sizeof(float) * 16);
    // Floats 12..15 of a JOML column-major matrix ARE its W row (the array is
    // the transposed storage of the row-vector form), which is exactly what
    // clip.w = dot(rowW, (P,1)) needs.
    std::memcpy(pc.curW, cam.viewProj + 12, sizeof(float) * 4);
    std::memcpy(pc.prevW, cam.prevViewProj + 12, sizeof(float) * 4);
    pc.cameraPos[0] = cam.position[0];
    pc.cameraPos[1] = cam.position[1];
    pc.cameraPos[2] = cam.position[2];
    pc.cameraPos[3] = 1.0f;
    // The camera block carries light->target; the shader wants towards-the-sun.
    float sx = -cam.lightDirection[0];
    float sy = -cam.lightDirection[1];
    float sz = -cam.lightDirection[2];
    const float sl = std::sqrt(sx * sx + sy * sy + sz * sz);
    if (sl < 1e-6f) {
        sx = 0.0f;
        sy = 1.0f;
        sz = 0.0f;
    } else {
        sx /= sl;
        sy /= sl;
        sz /= sl;
    }
    pc.sun[0] = sx;
    pc.sun[1] = sy;
    pc.sun[2] = sz;
    pc.sun[3] = cfg.sunStrength;
    pc.size[0] = (float)w;
    pc.size[1] = (float)h;
    pc.size[2] = 1.0f / (float)w;
    pc.size[3] = 1.0f / (float)h;
    pc.mat[0] = cfg.defaultRoughness;
    pc.mat[1] = cfg.waterRoughness;
    pc.mat[2] = cfg.colourGamma;
    pc.mat[3] = cfg.ambient;
    pc.flags[0] = colour ? 1.0f : 0.0f;
    pc.flags[1] = visibility ? 1.0f : 0.0f;
    pc.flags[2] = water ? 1.0f : 0.0f;
    pc.flags[3] = (float)cfg.waterMaterialType;
    // LabPBR 1b: feed the material lookup; rows=0 keeps the estimate path exactly as before.
    const RtxMaterialsGpuView matView = rtxMaterialsGpuView();
    pc.materialRows = matView.tableRows;
    pc.tableHashSlots = matView.tableHashSlots;
    pc.sectionHashSlots = matView.sectionHashSlots;
    pc.materialPad = 0u;
    static bool loggedMaterialAlbedo = false;
    if (matView.tableRows > 0 && matView.sectionHashSlots > 0 && !loggedMaterialAlbedo) {
        loggedMaterialAlbedo = true;
        diagLogLine("gbuffer: material albedo active rows=%u tableHash=%u sectionHash=%u gridCells=%u",
            (unsigned)matView.tableRows, (unsigned)matView.tableHashSlots,
            (unsigned)matView.sectionHashSlots, (unsigned)matView.gridCells);
    }

    for (GbufTex* t : { &slot.normals, &slot.diffuseAlbedo, &slot.specularAlbedo,
             &slot.linearDepth, &slot.motion }) {
        transitionTo(ctx, t->tex.Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
    }
    if (visibility) {
        transitionTo(ctx, visibility, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    }
    if (colour) {
        transitionTo(ctx, colour, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    }
    if (water) {
        transitionTo(ctx, water, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    }

    ID3D12DescriptorHeap* heaps[] = { gHeap.Get() };
    ctx->commandList->SetDescriptorHeaps(1, heaps);
    if (gMatHitCounter) {
        // Reset u5 before the dispatch; the readback below reports per-frame coverage.
        const UINT hitInc = deviceContextForJni().device->GetDescriptorHandleIncrementSize(
            D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
        D3D12_GPU_DESCRIPTOR_HANDLE gpuHit = gHeap->GetGPUDescriptorHandleForHeapStart();
        gpuHit.ptr += (SIZE_T)(hitInc * (kUavBase + 5));
        D3D12_CPU_DESCRIPTOR_HANDLE cpuHit = gHeap->GetCPUDescriptorHandleForHeapStart();
        cpuHit.ptr += (SIZE_T)(hitInc * (kUavBase + 5));
        const UINT zeros[4] = { 0, 0, 0, 0 };
        ctx->commandList->ClearUnorderedAccessViewUint(gpuHit, cpuHit, gMatHitCounter.Get(),
            zeros, 0, nullptr);
    }
    ctx->commandList->SetComputeRootSignature(gRootSig.Get());
    ctx->commandList->SetPipelineState(gPipeline.Get());
    ctx->commandList->SetComputeRoot32BitConstants(0,
        (UINT)(sizeof(GbufConstants) / 4), &pc, 0);
    ctx->commandList->SetComputeRootDescriptorTable(1,
        gHeap->GetGPUDescriptorHandleForHeapStart());
    ctx->commandList->Dispatch((w + 7) / 8, (h + 7) / 8, 1);

    {
        D3D12_RESOURCE_BARRIER ub{};
        ub.Type = D3D12_RESOURCE_BARRIER_TYPE_UAV;
        for (GbufTex* t : { &slot.normals, &slot.diffuseAlbedo, &slot.specularAlbedo,
                 &slot.linearDepth, &slot.motion }) {
            ub.UAV.pResource = t->tex.Get();
            ctx->commandList->ResourceBarrier(1, &ub);
        }
    }
    for (GbufTex* t : { &slot.normals, &slot.diffuseAlbedo, &slot.specularAlbedo,
             &slot.linearDepth, &slot.motion }) {
        transitionTo(ctx, t->tex.Get(), D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
    }

    // This pass installs its own descriptor heap + compute root signature + PSO.
    // Nothing downstream (blitBindRawTextureSRV / pushDescriptors) re-binds the
    // draw heap, so it must be handed back here - the P24 note in this file
    // records the first time leaving it bound broke later draws. Same contract as
    // the six other call sites (fsr4_upscale / fsr_ray_regeneration / amd_fg).
    rebindOwnDrawState(ctx);

    if (++gMatHitFrames % 300 == 0 && gMatHitCounter && gMatHitReadback) {
        D3D12_RESOURCE_BARRIER cb{};
        cb.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        cb.Transition.pResource = gMatHitCounter.Get();
        cb.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        cb.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
        cb.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
        ctx->commandList->ResourceBarrier(1, &cb);
        ctx->commandList->CopyResource(gMatHitReadback.Get(), gMatHitCounter.Get());
        cb.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
        cb.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
        ctx->commandList->ResourceBarrier(1, &cb);
        std::string waitErr;
        deviceWaitIdle(waitErr);
        void* hp = nullptr;
        if (SUCCEEDED(gMatHitReadback->Map(0, nullptr, &hp)) && hp != nullptr) {
            const unsigned* hp32 = static_cast<const unsigned*>(hp);
            const unsigned total = hp32[0];
            const unsigned sec = hp32[1];
            const unsigned cell = hp32[2];
            const unsigned table = hp32[3];
            gMatHitReadback->Unmap(0, nullptr);
            diagLogLine("gbuffer: material albedo coverage: sectionHit=%u cellNonAir=%u tableApplied=%u",
                sec, cell, table);
        }
    }

    {
        std::lock_guard<std::mutex> lk(gMtx);
        ++gFrames;
        ++gFramesSinceEnable;
        gLastSunDir[0] = sx;
        gLastSunDir[1] = sy;
        gLastSunDir[2] = sz;
        gLastSunStrength = cfg.sunStrength;
        gStatus = "gbuffer: ready";
        gCurrentSlot = slotIdx;
        if (water) gWaterAvailable = true;
        firstFrame = (gFrames == 1);
    }
    if (water && !waterWasAvailable) {
        diagLogLine("gbuffer: material class 2 (water) ACTIVE from the R32_FLOAT water mask");
    }
    if (firstFrame) {
        const std::string prov = gbufProvenanceLine();
        diagLogLine("gbuffer: first frame built %ux%u colour=%s visibility=%s water=%s | %s",
            w, h, colour ? "REAL" : "MISSING", visibility ? "REAL" : "MISSING",
            water ? "REAL" : "absent", prov.c_str());
    }
    return true;
}

ID3D12Resource* gbufNormals() {
    return gSlots[gCurrentSlot].normals.tex.Get();
}
ID3D12Resource* gbufDiffuseAlbedo() {
    return gSlots[gCurrentSlot].diffuseAlbedo.tex.Get();
}
ID3D12Resource* gbufSpecularAlbedo() {
    return gSlots[gCurrentSlot].specularAlbedo.tex.Get();
}
ID3D12Resource* gbufLinearDepth() {
    return gSlots[gCurrentSlot].linearDepth.tex.Get();
}
ID3D12Resource* gbufMotion() {
    return gSlots[gCurrentSlot].motion.tex.Get();
}
int gbufCurrentSlot() {
    return gCurrentSlot;
}

UINT gbufWidth() {
    return gW;
}
UINT gbufHeight() {
    return gH;
}

std::string gbufProvenanceLine() {
    std::lock_guard<std::mutex> lk(gMtx);
    char b[512];
    std::snprintf(b, sizeof(b),
        "guides normal=DERIVED(depth,silhouette-guarded,SHARED) "
        "albedo=ESTIMATED(colour/illuminant,sqrt-encoded,SHARED) "
        "roughness=TABLE(default %.2f%s) material=TABLE(0=opaque%s) "
        "depth=REAL motion=REAL(camera-only) signal=direct-diffuse",
        (double)gCfg.defaultRoughness,
        gWaterAvailable ? "/water 0.05" : " (water mask absent)",
        gWaterAvailable ? "/2=water" : "");
    return b;
}

std::string gbufStatusText() {
    std::lock_guard<std::mutex> lk(gMtx);
    char b[320];
    std::snprintf(b, sizeof(b),
        "gbuffer enabled=%d frames=%lld fail=%lld %ux%u water=%s | %s",
        (int)gCfg.enabled, gFrames, gFailures, gW, gH,
        gWaterAvailable ? "REAL" : "absent", gStatus.c_str());
    return b;
}

// ---------------------------------------------------------------------------
// Diagnostic: one-shot readback of the guides the pass actually WROTE.
//
// Why: "the pass ran" (gFrames advancing) does not prove the UAV write landed,
// and an all-zero consumer (Ray Regeneration's radiance ring, the hand
// denoiser's normal guide) cannot tell a zero *input* from a zero *output*.
// This reads the five UAV targets back and reports min/mean/max plus the
// decoded quantities the consumers actually use (octa N, N.L against the frame's
// sun, roughness, material class). Blocking (deviceWaitIdle) - diagnostics only,
// and only the first call after an enable, at least 30 frames in.
// ---------------------------------------------------------------------------
namespace {

float gbufHalfToFloat(uint16_t h) {
    const uint32_t sign = (uint32_t)h & 0x8000u;
    const uint32_t exp = ((uint32_t)h >> 10) & 0x1Fu;
    const uint32_t mant = (uint32_t)h & 0x3FFu;
    float v;
    if (exp == 0) {
        v = (float)mant * (1.0f / 16777216.0f);
    } else if (exp == 31) {
        v = 0.0f;
    } else {
        v = (1.0f + (float)mant / 1024.0f) * std::ldexp(1.0f, (int)exp - 15);
    }
    return sign ? -v : v;
}

// Inverse of NormalToOctahedronUv in the dispatch shader above.
void gbufOctaDecode(float ex, float ey, float out[3]) {
    ex = ex * 2.0f - 1.0f;
    ey = ey * 2.0f - 1.0f;
    float nx = ex, ny = ey;
    const float nz = 1.0f - std::fabs(ex) - std::fabs(ey);
    const float t = std::max(0.0f, std::min(1.0f, -nz));
    nx += (nx >= 0.0f) ? -t : t;
    ny += (ny >= 0.0f) ? -t : t;
    const float len = std::sqrt(nx * nx + ny * ny + nz * nz);
    if (len > 1e-12f) {
        out[0] = nx / len;
        out[1] = ny / len;
        out[2] = nz / len;
    } else {
        out[0] = 0.0f;
        out[1] = 0.0f;
        out[2] = 1.0f;
    }
}

}  // namespace

bool gbufGuideStatsIfDue(std::string& summary) {
    ComPtr<ID3D12Resource> tex[5];
    UINT w = 0, h = 0;
    int slotIdx = -1;
    float sun[3] = { 0.0f, 1.0f, 0.0f };
    float sunStrength = 1.0f;
    long long framesSinceEnable = 0;
    {
        std::lock_guard<std::mutex> lk(gMtx);
        if (gStatsDone) return false;
        // Let the pass run for a few frames after the enable: the first frames
        // after a toggle can still be the previous slot's content.
        if (gFramesSinceEnable < 30) return false;
        if (!gSlots[0].normals.tex) return false;
        GbufSlot& s = gSlots[gCurrentSlot];
        if (!s.normals.tex || !s.diffuseAlbedo.tex || !s.specularAlbedo.tex
            || !s.linearDepth.tex || !s.motion.tex) {
            return false;
        }
        tex[0] = s.normals.tex;
        tex[1] = s.diffuseAlbedo.tex;
        tex[2] = s.specularAlbedo.tex;
        tex[3] = s.linearDepth.tex;
        tex[4] = s.motion.tex;
        w = gW;
        h = gH;
        slotIdx = gCurrentSlot;
        for (int i = 0; i < 3; ++i) sun[i] = gLastSunDir[i];
        sunStrength = gLastSunStrength;
        framesSinceEnable = gFramesSinceEnable;
        gStatsDone = true;   // one-shot: a 5-sample series must not re-pay it
    }
    DeviceContext& d = deviceContextForJni();
    if (!d.device || !d.queue) {
        summary = "gbuffer guides: device not initialized";
        return true;
    }
    std::string err;
    if (!deviceWaitIdle(err)) {
        summary = "gbuffer guides: deviceWaitIdle failed: " + err;
        return true;
    }

    constexpr UINT kCount = 5;
    const UINT bpp[kCount] = { 8, 8, 8, 4, 8 };   // RGBA16F x4, R32F, RGBA16F
    const DXGI_FORMAT formats[kCount] = {
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_FLOAT,
    };
    ComPtr<ID3D12Resource> staging[kCount];
    UINT64 pitch[kCount] = {};
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> cl;
    if (FAILED(d.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&alloc)))
        || FAILED(d.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            alloc.Get(), nullptr, IID_PPV_ARGS(&cl)))) {
        summary = "gbuffer guides: command list create failed";
        return true;
    }
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_READBACK;
    for (UINT i = 0; i < kCount; ++i) {
        const UINT64 rowBytes = (UINT64)w * bpp[i];
        pitch[i] = (rowBytes + D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1)
            & ~(UINT64)(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1);
        D3D12_RESOURCE_DESC bd{};
        bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
        bd.Width = pitch[i] * h;
        bd.Height = 1;
        bd.DepthOrArraySize = 1;
        bd.MipLevels = 1;
        bd.SampleDesc.Count = 1;
        bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        if (FAILED(d.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &bd,
                D3D12_RESOURCE_STATE_COPY_DEST, nullptr,
                IID_PPV_ARGS(&staging[i])))) {
            summary = "gbuffer guides: staging create failed";
            return true;
        }
        D3D12_RESOURCE_BARRIER b{};
        b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
        b.Transition.pResource = tex[i].Get();
        b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
        // The guides rest in NON_PIXEL_SHADER_RESOURCE between frames (the pass
        // leaves them ready for the denoisers' compute reads).
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
        cl->ResourceBarrier(1, &b);
        D3D12_TEXTURE_COPY_LOCATION src{};
        src.pResource = tex[i].Get();
        src.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
        src.SubresourceIndex = 0;
        D3D12_TEXTURE_COPY_LOCATION dst{};
        dst.pResource = staging[i].Get();
        dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
        dst.PlacedFootprint.Footprint.Format = formats[i];
        dst.PlacedFootprint.Footprint.Width = w;
        dst.PlacedFootprint.Footprint.Height = h;
        dst.PlacedFootprint.Footprint.Depth = 1;
        dst.PlacedFootprint.Footprint.RowPitch = (UINT)pitch[i];
        cl->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
        b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
        b.Transition.StateAfter = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        cl->ResourceBarrier(1, &b);
    }
    cl->Close();
    ID3D12CommandList* lists[] = { cl.Get() };
    d.queue->ExecuteCommandLists(1, lists);
    const UINT64 fv = ++d.queueFenceValue;
    if (FAILED(d.queue->Signal(d.queueFence.Get(), fv))
        || !waitForQueueFenceValue(fv, 10'000'000'000ULL, err)) {
        summary = "gbuffer guides: readback fence failed: " + err;
        return true;
    }

    const double n = (double)w * (double)h;
    // normals guide: octa N (rg), roughness (b), material (a)
    double ndlSum = 0.0;
    long long ndlPos = 0;
    double roughSum = 0.0, roughMin = 1e9, roughMax = -1e9;
    long long mat0 = 0, mat1 = 0, mat2 = 0;
    // diffuse albedo guide: sqrt(albedo) in rgb; report both the encoded value
    // (what the prepare pass receives) and the linear value after squaring.
    double albEncSum = 0.0, albLinSum = 0.0, albLinR = 0.0, albLinG = 0.0,
           albLinB = 0.0, albEncMax = 0.0;
    long long albCovered = 0;
    double specEncSum = 0.0, specLinSum = 0.0;
    // linear depth: 0 is the no-surface sentinel for sky (reversed-Z).
    double linSum = 0.0, linMin = 1e30, linMax = -1e30;
    long long skyCount = 0;
    // motion: RG uv-space delta, B prevLinZ-curLinZ
    double mvPxSum = 0.0, mvPxMax = 0.0, mvZSum = 0.0;

    void* ptr = nullptr;
    auto mapStaging = [&](UINT i) -> const uint8_t* {
        ptr = nullptr;
        if (FAILED(staging[i]->Map(0, nullptr, &ptr)) || !ptr) return nullptr;
        return (const uint8_t*)ptr;
    };

    // --- normals / roughness / material ---
    if (const uint8_t* base = mapStaging(0)) {
        for (UINT y = 0; y < h; ++y) {
            const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch[0]);
            for (UINT x = 0; x < w; ++x) {
                const uint16_t* t = row + (size_t)x * 4u;
                float nd[3];
                gbufOctaDecode(gbufHalfToFloat(t[0]), gbufHalfToFloat(t[1]), nd);
                const double ndl = (double)nd[0] * sun[0] + (double)nd[1] * sun[1]
                    + (double)nd[2] * sun[2];
                ndlSum += ndl;
                if (ndl > 0.0) ++ndlPos;
                const double rough = gbufHalfToFloat(t[2]);
                roughSum += rough;
                roughMin = std::min(roughMin, rough);
                roughMax = std::max(roughMax, rough);
                const double mat = gbufHalfToFloat(t[3]);
                if (mat < 0.5) ++mat0;
                else if (mat < 1.5) ++mat1;
                else ++mat2;
            }
        }
        staging[0]->Unmap(0, nullptr);
    }
    // --- diffuse albedo ---
    if (const uint8_t* base = mapStaging(1)) {
        for (UINT y = 0; y < h; ++y) {
            const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch[1]);
            for (UINT x = 0; x < w; ++x) {
                const uint16_t* t = row + (size_t)x * 4u;
                const double r = gbufHalfToFloat(t[0]);
                const double g = gbufHalfToFloat(t[1]);
                const double b = gbufHalfToFloat(t[2]);
                const double encMean = (r + g + b) / 3.0;
                albEncSum += encMean;
                albEncMax = std::max(albEncMax, encMean);
                if (encMean > 1e-4) ++albCovered;
                albLinR += r * r;
                albLinG += g * g;
                albLinB += b * b;
                albLinSum += (r * r + g * g + b * b) / 3.0;
            }
        }
        staging[1]->Unmap(0, nullptr);
    }
    // --- specular albedo ---
    if (const uint8_t* base = mapStaging(2)) {
        for (UINT y = 0; y < h; ++y) {
            const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch[2]);
            for (UINT x = 0; x < w; ++x) {
                const uint16_t* t = row + (size_t)x * 4u;
                const double r = gbufHalfToFloat(t[0]);
                const double g = gbufHalfToFloat(t[1]);
                const double b = gbufHalfToFloat(t[2]);
                specEncSum += (r + g + b) / 3.0;
                specLinSum += (r * r + g * g + b * b) / 3.0;
            }
        }
        staging[2]->Unmap(0, nullptr);
    }
    // --- linear depth ---
    if (const uint8_t* base = mapStaging(3)) {
        for (UINT y = 0; y < h; ++y) {
            const float* row = (const float*)(base + (UINT64)y * pitch[3]);
            for (UINT x = 0; x < w; ++x) {
                const double v = (double)row[x];
                linSum += v;
                linMin = std::min(linMin, v);
                linMax = std::max(linMax, v);
                if (v == 0.0) ++skyCount;
            }
        }
        staging[3]->Unmap(0, nullptr);
    }
    // --- motion ---
    if (const uint8_t* base = mapStaging(4)) {
        for (UINT y = 0; y < h; ++y) {
            const uint16_t* row = (const uint16_t*)(base + (UINT64)y * pitch[4]);
            for (UINT x = 0; x < w; ++x) {
                const uint16_t* t = row + (size_t)x * 4u;
                const double mx = std::fabs((double)gbufHalfToFloat(t[0]));
                const double my = std::fabs((double)gbufHalfToFloat(t[1]));
                mvPxSum += std::max(mx, my) * (double)w;   // uv -> render px
                mvPxMax = std::max(mvPxMax, std::max(mx, my) * (double)w);
                mvZSum += (double)gbufHalfToFloat(t[2]);
            }
        }
        staging[4]->Unmap(0, nullptr);
    }

    char buf[900];
    std::snprintf(buf, sizeof(buf),
        "gbuffer guides slot=%d %ux%u frames=%lld | "
        "albedo(INPUT) encMean=%.3f encMax=%.3f linMean=%.3f linRGB=%.3f/%.3f/%.3f "
        "cover=%.1f%% | normals meanNdotL=%.3f pos=%.1f%% rough mean=%.2f "
        "min=%.2f max=%.2f mat0=%.1f%% mat2=%.1f%% | linZ min=%.2f mean=%.2f "
        "max=%.2f sky=%.1f%% | motion meanPx=%.2f maxPx=%.2f meanZ=%.3f | "
        "sun=(%.3f,%.3f,%.3f) strength=%.2f",
        slotIdx, w, h, framesSinceEnable,
        albEncSum / n, albEncMax, albLinSum / n, albLinR / n, albLinG / n,
        albLinB / n, 100.0 * (double)albCovered / n,
        ndlSum / n, 100.0 * (double)ndlPos / n, roughSum / n, roughMin, roughMax,
        100.0 * (double)mat0 / n, 100.0 * (double)mat2 / n,
        linMin, linSum / n, linMax, 100.0 * (double)skyCount / n,
        mvPxSum / n, mvPxMax, mvZSum / n,
        (double)sun[0], (double)sun[1], (double)sun[2], (double)sunStrength);
    summary = buf;
    diagLogLine("gbuffer guides: %s", summary.c_str());
    return true;
}

void gbufShutdown() {
    {
        std::lock_guard<std::mutex> lk(gMtx);
        gWaterMaskHandle = 0;
        gWaterAvailable = false;
        gStatus = "gbuffer: shut down";
    }
    releaseResources();
    gRootSig.Reset();
    gPipeline.Reset();
    gHeap.Reset();
    gDummyWhite.Reset();
    gDummyBlack.Reset();
}

}  // namespace dx12mc
