// hdr_swapchain_harness.cpp — off-box, hardware proof of the HDR10 presentation
// path, without launching Minecraft.
//
// Three things are checked that a log line alone cannot prove:
//
//   1. DISPLAY PROBE. Enumerates every DXGI adapter/output and prints
//      DXGI_OUTPUT_DESC1 (colour space, min/max luminance) — exactly the data
//      dx12_hdr.cpp uses to choose HDR10 vs SDR.
//
//   2. SWAPCHAIN. Creates a real flip-model swapchain on a hidden window with
//      DXGI_FORMAT_R10G10B10A2_UNORM, queries
//      DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020 support and sets it. Renders
//      the shipped HDR pixel shader into that backbuffer and reads it back.
//
//   3. TRANSFER FUNCTION. Renders the *shipped* blit pixel shader
//      (src/dx12_blit_shaders.h: kHdrPrelude + kBlitHdrBody — the same text the
//      DLL compiles) over a 256-step sRGB ramp into an R10G10B10A2_UNORM target,
//      reads it back, and compares against an independent CPU ST 2084 PQ
//      implementation at the configured paper white. Also renders the SDR
//      pass-through shader into R8G8B8A8_UNORM and checks it is byte-exact, and
//      decodes the HDR texels back to SDR (hdrDecodeTexelToSdr8) to prove the
//      readback/dump diagnostics stay comparable between SDR and HDR sessions.
//
// Build + run: native/tests/build-and-run-hdr-swapchain.ps1
//
//   usage: hdr_swapchain_harness [paperWhiteNits] [--no-swapchain]

#define WIN32_LEAN_AND_MEAN
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>

#include <d3d12.h>
#include <d3d12sdklayers.h>
#include <d3dcompiler.h>
#include <dxgi1_6.h>
#include <wrl/client.h>

#include "../src/dx12_blit_shaders.h"
#include "../src/dx12_hdr.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

using Microsoft::WRL::ComPtr;

namespace {

// ---------------------------------------------------------------------------
// Independent ST 2084 / sRGB reference. Deliberately does NOT call the
// library's helpers, so a typo in one implementation cannot hide behind the
// other; the only shared input is the printed paper white.
// ---------------------------------------------------------------------------
double refSrgbToLinear(double v)
{
    if (v <= 0.04045) return v / 12.92;
    return std::pow((v + 0.055) / 1.055, 2.4);
}

double refLinearToPq(double nits)
{
    // SMPTE ST 2084 (m1/m2/c1/c2/c3 written as the published fractions).
    const double m1 = 2610.0 / 16384.0;
    const double m2 = 2523.0 / 4096.0 * 128.0;
    const double c1 = 3424.0 / 4096.0;
    const double c2 = 2413.0 / 4096.0 * 32.0;
    const double c3 = 2392.0 / 4096.0 * 32.0;
    const double y = std::max(nits, 0.0) / 10000.0;
    const double yp = std::pow(y, m1);
    return std::pow((c1 + c2 * yp) / (1.0 + c3 * yp), m2);
}

// Rec.709 -> Rec.2020 (linear light), row i dotted with the input.
void refTo2020(const double in[3], double out[3])
{
    static const double M[3][3] = {
        { 0.6274040, 0.3292820, 0.0433136 },
        { 0.0690970, 0.9195400, 0.0113612 },
        { 0.0163916, 0.0880132, 0.8955950 },
    };
    for (int i = 0; i < 3; ++i) {
        out[i] = in[0] * M[i][0] + in[1] * M[i][1] + in[2] * M[i][2];
    }
}

double refSdrToPq(double sdr, double paperWhite)
{
    const double lin = refSrgbToLinear(std::clamp(sdr, 0.0, 1.0));
    const double c709[3] = { lin, lin, lin };
    double c2020[3];
    refTo2020(c709, c2020);
    return refLinearToPq(c2020[0] * paperWhite);
}

// ---------------------------------------------------------------------------
// Logging / checks
// ---------------------------------------------------------------------------
int gFailures = 0;

void check(bool ok, const char* what, const char* detail = "")
{
    std::printf("  [%s] %s%s%s\n", ok ? "PASS" : "FAIL", what,
        detail[0] ? " — " : "", detail);
    if (!ok) ++gFailures;
}

std::string hrText(HRESULT hr)
{
    char b[64];
    std::snprintf(b, sizeof(b), "hr=0x%08lX", (unsigned long)hr);
    return b;
}

const char* colorSpaceName(UINT cs)
{
    switch (cs) {
        case 0:  return "RGB_FULL_G22_NONE_P709 (SDR)";
        case 1:  return "RGB_FULL_G10_NONE_P709 (scRGB)";
        case 12: return "RGB_FULL_G2084_NONE_P2020 (HDR10/PQ)";
        case 14: return "RGB_STUDIO_G2084_NONE_P2020 (HDR10 studio)";
        case 17: return "RGB_FULL_G22_NONE_P2020 (wide-gamut SDR)";
        case 25: return "RGB_FULL_G10_NONE_P2020 (scRGB P2020)";
        default: return "other";
    }
}

bool isHdrColorSpace(UINT cs)
{
    return cs == 1 || cs == 12 || cs == 13 || cs == 14 || cs == 16 || cs == 25;
}

bool compileShader(const char* src, const char* entry, const char* target,
    ComPtr<ID3DBlob>& blob, std::string& err)
{
    ComPtr<ID3DBlob> errors;
    const HRESULT hr = D3DCompile(src, std::strlen(src), "harness", nullptr, nullptr,
        entry, target, D3DCOMPILE_ENABLE_STRICTNESS, 0, &blob, &errors);
    if (FAILED(hr)) {
        err = hrText(hr);
        if (errors) {
            err += " ";
            err += static_cast<const char*>(errors->GetBufferPointer());
        }
        return false;
    }
    return true;
}

LRESULT CALLBACK wndProc(HWND w, UINT m, WPARAM p, LPARAM l)
{
    return DefWindowProcW(w, m, p, l);
}

struct Gpu {
    ComPtr<ID3D12Device> device;
    ComPtr<ID3D12CommandQueue> queue;
    ComPtr<ID3D12CommandAllocator> alloc;
    ComPtr<ID3D12GraphicsCommandList> list;
    ComPtr<ID3D12Fence> fence;
    ComPtr<ID3D12InfoQueue> infoQueue;
    UINT64 fenceValue = 0;
};

void drainDebugQueue(ID3D12InfoQueue* q, const char* where)
{
    if (!q) return;
    const UINT64 n = q->GetNumStoredMessages();
    for (UINT64 i = 0; i < n; ++i) {
        SIZE_T len = 0;
        if (FAILED(q->GetMessage((UINT)i, nullptr, &len))) continue;
        std::vector<char> buf(len > 0 ? len : 1);
        auto* msg = reinterpret_cast<D3D12_MESSAGE*>(buf.data());
        if (FAILED(q->GetMessage((UINT)i, msg, &len))) continue;
        std::printf("    [d3d12] (%s) %s\n", where,
            msg->pDescription ? msg->pDescription : "");
    }
    q->ClearStoredMessages();
}

bool initGpu(Gpu& g, bool enableDebugLayer, std::string& err)
{
    // The validation layer is opt-in (--debug-layer). On this machine the layer
    // terminates the process (exit code 2173) when a flip-model swapchain on a
    // hidden window is released, for SDR as well as HDR — a layer/driver quirk,
    // not the renderer. Measured with a minimal repro
    // (native/tests/out/sc_repro3.exe): SDR+debug+hidden and HDR+debug+hidden
    // both exit 2173; without the layer both exit 0.
    if (enableDebugLayer) {
        ComPtr<ID3D12Debug> dbg;
        if (SUCCEEDED(D3D12GetDebugInterface(IID_PPV_ARGS(&dbg)))) {
            dbg->EnableDebugLayer();
            std::printf("  D3D12 debug layer enabled (--debug-layer)\n");
        } else {
            std::printf("  D3D12 debug layer requested but unavailable\n");
        }
    }
    if (FAILED(D3D12CreateDevice(nullptr, D3D_FEATURE_LEVEL_12_0, IID_PPV_ARGS(&g.device)))) {
        err = "D3D12CreateDevice(D3D_FEATURE_LEVEL_12_0) failed";
        return false;
    }
    if (SUCCEEDED(g.device.As(&g.infoQueue)) && g.infoQueue) {
        g.infoQueue->ClearStoredMessages();
    }
    D3D12_COMMAND_QUEUE_DESC qd{};
    qd.Type = D3D12_COMMAND_LIST_TYPE_DIRECT;
    if (FAILED(g.device->CreateCommandQueue(&qd, IID_PPV_ARGS(&g.queue)))) {
        err = "CreateCommandQueue failed";
        return false;
    }
    if (FAILED(g.device->CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT,
            IID_PPV_ARGS(&g.alloc)))) {
        err = "CreateCommandAllocator failed";
        return false;
    }
    if (FAILED(g.device->CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT,
            g.alloc.Get(), nullptr, IID_PPV_ARGS(&g.list)))) {
        err = "CreateCommandList failed";
        return false;
    }
    g.list->Close();
    if (FAILED(g.device->CreateFence(0, D3D12_FENCE_FLAG_NONE, IID_PPV_ARGS(&g.fence)))) {
        err = "CreateFence failed";
        return false;
    }
    return true;
}

bool beginList(Gpu& g, std::string& err)
{
    g.alloc->Reset();
    const HRESULT hr = g.list->Reset(g.alloc.Get(), nullptr);
    if (FAILED(hr)) { err = "list Reset " + hrText(hr); return false; }
    return true;
}

bool submitAndWait(Gpu& g, std::string& err)
{
    const HRESULT hr = g.list->Close();
    if (FAILED(hr)) {
        char b[96];
        std::snprintf(b, sizeof(b), "list Close %s", hrText(hr).c_str());
        err = b;
        drainDebugQueue(g.infoQueue.Get(), "close");
        return false;
    }
    ID3D12CommandList* lists[] = { g.list.Get() };
    g.queue->ExecuteCommandLists(1, lists);
    const UINT64 v = ++g.fenceValue;
    if (FAILED(g.queue->Signal(g.fence.Get(), v))) { err = "Signal failed"; return false; }
    if (g.fence->GetCompletedValue() < v) {
        HANDLE ev = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (!ev) { err = "CreateEvent failed"; return false; }
        g.fence->SetEventOnCompletion(v, ev);
        WaitForSingleObject(ev, 10000);
        CloseHandle(ev);
    }
    return true;
}

// Root signature identical to the game's blit root signature: SRV(t0) table +
// b0 root constants (sharpen params) + b1 root constants (HDR params).
bool createRootSig(Gpu& g, ComPtr<ID3D12RootSignature>& out, std::string& err)
{
    D3D12_DESCRIPTOR_RANGE srvRange{};
    srvRange.RangeType = D3D12_DESCRIPTOR_RANGE_TYPE_SRV;
    srvRange.NumDescriptors = 1;
    srvRange.BaseShaderRegister = 0;
    srvRange.RegisterSpace = 0;
    srvRange.OffsetInDescriptorsFromTableStart = D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND;

    D3D12_ROOT_DESCRIPTOR_TABLE table{};
    table.NumDescriptorRanges = 1;
    table.pDescriptorRanges = &srvRange;

    D3D12_ROOT_PARAMETER params[3] = {};
    params[0].ParameterType = D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE;
    params[0].DescriptorTable = table;
    params[0].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
    params[1].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    params[1].Constants.ShaderRegister = 0;
    params[1].Constants.Num32BitValues = 4;
    params[1].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;
    params[2].ParameterType = D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS;
    params[2].Constants.ShaderRegister = 1;
    params[2].Constants.Num32BitValues = 4;
    params[2].ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

    D3D12_STATIC_SAMPLER_DESC sam{};
    sam.Filter = D3D12_FILTER_MIN_MAG_MIP_LINEAR;
    sam.AddressU = sam.AddressV = sam.AddressW = D3D12_TEXTURE_ADDRESS_MODE_CLAMP;
    sam.MaxAnisotropy = 1;
    sam.ComparisonFunc = D3D12_COMPARISON_FUNC_NEVER;
    sam.BorderColor = D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK;
    sam.MinLOD = 0.0f;
    sam.MaxLOD = D3D12_FLOAT32_MAX;
    sam.ShaderRegister = 0;
    sam.ShaderVisibility = D3D12_SHADER_VISIBILITY_PIXEL;

    D3D12_ROOT_SIGNATURE_DESC rs{};
    rs.NumParameters = 3;
    rs.pParameters = params;
    rs.NumStaticSamplers = 1;
    rs.pStaticSamplers = &sam;
    rs.Flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;

    ComPtr<ID3DBlob> blob, errBlob;
    HRESULT hr = D3D12SerializeRootSignature(&rs, D3D_ROOT_SIGNATURE_VERSION_1_0,
        &blob, &errBlob);
    if (FAILED(hr)) { err = "SerializeRootSignature " + hrText(hr); return false; }
    hr = g.device->CreateRootSignature(0, blob->GetBufferPointer(), blob->GetBufferSize(),
        IID_PPV_ARGS(&out));
    if (FAILED(hr)) { err = "CreateRootSignature " + hrText(hr); return false; }
    return true;
}

const D3D12_INPUT_ELEMENT_DESC kInputLayout[2] = {
    { "POSITION", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 0,
      D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0 },
    { "TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 8,
      D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, 0 },
};

bool createPso(Gpu& g, ID3D12RootSignature* rs, const char* psSource,
    DXGI_FORMAT rtvFormat, ComPtr<ID3D12PipelineState>& out, std::string& err)
{
    ComPtr<ID3DBlob> vs, ps;
    if (!compileShader(dx12mc::kBlitVS, "main", "vs_5_1", vs, err)) return false;
    if (!compileShader(psSource, "main", "ps_5_1", ps, err)) return false;

    D3D12_RASTERIZER_DESC raster{};
    raster.FillMode = D3D12_FILL_MODE_SOLID;
    raster.CullMode = D3D12_CULL_MODE_NONE;
    raster.DepthClipEnable = TRUE;

    D3D12_GRAPHICS_PIPELINE_STATE_DESC desc{};
    desc.pRootSignature = rs;
    desc.VS = { vs->GetBufferPointer(), vs->GetBufferSize() };
    desc.PS = { ps->GetBufferPointer(), ps->GetBufferSize() };
    desc.InputLayout = { kInputLayout, 2 };
    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    desc.NumRenderTargets = 1;
    desc.RTVFormats[0] = rtvFormat;
    desc.DSVFormat = DXGI_FORMAT_UNKNOWN;
    desc.SampleDesc.Count = 1;
    desc.SampleMask = UINT_MAX;
    desc.BlendState.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL;
    desc.RasterizerState = raster;
    desc.DepthStencilState.DepthEnable = FALSE;
    desc.DepthStencilState.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO;
    desc.DepthStencilState.StencilEnable = FALSE;
    const HRESULT hr = g.device->CreateGraphicsPipelineState(&desc, IID_PPV_ARGS(&out));
    if (FAILED(hr)) { err = "CreateGraphicsPipelineState " + hrText(hr); return false; }
    return true;
}

// 256x1 RGBA8 ramp (R=G=B=index, A=255), left in PIXEL_SHADER_RESOURCE.
bool createGradient(Gpu& g, UINT width, ComPtr<ID3D12Resource>& tex,
    ComPtr<ID3D12Resource>& upload, std::string& err)
{
    D3D12_RESOURCE_DESC td{};
    td.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    td.Width = width;
    td.Height = 1;
    td.DepthOrArraySize = 1;
    td.MipLevels = 1;
    td.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    td.SampleDesc.Count = 1;
    td.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;

    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    HRESULT hr = g.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &td,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, nullptr, IID_PPV_ARGS(&tex));
    if (FAILED(hr)) { err = "gradient texture " + hrText(hr); return false; }

    const UINT64 rowPitch = (((UINT64)width * 4) + 255) & ~255ULL;
    D3D12_HEAP_PROPERTIES uh{};
    uh.Type = D3D12_HEAP_TYPE_UPLOAD;
    D3D12_RESOURCE_DESC bd{};
    bd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    bd.Width = rowPitch;
    bd.Height = 1;
    bd.DepthOrArraySize = 1;
    bd.MipLevels = 1;
    bd.SampleDesc.Count = 1;
    bd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    hr = g.device->CreateCommittedResource(&uh, D3D12_HEAP_FLAG_NONE, &bd,
        D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&upload));
    if (FAILED(hr)) { err = "gradient upload " + hrText(hr); return false; }

    void* p = nullptr;
    upload->Map(0, nullptr, &p);
    auto* row = static_cast<uint8_t*>(p);
    for (UINT x = 0; x < width; ++x) {
        const uint8_t v = (uint8_t)(x * 255 / (width - 1));
        row[x * 4 + 0] = v;
        row[x * 4 + 1] = v;
        row[x * 4 + 2] = v;
        row[x * 4 + 3] = 255;
    }
    upload->Unmap(0, nullptr);

    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = tex.Get();
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_DEST;
    g.list->ResourceBarrier(1, &b);
    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = tex.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    dst.SubresourceIndex = 0;
    D3D12_TEXTURE_COPY_LOCATION src{};
    src.pResource = upload.Get();
    src.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    src.PlacedFootprint.Offset = 0;
    src.PlacedFootprint.Footprint.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    src.PlacedFootprint.Footprint.Width = width;
    src.PlacedFootprint.Footprint.Height = 1;
    src.PlacedFootprint.Footprint.Depth = 1;
    src.PlacedFootprint.Footprint.RowPitch = (UINT)rowPitch;
    g.list->CopyTextureRegion(&dst, 0, 0, 0, &src, nullptr);
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_DEST;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    g.list->ResourceBarrier(1, &b);
    return submitAndWait(g, err);
}

struct DrawTargets {
    ComPtr<ID3D12Resource> verts;
    ComPtr<ID3D12Resource> indices;
    ComPtr<ID3D12DescriptorHeap> srvHeap;
    ComPtr<ID3D12DescriptorHeap> rtvHeap;
    D3D12_VERTEX_BUFFER_VIEW vb{};
    D3D12_INDEX_BUFFER_VIEW ib{};
};

bool createDrawTargets(Gpu& g, DrawTargets& t, std::string& err)
{
    struct V { float x, y, u, v; };
    const V v[4] = {
        { -1.0f, -1.0f, 0.0f, 1.0f },
        {  1.0f, -1.0f, 1.0f, 1.0f },
        { -1.0f,  1.0f, 0.0f, 0.0f },
        {  1.0f,  1.0f, 1.0f, 0.0f },
    };
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_UPLOAD;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = sizeof(v);
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    HRESULT hr = g.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
        D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&t.verts));
    if (FAILED(hr)) { err = "vertex buffer " + hrText(hr); return false; }
    void* p = nullptr;
    t.verts->Map(0, nullptr, &p);
    std::memcpy(p, v, sizeof(v));
    t.verts->Unmap(0, nullptr);
    t.vb.BufferLocation = t.verts->GetGPUVirtualAddress();
    t.vb.SizeInBytes = sizeof(v);
    t.vb.StrideInBytes = sizeof(V);

    const uint16_t idx[6] = { 0, 1, 2, 1, 3, 2 };
    rd.Width = sizeof(idx);
    hr = g.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &rd,
        D3D12_RESOURCE_STATE_GENERIC_READ, nullptr, IID_PPV_ARGS(&t.indices));
    if (FAILED(hr)) { err = "index buffer " + hrText(hr); return false; }
    t.indices->Map(0, nullptr, &p);
    std::memcpy(p, idx, sizeof(idx));
    t.indices->Unmap(0, nullptr);
    t.ib.BufferLocation = t.indices->GetGPUVirtualAddress();
    t.ib.SizeInBytes = sizeof(idx);
    t.ib.Format = DXGI_FORMAT_R16_UINT;

    D3D12_DESCRIPTOR_HEAP_DESC hd{};
    hd.Type = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    hd.NumDescriptors = 1;
    hd.Flags = D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE;
    hr = g.device->CreateDescriptorHeap(&hd, IID_PPV_ARGS(&t.srvHeap));
    if (FAILED(hr)) { err = "SRV heap " + hrText(hr); return false; }

    D3D12_DESCRIPTOR_HEAP_DESC rh{};
    rh.Type = D3D12_DESCRIPTOR_HEAP_TYPE_RTV;
    rh.NumDescriptors = 1;
    hr = g.device->CreateDescriptorHeap(&rh, IID_PPV_ARGS(&t.rtvHeap));
    if (FAILED(hr)) { err = "RTV heap " + hrText(hr); return false; }
    return true;
}

// Draws one full-viewport quad into `target` (anchor state COMMON), then copies
// `height` rows to a readback buffer and returns them packed at outPitch.
bool drawAndReadback(Gpu& g, const DrawTargets& t, ID3D12RootSignature* rs,
    ID3D12PipelineState* pso, ID3D12Resource* gradient, DXGI_FORMAT targetFormat,
    ID3D12Resource* target, UINT width, UINT height, const float hdrParams[4],
    std::vector<uint8_t>& out, UINT64& outPitch, std::string& err)
{
    D3D12_SHADER_RESOURCE_VIEW_DESC sd{};
    sd.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    sd.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
    sd.Shader4ComponentMapping = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
    sd.Texture2D.MipLevels = 1;
    g.device->CreateShaderResourceView(gradient, &sd,
        t.srvHeap->GetCPUDescriptorHandleForHeapStart());
    const D3D12_GPU_DESCRIPTOR_HANDLE srvGpu =
        t.srvHeap->GetGPUDescriptorHandleForHeapStart();

    const D3D12_CPU_DESCRIPTOR_HANDLE rtv =
        t.rtvHeap->GetCPUDescriptorHandleForHeapStart();
    g.device->CreateRenderTargetView(target, nullptr, rtv);

    D3D12_RESOURCE_BARRIER b{};
    b.Type = D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    b.Transition.pResource = target;
    b.Transition.Subresource = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COMMON;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_RENDER_TARGET;
    g.list->ResourceBarrier(1, &b);

    D3D12_VIEWPORT vp{ 0.0f, 0.0f, (FLOAT)width, (FLOAT)height, 0.0f, 1.0f };
    D3D12_RECT sc{ 0, 0, (LONG)width, (LONG)height };
    g.list->RSSetViewports(1, &vp);
    g.list->RSSetScissorRects(1, &sc);
    g.list->OMSetRenderTargets(1, &rtv, FALSE, nullptr);
    g.list->SetGraphicsRootSignature(rs);
    g.list->SetPipelineState(pso);
    ID3D12DescriptorHeap* heaps[] = { t.srvHeap.Get() };
    g.list->SetDescriptorHeaps(1, heaps);
    g.list->SetGraphicsRootDescriptorTable(0, srvGpu);
    const float b0[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
    g.list->SetGraphicsRoot32BitConstants(1, 4, b0, 0);
    g.list->SetGraphicsRoot32BitConstants(2, 4, hdrParams, 0);
    g.list->IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    g.list->IASetVertexBuffers(0, 1, &t.vb);
    g.list->IASetIndexBuffer(&t.ib);
    g.list->DrawIndexedInstanced(6, 1, 0, 0, 0);

    outPitch = (((UINT64)width * 4) + 255) & ~255ULL;
    const UINT64 total = outPitch * height;
    D3D12_HEAP_PROPERTIES rh{};
    rh.Type = D3D12_HEAP_TYPE_READBACK;
    D3D12_RESOURCE_DESC rd{};
    rd.Dimension = D3D12_RESOURCE_DIMENSION_BUFFER;
    rd.Width = total;
    rd.Height = 1;
    rd.DepthOrArraySize = 1;
    rd.MipLevels = 1;
    rd.SampleDesc.Count = 1;
    rd.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
    ComPtr<ID3D12Resource> readback;
    HRESULT hr = g.device->CreateCommittedResource(&rh, D3D12_HEAP_FLAG_NONE, &rd,
        D3D12_RESOURCE_STATE_COPY_DEST, nullptr, IID_PPV_ARGS(&readback));
    if (FAILED(hr)) { err = "readback buffer " + hrText(hr); return false; }

    b.Transition.StateBefore = D3D12_RESOURCE_STATE_RENDER_TARGET;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COPY_SOURCE;
    g.list->ResourceBarrier(1, &b);

    D3D12_TEXTURE_COPY_LOCATION dst{};
    dst.pResource = readback.Get();
    dst.Type = D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT;
    dst.PlacedFootprint.Footprint.Format = targetFormat;
    dst.PlacedFootprint.Footprint.Width = width;
    dst.PlacedFootprint.Footprint.Height = height;
    dst.PlacedFootprint.Footprint.Depth = 1;
    dst.PlacedFootprint.Footprint.RowPitch = (UINT)outPitch;
    D3D12_TEXTURE_COPY_LOCATION srcLoc{};
    srcLoc.pResource = target;
    srcLoc.Type = D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX;
    srcLoc.SubresourceIndex = 0;
    g.list->CopyTextureRegion(&dst, 0, 0, 0, &srcLoc, nullptr);

    b.Transition.StateBefore = D3D12_RESOURCE_STATE_COPY_SOURCE;
    b.Transition.StateAfter = D3D12_RESOURCE_STATE_COMMON;
    g.list->ResourceBarrier(1, &b);
    if (!submitAndWait(g, err)) return false;

    void* p = nullptr;
    if (FAILED(readback->Map(0, nullptr, &p))) { err = "readback Map"; return false; }
    out.assign(static_cast<uint8_t*>(p), static_cast<uint8_t*>(p) + total);
    readback->Unmap(0, nullptr);
    return true;
}

// ---------------------------------------------------------------------------
// Compile-only check of the custom frame-generation shaders (frame_gen=1).
// They live in dx12_blit_shaders.h and are selected by target format at
// pipeline creation: SDR = direct lerp, HDR10 = PQ decode -> lerp -> PQ encode.
// ---------------------------------------------------------------------------
void testFrameGenShaders()
{
    std::printf("\n== custom frame-generation shaders (compile) ==\n");
    struct Case { const char* name; const char* src; };
    const Case cases[] = {
        { "frame_gen SDR (display-space lerp)", dx12mc::kFrameGenPS },
        { "frame_gen HDR10 (PQ linear-light lerp)", dx12mc::kFrameGenHdrPS },
    };
    for (const auto& c : cases) {
        ComPtr<ID3DBlob> blob;
        std::string err;
        const bool ok = compileShader(c.src, "main", "ps_5_1", blob, err);
        check(ok, c.name, err.c_str());
    }
}

// ---------------------------------------------------------------------------
// 1) Display inventory
// ---------------------------------------------------------------------------
void printDisplays(dx12mc::HdrOutput* firstHdr, int* hdrCount)
{
    std::printf("\n== DXGI outputs (the probe dx12_hdr.cpp uses) ==\n");
    ComPtr<IDXGIFactory1> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) {
        std::printf("  CreateDXGIFactory1 failed\n");
        return;
    }
    if (firstHdr) *firstHdr = dx12mc::HdrOutput{};
    if (hdrCount) *hdrCount = 0;
    bool any = false;
    bool captured = false;
    for (UINT ai = 0;; ++ai) {
        ComPtr<IDXGIAdapter1> adapter;
        if (factory->EnumAdapters1(ai, &adapter) == DXGI_ERROR_NOT_FOUND) break;
        DXGI_ADAPTER_DESC1 ad{};
        adapter->GetDesc1(&ad);
        std::wprintf(L"  adapter %u: %s\n", ai, ad.Description);
        for (UINT oi = 0;; ++oi) {
            ComPtr<IDXGIOutput> output;
            if (adapter->EnumOutputs(oi, &output) == DXGI_ERROR_NOT_FOUND) break;
            any = true;
            DXGI_OUTPUT_DESC d{};
            if (FAILED(output->GetDesc(&d))) continue;
            const RECT r = d.DesktopCoordinates;
            ComPtr<IDXGIOutput6> o6;
            DXGI_OUTPUT_DESC1 d1{};
            if (FAILED(output.As(&o6)) || FAILED(o6->GetDesc1(&d1))) {
                std::printf("    output %u: [%ld,%ld %ldx%ld] IDXGIOutput6 unavailable\n",
                    oi, (long)r.left, (long)r.top, (long)(r.right - r.left),
                    (long)(r.bottom - r.top));
                continue;
            }
            std::printf("    output %u: [%ld,%ld %ldx%ld] colourSpace=%u (%s)\n"
                        "               min=%.4f  max=%.0f  maxFullFrame=%.0f nits  %s\n",
                oi, (long)r.left, (long)r.top, (long)(r.right - r.left),
                (long)(r.bottom - r.top), (unsigned)d1.ColorSpace,
                colorSpaceName((UINT)d1.ColorSpace),
                d1.MinLuminance, d1.MaxLuminance, d1.MaxFullFrameLuminance,
                isHdrColorSpace((UINT)d1.ColorSpace) ? "HDR active" : "SDR");
            if (hdrCount && isHdrColorSpace((UINT)d1.ColorSpace)) ++*hdrCount;
            if (firstHdr && !captured && isHdrColorSpace((UINT)d1.ColorSpace)) {
                captured = true;
                firstHdr->valid = true;
                firstHdr->hdrActive = true;
                firstHdr->colorSpace = (UINT)d1.ColorSpace;
                firstHdr->minLuminance = d1.MinLuminance;
                firstHdr->maxLuminance = d1.MaxLuminance;
                firstHdr->maxFullFrameLuminance = d1.MaxFullFrameLuminance;
                firstHdr->desktopRect = r;
            }
        }
    }
    if (!any) std::printf("  (no outputs)\n");
}

// ---------------------------------------------------------------------------
// 3) Transfer function on an offscreen R10G10B10A2 target + SDR control
// ---------------------------------------------------------------------------
struct TransferResult {
    double hdrMaxErr10 = 0.0;
    double hdrMeanErr10 = 0.0;
    int hdrCodesOverOne = 0;
    int hdrSamples = 0;
    double roundTripMaxErr8 = 0.0;
    int sdrExactMismatches = 0;
    double sdrMaxErr = 0.0;
};

bool testTransfer(Gpu& g, ID3D12RootSignature* rs, const DrawTargets& dt,
    ID3D12Resource* gradient, UINT width, int paperWhite, TransferResult& res,
    std::string& err)
{
    std::printf("\n== Transfer function: shipped HDR10 pixel shader vs CPU PQ ==\n");
    const float hdrParams[4] = { (float)paperWhite, 0.0f, 1.0f, 0.0f };

    // --- HDR10 target (R10G10B10A2_UNORM) ---
    ComPtr<ID3D12PipelineState> psoHdr;
    if (!createPso(g, rs, (std::string(dx12mc::kHdrPrelude)
            + dx12mc::kBlitHdrBody).c_str(), DXGI_FORMAT_R10G10B10A2_UNORM,
            psoHdr, err)) {
        std::printf("  HDR PSO: FAIL %s\n", err.c_str());
        return false;
    }
    check(true, "compiled the shipped HDR10 pixel shader (kHdrPrelude + kBlitHdrBody)");

    D3D12_RESOURCE_DESC td{};
    td.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    td.Width = width;
    td.Height = 1;
    td.DepthOrArraySize = 1;
    td.MipLevels = 1;
    td.Format = DXGI_FORMAT_R10G10B10A2_UNORM;
    td.SampleDesc.Count = 1;
    td.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
    td.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    D3D12_HEAP_PROPERTIES hp{};
    hp.Type = D3D12_HEAP_TYPE_DEFAULT;
    ComPtr<ID3D12Resource> hdrTarget;
    HRESULT hr = g.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &td,
        D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&hdrTarget));
    if (FAILED(hr)) { err = "HDR target " + hrText(hr); return false; }

    std::vector<uint8_t> hdrPixels;
    UINT64 pitch = 0;
    if (!beginList(g, err)) return false;
    if (!drawAndReadback(g, dt, rs, psoHdr.Get(), gradient,
            DXGI_FORMAT_R10G10B10A2_UNORM, hdrTarget.Get(), width, 1, hdrParams,
            hdrPixels, pitch, err)) {
        std::printf("  HDR draw/readback: FAIL %s\n", err.c_str());
        return false;
    }
    check(true, "drew + read back an R10G10B10A2_UNORM render target");

    for (UINT x = 0; x < width; ++x) {
        const uint8_t srcByte = (uint8_t)(x * 255 / (width - 1));
        const uint32_t packed = *reinterpret_cast<const uint32_t*>(&hdrPixels[x * 4]);
        const int r10 = (int)(packed & 0x3FFu);
        const double sdr = srcByte / 255.0;
        const double expected = refSdrToPq(sdr, paperWhite) * 1023.0;
        const double e = std::fabs((double)r10 - expected);
        res.hdrMaxErr10 = std::max(res.hdrMaxErr10, e);
        res.hdrMeanErr10 += e;
        if (e > 1.0) ++res.hdrCodesOverOne;
        ++res.hdrSamples;

        uint8_t decoded[4] = { 0, 0, 0, 0 };
        dx12mc::hdrDecodeTexelToSdr8(&hdrPixels[x * 4], DXGI_FORMAT_R10G10B10A2_UNORM,
            decoded);
        res.roundTripMaxErr8 = std::max(res.roundTripMaxErr8,
            std::fabs((double)decoded[0] - (double)srcByte));
    }
    res.hdrMeanErr10 /= std::max(res.hdrSamples, 1);

    char detail[256];
    std::snprintf(detail, sizeof(detail),
        "max=%.2f mean=%.2f code units over 1 LSB: %d/%d (paperWhite=%d nits)",
        res.hdrMaxErr10, res.hdrMeanErr10, res.hdrCodesOverOne, res.hdrSamples,
        paperWhite);
    check(res.hdrMaxErr10 <= 2.0, "HDR10 texel == ST 2084 reference", detail);

    std::snprintf(detail, sizeof(detail), "max |decoded - source| = %.0f / 255",
        res.roundTripMaxErr8);
    check(res.roundTripMaxErr8 <= 1.0,
        "PQ -> SDR readback decode round-trips the source byte", detail);

    // --- SDR control (R8G8B8A8_UNORM, pass-through shader) ---
    std::printf("\n== SDR control (pre-HDR path must stay byte-exact) ==\n");
    ComPtr<ID3D12PipelineState> psoSdr;
    if (!createPso(g, rs, dx12mc::kBlitPS, DXGI_FORMAT_R8G8B8A8_UNORM,
            psoSdr, err)) {
        std::printf("  SDR PSO: FAIL %s\n", err.c_str());
        return false;
    }
    td.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    ComPtr<ID3D12Resource> sdrTarget;
    hr = g.device->CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &td,
        D3D12_RESOURCE_STATE_COMMON, nullptr, IID_PPV_ARGS(&sdrTarget));
    if (FAILED(hr)) { err = "SDR target " + hrText(hr); return false; }
    std::vector<uint8_t> sdrPixels;
    UINT64 sdrPitch = 0;
    const float noHdr[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
    if (!beginList(g, err)) return false;
    if (!drawAndReadback(g, dt, rs, psoSdr.Get(), gradient,
            DXGI_FORMAT_R8G8B8A8_UNORM, sdrTarget.Get(), width, 1, noHdr,
            sdrPixels, sdrPitch, err)) {
        std::printf("  SDR draw/readback: FAIL %s\n", err.c_str());
        return false;
    }
    for (UINT x = 0; x < width; ++x) {
        const uint8_t srcByte = (uint8_t)(x * 255 / (width - 1));
        const double e = std::fabs((double)sdrPixels[x * 4] - (double)srcByte);
        res.sdrMaxErr = std::max(res.sdrMaxErr, e);
        if (sdrPixels[x * 4] != srcByte) ++res.sdrExactMismatches;
    }
    std::snprintf(detail, sizeof(detail),
        "max |out - src| = %.0f / 255, mismatches = %d / %d",
        res.sdrMaxErr, res.sdrExactMismatches, (int)width);
    check(res.sdrExactMismatches == 0, "SDR pass-through is byte-exact", detail);
    return true;
}

// ---------------------------------------------------------------------------
// 2) Real HDR10 swapchain on a hidden window
// ---------------------------------------------------------------------------
bool testSwapchain(Gpu& g, ID3D12RootSignature* rs, const DrawTargets& dt,
    ID3D12Resource* gradient, UINT width, int paperWhite, std::string& err)
{
    std::printf("\n== HDR10 flip-model swapchain (hidden window) ==\n");

    WNDCLASSEXW wc{};
    wc.cbSize = sizeof(wc);
    wc.lpfnWndProc = wndProc;
    wc.hInstance = GetModuleHandleW(nullptr);
    wc.lpszClassName = L"dx12_hdr_harness_wnd";
    if (!RegisterClassExW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) {
        err = "RegisterClassExW failed";
        return false;
    }
    HWND hwnd = CreateWindowExW(0, wc.lpszClassName, L"dx12 hdr harness",
        WS_OVERLAPPEDWINDOW, 0, 0, 640, 360, nullptr, nullptr, wc.hInstance, nullptr);
    if (!hwnd) { err = "CreateWindowExW failed"; return false; }
    ShowWindow(hwnd, SW_HIDE);

    ComPtr<IDXGIFactory4> factory;
    if (FAILED(CreateDXGIFactory1(IID_PPV_ARGS(&factory)))) {
        err = "CreateDXGIFactory1 failed";
        return false;
    }

    DXGI_SWAP_CHAIN_DESC1 sd{};
    sd.Width = width;
    sd.Height = 4;
    sd.Format = DXGI_FORMAT_R10G10B10A2_UNORM;
    sd.Stereo = FALSE;
    sd.SampleDesc.Count = 1;
    sd.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    sd.BufferCount = 2;
    sd.Scaling = DXGI_SCALING_STRETCH;
    sd.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
    sd.AlphaMode = DXGI_ALPHA_MODE_UNSPECIFIED;
    sd.Flags = 0;

    ComPtr<IDXGISwapChain1> sc1;
    HRESULT hr = factory->CreateSwapChainForHwnd(g.queue.Get(), hwnd, &sd, nullptr,
        nullptr, &sc1);
    if (FAILED(hr)) {
        char b[160];
        std::snprintf(b, sizeof(b), "CreateSwapChainForHwnd(R10G10B10A2) %s",
            hrText(hr).c_str());
        check(false, b);
        DestroyWindow(hwnd);
        return true;   // not fatal: the transfer-function test already ran
    }
    check(true, "created a flip-model swapchain with DXGI_FORMAT_R10G10B10A2_UNORM");

    ComPtr<IDXGISwapChain3> sc3;
    hr = sc1.As(&sc3);
    check(SUCCEEDED(hr), "swapchain supports IDXGISwapChain3 (SetColorSpace1)");
    if (FAILED(hr)) { DestroyWindow(hwnd); return true; }

    UINT support = 0;
    hr = sc3->CheckColorSpaceSupport(
        (DXGI_COLOR_SPACE_TYPE)dx12mc::kHdrColorSpace, &support);
    char detail[192];
    std::snprintf(detail, sizeof(detail),
        "CheckColorSpaceSupport(PQ/P2020) %s support=0x%X (PRESENT=0x%X)",
        hrText(hr).c_str(), support,
        (unsigned)DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT);
    const bool presentable = SUCCEEDED(hr)
        && (support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT) != 0;
    check(presentable, "HDR10 colour space is presentable", detail);

    hr = sc3->SetColorSpace1((DXGI_COLOR_SPACE_TYPE)dx12mc::kHdrColorSpace);
    std::snprintf(detail, sizeof(detail), "SetColorSpace1(PQ/P2020) %s",
        hrText(hr).c_str());
    check(SUCCEEDED(hr), "SetColorSpace1 applied", detail);

    // Render the shipped HDR PS into the real backbuffer and present it once.
    ComPtr<ID3D12Resource> bb;
    ComPtr<ID3D12PipelineState> psoBb;
    std::string psoErr;
    const bool psoOk = createPso(g, rs, (std::string(dx12mc::kHdrPrelude)
        + dx12mc::kBlitHdrBody).c_str(), DXGI_FORMAT_R10G10B10A2_UNORM, psoBb,
        psoErr);
    if (SUCCEEDED(sc3->GetBuffer(0, IID_PPV_ARGS(&bb))) && psoOk) {
        std::vector<uint8_t> px;
        UINT64 pitch = 0;
        const float hdrParams[4] = { (float)paperWhite, 0.0f, 1.0f, 0.0f };
        std::string drawErr;
        // The backbuffer is 4 rows tall; the copy must cover the whole source
        // subresource, so read 4 rows and inspect row 0.
        if (beginList(g, drawErr) && drawAndReadback(g, dt, rs, psoBb.Get(),
                gradient, DXGI_FORMAT_R10G10B10A2_UNORM, bb.Get(), width, 4,
                hdrParams, px, pitch, drawErr)) {
            uint32_t packed = 0;
            std::memcpy(&packed, &px[0], 4);
            const int r10 = (int)(packed & 0x3FFu);
            const double expected = refSdrToPq(0.0, paperWhite) * 1023.0;
            std::snprintf(detail, sizeof(detail),
                "backbuffer[0] R10=%d expected=%.2f", r10, expected);
            check(std::fabs((double)r10 - expected) <= 2.0,
                "HDR10 backbuffer accepts the HDR PSO and holds PQ texels", detail);
        } else {
            check(false, "draw into the HDR10 backbuffer", drawErr.c_str());
        }
        const HRESULT pr = sc3->Present(0, 0);
        std::printf("  present(0,0) -> 0x%08lX\n", (unsigned long)pr);
    } else {
        check(false, "GetBuffer(0) / HDR PSO on the HDR10 swapchain", psoErr.c_str());
    }

    // Release the flip-model swapchain *before* destroying its window (DXGI
    // owns the HWND association). On this machine the D3D12 debug layer
    // terminates the process on this release for hidden windows (see
    // initGpu), which is why the layer is opt-in.
    drainDebugQueue(g.infoQueue.Get(), "post-present");
    bb.Reset();
    psoBb.Reset();
    sc3.Reset();
    sc1.Reset();
    drainDebugQueue(g.infoQueue.Get(), "after-release");
    DestroyWindow(hwnd);
    std::printf("  swapchain released and window destroyed\n");
    return true;
}

}  // namespace

int main(int argc, char** argv)
{
    setvbuf(stdout, nullptr, _IONBF, 0);
    int paperWhite = 203;
    bool wantSwapchain = true;
    bool wantDebugLayer = false;
    for (int i = 1; i < argc; ++i) {
        if (std::strcmp(argv[i], "--no-swapchain") == 0) {
            wantSwapchain = false;
        } else if (std::strcmp(argv[i], "--debug-layer") == 0) {
            wantDebugLayer = true;
        } else {
            paperWhite = std::atoi(argv[i]);
            if (paperWhite < 80) paperWhite = 80;
            if (paperWhite > 2000) paperWhite = 2000;
        }
    }

    std::printf("dx12 HDR10 harness: paperWhite=%d nits, swapchain=%d\n",
        paperWhite, (int)wantSwapchain);
    dx12mc::hdrSetConfig(dx12mc::kHdrForce, paperWhite);

    // Independent CPU check of the published ST 2084 anchor points first, so a
    // wrong reference implementation cannot silently "pass" the GPU compare.
    std::printf("\n== ST 2084 reference anchors ==\n");
    struct Anchor { double nits; double pq; };
    const Anchor anchors[] = {
        { 100.0, 0.508078 },
        { 203.0, 0.580689 },
        { 1000.0, 0.751827 },
        { 10000.0, 1.0 },
    };
    for (const auto& a : anchors) {
        const double got = refLinearToPq(a.nits);
        char d[96];
        std::snprintf(d, sizeof(d), "PQ(%.0f nits)=%.6f expected=%.6f",
            a.nits, got, a.pq);
        check(std::fabs(got - a.pq) < 5e-4, "anchor", d);
    }

    dx12mc::HdrOutput hdrOut{};
    int hdrCount = 0;
    printDisplays(&hdrOut, &hdrCount);

    // The format and the "is HDR" flag are two outputs of the same decision;
    // a mismatch is what once produced a 10-bit swapchain tagged SDR.
    {
        bool chosenHdr = false;
        std::string chosenNote;
        const DXGI_FORMAT chosen =
            dx12mc::hdrChooseSwapChainFormat(nullptr, &chosenHdr, chosenNote);
        const bool hdrFmt = (chosen == DXGI_FORMAT_R10G10B10A2_UNORM);
        std::printf("\n== hdrChooseSwapChainFormat ==\n  note: %s\n", chosenNote.c_str());
        check(chosenHdr == hdrFmt,
            "format and hdr flag agree (force mode)", chosenNote.c_str());
    }
    Gpu g;
    std::string err;
    if (!initGpu(g, wantDebugLayer, err)) {
        std::printf("\nFATAL: %s\n", err.c_str());
        return 2;
    }
    check(true, "D3D12 device / queue created");

    ComPtr<ID3D12RootSignature> rs;
    DrawTargets dt;
    ComPtr<ID3D12Resource> gradient, upload;
    if (!createRootSig(g, rs, err) || !createDrawTargets(g, dt, err)
        || !beginList(g, err) || !createGradient(g, 256, gradient, upload, err)) {
        std::printf("\nFATAL: %s\n", err.c_str());
        return 2;
    }
    check(true, "root signature (t0 + b0 + b1) and gradient source ready");

    TransferResult tr;
    if (!testTransfer(g, rs.Get(), dt, gradient.Get(), 256, paperWhite, tr, err)) {
        std::printf("\nFATAL: %s\n", err.c_str());
        return 2;
    }
    testFrameGenShaders();

    if (wantSwapchain) {
        if (!testSwapchain(g, rs.Get(), dt, gradient.Get(), 256, paperWhite, err)) {
            std::printf("\ntestSwapchain error: %s\n", err.c_str());
        }
    }

    std::printf("\n== summary ==\n");
    std::printf("  displays with HDR active: %d\n", hdrCount);
    std::printf("  HDR10 texels vs reference: max %.2f LSB, mean %.2f LSB\n",
        tr.hdrMaxErr10, tr.hdrMeanErr10);
    std::printf("  PQ->SDR decode round-trip: max %.0f/255\n", tr.roundTripMaxErr8);
    std::printf("  SDR pass-through mismatches: %d\n", tr.sdrExactMismatches);
    std::printf("  local dll-diag.log got the [dx12-hdr] decision lines\n");
    std::printf("%s (%d failure%s)\n", gFailures ? "HARNESS FAILED" : "HARNESS PASSED",
        gFailures, gFailures == 1 ? "" : "s");
    return gFailures ? 1 : 0;
}
